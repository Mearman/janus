//! ISO target: a hybrid image that boots both architectures under UEFI.

use super::common::{build_loaders, esp_size_mib, make_esp_image, stage_live_tree, ArchInput};
use crate::adapter::{Ctx, OsAdapter};
use crate::runner::Cmd;
use anyhow::Result;
use std::fs;
use std::path::Path;

/// Build an ISO at `out` from prepared per-architecture systems.
pub fn build(ctx: &Ctx, adapter: &dyn OsAdapter, inputs: &[ArchInput], out: &Path) -> Result<()> {
    let spec = ctx.spec;
    let root = spec.workdir.join("iso-root");
    let efi_dir = spec.workdir.join("efi");
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&efi_dir);

    stage_live_tree(ctx, adapter, inputs, &root)?;
    let loaders = build_loaders(ctx, inputs, &efi_dir)?;

    // FAT image holding /EFI/BOOT/BOOT*.EFI: El Torito EFI entry and GPT ESP.
    let efi_img = root.join("efi.img");
    make_esp_image(ctx, &efi_img, esp_size_mib(&loaders), &loaders)?;

    // Loaders also at the ISO root for inspection and non-El-Torito tools.
    fs::create_dir_all(root.join("EFI/BOOT"))?;
    for l in &loaders {
        fs::copy(l, root.join("EFI/BOOT").join(l.file_name().unwrap()))?;
    }

    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)?;
    }
    if out.exists() {
        fs::remove_file(out)?;
    }
    ctx.runner.run(
        ctx.rep,
        &Cmd::new("xorriso")
            .args([
                "-as",
                "mkisofs",
                "-r",
                "-J",
                "-joliet-long",
                "-iso-level",
                "3",
                "-V",
            ])
            .arg(&spec.volume_label)
            .arg("-o")
            .path(out)
            .args(["-partition_offset", "16", "-appended_part_as_gpt"])
            .args([
                "-append_partition",
                "2",
                "C12A7328-F81F-11D2-BA4B-00A0C93EC93B",
            ])
            .path(&efi_img)
            .args(["-e", "efi.img", "-no-emul-boot"])
            .path(&root),
    )?;
    Ok(())
}
