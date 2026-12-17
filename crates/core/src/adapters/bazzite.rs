//! Adapter for Bazzite (`amd64` only): pulls signed/immutable OCI images from
//! `ghcr.io/ublue-os/bazzite` (no host daemon required), normalizes ostree `/home`
//! and `/opt` symlinks for Janus persistence, installs missing GRUB modules if
//! needed, and generates a live initramfs with the shared `90janus` dracut module.

use crate::adapter::{
    set_mode, BootArtifacts, Ctx, OsAdapter, PersistVolume, SyncReport, SystemTarget, VariantInfo,
};
use crate::adapters::common::{self, HostCa, HostResolv};
use crate::adapters::oci::{self, OciImageRef};
use crate::arch::Arch;
use crate::chroot::Chroot;
use crate::event::Event;
use crate::host;
use crate::spec::Persistence;
use anyhow::{bail, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

const DEFAULT_REGISTRY: &str = "https://ghcr.io";

pub const BAZZITE_VARIANTS: &[VariantInfo] = &[
    VariantInfo {
        id: "kde",
        label: "KDE Desktop",
        description: "Bazzite KDE Plasma desktop",
        short_id: "kde",
    },
    VariantInfo {
        id: "gnome",
        label: "GNOME Desktop",
        description: "Bazzite GNOME desktop",
        short_id: "gnm",
    },
    VariantInfo {
        id: "deck",
        label: "Deck (KDE)",
        description: "Bazzite Handheld / Steam Big Picture (KDE)",
        short_id: "dck",
    },
    VariantInfo {
        id: "deck-gnome",
        label: "Deck (GNOME)",
        description: "Bazzite Handheld / Steam Big Picture (GNOME)",
        short_id: "dgn",
    },
];

pub struct Bazzite;

fn bazzite_repo_for_variant(variant: &str) -> &'static str {
    match variant {
        "gnome" => "ublue-os/bazzite-gnome",
        "deck" => "ublue-os/bazzite-deck",
        "deck-gnome" => "ublue-os/bazzite-deck-gnome",
        _ => "ublue-os/bazzite",
    }
}

/// Resolve a `--suite` string, `--variant` id, and optional `--mirror` registry URL to an [`OciImageRef`].
pub fn resolve_bazzite_image(suite: &str, variant: &str, mirror: Option<&str>) -> OciImageRef {
    let registry = mirror
        .unwrap_or(DEFAULT_REGISTRY)
        .trim_end_matches('/')
        .to_string();
    let (repo, tag) = if suite.starts_with("bazzite") {
        (format!("ublue-os/{suite}"), "stable".to_string())
    } else {
        (
            bazzite_repo_for_variant(variant).to_string(),
            suite.to_string(),
        )
    };
    OciImageRef {
        registry,
        repo,
        tag,
    }
}

fn move_merge_dir(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let s_path = entry.path();
        let d_path = dst.join(entry.file_name());
        let s_meta = fs::symlink_metadata(&s_path)?;
        if s_meta.file_type().is_dir() {
            if let Ok(d_meta) = fs::symlink_metadata(&d_path) {
                if d_meta.file_type().is_dir() {
                    move_merge_dir(&s_path, &d_path)?;
                    fs::remove_dir(&s_path)?;
                    continue;
                }
            }
        }
        if fs::symlink_metadata(&d_path).is_err() {
            fs::rename(&s_path, &d_path)?;
        }
    }
    Ok(())
}

/// Convert atomic/ostree top-level `/home -> var/home` and `/opt -> var/opt`
/// symlinks into real `/home` and `/opt` directories with `/var/home -> /home` and
/// `/var/opt -> /opt` back-links so Janus `/home` persistence never collides with
/// `/var` overlays. Idempotent across cache reuse.
pub fn normalize_atomic_dirs(rootfs: &Path) -> Result<()> {
    for (top, var_sub) in [("home", "var/home"), ("opt", "var/opt")] {
        let top_path = rootfs.join(top);
        let var_path = rootfs.join(var_sub);
        if let Ok(meta) = fs::symlink_metadata(&top_path) {
            if meta.file_type().is_symlink() {
                fs::remove_file(&top_path)?;
            }
        }
        fs::create_dir_all(&top_path)?;

        if let Ok(meta) = fs::symlink_metadata(&var_path) {
            if meta.file_type().is_dir() {
                move_merge_dir(&var_path, &top_path)?;
                fs::remove_dir_all(&var_path)?;
            } else if meta.file_type().is_symlink() {
                let expected = PathBuf::from(format!("/{top}"));
                if fs::read_link(&var_path).ok().as_ref() != Some(&expected) {
                    fs::remove_file(&var_path)?;
                }
            } else {
                fs::remove_file(&var_path)?;
            }
        }

        if let Some(parent) = var_path.parent() {
            fs::create_dir_all(parent)?;
        }
        if fs::symlink_metadata(&var_path).is_err() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(format!("/{top}"), &var_path)?;
        }
    }

    for rel in [
        "var/roothome",
        "var/log",
        "var/usrlocal",
        "var/usrlocal/bin",
        "var/usrlocal/sbin",
        "var/mnt",
        "var/srv",
        "run/media",
        "boot",
    ] {
        fs::create_dir_all(rootfs.join(rel))?;
    }
    for rel in ["var/tmp", "tmp"] {
        let p = rootfs.join(rel);
        fs::create_dir_all(&p)?;
        set_mode(&p, 0o1777)?;
    }
    Ok(())
}

fn detect_kver(rootfs: &Path) -> Result<String> {
    for rel in ["usr/lib/modules", "lib/modules"] {
        let mod_dir = rootfs.join(rel);
        if !mod_dir.is_dir() {
            continue;
        }
        let mut kvers = Vec::new();
        for entry in fs::read_dir(&mod_dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                if let Some(name) = entry.file_name().to_str() {
                    kvers.push((name.to_string(), entry.path().join("modules.dep").is_file()));
                }
            }
        }
        kvers.sort();
        if let Some((k, _)) = kvers.iter().find(|(_, has_dep)| *has_dep) {
            return Ok(k.clone());
        }
        if let Some((k, _)) = kvers.into_iter().next() {
            return Ok(k);
        }
    }
    bail!("no kernel modules found under {}", rootfs.display());
}

fn first_with_prefix(dir: &Path, prefix: &str) -> Result<PathBuf> {
    if !dir.is_dir() {
        bail!("directory does not exist: {}", dir.display());
    }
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

impl Bazzite {
    fn suite(&self, ctx: &Ctx) -> String {
        ctx.spec
            .suite
            .clone()
            .unwrap_or_else(|| self.default_suite().to_string())
    }
}

impl OsAdapter for Bazzite {
    fn id(&self) -> &'static str {
        "bazzite"
    }

    fn default_suite(&self) -> &'static str {
        "stable"
    }

    fn variants(&self) -> &'static [VariantInfo] {
        BAZZITE_VARIANTS
    }

    fn required_tools(&self) -> &'static [&'static str] {
        &["curl", "tar", "zstd", "gzip"]
    }

    fn cache_key(&self) -> String {
        format!("bazzite-dracut-v2:{}", common::dracut_cache_key())
    }

    fn supports(&self, _suite: &str, arch: Arch) -> Result<()> {
        match arch {
            Arch::Amd64 => Ok(()),
            Arch::Arm64 => bail!(
                "bazzite currently publishes amd64 images only; use fedora or arch for arm64"
            ),
            Arch::Armhf => bail!(
                "bazzite publishes amd64 images only; use ubuntu, debian or alpine for armhf"
            ),
            Arch::I386 => {
                bail!("bazzite publishes amd64 images only; use debian or alpine for i386")
            }
            Arch::Riscv64 => bail!(
                "bazzite publishes amd64 images only; use ubuntu, debian (trixie) or alpine for riscv64"
            ),
            Arch::Loongarch64 => {
                bail!("bazzite publishes amd64 images only; use alpine for loongarch64")
            }
        }
    }

    fn fetch_rootfs(&self, ctx: &Ctx, arch: Arch, variant: &str, dest: &Path) -> Result<()> {
        host::ensure_emulation(ctx.runner, ctx.rep, arch)?;

        let suite = self.suite(ctx);
        let image = resolve_bazzite_image(&suite, variant, ctx.spec.mirror.as_deref());
        let (token, layers) = oci::fetch_manifest(ctx, &image, arch)?;
        let oci_cache = ctx.spec.workdir.join("cache/oci");
        let blobs = oci::download_layers(ctx, &image, token, &layers, &oci_cache)?;
        oci::extract_layers(ctx, &layers, &blobs, dest)?;

        normalize_atomic_dirs(dest)?;

        let mut missing_grub = Vec::new();
        if !dest.join("usr/lib/grub/x86_64-efi/normal.mod").is_file() {
            missing_grub.push("grub2-efi-x64-modules");
        }
        if !dest.join("usr/lib/grub/i386-pc/cdboot.img").is_file() {
            missing_grub.push("grub2-pc-modules");
        }
        if !missing_grub.is_empty() {
            let _resolv = HostResolv::lend(dest)?;
            let ca = HostCa::lend(dest);
            let ch = Chroot::enter(ctx.runner, ctx.rep, dest)?;
            let mut args = vec![
                "-y",
                "--setopt=install_weak_deps=False",
                "--setopt=optional_metadata_types=",
                "--setopt=zchunk=False",
                "install",
            ];
            args.extend(missing_grub);
            ca.run(&ch, "/usr/bin/dnf5", &args)?;
        }
        Ok(())
    }

    fn configure_live(&self, ctx: &Ctx, arch: Arch, variant: &str, rootfs: &Path) -> Result<()> {
        normalize_atomic_dirs(rootfs)?;
        let machine_id = rootfs.join("etc/machine-id");
        if !machine_id.exists() {
            fs::write(&machine_id, "")?;
        }
        let opts = common::LiveSystemOpts {
            admin_group: "wheel",
            variant,
            prefer_network_manager: true,
            graphical_target: false,
            lightdm_session: None,
        };
        common::configure_systemd_live_opts(ctx, arch, rootfs, &opts)?;
        common::install_dracut_module(rootfs)?;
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
        let _resolv = HostResolv::lend(rootfs)?;
        let ca = HostCa::lend(rootfs);
        let ch = Chroot::enter(ctx.runner, ctx.rep, rootfs)?;
        for p in packages {
            let found = ca
                .capture(
                    &ch,
                    "/usr/bin/dnf5",
                    &[
                        "--setopt=optional_metadata_types=",
                        "--setopt=zchunk=False",
                        "-q",
                        "repoquery",
                        "--available",
                        "--qf",
                        "%{name}\n",
                        p,
                    ],
                )
                .map(|out| out.lines().any(|line| line.trim() == p))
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
            let mut args = vec![
                "-y",
                "--setopt=install_weak_deps=False",
                "--setopt=optional_metadata_types=",
                "--setopt=zchunk=False",
                "install",
            ];
            args.extend(report.installed.iter().map(|s| s.as_str()));
            ca.run(&ch, "/usr/bin/dnf5", &args)?;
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
        let kver = detect_kver(rootfs)?;
        let empty_confdir = rootfs.join("tmp/janus-dracut-empty");
        fs::create_dir_all(&empty_confdir)?;
        {
            let ch = Chroot::enter(ctx.runner, ctx.rep, rootfs)?;
            let mod_dep = rootfs
                .join("usr/lib/modules")
                .join(&kver)
                .join("modules.dep");
            if !mod_dep.is_file() {
                ch.run("depmod", &[&kver])?;
            }
            ch.run(
                "/usr/bin/dracut",
                &[
                    "--no-hostonly",
                    "--force",
                    "--conf",
                    "/dev/null",
                    "--confdir",
                    "/tmp/janus-dracut-empty",
                    "--omit",
                    "systemd systemd-initrd dracut-systemd systemd-udevd systemd-modules-load systemd-sysctl systemd-sysusers systemd-networkd systemd-resolved systemd-journald ostree bootc fido2 pcsc pkcs11 tpm2-tss nss-softokn plymouth",
                    "--modules",
                    "bash base rootfs-block udev-rules fs-lib initqueue janus",
                    "--kver",
                    &kver,
                    "/boot/initramfs-janus.img",
                ],
            )?;
        }
        let _ = fs::remove_dir_all(&empty_confdir);
        let _ = fs::remove_dir_all(rootfs.join("var/cache/libdnf5"));
        let _ = fs::remove_dir_all(rootfs.join("var/cache/dnf"));

        let mod_vmlinuz = rootfs.join("usr/lib/modules").join(&kver).join("vmlinuz");
        let kernel_src = if mod_vmlinuz.is_file() {
            mod_vmlinuz
        } else {
            first_with_prefix(&rootfs.join("boot"), "vmlinuz-")?
        };
        let initrd_src = rootfs.join("boot/initramfs-janus.img");
        if !initrd_src.is_file() {
            bail!("dracut did not produce {}", initrd_src.display());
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
        common::janus_live_cmdline(target, persistence, &["selinux=0"])
    }

    fn installed_cmdline(&self, arch: Arch, root_label: &str) -> String {
        format!(
            "root=LABEL={root_label} rw console=tty0 console={} selinux=0",
            arch.serial_console()
        )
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

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("janus-bazzite-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn resolves_bazzite_suites_variants_and_custom_mirror() {
        let def = resolve_bazzite_image("stable", "kde", None);
        assert_eq!(def.registry, "https://ghcr.io");
        assert_eq!(def.repo, "ublue-os/bazzite");
        assert_eq!(def.tag, "stable");

        let gnome = resolve_bazzite_image("stable", "gnome", None);
        assert_eq!(gnome.repo, "ublue-os/bazzite-gnome");
        assert_eq!(gnome.tag, "stable");

        let deck = resolve_bazzite_image("stable", "deck", None);
        assert_eq!(deck.repo, "ublue-os/bazzite-deck");
        assert_eq!(deck.tag, "stable");

        let deck_gnome = resolve_bazzite_image("stable", "deck-gnome", None);
        assert_eq!(deck_gnome.repo, "ublue-os/bazzite-deck-gnome");
        assert_eq!(deck_gnome.tag, "stable");

        // Explicit legacy suite override continues to resolve directly.
        let legacy = resolve_bazzite_image("bazzite-deck-gnome", "kde", None);
        assert_eq!(legacy.repo, "ublue-os/bazzite-deck-gnome");
        assert_eq!(legacy.tag, "stable");

        let custom = resolve_bazzite_image("testing", "kde", Some("https://mirror.example.org/"));
        assert_eq!(custom.registry, "https://mirror.example.org");
        assert_eq!(custom.repo, "ublue-os/bazzite");
        assert_eq!(custom.tag, "testing");
    }

    #[test]
    fn supports_amd64_and_rejects_unsupported_arches_with_alternatives() {
        let b = Bazzite;
        assert!(b.supports("stable", Arch::Amd64).is_ok());
        for bad in [
            Arch::Arm64,
            Arch::Armhf,
            Arch::I386,
            Arch::Riscv64,
            Arch::Loongarch64,
        ] {
            let msg = b.supports("stable", bad).unwrap_err().to_string();
            assert!(msg.contains("amd64"), "{bad}: {msg}");
        }
    }

    #[test]
    fn normalizes_atomic_home_and_opt_symlinks_idempotently() {
        let dir = temp_dir("normalize");
        fs::create_dir_all(dir.join("var/home/deck")).unwrap();
        fs::write(dir.join("var/home/deck/readme.txt"), "hello\n").unwrap();
        fs::create_dir_all(dir.join("var/opt/brew")).unwrap();
        fs::write(dir.join("var/opt/brew/tool"), "ok\n").unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("var/home", dir.join("home")).unwrap();
            std::os::unix::fs::symlink("var/opt", dir.join("opt")).unwrap();
            fs::create_dir_all(dir.join("usr")).unwrap();
            std::os::unix::fs::symlink("../var/usrlocal", dir.join("usr/local")).unwrap();
        }

        normalize_atomic_dirs(&dir).unwrap();
        // Calling a second time must be a safe no-op.
        normalize_atomic_dirs(&dir).unwrap();

        fs::create_dir_all(dir.join("usr/local/sbin")).unwrap();
        assert!(dir.join("var/usrlocal/sbin").is_dir());

        assert!(fs::symlink_metadata(dir.join("home"))
            .unwrap()
            .file_type()
            .is_dir());
        assert!(fs::symlink_metadata(dir.join("opt"))
            .unwrap()
            .file_type()
            .is_dir());
        assert_eq!(
            fs::read_to_string(dir.join("home/deck/readme.txt")).unwrap(),
            "hello\n"
        );
        assert_eq!(
            fs::read_to_string(dir.join("opt/brew/tool")).unwrap(),
            "ok\n"
        );
        #[cfg(unix)]
        {
            assert_eq!(
                fs::read_link(dir.join("var/home")).unwrap(),
                PathBuf::from("/home")
            );
            assert_eq!(
                fs::read_link(dir.join("var/opt")).unwrap(),
                PathBuf::from("/opt")
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cmdlines_volumes_and_cache_key_match_contract() {
        let b = Bazzite;
        assert_eq!(b.id(), "bazzite");
        assert_eq!(b.default_suite(), "stable");
        assert_eq!(b.default_variant(), "kde");
        assert_eq!(
            b.variants().iter().map(|v| v.id).collect::<Vec<_>>(),
            vec!["kde", "gnome", "deck", "deck-gnome"]
        );

        let def_target = SystemTarget {
            arch: Arch::Amd64,
            variant: BAZZITE_VARIANTS[0],
            qualified: false,
        };
        let live = b.live_cmdline(&def_target, Persistence::Full);
        assert!(live.contains("janus.media=/live-amd64"));
        assert!(live.contains("janus.persist=persistence,persist-amd64"));
        assert!(live.contains("selinux=0"));

        let gnm_target = SystemTarget {
            arch: Arch::Amd64,
            variant: BAZZITE_VARIANTS[1],
            qualified: true,
        };
        let glive = b.live_cmdline(&gnm_target, Persistence::Full);
        assert!(glive.contains("janus.media=/live-gnome-amd64"));
        assert!(glive.contains("janus.persist=persistence,p-gnm-amd64"));

        let inst = b.installed_cmdline(Arch::Amd64, "root-amd64");
        assert!(inst.contains("root=LABEL=root-amd64"));
        assert!(inst.contains("selinux=0"));

        assert_eq!(
            b.persistence_volumes(Persistence::Full, &[def_target])
                .len(),
            2
        );
        let k = b.cache_key();
        assert!(!k.is_empty());
        assert_eq!(k, b.cache_key());
    }
}
