//! Boot a built medium under QEMU with UEFI firmware and watch the serial
//! console for expected markers. This is how builds are verified without
//! real hardware.

use crate::arch::Arch;
use crate::event::{Event, Reporter};
use anyhow::{bail, Context, Result};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub struct BootTest {
    pub arch: Arch,
    /// Presented as an optical disc (an ISO) if set.
    pub cdrom: Option<PathBuf>,
    /// Raw disks, in boot order (first is the primary boot disk).
    pub disks: Vec<PathBuf>,
    /// Every string must appear on the serial console.
    pub expect: Vec<String>,
    pub timeout: Duration,
    pub memory_mib: u32,
    /// Scratch directory for the writable UEFI variable store.
    pub workdir: PathBuf,
}

#[derive(Debug)]
pub struct BootResult {
    pub log: String,
    pub missing: Vec<String>,
}

impl BootResult {
    pub fn ok(&self) -> bool {
        self.missing.is_empty()
    }
}

fn first_existing(paths: &[&str]) -> Option<PathBuf> {
    paths.iter().map(PathBuf::from).find(|p| p.exists())
}

/// (code, vars-template) firmware images for `arch`.
pub fn firmware(arch: Arch) -> Result<(PathBuf, PathBuf)> {
    let found = match arch {
        Arch::Amd64 => (
            first_existing(&[
                "/usr/share/OVMF/OVMF_CODE_4M.fd",
                "/usr/share/OVMF/OVMF_CODE.fd",
                "/usr/share/edk2/ovmf/OVMF_CODE.fd",
            ]),
            first_existing(&[
                "/usr/share/OVMF/OVMF_VARS_4M.fd",
                "/usr/share/OVMF/OVMF_VARS.fd",
                "/usr/share/edk2/ovmf/OVMF_VARS.fd",
            ]),
        ),
        Arch::Arm64 => (
            first_existing(&["/usr/share/AAVMF/AAVMF_CODE.fd", "/usr/share/edk2/aarch64/QEMU_EFI-pflash.raw"]),
            first_existing(&["/usr/share/AAVMF/AAVMF_VARS.fd", "/usr/share/edk2/aarch64/vars-template-pflash.raw"]),
        ),
    };
    match found {
        (Some(c), Some(v)) => Ok((c, v)),
        _ => bail!("UEFI firmware for {arch} not found (install ovmf / qemu-efi-aarch64)"),
    }
}

/// The qemu command line for a test, without spawning it.
pub fn command(t: &BootTest) -> Result<Command> {
    let (code, vars_tpl) = firmware(t.arch)?;
    std::fs::create_dir_all(&t.workdir)?;
    let vars = t.workdir.join(format!("vars-{}.fd", t.arch.deb()));
    std::fs::copy(&vars_tpl, &vars)?;

    let host_native = crate::host::host_arch() == Some(t.arch) && Path::new("/dev/kvm").exists();
    let mut c;
    match t.arch {
        Arch::Amd64 => {
            c = Command::new("qemu-system-x86_64");
            c.args(["-machine", "q35"]);
        }
        Arch::Arm64 => {
            c = Command::new("qemu-system-aarch64");
            c.args(["-machine", "virt"]);
        }
    }
    if host_native {
        c.args(["-accel", "kvm", "-cpu", "host"]);
    } else {
        c.args(["-accel", "tcg", "-cpu", "max"]);
    }
    c.args(["-m", &t.memory_mib.to_string(), "-smp", "2", "-nographic", "-no-reboot"]);
    c.arg("-drive").arg(format!("if=pflash,format=raw,readonly=on,file={}", code.display()));
    c.arg("-drive").arg(format!("if=pflash,format=raw,file={}", vars.display()));

    if let Some(iso) = &t.cdrom {
        match t.arch {
            Arch::Amd64 => {
                c.arg("-cdrom").arg(iso);
            }
            Arch::Arm64 => {
                c.args(["-device", "virtio-scsi-pci,id=scsi0"]);
                c.arg("-drive").arg(format!(
                    "if=none,id=cd0,media=cdrom,readonly=on,file={}",
                    iso.display()
                ));
                c.args(["-device", "scsi-cd,drive=cd0,bootindex=1"]);
            }
        }
    }
    for (i, d) in t.disks.iter().enumerate() {
        c.arg("-drive").arg(format!("if=none,id=d{i},format=raw,file={}", d.display()));
        let boot = if t.cdrom.is_none() && i == 0 { ",bootindex=1" } else { "" };
        c.arg("-device").arg(format!("virtio-blk-pci,drive=d{i}{boot}"));
    }
    c.args(["-device", "virtio-rng-pci"]);
    if t.arch == Arch::Arm64 {
        // Not strictly needed, but keeps the arm64 console output flowing on TCG.
        c.args(["-net", "none"]);
    }
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    Ok(c)
}

/// Boot and wait until every expected marker appears, the process exits, or
/// the timeout passes.
pub fn boot(rep: &dyn Reporter, t: &BootTest) -> Result<BootResult> {
    let mut cmd = command(t)?;
    rep.emit(Event::Log { line: format!("qemu: booting {} (timeout {:?})", t.arch, t.timeout) });
    let mut child = cmd.spawn().context("starting qemu")?;
    let log = Arc::new(Mutex::new(String::new()));

    let mut readers = Vec::new();
    for stream in [
        child.stdout.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
        child.stderr.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let log = Arc::clone(&log);
        readers.push(thread::spawn(move || {
            // Serial output is not line buffered while GRUB/the kernel draw, so
            // read raw chunks rather than lines.
            let mut r = BufReader::new(stream);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match r.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let s = String::from_utf8_lossy(&buf).into_owned();
                        log.lock().unwrap().push_str(&s);
                    }
                }
            }
        }));
    }

    let start = Instant::now();
    let mut reported = 0usize;
    let missing = loop {
        thread::sleep(Duration::from_millis(500));
        let snapshot = log.lock().unwrap().clone();
        // Forward new complete lines as log events.
        let complete = snapshot.rfind('\n').map(|i| i + 1).unwrap_or(0);
        if complete > reported {
            for line in snapshot[reported..complete].lines() {
                let clean: String = line.chars().filter(|c| !c.is_control() || *c == '\t').collect();
                if !clean.trim().is_empty() {
                    rep.emit(Event::Log { line: format!("[{}] {clean}", t.arch) });
                }
            }
            reported = complete;
        }
        let missing: Vec<String> =
            t.expect.iter().filter(|e| !snapshot.contains(e.as_str())).cloned().collect();
        if missing.is_empty() {
            break missing;
        }
        if child.try_wait()?.is_some() {
            thread::sleep(Duration::from_millis(500));
            let snap = log.lock().unwrap().clone();
            break t.expect.iter().filter(|e| !snap.contains(e.as_str())).cloned().collect();
        }
        if start.elapsed() > t.timeout {
            break missing;
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    for r in readers {
        let _ = r.join();
    }
    let log = log.lock().unwrap().clone();
    Ok(BootResult { log, missing })
}
