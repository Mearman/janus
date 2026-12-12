//! Adapter for the Debian family (Debian, Ubuntu): debootstrap + apt +
//! live-boot for the live system and persistence.

use crate::adapter::{set_mode, BootArtifacts, Ctx, OsAdapter, PersistVolume, SyncReport};
use crate::arch::Arch;
use crate::chroot::Chroot;
use crate::event::Event;
use crate::host;
use crate::runner::Cmd;
use crate::spec::Persistence;
use anyhow::{bail, Context, Result};
use std::fs;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Flavor {
    Debian,
    Ubuntu,
}

pub struct DebianFamily {
    flavor: Flavor,
}

/// Label of the volume shared by every architecture.
pub const SHARED_LABEL: &str = "persistence";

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

    fn fetch_rootfs(&self, ctx: &Ctx, arch: Arch, dest: &Path) -> Result<()> {
        host::ensure_emulation(ctx.runner, ctx.rep, arch)?;
        let cache = ctx.spec.workdir.join("cache").join(self.id());
        fs::create_dir_all(&cache)?;
        // debootstrap refuses a relative --cache-dir, and the workdir may be given relatively.
        let cache = std::path::absolute(&cache)?;
        fs::create_dir_all(dest)?;

        let components = match self.flavor {
            Flavor::Ubuntu => "main,universe",
            Flavor::Debian => "main",
        };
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

        fs::write(
            dest.join("etc/apt/sources.list"),
            self.sources_list(ctx, arch),
        )?;
        // Never start services inside the chroot.
        let policy = dest.join("usr/sbin/policy-rc.d");
        fs::write(&policy, "#!/bin/sh\nexit 101\n")?;
        set_mode(&policy, 0o755)?;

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
        ch.run("apt-get", &pkgs)?;
        Ok(())
    }

    fn configure_live(&self, ctx: &Ctx, arch: Arch, rootfs: &Path) -> Result<()> {
        fs::write(rootfs.join("etc/hostname"), "janus\n")?;
        fs::write(
            rootfs.join("etc/hosts"),
            "127.0.0.1 localhost\n127.0.1.1 janus\n",
        )?;

        // DHCP on any wired interface via systemd-networkd.
        let net = rootfs.join("etc/systemd/network");
        fs::create_dir_all(&net)?;
        fs::write(
            net.join("20-wired.network"),
            "[Match]\nName=en* eth*\n\n[Network]\nDHCP=yes\n",
        )?;

        let ch = Chroot::enter(ctx.runner, ctx.rep, rootfs)?;
        if ch.run("id", &["user"]).is_err() {
            ch.run("useradd", &["-m", "-s", "/bin/bash", "-G", "sudo", "user"])?;
        }
        ch.run("sh", &["-c", "echo 'user:live' | chpasswd"])?;
        fs::write(
            rootfs.join("etc/sudoers.d/90-janus"),
            "user ALL=(ALL) NOPASSWD:ALL\n",
        )?;
        set_mode(&rootfs.join("etc/sudoers.d/90-janus"), 0o440)?;
        ch.run(
            "systemctl",
            &[
                "enable",
                "systemd-networkd.service",
                "systemd-resolved.service",
            ],
        )?;

        // Auto-login on the serial console the hypervisor/firmware exposes.
        let getty = rootfs.join(format!(
            "etc/systemd/system/serial-getty@{}.service.d",
            arch.serial_console()
        ));
        fs::create_dir_all(&getty)?;
        fs::write(
            getty.join("autologin.conf"),
            "[Service]\nExecStart=\nExecStart=-/sbin/agetty --autologin user --noclear --keep-baud 115200,38400,9600 %I $TERM\n",
        )?;

        if ctx.spec.selftest {
            install_selftest(rootfs)?;
            ch.run("systemctl", &["enable", "janus-selftest.service"])?;
        }
        Ok(())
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
            ch.run("apt-get", &args)?;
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
        {
            let ch = Chroot::enter(ctx.runner, ctx.rep, rootfs)?;
            ch.run("update-initramfs", &["-u", "-k", "all"])?;
            ch.run("apt-get", &["clean"])?;
        }
        let _ = fs::remove_dir_all(rootfs.join("var/lib/apt/lists"));
        let _ = fs::remove_file(rootfs.join("usr/sbin/policy-rc.d"));

        let boot = rootfs.join("boot");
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

        let modules = rootfs.join("usr/lib/grub").join(arch.grub_platform());
        if !modules.is_dir() {
            bail!(
                "GRUB modules for {} missing at {}",
                arch.grub_platform(),
                modules.display()
            );
        }
        Ok(BootArtifacts {
            kernel,
            initrd,
            grub_modules: modules,
        })
    }

    // Debian 12's 6.1 arm64 kernel hangs before its first message under QEMU's `max` CPU, and boots under a fixed Cortex-A72.
    fn qemu_cpu(&self, arch: Arch) -> Option<&'static str> {
        (self.flavor == Flavor::Debian && arch == Arch::Arm64).then_some("cortex-a72")
    }

    fn live_cmdline(&self, arch: Arch, media_dir: &str, persistence: Persistence) -> String {
        let mut c = format!(
            "boot=live components live-media-path=/{media_dir} console=tty0 console={}",
            arch.serial_console()
        );
        match persistence {
            Persistence::DataOnly => {
                c.push_str(&format!(" persistence persistence-label={SHARED_LABEL}"))
            }
            Persistence::Full => c.push_str(&format!(
                " persistence persistence-label={SHARED_LABEL},{}",
                arch_label(arch)
            )),
            Persistence::None | Persistence::Installed => {}
        }
        c
    }

    fn persistence_volumes(&self, persistence: Persistence, archs: &[Arch]) -> Vec<PersistVolume> {
        let shared = PersistVolume {
            label: SHARED_LABEL.into(),
            arch: None,
            conf_name: "persistence.conf".into(),
            conf: "/home\n".into(),
        };
        match persistence {
            Persistence::None | Persistence::Installed => vec![],
            Persistence::DataOnly => vec![shared],
            Persistence::Full => {
                let mut v = vec![shared];
                for &a in archs {
                    v.push(PersistVolume {
                        label: arch_label(a),
                        arch: Some(a),
                        conf_name: "persistence.conf".into(),
                        // Per-architecture system directories; /home is shared.
                        conf: "/etc union\n/usr union\n/var union\n/opt union\n".into(),
                    });
                }
                v
            }
        }
    }
}

/// Label of the per-architecture persistence volume.
pub fn arch_label(arch: Arch) -> String {
    format!("persist-{}", arch.deb())
}

/// Boot-time self-test: prints markers on the console so a harness can check
/// which architecture booted and whether `/home` is shared.
fn install_selftest(rootfs: &Path) -> Result<()> {
    let script = rootfs.join("usr/local/sbin/janus-selftest");
    fs::create_dir_all(script.parent().unwrap())?;
    fs::write(
        &script,
        r#"#!/bin/sh
# Prints machine-readable markers on the console.
f=/home/user/janus-test.txt
arch=$(uname -m)
if [ ! -e "$f" ]; then
    echo "written-on-$arch" > "$f" 2>/dev/null && chown user:user "$f" 2>/dev/null
fi
# System-level marker: lives in /etc, which a per-architecture overlay may persist.
g=/etc/janus-sysfile
[ -e "$g" ] || echo "sys-written-on-$arch" > "$g" 2>/dev/null
# The harness stops the VM abruptly, so flush before reporting.
sync
{
    echo "JANUS-BOOT-OK arch=$arch"
    echo "JANUS-HOME-SOURCE: $(findmnt -no SOURCE,FSTYPE /home 2>/dev/null | tr '\n' ' ')"
    echo "JANUS-HOME-FILE: $(cat "$f" 2>/dev/null)"
    echo "JANUS-SYS-FILE: $(cat "$g" 2>/dev/null)"
    echo "JANUS-ROOT-FS: $(findmnt -no FSTYPE /usr 2>/dev/null | tr '\n' ' ')"
    echo "JANUS-ETC-FS: $(findmnt -no FSTYPE /etc 2>/dev/null | tr '\n' ' ')"
    echo "JANUS-DONE"
} > /dev/console 2>&1
"#,
    )?;
    set_mode(&script, 0o755)?;
    fs::write(
        rootfs.join("etc/systemd/system/janus-selftest.service"),
        "[Unit]\nDescription=janus self-test markers\nAfter=local-fs.target home.mount\nWants=home.mount\n\n[Service]\nType=oneshot\nExecStart=/usr/local/sbin/janus-selftest\n\n[Install]\nWantedBy=multi-user.target\n",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_debian_arm64_overrides_the_qemu_cpu() {
        let debian = crate::adapters::get("debian").unwrap();
        for arch in Arch::ALL {
            let want = (arch == Arch::Arm64).then_some("cortex-a72");
            assert_eq!(debian.qemu_cpu(arch), want, "{arch}");
        }
        for id in ["ubuntu", "alpine"] {
            let ad = crate::adapters::get(id).unwrap();
            assert!(Arch::ALL.iter().all(|a| ad.qemu_cpu(*a).is_none()), "{id}");
        }
    }

    #[test]
    fn cmdline_selects_media_dir_and_persistence() {
        let a = DebianFamily::ubuntu();
        let c = a.live_cmdline(Arch::Arm64, "live-arm64", Persistence::None);
        assert!(c.contains("live-media-path=/live-arm64"));
        assert!(c.contains("console=ttyAMA0"));
        assert!(!c.contains("persistence"));
        let c = a.live_cmdline(Arch::Amd64, "live-amd64", Persistence::Full);
        assert!(c.contains("persistence-label=persistence,persist-amd64"));
    }

    #[test]
    fn volumes_per_mode() {
        let a = DebianFamily::debian();
        assert!(a
            .persistence_volumes(Persistence::None, &Arch::ALL)
            .is_empty());
        assert_eq!(
            a.persistence_volumes(Persistence::DataOnly, &Arch::ALL)
                .len(),
            1
        );
        let full = a.persistence_volumes(Persistence::Full, &Arch::ALL);
        assert_eq!(full.len(), 1 + Arch::ALL.len());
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
}
