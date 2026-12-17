//! Adapter for the Debian family (Debian, Ubuntu): debootstrap + apt +
//! live-boot for the live system and persistence.

use crate::adapter::{
    set_mode, BootArtifacts, Ctx, OsAdapter, PersistVolume, SyncReport, SystemTarget, VariantInfo,
};
use crate::adapters::common;
pub use crate::adapters::common::{arch_label, SHARED_LABEL};
use crate::arch::Arch;
use crate::chroot::Chroot;
use crate::event::Event;
use crate::host;
use crate::runner::Cmd;
use crate::spec::Persistence;
use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const DESKTOP_PACKAGES: &[&str] = &[
    "xserver-xorg-core",
    "xserver-xorg-input-libinput",
    "xserver-xorg-video-fbdev",
    "xinit",
    "xfce4-session",
    "xfwm4",
    "xfce4-panel",
    "xfdesktop4",
    "xfce4-settings",
    "xfce4-terminal",
    "thunar",
    "lightdm",
    "lightdm-gtk-greeter",
    "network-manager",
    "dbus-x11",
    "adwaita-icon-theme",
    "fonts-dejavu-core",
    "libgl1-mesa-dri",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Flavor {
    Debian,
    Ubuntu,
}

fn debootstrap_lock(cache: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(
        guard
            .entry(cache.to_path_buf())
            .or_insert_with(|| Arc::new(Mutex::new(()))),
    )
}

pub struct DebianFamily {
    flavor: Flavor,
}

impl DebianFamily {
    pub fn debian() -> Self {
        Self {
            flavor: Flavor::Debian,
        }
    }
    pub fn ubuntu() -> Self {
        Self {
            flavor: Flavor::Ubuntu,
        }
    }

    fn mirror(&self, ctx: &Ctx, arch: Arch) -> String {
        if let Some(m) = &ctx.spec.mirror {
            return m.clone();
        }
        match (self.flavor, arch) {
            (Flavor::Debian, _) => "http://deb.debian.org/debian".into(),
            // Ubuntu serves only the two x86 architectures from the main archive.
            (Flavor::Ubuntu, Arch::Amd64 | Arch::I386) => "http://archive.ubuntu.com/ubuntu".into(),
            (Flavor::Ubuntu, _) => "http://ports.ubuntu.com/ubuntu-ports".into(),
        }
    }

    fn suite(&self, ctx: &Ctx) -> String {
        ctx.spec
            .suite
            .clone()
            .unwrap_or_else(|| self.default_suite().to_string())
    }

    fn kernel_package(&self, ctx: &Ctx, arch: Arch) -> String {
        if let Some(k) = &ctx.spec.kernel_package {
            return k.clone();
        }
        match self.flavor {
            Flavor::Ubuntu => "linux-image-generic".into(),
            Flavor::Debian => arch.info().debian_kernel.to_string(),
        }
    }

    fn sources_list(&self, ctx: &Ctx, arch: Arch) -> String {
        let m = self.mirror(ctx, arch);
        let s = self.suite(ctx);
        match self.flavor {
            Flavor::Ubuntu => format!(
                "deb {m} {s} main universe\ndeb {m} {s}-updates main universe\ndeb {m} {s}-security main universe\n"
            ),
            Flavor::Debian => format!(
                "deb {m} {s} main\ndeb {m} {s}-updates main\ndeb http://security.debian.org/debian-security {s}-security main\n"
            ),
        }
    }
}

impl OsAdapter for DebianFamily {
    fn id(&self) -> &'static str {
        match self.flavor {
            Flavor::Debian => "debian",
            Flavor::Ubuntu => "ubuntu",
        }
    }

    fn variants(&self) -> &'static [VariantInfo] {
        common::SERVER_DESKTOP_VARIANTS
    }

    fn required_tools(&self) -> &'static [&'static str] {
        &["debootstrap"]
    }

    fn supports(&self, suite: &str, arch: Arch) -> Result<()> {
        let id = self.id();
        match (self.flavor, arch) {
            (_, Arch::Loongarch64) => bail!(
                "{id} does not publish loongarch64 in a stable release; use the alpine adapter for that architecture"
            ),
            (Flavor::Ubuntu, Arch::I386) => bail!(
                "ubuntu no longer publishes an i386 system (only libraries); use debian or alpine for i386"
            ),
            (Flavor::Debian, Arch::Riscv64) if matches!(suite, "bookworm" | "bullseye" | "buster") => bail!(
                "debian {suite} has no riscv64 port; use suite trixie or later, or ubuntu/alpine"
            ),
            _ => Ok(()),
        }
    }

    fn default_suite(&self) -> &'static str {
        match self.flavor {
            Flavor::Debian => "bookworm",
            Flavor::Ubuntu => "noble",
        }
    }

    fn fetch_rootfs(&self, ctx: &Ctx, arch: Arch, variant: &str, dest: &Path) -> Result<()> {
        host::ensure_emulation(ctx.runner, ctx.rep, arch)?;
        let cache = ctx
            .spec
            .workdir
            .join("cache")
            .join(self.id())
            .join(arch.name());
        fs::create_dir_all(&cache)?;
        // debootstrap refuses a relative --cache-dir, and the workdir may be given relatively.
        let cache = std::path::absolute(&cache)?;
        fs::create_dir_all(dest)?;

        let components = match self.flavor {
            Flavor::Ubuntu => "main,universe",
            Flavor::Debian => "main",
        };
        {
            let lock = debootstrap_lock(&cache);
            let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            ctx.runner.run(
                ctx.rep,
                &Cmd::new("debootstrap")
                    .arg("--variant=minbase")
                    .arg(format!("--arch={}", arch.deb()))
                    .arg(format!("--components={components}"))
                    .arg(format!("--cache-dir={}", cache.display()))
                    .arg(self.suite(ctx))
                    .path(dest)
                    .arg(self.mirror(ctx, arch)),
            )?;
        }

        fs::write(
            dest.join("etc/apt/sources.list"),
            self.sources_list(ctx, arch),
        )?;
        // Never start services inside the chroot.
        let policy = dest.join("usr/sbin/policy-rc.d");
        fs::write(&policy, "#!/bin/sh\nexit 101\n")?;
        set_mode(&policy, 0o755)?;
        if variant == "desktop" {
            let x11 = dest.join("etc/X11");
            fs::create_dir_all(&x11)?;
            fs::write(x11.join("default-display-manager"), "/usr/sbin/lightdm\n")?;
        }

        let ch = Chroot::enter(ctx.runner, ctx.rep, dest)?;
        ch.run("apt-get", &["update"])?;
        let kernel = self.kernel_package(ctx, arch);
        let grub = arch.info().grub_package.to_string();
        let mut pkgs: Vec<&str> = vec![
            "-y",
            "--no-install-recommends",
            "-o",
            "Dpkg::Options::=--force-confold",
            "install",
            "systemd-sysv",
            "systemd-resolved",
            "udev",
            "dbus",
            "kmod",
            "sudo",
            "iproute2",
            "initramfs-tools",
            "live-boot",
        ];
        pkgs.push(&kernel);
        pkgs.push(&grub);
        if arch.info().bios {
            pkgs.push("grub-pc-bin");
        }
        if variant == "desktop" {
            pkgs.extend_from_slice(DESKTOP_PACKAGES);
        }
        ch.run_with_env(
            "apt-get",
            &pkgs,
            &[("INITRD", "No"), ("DEBIAN_FRONTEND", "noninteractive")],
        )?;
        Ok(())
    }

    fn configure_live(&self, ctx: &Ctx, arch: Arch, variant: &str, rootfs: &Path) -> Result<()> {
        let opts = if variant == "desktop" {
            common::LiveSystemOpts::desktop("sudo", variant, Some("xfce"))
        } else {
            common::LiveSystemOpts::server("sudo")
        };
        common::configure_systemd_live_opts(ctx, arch, rootfs, &opts)
    }

    fn sync_packages(
        &self,
        ctx: &Ctx,
        arch: Arch,
        rootfs: &Path,
        packages: &[String],
    ) -> Result<SyncReport> {
        let mut report = SyncReport::default();
        if packages.is_empty() {
            return Ok(report);
        }
        let ch = Chroot::enter(ctx.runner, ctx.rep, rootfs)?;
        // The apt lists were removed when the base was finalised; refresh them.
        ch.run("apt-get", &["update"])?;
        for p in packages {
            let available = ch
                .capture("apt-cache", &["policy", p])
                .map(|o| {
                    o.lines()
                        .find(|l| l.trim_start().starts_with("Candidate:"))
                        .map(|l| !l.contains("(none)"))
                        .unwrap_or(false)
                })
                .unwrap_or(false);
            if available {
                report.installed.push(p.clone());
            } else {
                ctx.rep.emit(Event::Warning {
                    message: format!("package '{p}' is not available for {arch}; skipped"),
                });
                report.skipped.push(p.clone());
            }
        }
        if !report.installed.is_empty() {
            let mut args = vec!["-y", "--no-install-recommends", "install"];
            args.extend(report.installed.iter().map(|s| s.as_str()));
            ch.run_with_env(
                "apt-get",
                &args,
                &[("INITRD", "No"), ("DEBIAN_FRONTEND", "noninteractive")],
            )?;
        }
        Ok(report)
    }

    fn install_boot(
        &self,
        ctx: &Ctx,
        arch: Arch,
        rootfs: &Path,
        out: &Path,
    ) -> Result<BootArtifacts> {
        let boot = rootfs.join("boot");
        if boot.is_dir() {
            for entry in fs::read_dir(&boot)? {
                let p = entry?.path();
                if p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("initrd.img-"))
                {
                    let _ = fs::remove_file(&p);
                }
            }
        }
        {
            let ch = Chroot::enter(ctx.runner, ctx.rep, rootfs)?;
            ch.run("update-initramfs", &["-c", "-k", "all"])?;
            ch.run("apt-get", &["clean"])?;
        }
        let _ = fs::remove_dir_all(rootfs.join("var/lib/apt/lists"));
        let _ = fs::remove_file(rootfs.join("usr/sbin/policy-rc.d"));
        let newest = |prefix: &str| -> Result<std::path::PathBuf> {
            let mut found: Vec<_> = fs::read_dir(&boot)?
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(prefix))
                })
                .collect();
            found.sort();
            found
                .pop()
                .with_context(|| format!("no {prefix}* in {}", boot.display()))
        };
        let kernel_src = newest("vmlinuz-")?;
        let initrd_src = newest("initrd.img-")?;

        fs::create_dir_all(out)?;
        let kernel = out.join("vmlinuz");
        let initrd = out.join("initrd.img");
        fs::copy(&kernel_src, &kernel)?;
        fs::copy(&initrd_src, &initrd)?;

        BootArtifacts::from_rootfs(rootfs, arch, kernel, initrd)
    }

    fn live_cmdline(&self, target: &SystemTarget, persistence: Persistence) -> String {
        let media_dir = target.media_dir();
        let mut c = format!(
            "boot=live components live-media-path=/{media_dir} console=tty0 console={}",
            target.arch.serial_console()
        );
        match persistence {
            Persistence::DataOnly => {
                c.push_str(&format!(" persistence persistence-label={SHARED_LABEL}"))
            }
            Persistence::Full => c.push_str(&format!(
                " persistence persistence-label={SHARED_LABEL},{}",
                target.persist_label()
            )),
            Persistence::None | Persistence::Installed => {}
        }
        c
    }

    fn persistence_volumes(
        &self,
        persistence: Persistence,
        targets: &[SystemTarget],
    ) -> Vec<PersistVolume> {
        common::persistence_volumes(persistence, targets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::common::SERVER_DESKTOP_VARIANTS;

    #[test]
    fn cmdline_selects_media_dir_and_persistence() {
        let a = DebianFamily::ubuntu();
        let srv = SystemTarget {
            arch: Arch::Arm64,
            variant: SERVER_DESKTOP_VARIANTS[0],
            qualified: false,
        };
        let c = a.live_cmdline(&srv, Persistence::None);
        assert!(c.contains("live-media-path=/live-arm64"));
        assert!(c.contains("console=ttyAMA0"));
        assert!(!c.contains("persistence"));

        let dsk = SystemTarget {
            arch: Arch::Amd64,
            variant: SERVER_DESKTOP_VARIANTS[1],
            qualified: true,
        };
        let c = a.live_cmdline(&dsk, Persistence::Full);
        assert!(c.contains("live-media-path=/live-desktop-amd64"));
        assert!(c.contains("persistence-label=persistence,p-dsk-amd64"));
    }

    #[test]
    fn volumes_per_mode() {
        let a = DebianFamily::debian();
        let targets: Vec<SystemTarget> = Arch::ALL
            .into_iter()
            .map(|arch| SystemTarget {
                arch,
                variant: SERVER_DESKTOP_VARIANTS[0],
                qualified: false,
            })
            .collect();
        assert!(a
            .persistence_volumes(Persistence::None, &targets)
            .is_empty());
        assert_eq!(
            a.persistence_volumes(Persistence::DataOnly, &targets).len(),
            1
        );
        let full = a.persistence_volumes(Persistence::Full, &targets);
        assert_eq!(full.len(), 1 + targets.len());
        // /home must only be on the shared volume.
        assert!(full
            .iter()
            .filter(|v| v.conf.contains("/home"))
            .all(|v| v.arch.is_none()));
    }

    #[test]
    fn unpublished_architectures_fail_fast_with_a_reason() {
        let u = DebianFamily::ubuntu();
        let d = DebianFamily::debian();
        assert!(u.supports("noble", Arch::Riscv64).is_ok());
        assert!(u.supports("noble", Arch::Armhf).is_ok());
        assert!(u
            .supports("noble", Arch::I386)
            .unwrap_err()
            .to_string()
            .contains("i386"));
        assert!(d.supports("bookworm", Arch::I386).is_ok());
        assert!(d
            .supports("bookworm", Arch::Riscv64)
            .unwrap_err()
            .to_string()
            .contains("riscv64"));
        assert!(d.supports("trixie", Arch::Riscv64).is_ok());
        assert!(d
            .supports("trixie", Arch::Loongarch64)
            .unwrap_err()
            .to_string()
            .contains("alpine"));
    }

    #[test]
    fn mirrors_follow_the_architecture() {
        let spec = crate::spec::BuildSpec::new(
            "ubuntu",
            crate::spec::Output::Iso { path: "/x".into() },
            "/w".into(),
        );
        let ctx = Ctx {
            runner: &crate::runner::LocalRunner::default(),
            rep: &crate::event::NullReporter,
            spec: &spec,
        };
        let u = DebianFamily::ubuntu();
        assert!(u.mirror(&ctx, Arch::I386).contains("archive.ubuntu.com"));
        assert!(u.mirror(&ctx, Arch::Riscv64).contains("ports.ubuntu.com"));
        assert!(u.mirror(&ctx, Arch::Armhf).contains("ports.ubuntu.com"));
    }

    #[test]
    fn advertises_server_and_desktop_variants() {
        for ad in [DebianFamily::debian(), DebianFamily::ubuntu()] {
            assert_eq!(ad.default_variant(), "server");
            let ids: Vec<_> = ad.variants().iter().map(|v| v.id).collect();
            assert_eq!(ids, vec!["server", "desktop"]);
        }
    }
}
