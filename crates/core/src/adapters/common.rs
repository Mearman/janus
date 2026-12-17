//! Shared helpers reused across OS adapters: persistence volume layout,
//! kernel command lines, zboot unpacking, chroot CA/DNS guards, systemd
//! live configuration, and the 90janus dracut module.

use crate::adapter::{set_mode, Ctx, PersistVolume, SystemTarget, VariantInfo};
use crate::arch::Arch;
use crate::chroot::Chroot;
use crate::runner::Cmd;
use crate::spec::Persistence;
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

/// Label of the persistence volume shared by every architecture and variant.
pub const SHARED_LABEL: &str = "persistence";

/// Standard two-variant offering (`server` + `desktop`) shared by traditional distros.
pub const SERVER_DESKTOP_VARIANTS: &[VariantInfo] = &[
    VariantInfo {
        id: "server",
        label: "Server",
        description: "Minimal headless system",
        short_id: "srv",
    },
    VariantInfo {
        id: "desktop",
        label: "Desktop",
        description: "Graphical desktop (XFCE + LightDM)",
        short_id: "dsk",
    },
];

/// Shared POSIX `sh` live-boot helpers (`janus_mount_live`, etc.).
pub const LIVE_INIT_SH: &str = include_str!("live_init.sh");
const DRACUT_MODULE_SETUP: &str = include_str!("dracut/module-setup.sh");
const DRACUT_PARSE_JANUS: &str = include_str!("dracut/parse-janus.sh");
const DRACUT_MOUNT_JANUS: &str = include_str!("dracut/mount-janus.sh");

/// Label of the per-architecture persistence volume (legacy unqualified helper).
pub fn arch_label(arch: Arch) -> String {
    format!("persist-{}", arch.deb())
}

/// Persistence volumes matching the shared `persistence.conf` scheme across `targets`.
pub fn persistence_volumes(
    persistence: Persistence,
    targets: &[SystemTarget],
) -> Vec<PersistVolume> {
    let shared = PersistVolume {
        label: SHARED_LABEL.into(),
        arch: None,
        variant: None,
        conf_name: "persistence.conf".into(),
        conf: "/home\n".into(),
    };
    match persistence {
        Persistence::None | Persistence::Installed => vec![],
        Persistence::DataOnly => vec![shared],
        Persistence::Full => {
            let mut v = vec![shared];
            for t in targets {
                v.push(PersistVolume {
                    label: t.persist_label(),
                    arch: Some(t.arch),
                    variant: Some(t.variant.id.into()),
                    conf_name: "persistence.conf".into(),
                    // Per-system directories; /home is shared.
                    conf: "/etc union\n/usr union\n/var union\n/opt union\n".into(),
                });
            }
            v
        }
    }
}

/// Kernel command line for adapters booted by `live_init.sh` (`janus.media=`,
/// `janus.persist=`), plus any distribution-specific extra parameters.
pub fn janus_live_cmdline(
    target: &SystemTarget,
    persistence: Persistence,
    extra: &[&str],
) -> String {
    let media_dir = target.media_dir();
    let mut c = format!(
        "janus.media=/{media_dir} console=tty0 console={}",
        target.arch.serial_console()
    );
    match persistence {
        Persistence::DataOnly => c.push_str(&format!(" janus.persist={SHARED_LABEL}")),
        Persistence::Full => c.push_str(&format!(
            " janus.persist={SHARED_LABEL},{}",
            target.persist_label()
        )),
        Persistence::None | Persistence::Installed => {}
    }
    for arg in extra {
        if !arg.is_empty() {
            c.push(' ');
            c.push_str(arg);
        }
    }
    c
}

/// Deterministic 64-bit FNV-1a cache tag over embedded script contents.
pub fn fnv1a_hex(parts: &[&str]) -> String {
    let mut h = 0xcbf29ce484222325u64;
    for part in parts {
        for b in part.bytes() {
            h = (h ^ b as u64).wrapping_mul(0x100000001b3);
        }
        h = (h ^ 0xff).wrapping_mul(0x100000001b3);
    }
    format!("init-{h:016x}")
}

/// Lowercase SHA-256 hex digest of a file on disk.
pub fn sha256_file_hex(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

/// Install the `90janus` dracut module into `rootfs/usr/lib/dracut/modules.d/90janus`.
pub fn install_dracut_module(rootfs: &Path) -> Result<()> {
    let dir = rootfs.join("usr/lib/dracut/modules.d/90janus");
    fs::create_dir_all(&dir)?;
    for (name, content, mode) in [
        ("module-setup.sh", DRACUT_MODULE_SETUP, 0o755),
        ("parse-janus.sh", DRACUT_PARSE_JANUS, 0o755),
        ("mount-janus.sh", DRACUT_MOUNT_JANUS, 0o755),
        ("live-init.sh", LIVE_INIT_SH, 0o644),
    ] {
        let p = dir.join(name);
        fs::write(&p, content)?;
        set_mode(&p, mode)?;
    }
    Ok(())
}

/// Cache key tracking changes to the shared live init and dracut module scripts.
pub fn dracut_cache_key() -> String {
    fnv1a_hex(&[
        LIVE_INIT_SH,
        DRACUT_MODULE_SETUP,
        DRACUT_PARSE_JANUS,
        DRACUT_MOUNT_JANUS,
    ])
}

/// Marker at offset 4 of a Linux EFI "zboot" kernel: a PE stub whose payload is the real kernel, compressed.
const ZBOOT_MAGIC: &[u8; 4] = b"zimg";
/// Offset of the `ARM\x64` magic inside an uncompressed arm64 kernel image (other architectures use other magics).
const ARM64_IMAGE_MAGIC_AT: usize = 56;

/// Where the compressed payload of a zboot kernel sits and how it is compressed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Zboot {
    offset: usize,
    size: usize,
    compression: String,
}

/// Read the zboot header of `image` (offset and size of the payload as little-endian u32s at 8 and 12,
/// the compression name at 24), or `None` when `image` is not a zboot kernel or its header is inconsistent.
pub(crate) fn zboot_header(image: &[u8]) -> Option<Zboot> {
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
/// EFI zboot images (used by e.g. Alpine and Fedora arm64 kernels) cannot be started by GRUB's EFI
/// loader (`cannot load image`), while the uncompressed image loads directly. Non-zboot kernels are
/// left unchanged.
pub fn unpack_zboot(ctx: &Ctx, arch: Arch, kernel: &Path) -> Result<()> {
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
    // An arm64 image carries its own magic; for other architectures the check is that the result is
    // non-empty and not itself another zboot wrapper.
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

/// The host's CA bundle (named by `SSL_CERT_FILE`) copied into a root for the duration
/// of a step, then removed, so no host CA ends up in the image.
pub struct HostCa(Option<PathBuf>);

impl HostCa {
    pub const IN_ROOT: &'static str = "/tmp/janus-host-ca.crt";

    pub fn lend(rootfs: &Path) -> Self {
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

    /// Run `program` in `ch`, exposing the borrowed CA bundle via `SSL_CERT_FILE` when present.
    pub fn run(&self, ch: &Chroot, program: &str, args: &[&str]) -> Result<()> {
        if self.0.is_none() {
            return ch.run(program, args);
        }
        let var = format!("SSL_CERT_FILE={}", Self::IN_ROOT);
        let mut all = vec![var.as_str(), program];
        all.extend_from_slice(args);
        ch.run("env", &all)
    }

    /// Capture stdout from `program` in `ch`, exposing the borrowed CA bundle when present.
    pub fn capture(&self, ch: &Chroot, program: &str, args: &[&str]) -> Result<String> {
        if self.0.is_none() {
            return ch.capture(program, args);
        }
        let var = format!("SSL_CERT_FILE={}", Self::IN_ROOT);
        let mut all = vec![var.as_str(), program];
        all.extend_from_slice(args);
        ch.capture("env", &all)
    }
}

impl Drop for HostCa {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = fs::remove_file(p);
        }
    }
}

enum OrigResolv {
    Missing,
    File(Vec<u8>),
    Symlink(PathBuf),
}

/// Temporarily provides a working `/etc/resolv.conf` inside `rootfs` for chroot package
/// installations, restoring the original file or symlink on drop.
pub struct HostResolv {
    target: PathBuf,
    orig: OrigResolv,
}

impl HostResolv {
    pub fn lend(rootfs: &Path) -> Result<Self> {
        Self::lend_from(
            rootfs,
            Path::new("/etc/resolv.conf"),
            Path::new("/run/systemd/resolve/resolv.conf"),
        )
    }

    pub(crate) fn lend_from(
        rootfs: &Path,
        host_resolv: &Path,
        host_systemd_resolv: &Path,
    ) -> Result<Self> {
        let target = rootfs.join("etc/resolv.conf");
        let orig = match fs::symlink_metadata(&target) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let link = fs::read_link(&target)?;
                    fs::remove_file(&target)?;
                    OrigResolv::Symlink(link)
                } else {
                    OrigResolv::File(fs::read(&target)?)
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => OrigResolv::Missing,
            Err(e) => return Err(e).with_context(|| format!("inspecting {}", target.display())),
        };

        let content = read_usable_resolv(host_resolv, host_systemd_resolv)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target, content).with_context(|| format!("writing {}", target.display()))?;
        Ok(Self { target, orig })
    }
}

impl Drop for HostResolv {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.target);
        match &self.orig {
            OrigResolv::Missing => {}
            OrigResolv::File(bytes) => {
                let _ = fs::write(&self.target, bytes);
            }
            OrigResolv::Symlink(link) => {
                #[cfg(unix)]
                let _ = std::os::unix::fs::symlink(link, &self.target);
                #[cfg(not(unix))]
                let _ = link;
            }
        }
    }
}

fn read_usable_resolv(host_resolv: &Path, host_systemd_resolv: &Path) -> Result<Vec<u8>> {
    let raw = fs::read_to_string(host_resolv)
        .with_context(|| format!("reading {}", host_resolv.display()))?;
    let mut nameservers = raw.lines().filter_map(|line| {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        trimmed.strip_prefix("nameserver").map(str::trim)
    });
    let first = nameservers.next();
    let stub_only = first.is_some()
        && std::iter::once(first.unwrap())
            .chain(nameservers)
            .all(|ns| ns == "127.0.0.53");
    if stub_only && host_systemd_resolv.is_file() {
        if let Ok(upstream) = fs::read(host_systemd_resolv) {
            return Ok(upstream);
        }
    }
    Ok(raw.into_bytes())
}

fn write_systemd_timeouts(rootfs: &Path) -> Result<()> {
    // Fedora 45 (systemd 262) lowered default device/start timeouts to 45s,
    // which can expire before systemd-udevd finishes coldplugging /dev/disk/by-label/*
    // and serial consoles on slow USB media or QEMU TCG emulation.
    let conf_dir = rootfs.join("etc/systemd/system.conf.d");
    fs::create_dir_all(&conf_dir)?;
    fs::write(
        conf_dir.join("90-janus.conf"),
        "[Manager]\nDefaultDeviceTimeoutSec=180s\nDefaultTimeoutStartSec=180s\n",
    )?;
    Ok(())
}

pub(crate) fn has_systemd_unit(rootfs: &Path, unit: &str) -> bool {
    [
        "usr/lib/systemd/system",
        "lib/systemd/system",
        "etc/systemd/system",
    ]
    .iter()
    .any(|dir| {
        let p = rootfs.join(dir).join(unit);
        match fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_symlink() => fs::read_link(&p)
                .map(|t| t != Path::new("/dev/null"))
                .unwrap_or(false),
            Ok(_) => true,
            Err(_) => false,
        }
    })
}

/// Options controlling live system desktop/network setup in systemd-based roots.
pub struct LiveSystemOpts<'a> {
    pub admin_group: &'a str,
    pub variant: &'a str,
    pub prefer_network_manager: bool,
    pub graphical_target: bool,
    pub lightdm_session: Option<&'a str>,
}

impl<'a> LiveSystemOpts<'a> {
    pub fn server(admin_group: &'a str) -> Self {
        Self {
            admin_group,
            variant: "server",
            prefer_network_manager: false,
            graphical_target: false,
            lightdm_session: None,
        }
    }

    pub fn desktop(
        admin_group: &'a str,
        variant: &'a str,
        lightdm_session: Option<&'a str>,
    ) -> Self {
        Self {
            admin_group,
            variant,
            prefer_network_manager: true,
            graphical_target: true,
            lightdm_session,
        }
    }
}

/// Record the active variant name inside the rootfs for runtime inspection and self-test markers.
pub fn write_janus_variant(rootfs: &Path, variant: &str) -> Result<()> {
    let etc = rootfs.join("etc");
    fs::create_dir_all(&etc)?;
    fs::write(etc.join("janus-variant"), format!("{variant}\n"))?;
    Ok(())
}

/// Write a LightDM drop-in enabling passwordless autologin for `user` into `session`.
pub fn configure_lightdm_autologin(rootfs: &Path, user: &str, session: Option<&str>) -> Result<()> {
    let dir = rootfs.join("etc/lightdm/lightdm.conf.d");
    fs::create_dir_all(&dir)?;
    let mut conf = format!("[Seat:*]\nautologin-user={user}\nautologin-user-timeout=0\n");
    if let Some(s) = session {
        conf.push_str(&format!("user-session={s}\n"));
    }
    fs::write(dir.join("50-janus-autologin.conf"), conf)?;
    Ok(())
}

/// Point `/etc/systemd/system/default.target` at `graphical.target` when `graphical` is true.
pub fn set_systemd_default_target(rootfs: &Path, graphical: bool) -> Result<()> {
    if !graphical {
        return Ok(());
    }
    let unit_base = if rootfs
        .join("usr/lib/systemd/system/graphical.target")
        .exists()
    {
        "/usr/lib/systemd/system"
    } else if rootfs.join("lib/systemd/system/graphical.target").exists() {
        "/lib/systemd/system"
    } else {
        "/usr/lib/systemd/system"
    };
    let sys_etc = rootfs.join("etc/systemd/system");
    fs::create_dir_all(&sys_etc)?;
    let target = sys_etc.join("default.target");
    if fs::symlink_metadata(&target).is_ok() {
        let _ = fs::remove_file(&target);
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(format!("{unit_base}/graphical.target"), &target)?;
    #[cfg(not(unix))]
    fs::write(
        &target,
        format!("# symlink -> {unit_base}/graphical.target\n"),
    )?;
    Ok(())
}

fn existing_groups(rootfs: &Path, candidates: &[&str]) -> Vec<String> {
    let Ok(group_file) = fs::read_to_string(rootfs.join("etc/group")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for g in candidates {
        let prefix = format!("{g}:");
        if group_file.lines().any(|l| l.starts_with(&prefix)) {
            out.push((*g).to_string());
        }
    }
    out
}

/// Shared live configuration for systemd-based distributions (hostname, wired DHCP,
/// passwordless `user:live` in `admin_group`, serial autologin, and optional self-test).
pub fn configure_systemd_live(
    ctx: &Ctx,
    arch: Arch,
    rootfs: &Path,
    admin_group: &str,
) -> Result<()> {
    configure_systemd_live_opts(ctx, arch, rootfs, &LiveSystemOpts::server(admin_group))
}

/// Shared live configuration parameterized for server or graphical desktop variants.
pub fn configure_systemd_live_opts(
    ctx: &Ctx,
    arch: Arch,
    rootfs: &Path,
    opts: &LiveSystemOpts<'_>,
) -> Result<()> {
    write_janus_variant(rootfs, opts.variant)?;
    fs::write(rootfs.join("etc/hostname"), "janus\n")?;
    fs::write(
        rootfs.join("etc/hosts"),
        "127.0.0.1 localhost\n127.0.1.1 janus\n",
    )?;
    write_systemd_timeouts(rootfs)?;

    let mut enable_units: Vec<&str> = Vec::new();
    if opts.prefer_network_manager && has_systemd_unit(rootfs, "NetworkManager.service") {
        if rootfs
            .join("usr/lib/NetworkManager/conf.d/10-globally-managed-devices.conf")
            .is_file()
        {
            let nm_conf = rootfs.join("etc/NetworkManager/conf.d");
            fs::create_dir_all(&nm_conf)?;
            fs::write(
                nm_conf.join("10-janus-managed.conf"),
                "[keyfile]\nunmanaged-devices=none\n",
            )?;
        }
        enable_units.push("NetworkManager.service");
    } else if has_systemd_unit(rootfs, "systemd-networkd.service") {
        // DHCP on any wired interface via systemd-networkd.
        let net = rootfs.join("etc/systemd/network");
        fs::create_dir_all(&net)?;
        fs::write(
            net.join("20-wired.network"),
            "[Match]\nName=en* eth*\n\n[Network]\nDHCP=yes\n",
        )?;
        enable_units.push("systemd-networkd.service");
    } else if has_systemd_unit(rootfs, "NetworkManager.service") {
        enable_units.push("NetworkManager.service");
    }
    if has_systemd_unit(rootfs, "systemd-resolved.service") {
        enable_units.push("systemd-resolved.service");
    }
    if let Some(session) = opts.lightdm_session {
        configure_lightdm_autologin(rootfs, "user", Some(session))?;
        if has_systemd_unit(rootfs, "lightdm.service") {
            enable_units.push("lightdm.service");
        }
    }
    set_systemd_default_target(rootfs, opts.graphical_target)?;

    let ch = Chroot::enter(ctx.runner, ctx.rep, rootfs)?;
    if ch.run("id", &["user"]).is_err() {
        ch.run(
            "useradd",
            &[
                "-m",
                "-d",
                "/home/user",
                "-s",
                "/bin/bash",
                "-G",
                opts.admin_group,
                "user",
            ],
        )?;
    }
    if opts.graphical_target {
        if opts.lightdm_session.is_some() {
            // Arch's /etc/pam.d/lightdm-autologin requires the `autologin` group to exist.
            ch.run("groupadd", &["-rf", "autologin"])?;
        }
        let desktop_groups = existing_groups(
            rootfs,
            &[
                "video",
                "render",
                "audio",
                "input",
                "netdev",
                "plugdev",
                "autologin",
            ],
        );
        if !desktop_groups.is_empty() {
            let joined = desktop_groups.join(",");
            ch.run("usermod", &["-a", "-G", &joined, "user"])?;
        }
    }
    ch.run("sh", &["-c", "echo 'user:live' | chpasswd"])?;
    let sudoers = rootfs.join("etc/sudoers.d");
    fs::create_dir_all(&sudoers)?;
    let sudo_rule = sudoers.join("90-janus");
    fs::write(&sudo_rule, "user ALL=(ALL) NOPASSWD:ALL\n")?;
    set_mode(&sudo_rule, 0o440)?;
    if !enable_units.is_empty() {
        let mut args = vec!["enable"];
        args.extend(enable_units);
        ch.run("systemctl", &args)?;
    }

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
        install_systemd_selftest(rootfs)?;
        ch.run("systemctl", &["enable", "janus-selftest.service"])?;
    }
    Ok(())
}

/// Boot-time self-test for systemd distributions: prints markers on the console so
/// the harness can check which architecture booted and whether `/home` is shared.
pub fn install_systemd_selftest(rootfs: &Path) -> Result<()> {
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
# System-level marker: lives in /etc, which a per-system overlay may persist.
g=/etc/janus-sysfile
[ -e "$g" ] || echo "sys-written-on-$arch" > "$g" 2>/dev/null
variant=default
[ -r /etc/janus-variant ] && variant=$(cat /etc/janus-variant 2>/dev/null)
osv=$(. /etc/os-release 2>/dev/null && printf '%s' "${PRETTY_NAME:-unknown}")
layers=""
for pair in "/.janus-shared:common" "/.janus-shared-arch:arch" "/.janus-shared-variant:variant"; do
    p=${pair%%:*}; n=${pair##*:}
    [ -e "$p" ] && layers="${layers:+$layers,}$n"
done
# The harness stops the VM abruptly, so flush before reporting.
sync
{
    echo "JANUS-BOOT-OK arch=$arch"
    echo "JANUS-VARIANT: $variant"
    echo "JANUS-OS-VERSION: $osv"
    echo "JANUS-HOME-SOURCE: $(findmnt -no SOURCE,FSTYPE /home 2>/dev/null | tr '\n' ' ')"
    echo "JANUS-HOME-FILE: $(cat "$f" 2>/dev/null)"
    echo "JANUS-SYS-FILE: $(cat "$g" 2>/dev/null)"
    echo "JANUS-ROOT-FS: $(findmnt -no FSTYPE /usr 2>/dev/null | tr '\n' ' ')"
    echo "JANUS-ETC-FS: $(findmnt -no FSTYPE /etc 2>/dev/null | tr '\n' ' ')"
    if [ -n "$layers" ]; then
        echo "JANUS-SHARED-LAYER: yes"
        echo "JANUS-SHARED-LAYERS: $layers"
    else
        echo "JANUS-SHARED-LAYER: no"
        echo "JANUS-SHARED-LAYERS: none"
    fi
    echo "JANUS-DONE"
} > /dev/console 2>&1
"#,
    )?;
    set_mode(&script, 0o755)?;
    let unit_dir = rootfs.join("etc/systemd/system");
    fs::create_dir_all(&unit_dir)?;
    fs::write(
        unit_dir.join("janus-selftest.service"),
        "[Unit]\nDescription=janus self-test markers\nAfter=local-fs.target home.mount\nWants=home.mount\n\n[Service]\nType=oneshot\nExecStart=/usr/local/sbin/janus-selftest\n\n[Install]\nWantedBy=multi-user.target\n",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("janus-common-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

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
    fn all_shared_and_dracut_scripts_are_valid_posix_sh() {
        let dir = temp_dir("sh");
        for (name, content) in [
            ("live-init.sh", LIVE_INIT_SH),
            ("module-setup.sh", DRACUT_MODULE_SETUP),
            ("parse-janus.sh", DRACUT_PARSE_JANUS),
            ("mount-janus.sh", DRACUT_MOUNT_JANUS),
        ] {
            let p = dir.join(name);
            fs::write(&p, content).unwrap();
            let ok = std::process::Command::new("sh")
                .arg("-n")
                .arg(&p)
                .status()
                .unwrap()
                .success();
            assert!(ok, "{name} has a POSIX shell syntax error");
            assert!(!content.contains("[["), "{name} contains a bashism (`[[`)");
        }
        for needle in [
            "janus_mount_live",
            "filesystem.squashfs",
            "common-arch.squashfs",
            "common-variant.squashfs",
            "common.squashfs",
            "persistence.conf",
            "union",
        ] {
            assert!(LIVE_INIT_SH.contains(needle), "live_init.sh lacks {needle}");
        }
        assert!(DRACUT_PARSE_JANUS.contains("janus.media="));
        assert!(DRACUT_PARSE_JANUS.contains("rootok=1"));
        assert!(DRACUT_MOUNT_JANUS.contains("janus_mount_live"));
        assert!(DRACUT_MODULE_SETUP.contains("instmods"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_resolv_restores_missing_regular_file_and_symlink() {
        let dir = temp_dir("resolv");
        let host_stub = dir.join("host-resolv");
        let host_upstream = dir.join("host-upstream");
        fs::write(&host_stub, "nameserver 127.0.0.53\n").unwrap();
        fs::write(&host_upstream, "nameserver 9.9.9.9\n").unwrap();

        // 1. Missing target is removed on drop.
        let r1 = dir.join("r-missing");
        fs::create_dir_all(r1.join("etc")).unwrap();
        {
            let _g = HostResolv::lend_from(&r1, &host_stub, &host_upstream).unwrap();
            assert_eq!(
                fs::read_to_string(r1.join("etc/resolv.conf")).unwrap(),
                "nameserver 9.9.9.9\n"
            );
        }
        assert!(fs::symlink_metadata(r1.join("etc/resolv.conf")).is_err());

        // 2. Existing regular file is restored on drop.
        let r2 = dir.join("r-file");
        fs::create_dir_all(r2.join("etc")).unwrap();
        fs::write(r2.join("etc/resolv.conf"), "original\n").unwrap();
        {
            let _g = HostResolv::lend_from(&r2, &host_upstream, &host_upstream).unwrap();
            assert_eq!(
                fs::read_to_string(r2.join("etc/resolv.conf")).unwrap(),
                "nameserver 9.9.9.9\n"
            );
        }
        assert_eq!(
            fs::read_to_string(r2.join("etc/resolv.conf")).unwrap(),
            "original\n"
        );

        // 3. Existing symlink (even dangling) is replaced cleanly and restored on drop.
        #[cfg(unix)]
        {
            let r3 = dir.join("r-sym");
            fs::create_dir_all(r3.join("etc")).unwrap();
            std::os::unix::fs::symlink(
                "../run/systemd/resolve/stub-resolv.conf",
                r3.join("etc/resolv.conf"),
            )
            .unwrap();
            {
                let _g = HostResolv::lend_from(&r3, &host_stub, &host_upstream).unwrap();
                let meta = fs::symlink_metadata(r3.join("etc/resolv.conf")).unwrap();
                assert!(!meta.file_type().is_symlink());
                assert_eq!(
                    fs::read_to_string(r3.join("etc/resolv.conf")).unwrap(),
                    "nameserver 9.9.9.9\n"
                );
            }
            assert_eq!(
                fs::read_link(r3.join("etc/resolv.conf")).unwrap(),
                PathBuf::from("../run/systemd/resolve/stub-resolv.conf")
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn installs_dracut_module_and_tracks_cache_key() {
        let dir = temp_dir("dracut");
        install_dracut_module(&dir).unwrap();
        let moddir = dir.join("usr/lib/dracut/modules.d/90janus");
        for f in [
            "module-setup.sh",
            "parse-janus.sh",
            "mount-janus.sh",
            "live-init.sh",
        ] {
            assert!(moddir.join(f).is_file(), "missing {f}");
        }
        let k = dracut_cache_key();
        assert!(k.starts_with("init-") && k.len() > 8);
        assert_eq!(k, dracut_cache_key());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn writes_systemd_timeouts_dropin() {
        let dir = temp_dir("systemd-timeouts");
        write_systemd_timeouts(&dir).unwrap();
        let conf = fs::read_to_string(dir.join("etc/systemd/system.conf.d/90-janus.conf")).unwrap();
        assert!(conf.contains("DefaultDeviceTimeoutSec=180s"));
        assert!(conf.contains("DefaultTimeoutStartSec=180s"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_systemd_network_units_and_ignores_masked() {
        let dir = temp_dir("systemd-units");
        let sys_usr = dir.join("usr/lib/systemd/system");
        let sys_lib = dir.join("lib/systemd/system");
        fs::create_dir_all(&sys_usr).unwrap();
        fs::create_dir_all(&sys_lib).unwrap();

        assert!(!has_systemd_unit(&dir, "systemd-networkd.service"));
        assert!(!has_systemd_unit(&dir, "NetworkManager.service"));

        fs::write(sys_usr.join("NetworkManager.service"), "[Unit]\n").unwrap();
        fs::write(sys_lib.join("systemd-resolved.service"), "[Unit]\n").unwrap();
        assert!(has_systemd_unit(&dir, "NetworkManager.service"));
        assert!(has_systemd_unit(&dir, "systemd-resolved.service"));

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/dev/null", sys_usr.join("systemd-networkd.service"))
                .unwrap();
            assert!(!has_systemd_unit(&dir, "systemd-networkd.service"));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn configures_desktop_autologin_variant_and_graphical_target() {
        let dir = temp_dir("desktop-opts");
        fs::create_dir_all(dir.join("usr/lib/systemd/system")).unwrap();
        fs::write(
            dir.join("usr/lib/systemd/system/graphical.target"),
            "[Unit]\n",
        )
        .unwrap();

        write_janus_variant(&dir, "desktop").unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("etc/janus-variant")).unwrap(),
            "desktop\n"
        );

        configure_lightdm_autologin(&dir, "user", Some("xfce")).unwrap();
        let ldm =
            fs::read_to_string(dir.join("etc/lightdm/lightdm.conf.d/50-janus-autologin.conf"))
                .unwrap();
        assert!(ldm.contains("autologin-user=user"));
        assert!(ldm.contains("user-session=xfce"));

        // Non-graphical skips touching default.target
        set_systemd_default_target(&dir, false).unwrap();
        assert!(fs::symlink_metadata(dir.join("etc/systemd/system/default.target")).is_err());

        set_systemd_default_target(&dir, true).unwrap();
        #[cfg(unix)]
        assert_eq!(
            fs::read_link(dir.join("etc/systemd/system/default.target")).unwrap(),
            PathBuf::from("/usr/lib/systemd/system/graphical.target")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn persistence_volumes_isolate_combined_variants_and_fit_ext4_labels() {
        let srv = SERVER_DESKTOP_VARIANTS[0];
        let dsk = SERVER_DESKTOP_VARIANTS[1];
        let targets: Vec<SystemTarget> = [srv, dsk]
            .into_iter()
            .flat_map(|v| {
                Arch::ALL.into_iter().map(move |a| SystemTarget {
                    arch: a,
                    variant: v,
                    qualified: true,
                })
            })
            .collect();
        let vols = persistence_volumes(Persistence::Full, &targets);
        assert_eq!(vols.len(), 1 + targets.len());
        let mut labels = std::collections::HashSet::new();
        for v in &vols {
            assert!(v.label.len() <= 16, "label too long: {}", v.label);
            assert!(
                labels.insert(v.label.clone()),
                "duplicate label: {}",
                v.label
            );
        }
        assert!(vols.iter().any(|v| v.label == "p-srv-amd64"));
        assert!(vols.iter().any(|v| v.label == "p-dsk-amd64"));
    }
}
