//! Adapter for Alpine Linux: `apk` bootstrap, OpenRC, and a small custom
//! initramfs (`alpine_init.sh`) that provides the squashfs + overlay +
//! persistence behaviour Debian gets from live-boot.
//!
//! Implements the unchanged [`OsAdapter`] trait: nothing in `core` knows about
//! Alpine.

use crate::adapter::{set_mode, BootArtifacts, Ctx, OsAdapter, PersistVolume, SyncReport};
use crate::arch::Arch;
use crate::chroot::Chroot;
use crate::event::Event;
use crate::host;
use crate::runner::Cmd;
use crate::spec::Persistence;
use anyhow::{bail, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

const INIT_SCRIPT: &str = include_str!("alpine_init.sh");
const SHARED_LABEL: &str = "persistence";
const DEFAULT_MIRROR: &str = "https://dl-cdn.alpinelinux.org/alpine";
/// mkinitfs features: the base system plus what the init script needs to find
/// and mount the medium (squashfs, overlay, ext4, vfat, optical, USB, virtio...).
const INITRAMFS_FEATURES: &str = "ata base cdrom ext4 nvme scsi squashfs usb vfat virtio";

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

impl OsAdapter for Alpine {
    fn id(&self) -> &'static str {
        "alpine"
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
        // The initramfs embeds this script, so a change must rebuild cached systems.
        let h = INIT_SCRIPT.bytes().fold(0xcbf29ce484222325u64, |h, b| {
            (h ^ b as u64).wrapping_mul(0x100000001b3)
        });
        format!("init-{h:016x}")
    }

    fn fetch_rootfs(&self, ctx: &Ctx, arch: Arch, dest: &Path) -> Result<()> {
        host::ensure_emulation(ctx.runner, ctx.rep, arch)?;
        let host_arch = host::host_arch().context("unsupported host architecture")?;
        let repo = self.repo_base(ctx);
        let cache = ctx.spec.workdir.join("cache").join("alpine");
        fs::create_dir_all(&cache)?;

        // The static apk runs natively on the host and installs for any architecture.
        let tools = cache.join(format!("apk-tools-{}", host_arch.apk()));
        let keys = cache.join(format!("keys-{}", arch.apk()));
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
                }),
        )?;
        Ok(())
    }

    fn configure_live(&self, ctx: &Ctx, arch: Arch, rootfs: &Path) -> Result<()> {
        fs::write(rootfs.join("etc/hostname"), "janus\n")?;
        fs::write(
            rootfs.join("etc/network/interfaces"),
            "auto lo\niface lo inet loopback\n\nauto eth0\niface eth0 inet dhcp\n",
        )?;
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
        fs::write(init_dir.join("init"), INIT_SCRIPT)?;
        set_mode(&init_dir.join("init"), 0o755)?;

        let ch = Chroot::enter(ctx.runner, ctx.rep, rootfs)?;
        for (svc, level) in [
            ("devfs", "sysinit"),
            ("dmesg", "sysinit"),
            ("mdev", "sysinit"),
            ("hwdrivers", "sysinit"),
            ("modules", "boot"),
            ("sysctl", "boot"),
            ("hostname", "boot"),
            ("bootmisc", "boot"),
            ("syslog", "boot"),
            ("networking", "boot"),
            ("mount-ro", "shutdown"),
            ("killprocs", "shutdown"),
        ] {
            // Adding an already-added service is not an error worth failing on.
            let _ = ch.run("rc-update", &["add", svc, level]);
        }
        if ch.run("id", &["user"]).is_err() {
            ch.run("adduser", &["-D", "-s", "/bin/sh", "user"])?;
        }
        ch.run("sh", &["-c", "echo 'user:live' | chpasswd"])?;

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
        ca.apk(&ch, &["update"])?;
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
            ca.apk(&ch, &args)?;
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
        unpack_zboot(ctx, arch, &kernel)?;
        fs::copy(&initrd_src, &initrd)?;
        BootArtifacts::from_rootfs(rootfs, arch, kernel, initrd)
    }

    fn live_cmdline(&self, arch: Arch, media_dir: &str, persistence: Persistence) -> String {
        let mut c = format!(
            "janus.media=/{media_dir} console=tty0 console={}",
            arch.serial_console()
        );
        match persistence {
            Persistence::DataOnly => c.push_str(&format!(" janus.persist={SHARED_LABEL}")),
            Persistence::Full => c.push_str(&format!(
                " janus.persist={SHARED_LABEL},persist-{}",
                arch.deb()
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
                        label: format!("persist-{}", a.deb()),
                        arch: Some(a),
                        conf_name: "persistence.conf".into(),
                        conf: "/etc union\n/usr union\n/var union\n/opt union\n".into(),
                    });
                }
                v
            }
        }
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

/// Marker at offset 4 of a Linux EFI "zboot" kernel: a PE stub whose payload is the real kernel, compressed.
const ZBOOT_MAGIC: &[u8; 4] = b"zimg";
/// Offset of the `ARM\x64` magic inside an uncompressed arm64 kernel image (other architectures use other magics).
const ARM64_IMAGE_MAGIC_AT: usize = 56;

/// Where the compressed payload of a zboot kernel sits and how it is compressed.
#[derive(Debug, PartialEq, Eq)]
struct Zboot {
    offset: usize,
    size: usize,
    compression: String,
}

/// Read the zboot header of `image` (offset and size of the payload as little-endian u32s at 8 and 12,
/// the compression name at 24), or `None` when `image` is not a zboot kernel or its header is inconsistent.
fn zboot_header(image: &[u8]) -> Option<Zboot> {
    if image.len() < 56 || &image[..2] != b"MZ" || &image[4..8] != ZBOOT_MAGIC {
        return None;
    }
    let word =
        |at: usize| u32::from_le_bytes(image[at..at + 4].try_into().expect("4 bytes")) as usize;
    let (offset, size) = (word(8), word(12));
    if offset.checked_add(size)? > image.len() {
        return None;
    }
    let name = &image[24..56];
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    Some(Zboot {
        offset,
        size,
        compression: String::from_utf8_lossy(&name[..end]).into_owned(),
    })
}

/// Replace a zboot kernel at `kernel` with the plain image inside it.
///
/// Alpine's arm64 kernel is a zboot image, which GRUB's EFI loader cannot start (it reports `cannot load image`),
/// while the uncompressed image is the format it loads. A kernel that is not zboot is left as it is.
fn unpack_zboot(ctx: &Ctx, arch: Arch, kernel: &Path) -> Result<()> {
    let image = fs::read(kernel)?;
    let Some(z) = zboot_header(&image) else {
        return Ok(());
    };
    let tool = match z.compression.as_str() {
        "gzip" => "gzip -dc",
        "zstd" => "zstd -dc",
        "xz" => "xz -dc",
        "lzma" => "xz --format=lzma -dc",
        other => bail!(
            "zboot kernel {} uses unsupported compression {other:?}",
            kernel.display()
        ),
    };
    let payload = kernel.with_extension("zboot");
    fs::write(&payload, &image[z.offset..z.offset + z.size])?;
    let plain = kernel.with_extension("plain");
    ctx.runner.run(
        ctx.rep,
        &Cmd::new("sh")
            .args(["-c", &format!("{tool} \"$1\" > \"$2\""), "sh"])
            .path(&payload)
            .path(&plain),
    )?;
    let out = fs::read(&plain)?;
    // An arm64 image carries its own magic; for the other architectures the check is that the result is
    // a non-empty image and not itself another zboot wrapper.
    let valid = match arch {
        Arch::Arm64 => out.get(ARM64_IMAGE_MAGIC_AT..ARM64_IMAGE_MAGIC_AT + 4) == Some(b"ARM\x64"),
        _ => !out.is_empty() && zboot_header(&out).is_none(),
    };
    if !valid {
        bail!(
            "{} did not unpack to a {arch} kernel image",
            kernel.display()
        );
    }
    fs::rename(&plain, kernel)?;
    fs::remove_file(&payload)?;
    Ok(())
}

/// Prints the same markers as the Debian self-test, using only busybox tools.
const SELFTEST: &str = r#"#!/bin/sh
f=/home/user/janus-test.txt
g=/etc/janus-sysfile
arch=$(uname -m)
mnt() { awk -v m="$1" '$2==m {print $1" "$3}' /proc/mounts | tail -n1; }
if [ ! -e "$f" ]; then
    echo "written-on-$arch" > "$f" 2>/dev/null && chown user:user "$f" 2>/dev/null
fi
[ -e "$g" ] || echo "sys-written-on-$arch" > "$g" 2>/dev/null
sync
{
    echo "JANUS-BOOT-OK arch=$arch"
    echo "JANUS-HOME-SOURCE: $(mnt /home)"
    echo "JANUS-HOME-FILE: $(cat "$f" 2>/dev/null)"
    echo "JANUS-SYS-FILE: $(cat "$g" 2>/dev/null)"
    echo "JANUS-ROOT-FS: $(mnt /usr)"
    echo "JANUS-ETC-FS: $(mnt /etc)"
    if [ -e /.janus-shared ]; then echo "JANUS-SHARED-LAYER: yes"; else echo "JANUS-SHARED-LAYER: no"; fi
    echo "JANUS-DONE"
} > /dev/console 2>&1
"#;

/// The host's CA bundle (named by `SSL_CERT_FILE`) copied into a root for the duration
/// of a step, then removed, so no host CA ends up in the image. apk honours that
/// variable but not a bundle dropped into /etc/ssl, hence it is passed by name.
struct HostCa(Option<PathBuf>);

impl HostCa {
    const IN_ROOT: &'static str = "/tmp/janus-host-ca.crt";

    fn lend(rootfs: &Path) -> Self {
        let Some(src) = std::env::var_os("SSL_CERT_FILE")
            .map(PathBuf::from)
            .filter(|p| p.is_file())
        else {
            return HostCa(None);
        };
        let dest = rootfs.join(Self::IN_ROOT.trim_start_matches('/'));
        let placed = dest
            .parent()
            .map(|d| fs::create_dir_all(d).is_ok())
            .unwrap_or(false)
            && fs::copy(&src, &dest).is_ok();
        HostCa(placed.then_some(dest))
    }

    /// Run `apk` in the chroot, with the borrowed bundle when there is one.
    fn apk(&self, ch: &Chroot, args: &[&str]) -> Result<()> {
        if self.0.is_none() {
            return ch.run("apk", args);
        }
        let var = format!("SSL_CERT_FILE={}", Self::IN_ROOT);
        let mut all = vec![var.as_str(), "apk"];
        all.extend_from_slice(args);
        ch.run("env", &all)
    }
}

impl Drop for HostCa {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INDEX: &str = "C:abc\nP:alpine-base\nV:3.25.0-r0\nA:x86_64\n\nC:def\nP:apk-tools-static\nV:3.0.12-r0\nA:x86_64\n\nC:ghi\nP:apk-tools\nV:3.0.12-r0\n";

    #[test]
    fn reads_a_zboot_header_and_ignores_other_kernels() {
        let mut img = vec![0u8; 200];
        img[..2].copy_from_slice(b"MZ");
        img[4..8].copy_from_slice(b"zimg");
        img[8..12].copy_from_slice(&64u32.to_le_bytes());
        img[12..16].copy_from_slice(&100u32.to_le_bytes());
        img[24..28].copy_from_slice(b"gzip");
        assert_eq!(
            zboot_header(&img),
            Some(Zboot {
                offset: 64,
                size: 100,
                compression: "gzip".into()
            })
        );
        // The payload must lie inside the file.
        img[12..16].copy_from_slice(&1000u32.to_le_bytes());
        assert_eq!(zboot_header(&img), None);
        // A plain image, an x86 bzImage and a short file are not zboot.
        let mut plain = vec![0u8; 200];
        plain[..2].copy_from_slice(b"MZ");
        assert_eq!(zboot_header(&plain), None);
        assert_eq!(zboot_header(b"MZ"), None);
        assert_eq!(zboot_header(&[0u8; 200]), None);
    }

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
        let c = a.live_cmdline(Arch::Arm64, "live-arm64", Persistence::Full);
        assert!(c.contains("janus.media=/live-arm64"));
        assert!(c.contains("janus.persist=persistence,persist-arm64"));
        assert!(c.contains("console=ttyAMA0"));
        assert!(!a
            .live_cmdline(Arch::Amd64, "live-amd64", Persistence::None)
            .contains("persist"));
    }

    #[test]
    fn persistence_volumes_match_the_debian_scheme() {
        // Same labels and config format as the Debian adapter, so the disk
        // layouts built by core work unchanged.
        let a = Alpine;
        let d = crate::adapters::get("debian").unwrap();
        for mode in [
            Persistence::None,
            Persistence::DataOnly,
            Persistence::Full,
            Persistence::Installed,
        ] {
            assert_eq!(
                a.persistence_volumes(mode, &Arch::ALL),
                d.persistence_volumes(mode, &Arch::ALL),
                "{mode:?}"
            );
        }
    }

    #[test]
    fn init_script_is_valid_posix_sh_and_handles_each_mode() {
        let dir = std::env::temp_dir().join(format!("janus-init-check-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("init");
        std::fs::write(&p, INIT_SCRIPT).unwrap();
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
            assert!(INIT_SCRIPT.contains(needle), "init script lacks {needle}");
        }
        assert!(!INIT_SCRIPT.contains("[["), "bashism in an ash script");
    }

    #[test]
    fn selftest_prints_the_markers_the_harness_checks() {
        for m in [
            "JANUS-BOOT-OK",
            "JANUS-HOME-SOURCE",
            "JANUS-HOME-FILE",
            "JANUS-SYS-FILE",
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
