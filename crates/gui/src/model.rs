//! Form state and the rules that turn it into a build request. No UI code
//! lives here, so every rule is unit-tested.

use janus_core::device::BlockDevice;
use janus_core::{Arch, BuildSpec, Output, Persistence};
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OutputKind {
    Iso,
    Image,
    Drive,
}

impl OutputKind {
    pub const ALL: [OutputKind; 3] = [OutputKind::Iso, OutputKind::Image, OutputKind::Drive];

    pub fn label(self) -> &'static str {
        match self {
            OutputKind::Iso => "ISO file",
            OutputKind::Image => "Disk image",
            OutputKind::Drive => "Drive",
        }
    }
}

pub const PERSISTENCE: [Persistence; 4] = [
    Persistence::None,
    Persistence::DataOnly,
    Persistence::Full,
    Persistence::Installed,
];

pub fn persistence_label(p: Persistence) -> &'static str {
    match p {
        Persistence::None => "None",
        Persistence::DataOnly => "Data only",
        Persistence::Full => "Full",
        Persistence::Installed => "Installed",
    }
}

pub fn persistence_help(p: Persistence) -> &'static str {
    match p {
        Persistence::None => "Everything resets on reboot (RAM overlay).",
        Persistence::DataOnly => "Keeps /home, shared by every architecture.",
        Persistence::Full => "Shared /home plus a per-architecture system overlay.",
        Persistence::Installed => "A normal writable system per architecture, shared /home.",
    }
}

/// Everything the user can change, as plain values.
#[derive(Clone, Debug)]
pub struct Form {
    pub distro: String,
    /// Chosen OS variants for the selected distribution.
    pub variants: Vec<String>,
    /// Chosen architectures (any subset of [`Arch::ALL`]).
    pub chosen: Vec<Arch>,
    pub output: OutputKind,
    pub persistence: Persistence,
    /// Free text: package names separated by spaces or commas.
    pub packages: String,
    /// Output file for ISO and image outputs.
    pub output_path: String,
    pub image_size_mib: String,
    pub selected_device: Option<String>,
    /// The user must type the selected device path here to allow writing.
    pub confirm: String,
    pub workdir: String,
}

impl Form {
    pub fn new(home: &str) -> Self {
        let default_variant = janus_core::adapters::get("ubuntu")
            .map(|a| a.default_variant().to_string())
            .unwrap_or_else(|_| "server".into());
        Self {
            distro: "ubuntu".into(),
            variants: vec![default_variant],
            chosen: Arch::DEFAULT.to_vec(),
            output: OutputKind::Iso,
            persistence: Persistence::None,
            packages: String::new(),
            output_path: format!("{home}/janus-output/janus.iso"),
            image_size_mib: "4096".into(),
            selected_device: None,
            confirm: String::new(),
            workdir: format!("{home}/.cache/janus"),
        }
    }

    /// Switch distribution, keeping any chosen variants valid for it or falling back to its default.
    pub fn set_distro(&mut self, distro: &str) {
        self.distro = distro.into();
        if let Ok(ad) = janus_core::adapters::get(distro) {
            let supported = ad.variants();
            self.variants
                .retain(|v| supported.iter().any(|vi| vi.id == v));
            if self.variants.is_empty() {
                self.variants.push(ad.default_variant().to_string());
            }
        }
    }

    pub fn has_variant(&self, variant: &str) -> bool {
        self.variants.iter().any(|v| v == variant)
    }

    pub fn toggle_variant(&mut self, variant: &str) {
        if let Some(i) = self.variants.iter().position(|v| v == variant) {
            self.variants.remove(i);
        } else {
            self.variants.push(variant.to_string());
        }
    }

    /// Chosen variants ordered cleanly as advertised by the active distribution adapter.
    pub fn selected_variants(&self) -> Vec<String> {
        if let Ok(ad) = janus_core::adapters::get(&self.distro) {
            ad.variants()
                .iter()
                .filter(|vi| self.has_variant(vi.id))
                .map(|vi| vi.id.to_string())
                .collect()
        } else {
            self.variants.clone()
        }
    }

    /// The chosen architectures, in the tool's canonical order.
    pub fn archs(&self) -> Vec<Arch> {
        Arch::ALL
            .iter()
            .copied()
            .filter(|a| self.chosen.contains(a))
            .collect()
    }

    pub fn has_arch(&self, arch: Arch) -> bool {
        self.chosen.contains(&arch)
    }

    pub fn toggle_arch(&mut self, arch: Arch) {
        if let Some(i) = self.chosen.iter().position(|a| *a == arch) {
            self.chosen.remove(i);
        } else {
            self.chosen.push(arch);
        }
    }

    pub fn persistence_allowed(&self, p: Persistence) -> bool {
        // An ISO is read-only, so a normal writable install makes no sense on it.
        !(self.output == OutputKind::Iso && p == Persistence::Installed)
    }

    /// Change the output kind, keeping the rest of the form consistent.
    pub fn set_output(&mut self, kind: OutputKind) {
        self.output = kind;
        if !self.persistence_allowed(self.persistence) {
            self.persistence = Persistence::DataOnly;
        }
        let ext = match kind {
            OutputKind::Iso => Some("iso"),
            OutputKind::Image => Some("img"),
            OutputKind::Drive => None,
        };
        if let Some(ext) = ext {
            for old in ["iso", "img"] {
                if let Some(stem) = self.output_path.strip_suffix(&format!(".{old}")) {
                    self.output_path = format!("{stem}.{ext}");
                    break;
                }
            }
        }
        if kind != OutputKind::Drive {
            self.confirm.clear();
        }
    }

    pub fn select_device(&mut self, dev: &BlockDevice) -> Result<(), String> {
        device_selectable(dev)?;
        if self.selected_device.as_deref() != Some(dev.path.as_str()) {
            self.confirm.clear();
        }
        self.selected_device = Some(dev.path.clone());
        Ok(())
    }

    pub fn package_list(&self) -> Vec<String> {
        self.packages
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect()
    }

    /// True once the user has typed the selected device's path exactly.
    pub fn erase_confirmed(&self) -> bool {
        self.selected_device
            .as_deref()
            .is_some_and(|d| d == self.confirm.trim())
    }

    /// Everything that currently prevents starting a build, in plain words.
    pub fn problems(&self) -> Vec<String> {
        let mut p = Vec::new();
        if self.archs().is_empty() {
            p.push("Choose at least one architecture.".to_string());
        }
        if self.selected_variants().is_empty() {
            p.push("Choose at least one variant.".to_string());
        }
        if !self.persistence_allowed(self.persistence) {
            p.push("An ISO cannot use the Installed mode.".into());
        }
        // Ask the distribution up front, so an impossible choice is explained here
        // rather than after a long download.
        if let Ok(adapter) = janus_core::adapters::get(&self.distro) {
            let vars = self.selected_variants();
            let check_vars: Vec<String> = if vars.is_empty() {
                vec![adapter.default_variant().to_string()]
            } else {
                vars
            };
            for arch in self.archs() {
                if let Err(e) = adapter.supports(adapter.default_suite(), arch) {
                    p.push(format!("{e}"));
                } else {
                    for v in &check_vars {
                        if let Err(e) = adapter.supports_variant(adapter.default_suite(), v, arch) {
                            p.push(format!("{e}"));
                        }
                    }
                }
            }
        }
        match self.output {
            OutputKind::Iso | OutputKind::Image => {
                if !self.output_path.starts_with('/') {
                    p.push("The output file must be an absolute path.".into());
                }
                if self.output == OutputKind::Image
                    && self.image_size_mib.trim().parse::<u64>().is_err()
                {
                    p.push("The image size must be a whole number of MiB.".into());
                }
            }
            OutputKind::Drive => match &self.selected_device {
                None => p.push("Choose a drive.".into()),
                Some(_) if !self.erase_confirmed() => {
                    p.push("Type the drive's path to confirm that it will be erased.".into())
                }
                Some(_) => {}
            },
        }
        if !self.workdir.starts_with('/') {
            p.push("The work directory must be an absolute path.".into());
        }
        p
    }

    /// Build the request, or explain why not.
    pub fn to_spec(&self) -> Result<BuildSpec, Vec<String>> {
        let problems = self.problems();
        if !problems.is_empty() {
            return Err(problems);
        }
        let output = match self.output {
            OutputKind::Iso => Output::Iso {
                path: PathBuf::from(&self.output_path),
            },
            OutputKind::Image => Output::Image {
                path: PathBuf::from(&self.output_path),
                size_mib: self.image_size_mib.trim().parse().unwrap_or(4096),
            },
            OutputKind::Drive => Output::Device {
                path: PathBuf::from(self.selected_device.clone().unwrap_or_default()),
            },
        };
        let mut spec = BuildSpec::new(&self.distro, output, PathBuf::from(&self.workdir));
        spec.archs = self.archs();
        spec.variants = self.selected_variants();
        spec.persistence = self.persistence;
        spec.packages = self.package_list();
        if let Some(Output::Device { path }) = Some(&spec.output) {
            spec.confirmed_device = Some(path.clone());
        }
        spec.validate().map_err(|e| vec![format!("{e:#}")])?;
        Ok(spec)
    }
}

/// Why a drive cannot be chosen, if it cannot.
pub fn device_selectable(dev: &BlockDevice) -> Result<(), String> {
    if dev.mounted() {
        return Err(format!(
            "{} has mounted partitions; unmount them first.",
            dev.path
        ));
    }
    if dev.size_bytes == 0 {
        return Err(format!("{} reports no size (no media?).", dev.path));
    }
    Ok(())
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// A short, human description of a drive for the chooser.
pub fn describe_device(dev: &BlockDevice) -> String {
    let mut s = format!("{}  {}", dev.path, human_size(dev.size_bytes));
    if let Some(m) = &dev.model {
        s.push_str(&format!("  {m}"));
    }
    if let Some(t) = &dev.transport {
        s.push_str(&format!(
            "  ({t}{})",
            if dev.removable { ", removable" } else { "" }
        ));
    }
    s
}

/// One line per partition: what would be destroyed.
pub fn describe_partitions(dev: &BlockDevice) -> Vec<String> {
    if dev.partitions.is_empty() {
        return vec!["No partitions (blank or unpartitioned).".into()];
    }
    dev.partitions
        .iter()
        .map(|p| {
            let mut s = format!("{}  {}", p.path, human_size(p.size_bytes));
            if let Some(f) = &p.fstype {
                s.push_str(&format!("  {f}"));
            }
            if let Some(l) = &p.label {
                s.push_str(&format!("  \"{l}\""));
            }
            if !p.mountpoints.is_empty() {
                s.push_str(&format!("  mounted at {}", p.mountpoints.join(", ")));
            }
            s
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use janus_core::device::Partition;

    fn usb() -> BlockDevice {
        BlockDevice {
            path: "/dev/sdb".into(),
            size_bytes: 32_010_928_128,
            model: Some("Flash Drive".into()),
            transport: Some("usb".into()),
            removable: true,
            partitions: vec![Partition {
                path: "/dev/sdb1".into(),
                size_bytes: 32_000_000_000,
                fstype: Some("vfat".into()),
                label: Some("DATA".into()),
                mountpoints: vec![],
            }],
        }
    }

    fn form() -> Form {
        Form::new("/home/me")
    }

    #[test]
    fn defaults_build_a_valid_iso_request() {
        let spec = form().to_spec().unwrap();
        assert_eq!(spec.archs, vec![Arch::Amd64, Arch::Arm64]);
        assert_eq!(spec.variants, vec!["server"]);
        assert!(matches!(spec.output, Output::Iso { ref path } if path.ends_with("janus.iso")));
        assert_eq!(spec.persistence, Persistence::None);
    }

    #[test]
    fn variants_can_be_combined_and_distro_switch_resets_invalid_ones() {
        let mut f = form();
        f.toggle_variant("desktop");
        assert_eq!(f.selected_variants(), vec!["server", "desktop"]);
        let spec = f.to_spec().unwrap();
        assert_eq!(spec.variants, vec!["server", "desktop"]);

        // Switching to bazzite replaces invalid server/desktop with bazzite's default flavor.
        f.set_distro("bazzite");
        assert_eq!(f.selected_variants(), vec!["kde"]);
        f.toggle_variant("gnome");
        assert_eq!(f.selected_variants(), vec!["kde", "gnome"]);

        // Switching to fedora resets bazzite flavors to server.
        f.set_distro("fedora");
        assert_eq!(f.selected_variants(), vec!["server"]);

        // Deselecting every variant fails validation clearly.
        f.toggle_variant("server");
        assert!(f.problems().iter().any(|p| p.contains("variant")));
    }

    #[test]
    fn installed_is_not_offered_for_iso_and_is_dropped_when_switching() {
        let mut f = form();
        assert!(!f.persistence_allowed(Persistence::Installed));
        f.set_output(OutputKind::Image);
        f.persistence = Persistence::Installed;
        assert!(f.to_spec().is_ok());
        f.set_output(OutputKind::Iso);
        assert_ne!(
            f.persistence,
            Persistence::Installed,
            "must fall back, not stay invalid"
        );
        assert!(f.to_spec().is_ok());
    }

    #[test]
    fn switching_output_updates_the_file_extension() {
        let mut f = form();
        f.set_output(OutputKind::Image);
        assert!(f.output_path.ends_with("janus.img"));
        f.set_output(OutputKind::Iso);
        assert!(f.output_path.ends_with("janus.iso"));
        f.output_path = "/data/custom-name".into();
        f.set_output(OutputKind::Image);
        assert_eq!(f.output_path, "/data/custom-name");
    }

    #[test]
    fn needs_at_least_one_architecture() {
        let mut f = form();
        f.chosen.clear();
        assert!(f.to_spec().is_err());
        f.toggle_arch(Arch::Arm64);
        assert_eq!(f.to_spec().unwrap().archs, vec![Arch::Arm64]);
    }

    #[test]
    fn any_combination_of_the_six_architectures_can_be_chosen() {
        let mut f = form();
        f.set_distro("alpine");
        f.chosen.clear();
        for a in Arch::ALL.iter().rev() {
            f.toggle_arch(*a);
        }
        // Reported in canonical order whatever order they were ticked in.
        assert_eq!(f.archs(), Arch::ALL.to_vec());
        assert_eq!(f.to_spec().unwrap().archs, Arch::ALL.to_vec());
        f.toggle_arch(Arch::Riscv64);
        assert!(!f.has_arch(Arch::Riscv64));
        assert_eq!(f.archs().len(), 5);
    }

    #[test]
    fn a_distro_that_does_not_publish_an_architecture_is_explained() {
        let mut f = form();
        f.set_distro("ubuntu");
        f.toggle_arch(Arch::I386);
        let problems = f.problems();
        assert!(problems.iter().any(|p| p.contains("i386")), "{problems:?}");
        f.set_distro("alpine");
        assert!(f.problems().is_empty(), "{:?}", f.problems());
    }

    #[test]
    fn fedora_allows_amd64_and_arm64_and_explains_unsupported_arches() {
        let mut f = form();
        f.set_distro("fedora");
        assert!(f.problems().is_empty(), "{:?}", f.problems());
        f.toggle_arch(Arch::I386);
        let problems = f.problems();
        assert!(problems.iter().any(|p| p.contains("i386")), "{problems:?}");
    }

    #[test]
    fn arch_allows_amd64_and_arm64_and_explains_unsupported_arches() {
        let mut f = form();
        f.set_distro("arch");
        assert!(f.problems().is_empty(), "{:?}", f.problems());
        f.toggle_arch(Arch::I386);
        let problems = f.problems();
        assert!(problems.iter().any(|p| p.contains("i386")), "{problems:?}");
    }

    #[test]
    fn bazzite_allows_only_amd64_and_explains_unsupported_arches() {
        let mut f = form();
        f.set_distro("bazzite");
        let problems = f.problems();
        assert!(problems.iter().any(|p| p.contains("arm64")), "{problems:?}");
        assert!(problems.iter().any(|p| p.contains("amd64")), "{problems:?}");
        f.toggle_arch(Arch::Arm64);
        assert!(f.problems().is_empty(), "{:?}", f.problems());
    }

    #[test]
    fn drive_writes_require_selection_and_typed_confirmation() {
        let mut f = form();
        f.set_output(OutputKind::Drive);
        assert!(f.to_spec().is_err(), "no drive chosen");
        f.select_device(&usb()).unwrap();
        assert!(f.to_spec().is_err(), "chosen but not confirmed");
        f.confirm = "/dev/sdc".into();
        assert!(f.to_spec().is_err(), "wrong path typed");
        f.confirm = " /dev/sdb ".into();
        let spec = f.to_spec().unwrap();
        assert!(
            matches!(spec.output, Output::Device { ref path } if path == &PathBuf::from("/dev/sdb"))
        );
        assert_eq!(spec.confirmed_device, Some(PathBuf::from("/dev/sdb")));
    }

    #[test]
    fn changing_the_selected_drive_resets_the_confirmation() {
        let mut f = form();
        f.set_output(OutputKind::Drive);
        f.select_device(&usb()).unwrap();
        f.confirm = "/dev/sdb".into();
        assert!(f.erase_confirmed());
        let mut other = usb();
        other.path = "/dev/sdc".into();
        f.select_device(&other).unwrap();
        assert!(
            !f.erase_confirmed(),
            "confirmation for sdb must not carry over to sdc"
        );
        // Re-selecting the same drive keeps what was typed.
        f.confirm = "/dev/sdc".into();
        f.select_device(&other).unwrap();
        assert!(f.erase_confirmed());
    }

    #[test]
    fn mounted_drives_cannot_be_selected() {
        let mut d = usb();
        d.partitions[0].mountpoints = vec!["/media/me/DATA".into()];
        let mut f = form();
        f.set_output(OutputKind::Drive);
        assert!(f.select_device(&d).is_err());
        assert!(f.selected_device.is_none());
    }

    #[test]
    fn switching_away_from_drive_forgets_the_confirmation() {
        let mut f = form();
        f.set_output(OutputKind::Drive);
        f.select_device(&usb()).unwrap();
        f.confirm = "/dev/sdb".into();
        f.set_output(OutputKind::Iso);
        f.set_output(OutputKind::Drive);
        assert!(!f.erase_confirmed());
    }

    #[test]
    fn package_text_is_split_and_validated() {
        let mut f = form();
        f.packages = "htop, vim\n git".into();
        assert_eq!(f.package_list(), vec!["htop", "vim", "git"]);
        assert!(f.to_spec().is_ok());
        f.packages = "--allow-unauthenticated".into();
        assert!(
            f.to_spec().is_err(),
            "core validation must reject option-like names"
        );
    }

    #[test]
    fn image_size_must_be_numeric() {
        let mut f = form();
        f.set_output(OutputKind::Image);
        f.image_size_mib = "lots".into();
        assert!(f.to_spec().is_err());
        f.image_size_mib = "8192".into();
        assert!(matches!(
            f.to_spec().unwrap().output,
            Output::Image { size_mib: 8192, .. }
        ));
    }

    #[test]
    fn relative_paths_are_refused() {
        let mut f = form();
        f.output_path = "janus.iso".into();
        assert!(f.to_spec().is_err());
    }

    #[test]
    fn describes_drives_for_the_chooser() {
        let d = usb();
        let s = describe_device(&d);
        assert!(s.contains("/dev/sdb") && s.contains("32.0 GB") && s.contains("usb, removable"));
        let parts = describe_partitions(&d);
        assert_eq!(parts.len(), 1);
        assert!(parts[0].contains("vfat") && parts[0].contains("DATA"));
        assert_eq!(human_size(999), "999 B");
        assert_eq!(human_size(1_500_000), "1.5 MB");
    }
}
