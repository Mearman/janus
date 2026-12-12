//! Block devices: listing them for a chooser, and the checks that must pass
//! before anything is written to one.

use crate::event::Reporter;
use crate::runner::{Cmd, Runner};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Partition {
    pub path: String,
    pub size_bytes: u64,
    pub fstype: Option<String>,
    pub label: Option<String>,
    pub mountpoints: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BlockDevice {
    pub path: String,
    pub size_bytes: u64,
    pub model: Option<String>,
    pub transport: Option<String>,
    pub removable: bool,
    pub partitions: Vec<Partition>,
}

impl BlockDevice {
    pub fn mounted(&self) -> bool {
        self.partitions.iter().any(|p| !p.mountpoints.is_empty())
    }
}

#[derive(Deserialize)]
struct LsblkOut {
    blockdevices: Vec<LsblkDev>,
}

#[derive(Deserialize)]
struct LsblkDev {
    path: String,
    #[serde(rename = "type")]
    kind: String,
    size: Option<serde_json::Value>,
    model: Option<String>,
    tran: Option<String>,
    rm: Option<serde_json::Value>,
    fstype: Option<String>,
    label: Option<String>,
    #[serde(default)]
    mountpoints: Vec<Option<String>>,
    #[serde(default)]
    children: Vec<LsblkDev>,
}

fn num(v: &Option<serde_json::Value>) -> u64 {
    match v {
        Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(serde_json::Value::String(s)) => s.parse().unwrap_or(0),
        _ => 0,
    }
}

fn truthy(v: &Option<serde_json::Value>) -> bool {
    match v {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => n.as_u64() == Some(1),
        Some(serde_json::Value::String(s)) => s == "1" || s == "true",
        _ => false,
    }
}

fn flatten(d: &LsblkDev, out: &mut Vec<Partition>) {
    for c in &d.children {
        out.push(Partition {
            path: c.path.clone(),
            size_bytes: num(&c.size),
            fstype: c.fstype.clone(),
            label: c.label.clone(),
            mountpoints: c.mountpoints.iter().flatten().cloned().collect(),
        });
        flatten(c, out);
    }
}

/// Parse `lsblk --json --bytes` output into whole disks (loop and optical
/// devices are skipped).
pub fn parse_lsblk(json: &str) -> Result<Vec<BlockDevice>> {
    let parsed: LsblkOut = serde_json::from_str(json).context("parsing lsblk output")?;
    let mut devs = Vec::new();
    for d in parsed.blockdevices.iter().filter(|d| d.kind == "disk") {
        let mut parts = Vec::new();
        flatten(d, &mut parts);
        // A disk's own mountpoints (no partition table) count as mounted too.
        let own: Vec<String> = d.mountpoints.iter().flatten().cloned().collect();
        if !own.is_empty() {
            parts.push(Partition {
                path: d.path.clone(),
                size_bytes: num(&d.size),
                fstype: d.fstype.clone(),
                label: d.label.clone(),
                mountpoints: own,
            });
        }
        devs.push(BlockDevice {
            path: d.path.clone(),
            size_bytes: num(&d.size),
            model: d
                .model
                .clone()
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty()),
            transport: d.tran.clone(),
            removable: truthy(&d.rm),
            partitions: parts,
        });
    }
    Ok(devs)
}

/// List disks with their partitions. Needs no privileges.
pub fn list(runner: &dyn Runner, rep: &dyn Reporter) -> Result<Vec<BlockDevice>> {
    let out = runner.capture(
        rep,
        &Cmd::new("lsblk").args([
            "--json",
            "--bytes",
            "--tree",
            "--paths",
            "-o",
            "PATH,TYPE,SIZE,MODEL,TRAN,RM,FSTYPE,LABEL,MOUNTPOINTS",
        ]),
    )?;
    parse_lsblk(&out)
}

/// Does `target` (or any partition of it) appear in /proc/mounts content?
pub fn mounted_in(mounts: &str, target: &Path) -> bool {
    let t = target.to_string_lossy();
    mounts
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .any(|src| {
            src == t
                || (src.starts_with(t.as_ref())
                    && src[t.len()..]
                        .trim_start_matches('p')
                        .chars()
                        .all(|c| c.is_ascii_digit())
                    && src.len() > t.len())
        })
}

/// Validate a write target; returns its size in bytes.
///
/// Block devices are refused unless the caller confirmed them by repeating the
/// path, and anything mounted is refused. Regular files (disk images, tests)
/// need no confirmation.
pub fn check_writable(path: &Path, confirmed: Option<&Path>) -> Result<u64> {
    let meta = fs::metadata(path).with_context(|| format!("{} does not exist", path.display()))?;
    let ft = meta.file_type();
    let size = if is_block(&ft) {
        if confirmed != Some(path) {
            bail!(
                "refusing to write to {}: confirm by passing the same path as the confirmation",
                path.display()
            );
        }
        let sys = Path::new("/sys/class/block")
            .join(path.file_name().unwrap_or_default())
            .join("size");
        fs::read_to_string(&sys)
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|sectors| sectors * 512)
            .context("cannot determine device size")?
    } else if ft.is_file() {
        meta.len()
    } else {
        bail!(
            "{} is neither a block device nor a regular file",
            path.display()
        );
    };
    let mounts = fs::read_to_string("/proc/mounts").unwrap_or_default();
    if mounted_in(&mounts, path) {
        bail!(
            "{} (or one of its partitions) is mounted; unmount it first",
            path.display()
        );
    }
    Ok(size)
}

/// Whether `ft` is a block device. Other hosts have no such file type, so it is never one there.
fn is_block(ft: &fs::FileType) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        ft.is_block_device()
    }
    #[cfg(not(unix))]
    {
        let _ = ft;
        false
    }
}

pub fn is_block_device(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| is_block(&m.file_type()))
        .unwrap_or(false)
}

pub fn path_of(p: &str) -> PathBuf {
    PathBuf::from(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"blockdevices":[
      {"path":"/dev/sda","type":"disk","size":500107862016,"model":"Samsung SSD ","tran":"sata","rm":false,"fstype":null,"label":null,"mountpoints":[null],
       "children":[{"path":"/dev/sda1","type":"part","size":536870912,"fstype":"vfat","label":"EFI","mountpoints":["/boot/efi"]},
                   {"path":"/dev/sda2","type":"part","size":499000000000,"fstype":"ext4","label":null,"mountpoints":["/"]}]},
      {"path":"/dev/sdb","type":"disk","size":"32010928128","model":"Flash Drive","tran":"usb","rm":"1","fstype":null,"label":null,"mountpoints":[null],"children":[]},
      {"path":"/dev/loop0","type":"loop","size":1000,"mountpoints":["/snap"]}
    ]}"#;

    #[test]
    fn parses_disks_and_detects_mounts() {
        let d = parse_lsblk(SAMPLE).unwrap();
        assert_eq!(d.len(), 2, "loop devices are skipped");
        assert!(d[0].mounted());
        assert_eq!(d[0].partitions.len(), 2);
        assert_eq!(d[1].size_bytes, 32010928128);
        assert!(d[1].removable);
        assert!(!d[1].mounted());
        assert_eq!(d[1].transport.as_deref(), Some("usb"));
    }

    #[test]
    fn mount_detection_matches_partitions_not_siblings() {
        let m = "/dev/sda1 /boot ext4 rw 0 0\n/dev/nvme0n1p2 / ext4 rw 0 0\n";
        assert!(mounted_in(m, Path::new("/dev/sda")));
        assert!(mounted_in(m, Path::new("/dev/nvme0n1")));
        assert!(!mounted_in(m, Path::new("/dev/sdb")));
        // /dev/sd must not match /dev/sda1.
        assert!(!mounted_in(m, Path::new("/dev/sd")));
    }

    #[test]
    fn regular_files_need_no_confirmation_but_report_size() {
        let tmp = std::env::temp_dir().join("janus-confirm-test.img");
        std::fs::write(&tmp, vec![0u8; 1024]).unwrap();
        assert_eq!(check_writable(&tmp, None).unwrap(), 1024);
        assert!(!is_block_device(&tmp));
        let _ = std::fs::remove_file(&tmp);
        assert!(
            check_writable(&tmp, None).is_err(),
            "missing path is an error"
        );
    }
}
