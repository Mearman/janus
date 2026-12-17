//! The user-facing description of a build. Serialisable so the CLI, the
//! helper and the GUI can all exchange it.

use crate::arch::Arch;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Output {
    /// A hybrid ISO that boots both architectures from UEFI.
    Iso { path: PathBuf },
    /// A raw GPT disk image.
    Image { path: PathBuf, size_mib: u64 },
    /// Written directly to a block device.
    Device { path: PathBuf },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Persistence {
    /// RAM-only overlay; everything resets on reboot.
    #[default]
    None,
    /// A shared partition keeps `/home` (identical on every architecture).
    DataOnly,
    /// Shared `/home` plus a per-architecture overlay for system directories.
    Full,
    /// A normal writable root per architecture (no live overlay).
    Installed,
}

impl std::str::FromStr for Persistence {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> anyhow::Result<Self> {
        Ok(match s {
            "none" => Persistence::None,
            "data" | "data-only" | "data_only" => Persistence::DataOnly,
            "full" => Persistence::Full,
            "installed" => Persistence::Installed,
            o => anyhow::bail!("unknown persistence mode '{o}' (none, data-only, full, installed)"),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildSpec {
    /// Adapter id, e.g. `ubuntu` or `debian`.
    pub distro: String,
    /// Suite/release (adapter default if omitted).
    pub suite: Option<String>,
    /// Architecture targets (e.g. amd64, arm64).
    pub archs: Vec<Arch>,
    /// OS variants to include (adapter default if empty). Multiple entries build a combined medium.
    #[serde(default)]
    pub variants: Vec<String>,
    pub output: Output,
    pub persistence: Persistence,
    /// Shared package list; applied per architecture, unavailable ones skipped.
    pub packages: Vec<String>,
    /// Scratch space and the per-architecture rootfs cache.
    pub workdir: PathBuf,
    /// Override the kernel metapackage (adapter default if omitted).
    pub kernel_package: Option<String>,
    /// Override the package mirror (adapter default per architecture if omitted).
    pub mirror: Option<String>,
    /// Optional path to write a JSON build manifest describing OS version and variants.
    #[serde(default)]
    pub manifest: Option<PathBuf>,
    /// Include boot-time self-test hooks that print markers on the serial console.
    pub selftest: bool,
    /// Volume label of the boot medium.
    pub volume_label: String,
    /// Size of each persistence partition on disk outputs (default 256 MiB;
    /// the shared one grows to fill an image or device that is larger).
    #[serde(default)]
    pub data_size_mib: Option<u64>,
    /// Writing to a device is refused unless this equals the device path.
    #[serde(default)]
    pub confirmed_device: Option<PathBuf>,
}

impl BuildSpec {
    pub fn new(distro: &str, output: Output, workdir: PathBuf) -> Self {
        Self {
            distro: distro.into(),
            suite: None,
            archs: Arch::DEFAULT.to_vec(),
            variants: Vec::new(),
            output,
            persistence: Persistence::None,
            packages: Vec::new(),
            workdir,
            kernel_package: None,
            mirror: None,
            manifest: None,
            selftest: false,
            volume_label: "JANUS_LIVE".into(),
            data_size_mib: None,
            confirmed_device: None,
        }
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        if self.archs.is_empty() {
            anyhow::bail!("at least one architecture is required");
        }
        let mut a = self.archs.clone();
        a.sort();
        a.dedup();
        if a.len() != self.archs.len() {
            anyhow::bail!("duplicate architecture in list");
        }
        for v in &self.variants {
            if !valid_token(v) {
                anyhow::bail!("invalid variant '{v}'");
            }
        }
        let mut vs = self.variants.clone();
        vs.sort();
        vs.dedup();
        if vs.len() != self.variants.len() {
            anyhow::bail!("duplicate variant in list");
        }
        if self.volume_label.len() > 32 || self.volume_label.is_empty() {
            anyhow::bail!("volume label must be 1-32 characters");
        }
        if matches!(self.output, Output::Iso { .. }) && self.persistence == Persistence::Installed {
            anyhow::bail!("an ISO is read-only; use a disk image or device for installed mode");
        }
        if !matches!(self.output, Output::Iso { .. }) && self.volume_label.len() > 16 {
            anyhow::bail!("volume label must be at most 16 characters for disk outputs");
        }
        if !self
            .volume_label
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            anyhow::bail!("volume label may only contain letters, digits, '_' and '-'");
        }
        // These values reach command lines (apt-get, debootstrap); reject anything
        // that could be read as an option or break out of an argument.
        for p in self.packages.iter().chain(self.kernel_package.iter()) {
            if !valid_package_name(p) {
                anyhow::bail!("invalid package name '{p}'");
            }
        }
        if let Some(s) = &self.suite {
            if !valid_token(s) {
                anyhow::bail!("invalid suite '{s}'");
            }
        }
        if let Some(m) = &self.mirror {
            if !(m.starts_with("http://") || m.starts_with("https://"))
                || m.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                anyhow::bail!("mirror must be an http(s) URL without spaces");
            }
        }
        Ok(())
    }
}

/// Debian package names: lowercase alphanumerics and `+ - .`, starting with
/// an alphanumeric. (Also accepts an optional `:arch` qualifier.)
pub fn valid_package_name(p: &str) -> bool {
    let name = p.split(':').next().unwrap_or("");
    let qualifier_ok = p.matches(':').count() <= 1;
    !p.is_empty()
        && qualifier_ok
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && p.chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.:_".contains(c))
}

fn valid_token(s: &str) -> bool {
    !s.is_empty()
        && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-._".contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_rejects_installed() {
        let mut s = BuildSpec::new(
            "ubuntu",
            Output::Iso {
                path: "x.iso".into(),
            },
            "w".into(),
        );
        assert!(s.validate().is_ok());
        s.persistence = Persistence::Installed;
        assert!(s.validate().is_err());
    }

    #[test]
    fn rejects_values_that_could_inject_options() {
        let mk = || {
            BuildSpec::new(
                "ubuntu",
                Output::Iso {
                    path: "x.iso".into(),
                },
                "w".into(),
            )
        };
        let mut s = mk();
        s.packages = vec![
            "htop".into(),
            "libc6-i386".into(),
            "g++".into(),
            "libstdc++6:arm64".into(),
        ];
        assert!(s.validate().is_ok());
        for bad in [
            "-oAPT::Foo=1",
            "--allow-unauthenticated",
            "a b",
            "x;rm",
            "",
            "../x",
            "A$(id)",
        ] {
            let mut s = mk();
            s.packages = vec![bad.into()];
            assert!(s.validate().is_err(), "accepted package {bad:?}");
        }
        let mut s = mk();
        s.suite = Some("--foo".into());
        assert!(s.validate().is_err());
        let mut s = mk();
        s.variants = vec!["--foo".into()];
        assert!(s.validate().is_err());
        let mut s = mk();
        s.variants = vec!["server".into(), "server".into()];
        assert!(s.validate().is_err());
        let mut s = mk();
        s.variants = vec!["server".into(), "desktop".into()];
        assert!(s.validate().is_ok());
        let mut s = mk();
        s.mirror = Some("file:///etc".into());
        assert!(s.validate().is_err());
        let mut s = mk();
        s.volume_label = "A B".into();
        assert!(s.validate().is_err());
    }

    #[test]
    fn roundtrips_json() {
        let s = BuildSpec::new(
            "debian",
            Output::Device {
                path: "/dev/sdz".into(),
            },
            "w".into(),
        );
        let j = serde_json::to_string(&s).unwrap();
        let back: BuildSpec = serde_json::from_str(&j).unwrap();
        assert_eq!(back.output, s.output);
        assert_eq!(back.archs, s.archs);
        assert!(back.variants.is_empty());
        assert!(back.manifest.is_none());

        // Legacy JSON missing variants/manifest deserializes cleanly.
        let val: serde_json::Value = serde_json::from_str(&j).unwrap();
        let mut obj = val.as_object().unwrap().clone();
        obj.remove("variants");
        obj.remove("manifest");
        let legacy: BuildSpec = serde_json::from_value(serde_json::Value::Object(obj)).unwrap();
        assert!(legacy.variants.is_empty());
        assert!(legacy.manifest.is_none());
    }
}
