//! Adapter for Alpine Linux: `apk` bootstrap, OpenRC, and a small custom
//! initramfs (`alpine_init.sh`) that provides the squashfs + overlay +
//! persistence behaviour Debian gets from live-boot.
//!
//! Implements the unchanged [`OsAdapter`] trait: nothing in `core` knows about
//! Alpine.

use crate::adapter::{
    set_mode, BootArtifacts, Ctx, OsAdapter, PersistVolume, SyncReport, SystemTarget, VariantInfo,
};
use crate::adapters::common::{self, HostCa};
use crate::arch::Arch;
use crate::chroot::Chroot;
use crate::event::Event;
use crate::host;
use crate::runner::Cmd;
use crate::spec::Persistence;
use anyhow::{bail, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

const ALPINE_INIT_TEMPLATE: &str = include_str!("alpine_init.sh");
const DEFAULT_MIRROR: &str = "https://dl-cdn.alpinelinux.org/alpine";
/// mkinitfs features: the base system plus what the init script needs to find
/// and mount the medium (squashfs, overlay, ext4, vfat, optical, USB, virtio...).
const INITRAMFS_FEATURES: &str = "ata base cdrom ext4 nvme scsi squashfs usb vfat virtio";

fn render_init_script() -> String {
    ALPINE_INIT_TEMPLATE.replace("# @LIVE_INIT@", common::LIVE_INIT_SH)
}

pub struct Alpine;

impl Alpine {
    fn release(&self, ctx: &Ctx) -> String {
        ctx.spec
            .suite
            .clone()
            .unwrap_or_else(|| self.default_suite().to_string())
    }

    fn mirror(&self, ctx: &Ctx) -> String {
        ctx.spec
            .mirror
            .clone()
            .unwrap_or_else(|| DEFAULT_MIRROR.to_string())
    }

    fn repo_base(&self, ctx: &Ctx) -> String {
        format!(
            "{}/{}",
            self.mirror(ctx).trim_end_matches('/'),
            self.release(ctx)
        )
    }

    fn kernel(&self, ctx: &Ctx) -> String {
        ctx.spec
            .kernel_package
            .clone()
            .unwrap_or_else(|| "linux-lts".into())
    }
}

/// Version of `package` in the text of an `APKINDEX`.
pub fn find_package_version(index: &str, package: &str) -> Option<String> {
    for stanza in index.split("\n\n") {
        let mut name = None;
        let mut version = None;
        for line in stanza.lines() {
            if let Some(v) = line.strip_prefix("P:") {
                name = Some(v.trim());
            } else if let Some(v) = line.strip_prefix("V:") {
                version = Some(v.trim());
            }
        }
        if name == Some(package) {
            return version.map(String::from);
        }
    }
    None
}

fn apk_arch(arch: Arch) -> &'static str {
    arch.apk()
}

/// Download and unpack `package` (a `.apk`, which is a gzip'd tar) for `arch`
/// into `dest`, using `cache` for the download.
fn fetch_apk(
    ctx: &Ctx,
    repo: &str,
    arch: &str,
    package: &str,
    cache: &Path,
    dest: &Path,
) -> Result<()> {
    let index_url = format!("{repo}/main/{arch}/APKINDEX.tar.gz");
    let index = ctx.runner.capture(
        ctx.rep,
        &Cmd::new("sh").args([
            "-c",
            "curl -fsSL \"$1\" | tar -xzO APKINDEX 2>/dev/null",
            "sh",
            &index_url,
        ]),
    )?;
    let version = find_package_version(&index, package)
        .with_context(|| format!("{package} not found in {index_url}"))?;
    let file = cache.join(format!("{package}-{version}-{arch}.apk"));
    if !file.exists() {
        let tmp = cache.join(format!("{package}-{version}-{arch}.apk.part"));
        ctx.runner.run(
            ctx.rep,
            &Cmd::new("curl")
                .args(["-fsSL", "-o"])
                .path(&tmp)
                .arg(format!("{repo}/main/{arch}/{package}-{version}.apk")),
        )?;
        fs::rename(&tmp, &file)?;
    }
    fs::create_dir_all(dest)?;
    // `.apk` files carry an `APK-TOOLS.checksum.*` pax extended header that GNU tar does not know and
    // reports once per member; `no-unknown-keyword` silences exactly that warning class.
    ctx.runner.run(
        ctx.rep,
        &Cmd::new("tar")
            .arg("--warning=no-unknown-keyword")
            .arg("-xzf")
            .path(&file)
            .arg("-C")
            .path(dest),
    )
}

const DESKTOP_PACKAGES: &[&str] = &[
    "eudev",
    "udev-init-scripts",
    "dbus",
    "elogind",
    "xorg-server",
    "xf86-input-libinput",
    "xf86-video-fbdev",
    "mesa-dri-gallium",
    "xfce4",
    "xfce4-terminal",
    "lightdm",
    "lightdm-gtk-greeter",
    "adwaita-icon-theme",
    "font-dejavu",
    "networkmanager",
];

impl OsAdapter for Alpine {
    fn id(&self) -> &'static str {
        "alpine"
    }

    fn variants(&self) -> &'static [VariantInfo] {
        common::SERVER_DESKTOP_VARIANTS
    }

    fn default_suite(&self) -> &'static str {
        "v3.25"
    }

    fn required_tools(&self) -> &'static [&'static str] {
        &["curl", "tar"]
    }

    fn squashfs_compression(&self, arch: Arch) -> &'static [&'static str] {
        match arch {
            // Alpine's loongarch64 kernel is built without squashfs zstd support.
            Arch::Loongarch64 => &["-comp", "gzip"],
            _ => &["-comp", "zstd", "-Xcompression-level", "6"],
        }
    }

    fn cache_key(&self) -> String {
        // The initramfs embeds these scripts, so a change must rebuild cached systems.
        common::fnv1a_hex(&[common::LIVE_INIT_SH, ALPINE_INIT_TEMPLATE])
    }

    fn fetch_rootfs(&self, ctx: &Ctx, arch: Arch, variant: &str, dest: &Path) -> Result<()> {
        host::ensure_emulation(ctx.runner, ctx.rep, arch)?;
        let host_arch = host::host_arch().context("unsupported host architecture")?;
        let repo = self.repo_base(ctx);
        let cache = ctx
            .spec
            .workdir
            .join("cache")
            .join("alpine")
            .join(arch.name());
        fs::create_dir_all(&cache)?;

        // The static apk runs natively on the host and installs for any architecture.
        let tools = cache.join(format!("apk-tools-{}", host_arch.apk()));
        let keys = cache.join(format!("keys-{}", arch.apk()));
        {
            static APK_CACHE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _cache_guard = APK_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            if !tools.join("sbin/apk.static").exists() {
                let _ = fs::remove_dir_all(&tools);
                fetch_apk(
                    ctx,
                    &repo,
                    apk_arch(host_arch),
                    "apk-tools-static",
                    &cache,
                    &tools,
                )?;
            }
            if !keys.exists() {
                fetch_apk(ctx, &repo, apk_arch(arch), "alpine-keys", &cache, &keys)?;
            }
        }

        // apk reads trusted keys from inside the target root.
        let key_dir = dest.join("etc/apk/keys");
        fs::create_dir_all(&key_dir)?;
        let arch_keys = keys.join("usr/share/apk/keys").join(arch.apk());
        for e in
            fs::read_dir(&arch_keys).with_context(|| format!("reading {}", arch_keys.display()))?
        {
            let p = e?.path();
            if p.extension().is_some_and(|x| x == "pub") {
                fs::copy(&p, key_dir.join(p.file_name().unwrap()))?;
            }
        }
        fs::write(
            dest.join("etc/apk/repositories"),
            format!("{repo}/main\n{repo}/community\n"),
        )?;
        // Alpine v3.25's grub trigger invokes update-grub/grub-probe, which fails in an
        // offline rootfs or live overlay; Janus generates its own GRUB config in layout.rs.
        fs::write(dest.join("etc/update-grub.conf"), "disable_trigger=1\n")?;

        let kernel = self.kernel(ctx);
        let grub = "grub-efi".to_string();
        ctx.runner.run(
            ctx.rep,
            &Cmd::new(tools.join("sbin/apk.static").to_string_lossy())
                .arg("--root")
                .path(dest)
                .args(["--arch", arch.apk(), "--initdb", "--no-cache", "-X"])
                .arg(format!("{repo}/main"))
                .arg("-X")
                .arg(format!("{repo}/community"))
                .args([
                    "add",
                    "alpine-base",
                    "mkinitfs",
                    "e2fsprogs",
                    "squashfs-tools",
                ])
                .arg(&kernel)
                .arg(&grub)
                .args(if arch.info().bios {
                    vec!["grub-bios"]
                } else {
                    vec![]
                })
                .args(if variant == "desktop" {
                    DESKTOP_PACKAGES.to_vec()
                } else {
                    Vec::new()
                }),
        )?;
        Ok(())
    }

    fn configure_live(&self, ctx: &Ctx, arch: Arch, variant: &str, rootfs: &Path) -> Result<()> {
        fs::write(rootfs.join("etc/hostname"), "janus\n")?;
        common::write_janus_variant(rootfs, variant)?;
        let interfaces = if variant == "desktop" {
            // NetworkManager manages wired DHCP on desktop images.
            "auto lo\niface lo inet loopback\n"
        } else {
            "auto lo\niface lo inet loopback\n\nauto eth0\niface eth0 inet dhcp\n"
        };
        fs::write(rootfs.join("etc/network/interfaces"), interfaces)?;
        // Consoles for serial and virtual terminals.
        let tty = arch.serial_console();
        let inittab = fs::read_to_string(rootfs.join("etc/inittab")).unwrap_or_default();
        let line = format!("{tty}::respawn:/sbin/getty -L 115200 {tty} vt100");
        if !inittab.contains(&line) {
            fs::write(
                rootfs.join("etc/inittab"),
                format!("{}\n{line}\n", inittab.trim_end()),
            )?;
        }

        let init_dir = rootfs.join("usr/share/janus");
        fs::create_dir_all(&init_dir)?;
        fs::write(init_dir.join("init"), render_init_script())?;
        set_mode(&init_dir.join("init"), 0o755)?;

        let ch = Chroot::enter(ctx.runner, ctx.rep, rootfs)?;
        let mut services: Vec<(&str, &str)> = if variant == "desktop" {
            vec![
                ("devfs", "sysinit"),
                ("dmesg", "sysinit"),
                ("udev", "sysinit"),
                ("udev-trigger", "sysinit"),
                ("udev-settle", "sysinit"),
                ("hwdrivers", "sysinit"),
            ]
        } else {
            vec![
                ("devfs", "sysinit"),
                ("dmesg", "sysinit"),
                ("mdev", "sysinit"),
                ("hwdrivers", "sysinit"),
            ]
        };
        services.extend_from_slice(&[
            ("modules", "boot"),
            ("sysctl", "boot"),
            ("hostname", "boot"),
            ("bootmisc", "boot"),
            ("syslog", "boot"),
            ("networking", "boot"),
            ("mount-ro", "shutdown"),
            ("killprocs", "shutdown"),
        ]);
        if variant == "desktop" {
            services.extend_from_slice(&[
                ("dbus", "default"),
                ("elogind", "default"),
                ("networkmanager", "default"),
                ("lightdm", "default"),
            ]);
        }
        for (svc, level) in services {
            // Adding an already-added service is not an error worth failing on.
            let _ = ch.run("rc-update", &["add", svc, level]);
        }
        if ch.run("id", &["user"]).is_err() {
            ch.run("adduser", &["-D", "-s", "/bin/sh", "user"])?;
        }
        ch.run("sh", &["-c", "echo 'user:live' | chpasswd"])?;
        if variant == "desktop" {
            for grp in ["video", "input", "audio", "netdev"] {
                let _ = ch.run("addgroup", &["user", grp]);
            }
            common::configure_lightdm_autologin(rootfs, "user", Some("xfce"))?;
        }

        if ctx.spec.selftest {
            let dir = rootfs.join("etc/local.d");
            fs::create_dir_all(&dir)?;
            fs::write(dir.join("janus-selftest.start"), SELFTEST)?;
            set_mode(&dir.join("janus-selftest.start"), 0o755)?;
            let _ = ch.run("rc-update", &["add", "local", "default"]);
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
        // A fresh Alpine root has no CA store, so `apk` over HTTPS fails behind a proxy
        // or on a network with its own CA. Lend it the host's bundle for this step only.
        let ca = HostCa::lend(rootfs);
        ca.run(&ch, "apk", &["update"])?;
        for p in packages {
            // `apk search -e` prints the package name only if it exists for this architecture.
            let found = ch
                .capture("apk", &["search", "-e", p])
                .map(|o| o.lines().any(|l| !l.trim().is_empty()))
                .unwrap_or(false);
            if found {
                report.installed.push(p.clone());
            } else {
                ctx.rep.emit(Event::Warning {
                    message: format!("package '{p}' is not available for {arch}; skipped"),
                });
                report.skipped.push(p.clone());
            }
        }
        if !report.installed.is_empty() {
            let mut args = vec!["add", "--no-cache"];
            args.extend(report.installed.iter().map(|s| s.as_str()));
            ca.run(&ch, "apk", &args)?;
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
            // Our own initramfs, built against the installed kernel's modules.
            let version = ch.capture("sh", &["-c", "ls /lib/modules | head -n1"])?;
            let version = version.trim();
            if version.is_empty() {
                bail!("no kernel modules found in the {arch} system");
            }
            ch.run(
                "mkinitfs",
                &[
                    "-i",
                    "/usr/share/janus/init",
                    "-F",
                    INITRAMFS_FEATURES,
                    "-o",
                    "/boot/initramfs-janus",
                    version,
                ],
            )?;
        }
        let boot = rootfs.join("boot");
        let kernel_src = first_with_prefix(&boot, "vmlinuz-")?;
        let initrd_src = boot.join("initramfs-janus");
        if !initrd_src.exists() {
            bail!("mkinitfs did not produce {}", initrd_src.display());
        }
        fs::create_dir_all(out)?;
        let kernel = out.join("vmlinuz");
        let initrd = out.join("initrd.img");
        fs::copy(&kernel_src, &kernel)?;
        common::unpack_zboot(ctx, arch, &kernel)?;
        fs::copy(&initrd_src, &initrd)?;
        BootArtifacts::from_rootfs(rootfs, arch, kernel, initrd)
    }

    fn live_cmdline(&self, target: &SystemTarget, persistence: Persistence) -> String {
        common::janus_live_cmdline(target, persistence, &[])
    }

    fn persistence_volumes(
        &self,
        persistence: Persistence,
        targets: &[SystemTarget],
    ) -> Vec<PersistVolume> {
        common::persistence_volumes(persistence, targets)
    }
}

fn first_with_prefix(dir: &Path, prefix: &str) -> Result<PathBuf> {
    let mut found: Vec<_> = fs::read_dir(dir)?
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
        .with_context(|| format!("no {prefix}* in {}", dir.display()))
}

/// Prints the same markers as the systemd self-test, using only busybox tools.
const SELFTEST: &str = r#"#!/bin/sh
f=/home/user/janus-test.txt
g=/etc/janus-sysfile
arch=$(uname -m)
mnt() { awk -v m="$1" '$2==m {print $1" "$3}' /proc/mounts | tail -n1; }
if [ ! -e "$f" ]; then
    echo "written-on-$arch" > "$f" 2>/dev/null && chown user:user "$f" 2>/dev/null
fi
[ -e "$g" ] || echo "sys-written-on-$arch" > "$g" 2>/dev/null
variant=default
[ -r /etc/janus-variant ] && variant=$(cat /etc/janus-variant 2>/dev/null)
osv=$(. /etc/os-release 2>/dev/null && printf '%s' "${PRETTY_NAME:-unknown}")
layers=""
for pair in "/.janus-shared:common" "/.janus-shared-arch:arch" "/.janus-shared-variant:variant"; do
    p=${pair%%:*}; n=${pair##*:}
    [ -e "$p" ] && layers="${layers:+$layers,}$n"
done
sync
{
    echo "JANUS-BOOT-OK arch=$arch"
    echo "JANUS-VARIANT: $variant"
    echo "JANUS-OS-VERSION: $osv"
    echo "JANUS-HOME-SOURCE: $(mnt /home)"
    echo "JANUS-HOME-FILE: $(cat "$f" 2>/dev/null)"
    echo "JANUS-SYS-FILE: $(cat "$g" 2>/dev/null)"
    echo "JANUS-ROOT-FS: $(mnt /usr)"
    echo "JANUS-ETC-FS: $(mnt /etc)"
    if [ -n "$layers" ]; then
        echo "JANUS-SHARED-LAYER: yes"
        echo "JANUS-SHARED-LAYERS: $layers"
    else
        echo "JANUS-SHARED-LAYER: no"
        echo "JANUS-SHARED-LAYERS: none"
    fi
    echo "JANUS-DONE"
} > /dev/console 2>&1
"#;

#[cfg(test)]
mod tests {
    use super::*;

    const INDEX: &str = "C:abc\nP:alpine-base\nV:3.25.0-r0\nA:x86_64\n\nC:def\nP:apk-tools-static\nV:3.0.12-r0\nA:x86_64\n\nC:ghi\nP:apk-tools\nV:3.0.12-r0\n";

    #[test]
    fn finds_exact_package_versions() {
        assert_eq!(
            find_package_version(INDEX, "apk-tools-static").as_deref(),
            Some("3.0.12-r0")
        );
        assert_eq!(
            find_package_version(INDEX, "alpine-base").as_deref(),
            Some("3.25.0-r0")
        );
        assert_eq!(
            find_package_version(INDEX, "apk"),
            None,
            "no prefix matches"
        );
        assert_eq!(find_package_version("", "x"), None);
    }

    #[test]
    fn cmdline_uses_janus_parameters_and_the_shared_label_scheme() {
        let a = Alpine;
        assert_eq!(a.variants().len(), 2);
        let targets =
            SystemTarget::resolve_all(&a, "v3.25", &[], &[Arch::Amd64, Arch::Arm64]).unwrap();
        let c = a.live_cmdline(&targets[1], Persistence::Full);
        assert!(c.contains("janus.media=/live-arm64"));
        assert!(c.contains("janus.persist=persistence,persist-arm64"));
        assert!(c.contains("console=ttyAMA0"));
        assert!(!a
            .live_cmdline(&targets[0], Persistence::None)
            .contains("persist"));
    }

    #[test]
    fn persistence_volumes_match_the_debian_scheme() {
        // Same labels and config format as the Debian adapter, so the disk
        // layouts built by core work unchanged.
        let a = Alpine;
        let d = crate::adapters::get("debian").unwrap();
        let targets = SystemTarget::resolve_all(&a, "v3.25", &[], &Arch::ALL).unwrap();
        let multi = SystemTarget::resolve_all(
            &a,
            "v3.25",
            &["server".into(), "desktop".into()],
            &Arch::ALL,
        )
        .unwrap();
        for mode in [
            Persistence::None,
            Persistence::DataOnly,
            Persistence::Full,
            Persistence::Installed,
        ] {
            assert_eq!(
                a.persistence_volumes(mode, &targets),
                d.persistence_volumes(mode, &targets),
                "{mode:?}"
            );
            assert_eq!(
                a.persistence_volumes(mode, &multi),
                d.persistence_volumes(mode, &multi),
                "{mode:?} multi"
            );
        }
    }

    #[test]
    fn init_script_is_valid_posix_sh_and_handles_each_mode() {
        let script = render_init_script();
        let dir = std::env::temp_dir().join(format!("janus-init-check-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("init");
        std::fs::write(&p, &script).unwrap();
        let ok = std::process::Command::new("sh")
            .arg("-n")
            .arg(&p)
            .status()
            .unwrap()
            .success();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(ok, "init script has a syntax error");
        for needle in [
            "janus.media=",
            "janus.persist=",
            "LABEL=",
            "switch_root",
            "union",
            "persistence.conf",
        ] {
            assert!(script.contains(needle), "init script lacks {needle}");
        }
        assert!(!script.contains("[["), "bashism in an ash script");
    }

    #[test]
    fn selftest_prints_the_markers_the_harness_checks() {
        for m in [
            "JANUS-BOOT-OK",
            "JANUS-VARIANT",
            "JANUS-OS-VERSION",
            "JANUS-HOME-SOURCE",
            "JANUS-HOME-FILE",
            "JANUS-SYS-FILE",
            "JANUS-SHARED-LAYER",
            "JANUS-SHARED-LAYERS",
            "JANUS-DONE",
        ] {
            assert!(SELFTEST.contains(m));
        }
    }

    #[test]
    fn cache_key_tracks_the_embedded_init_script() {
        let k = Alpine.cache_key();
        assert!(k.starts_with("init-") && k.len() > 8);
        assert_eq!(k, Alpine.cache_key());
        assert!(crate::adapters::get("ubuntu")
            .unwrap()
            .cache_key()
            .is_empty());
    }
}
