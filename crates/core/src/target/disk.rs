//! Disk target: a GPT layout written to an image file or a block device.
//!
//! ```text
//!   1  ESP            FAT32  BOOTX64.EFI + BOOTAA64.EFI
//!   2  JANUS_LIVE     ext4   GRUB config, per-architecture kernel/initrd/squashfs
//!   3  persistence    ext4   shared across architectures (if enabled)
//!   4+ persist-<arch> ext4   per-architecture system overlay (full mode)
//! ```
//!
//! Every partition is first built as its own image file with `mkfs -d`, so no
//! loop devices or mounts are needed, then copied to its offset.

use super::common::{
    build_bios_core, build_loaders, esp_size_mib, make_esp_image, stage_boot_tree, stage_live_tree,
    ArchInput, BiosBoot,
};
use crate::adapter::{self, Ctx, OsAdapter, PersistVolume};
use crate::device;
use crate::event::{Event, Reporter};
use crate::runner::{Cmd, Runner};
use crate::spec::{Output, Persistence};
use anyhow::{bail, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

const ESP_GUID: &str = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B";
const LINUX_GUID: &str = "0FC63DAF-8483-4772-8E79-3D69D8477DE4";
/// GPT type of the BIOS boot partition that holds GRUB's core image on a GPT disk.
const BIOS_BOOT_GUID: &str = "21686148-6449-6E6F-744E-656564454649";
const MIB: u64 = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Part {
    pub name: String,
    pub guid: &'static str,
    pub size_mib: u64,
    pub image: PathBuf,
    /// Offset from the start of the disk, in MiB.
    pub offset_mib: u64,
}

/// Total size of regular files under `dir` (symlinks are not followed). A file with several hard
/// links is counted once, because the filesystem it is written to stores it once.
pub fn dir_size(dir: &Path) -> u64 {
    let mut seen = std::collections::HashSet::new();
    dir_size_into(dir, &mut seen)
}

/// Identifies a file on the host: device and inode.
type FileId = (u64, u64);

#[cfg(unix)]
fn linked_file_id(m: &fs::Metadata) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    (m.nlink() > 1).then(|| (m.dev(), m.ino()))
}

/// Hard links do not exist off Unix.
#[cfg(not(unix))]
fn linked_file_id(_m: &fs::Metadata) -> Option<FileId> {
    None
}

fn dir_size_into(dir: &Path, seen: &mut std::collections::HashSet<FileId>) -> u64 {
    let mut total = 0;
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            if let Ok(m) = fs::symlink_metadata(e.path()) {
                if m.is_dir() {
                    total += dir_size_into(&e.path(), seen);
                } else if linked_file_id(&m).is_none_or(|id| seen.insert(id)) {
                    total += m.len();
                }
            }
        }
    }
    total
}

/// Size in MiB of an ext4 image able to hold `bytes` of content.
pub fn ext4_size_mib(bytes: u64) -> u64 {
    bytes * 115 / 100 / MIB + 48
}

/// Assign offsets: 1 MiB gap at the start, partitions packed back to back,
/// 1 MiB at the end for the backup GPT.
pub fn assign_offsets(parts: &mut [Part]) -> u64 {
    let mut off = 1;
    for p in parts.iter_mut() {
        p.offset_mib = off;
        off += p.size_mib;
    }
    off + 1
}

/// The `sfdisk` script describing `parts`. Sizes are in MiB, not sectors, so
/// the table is right on drives with 4096-byte sectors too.
pub fn sfdisk_script(parts: &[Part]) -> String {
    let mut s = String::from("label: gpt\n");
    for p in parts {
        s.push_str(&format!(
            "start={}MiB, size={}MiB, type={}, name=\"{}\"\n",
            p.offset_mib, p.size_mib, p.guid, p.name
        ));
    }
    s
}

fn make_ext4(ctx: &Ctx, path: &Path, size_mib: u64, label: &str, src: &Path) -> Result<()> {
    if path.exists() {
        fs::remove_file(path)?;
    }
    let f = fs::File::create(path)?;
    f.set_len(size_mib * MIB)?;
    drop(f);
    ctx.runner.run(
        ctx.rep,
        &Cmd::new("mkfs.ext4")
            .args(["-q", "-F", "-L", label, "-d"])
            .path(src)
            .path(path),
    )
}

pub(crate) fn volume_image(
    ctx: &Ctx,
    dir: &Path,
    vol: &PersistVolume,
    size_mib: u64,
) -> Result<PathBuf> {
    let staging = dir.join(format!("vol-{}", vol.label));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging)?;
    fs::write(staging.join(&vol.conf_name), &vol.conf)?;
    let img = dir.join(format!("{}.img", vol.label));
    make_ext4(ctx, &img, size_mib, &vol.label, &staging)?;
    Ok(img)
}

pub fn build(ctx: &Ctx, adapter: &dyn OsAdapter, inputs: &[ArchInput]) -> Result<PathBuf> {
    let spec = ctx.spec;
    let dest = match &spec.output {
        Output::Image { path, .. } | Output::Device { path } => path.clone(),
        Output::Iso { .. } => bail!("disk target used with an ISO output"),
    };
    let work = spec.workdir.join("disk");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work)?;

    // Decide the target size up front so a bad device is refused before any work.
    let (is_device, target_bytes) = match &spec.output {
        Output::Device { path } => (
            true,
            Some(device::check_writable(
                path,
                spec.confirmed_device.as_deref(),
            )?),
        ),
        Output::Image { size_mib, .. } => (false, Some(size_mib * MIB)),
        Output::Iso { .. } => unreachable!(),
    };

    // 1. Boot files.
    let installed = spec.persistence == Persistence::Installed;
    let live_root = work.join("live-root");
    if installed {
        stage_boot_tree(ctx, adapter, inputs, &live_root)?;
    } else {
        stage_live_tree(ctx, adapter, inputs, &live_root)?;
    }
    let loaders = build_loaders(ctx, inputs, &work.join("efi"))?;
    let bios = build_bios_core(ctx, inputs, &work.join("bios"))?;
    let esp_img = work.join("esp.img");
    let esp_mib = esp_size_mib(&loaders);
    make_esp_image(ctx, &esp_img, esp_mib, &loaders)?;

    let live_mib = ext4_size_mib(dir_size(&live_root));
    let live_img = work.join("live.img");
    make_ext4(ctx, &live_img, live_mib, &spec.volume_label, &live_root)?;

    let mut parts = vec![
        Part {
            name: "ESP".into(),
            guid: ESP_GUID,
            size_mib: esp_mib,
            image: esp_img,
            offset_mib: 0,
        },
        Part {
            name: spec.volume_label.clone(),
            guid: LINUX_GUID,
            size_mib: live_mib,
            image: live_img,
            offset_mib: 0,
        },
    ];

    // 2. Roots (installed mode) and persistence volumes. The shared volume
    //    grows to fill spare space.
    let targets: Vec<crate::adapter::SystemTarget> =
        inputs.iter().map(|i| i.target.clone()).collect();
    let vols = adapter.persistence_volumes(spec.persistence, &targets);
    let each = spec.data_size_mib.unwrap_or(256);
    let mut roots: Vec<(crate::adapter::SystemTarget, PathBuf, u64)> = Vec::new();
    if installed {
        for inp in inputs {
            let mib = ext4_size_mib(dir_size(&inp.rootfs)) + 256;
            roots.push((inp.target.clone(), inp.rootfs.clone(), mib));
        }
    }
    // The BIOS boot partition is created last so every other partition keeps its number.
    let bios_mib = match &bios {
        Some(b) => fs::metadata(&b.core)?.len() / MIB + 2,
        None => 0,
    };
    let fixed: u64 = parts.iter().map(|p| p.size_mib).sum::<u64>()
        + roots.iter().map(|r| r.2).sum::<u64>()
        + vols.iter().filter(|v| v.arch.is_some()).count() as u64 * each
        + bios_mib
        + 2;
    let wants_shared = installed || !vols.is_empty();
    let shared_mib = match target_bytes {
        Some(bytes) if wants_shared => {
            let total_mib = bytes / MIB;
            if total_mib < fixed + each {
                bail!(
                    "target is too small: at least {} MiB needed, {} MiB available",
                    fixed + each,
                    total_mib
                );
            }
            (total_mib - fixed).max(each)
        }
        Some(bytes) => {
            if bytes / MIB < fixed {
                bail!(
                    "target is too small: at least {fixed} MiB needed, {} MiB available",
                    bytes / MIB
                );
            }
            0
        }
        None => each,
    };
    for (t, rootfs, mib) in &roots {
        let label = t.root_label();
        let tag = t.media_dir();
        let img = work.join(format!("{label}.img"));
        make_ext4(ctx, &img, *mib, &label, rootfs)?;
        // Write this system's fstab into the image without copying the tree.
        let fstab = work.join(format!("fstab-{tag}"));
        fs::write(&fstab, adapter.fstab(&label, adapter::HOME_LABEL))?;
        let cmds = work.join(format!("debugfs-{tag}"));
        fs::write(
            &cmds,
            format!("rm /etc/fstab\nwrite {} /etc/fstab\n", fstab.display()),
        )?;
        ctx.runner.run(
            ctx.rep,
            &Cmd::new("debugfs")
                .arg("-w")
                .arg("-f")
                .path(&cmds)
                .path(&img),
        )?;
        parts.push(Part {
            name: label,
            guid: LINUX_GUID,
            size_mib: *mib,
            image: img,
            offset_mib: 0,
        });
    }
    if installed {
        // The shared home starts as a copy of the first architecture's /home
        // (both builds create the same users with the same ids).
        let img = work.join("home.img");
        make_ext4(
            ctx,
            &img,
            shared_mib,
            adapter::HOME_LABEL,
            &inputs[0].rootfs.join("home"),
        )?;
        parts.push(Part {
            name: adapter::HOME_LABEL.into(),
            guid: LINUX_GUID,
            size_mib: shared_mib,
            image: img,
            offset_mib: 0,
        });
    }
    for v in &vols {
        let size = if v.arch.is_some() { each } else { shared_mib };
        let img = volume_image(ctx, &work, v, size)?;
        parts.push(Part {
            name: v.label.clone(),
            guid: LINUX_GUID,
            size_mib: size,
            image: img,
            offset_mib: 0,
        });
    }

    if bios.is_some() {
        parts.push(Part {
            name: "BIOS boot".into(),
            guid: BIOS_BOOT_GUID,
            size_mib: bios_mib,
            image: PathBuf::new(),
            offset_mib: 0,
        });
    }
    let used_mib = assign_offsets(&mut parts);
    let total_mib = target_bytes
        .map(|b| b / MIB)
        .unwrap_or(used_mib)
        .max(used_mib);
    ctx.rep.emit(Event::Log {
        line: format!(
            "disk layout: {} partitions, {used_mib} MiB used of {total_mib} MiB",
            parts.len()
        ),
    });

    // 3. Partition table and contents.
    if !is_device {
        if let Some(d) = dest.parent() {
            fs::create_dir_all(d)?;
        }
        let f = fs::File::create(&dest).with_context(|| format!("creating {}", dest.display()))?;
        f.set_len(total_mib * MIB)?;
    }
    let script = work.join("table.sfdisk");
    fs::write(&script, sfdisk_script(&parts))?;
    write_table(ctx, &dest, &script)?;
    // The BIOS boot partition has no image: grub-bios-setup fills it below.
    for p in parts.iter().filter(|p| p.guid != BIOS_BOOT_GUID) {
        copy_into(ctx, &p.image, &dest, p.offset_mib * MIB)?;
    }
    if let Some(b) = &bios {
        install_bios_boot(ctx, b, &dest)?;
    }
    ctx.runner.run(ctx.rep, &Cmd::new("sync"))?;
    Ok(dest)
}

/// Where distributions put GRUB's `grub-bios-setup` when it is not on `PATH`.
const BIOS_SETUP_PATHS: &[&str] = &[
    "/usr/lib/grub/i386-pc/grub-bios-setup",
    "/usr/lib/grub/i386-pc/grub2-bios-setup",
    "/usr/sbin/grub-bios-setup",
    "/usr/sbin/grub2-bios-setup",
];

fn mount_source_for_path<'a>(path: &Path, mounts: &'a str) -> Option<&'a str> {
    let mut best: Option<(usize, &'a str)> = None;
    for line in mounts.lines() {
        let mut cols = line.split_whitespace();
        let Some(source) = cols.next() else {
            continue;
        };
        let Some(target) = cols.next() else {
            continue;
        };
        let unescaped = target.replace("\\040", " ");
        let target_path = Path::new(&unescaped);
        if (path == target_path || path.starts_with(target_path))
            && best.is_none_or(|(len, _)| unescaped.len() >= len)
        {
            best = Some((unescaped.len(), source));
        }
    }
    best.map(|(_, src)| src)
}

fn needs_block_backed_dir(dir: &Path) -> bool {
    let canon = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let Ok(mounts) = fs::read_to_string("/proc/mounts") else {
        return false;
    };
    mount_source_for_path(&canon, &mounts).is_some_and(|src| !src.starts_with('/'))
}

struct LoopExt4Mount<'a> {
    runner: &'a dyn Runner,
    rep: &'a dyn Reporter,
    mnt: PathBuf,
    img: PathBuf,
}

impl<'a> LoopExt4Mount<'a> {
    fn create(ctx: &'a Ctx, parent: &Path) -> Result<Self> {
        let img = parent.join("setup-fs.img");
        let mnt = parent.join("setup-mnt");
        let _ = fs::remove_file(&img);
        fs::File::create(&img)?.set_len(4 * MIB)?;
        ctx.runner.run(
            ctx.rep,
            &Cmd::new("mkfs.ext4").args(["-q", "-F"]).path(&img),
        )?;
        fs::create_dir_all(&mnt)?;
        ctx.runner.run(
            ctx.rep,
            &Cmd::new("mount").args(["-o", "loop"]).path(&img).path(&mnt),
        )?;
        Ok(Self {
            runner: ctx.runner,
            rep: ctx.rep,
            mnt,
            img,
        })
    }
}

impl Drop for LoopExt4Mount<'_> {
    fn drop(&mut self) {
        if self
            .runner
            .run(self.rep, &Cmd::new("umount").path(&self.mnt).cleanup())
            .is_err()
        {
            let _ = self.runner.run(
                self.rep,
                &Cmd::new("umount").arg("-l").path(&self.mnt).cleanup(),
            );
        }
        let _ = fs::remove_file(&self.img);
        let _ = fs::remove_dir(&self.mnt);
    }
}

/// Write GRUB's boot sector and core image onto `dest` (a disk image or device whose partition table has a BIOS boot partition).
fn install_bios_boot(ctx: &Ctx, bios: &BiosBoot, dest: &Path) -> Result<()> {
    let setup = BIOS_SETUP_PATHS
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
        .context(
            "grub-bios-setup not found: install grub-pc-bin (Debian, Ubuntu) or grub2-pc (Fedora)",
        )?;
    // grub-bios-setup reads boot.img and core.img from one directory and fails if that
    // directory sits on a non-device mount such as overlayfs or tmpfs.
    let parent = bios.core.parent().context("core image has no directory")?;
    let dir = parent.join("setup");
    fs::create_dir_all(&dir)?;
    let _scratch;
    let setup_dir = if needs_block_backed_dir(&dir) {
        let m = LoopExt4Mount::create(ctx, parent)?;
        let path = m.mnt.clone();
        _scratch = Some(m);
        path
    } else {
        _scratch = None;
        dir
    };
    fs::copy(bios.modules.join("boot.img"), setup_dir.join("boot.img"))?;
    fs::copy(&bios.core, setup_dir.join("core.img"))?;
    ctx.runner.run(
        ctx.rep,
        &Cmd::new(setup.to_string_lossy())
            .arg("--directory")
            .path(&setup_dir)
            .args(["--skip-fs-probe", "--force", "--allow-floppy"])
            .path(dest),
    )
}

/// Copy `image` into `dest` starting at byte `offset` (a multiple of 1 MiB).
pub(crate) fn copy_into(ctx: &Ctx, image: &Path, dest: &Path, offset: u64) -> Result<()> {
    debug_assert_eq!(offset % MIB, 0);
    ctx.runner.run(
        ctx.rep,
        &Cmd::new("dd")
            .arg(format!("if={}", image.display()))
            .arg(format!("of={}", dest.display()))
            .args(["bs=1M", "conv=notrunc,sparse", "status=none"])
            .arg(format!("seek={}", offset / MIB)),
    )
}

/// Feed the sfdisk script on stdin (our runner has no stdin, so go via sh).
fn write_table(ctx: &Ctx, dest: &Path, script: &Path) -> Result<()> {
    ctx.runner.run(
        ctx.rep,
        &Cmd::new("sh").args([
            "-c",
            "sfdisk --quiet --wipe always --wipe-partitions always --no-reread --no-tell-kernel --force \"$1\" < \"$2\"",
            "sh",
        ])
        .path(dest)
        .path(script),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(name: &str, size: u64) -> Part {
        Part {
            name: name.into(),
            guid: LINUX_GUID,
            size_mib: size,
            image: PathBuf::new(),
            offset_mib: 0,
        }
    }

    #[test]
    fn offsets_are_packed_with_gaps() {
        let mut parts = vec![p("a", 40), p("b", 100), p("c", 256)];
        let total = assign_offsets(&mut parts);
        assert_eq!(parts[0].offset_mib, 1);
        assert_eq!(parts[1].offset_mib, 41);
        assert_eq!(parts[2].offset_mib, 141);
        assert_eq!(total, 141 + 256 + 1);
    }

    #[test]
    fn sfdisk_script_uses_mib_so_any_sector_size_works() {
        let mut parts = vec![p("ESP", 40)];
        parts[0].guid = ESP_GUID;
        assign_offsets(&mut parts);
        let s = sfdisk_script(&parts);
        assert!(s.starts_with("label: gpt"));
        assert!(s.contains("start=1MiB, size=40MiB"));
        assert!(s.contains(ESP_GUID));
        assert!(s.contains("name=\"ESP\""));
    }

    #[test]
    fn ext4_size_has_headroom() {
        assert!(ext4_size_mib(100 * MIB) > 115);
        assert!(ext4_size_mib(0) >= 48);
    }

    #[test]
    fn mount_source_detects_overlay_and_tmpfs_vs_block_devices() {
        let mounts = "\
proc /proc proc rw 0 0
/dev/vda / ext4 rw 0 0
overlay / overlay rw 0 0
tmpfs /tmp tmpfs rw 0 0
/dev/mapper/root /mnt/real ext4 rw 0 0
";
        assert_eq!(
            mount_source_for_path(Path::new("/work/bios"), mounts),
            Some("overlay")
        );
        assert_eq!(
            mount_source_for_path(Path::new("/tmp/janus-work/disk/bios/setup"), mounts),
            Some("tmpfs")
        );
        assert_eq!(
            mount_source_for_path(Path::new("/tmp2/work"), mounts),
            Some("overlay")
        );
        assert_eq!(
            mount_source_for_path(Path::new("/mnt/real/janus"), mounts),
            Some("/dev/mapper/root")
        );

        let disk_root_mounts = "\
/dev/vda / ext4 rw 0 0
tmpfs /tmp tmpfs rw 0 0
";
        assert_eq!(
            mount_source_for_path(Path::new("/tmp2/work"), disk_root_mounts),
            Some("/dev/vda")
        );
        assert_eq!(
            mount_source_for_path(Path::new("/tmp/work"), disk_root_mounts),
            Some("tmpfs")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_hard_linked_file_is_counted_once() {
        let dir = std::env::temp_dir().join(format!("janus-dirsize-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a")).unwrap();
        fs::create_dir_all(dir.join("b")).unwrap();
        fs::write(dir.join("a/blob"), vec![1u8; 1000]).unwrap();
        fs::hard_link(dir.join("a/blob"), dir.join("b/blob")).unwrap();
        fs::write(dir.join("b/other"), vec![2u8; 500]).unwrap();
        assert_eq!(dir_size(&dir), 1500);
        fs::remove_dir_all(&dir).unwrap();
    }
}
