//! Pieces shared by every output target.

use crate::adapter::{BootArtifacts, Ctx, OsAdapter};
use crate::arch::Arch;
use crate::layout;
use crate::runner::Cmd;
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

/// One prepared architecture, ready to be written to a medium.
pub struct ArchInput {
    pub arch: Arch,
    pub rootfs: PathBuf,
    pub boot: BootArtifacts,
}

/// Lay out the live files (kernel, initramfs, squashfs, GRUB config and
/// persistence templates) under `root`.
pub fn stage_live_tree(
    ctx: &Ctx,
    adapter: &dyn OsAdapter,
    inputs: &[ArchInput],
    root: &Path,
) -> Result<()> {
    stage_tree(ctx, adapter, inputs, root, true)
}

/// Kernels, initramfs files and GRUB config only: the boot partition of an
/// installed system, whose roots live on their own partitions.
pub fn stage_boot_tree(
    ctx: &Ctx,
    adapter: &dyn OsAdapter,
    inputs: &[ArchInput],
    root: &Path,
) -> Result<()> {
    stage_tree(ctx, adapter, inputs, root, false)
}

fn stage_tree(
    ctx: &Ctx,
    adapter: &dyn OsAdapter,
    inputs: &[ArchInput],
    root: &Path,
    with_squashfs: bool,
) -> Result<()> {
    fs::create_dir_all(root.join("boot/grub"))?;
    for inp in inputs {
        let dir = root.join(inp.arch.live_dir());
        fs::create_dir_all(&dir)?;
        fs::copy(&inp.boot.kernel, dir.join("vmlinuz"))?;
        fs::copy(&inp.boot.initrd, dir.join("initrd.img"))?;
    }
    if with_squashfs {
        stage_squashfs(ctx, adapter, inputs, root)?;
    }
    let pairs: Vec<(Arch, BootArtifacts)> =
        inputs.iter().map(|i| (i.arch, i.boot.clone())).collect();
    fs::write(
        root.join("boot/grub/grub.cfg"),
        layout::grub_cfg(ctx.spec, adapter, &pairs),
    )?;

    // Templates that document (and let tools recreate) the persistence volumes.
    if !with_squashfs {
        return Ok(());
    }
    let vols = adapter.persistence_volumes(ctx.spec.persistence, &ctx.spec.archs);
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

/// File name of the squashfs holding what every architecture's system has in common. It sits in
/// each architecture's live directory, next to `filesystem.squashfs`, which is mounted above it.
pub const SHARED_SQUASHFS: &str = "common.squashfs";

/// Empty file at the root of [`SHARED_SQUASHFS`]. A running system holds it exactly when that
/// image is mounted beneath its own, which the self-test reports.
pub const SHARED_MARKER: &str = ".janus-shared";

/// Write each architecture's `filesystem.squashfs` under `root`, moving the files all of them
/// hold identically into one [`SHARED_SQUASHFS`] that is stored once.
///
/// The shared image is hard-linked into every live directory, which ISO 9660 records as a single
/// extent and an ext4 image as a single inode, so the medium holds one copy. It is only built when
/// more than one architecture is present and they have files in common.
fn stage_squashfs(
    ctx: &Ctx,
    adapter: &dyn OsAdapter,
    inputs: &[ArchInput],
    root: &Path,
) -> Result<()> {
    let roots: Vec<&Path> = inputs.iter().map(|i| i.rootfs.as_path()).collect();
    let shared = crate::shared::shared_files(&roots, &["boot"])?;
    if let (Some(first), false) = (inputs.first(), shared.is_empty()) {
        let staging = ctx.spec.workdir.join("shared-root");
        let _ = fs::remove_dir_all(&staging);
        for rel in &shared {
            let to = staging.join(rel);
            fs::create_dir_all(to.parent().expect("a shared file has a parent directory"))?;
            fs::hard_link(first.rootfs.join(rel), &to)
                .with_context(|| format!("linking {} into the shared tree", rel.display()))?;
        }
        fs::write(staging.join(SHARED_MARKER), b"")?;
        let image = root.join(first.arch.live_dir()).join(SHARED_SQUASHFS);
        ctx.runner.run(
            ctx.rep,
            &Cmd::new("mksquashfs")
                .path(&staging)
                .path(&image)
                .args(adapter.shared_squashfs_compression())
                .args(["-noappend", "-quiet"]),
        )?;
        fs::remove_dir_all(&staging)?;
        for inp in &inputs[1..] {
            fs::hard_link(&image, root.join(inp.arch.live_dir()).join(SHARED_SQUASHFS))
                .context("linking the shared squashfs into a live directory")?;
        }
    }
    for inp in inputs {
        // Exact names, not patterns: a file name may hold glob characters. The kernel and
        // initramfs are staged per architecture, so what is under boot/ stays out of the image.
        let mut excluded: Vec<PathBuf> = shared.clone();
        let boot = inp.rootfs.join("boot");
        if boot.is_dir() {
            for entry in fs::read_dir(&boot)? {
                excluded.push(Path::new("boot").join(entry?.file_name()));
            }
        }
        let list = ctx
            .spec
            .workdir
            .join(format!("{}.exclude", inp.arch.live_dir()));
        let mut text = String::new();
        for p in &excluded {
            // mksquashfs reads names separated by `/` whatever the host's own separator is.
            let names: Vec<_> = p.iter().map(|c| c.to_string_lossy()).collect();
            text.push_str(&names.join("/"));
            text.push('\n');
        }
        fs::write(&list, text)?;
        ctx.runner.run(
            ctx.rep,
            &Cmd::new("mksquashfs")
                .path(&inp.rootfs)
                .path(&root.join(inp.arch.live_dir()).join("filesystem.squashfs"))
                .args(adapter.squashfs_compression(inp.arch))
                .args(["-noappend", "-quiet", "-ef"])
                .path(&list),
        )?;
    }
    Ok(())
}

/// Build one self-contained GRUB EFI image per architecture in `efi_dir`.
pub fn build_loaders(ctx: &Ctx, inputs: &[ArchInput], efi_dir: &Path) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(efi_dir)?;
    let embedded = efi_dir.join("embedded.cfg");
    fs::write(&embedded, layout::embedded_cfg(&ctx.spec.volume_label))?;
    let mut loaders = Vec::new();
    for inp in inputs {
        let loader = efi_dir.join(inp.arch.efi_fallback_file());
        ctx.runner.run(
            ctx.rep,
            &Cmd::new("grub-mkstandalone")
                .args(["-O", inp.arch.grub_platform(), "-d"])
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
pub fn build_bios_core(ctx: &Ctx, inputs: &[ArchInput], dir: &Path) -> Result<Option<BiosBoot>> {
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
    use crate::adapters::alpine::Alpine;
    use crate::event::NullReporter;
    use crate::runner::Runner;
    use crate::shared::MIN_SHARED_BYTES;
    use crate::spec::{BuildSpec, Output};
    use std::sync::Mutex;

    /// Env name the recorder adds to a `mksquashfs` whose source tree held [`SHARED_MARKER`].
    const SEEN_MARKER: &str = "SEEN_SHARED_MARKER";

    /// Records each command and creates the file a `mksquashfs` would write (its second path).
    struct Recorder(Mutex<Vec<Cmd>>);

    impl Runner for Recorder {
        fn run(&self, _rep: &dyn crate::event::Reporter, cmd: &Cmd) -> Result<()> {
            let mut seen = cmd.clone();
            if cmd.program == "mksquashfs" {
                // The source tree is gone once staging ends, so note now whether it held the marker.
                if Path::new(&cmd.args[0]).join(SHARED_MARKER).exists() {
                    seen = seen.env(SEEN_MARKER, "1");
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

    fn input(base: &Path, arch: Arch, firmware: u8) -> ArchInput {
        let rootfs = base.join(arch.live_dir());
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
            vec![arch as u8; MIN_SHARED_BYTES as usize],
        )
        .unwrap();
        fs::write(rootfs.join("boot/vmlinuz-lts"), b"kernel").unwrap();
        ArchInput {
            arch,
            rootfs,
            boot: BootArtifacts {
                kernel: PathBuf::new(),
                initrd: PathBuf::new(),
                grub_modules: PathBuf::new(),
                bios_modules: None,
            },
        }
    }

    fn stage(name: &str, firmware: &[u8]) -> (PathBuf, PathBuf, Vec<Cmd>) {
        stage_archs(name, &[Arch::Amd64, Arch::Arm64], firmware)
    }

    fn stage_archs(name: &str, archs: &[Arch], firmware: &[u8]) -> (PathBuf, PathBuf, Vec<Cmd>) {
        let base = work(name);
        let out = base.join("iso-root");
        let inputs: Vec<ArchInput> = archs
            .iter()
            .zip(firmware)
            .map(|(a, f)| input(&base, *a, *f))
            .collect();
        for i in &inputs {
            fs::create_dir_all(out.join(i.arch.live_dir())).unwrap();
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
}
