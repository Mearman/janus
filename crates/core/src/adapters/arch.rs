//! Adapter for Arch Linux (`amd64` via upstream Arch, `arm64` via Arch Linux ARM):
//! bootstraps a native `x86_64` `pacman` root from the official bootstrap tarball,
//! installs packages into the target chroot while skipping throwaway initramfs
//! hooks, and generates a single live initramfs with the shared `90janus` dracut module.

use crate::adapter::{
    BootArtifacts, Ctx, OsAdapter, PersistVolume, SyncReport, SystemTarget, VariantInfo,
};
use crate::adapters::common::{self, HostCa, HostResolv};
use crate::arch::Arch;
use crate::chroot::Chroot;
use crate::event::Event;
use crate::host;
use crate::runner::Cmd;
use crate::spec::Persistence;
use anyhow::{bail, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const DESKTOP_PACKAGES: &[&str] = &[
    "xorg-server",
    "xorg-xinit",
    "xf86-input-libinput",
    "xf86-video-fbdev",
    "mesa",
    "xfce4-session",
    "xfwm4",
    "xfce4-panel",
    "xfdesktop",
    "xfce4-settings",
    "xfce4-terminal",
    "thunar",
    "lightdm",
    "lightdm-gtk-greeter",
    "networkmanager",
    "ttf-dejavu",
    "adwaita-icon-theme",
    "polkit",
];

const DEFAULT_BOOTSTRAP_MIRROR: &str = "https://geo.mirror.pkgbuild.com";
const DEFAULT_ALARM_MIRROR: &str = "https://fl.us.mirror.archlinuxarm.org";
const BOOTSTRAP_TARBALL: &str = "archlinux-bootstrap-x86_64.tar.zst";

// Lock order (strictly outermost -> innermost): HOST_ROOT_LOCK -> BOOTSTRAP_CACHE_LOCK.
static HOST_ROOT_LOCK: Mutex<()> = Mutex::new(());
static BOOTSTRAP_CACHE_LOCK: Mutex<()> = Mutex::new(());

pub struct ArchLinux;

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

enum SavedHook {
    Missing,
    Bytes(Vec<u8>),
    Symlink(PathBuf),
}

/// Temporarily masks distro initramfs `libalpm` hooks under `etc/pacman.d/hooks/`
/// with `/dev/null` symlinks during `pacman` transactions so `install_boot` builds
/// the single `90janus` initramfs afterwards.
pub struct SkipInitramfsHooks {
    entries: Vec<(PathBuf, SavedHook)>,
}

const MASKED_HOOKS: &[&str] = &[
    "90-mkinitcpio-install.hook",
    "60-mkinitcpio-remove.hook",
    "90-dracut-install.hook",
    "60-dracut-remove.hook",
];

impl SkipInitramfsHooks {
    pub fn enable(rootfs: &Path) -> Result<Self> {
        let hooks_dir = rootfs.join("etc/pacman.d/hooks");
        fs::create_dir_all(&hooks_dir)?;
        let mut entries = Vec::with_capacity(MASKED_HOOKS.len());
        for name in MASKED_HOOKS {
            let p = hooks_dir.join(name);
            let orig = match fs::symlink_metadata(&p) {
                Ok(m) if m.file_type().is_symlink() => {
                    let target = fs::read_link(&p)?;
                    fs::remove_file(&p)?;
                    SavedHook::Symlink(target)
                }
                Ok(_) => {
                    let bytes = fs::read(&p)?;
                    fs::remove_file(&p)?;
                    SavedHook::Bytes(bytes)
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => SavedHook::Missing,
                Err(e) => return Err(e).with_context(|| format!("inspecting {}", p.display())),
            };
            #[cfg(unix)]
            std::os::unix::fs::symlink("/dev/null", &p)
                .with_context(|| format!("masking {}", p.display()))?;
            #[cfg(not(unix))]
            fs::write(&p, b"").with_context(|| format!("masking {}", p.display()))?;
            entries.push((p, orig));
        }
        Ok(Self { entries })
    }
}

impl Drop for SkipInitramfsHooks {
    fn drop(&mut self) {
        for (p, orig) in self.entries.drain(..) {
            let _ = fs::remove_file(&p);
            match orig {
                SavedHook::Missing => {}
                SavedHook::Bytes(b) => {
                    let _ = fs::write(&p, b);
                }
                SavedHook::Symlink(target) => {
                    #[cfg(unix)]
                    let _ = std::os::unix::fs::symlink(target, &p);
                    #[cfg(not(unix))]
                    let _ = target;
                }
            }
        }
    }
}

/// Extract the SHA-256 hex digest for `archlinux-bootstrap-x86_64.tar.zst` from `sha256sums.txt`.
pub fn parse_bootstrap_sha256(sums_text: &str) -> Result<String> {
    for line in sums_text.lines() {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        let clean_name = name.trim_start_matches('*');
        if clean_name == BOOTSTRAP_TARBALL && is_sha256_hex(hash) {
            return Ok(hash.to_ascii_lowercase());
        }
    }
    bail!("no SHA-256 entry for {BOOTSTRAP_TARBALL} found in sha256sums.txt");
}

/// Find a `.pkg.tar.xz` or `.pkg.tar.zst` filename matching `prefix` inside an HTML directory index.
pub fn find_pkg_filename(index_html: &str, prefix: &str) -> Result<String> {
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
            if candidate.starts_with(prefix)
                && (candidate.ends_with(".pkg.tar.xz") || candidate.ends_with(".pkg.tar.zst"))
                && !candidate.ends_with(".sig")
                && safe_filename(candidate)
            {
                return Ok(candidate.to_string());
            }
        }
    }
    bail!("no package matching '{prefix}' found in repository index")
}

/// Generate a per-architecture `pacman.conf` for installing into `/target` from `host-root`.
pub fn render_pacman_conf(arch: Arch, mirror: &str) -> String {
    let mirror = mirror.trim_end_matches('/');
    match arch {
        Arch::Amd64 => format!(
            "[options]\nArchitecture = x86_64\nSigLevel = Required DatabaseOptional\nLocalFileSigLevel = Optional\nDisableSandbox\nParallelDownloads = 5\n\n[core]\nServer = {mirror}/$repo/os/$arch\n\n[extra]\nServer = {mirror}/$repo/os/$arch\n"
        ),
        Arch::Arm64 => format!(
            "[options]\nArchitecture = aarch64\nSigLevel = Required DatabaseOptional\nLocalFileSigLevel = Optional\nDisableSandbox\nGPGDir = /etc/pacman.d/gnupg-alarm\nParallelDownloads = 5\n\n[core]\nServer = {mirror}/$arch/$repo\n\n[extra]\nServer = {mirror}/$arch/$repo\n"
        ),
        _ => String::new(),
    }
}

/// Locate the kernel binary for `arch` inside an Arch / ALARM `rootfs`.
pub fn find_arch_kernel(rootfs: &Path, kver: &str) -> Result<PathBuf> {
    let mod_vmlinuz = rootfs.join("usr/lib/modules").join(kver).join("vmlinuz");
    if mod_vmlinuz.is_file() {
        return Ok(mod_vmlinuz);
    }
    let alarm_image = rootfs.join("boot/Image");
    if alarm_image.is_file() {
        return Ok(alarm_image);
    }
    first_with_prefix(&rootfs.join("boot"), "vmlinuz-")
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

fn disable_pacman_sandbox_and_checkspace(conf_text: &str) -> String {
    let mut out = Vec::new();
    let mut added = false;
    for line in conf_text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("DownloadUser") || trimmed.starts_with("CheckSpace") {
            continue;
        }
        out.push(line.to_string());
        if trimmed == "[options]" && !added {
            out.push("DisableSandbox".to_string());
            added = true;
        }
    }
    if !added {
        out.insert(0, "DisableSandbox".to_string());
    }
    out.join("\n") + "\n"
}

fn detect_kver(rootfs: &Path) -> Result<String> {
    let mod_dir = rootfs.join("usr/lib/modules");
    let mut kvers = Vec::new();
    if mod_dir.is_dir() {
        for entry in fs::read_dir(&mod_dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                if let Some(name) = entry.file_name().to_str() {
                    kvers.push((name.to_string(), entry.path().join("modules.dep").is_file()));
                }
            }
        }
    }
    kvers.sort();
    if let Some((k, _)) = kvers.iter().find(|(_, has_dep)| *has_dep) {
        return Ok(k.clone());
    }
    kvers
        .into_iter()
        .map(|(k, _)| k)
        .next()
        .with_context(|| format!("no kernel modules found under {}", mod_dir.display()))
}

impl ArchLinux {
    fn repo_mirror(&self, ctx: &Ctx, arch: Arch) -> String {
        ctx.spec
            .mirror
            .as_deref()
            .unwrap_or(match arch {
                Arch::Arm64 => DEFAULT_ALARM_MIRROR,
                _ => DEFAULT_BOOTSTRAP_MIRROR,
            })
            .trim_end_matches('/')
            .to_string()
    }

    fn kernel_package<'a>(&self, ctx: &'a Ctx, arch: Arch) -> &'a str {
        if let Some(k) = ctx.spec.kernel_package.as_deref() {
            return k;
        }
        match arch {
            Arch::Arm64 => "linux-aarch64",
            _ => "linux",
        }
    }

    fn ensure_bootstrap_tarball(&self, ctx: &Ctx, cache: &Path) -> Result<(String, PathBuf)> {
        let base_url = format!("{DEFAULT_BOOTSTRAP_MIRROR}/iso/latest");
        let sums_url = format!("{base_url}/sha256sums.txt");
        let sums_text = ctx
            .runner
            .capture(ctx.rep, &Cmd::new("curl").args(["-fsSL", &sums_url]))
            .with_context(|| format!("fetching {sums_url}"))?;
        let expected_sha = parse_bootstrap_sha256(&sums_text)?;

        let _cache_guard = BOOTSTRAP_CACHE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fs::create_dir_all(cache)?;
        let tarball = cache.join(BOOTSTRAP_TARBALL);
        let cached_ok = tarball.is_file()
            && common::sha256_file_hex(&tarball)
                .map(|got| got == expected_sha)
                .unwrap_or(false);
        if !cached_ok {
            let tmp = cache.join(format!("{BOOTSTRAP_TARBALL}.part"));
            let _ = fs::remove_file(&tmp);
            ctx.runner.run(
                ctx.rep,
                &Cmd::new("curl")
                    .args(["-fsSL", "-o"])
                    .path(&tmp)
                    .arg(format!("{base_url}/{BOOTSTRAP_TARBALL}")),
            )?;
            let got = common::sha256_file_hex(&tmp)?;
            if got != expected_sha {
                let _ = fs::remove_file(&tmp);
                bail!(
                    "SHA-256 mismatch for {BOOTSTRAP_TARBALL}: expected {expected_sha}, got {got}"
                );
            }
            fs::rename(&tmp, &tarball)?;
        }
        Ok((expected_sha, tarball))
    }

    fn ensure_host_pacman_root(&self, ctx: &Ctx, need_alarm: bool) -> Result<PathBuf> {
        host::ensure_emulation(ctx.runner, ctx.rep, Arch::Amd64)?;
        let cache = ctx.spec.workdir.join("cache").join("arch");
        let (sha, tarball) = self.ensure_bootstrap_tarball(ctx, &cache)?;
        let host_root = cache.join("host-root");
        let ready = cache.join("host-root.ready");
        let expected_marker = format!("{sha}\npacman-v1\n");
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
            fs::create_dir_all(&host_root)?;
            ctx.runner.run(
                ctx.rep,
                &Cmd::new("sh")
                    .args([
                        "-c",
                        "zstd -dc \"$1\" | tar --numeric-owner --strip-components=1 -xf - -C \"$2\"",
                        "sh",
                    ])
                    .path(&tarball)
                    .path(&host_root),
            )?;
            let conf_path = host_root.join("etc/pacman.conf");
            if conf_path.is_file() {
                let raw = fs::read_to_string(&conf_path)?;
                fs::write(&conf_path, disable_pacman_sandbox_and_checkspace(&raw))?;
            }
            let mirrorlist_dir = host_root.join("etc/pacman.d");
            fs::create_dir_all(&mirrorlist_dir)?;
            fs::write(
                mirrorlist_dir.join("mirrorlist"),
                format!("Server = {DEFAULT_BOOTSTRAP_MIRROR}/$repo/os/$arch\n"),
            )?;
            {
                let _resolv = HostResolv::lend(&host_root)?;
                let ca = HostCa::lend(&host_root);
                let ch = Chroot::enter(ctx.runner, ctx.rep, &host_root)?;
                ca.run(&ch, "pacman-key", &["--init"])?;
                ca.run(&ch, "pacman-key", &["--populate", "archlinux"])?;
                let _ = ch.run("gpgconf", &["--kill", "all"]);
            }
            fs::write(&ready, &expected_marker)?;
        }
        if need_alarm {
            self.ensure_alarm_keyring(ctx, &cache, &host_root)?;
        }
        Ok(host_root)
    }

    fn ensure_alarm_keyring(&self, ctx: &Ctx, cache: &Path, host_root: &Path) -> Result<()> {
        let ready = cache.join("host-root-alarm.ready");
        if ready.is_file()
            && host_root
                .join("etc/pacman.d/gnupg-alarm/pubring.gpg")
                .is_file()
        {
            return Ok(());
        }
        let alarm_mirror = ctx
            .spec
            .mirror
            .as_deref()
            .unwrap_or(DEFAULT_ALARM_MIRROR)
            .trim_end_matches('/');
        let core_url = format!("{alarm_mirror}/aarch64/core/");
        let html = ctx
            .runner
            .capture(ctx.rep, &Cmd::new("curl").args(["-fsSL", &core_url]))
            .with_context(|| format!("fetching {core_url}"))?;
        let pkg_name = find_pkg_filename(&html, "archlinuxarm-keyring-")?;
        let pkg_path = {
            let _cache_guard = BOOTSTRAP_CACHE_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            fs::create_dir_all(cache)?;
            let path = cache.join(&pkg_name);
            if !path.is_file() {
                let tmp = cache.join(format!("{pkg_name}.part"));
                let _ = fs::remove_file(&tmp);
                ctx.runner.run(
                    ctx.rep,
                    &Cmd::new("curl")
                        .args(["-fsSL", "-o"])
                        .path(&tmp)
                        .arg(format!("{core_url}{pkg_name}")),
                )?;
                fs::rename(&tmp, &path)?;
            }
            path
        };

        let unpack = if pkg_name.ends_with(".zst") {
            "zstd -dc \"$1\" | tar --numeric-owner -xf - -C \"$2\" usr/share/pacman/keyrings"
        } else {
            "tar --numeric-owner -xJf \"$1\" -C \"$2\" usr/share/pacman/keyrings"
        };
        ctx.runner.run(
            ctx.rep,
            &Cmd::new("sh")
                .args(["-c", unpack, "sh"])
                .path(&pkg_path)
                .path(host_root),
        )?;

        {
            let gnupg_dir = host_root.join("etc/pacman.d/gnupg-alarm");
            fs::create_dir_all(&gnupg_dir)?;
            let ch = Chroot::enter(ctx.runner, ctx.rep, host_root)?;
            ch.run(
                "pacman-key",
                &["--gpgdir", "/etc/pacman.d/gnupg-alarm", "--init"],
            )?;
            ch.run(
                "pacman-key",
                &[
                    "--gpgdir",
                    "/etc/pacman.d/gnupg-alarm",
                    "--populate",
                    "archlinuxarm",
                ],
            )?;
            let _ = ch.run(
                "gpgconf",
                &["--homedir", "/etc/pacman.d/gnupg-alarm", "--kill", "all"],
            );
        }
        fs::write(&ready, format!("{pkg_name}\n"))?;
        Ok(())
    }

    fn with_host_pacman<T>(
        &self,
        ctx: &Ctx,
        arch: Arch,
        rootfs: &Path,
        f: impl FnOnce(&HostCa, &Chroot, &str, &str) -> Result<T>,
    ) -> Result<T> {
        let _host_guard = HOST_ROOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let host_root = self.ensure_host_pacman_root(ctx, arch == Arch::Arm64)?;
        let cfg_name = format!("pacman-janus-{arch}.conf");
        let cfg_host_path = host_root.join("etc").join(&cfg_name);
        let mirror = self.repo_mirror(ctx, arch);
        fs::write(&cfg_host_path, render_pacman_conf(arch, &mirror))?;
        let cfg_in_chroot = format!("/etc/{cfg_name}");
        let pkg_cache_in_chroot = format!("/var/cache/pacman/pkg-{arch}");
        fs::create_dir_all(
            host_root
                .join("var/cache/pacman")
                .join(format!("pkg-{arch}")),
        )?;

        let target_mount = host_root.join("target");
        // Drop order: host_ch -> _target_ch -> _bind -> ca -> _resolv -> _host_guard.
        let _resolv = HostResolv::lend(&host_root)?;
        let ca = HostCa::lend(&host_root);
        let _bind = BindMount::new(ctx.runner, ctx.rep, rootfs, &target_mount)?;
        let _target_ch = Chroot::enter(ctx.runner, ctx.rep, &target_mount)?;
        let host_ch = Chroot::enter(ctx.runner, ctx.rep, &host_root)?;
        f(&ca, &host_ch, &cfg_in_chroot, &pkg_cache_in_chroot)
    }
}

impl OsAdapter for ArchLinux {
    fn id(&self) -> &'static str {
        "arch"
    }

    fn variants(&self) -> &'static [VariantInfo] {
        common::SERVER_DESKTOP_VARIANTS
    }

    fn default_suite(&self) -> &'static str {
        "rolling"
    }

    fn required_tools(&self) -> &'static [&'static str] {
        &["curl", "tar", "zstd"]
    }

    fn squashfs_compression(&self, arch: Arch) -> &'static [&'static str] {
        match arch {
            // Arch Linux ARM's linux-aarch64 kernel builds squashfs without zstd support.
            Arch::Arm64 => &["-comp", "gzip"],
            _ => &["-comp", "zstd", "-Xcompression-level", "6"],
        }
    }

    fn cache_key(&self) -> String {
        common::dracut_cache_key()
    }

    fn supports(&self, _suite: &str, arch: Arch) -> Result<()> {
        match arch {
            Arch::Amd64 | Arch::Arm64 => Ok(()),
            Arch::Armhf => bail!(
                "arch linux arm armv7h does not package grub; use ubuntu, debian or alpine for armhf"
            ),
            Arch::I386 => bail!("arch linux dropped 32-bit x86 (i386); use debian or alpine for i386"),
            Arch::Riscv64 => bail!(
                "arch linux has no official riscv64 repository; use ubuntu, debian (trixie) or alpine for riscv64"
            ),
            Arch::Loongarch64 => bail!(
                "arch linux has no official loongarch64 repository; use alpine for loongarch64"
            ),
        }
    }

    fn fetch_rootfs(&self, ctx: &Ctx, arch: Arch, variant: &str, dest: &Path) -> Result<()> {
        host::ensure_emulation(ctx.runner, ctx.rep, arch)?;

        for rel in [
            "var/lib/pacman",
            "etc/pacman.d/hooks",
            "boot",
            "etc",
            "proc",
            "sys",
            "dev",
            "dev/pts",
        ] {
            fs::create_dir_all(dest.join(rel))?;
        }

        let kernel = self.kernel_package(ctx, arch);
        let keyring = match arch {
            Arch::Arm64 => "archlinuxarm-keyring",
            _ => "archlinux-keyring",
        };
        let mut pkgs = vec![
            "base",
            "systemd",
            "systemd-sysvcompat",
            "dbus-broker",
            "kmod",
            "sudo",
            "iproute2",
            "util-linux",
            "findutils",
            "e2fsprogs",
            "squashfs-tools",
            "dracut",
            "grub",
            "bash",
            "shadow",
            "gawk",
            "cpio",
            "gzip",
            "zstd",
            "xz",
            keyring,
            kernel,
        ];
        if variant == "desktop" {
            pkgs.extend_from_slice(DESKTOP_PACKAGES);
        }
        let _skip_hooks = SkipInitramfsHooks::enable(dest)?;
        self.with_host_pacman(ctx, arch, dest, |ca, ch, cfg, cachedir| {
            let mut args = vec![
                "--noconfirm",
                "--needed",
                "--config",
                cfg,
                "--root",
                "/target",
                "--cachedir",
                cachedir,
                "--hookdir",
                "/target/etc/pacman.d/hooks",
                "-Sy",
            ];
            args.extend(pkgs.iter().copied());
            ca.run(ch, "pacman", &args)
        })?;

        let mirror = self.repo_mirror(ctx, arch);
        let target_mirrorlist = dest.join("etc/pacman.d/mirrorlist");
        fs::create_dir_all(target_mirrorlist.parent().unwrap())?;
        let line = match arch {
            Arch::Arm64 => format!("Server = {mirror}/$arch/$repo\n"),
            _ => format!("Server = {mirror}/$repo/os/$arch\n"),
        };
        fs::write(&target_mirrorlist, line)?;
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
        let _skip_hooks = SkipInitramfsHooks::enable(rootfs)?;
        self.with_host_pacman(ctx, arch, rootfs, |ca, ch, cfg, cachedir| {
            for p in packages {
                let available = ca
                    .capture(
                        ch,
                        "pacman",
                        &["--config", cfg, "--root", "/target", "-Si", p],
                    )
                    .is_ok();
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
                let mut args = vec![
                    "--noconfirm",
                    "--needed",
                    "--config",
                    cfg,
                    "--root",
                    "/target",
                    "--cachedir",
                    cachedir,
                    "--hookdir",
                    "/target/etc/pacman.d/hooks",
                    "-S",
                ];
                args.extend(report.installed.iter().map(|s| s.as_str()));
                ca.run(ch, "pacman", &args)?;
            }
            Ok(())
        })?;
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
            if !rootfs
                .join("usr/lib/modules")
                .join(&kver)
                .join("modules.dep")
                .is_file()
            {
                ch.run("depmod", &[&kver])?;
            }
            ch.run(
                "dracut",
                &[
                    "--no-hostonly",
                    "--force",
                    "--conf",
                    "/dev/null",
                    "--confdir",
                    "/tmp/janus-dracut-empty",
                    "--modules",
                    "bash base rootfs-block udev-rules fs-lib initqueue janus",
                    "--kver",
                    &kver,
                    "/boot/initramfs-janus.img",
                ],
            )?;
        }
        let _ = fs::remove_dir_all(&empty_confdir);
        let _ = fs::remove_dir_all(rootfs.join("var/cache/pacman/pkg"));

        let kernel_src = find_arch_kernel(rootfs, &kver)?;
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
        common::janus_live_cmdline(target, persistence, &[])
    }

    fn installed_cmdline(&self, arch: Arch, root_label: &str) -> String {
        format!(
            "root=LABEL={root_label} rw console=tty0 console={} loglevel=7",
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
        let dir = std::env::temp_dir().join(format!("janus-arch-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_bootstrap_sha256_and_rejects_other_entries() {
        let hex = "9aae9261f3cbbbec396f73ca0173834f0f451e33679ad753f1a80a0dec7eeb0c";
        let sums = format!(
            "0000000000000000000000000000000000000000000000000000000000000000  archlinux-x86_64.iso\n{hex}  archlinux-bootstrap-x86_64.tar.zst\n"
        );
        assert_eq!(parse_bootstrap_sha256(&sums).unwrap(), hex);
        assert!(parse_bootstrap_sha256("deadbeef  other.tar.zst").is_err());
    }

    #[test]
    fn finds_keyring_package_and_rejects_sigs_and_traversal() {
        let html = r#"
<a href="../archlinuxarm-keyring-bad.pkg.tar.xz">up</a>
<a href="archlinuxarm-keyring-20240419-2-any.pkg.tar.xz.sig">sig</a>
<a href="archlinuxarm-keyring-20240419-2-any.pkg.tar.xz">pkg</a>
"#;
        assert_eq!(
            find_pkg_filename(html, "archlinuxarm-keyring-").unwrap(),
            "archlinuxarm-keyring-20240419-2-any.pkg.tar.xz"
        );
        assert!(find_pkg_filename("<a href='foo.sig'>sig</a>", "archlinuxarm-keyring-").is_err());
    }

    #[test]
    fn renders_per_arch_pacman_conf_with_custom_or_default_mirrors() {
        let amd = render_pacman_conf(Arch::Amd64, "https://example.org/arch/");
        assert!(amd.contains("Architecture = x86_64"));
        assert!(amd.contains("DisableSandbox"));
        assert!(!amd.contains("gnupg-alarm"));
        assert!(amd.contains("Server = https://example.org/arch/$repo/os/$arch"));

        let arm = render_pacman_conf(Arch::Arm64, DEFAULT_ALARM_MIRROR);
        assert!(arm.contains("Architecture = aarch64"));
        assert!(arm.contains("GPGDir = /etc/pacman.d/gnupg-alarm"));
        assert!(arm.contains("Server = https://fl.us.mirror.archlinuxarm.org/$arch/$repo"));
    }

    #[test]
    fn supports_only_amd64_and_arm64() {
        let a = ArchLinux;
        assert!(a.supports("rolling", Arch::Amd64).is_ok());
        assert!(a.supports("rolling", Arch::Arm64).is_ok());
        for bad in [Arch::I386, Arch::Armhf, Arch::Riscv64, Arch::Loongarch64] {
            let msg = a.supports("rolling", bad).unwrap_err().to_string();
            assert!(msg.contains("alpine") || msg.contains("debian"));
        }
    }

    #[test]
    fn finds_kernel_across_arch_and_alarm_layouts() {
        let dir = temp_dir("kernels");
        let r1 = dir.join("arch-x64");
        fs::create_dir_all(r1.join("usr/lib/modules/7.3.9-arch1-1")).unwrap();
        fs::write(r1.join("usr/lib/modules/7.3.9-arch1-1/vmlinuz"), "x64").unwrap();
        assert_eq!(
            find_arch_kernel(&r1, "7.3.9-arch1-1").unwrap(),
            r1.join("usr/lib/modules/7.3.9-arch1-1/vmlinuz")
        );

        let r2 = dir.join("alarm-a64");
        fs::create_dir_all(r2.join("boot")).unwrap();
        fs::write(r2.join("boot/Image"), "arm64").unwrap();
        assert_eq!(
            find_arch_kernel(&r2, "7.3.8-2-aarch64-ARCH").unwrap(),
            r2.join("boot/Image")
        );

        let r3 = dir.join("fallback");
        fs::create_dir_all(r3.join("boot")).unwrap();
        fs::write(r3.join("boot/vmlinuz-custom"), "cust").unwrap();
        assert_eq!(
            find_arch_kernel(&r3, "custom").unwrap(),
            r3.join("boot/vmlinuz-custom")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skip_initramfs_hooks_masks_and_restores() {
        let dir = temp_dir("hooks");
        let hooks = dir.join("etc/pacman.d/hooks");
        fs::create_dir_all(&hooks).unwrap();
        fs::write(hooks.join("90-mkinitcpio-install.hook"), b"orig").unwrap();
        {
            let _guard = SkipInitramfsHooks::enable(&dir).unwrap();
            for h in MASKED_HOOKS {
                let meta = fs::symlink_metadata(hooks.join(h)).unwrap();
                #[cfg(unix)]
                {
                    assert!(meta.file_type().is_symlink());
                    assert_eq!(
                        fs::read_link(hooks.join(h)).unwrap(),
                        Path::new("/dev/null")
                    );
                }
                let _ = meta;
            }
        }
        assert_eq!(
            fs::read(hooks.join("90-mkinitcpio-install.hook")).unwrap(),
            b"orig"
        );
        assert!(fs::symlink_metadata(hooks.join("90-dracut-install.hook")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cmdline_volumes_and_cache_key_match_contract() {
        let a = ArchLinux;
        assert_eq!(a.id(), "arch");
        assert_eq!(a.default_suite(), "rolling");
        assert_eq!(a.variants().len(), 2);
        let targets =
            SystemTarget::resolve_all(&a, "rolling", &[], &[Arch::Amd64, Arch::Arm64]).unwrap();
        let c = a.live_cmdline(&targets[1], Persistence::Full);
        assert!(c.contains("janus.media=/live-arm64"));
        assert!(c.contains("console=ttyAMA0"));
        assert!(c.contains("janus.persist=persistence,persist-arm64"));
        let vols = a.persistence_volumes(Persistence::Full, &targets);
        assert_eq!(vols.len(), 3);
        let multi = SystemTarget::resolve_all(
            &a,
            "rolling",
            &["server".into(), "desktop".into()],
            &[Arch::Amd64, Arch::Arm64],
        )
        .unwrap();
        let c_desk = a.live_cmdline(&multi[3], Persistence::Full);
        assert!(c_desk.contains("janus.media=/live-desktop-arm64"));
        assert!(c_desk.contains("janus.persist=persistence,p-dsk-arm64"));
        let inst = a.installed_cmdline(Arch::Amd64, "root-amd64");
        assert!(inst.contains("root=LABEL=root-amd64"));
        assert!(inst.contains("loglevel=7"));
        let k = a.cache_key();
        assert!(!k.is_empty());
        assert_eq!(k, a.cache_key());
        assert!(a.squashfs_compression(Arch::Arm64).contains(&"gzip"));
        assert!(a.squashfs_compression(Arch::Amd64).contains(&"zstd"));
    }
}
