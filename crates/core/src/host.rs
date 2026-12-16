//! Host capability checks: required tools and cross-architecture emulation.

use crate::arch::Arch;
use crate::event::Reporter;
use crate::runner::{Cmd, Runner};
use anyhow::{bail, Result};
use std::path::Path;
use std::sync::Mutex;

static BINFMT_LOCK: Mutex<()> = Mutex::new(());

pub fn host_arch() -> Option<Arch> {
    Arch::ALL
        .iter()
        .copied()
        .find(|a| a.info().rust_arch == std::env::consts::ARCH)
}

fn native_arch_compatible(host: Option<Arch>, target: Arch, ia32_supported: bool) -> bool {
    match (host, target) {
        (Some(h), t) if h == t => true,
        (Some(Arch::Amd64), Arch::I386) => ia32_supported,
        _ => false,
    }
}

fn host_supports_ia32() -> bool {
    if !Path::new("/proc/sys/abi/vsyscall32").exists() {
        return false;
    }
    std::fs::read_to_string("/proc/cmdline")
        .map(|s| !s.split_whitespace().any(|tok| tok == "ia32_emulation=0"))
        .unwrap_or(true)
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
    if native_arch_compatible(host_arch(), arch, host_supports_ia32()) {
        return Ok(());
    }
    let _guard = BINFMT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_arch_compatibility_rules() {
        assert!(native_arch_compatible(
            Some(Arch::Amd64),
            Arch::Amd64,
            false
        ));
        assert!(native_arch_compatible(
            Some(Arch::Arm64),
            Arch::Arm64,
            false
        ));
        assert!(native_arch_compatible(Some(Arch::Amd64), Arch::I386, true));
        assert!(!native_arch_compatible(
            Some(Arch::Amd64),
            Arch::I386,
            false
        ));
        assert!(!native_arch_compatible(
            Some(Arch::Arm64),
            Arch::Armhf,
            true
        ));
        assert!(!native_arch_compatible(
            Some(Arch::Amd64),
            Arch::Arm64,
            true
        ));
        assert!(!native_arch_compatible(None, Arch::Amd64, true));
    }
}
