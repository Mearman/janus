//! Pieces shared by every output target.

use crate::adapter::{BootArtifacts, Ctx, OsAdapter, SystemTarget};
use crate::arch::Arch;
use crate::layout;
use crate::metadata::OsVersionInfo;
use crate::runner::Cmd;
use anyhow::{Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// One prepared `(variant, arch)` system, ready to be written to a medium.
pub struct SystemInput {
    pub target: SystemTarget,
    pub rootfs: PathBuf,
    pub boot: BootArtifacts,
    pub os_info: OsVersionInfo,
    pub kernel_version: Option<String>,
}

/// Backward-compatible alias for [`SystemInput`].
pub type ArchInput = SystemInput;

/// Lay out the live files (kernel, initramfs, squashfs, GRUB config and
/// persistence templates) under `root`.
pub fn stage_live_tree(
    ctx: &Ctx,
    adapter: &dyn OsAdapter,
    inputs: &[SystemInput],
    root: &Path,
) -> Result<()> {
    stage_tree(ctx, adapter, inputs, root, true)
}

/// Kernels, initramfs files and GRUB config only: the boot partition of an
/// installed system, whose roots live on their own partitions.
pub fn stage_boot_tree(
    ctx: &Ctx,
    adapter: &dyn OsAdapter,
    inputs: &[SystemInput],
    root: &Path,
) -> Result<()> {
    stage_tree(ctx, adapter, inputs, root, false)
}

fn copy_or_hardlink(src: &Path, dst: &Path, seen: &mut BTreeMap<String, PathBuf>) -> Result<()> {
    let hex = crate::adapters::common::sha256_file_hex(src)?;
    if let Some(prev) = seen.get(&hex) {
        if fs::hard_link(prev, dst).is_ok() {
            return Ok(());
        }
    }
    fs::copy(src, dst)?;
    seen.entry(hex).or_insert_with(|| dst.to_path_buf());
    Ok(())
}

fn stage_tree(
    ctx: &Ctx,
    adapter: &dyn OsAdapter,
    inputs: &[SystemInput],
    root: &Path,
    with_squashfs: bool,
) -> Result<()> {
    fs::create_dir_all(root.join("boot/grub"))?;
    let mut seen_boot = BTreeMap::new();
    for inp in inputs {
        let dir = root.join(inp.target.media_dir());
        fs::create_dir_all(&dir)?;
        copy_or_hardlink(&inp.boot.kernel, &dir.join("vmlinuz"), &mut seen_boot)?;
        copy_or_hardlink(&inp.boot.initrd, &dir.join("initrd.img"), &mut seen_boot)?;
    }
    if with_squashfs {
        stage_squashfs(ctx, adapter, inputs, root)?;
    }
    let targets: Vec<SystemTarget> = inputs.iter().map(|i| i.target.clone()).collect();
    fs::write(
        root.join("boot/grub/grub.cfg"),
        layout::grub_cfg(ctx.spec, adapter, &targets),
    )?;

    // Templates that document (and let tools recreate) the persistence volumes.
    if !with_squashfs {
        return Ok(());
    }
    let vols = adapter.persistence_volumes(ctx.spec.persistence, &targets);
    if !vols.is_empty() {
        let pdir = root.join("persistence");
        for v in &vols {
            let d = pdir.join(&v.label);
            fs::create_dir_all(&d)?;
            fs::write(d.join(&v.conf_name), &v.conf)?;
        }
    }
    Ok(())
}

/// File name of the squashfs holding what every system on the medium has in common.
pub const SHARED_SQUASHFS: &str = "common.squashfs";

/// File name of the squashfs holding files shared across variants of the same architecture.
pub const ARCH_SHARED_SQUASHFS: &str = "common-arch.squashfs";

/// File name of the squashfs holding files shared across architectures of the same variant.
pub const VARIANT_SHARED_SQUASHFS: &str = "common-variant.squashfs";

/// Empty marker files at the root of each shared squashfs layer.
pub const SHARED_MARKER: &str = ".janus-shared";
pub const ARCH_SHARED_MARKER: &str = ".janus-shared-arch";
pub const VARIANT_SHARED_MARKER: &str = ".janus-shared-variant";

fn create_dirs_preserving_perms(src_root: &Path, dst_root: &Path, rel_dir: &Path) -> Result<()> {
    #[cfg(not(unix))]
    let _ = src_root;
    let mut cur = PathBuf::new();
    for comp in rel_dir.components() {
        cur.push(comp);
        let dst = dst_root.join(&cur);
        if !dst.exists() {
            fs::create_dir(&dst)?;
            #[cfg(unix)]
            if let Ok(meta) = fs::metadata(src_root.join(&cur)) {
                let _ = fs::set_permissions(&dst, meta.permissions());
            }
        }
    }
    Ok(())
}

fn build_shared_layer(
    ctx: &Ctx,
    staging_name: &str,
    files: &[PathBuf],
    marker: &str,
    src_rootfs: &Path,
    dest_paths: &[PathBuf],
    comp_args: &[&str],
) -> Result<()> {
    let staging = ctx.spec.workdir.join(staging_name);
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging)?;
    for rel in files {
        let to = staging.join(rel);
        if let Some(rel_parent) = rel.parent() {
            if !rel_parent.as_os_str().is_empty() {
                create_dirs_preserving_perms(src_rootfs, &staging, rel_parent)?;
            }
        }
        fs::hard_link(src_rootfs.join(rel), &to)
            .with_context(|| format!("linking {} into the shared tree", rel.display()))?;
    }
    fs::write(staging.join(marker), b"")?;
    let image = &dest_paths[0];
    ctx.runner.run(
        ctx.rep,
        &Cmd::new("mksquashfs")
            .path(&staging)
            .path(image)
            .args(comp_args)
            .args(["-noappend", "-quiet"]),
    )?;
    fs::remove_dir_all(&staging)?;
    for dst in &dest_paths[1..] {
        fs::hard_link(image, dst).context("linking the shared squashfs into a live directory")?;
    }
    Ok(())
}

/// Write each system's `filesystem.squashfs` under `root`, extracting common files once
/// across two levels:
///
/// - `common.squashfs` (identical across every `(variant, arch)` root on the medium)
/// - `common-arch.squashfs` (identical across variants of the same `arch`, excludes global)
/// - `common-variant.squashfs` (identical across `arch`s of the same `variant`, excludes global + arch)
///
/// Every `common*.squashfs` name sorts before `filesystem.squashfs`, so Debian/Ubuntu `live-boot`
/// and Janus's own `live_init.sh` mount `filesystem.squashfs` above the shared layers.
fn stage_squashfs(
    ctx: &Ctx,
    adapter: &dyn OsAdapter,
    inputs: &[SystemInput],
    root: &Path,
) -> Result<()> {
    let mut unique_archs: Vec<Arch> = Vec::new();
    let mut unique_variants: Vec<&'static str> = Vec::new();
    for inp in inputs {
        if !unique_archs.contains(&inp.target.arch) {
            unique_archs.push(inp.target.arch);
        }
        if !unique_variants.contains(&inp.target.variant.id) {
            unique_variants.push(inp.target.variant.id);
        }
    }

    // Level 1: global shared files across all inputs.
    let all_roots: Vec<&Path> = inputs.iter().map(|i| i.rootfs.as_path()).collect();
    let global = crate::shared::shared_files(&all_roots, &["boot"])?;
    let global_set: BTreeSet<PathBuf> = global.iter().cloned().collect();
    if let (Some(first), false) = (inputs.first(), global.is_empty()) {
        let comp = if unique_archs.len() == 1 {
            adapter.squashfs_compression(unique_archs[0])
        } else {
            adapter.shared_squashfs_compression()
        };
        let dests: Vec<PathBuf> = inputs
            .iter()
            .map(|i| root.join(i.target.media_dir()).join(SHARED_SQUASHFS))
            .collect();
        build_shared_layer(
            ctx,
            "shared-root",
            &global,
            SHARED_MARKER,
            &first.rootfs,
            &dests,
            comp,
        )?;
    }

    // Level 2a: per-architecture files shared across multiple variants of that architecture.
    let mut arch_shared: BTreeMap<Arch, Vec<PathBuf>> = BTreeMap::new();
    if unique_variants.len() >= 2 {
        for &arch in &unique_archs {
            let group: Vec<&SystemInput> =
                inputs.iter().filter(|i| i.target.arch == arch).collect();
            if group.len() < 2 {
                continue;
            }
            let roots: Vec<&Path> = group.iter().map(|i| i.rootfs.as_path()).collect();
            let files = crate::shared::shared_files_excluding(&roots, &["boot"], &global_set)?;
            if !files.is_empty() {
                let dests: Vec<PathBuf> = group
                    .iter()
                    .map(|i| root.join(i.target.media_dir()).join(ARCH_SHARED_SQUASHFS))
                    .collect();
                build_shared_layer(
                    ctx,
                    &format!("shared-arch-{}", arch.deb()),
                    &files,
                    ARCH_SHARED_MARKER,
                    &group[0].rootfs,
                    &dests,
                    adapter.squashfs_compression(arch),
                )?;
                arch_shared.insert(arch, files);
            }
        }
    }

    // Level 2b: per-variant files shared across multiple architectures of that variant.
    let mut var_shared: BTreeMap<&'static str, Vec<PathBuf>> = BTreeMap::new();
    if unique_archs.len() >= 2 && unique_variants.len() >= 2 {
        let mut taken = global_set.clone();
        for files in arch_shared.values() {
            taken.extend(files.iter().cloned());
        }
        for &vid in &unique_variants {
            let group: Vec<&SystemInput> = inputs
                .iter()
                .filter(|i| i.target.variant.id == vid)
                .collect();
            if group.len() < 2 {
                continue;
            }
            let roots: Vec<&Path> = group.iter().map(|i| i.rootfs.as_path()).collect();
            let files = crate::shared::shared_files_excluding(&roots, &["boot"], &taken)?;
            if !files.is_empty() {
                let dests: Vec<PathBuf> = group
                    .iter()
                    .map(|i| {
                        root.join(i.target.media_dir())
                            .join(VARIANT_SHARED_SQUASHFS)
                    })
                    .collect();
                build_shared_layer(
                    ctx,
                    &format!("shared-var-{vid}"),
                    &files,
                    VARIANT_SHARED_MARKER,
                    &group[0].rootfs,
                    &dests,
                    adapter.shared_squashfs_compression(),
                )?;
                var_shared.insert(vid, files);
            }
        }
    }

    // Top layer: per-(variant, arch) filesystem.squashfs excluding everything in shared layers + boot/*.
    for inp in inputs {
        let mut excluded: Vec<PathBuf> = global.clone();
        if let Some(af) = arch_shared.get(&inp.target.arch) {
            excluded.extend(af.iter().cloned());
        }
        if let Some(vf) = var_shared.get(inp.target.variant.id) {
            excluded.extend(vf.iter().cloned());
        }
        let boot = inp.rootfs.join("boot");
        if boot.is_dir() {
            for entry in fs::read_dir(&boot)? {
                excluded.push(Path::new("boot").join(entry?.file_name()));
            }
        }
        let list = ctx
            .spec
            .workdir
            .join(format!("{}.exclude", inp.target.media_dir()));
        let mut text = String::new();
        for p in &excluded {
            let names: Vec<_> = p.iter().map(|c| c.to_string_lossy()).collect();
            text.push_str(&names.join("/"));
            text.push('\n');
        }
        fs::write(&list, text)?;
        ctx.runner.run(
            ctx.rep,
            &Cmd::new("mksquashfs")
                .path(&inp.rootfs)
                .path(
                    &root
                        .join(inp.target.media_dir())
                        .join("filesystem.squashfs"),
                )
                .args(adapter.squashfs_compression(inp.target.arch))
                .args(["-noappend", "-quiet", "-ef"])
                .path(&list),
        )?;
    }
    Ok(())
}

/// Build one self-contained GRUB EFI image per unique architecture in `efi_dir`.
pub fn build_loaders(ctx: &Ctx, inputs: &[SystemInput], efi_dir: &Path) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(efi_dir)?;
    let embedded = efi_dir.join("embedded.cfg");
    fs::write(&embedded, layout::embedded_cfg(&ctx.spec.volume_label))?;
    let mut loaders = Vec::new();
    let mut seen_archs: Vec<Arch> = Vec::new();
    for inp in inputs {
        let arch = inp.target.arch;
        if seen_archs.contains(&arch) {
            continue;
        }
        seen_archs.push(arch);
        let loader = efi_dir.join(arch.efi_fallback_file());
        ctx.runner.run(
            ctx.rep,
            &Cmd::new("grub-mkstandalone")
                .args(["-O", arch.grub_platform(), "-d"])
                .path(&inp.boot.grub_modules)
                .arg("-o")
                .path(&loader)
                .arg(format!("boot/grub/grub.cfg={}", embedded.display())),
        )?;
        loaders.push(loader);
    }
    Ok(loaders)
}

/// GRUB's legacy-BIOS core image together with the stock images that go with it.
pub struct BiosBoot {
    /// Standalone `core.img` holding the modules and the embedded config.
    pub core: PathBuf,
    /// Directory holding `boot.img`, `cdboot.img` and `boot_hybrid.img`.
    pub modules: PathBuf,
}

/// Build one self-contained GRUB core image for legacy BIOS in `dir`.
///
/// Returns `None` when no input is an architecture that can boot through BIOS. The `i386-pc`
/// modules are the same whichever x86 system supplied them, so the first one is used.
pub fn build_bios_core(ctx: &Ctx, inputs: &[SystemInput], dir: &Path) -> Result<Option<BiosBoot>> {
    let Some(modules) = inputs.iter().find_map(|i| i.boot.bios_modules.clone()) else {
        return Ok(None);
    };
    fs::create_dir_all(dir)?;
    let embedded = dir.join("embedded.cfg");
    fs::write(&embedded, layout::embedded_cfg(&ctx.spec.volume_label))?;
    let core = dir.join("core.img");
    // Only what the config needs is carried: the image must fit the BIOS boot partition on a disk.
    let needed = "linux normal configfile search search_label echo sleep test cpuid part_gpt part_msdos fat ext2 iso9660 biosdisk memdisk tar";
    ctx.runner.run(
        ctx.rep,
        &Cmd::new("grub-mkstandalone")
            .args(["-O", crate::arch::BIOS_GRUB_PLATFORM, "-d"])
            .path(&modules)
            .arg("-o")
            .path(&core)
            .arg(format!("--modules={needed}"))
            .arg(format!("--install-modules={needed}"))
            .args(["--locales=", "--fonts="])
            .arg(format!("boot/grub/grub.cfg={}", embedded.display())),
    )?;
    Ok(Some(BiosBoot { core, modules }))
}

/// Create a FAT32 image at `path` of `size_mib` holding `/EFI/BOOT/<loaders>`.
pub fn make_esp_image(ctx: &Ctx, path: &Path, size_mib: u64, loaders: &[PathBuf]) -> Result<()> {
    let f = fs::File::create(path)?;
    f.set_len(size_mib * 1024 * 1024)?;
    drop(f);
    ctx.runner.run(
        ctx.rep,
        &Cmd::new("mkfs.vfat")
            .args(["-F", "32", "-s", "1", "-n", "JANUS_ESP"])
            .path(path),
    )?;
    ctx.runner.run(
        ctx.rep,
        &Cmd::new("mmd")
            .arg("-i")
            .path(path)
            .args(["::/EFI", "::/EFI/BOOT"]),
    )?;
    for l in loaders {
        ctx.runner.run(
            ctx.rep,
            &Cmd::new("mcopy")
                .arg("-i")
                .path(path)
                .path(l)
                .arg("::/EFI/BOOT/"),
        )?;
    }
    Ok(())
}

/// Minimum size of an ESP holding `loaders` (at least 40 MiB so FAT32 is valid).
pub fn esp_size_mib(loaders: &[PathBuf]) -> u64 {
    let need: u64 = loaders
        .iter()
        .map(|l| fs::metadata(l).map(|m| m.len()).unwrap_or(0))
        .sum();
    (need / (1024 * 1024) + 8).max(40)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::VariantInfo;
    use crate::adapters::alpine::Alpine;
    use crate::adapters::common::SERVER_DESKTOP_VARIANTS;
    use crate::event::NullReporter;
    use crate::metadata::os_version_from_fields;
    use crate::runner::Runner;
    use crate::shared::MIN_SHARED_BYTES;
    use crate::spec::{BuildSpec, Output};
    use std::sync::Mutex;

    /// Env names recording which shared markers each `mksquashfs` source held.
    const SEEN_MARKER: &str = "SEEN_SHARED_MARKER";
    const SEEN_ARCH_MARKER: &str = "SEEN_ARCH_MARKER";
    const SEEN_VAR_MARKER: &str = "SEEN_VAR_MARKER";

    /// Records each command and creates the file a `mksquashfs` would write (its second path).
    struct Recorder(Mutex<Vec<Cmd>>);

    impl Runner for Recorder {
        fn run(&self, _rep: &dyn crate::event::Reporter, cmd: &Cmd) -> Result<()> {
            let mut seen = cmd.clone();
            if cmd.program == "mksquashfs" {
                let src = Path::new(&cmd.args[0]);
                if src.join(SHARED_MARKER).exists() {
                    seen = seen.env(SEEN_MARKER, "1");
                }
                if src.join(ARCH_SHARED_MARKER).exists() {
                    seen = seen.env(SEEN_ARCH_MARKER, "1");
                }
                if src.join(VARIANT_SHARED_MARKER).exists() {
                    seen = seen.env(SEEN_VAR_MARKER, "1");
                }
                fs::write(&cmd.args[1], b"squashfs")?;
            }
            self.0.lock().unwrap().push(seen);
            Ok(())
        }

        fn capture(&self, _rep: &dyn crate::event::Reporter, _cmd: &Cmd) -> Result<String> {
            unreachable!("staging captures nothing")
        }
    }

    fn work(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("janus-stage-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn dummy_os() -> OsVersionInfo {
        os_version_from_fields(&BTreeMap::new(), None, "alpine", (2026, 12, 17))
    }

    fn target(arch: Arch, variant: VariantInfo, qualified: bool) -> SystemTarget {
        SystemTarget {
            arch,
            variant,
            qualified,
        }
    }

    fn input(base: &Path, t: SystemTarget, firmware: u8) -> SystemInput {
        let dir_name = t.media_dir();
        let rootfs = base.join(&dir_name);
        fs::create_dir_all(rootfs.join("lib/firmware")).unwrap();
        fs::create_dir_all(rootfs.join("boot")).unwrap();
        fs::create_dir_all(rootfs.join("usr/bin")).unwrap();
        fs::write(
            rootfs.join("lib/firmware/blob.bin"),
            vec![firmware; MIN_SHARED_BYTES as usize],
        )
        .unwrap();
        fs::write(
            rootfs.join("usr/bin/tool"),
            vec![t.arch as u8; MIN_SHARED_BYTES as usize],
        )
        .unwrap();
        fs::write(rootfs.join("boot/vmlinuz-lts"), b"kernel").unwrap();
        SystemInput {
            target: t,
            rootfs,
            boot: BootArtifacts {
                kernel: PathBuf::new(),
                initrd: PathBuf::new(),
                grub_modules: PathBuf::new(),
                bios_modules: None,
            },
            os_info: dummy_os(),
            kernel_version: Some("6.12.0".into()),
        }
    }

    fn stage(name: &str, firmware: &[u8]) -> (PathBuf, PathBuf, Vec<Cmd>) {
        stage_archs(name, &[Arch::Amd64, Arch::Arm64], firmware)
    }

    fn stage_archs(name: &str, archs: &[Arch], firmware: &[u8]) -> (PathBuf, PathBuf, Vec<Cmd>) {
        let base = work(name);
        let out = base.join("iso-root");
        let srv = SERVER_DESKTOP_VARIANTS[0];
        let inputs: Vec<SystemInput> = archs
            .iter()
            .zip(firmware)
            .map(|(a, f)| input(&base, target(*a, srv, false), *f))
            .collect();
        for i in &inputs {
            fs::create_dir_all(out.join(i.target.media_dir())).unwrap();
        }
        let spec = BuildSpec::new(
            "alpine",
            Output::Iso {
                path: base.join("x.iso"),
            },
            base.clone(),
        );
        let runner = Recorder(Mutex::new(Vec::new()));
        let ctx = Ctx {
            runner: &runner,
            rep: &NullReporter,
            spec: &spec,
        };
        stage_squashfs(&ctx, &Alpine, &inputs, &out).unwrap();
        let cmds = runner.0.into_inner().unwrap();
        (base, out, cmds)
    }

    #[test]
    fn files_every_architecture_holds_identically_are_stored_once() {
        let (base, out, cmds) = stage("shared", &[5, 5]);
        let dirs = [Arch::Amd64.live_dir(), Arch::Arm64.live_dir()];
        let common: Vec<PathBuf> = dirs
            .iter()
            .map(|d| out.join(d).join(SHARED_SQUASHFS))
            .collect();
        assert!(common.iter().all(|c| c.exists()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                fs::metadata(&common[0]).unwrap().ino(),
                fs::metadata(&common[1]).unwrap().ino()
            );
        }
        // One shared image, then one image per architecture without the shared files.
        assert_eq!(cmds.iter().filter(|c| c.program == "mksquashfs").count(), 3);
        for d in &dirs {
            let list = fs::read_to_string(base.join(format!("{d}.exclude"))).unwrap();
            let lines: Vec<&str> = list.lines().collect();
            assert!(lines.contains(&"lib/firmware/blob.bin"), "{lines:?}");
            assert!(lines.contains(&"boot/vmlinuz-lts"), "{lines:?}");
            assert!(!lines.contains(&"usr/bin/tool"), "{lines:?}");
        }
    }

    #[test]
    fn only_the_shared_image_carries_the_marker_the_self_test_looks_for() {
        let (_base, _out, cmds) = stage("marker", &[5, 5]);
        let sources: Vec<bool> = cmds
            .iter()
            .filter(|c| c.program == "mksquashfs")
            .map(|c| c.env.iter().any(|(k, _)| k == SEEN_MARKER))
            .collect();
        // The shared image is built first, then each architecture's own.
        assert_eq!(sources, vec![true, false, false]);
    }

    #[test]
    fn nothing_is_split_out_when_the_architectures_share_no_file() {
        let (base, out, cmds) = stage("unshared", &[5, 6]);
        assert!(!out
            .join(Arch::Amd64.live_dir())
            .join(SHARED_SQUASHFS)
            .exists());
        assert_eq!(cmds.iter().filter(|c| c.program == "mksquashfs").count(), 2);
        let list =
            fs::read_to_string(base.join(format!("{}.exclude", Arch::Amd64.live_dir()))).unwrap();
        assert!(!list.contains("lib/firmware/blob.bin"));
    }

    #[test]
    fn the_shared_image_uses_a_compressor_every_kernel_reads() {
        // Alpine's loongarch64 kernel cannot read zstd, so its own system is gzip while amd64's is
        // zstd; a shared image in either of their own compressors would not mount on the other.
        let (_base, _out, cmds) =
            stage_archs("compress", &[Arch::Amd64, Arch::Loongarch64], &[5, 5]);
        let squash: Vec<&Cmd> = cmds.iter().filter(|c| c.program == "mksquashfs").collect();
        assert_eq!(squash.len(), 3);
        let comp = |c: &Cmd| {
            c.args
                .windows(2)
                .find(|w| w[0] == "-comp")
                .map(|w| w[1].clone())
        };
        assert_eq!(comp(squash[0]).as_deref(), Some("gzip"), "the shared image");
        assert_eq!(comp(squash[1]).as_deref(), Some("zstd"), "amd64");
        assert_eq!(comp(squash[2]).as_deref(), Some("gzip"), "loongarch64");
    }

    #[test]
    fn two_level_dedup_splits_global_arch_and_variant_layers_and_dedups_loaders() {
        let base = work("two-level");
        let out = base.join("iso-root");
        let mut inputs = Vec::new();
        for v in SERVER_DESKTOP_VARIANTS {
            for a in [Arch::Amd64, Arch::Arm64] {
                let t = target(a, *v, true);
                let inp = input(&base, t, 5);
                // Add an arch-specific binary shared across server+desktop on that arch.
                fs::create_dir_all(inp.rootfs.join("usr/lib")).unwrap();
                fs::write(
                    inp.rootfs.join("usr/lib/arch.so"),
                    vec![a as u8 + 10; MIN_SHARED_BYTES as usize],
                )
                .unwrap();
                // Add a variant-specific asset shared across amd64+arm64 on that variant.
                fs::create_dir_all(inp.rootfs.join("usr/share")).unwrap();
                fs::write(
                    inp.rootfs.join("usr/share/var.dat"),
                    vec![v.id.as_bytes()[0]; MIN_SHARED_BYTES as usize],
                )
                .unwrap();
                fs::create_dir_all(out.join(inp.target.media_dir())).unwrap();
                inputs.push(inp);
            }
        }
        let spec = BuildSpec::new(
            "alpine",
            Output::Iso {
                path: base.join("x.iso"),
            },
            base.clone(),
        );
        let runner = Recorder(Mutex::new(Vec::new()));
        let ctx = Ctx {
            runner: &runner,
            rep: &NullReporter,
            spec: &spec,
        };
        stage_squashfs(&ctx, &Alpine, &inputs, &out).unwrap();
        let loaders = build_loaders(&ctx, &inputs, &base.join("efi")).unwrap();
        // Only 2 EFI loaders (one per unique arch), even though 4 (variant, arch) inputs exist.
        assert_eq!(loaders.len(), 2);

        let cmds = runner.0.into_inner().unwrap();
        let squash: Vec<&Cmd> = cmds.iter().filter(|c| c.program == "mksquashfs").collect();
        // 1 global + 2 per-arch + 2 per-variant + 4 filesystem = 9 mksquashfs invocations.
        assert_eq!(squash.len(), 9, "expected 9 squashfs images");
        assert!(squash[0].env.iter().any(|(k, _)| k == SEEN_MARKER));
        assert!(squash[1].env.iter().any(|(k, _)| k == SEEN_ARCH_MARKER));
        assert!(squash[3].env.iter().any(|(k, _)| k == SEEN_VAR_MARKER));

        for inp in &inputs {
            let dir = out.join(inp.target.media_dir());
            assert!(dir.join(SHARED_SQUASHFS).exists());
            assert!(dir.join(ARCH_SHARED_SQUASHFS).exists());
            assert!(dir.join(VARIANT_SHARED_SQUASHFS).exists());
            let list = fs::read_to_string(base.join(format!("{}.exclude", inp.target.media_dir())))
                .unwrap();
            assert!(list.contains("lib/firmware/blob.bin"));
            assert!(list.contains("usr/lib/arch.so"));
            assert!(list.contains("usr/share/var.dat"));
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn single_arch_multi_variant_uses_arch_compression_for_common() {
        let base = work("single-arch-mv");
        let out = base.join("iso-root");
        let inputs: Vec<SystemInput> = SERVER_DESKTOP_VARIANTS
            .iter()
            .map(|v| {
                let t = target(Arch::Amd64, *v, true);
                let inp = input(&base, t, 7);
                fs::create_dir_all(out.join(inp.target.media_dir())).unwrap();
                inp
            })
            .collect();
        let spec = BuildSpec::new(
            "alpine",
            Output::Iso {
                path: base.join("x.iso"),
            },
            base.clone(),
        );
        let runner = Recorder(Mutex::new(Vec::new()));
        let ctx = Ctx {
            runner: &runner,
            rep: &NullReporter,
            spec: &spec,
        };
        stage_squashfs(&ctx, &Alpine, &inputs, &out).unwrap();
        let cmds = runner.0.into_inner().unwrap();
        let squash: Vec<&Cmd> = cmds.iter().filter(|c| c.program == "mksquashfs").collect();
        // 1 global common.squashfs + 2 filesystem.squashfs (no redundant arch/variant splits).
        assert_eq!(squash.len(), 3);
        let comp = squash[0]
            .args
            .windows(2)
            .find(|w| w[0] == "-comp")
            .map(|w| w[1].clone());
        assert_eq!(comp.as_deref(), Some("zstd"));
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn identical_boot_blobs_are_hardlinked_across_variants() {
        use std::os::unix::fs::MetadataExt;
        let base = work("boot-hardlink");
        let out = base.join("boot-root");
        let mut inputs = Vec::new();
        for (i, v) in SERVER_DESKTOP_VARIANTS.iter().enumerate() {
            let t = target(Arch::Amd64, *v, true);
            let mut inp = input(&base, t, 1);
            let k = inp.rootfs.join("boot/vmlinuz-shared");
            let initrd = inp.rootfs.join("boot/initrd.img");
            fs::write(&k, b"same-kernel-image").unwrap();
            fs::write(&initrd, format!("initrd-variant-{i}")).unwrap();
            inp.boot.kernel = k;
            inp.boot.initrd = initrd;
            inputs.push(inp);
        }
        let spec = BuildSpec::new(
            "alpine",
            Output::Iso {
                path: base.join("x.iso"),
            },
            base.clone(),
        );
        let runner = Recorder(Mutex::new(Vec::new()));
        let ctx = Ctx {
            runner: &runner,
            rep: &NullReporter,
            spec: &spec,
        };
        stage_boot_tree(&ctx, &Alpine, &inputs, &out).unwrap();
        let k0 = fs::metadata(out.join("live-server-amd64/vmlinuz"))
            .unwrap()
            .ino();
        let k1 = fs::metadata(out.join("live-desktop-amd64/vmlinuz"))
            .unwrap()
            .ino();
        assert_eq!(
            k0, k1,
            "identical kernels across variants must share an inode"
        );
        let i0 = fs::metadata(out.join("live-server-amd64/initrd.img"))
            .unwrap()
            .ino();
        let i1 = fs::metadata(out.join("live-desktop-amd64/initrd.img"))
            .unwrap()
            .ino();
        assert_ne!(
            i0, i1,
            "distinct initrds must not be hardlinked to each other"
        );
        let _ = fs::remove_dir_all(&base);
    }
}
