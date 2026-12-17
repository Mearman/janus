//! OS version inspection and build manifest generation.
//!
//! Reads `/etc/os-release` (and optional Debian `/etc/debian_version`) from
//! built root filesystems so release ISO filenames and release tables include
//! the exact upstream OS version (or UTC build date for rolling releases).

use crate::arch::Arch;
use crate::spec::Persistence;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Resolved upstream OS version information for a built medium.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsVersionInfo {
    pub distro_id: String,
    pub name: String,
    pub pretty_name: String,
    pub version_id: Option<String>,
    pub version: Option<String>,
    pub version_codename: Option<String>,
    pub point_version: Option<String>,
    pub build_id: Option<String>,
    pub rolling: bool,
    /// Sanitized `[a-z0-9.-]` slug suitable for ISO filenames.
    pub filename_version: String,
    /// Human-readable OS version string for release notes.
    pub display_version: String,
}

/// Per `(variant, arch)` root filesystem summary recorded inside [`BuildManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemManifestEntry {
    pub variant: String,
    pub variant_label: String,
    pub arch: Arch,
    pub media_dir: String,
    pub pretty_name: String,
    pub version_id: Option<String>,
    pub kernel_version: Option<String>,
}

/// Structured build metadata optionally written alongside a generated ISO or image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildManifest {
    pub janus_version: String,
    pub distro: String,
    pub suite: String,
    pub variants: Vec<String>,
    pub archs: Vec<Arch>,
    pub persistence: Persistence,
    pub output: String,
    pub output_size_bytes: u64,
    pub build_date: String,
    pub os_version: OsVersionInfo,
    pub systems: Vec<SystemManifestEntry>,
}

/// Convert `time` to UTC `(year, month, day)` using Howard Hinnant's `civil_from_days` algorithm.
pub fn utc_date_ymd(time: SystemTime) -> (i32, u32, u32) {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    civil_from_days(days)
}

fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = y + if m <= 2 { 1 } else { 0 };
    (year as i32, m as u32, d as u32)
}

pub fn format_date_iso((year, month, day): (i32, u32, u32)) -> String {
    format!("{year:04}-{month:02}-{day:02}")
}

pub fn format_date_dot((year, month, day): (i32, u32, u32)) -> String {
    format!("{year:04}.{month:02}.{day:02}")
}

/// Parse `/etc/os-release` key=value entries following systemd's shell-like quoting rules.
pub fn parse_os_release(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        let val = unquote_os_release_value(v.trim());
        map.insert(key.to_string(), val);
    }
    map
}

fn unquote_os_release_value(v: &str) -> String {
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        let inner = &v[1..v.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some(esc @ ('"' | '\\' | '$' | '`')) => out.push(esc),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        out
    } else if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        v[1..v.len() - 1].to_string()
    } else {
        v.to_string()
    }
}

/// Sanitize a version string into a lowercase `[a-z0-9.-]` filename slug.
pub fn sanitize_version_slug(raw: &str) -> String {
    let s = raw.trim();
    let s = s
        .strip_prefix('v')
        .or_else(|| s.strip_prefix('V'))
        .unwrap_or(s);
    let mut out = String::with_capacity(s.len());
    let mut prev_dash = false;
    for ch in s.chars() {
        let low = ch.to_ascii_lowercase();
        if low.is_ascii_lowercase() || low.is_ascii_digit() || low == '.' {
            out.push(low);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') || out.ends_with('.') {
        out.pop();
    }
    out
}

fn non_empty(map: &BTreeMap<String, String>, key: &str) -> Option<String> {
    map.get(key)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn numeric_debian_version(text: &str) -> Option<String> {
    let t = text.trim();
    if !t.is_empty()
        && t.chars().next().is_some_and(|c| c.is_ascii_digit())
        && t.chars().all(|c| c.is_ascii_digit() || c == '.')
    {
        Some(t.to_string())
    } else {
        None
    }
}

/// Construct [`OsVersionInfo`] from parsed `/etc/os-release` fields and optional `/etc/debian_version`.
pub fn os_version_from_fields(
    fields: &BTreeMap<String, String>,
    debian_version: Option<&str>,
    fallback_id: &str,
    build_date: (i32, u32, u32),
) -> OsVersionInfo {
    let distro_id = non_empty(fields, "ID").unwrap_or_else(|| fallback_id.to_string());
    let name = non_empty(fields, "NAME").unwrap_or_else(|| distro_id.clone());
    let pretty_name = non_empty(fields, "PRETTY_NAME").unwrap_or_else(|| name.clone());
    let version_id = non_empty(fields, "VERSION_ID");
    let version = non_empty(fields, "VERSION");
    let version_codename = non_empty(fields, "VERSION_CODENAME");
    let point_version = debian_version.and_then(numeric_debian_version);

    let ostree_or_image_ver =
        non_empty(fields, "OSTREE_VERSION").or_else(|| non_empty(fields, "IMAGE_VERSION"));
    let build_id = ostree_or_image_ver
        .clone()
        .or_else(|| non_empty(fields, "BUILD_ID"));

    let explicit_rolling = build_id
        .as_deref()
        .is_some_and(|b| b.eq_ignore_ascii_case("rolling"))
        || version_id.is_none();
    let rolling = explicit_rolling;

    let build_date_dot = format_date_dot(build_date);
    let build_date_iso = format_date_iso(build_date);

    let filename_version = version_id
        .as_deref()
        .map(sanitize_version_slug)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| build_date_dot.clone());

    let display_version = if distro_id == "debian" {
        if let Some(pv) = &point_version {
            if let Some(codename) = &version_codename {
                format!("{name} {pv} ({codename})")
            } else {
                format!("{name} {pv}")
            }
        } else {
            pretty_name.clone()
        }
    } else if version_id.is_none() {
        format!("{pretty_name} (rolling, {build_date_iso})")
    } else if let Some(bid) = &ostree_or_image_ver {
        if pretty_name.contains(bid) {
            pretty_name.clone()
        } else {
            format!("{pretty_name} ({bid})")
        }
    } else if distro_id == "bazzite" {
        if let Some(bid) = &build_id {
            if pretty_name.contains(bid) {
                pretty_name.clone()
            } else {
                format!("{pretty_name} ({bid})")
            }
        } else {
            pretty_name.clone()
        }
    } else if distro_id == "fedora" {
        pretty_name
            .replace(" (Container Image)", "")
            .trim()
            .to_string()
    } else if let Some(ver) = &version {
        if pretty_name.contains(ver) {
            pretty_name.clone()
        } else {
            format!("{name} {ver}")
        }
    } else {
        pretty_name.clone()
    };

    OsVersionInfo {
        distro_id,
        name,
        pretty_name,
        version_id,
        version,
        version_codename,
        point_version,
        build_id,
        rolling,
        filename_version,
        display_version,
    }
}

/// Inspect `rootfs/etc/os-release` (falling back to `rootfs/usr/lib/os-release`)
/// and `rootfs/etc/debian_version` to determine the OS version.
pub fn inspect_rootfs_os_version(
    rootfs: &Path,
    fallback_id: &str,
    build_date: (i32, u32, u32),
) -> OsVersionInfo {
    let os_rel = fs::read_to_string(rootfs.join("etc/os-release"))
        .or_else(|_| fs::read_to_string(rootfs.join("usr/lib/os-release")))
        .unwrap_or_default();
    let deb_ver = fs::read_to_string(rootfs.join("etc/debian_version")).ok();
    let fields = parse_os_release(&os_rel);
    os_version_from_fields(&fields, deb_ver.as_deref(), fallback_id, build_date)
}

/// Detect the installed kernel release directory name under `lib/modules` or `usr/lib/modules`.
pub fn detect_rootfs_kernel_version(rootfs: &Path) -> Option<String> {
    let mut kvers = Vec::new();
    for rel in ["usr/lib/modules", "lib/modules"] {
        let dir = rootfs.join(rel);
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                if let Some(name) = entry.file_name().to_str() {
                    if !kvers.iter().any(|k| k == name) {
                        kvers.push(name.to_string());
                    }
                }
            }
        }
    }
    kvers.sort();
    kvers.pop()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("janus-meta-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn utc_date_handles_epoch_and_leap_years() {
        assert_eq!(utc_date_ymd(UNIX_EPOCH), (1970, 1, 1));
        // 2024-02-29 12:00:00 UTC = 19782 * 86400 + 43200
        let leap = UNIX_EPOCH + Duration::from_secs(19_782 * 86_400 + 43_200);
        assert_eq!(utc_date_ymd(leap), (2024, 2, 29));
        // 2026-12-17 00:00:00 UTC = 20804 * 86400
        let dec = UNIX_EPOCH + Duration::from_secs(20_804 * 86_400);
        assert_eq!(utc_date_ymd(dec), (2026, 12, 17));
        assert_eq!(format_date_iso((2026, 12, 17)), "2026-12-17");
        assert_eq!(format_date_dot((2026, 12, 17)), "2026.12.17");
    }

    #[test]
    fn parses_quotes_escapes_and_comments_in_os_release() {
        let raw = r#"
# comment
NAME="Ubuntu \"Custom\" \\ \$1 \`"
VERSION_ID='24.04'
SINGLE_WITH_ESCAPE='don'\''t'
UNQUOTED=rolling
EMPTY=""
BAD_LINE_WITHOUT_EQUALS
"#;
        let parsed = parse_os_release(raw);
        assert_eq!(parsed["NAME"], "Ubuntu \"Custom\" \\ $1 `");
        assert_eq!(parsed["VERSION_ID"], "24.04");
        assert_eq!(parsed["UNQUOTED"], "rolling");
        assert_eq!(parsed["EMPTY"], "");
        assert!(!parsed.contains_key("BAD_LINE_WITHOUT_EQUALS"));
    }

    #[test]
    fn sanitizes_filename_version_slugs() {
        assert_eq!(sanitize_version_slug("v3.25.0"), "3.25.0");
        assert_eq!(sanitize_version_slug("24.04 LTS"), "24.04-lts");
        assert_eq!(sanitize_version_slug("45 (Workstation)"), "45-workstation");
        assert_eq!(sanitize_version_slug("///"), "");
    }

    #[test]
    fn inspects_ubuntu_noble() {
        let dir = temp_dir("ubuntu");
        fs::create_dir_all(dir.join("etc")).unwrap();
        fs::write(
            dir.join("etc/os-release"),
            r#"
PRETTY_NAME="Ubuntu 24.04.3 LTS"
NAME="Ubuntu"
VERSION_ID="24.04"
VERSION="24.04.3 LTS (Noble Numbat)"
VERSION_CODENAME=noble
ID=ubuntu
"#,
        )
        .unwrap();
        let info = inspect_rootfs_os_version(&dir, "ubuntu", (2026, 12, 17));
        assert_eq!(info.distro_id, "ubuntu");
        assert_eq!(info.version_id.as_deref(), Some("24.04"));
        assert_eq!(info.filename_version, "24.04");
        assert_eq!(info.display_version, "Ubuntu 24.04.3 LTS (Noble Numbat)");
        assert!(!info.rolling);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspects_debian_bookworm_with_point_version() {
        let dir = temp_dir("debian");
        fs::create_dir_all(dir.join("etc")).unwrap();
        fs::write(
            dir.join("etc/os-release"),
            r#"
PRETTY_NAME="Debian GNU/Linux 12 (bookworm)"
NAME="Debian GNU/Linux"
VERSION_ID="12"
VERSION="12 (bookworm)"
VERSION_CODENAME=bookworm
ID=debian
"#,
        )
        .unwrap();
        fs::write(dir.join("etc/debian_version"), "12.11\n").unwrap();
        let info = inspect_rootfs_os_version(&dir, "debian", (2026, 12, 17));
        assert_eq!(info.filename_version, "12");
        assert_eq!(info.point_version.as_deref(), Some("12.11"));
        assert_eq!(info.display_version, "Debian GNU/Linux 12.11 (bookworm)");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspects_alpine_and_fedora() {
        let dir = temp_dir("alpine-fedora");
        let alp = dir.join("alpine");
        fs::create_dir_all(alp.join("etc")).unwrap();
        fs::write(
            alp.join("etc/os-release"),
            "NAME=\"Alpine Linux\"\nID=alpine\nVERSION_ID=3.25.0\nPRETTY_NAME=\"Alpine Linux v3.25\"\n",
        )
        .unwrap();
        let a_info = inspect_rootfs_os_version(&alp, "alpine", (2026, 12, 17));
        assert_eq!(a_info.filename_version, "3.25.0");
        assert_eq!(a_info.display_version, "Alpine Linux v3.25");

        let fed = dir.join("fedora");
        fs::create_dir_all(fed.join("usr/lib")).unwrap();
        fs::write(
            fed.join("usr/lib/os-release"),
            "NAME=\"Fedora Linux\"\nVERSION=\"45 (Container Image)\"\nID=fedora\nVERSION_ID=45\nPRETTY_NAME=\"Fedora Linux 45 (Container Image)\"\n",
        )
        .unwrap();
        let f_info = inspect_rootfs_os_version(&fed, "fedora", (2026, 12, 17));
        assert_eq!(f_info.filename_version, "45");
        assert_eq!(f_info.pretty_name, "Fedora Linux 45 (Container Image)");
        assert_eq!(f_info.display_version, "Fedora Linux 45");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspects_arch_rolling_and_bazzite_ostree() {
        let dir = temp_dir("arch-bazzite");
        let arch = dir.join("arch");
        fs::create_dir_all(arch.join("etc")).unwrap();
        fs::write(
            arch.join("etc/os-release"),
            "NAME=\"Arch Linux\"\nPRETTY_NAME=\"Arch Linux\"\nID=arch\nBUILD_ID=rolling\n",
        )
        .unwrap();
        let ar = inspect_rootfs_os_version(&arch, "arch", (2026, 12, 17));
        assert!(ar.rolling);
        assert_eq!(ar.filename_version, "2026.12.17");
        assert_eq!(ar.display_version, "Arch Linux (rolling, 2026-12-17)");

        let baz = dir.join("bazzite");
        fs::create_dir_all(baz.join("etc")).unwrap();
        fs::write(
            baz.join("etc/os-release"),
            "NAME=\"Bazzite\"\nID=bazzite\nVERSION_ID=43\nPRETTY_NAME=\"Bazzite (FROM Fedora Silverblue)\"\nOSTREE_VERSION=\"43.20261215.0\"\n",
        )
        .unwrap();
        let bz = inspect_rootfs_os_version(&baz, "bazzite", (2026, 12, 17));
        assert!(!bz.rolling);
        assert_eq!(bz.filename_version, "43");
        assert_eq!(
            bz.display_version,
            "Bazzite (FROM Fedora Silverblue) (43.20261215.0)"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_kernel_version_under_either_modules_dir() {
        let dir = temp_dir("kver");
        fs::create_dir_all(dir.join("usr/lib/modules/6.12.1-arch1-1")).unwrap();
        assert_eq!(
            detect_rootfs_kernel_version(&dir).as_deref(),
            Some("6.12.1-arch1-1")
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
