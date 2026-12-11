//! Add persistence partitions to a hybrid ISO that was written to a drive (or
//! an image file). The ISO's own partitions are left untouched; new
//! partitions are appended after them and found at boot by label.

use crate::adapter::{Ctx, OsAdapter};
use crate::device;
use crate::runner::Cmd;
use crate::target::disk::{self, Part};
use anyhow::{bail, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

const LINUX_GUID: &str = "0FC63DAF-8483-4772-8E79-3D69D8477DE4";
const MIB: u64 = 1024 * 1024;
const SECTOR: u64 = 512;

/// First free sector after the last partition, aligned up to 1 MiB.
/// `sfdisk_dump` is the output of `sfdisk -d`.
pub fn first_free_sector(sfdisk_dump: &str) -> Result<u64> {
    let mut end = 0u64;
    for line in sfdisk_dump.lines() {
        let (Some(s), Some(z)) = (field(line, "start="), field(line, "size=")) else { continue };
        end = end.max(s + z);
    }
    if end == 0 {
        bail!("no partitions found; is this a hybrid ISO with a GPT?");
    }
    let align = MIB / SECTOR;
    Ok(end.div_ceil(align) * align)
}

fn field(line: &str, key: &str) -> Option<u64> {
    let i = line.find(key)? + key.len();
    line[i..].trim_start().split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// Add the adapter's persistence volumes for the spec's mode after the ISO.
///
/// `grow_to_mib` extends an image *file* to that size first (ignored for block
/// devices, which have a fixed size). The shared volume takes the space left
/// over after the per-architecture volumes.
pub fn add_persistence(
    ctx: &Ctx,
    adapter: &dyn OsAdapter,
    target: &Path,
    grow_to_mib: Option<u64>,
) -> Result<Vec<String>> {
    let spec = ctx.spec;
    let vols = adapter.persistence_volumes(spec.persistence, &spec.archs);
    if vols.is_empty() {
        bail!("persistence mode needs no volumes");
    }
    if !device::is_block_device(target) {
        if let Some(mib) = grow_to_mib {
            let f = fs::OpenOptions::new().write(true).open(target)?;
            if f.metadata()?.len() < mib * MIB {
                f.set_len(mib * MIB)?;
            }
        }
    }
    let size = device::check_writable(target, spec.confirmed_device.as_deref())?;

    // The ISO's backup GPT header sits at the end of the ISO; move it to the
    // end of the (larger) target so the space after the ISO is usable.
    ctx.runner.run(ctx.rep, &Cmd::new("sfdisk").args(["--relocate", "gpt-bak-std"]).path(target))?;
    let dump = ctx.runner.capture(ctx.rep, &Cmd::new("sfdisk").arg("-d").path(target))?;
    let start = first_free_sector(&dump)?;
    let free_mib = size.saturating_sub(start * SECTOR + MIB) / MIB;

    let each = spec.data_size_mib.unwrap_or(256);
    let per_arch = vols.iter().filter(|v| v.arch.is_some()).count() as u64;
    let needed = per_arch * each + each;
    if free_mib < needed {
        bail!("not enough free space after the ISO: {free_mib} MiB free, {needed} MiB needed");
    }
    let shared = free_mib - per_arch * each;

    let work = spec.workdir.join("hybrid");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work)?;
    let mut parts: Vec<Part> = Vec::new();
    let mut off = start / (MIB / SECTOR);
    for v in &vols {
        let size_mib = if v.arch.is_some() { each } else { shared };
        let image = disk::volume_image(ctx, &work, v, size_mib)?;
        parts.push(Part { name: v.label.clone(), guid: LINUX_GUID, size_mib, image, offset_mib: off });
        off += size_mib;
    }
    let mut script = String::new();
    for p in &parts {
        script.push_str(&format!(
            "start={}, size={}, type={}, name=\"{}\"\n",
            p.offset_mib * MIB / SECTOR,
            p.size_mib * MIB / SECTOR,
            p.guid,
            p.name
        ));
    }
    let script_path: PathBuf = work.join("append.sfdisk");
    fs::write(&script_path, script)?;
    ctx.runner.run(
        ctx.rep,
        &Cmd::new("sh")
            .args([
                "-c",
                "sfdisk --quiet --append --no-reread --no-tell-kernel --force \"$1\" < \"$2\"",
                "sh",
            ])
            .path(target)
            .path(&script_path),
    )?;
    for p in &parts {
        disk::copy_into(ctx, &p.image, target, p.offset_mib * MIB)
            .with_context(|| format!("writing {}", p.name))?;
    }
    ctx.runner.run(ctx.rep, &Cmd::new("sync"))?;
    Ok(parts.into_iter().map(|p| p.name).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUMP: &str = "label: gpt\nunit: sectors\n\n\
        x.iso1 : start=          64, size=      677948, type=EBD0A0A2, uuid=A, name=\"ISO9660\"\n\
        x.iso2 : start=      678012, size=       81920, type=C12A7328, uuid=B, name=\"Appended2\"\n\
        x.iso3 : start=      759932, size=         600, type=EBD0A0A2, uuid=C, name=\"Gap1\"\n";

    #[test]
    fn finds_next_aligned_sector_after_last_partition() {
        // Last partition ends at 760532 -> next MiB boundary (2048 sectors).
        assert_eq!(first_free_sector(DUMP).unwrap(), 761856);
        assert_eq!(first_free_sector(DUMP).unwrap() % 2048, 0);
    }

    #[test]
    fn rejects_empty_table() {
        assert!(first_free_sector("label: gpt\n").is_err());
    }
}
