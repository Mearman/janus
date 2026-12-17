//! Adapter for the RPM / DNF family (Fedora): bootstraps from the official
//! OCI container base tarball, installs packages via `dnf5` inside a chroot,
//! and builds a live initramfs with the shared `90janus` dracut module.

use crate::adapter::{
    set_mode, BootArtifacts, Ctx, OsAdapter, PersistVolume, SyncReport, SystemTarget, VariantInfo,
};
use crate::adapters::common::{self, HostCa, HostResolv};
use crate::arch::Arch;
use crate::chroot::Chroot;
use crate::event::Event;
use crate::host;
use crate::runner::Cmd;
use crate::spec::Persistence;
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const DESKTOP_PACKAGES: &[&str] = &[
    "xorg-x11-server-Xorg",
    "xorg-x11-xinit",
    "xorg-x11-drv-libinput",
    "mesa-dri-drivers",
    "xfce4-session",
    "xfwm4",
    "xfce4-panel",
    "xfdesktop",
    "xfce4-settings",
    "xfce4-terminal",
    "Thunar",
    "lightdm",
    "lightdm-gtk",
    "NetworkManager",
    "dejavu-sans-fonts",
    "adwaita-icon-theme",
    "polkit",
];

const DEFAULT_MIRROR: &str = "https://dl.fedoraproject.org/pub/fedora/linux";

// Lock order (strictly outermost -> innermost): HOST_ROOT_LOCK -> CONTAINER_CACHE_LOCK.
static HOST_ROOT_LOCK: Mutex<()> = Mutex::new(());
static CONTAINER_CACHE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, PartialEq, Eq)]
enum Flavor {
    Fedora,
}

pub struct RpmFamily {
    flavor: Flavor,
}

struct BindMount<'a> {
    runner: &'a dyn crate::runner::Runner,
    rep: &'a dyn crate::event::Reporter,
    target: PathBuf,
}

impl<'a> BindMount<'a> {
    fn new(
        runner: &'a dyn crate::runner::Runner,
        rep: &'a dyn crate::event::Reporter,
        src: &Path,
        target: &Path,
    ) -> Result<Self> {
        fs::create_dir_all(target)?;
        runner.run(rep, &Cmd::new("mount").arg("--bind").path(src).path(target))?;
        Ok(Self {
            runner,
            rep,
            target: target.to_path_buf(),
        })
    }
}

impl Drop for BindMount<'_> {
    fn drop(&mut self) {
        let _ = self.runner.run(
            self.rep,
            &Cmd::new("umount").arg("-l").path(&self.target).cleanup(),
        );
    }
}

/// Temporarily overrides a file in `rootfs`, restoring prior contents (or removing it) on drop.
struct SavedFile {
    path: PathBuf,
    orig: Option<Vec<u8>>,
}

impl SavedFile {
    fn overwrite(path: PathBuf, content: &[u8]) -> Result<Self> {
        let orig = match fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&path, content).with_context(|| format!("writing {}", path.display()))?;
        Ok(Self { path, orig })
    }
}

impl Drop for SavedFile {
    fn drop(&mut self) {
        match &self.orig {
            Some(bytes) => {
                let _ = fs::write(&self.path, bytes);
            }
            None => {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

/// Temporarily disables kernel-install's throwaway initrd generator (`50-dracut.install`)
/// while installing `kernel-core`, saving minutes under emulation; `50-depmod.install`
/// still runs and `install_boot` builds `/boot/initramfs-janus.img` afterwards.
struct SkipKernelInstallInitrd {
    _file: SavedFile,
}

impl SkipKernelInstallInitrd {
    fn enable(rootfs: &Path) -> Result<Self> {
        Ok(Self {
            _file: SavedFile::overwrite(
                rootfs.join("etc/kernel/install.conf"),
                b"initrd_generator=none\n",
            )?,
        })
    }
}

const RPM_SCRIPT_PATH_MACRO: &[u8] =
    b"%_install_script_path /usr/local/sbin:/usr/local/bin:/sbin:/bin:/usr/sbin:/usr/bin\n";

/// Temporarily shadows `systemd-hwdb` during cross-arch `systemd-udev` installation
/// so `hwdb.bin` is built once natively afterward instead of twice under `qemu-user`.
struct DeferHwdb {
    _stub: SavedFile,
    _macros: SavedFile,
}

impl DeferHwdb {
    fn enable(rootfs: &Path) -> Result<Self> {
        let stub_path = rootfs.join("usr/local/bin/systemd-hwdb");
        let stub = SavedFile::overwrite(stub_path.clone(), b"#!/bin/sh\nexit 0\n")?;
        set_mode(&stub_path, 0o755)?;
        let macros =
            SavedFile::overwrite(rootfs.join("etc/rpm/macros.janus"), RPM_SCRIPT_PATH_MACRO)?;
        Ok(Self {
            _stub: stub,
            _macros: macros,
        })
    }
}

impl RpmFamily {
    pub fn fedora() -> Self {
        Self {
            flavor: Flavor::Fedora,
        }
    }

    fn mirror(&self, ctx: &Ctx) -> String {
        let base = match self.flavor {
            Flavor::Fedora => DEFAULT_MIRROR,
        };
        ctx.spec
            .mirror
            .as_deref()
            .unwrap_or(base)
            .trim_end_matches('/')
            .to_string()
    }

    fn suite(&self, ctx: &Ctx) -> String {
        ctx.spec
            .suite
            .clone()
            .unwrap_or_else(|| self.default_suite().to_string())
    }

    fn images_url(&self, ctx: &Ctx, arch: Arch) -> String {
        let mirror = self.mirror(ctx);
        let suite = self.suite(ctx);
        if suite == "rawhide" {
            format!(
                "{mirror}/development/rawhide/Container/{}/images/",
                arch.machine()
            )
        } else {
            format!(
                "{mirror}/releases/{suite}/Container/{}/images/",
                arch.machine()
            )
        }
    }

    fn use_host_installroot(&self, arch: Arch) -> bool {
        matches!(host::host_arch(), Some(h) if h != arch && matches!(h, Arch::Amd64 | Arch::Arm64))
    }

    fn ensure_container_base(
        &self,
        ctx: &Ctx,
        arch: Arch,
        cache: &Path,
    ) -> Result<(String, PathBuf)> {
        let images_url = self.images_url(ctx, arch);
        let index_html = ctx
            .runner
            .capture(ctx.rep, &Cmd::new("curl").args(["-fsSL", &images_url]))
            .with_context(|| format!("fetching container image index from {images_url}"))?;
        let checksum_name = find_checksum_filename(&index_html)?;
        let checksum_url = format!("{images_url}{checksum_name}");
        let checksum_text = ctx
            .runner
            .capture(ctx.rep, &Cmd::new("curl").args(["-fsSL", &checksum_url]))
            .with_context(|| format!("fetching {checksum_url}"))?;
        let (tarball_name, expected_sha) = parse_container_base_checksum(&checksum_text)?;

        let _cache_guard = CONTAINER_CACHE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fs::create_dir_all(cache)?;
        let tarball = cache.join(&tarball_name);
        let valid_cached = tarball.exists()
            && common::sha256_file_hex(&tarball)
                .map(|h| h == expected_sha)
                .unwrap_or(false);
        if !valid_cached {
            let tmp = cache.join(format!("{tarball_name}.part"));
            let _ = fs::remove_file(&tmp);
            ctx.runner.run(
                ctx.rep,
                &Cmd::new("curl")
                    .args(["-fsSL", "-o"])
                    .path(&tmp)
                    .arg(format!("{images_url}{tarball_name}")),
            )?;
            let got = common::sha256_file_hex(&tmp)?;
            if got != expected_sha {
                let _ = fs::remove_file(&tmp);
                bail!("SHA-256 mismatch for {tarball_name}: expected {expected_sha}, got {got}");
            }
            fs::rename(&tmp, &tarball)?;
        }
        Ok((tarball_name, tarball))
    }

    fn unpack_container_base(ctx: &Ctx, tarball: &Path, oci_dir: &Path, dest: &Path) -> Result<()> {
        let _ = fs::remove_dir_all(oci_dir);
        fs::create_dir_all(oci_dir)?;
        ctx.runner.run(
            ctx.rep,
            &Cmd::new("tar")
                .arg("-xJf")
                .path(tarball)
                .arg("-C")
                .path(oci_dir),
        )?;
        let layers = resolve_oci_layer_digests(oci_dir)?;
        fs::create_dir_all(dest)?;
        for hex in &layers {
            let blob = oci_dir.join("blobs/sha256").join(hex);
            ctx.runner.run(
                ctx.rep,
                &Cmd::new("tar")
                    .args(["--numeric-owner", "-xf"])
                    .path(&blob)
                    .arg("-C")
                    .path(dest),
            )?;
        }
        let _ = fs::remove_dir_all(oci_dir);
        Ok(())
    }

    fn ensure_host_dnf_root(&self, ctx: &Ctx, host_arch: Arch) -> Result<PathBuf> {
        let cache = ctx.spec.workdir.join("cache").join("fedora");
        let (tarball_name, tarball) = self.ensure_container_base(ctx, host_arch, &cache)?;
        let suite = self.suite(ctx);
        let host_root = cache.join(format!("host-root-{suite}-{}", host_arch.deb()));
        let ready = cache.join(format!("host-root-{suite}-{}.ready", host_arch.deb()));
        let expected_marker = format!("{tarball_name}\ntools-v1\n");
        let is_ready = host_root.is_dir()
            && fs::read_to_string(&ready)
                .map(|s| s == expected_marker)
                .unwrap_or(false);
        if !is_ready {
            let _ = fs::remove_file(&ready);
            if host_root.exists() {
                fs::remove_dir_all(&host_root)
                    .with_context(|| format!("removing {}", host_root.display()))?;
            }
            let oci_dir = cache.join(format!("oci-host-{}", host_arch.deb()));
            Self::unpack_container_base(ctx, &tarball, &oci_dir, &host_root)?;
            if let Some(m) = &ctx.spec.mirror {
                apply_mirror_to_repos(&host_root, m)?;
            }
            {
                let _resolv = HostResolv::lend(&host_root)?;
                let ca = HostCa::lend(&host_root);
                let ch = Chroot::enter(ctx.runner, ctx.rep, &host_root)?;
                ca.run(
                    &ch,
                    "dnf5",
                    &[
                        "-y",
                        "--setopt=install_weak_deps=False",
                        "--setopt=optional_metadata_types=",
                        "--setopt=zchunk=False",
                        "--setopt=fedora-cisco-openh264.enabled=0",
                        "install",
                        "kmod",
                        "systemd-udev",
                    ],
                )?;
            }
            let macros_path = host_root.join("etc/rpm/macros.janus");
            if let Some(parent) = macros_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&macros_path, RPM_SCRIPT_PATH_MACRO)?;
            fs::write(&ready, &expected_marker)?;
        } else if let Some(m) = &ctx.spec.mirror {
            apply_mirror_to_repos(&host_root, m)?;
        }
        Ok(host_root)
    }

    fn finalize_cross_rootfs(&self, ctx: &Ctx, host_arch: Arch, dest: &Path) -> Result<()> {
        let _host_guard = HOST_ROOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let host_root = self.ensure_host_dnf_root(ctx, host_arch)?;
        let target_mount = host_root.join("target");
        let _bind = BindMount::new(ctx.runner, ctx.rep, dest, &target_mount)?;
        let host_ch = Chroot::enter(ctx.runner, ctx.rep, &host_root)?;

        host_ch.run("systemd-hwdb", &["--root=/target", "update"])?;
        if !dest.join("etc/udev/hwdb.bin").is_file() {
            bail!(
                "systemd-hwdb did not produce {}",
                dest.join("etc/udev/hwdb.bin").display()
            );
        }

        let mod_dir = dest.join("lib/modules");
        let mut kvers = Vec::new();
        if mod_dir.is_dir() {
            for entry in fs::read_dir(&mod_dir)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    if let Some(name) = entry.file_name().to_str() {
                        kvers.push(name.to_string());
                    }
                }
            }
        }
        kvers.sort();
        if kvers.is_empty() {
            bail!("no kernel modules found under {}", mod_dir.display());
        }
        for kver in &kvers {
            host_ch.run("depmod", &["-a", "-b", "/target", kver])?;
            let dep = mod_dir.join(kver).join("modules.dep");
            if !dep.is_file() {
                bail!("depmod did not produce {}", dep.display());
            }
        }
        Ok(())
    }

    fn with_dnf5<T>(
        &self,
        ctx: &Ctx,
        arch: Arch,
        rootfs: &Path,
        args: &[&str],
        f: impl FnOnce(&HostCa, &Chroot, &[&str]) -> Result<T>,
    ) -> Result<T> {
        if !self.use_host_installroot(arch) {
            let _resolv = HostResolv::lend(rootfs)?;
            let ca = HostCa::lend(rootfs);
            let ch = Chroot::enter(ctx.runner, ctx.rep, rootfs)?;
            let mut full_args = vec!["--setopt=optional_metadata_types=", "--setopt=zchunk=False"];
            full_args.extend_from_slice(args);
            f(&ca, &ch, &full_args)
        } else {
            let _host_guard = HOST_ROOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let host_arch = host::host_arch().expect("checked in use_host_installroot");
            let host_root = self.ensure_host_dnf_root(ctx, host_arch)?;
            let target_mount = host_root.join("target");
            let suite = self.suite(ctx);
            let forcearch = format!("--forcearch={}", arch.machine());
            let releasever = format!("--releasever={suite}");
            // Declaration order guarantees Drop runs host_ch -> _target_ch -> _bind -> ca -> _resolv.
            let _resolv = HostResolv::lend(&host_root)?;
            let ca = HostCa::lend(&host_root);
            let _bind = BindMount::new(ctx.runner, ctx.rep, rootfs, &target_mount)?;
            let _target_ch = Chroot::enter(ctx.runner, ctx.rep, &target_mount)?;
            let host_ch = Chroot::enter(ctx.runner, ctx.rep, &host_root)?;
            let mut full_args = vec![
                "--installroot=/target",
                forcearch.as_str(),
                releasever.as_str(),
                "--setopt=optional_metadata_types=",
                "--setopt=zchunk=False",
            ];
            full_args.extend_from_slice(args);
            f(&ca, &host_ch, &full_args)
        }
    }

    fn run_dnf5(&self, ctx: &Ctx, arch: Arch, rootfs: &Path, args: &[&str]) -> Result<()> {
        self.with_dnf5(ctx, arch, rootfs, args, |ca, ch, full_args| {
            ca.run(ch, "dnf5", full_args)
        })
    }

    fn capture_dnf5(&self, ctx: &Ctx, arch: Arch, rootfs: &Path, args: &[&str]) -> Result<String> {
        self.with_dnf5(ctx, arch, rootfs, args, |ca, ch, full_args| {
            ca.capture(ch, "dnf5", full_args)
        })
    }
}

/// Extract the `Fedora-Container-*-CHECKSUM` filename from a directory listing HTML page.
pub fn find_checksum_filename(index_html: &str) -> Result<String> {
    for attr in ["href=\"", "href='"] {
        let quote = if attr.ends_with('"') { '"' } else { '\'' };
        let mut rest = index_html;
        while let Some(i) = rest.find(attr) {
            rest = &rest[i + attr.len()..];
            let Some(end) = rest.find(quote) else {
                break;
            };
            let candidate = &rest[..end];
            rest = &rest[end + 1..];
            if candidate.starts_with("Fedora-Container-")
                && candidate.ends_with("-CHECKSUM")
                && safe_filename(candidate)
            {
                return Ok(candidate.to_string());
            }
        }
    }
    bail!("no Fedora-Container-*-CHECKSUM entry found in container images index")
}

/// Parse a Fedora `CHECKSUM` file and return `(tarball_filename, sha256_hex)` for
/// `Fedora-Container-Base-Generic-*.oci.tar.xz` (skipping `-Minimal-`).
pub fn parse_container_base_checksum(checksum_text: &str) -> Result<(String, String)> {
    for line in checksum_text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("SHA256 (") else {
            continue;
        };
        let Some((name, hash_part)) = rest.split_once(") = ") else {
            continue;
        };
        if !name.starts_with("Fedora-Container-Base-Generic")
            || name.contains("-Minimal-")
            || !name.ends_with(".oci.tar.xz")
            || !safe_filename(name)
        {
            continue;
        }
        let hash = hash_part.trim().to_ascii_lowercase();
        if is_sha256_hex(&hash) {
            return Ok((name.to_string(), hash));
        }
    }
    bail!("no Fedora-Container-Base-Generic-*.oci.tar.xz SHA256 entry found in CHECKSUM")
}

/// Resolve the ordered SHA-256 layer blob digests from an extracted OCI image directory.
/// Supports both a 1-hop image manifest (`index.json` -> manifest -> `layers`) and
/// a 2-hop OCI image index (`index.json` -> image index -> manifest -> `layers`).
pub fn resolve_oci_layer_digests(oci_dir: &Path) -> Result<Vec<String>> {
    let index_path = oci_dir.join("index.json");
    let index: Value = serde_json::from_str(
        &fs::read_to_string(&index_path)
            .with_context(|| format!("reading {}", index_path.display()))?,
    )
    .with_context(|| format!("parsing {}", index_path.display()))?;
    let first_digest = index["manifests"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|m| m["digest"].as_str())
        .context("OCI index.json lacks manifests[0].digest")?;
    let mut doc = read_oci_json_blob(oci_dir, first_digest)?;
    if doc.get("layers").and_then(|l| l.as_array()).is_none() {
        let nested_digest = doc["manifests"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|m| m["digest"].as_str())
            .context("OCI blob lacks both layers and nested manifests")?;
        doc = read_oci_json_blob(oci_dir, nested_digest)?;
    }
    let layers = doc["layers"]
        .as_array()
        .context("OCI manifest lacks layers array")?;
    let mut out = Vec::with_capacity(layers.len());
    for l in layers {
        let d = l["digest"]
            .as_str()
            .context("OCI layer entry lacks digest")?;
        out.push(parse_sha256_digest(d)?);
    }
    if out.is_empty() {
        bail!("OCI manifest contains zero layers");
    }
    Ok(out)
}

fn read_oci_json_blob(oci_dir: &Path, digest: &str) -> Result<Value> {
    let hex = parse_sha256_digest(digest)?;
    let p = oci_dir.join("blobs/sha256").join(&hex);
    let text =
        fs::read_to_string(&p).with_context(|| format!("reading OCI blob {}", p.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parsing OCI blob {}", p.display()))
}

fn parse_sha256_digest(digest: &str) -> Result<String> {
    let hex = digest
        .strip_prefix("sha256:")
        .with_context(|| format!("unsupported OCI digest '{digest}'"))?
        .to_ascii_lowercase();
    if !is_sha256_hex(&hex) {
        bail!("invalid sha256 digest '{digest}'");
    }
    Ok(hex)
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn safe_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Rewrite Fedora `.repo` files so `baseurl` points to `mirror` instead of metalink.
pub fn rewrite_repo_mirror(content: &str, mirror: &str) -> String {
    let mirror = mirror.trim_end_matches('/');
    let mut out = String::with_capacity(content.len());
    for line in content.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("metalink=") {
            out.push('#');
            out.push_str(line);
        } else if let Some(url) = trimmed
            .strip_prefix("#baseurl=")
            .or_else(|| trimmed.strip_prefix("baseurl="))
        {
            if let Some((_, suffix)) = url.split_once("/pub/fedora/linux") {
                out.push_str("baseurl=");
                out.push_str(mirror);
                out.push_str(suffix);
            } else {
                out.push_str(line);
            }
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

fn apply_mirror_to_repos(rootfs: &Path, mirror: &str) -> Result<()> {
    for rel in ["usr/share/dnf5/repos.d", "etc/yum.repos.d"] {
        let dir = rootfs.join(rel);
        if !dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&dir)? {
            let p = entry?.path();
            if p.extension().is_some_and(|e| e == "repo") && p.is_file() {
                let text = fs::read_to_string(&p)?;
                let updated = rewrite_repo_mirror(&text, mirror);
                if updated != text {
                    fs::write(&p, updated)?;
                }
            }
        }
    }
    Ok(())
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

impl OsAdapter for RpmFamily {
    fn id(&self) -> &'static str {
        match self.flavor {
            Flavor::Fedora => "fedora",
        }
    }

    fn default_suite(&self) -> &'static str {
        match self.flavor {
            Flavor::Fedora => "45",
        }
    }

    fn variants(&self) -> &'static [VariantInfo] {
        common::SERVER_DESKTOP_VARIANTS
    }

    fn required_tools(&self) -> &'static [&'static str] {
        &["curl", "tar", "xz", "zstd"]
    }

    fn cache_key(&self) -> String {
        common::dracut_cache_key()
    }

    fn supports(&self, _suite: &str, arch: Arch) -> Result<()> {
        match (self.flavor, arch) {
            (Flavor::Fedora, Arch::Amd64 | Arch::Arm64) => Ok(()),
            (Flavor::Fedora, Arch::I386) => bail!(
                "fedora dropped 32-bit x86 (i386); use debian or alpine for i386"
            ),
            (Flavor::Fedora, Arch::Armhf) => bail!(
                "fedora dropped 32-bit arm (armhf); use ubuntu, debian or alpine for armhf"
            ),
            (Flavor::Fedora, Arch::Riscv64) => bail!(
                "fedora has no primary riscv64 release repo; use ubuntu, debian (trixie) or alpine for riscv64"
            ),
            (Flavor::Fedora, Arch::Loongarch64) => bail!(
                "fedora has no official loongarch64 release; use alpine for loongarch64"
            ),
        }
    }

    fn fetch_rootfs(&self, ctx: &Ctx, arch: Arch, variant: &str, dest: &Path) -> Result<()> {
        host::ensure_emulation(ctx.runner, ctx.rep, arch)?;

        let cache = ctx.spec.workdir.join("cache").join("fedora");
        let (_tarball_name, tarball) = self.ensure_container_base(ctx, arch, &cache)?;
        let oci_dir = ctx
            .spec
            .workdir
            .join(format!("oci-fedora-{variant}-{}", arch.deb()));
        Self::unpack_container_base(ctx, &tarball, &oci_dir, dest)?;

        if let Some(m) = &ctx.spec.mirror {
            apply_mirror_to_repos(dest, m)?;
        }

        let mut base_args: Vec<&str> = vec![
            "-y",
            "--setopt=install_weak_deps=False",
            "--setopt=fedora-cisco-openh264.enabled=0",
            "install",
            "systemd",
            "systemd-udev",
            "systemd-networkd",
            "systemd-resolved",
            "dbus-broker",
            "kmod",
            "sudo",
            "passwd",
            "shadow-utils",
            "iproute",
            "util-linux",
            "findutils",
            "e2fsprogs",
            "squashfs-tools",
            "dracut",
        ];
        match arch {
            Arch::Amd64 => {
                base_args.push("grub2-efi-x64-modules");
                base_args.push("grub2-pc-modules");
            }
            Arch::Arm64 => {
                base_args.push("grub2-efi-aa64-modules");
            }
            other => bail!("unsupported fedora architecture {other}"),
        }
        if variant == "desktop" {
            base_args.extend_from_slice(DESKTOP_PACKAGES);
        }
        let mut kernel_pkgs: Vec<&str> = Vec::new();
        if let Some(k) = &ctx.spec.kernel_package {
            kernel_pkgs.push(k);
        } else {
            kernel_pkgs.push("kernel-core");
            kernel_pkgs.push("kernel-modules");
        }

        if !self.use_host_installroot(arch) {
            let _skip_initrd = SkipKernelInstallInitrd::enable(dest)?;
            base_args.extend(kernel_pkgs);
            self.run_dnf5(ctx, arch, dest, &base_args)?;
        } else {
            {
                let _defer_hwdb = DeferHwdb::enable(dest)?;
                self.run_dnf5(ctx, arch, dest, &base_args)?;
            }
            let mut kernel_args = vec![
                "-y",
                "--setopt=install_weak_deps=False",
                "--setopt=fedora-cisco-openh264.enabled=0",
                "--setopt=tsflags=noscripts",
                "install",
            ];
            kernel_args.extend(kernel_pkgs);
            self.run_dnf5(ctx, arch, dest, &kernel_args)?;
            let host_arch = host::host_arch().expect("checked in use_host_installroot");
            self.finalize_cross_rootfs(ctx, host_arch, dest)?;
        }
        Ok(())
    }

    fn configure_live(&self, ctx: &Ctx, arch: Arch, variant: &str, rootfs: &Path) -> Result<()> {
        let machine_id = rootfs.join("etc/machine-id");
        if !machine_id.exists() {
            fs::write(&machine_id, "")?;
        }
        let opts = if variant == "desktop" {
            common::LiveSystemOpts::desktop("wheel", variant, Some("xfce"))
        } else {
            common::LiveSystemOpts::server("wheel")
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
        for p in packages {
            let found = self
                .capture_dnf5(
                    ctx,
                    arch,
                    rootfs,
                    &[
                        "--setopt=fedora-cisco-openh264.enabled=0",
                        "-q",
                        "repoquery",
                        "--available",
                        "--qf",
                        "%{name}\n",
                        p,
                    ],
                )
                .map(|o| o.lines().any(|l| l.trim() == p))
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
                "--setopt=fedora-cisco-openh264.enabled=0",
                "install",
            ];
            args.extend(report.installed.iter().map(|s| s.as_str()));
            self.run_dnf5(ctx, arch, rootfs, &args)?;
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
        let kver = {
            let ch = Chroot::enter(ctx.runner, ctx.rep, rootfs)?;
            let version = ch.capture("sh", &["-c", "ls /lib/modules | head -n1"])?;
            let version = version.trim().to_string();
            if version.is_empty() {
                bail!("no kernel modules found in the {arch} system");
            }
            ch.run(
                "dracut",
                &[
                    "--no-hostonly",
                    "--force",
                    "--modules",
                    "bash base rootfs-block udev-rules fs-lib initqueue janus",
                    "--kver",
                    &version,
                    "/boot/initramfs-janus.img",
                ],
            )?;
            version
        };
        let _ = fs::remove_dir_all(rootfs.join("var/cache/libdnf5"));
        let _ = fs::remove_dir_all(rootfs.join("var/cache/dnf"));

        let mod_vmlinuz = rootfs.join("lib/modules").join(&kver).join("vmlinuz");
        let kernel_src = if mod_vmlinuz.is_file() {
            mod_vmlinuz
        } else {
            first_with_prefix(&rootfs.join("boot"), "vmlinuz-")?
        };
        let initrd_src = rootfs.join("boot/initramfs-janus.img");
        if !initrd_src.exists() {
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
    use crate::adapters::common::SERVER_DESKTOP_VARIANTS;

    const SAMPLE_HTML: &str = r#"
        <a href="?C=N;O=D">Name</a>
        <a href="/pub/fedora/linux/releases/45/Container/x86_64/">Parent</a>
        <a href="Fedora-Container-45-1.4-x86_64-CHECKSUM">Checksum</a>
        <a href="Fedora-Container-Base-Generic-45-1.4.x86_64.oci.tar.xz">Base</a>
    "#;

    const SAMPLE_CHECKSUM: &str = "\
-----BEGIN PGP SIGNED MESSAGE-----
Hash: SHA256

# Fedora-Container-Base-Generic-45-1.4.x86_64.oci.tar.xz: 73217804 bytes
SHA256 (Fedora-Container-Base-Generic-45-1.4.x86_64.oci.tar.xz) = cfd51bdc8a26bc6f23c6993145e19e9a2be4c7af2aefa1f309c5e05e5beac197
# Fedora-Container-Base-Generic-Minimal-45-1.4.x86_64.oci.tar.xz: 57833936 bytes
SHA256 (Fedora-Container-Base-Generic-Minimal-45-1.4.x86_64.oci.tar.xz) = 6cb5046c15bb3cada2a5ed76f86d8ee273b42bc99dbcd74d88c837788788a95d
# Fedora-Container-Toolbox-45-1.4.x86_64.oci.tar.xz: 348441640 bytes
SHA256 (Fedora-Container-Toolbox-45-1.4.x86_64.oci.tar.xz) = 77399e4a1f151f1b34bc4433abd09fcd8748cf84d4b3b0566c7a3d4c6bd35f98
";

    #[test]
    fn finds_checksum_filename_and_rejects_traversal() {
        assert_eq!(
            find_checksum_filename(SAMPLE_HTML).unwrap(),
            "Fedora-Container-45-1.4-x86_64-CHECKSUM"
        );
        assert!(find_checksum_filename(r#"<a href="../Fedora-Container-45-CHECKSUM">"#).is_err());
        assert!(find_checksum_filename("<a href='other.txt'>").is_err());
    }

    #[test]
    fn parses_generic_container_base_and_skips_minimal() {
        let minimal_first = "\
SHA256 (Fedora-Container-Base-Generic-Minimal-45-1.4.x86_64.oci.tar.xz) = 6cb5046c15bb3cada2a5ed76f86d8ee273b42bc99dbcd74d88c837788788a95d
SHA256 (Fedora-Container-Base-Generic-45-1.4.x86_64.oci.tar.xz) = CFD51BDC8A26BC6F23C6993145E19E9A2BE4C7AF2AEFA1F309C5E05E5BEAC197
";
        let (name, hash) = parse_container_base_checksum(minimal_first).unwrap();
        assert_eq!(
            name,
            "Fedora-Container-Base-Generic-45-1.4.x86_64.oci.tar.xz"
        );
        assert_eq!(
            hash,
            "cfd51bdc8a26bc6f23c6993145e19e9a2be4c7af2aefa1f309c5e05e5beac197"
        );
        assert_eq!(
            parse_container_base_checksum(SAMPLE_CHECKSUM).unwrap().0,
            "Fedora-Container-Base-Generic-45-1.4.x86_64.oci.tar.xz"
        );
        assert!(parse_container_base_checksum("SHA256 (foo) = abc\n").is_err());
    }

    #[test]
    fn resolves_one_hop_and_two_hop_oci_layers() {
        let base = std::env::temp_dir().join(format!("janus-oci-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let blobs = base.join("one/blobs/sha256");
        fs::create_dir_all(&blobs).unwrap();
        let m_hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let l1 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let l2 = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
        fs::write(
            base.join("one/index.json"),
            format!(r#"{{"manifests":[{{"digest":"sha256:{m_hash}"}}]}}"#),
        )
        .unwrap();
        fs::write(
            blobs.join(m_hash),
            format!(r#"{{"layers":[{{"digest":"sha256:{l1}"}},{{"digest":"sha256:{l2}"}}]}}"#),
        )
        .unwrap();
        assert_eq!(
            resolve_oci_layer_digests(&base.join("one")).unwrap(),
            vec![l1, l2]
        );

        let two_blobs = base.join("two/blobs/sha256");
        fs::create_dir_all(&two_blobs).unwrap();
        let idx_hash = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
        fs::write(
            base.join("two/index.json"),
            format!(r#"{{"manifests":[{{"digest":"sha256:{idx_hash}"}}]}}"#),
        )
        .unwrap();
        fs::write(
            two_blobs.join(idx_hash),
            format!(r#"{{"manifests":[{{"digest":"sha256:{m_hash}"}}]}}"#),
        )
        .unwrap();
        fs::write(
            two_blobs.join(m_hash),
            format!(r#"{{"layers":[{{"digest":"sha256:{l1}"}}]}}"#),
        )
        .unwrap();
        assert_eq!(
            resolve_oci_layer_digests(&base.join("two")).unwrap(),
            vec![l1]
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn rewrites_repo_mirrors() {
        let repo = "[fedora]\nmetalink=https://mirrors.fedoraproject.org/metalink?repo=fedora-45\n#baseurl=http://download.example/pub/fedora/linux/releases/$releasever/Everything/$basearch/os/\nenabled=1\n";
        let out = rewrite_repo_mirror(repo, "https://mirror.example.org/pub/fedora/linux/");
        assert!(out.contains("#metalink="));
        assert!(out.contains(
            "\nbaseurl=https://mirror.example.org/pub/fedora/linux/releases/$releasever/Everything/$basearch/os/\n"
        ));
    }

    #[test]
    fn skip_kernel_install_initrd_creates_removes_and_restores() {
        let base = std::env::temp_dir().join(format!("janus-kinst-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        // 1. Missing file is created during guard lifetime and removed on drop.
        let r_missing = base.join("missing");
        fs::create_dir_all(&r_missing).unwrap();
        let conf_missing = r_missing.join("etc/kernel/install.conf");
        {
            let _g = SkipKernelInstallInitrd::enable(&r_missing).unwrap();
            assert_eq!(
                fs::read_to_string(&conf_missing).unwrap(),
                "initrd_generator=none\n"
            );
        }
        assert!(!conf_missing.exists());

        // 2. Existing file is saved and restored on drop.
        let r_existing = base.join("existing");
        let conf_existing = r_existing.join("etc/kernel/install.conf");
        fs::create_dir_all(conf_existing.parent().unwrap()).unwrap();
        fs::write(&conf_existing, "layout=bls\n").unwrap();
        {
            let _g = SkipKernelInstallInitrd::enable(&r_existing).unwrap();
            assert_eq!(
                fs::read_to_string(&conf_existing).unwrap(),
                "initrd_generator=none\n"
            );
        }
        assert_eq!(fs::read_to_string(&conf_existing).unwrap(), "layout=bls\n");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn defer_hwdb_creates_executable_stub_and_cleans_up() {
        let base = std::env::temp_dir().join(format!("janus-hwdb-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let stub = base.join("usr/local/bin/systemd-hwdb");
        let macros = base.join("etc/rpm/macros.janus");
        {
            let _g = DeferHwdb::enable(&base).unwrap();
            assert_eq!(fs::read_to_string(&stub).unwrap(), "#!/bin/sh\nexit 0\n");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(&stub).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o755);
            }
            assert_eq!(fs::read(&macros).unwrap(), RPM_SCRIPT_PATH_MACRO);
        }
        assert!(!stub.exists());
        assert!(!macros.exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn supports_only_amd64_and_arm64() {
        let f = RpmFamily::fedora();
        assert!(f.supports("45", Arch::Amd64).is_ok());
        assert!(f.supports("45", Arch::Arm64).is_ok());
        for unsupported in [Arch::I386, Arch::Armhf, Arch::Riscv64, Arch::Loongarch64] {
            assert!(
                f.supports("45", unsupported).is_err(),
                "{unsupported} should be rejected"
            );
        }
    }

    #[test]
    fn cmdline_and_persistence_volumes_match_contract() {
        let f = RpmFamily::fedora();
        let arm = SystemTarget {
            arch: Arch::Arm64,
            variant: SERVER_DESKTOP_VARIANTS[0],
            qualified: false,
        };
        let c = f.live_cmdline(&arm, Persistence::Full);
        assert!(c.contains("janus.media=/live-arm64"));
        assert!(c.contains("janus.persist=persistence,persist-arm64"));
        assert!(c.contains("console=ttyAMA0"));
        assert!(c.contains("selinux=0"));

        let dsk = SystemTarget {
            arch: Arch::Amd64,
            variant: SERVER_DESKTOP_VARIANTS[1],
            qualified: true,
        };
        let dc = f.live_cmdline(&dsk, Persistence::Full);
        assert!(dc.contains("janus.media=/live-desktop-amd64"));
        assert!(dc.contains("janus.persist=persistence,p-dsk-amd64"));

        let inst = f.installed_cmdline(Arch::Amd64, "root-amd64");
        assert!(inst.contains("root=LABEL=root-amd64"));
        assert!(inst.contains("selinux=0"));

        let targets: Vec<SystemTarget> = Arch::ALL
            .into_iter()
            .map(|arch| SystemTarget {
                arch,
                variant: SERVER_DESKTOP_VARIANTS[0],
                qualified: false,
            })
            .collect();
        let d = crate::adapters::get("debian").unwrap();
        let a = crate::adapters::get("alpine").unwrap();
        for mode in [
            Persistence::None,
            Persistence::DataOnly,
            Persistence::Full,
            Persistence::Installed,
        ] {
            assert_eq!(
                f.persistence_volumes(mode, &targets),
                d.persistence_volumes(mode, &targets)
            );
            assert_eq!(
                f.persistence_volumes(mode, &targets),
                a.persistence_volumes(mode, &targets)
            );
        }
        assert_eq!(f.default_variant(), "server");
        assert_eq!(
            f.variants().iter().map(|v| v.id).collect::<Vec<_>>(),
            vec!["server", "desktop"]
        );
    }

    #[test]
    fn cache_key_is_non_empty_and_deterministic() {
        let f = RpmFamily::fedora();
        let k = f.cache_key();
        assert!(k.starts_with("init-") && k.len() > 8);
        assert_eq!(k, f.cache_key());
    }
}
