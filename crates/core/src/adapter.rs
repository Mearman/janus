//! The OS adapter interface. Everything distribution-specific lives behind
//! this trait; compose/layout/target code never mentions a package manager.

use crate::arch::Arch;
use crate::event::Reporter;
use crate::runner::Runner;
use crate::spec::{BuildSpec, Persistence};
use anyhow::Result;
use std::path::{Path, PathBuf};

/// Everything an adapter needs while it works.
pub struct Ctx<'a> {
    pub runner: &'a dyn Runner,
    pub rep: &'a dyn Reporter,
    pub spec: &'a BuildSpec,
}

/// What an adapter hands back after preparing one architecture.
#[derive(Debug, Clone)]
pub struct BootArtifacts {
    pub kernel: PathBuf,
    pub initrd: PathBuf,
    /// Directory containing GRUB modules for this architecture's EFI platform
    /// (`<dir>` such that `<dir>/*.mod` exist), for `grub-mkstandalone -d`.
    pub grub_modules: PathBuf,
    /// GRUB's `i386-pc` modules, present exactly when the architecture can boot through legacy BIOS.
    pub bios_modules: Option<PathBuf>,
}

impl BootArtifacts {
    /// Locate the GRUB module directories a prepared `rootfs` must hold for `arch`
    /// under `/usr/lib/grub`.
    ///
    /// Fails when the EFI modules, or the `i386-pc` modules for a BIOS-capable architecture, are missing.
    pub fn from_rootfs(
        rootfs: &Path,
        arch: Arch,
        kernel: PathBuf,
        initrd: PathBuf,
    ) -> Result<Self> {
        Self::from_rootfs_in(rootfs, arch, "usr/lib/grub", kernel, initrd)
    }

    /// Locate the GRUB module directories under `grub_dir` (relative to `rootfs`,
    /// e.g. `"usr/lib/grub"` or `"usr/share/grub2"`).
    ///
    /// Fails when the EFI modules, or the `i386-pc` modules for a BIOS-capable architecture, are missing.
    pub fn from_rootfs_in(
        rootfs: &Path,
        arch: Arch,
        grub_dir: &str,
        kernel: PathBuf,
        initrd: PathBuf,
    ) -> Result<Self> {
        let find = |platform: &str| -> Result<PathBuf> {
            let dir = rootfs.join(grub_dir).join(platform);
            anyhow::ensure!(
                dir.is_dir(),
                "GRUB modules for {platform} missing at {}",
                dir.display()
            );
            Ok(dir)
        };
        Ok(Self {
            kernel,
            initrd,
            grub_modules: find(arch.grub_platform())?,
            bios_modules: if arch.info().bios {
                Some(find(crate::arch::BIOS_GRUB_PLATFORM)?)
            } else {
                None
            },
        })
    }
}

/// Metadata describing one selectable variant of an OS adapter (for example `server` or `desktop`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VariantInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub short_id: &'static str,
}

/// One resolved `(variant, arch)` bootable system included in a medium.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemTarget {
    pub arch: Arch,
    pub variant: VariantInfo,
    /// True when the build includes multiple variants or a non-default variant.
    pub qualified: bool,
}

impl SystemTarget {
    /// Directory (relative to medium root) holding this system's kernel, initrd, and squashfs.
    pub fn media_dir(&self) -> String {
        if self.qualified {
            format!("live-{}-{}", self.variant.id, self.arch.deb())
        } else {
            self.arch.live_dir()
        }
    }

    /// Subdirectory name under `workdir/rootfs` and `workdir/boot`.
    pub fn cache_name(&self, distro: &str, suite: &str) -> String {
        format!("{distro}-{suite}-{}-{}", self.variant.id, self.arch)
    }

    /// ext4 volume label (`<= 16` chars) for this system's `full` persistence overlay.
    pub fn persist_label(&self) -> String {
        if self.qualified {
            format!("p-{}-{}", self.variant.short_id, self.arch.short())
        } else {
            format!("persist-{}", self.arch.deb())
        }
    }

    /// ext4 volume label (`<= 16` chars) for this system's `installed` root partition.
    pub fn root_label(&self) -> String {
        if self.qualified {
            format!("r-{}-{}", self.variant.short_id, self.arch.short())
        } else {
            root_label(self.arch)
        }
    }

    /// Resolve and validate the requested `variants` x `archs` matrix for `adapter`.
    pub fn resolve_all(
        adapter: &dyn OsAdapter,
        suite: &str,
        variants: &[String],
        archs: &[Arch],
    ) -> Result<Vec<Self>> {
        let resolved_variants = adapter.resolve_variants(variants)?;
        let qualified = resolved_variants.len() > 1
            || resolved_variants
                .first()
                .is_some_and(|v| v.id != adapter.default_variant());
        let mut out = Vec::with_capacity(resolved_variants.len() * archs.len());
        for v in &resolved_variants {
            for &arch in archs {
                adapter.supports_variant(suite, v.id, arch)?;
                out.push(Self {
                    arch,
                    variant: *v,
                    qualified,
                });
            }
        }
        Ok(out)
    }
}

/// A labelled volume the boot process looks for to find persistent data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistVolume {
    pub label: String,
    /// `Some(arch)` for a volume used by one system only; `None` if shared.
    pub arch: Option<Arch>,
    /// Variant id for a per-system volume when set; `None` if shared across variants/archs.
    pub variant: Option<String>,
    /// Name of the config file at the volume root (e.g. `persistence.conf`).
    pub conf_name: String,
    pub conf: String,
}

#[derive(Debug, Default, Clone)]
pub struct SyncReport {
    pub installed: Vec<String>,
    pub skipped: Vec<String>,
}

/// Label of the partition holding `/home` in installed mode.
pub const HOME_LABEL: &str = "janus-home";

/// Label of the root partition of `arch` in installed mode.
pub fn root_label(arch: Arch) -> String {
    format!("root-{}", arch.deb())
}

pub trait OsAdapter: Send + Sync {
    fn id(&self) -> &'static str;
    fn default_suite(&self) -> &'static str;

    /// Variants offered by this adapter (the first entry is the default when `--variant` is omitted).
    fn variants(&self) -> &'static [VariantInfo];

    fn default_variant(&self) -> &'static str {
        self.variants()[0].id
    }

    /// Resolve a requested variant list (empty selects `default_variant()`).
    fn resolve_variants(&self, requested: &[String]) -> Result<Vec<VariantInfo>> {
        let supported = self.variants();
        if requested.is_empty() {
            let def = self.default_variant();
            let v = supported
                .iter()
                .find(|v| v.id == def)
                .copied()
                .unwrap_or(supported[0]);
            return Ok(vec![v]);
        }
        let mut resolved = Vec::with_capacity(requested.len());
        let avail: Vec<&str> = supported.iter().map(|v| v.id).collect();
        for req in requested {
            let Some(v) = supported.iter().find(|v| v.id == req).copied() else {
                anyhow::bail!(
                    "{} has no variant '{req}' (available: {})",
                    self.id(),
                    avail.join(", ")
                );
            };
            resolved.push(v);
        }
        Ok(resolved)
    }

    /// Whether this distribution publishes `arch`. Checked before any work
    /// starts so an impossible build fails fast with a clear message.
    fn supports(&self, _suite: &str, _arch: Arch) -> Result<()> {
        Ok(())
    }

    /// Whether this distribution supports `(suite, variant, arch)`. Defaults to `supports(suite, arch)`.
    fn supports_variant(&self, suite: &str, _variant: &str, arch: Arch) -> Result<()> {
        self.supports(suite, arch)
    }

    /// `mksquashfs` compression options for `arch`'s live system. The default
    /// is zstd; override where the distribution's kernel cannot read it.
    fn squashfs_compression(&self, _arch: Arch) -> &'static [&'static str] {
        &["-comp", "zstd", "-Xcompression-level", "6"]
    }

    /// `mksquashfs` compression options for the image of files every architecture holds
    /// identically. Every architecture's kernel mounts that one image, so it uses the compressor
    /// all of them read: zlib, which a squashfs-capable kernel always has, where the per-system
    /// default can be one a kernel lacks.
    fn shared_squashfs_compression(&self) -> &'static [&'static str] {
        &["-comp", "gzip"]
    }

    /// Changes whenever the adapter's own build inputs change (for example an
    /// embedded script), so cached systems prepared by older code are rebuilt.
    fn cache_key(&self) -> String {
        String::new()
    }

    /// Host tools this adapter needs, beyond the ones every build needs.
    fn required_tools(&self) -> &'static [&'static str] {
        &[]
    }

    /// Create a bootable base system for `(arch, variant)` in `dest` (kernel,
    /// initramfs hooks for live boot, bootloader modules).
    fn fetch_rootfs(&self, ctx: &Ctx, arch: Arch, variant: &str, dest: &Path) -> Result<()>;

    /// Live-system tweaks: default user, hostname, desktop display manager, self-test hooks.
    fn configure_live(&self, ctx: &Ctx, arch: Arch, variant: &str, rootfs: &Path) -> Result<()>;

    /// Apply the shared package list for this architecture. Packages that do
    /// not exist for it must be skipped (and reported), not fatal.
    fn sync_packages(
        &self,
        ctx: &Ctx,
        arch: Arch,
        rootfs: &Path,
        packages: &[String],
    ) -> Result<SyncReport>;

    /// Finalise the initramfs and copy the kernel and initramfs out of the rootfs.
    fn install_boot(
        &self,
        ctx: &Ctx,
        arch: Arch,
        rootfs: &Path,
        out: &Path,
    ) -> Result<BootArtifacts>;

    /// Kernel command line for the live system of `target`.
    fn live_cmdline(&self, target: &SystemTarget, persistence: Persistence) -> String;

    /// Persistence volumes this distribution's boot process expects.
    fn persistence_volumes(
        &self,
        persistence: Persistence,
        targets: &[SystemTarget],
    ) -> Vec<PersistVolume>;

    /// Kernel command line for an installed (non-live) system whose root
    /// filesystem has the label `root_label`.
    fn installed_cmdline(&self, arch: Arch, root_label: &str) -> String {
        format!(
            "root=LABEL={root_label} rw console=tty0 console={}",
            arch.serial_console()
        )
    }

    /// `/etc/fstab` for an installed system: its own root plus the shared home.
    fn fstab(&self, root_label: &str, home_label: &str) -> String {
        format!(
            "LABEL={root_label} / ext4 defaults 0 1\nLABEL={home_label} /home ext4 defaults,nofail 0 2\n"
        )
    }
}

pub fn get(id: &str) -> Result<Box<dyn OsAdapter>> {
    crate::adapters::get(id)
}

/// Set `mode` (permission bits) on `p`. Permission bits exist only on Unix hosts, which are the only hosts that can build media; elsewhere this does nothing.
pub fn set_mode(p: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = (p, mode);
    Ok(())
}
