//! Boot a built medium under QEMU with UEFI firmware (or SeaBIOS for legacy BIOS on x86) and watch the serial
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
    /// Logical and physical block size, in bytes, the raw disks present to the guest (512 or 4096).
    pub sector_size: u32,
    /// CPU model to emulate instead of the architecture's default (see `OsAdapter::qemu_cpu`).
    pub cpu: Option<String>,
    /// Boot through legacy BIOS (SeaBIOS) instead of UEFI; only x86 architectures have it.
    pub bios: bool,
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

/// (code, vars-template) firmware images for `arch`. The variable store is
/// absent for machines that load the firmware with `-bios`.
pub fn firmware(arch: Arch) -> Result<(PathBuf, Option<PathBuf>)> {
    let q = &arch.info().qemu;
    let code = first_existing(q.code);
    let vars = first_existing(q.vars);
    match (code, vars) {
        (Some(c), v) if q.firmware_as_bios || v.is_some() => Ok((c, v)),
        _ => bail!(
            "UEFI firmware for {arch} not found (install {})",
            q.firmware_package
        ),
    }
}

/// The `-device` argument attaching raw disk `i`, presenting `sector_size`-byte blocks to the guest.
fn disk_device(vt: &str, i: usize, boot: &str, sector_size: u32) -> String {
    format!(
        "virtio-blk-{vt},drive=d{i}{boot},logical_block_size={sector_size},physical_block_size={sector_size}"
    )
}

/// The qemu command line for a test, without spawning it.
pub fn command(t: &BootTest) -> Result<Command> {
    if t.bios && !t.arch.info().bios {
        bail!("{} has no legacy BIOS firmware, only UEFI", t.arch);
    }
    // QEMU's built-in SeaBIOS is used for legacy BIOS, so no firmware image is looked up.
    let (code, vars_tpl) = if t.bios {
        (PathBuf::new(), None)
    } else {
        firmware(t.arch)?
    };
    std::fs::create_dir_all(&t.workdir)?;

    let q = &t.arch.info().qemu;
    let host_native = crate::host::host_arch() == Some(t.arch) && Path::new("/dev/kvm").exists();
    let vt = if q.virtio_mmio { "device" } else { "pci" };
    let mut c = Command::new(q.binary);
    c.args(["-machine", q.machine]);
    if host_native {
        c.args(["-accel", "kvm", "-cpu", "host"]);
    } else {
        c.args(["-accel", "tcg", "-cpu", t.cpu.as_deref().unwrap_or(q.cpu)]);
    }
    c.args([
        "-m",
        &t.memory_mib.to_string(),
        "-smp",
        "2",
        "-nographic",
        "-no-reboot",
    ]);
    if t.bios {
        // Nothing to add: the machine's default firmware is the BIOS.
    } else if q.firmware_as_bios {
        c.arg("-bios").arg(&code);
    } else {
        let vars = t.workdir.join(format!("vars-{}.fd", t.arch.deb()));
        std::fs::copy(vars_tpl.as_ref().expect("checked by firmware()"), &vars)?;
        c.arg("-drive").arg(format!(
            "if=pflash,format=raw,readonly=on,file={}",
            code.display()
        ));
        c.arg("-drive")
            .arg(format!("if=pflash,format=raw,file={}", vars.display()));
    }

    if let Some(iso) = &t.cdrom {
        if q.scsi_cdrom {
            c.args(["-device", &format!("virtio-scsi-{vt},id=scsi0")]);
            c.arg("-drive").arg(format!(
                "if=none,id=cd0,media=cdrom,readonly=on,file={}",
                iso.display()
            ));
            c.args(["-device", "scsi-cd,drive=cd0,bootindex=1"]);
        } else {
            c.arg("-cdrom").arg(iso);
        }
    }
    for (i, d) in t.disks.iter().enumerate() {
        c.arg("-drive")
            .arg(format!("if=none,id=d{i},format=raw,file={}", d.display()));
        let boot = if t.cdrom.is_none() && i == 0 {
            ",bootindex=1"
        } else {
            ""
        };
        c.arg("-device")
            .arg(disk_device(vt, i, boot, t.sector_size));
    }
    c.args(["-device", &format!("virtio-rng-{vt}")]);
    if q.scsi_cdrom {
        // Not strictly needed, but keeps the console output flowing on TCG.
        c.args(["-net", "none"]);
    }
    c.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(c)
}

/// Boot and wait until every expected marker appears, the process exits, or
/// the timeout passes.
pub fn boot(rep: &dyn Reporter, t: &BootTest) -> Result<BootResult> {
    let mut cmd = command(t)?;
    rep.emit(Event::Log {
        line: format!("qemu: booting {} (timeout {:?})", t.arch, t.timeout),
    });
    let mut child = cmd.spawn().context("starting qemu")?;
    let log = Arc::new(Mutex::new(String::new()));

    let mut readers = Vec::new();
    for stream in [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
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
                let clean: String = line
                    .chars()
                    .filter(|c| !c.is_control() || *c == '\t')
                    .collect();
                if !clean.trim().is_empty() {
                    rep.emit(Event::Log {
                        line: format!("[{}] {clean}", t.arch),
                    });
                }
            }
            reported = complete;
        }
        let missing: Vec<String> = t
            .expect
            .iter()
            .filter(|e| !snapshot.contains(e.as_str()))
            .cloned()
            .collect();
        if missing.is_empty() {
            break missing;
        }
        if child.try_wait()?.is_some() {
            thread::sleep(Duration::from_millis(500));
            let snap = log.lock().unwrap().clone();
            break t
                .expect
                .iter()
                .filter(|e| !snap.contains(e.as_str()))
                .cloned()
                .collect();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disks_present_the_requested_block_size() {
        for ss in [512u32, 4096] {
            let dev = disk_device("pci", 0, ",bootindex=1", ss);
            assert!(dev.contains(&format!("logical_block_size={ss},")), "{dev}");
            assert!(dev.ends_with(&format!("physical_block_size={ss}")), "{dev}");
            assert!(
                dev.starts_with("virtio-blk-pci,drive=d0,bootindex=1"),
                "{dev}"
            );
        }
    }
}
