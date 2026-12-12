//! Pieces shared by every output target.

use crate::adapter::{BootArtifacts, Ctx, OsAdapter};
use crate::arch::Arch;
use crate::layout;
use crate::runner::Cmd;
use anyhow::Result;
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
        if !with_squashfs {
            continue;
        }
        ctx.runner.run(
            ctx.rep,
            &Cmd::new("mksquashfs")
                .path(&inp.rootfs)
                .path(&dir.join("filesystem.squashfs"))
                .args(adapter.squashfs_compression(inp.arch))
                .args(["-noappend", "-quiet"])
                .args(["-wildcards", "-e", "boot/*"]),
        )?;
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
