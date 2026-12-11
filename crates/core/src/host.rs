//! Host capability checks: required tools and cross-architecture emulation.

use crate::arch::Arch;
use crate::event::Reporter;
use crate::runner::{Cmd, Runner};
use anyhow::{bail, Result};
use std::path::Path;

pub fn host_arch() -> Option<Arch> {
    match std::env::consts::ARCH {
        "x86_64" => Some(Arch::Amd64),
        "aarch64" => Some(Arch::Arm64),
        _ => None,
    }
}

pub fn which(tool: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(tool).is_file()))
        .unwrap_or(false)
        || ["/usr/sbin", "/sbin"].iter().any(|d| Path::new(d).join(tool).is_file())
}

/// Tools every build needs, whatever the distribution (adapters add their own).
pub const ISO_TOOLS: &[&str] = &[
    "chroot",
    "mount",
    "mksquashfs",
    "xorriso",
    "mkfs.vfat",
    "mkfs.ext4",
    "mcopy",
    "mmd",
    "grub-mkstandalone",
];

pub fn missing_tools(tools: &[&str]) -> Vec<String> {
    tools.iter().filter(|t| !which(t)).map(|t| t.to_string()).collect()
}

fn binfmt_name(arch: Arch) -> (&'static str, &'static str, &'static str) {
    // (binfmt entry, qemu-user binary, register string)
    match arch {
        Arch::Arm64 => (
            "qemu-aarch64",
            "/usr/bin/qemu-aarch64-static",
            r":qemu-aarch64:M::\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\xb7\x00:\xff\xff\xff\xff\xff\xff\xff\x00\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff:/usr/bin/qemu-aarch64-static:F",
        ),
        Arch::Amd64 => (
            "qemu-x86_64",
            "/usr/bin/qemu-x86_64-static",
            r":qemu-x86_64:M::\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\x3e\x00:\xff\xff\xff\xff\xff\xff\xff\x00\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff:/usr/bin/qemu-x86_64-static:F",
        ),
    }
}

/// Make sure binaries of `arch` can run on this host (native or via qemu-user).
pub fn ensure_emulation(runner: &dyn Runner, rep: &dyn Reporter, arch: Arch) -> Result<()> {
    if host_arch() == Some(arch) {
        return Ok(());
    }
    let (name, bin, reg) = binfmt_name(arch);
    if !Path::new(bin).exists() {
        bail!("{arch} builds on this host need qemu-user-static ({bin} not found)");
    }
    let entry = Path::new("/proc/sys/fs/binfmt_misc").join(name);
    if entry.exists() {
        return Ok(());
    }
    rep.emit(crate::event::Event::Log { line: format!("registering binfmt handler for {arch}") });
    let dir = Path::new("/proc/sys/fs/binfmt_misc");
    if !dir.join("register").exists() {
        runner.run(rep, &Cmd::new("mount").args(["-t", "binfmt_misc", "none"]).path(dir))?;
    }
    runner.run(
        rep,
        &Cmd::new("sh").args(["-c", &format!("printf '%s' '{reg}' > /proc/sys/fs/binfmt_misc/register")]),
    )?;
    if !entry.exists() {
        bail!("could not register a binfmt handler for {arch}");
    }
    Ok(())
}
