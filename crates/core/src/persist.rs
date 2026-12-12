//! Persistence volumes: small labelled ext4 filesystems the live system finds
//! at boot. The same code builds the stand-alone images used for testing and
//! the data partition of disk images.

use crate::adapter::{Ctx, PersistVolume};
use crate::runner::Cmd;
use anyhow::{Context, Result};
use std::fs;
use std::path::Path;

/// Create a file-backed ext4 volume of `size_mib` holding the volume's config.
pub fn create_volume_image(
    ctx: &Ctx,
    path: &Path,
    size_mib: u64,
    vol: &PersistVolume,
) -> Result<()> {
    let staging = ctx.spec.workdir.join("persist-staging").join(&vol.label);
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging)?;
    fs::write(staging.join(&vol.conf_name), &vol.conf)?;
    if path.exists() {
        fs::remove_file(path)?;
    }
    let f = fs::File::create(path).with_context(|| format!("creating {}", path.display()))?;
    f.set_len(size_mib * 1024 * 1024)?;
    drop(f);
    ctx.runner.run(
        ctx.rep,
        &Cmd::new("mkfs.ext4")
            .args(["-q", "-F", "-L", &vol.label, "-d"])
            .path(&staging)
            .path(path),
    )?;
    Ok(())
}
