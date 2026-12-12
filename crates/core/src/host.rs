//! Host capability checks: required tools and cross-architecture emulation.

use crate::arch::Arch;
use crate::event::Reporter;
use crate::runner::{Cmd, Runner};
use anyhow::{bail, Result};
use std::path::Path;

pub fn host_arch() -> Option<Arch> {
    Arch::ALL
        .iter()
        .copied()
        .find(|a| a.info().rust_arch == std::env::consts::ARCH)
}

pub fn which(tool: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(tool).is_file()))
        .unwrap_or(false)
        || ["/usr/sbin", "/sbin"]
            .iter()
            .any(|d| Path::new(d).join(tool).is_file())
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
    tools
        .iter()
        .filter(|t| !which(t))
        .map(|t| t.to_string())
        .collect()
}

/// Make sure binaries of `arch` can run on this host (native or via qemu-user).
pub fn ensure_emulation(runner: &dyn Runner, rep: &dyn Reporter, arch: Arch) -> Result<()> {
    if host_arch() == Some(arch) {
        return Ok(());
    }
    let info = &arch.info().binfmt;
    let name = info.name;
    // An entry registered by the distribution is used as it is; only registering our own needs an interpreter.
    let entry = Path::new("/proc/sys/fs/binfmt_misc").join(name);
    if entry.exists() {
        return Ok(());
    }
    let Some(bin) = info
        .interpreter_candidates()
        .into_iter()
        .find(|p| Path::new(p).exists())
    else {
        bail!(
            "{arch} builds on this host need qemu-user-static or qemu-user ({} not found)",
            info.interpreter
        );
    };
    let reg = info.register_string(bin);
    rep.emit(crate::event::Event::Log {
        line: format!("registering binfmt handler for {arch}"),
    });
    let dir = Path::new("/proc/sys/fs/binfmt_misc");
    if !dir.join("register").exists() {
        runner.run(
            rep,
            &Cmd::new("mount")
                .args(["-t", "binfmt_misc", "none"])
                .path(dir),
        )?;
    }
    runner.run(
        rep,
        &Cmd::new("sh").args([
            "-c",
            &format!("printf '%s' '{reg}' > /proc/sys/fs/binfmt_misc/register"),
        ]),
    )?;
    if !entry.exists() {
        bail!("could not register a binfmt handler for {arch}");
    }
    Ok(())
}
