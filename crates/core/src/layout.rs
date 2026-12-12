//! Boot-medium layout: GRUB configuration shared by every architecture.
//!
//! One `grub.cfg` serves all machines. GRUB sets `$grub_cpu` according to the
//! firmware it runs on, so each machine selects its own kernel and root
//! filesystem from the same medium.

use crate::adapter::{BootArtifacts, OsAdapter};
use crate::arch::Arch;
use crate::spec::BuildSpec;

/// Config embedded in each standalone GRUB image: load the drivers needed to
/// read the medium, find it by label and hand over to the real config.
///
/// `prefix` must be left alone: a standalone image carries its modules in an
/// in-memory disk, and pointing `prefix` at the medium would hide them. If the
/// medium is not found, say so instead of loading this config again forever.
pub fn embedded_cfg(volume_label: &str) -> String {
    format!(
        "insmod part_gpt\n\
         insmod part_msdos\n\
         insmod fat\n\
         insmod iso9660\n\
         insmod ext2\n\
         search --no-floppy --label {volume_label} --set=medium\n\
         if [ -z \"$medium\" ]; then\n\
         \x20 echo \"janus: boot medium with label {volume_label} not found\"\n\
         \x20 sleep 10\n\
         else\n\
         \x20 set root=$medium\n\
         \x20 configfile ($medium)/boot/grub/grub.cfg\n\
         fi\n"
    )
}

pub fn grub_cfg(
    spec: &BuildSpec,
    adapter: &dyn OsAdapter,
    archs: &[(Arch, BootArtifacts)],
) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "set timeout={}\nset default=0\n",
        if spec.selftest { 1 } else { 5 }
    ));
    if spec.selftest {
        // Make the boot menu visible on a serial console. Only the x86 ports
        // need this; other firmware already routes its console there.
        let x86: Vec<_> = crate::arch::INFO
            .iter()
            .filter(|i| i.grub_serial)
            .map(|i| format!("\"$grub_cpu\" = \"{}\"", i.grub_cpu))
            .collect();
        s.push_str(&format!(
            "if [ {} ]; then\n  serial --unit=0 --speed=115200\n  terminal_input serial console\n  terminal_output serial console\nfi\n",
            x86.join(" -o ")
        ));
    }
    let entry = |arch: Arch| {
        let dir = arch.live_dir();
        let cmd = if spec.persistence == crate::spec::Persistence::Installed {
            adapter.installed_cmdline(arch, &crate::adapter::root_label(arch))
        } else {
            adapter.live_cmdline(arch, &dir, spec.persistence)
        };
        format!(
            "  menuentry \"{} system ({})\" {{\n    linux /{dir}/vmlinuz {cmd}\n    initrd /{dir}/initrd.img\n  }}\n",
            if spec.persistence == crate::spec::Persistence::Installed { "Installed" } else { "Live" },
            arch.deb(),
        )
    };
    // Legacy BIOS reports `$grub_cpu` as i386 whatever the processor, so a 64-bit system is chosen by asking the CPU for long mode.
    // GRUB's script language has no `&&`, so the answer is kept in a variable and tested on its own.
    let bios_amd64 = archs.iter().any(|(a, _)| *a == Arch::Amd64);
    if bios_amd64 {
        s.push_str("set janus_long=\nif [ \"$grub_platform\" = \"pc\" ]; then\n  insmod cpuid\n  if cpuid -l; then\n    set janus_long=1\n  fi\nfi\n");
        s.push_str("if [ \"$janus_long\" = \"1\" ]; then\n");
        s.push_str(&entry(Arch::Amd64));
    }
    let mut first = !bios_amd64;
    for (arch, _) in archs {
        s.push_str(&format!(
            "{}if [ \"$grub_cpu\" = \"{}\" ]; then\n{}",
            if first { "" } else { "el" },
            arch.grub_cpu(),
            entry(*arch),
        ));
        first = false;
    }
    s.push_str("else\n  menuentry \"No system for this CPU architecture on this medium\" {\n    echo \"Unsupported CPU architecture: $grub_cpu\"\n    sleep 5\n  }\nfi\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters;
    use crate::spec::{Output, Persistence};
    use std::path::PathBuf;

    fn arts() -> BootArtifacts {
        BootArtifacts {
            kernel: PathBuf::new(),
            initrd: PathBuf::new(),
            grub_modules: PathBuf::new(),
            bios_modules: None,
        }
    }

    #[test]
    fn one_config_selects_by_cpu() {
        let mut spec = BuildSpec::new(
            "ubuntu",
            Output::Iso {
                path: "x.iso".into(),
            },
            "w".into(),
        );
        spec.persistence = Persistence::DataOnly;
        let ad = adapters::get("ubuntu").unwrap();
        let cfg = grub_cfg(
            &spec,
            ad.as_ref(),
            &[(Arch::Amd64, arts()), (Arch::Arm64, arts())],
        );
        assert!(cfg.contains("$grub_cpu\" = \"x86_64\""));
        assert!(cfg.contains("elif [ \"$grub_cpu\" = \"arm64\""));
        assert!(cfg.contains("/live-amd64/vmlinuz"));
        assert!(cfg.contains("/live-arm64/vmlinuz"));
        assert!(cfg.contains("persistence-label=persistence"));
    }

    #[test]
    fn bios_long_mode_check_uses_only_syntax_grub_has() {
        let ad = adapters::get("ubuntu").unwrap();
        let mut spec = BuildSpec::new(
            "ubuntu",
            Output::Iso {
                path: "x.iso".into(),
            },
            "w".into(),
        );
        spec.persistence = Persistence::DataOnly;
        let both = grub_cfg(
            &spec,
            ad.as_ref(),
            &[(Arch::Amd64, arts()), (Arch::I386, arts())],
        );
        assert!(!both.contains("&&"), "GRUB scripts have no &&: {both}");
        assert!(!both.contains("elel"), "doubled else: {both}");
        // Every branch after the first is an `elif`, and the last is the `else`.
        assert!(
            both.lines()
                .filter(|l| l.starts_with("el"))
                .all(|l| l.starts_with("elif [") || l == "else"),
            "{both}"
        );
        assert!(both.contains("cpuid -l"));
        assert!(both.contains("$janus_long\" = \"1\""));
        // Every `if` is closed and the amd64 entry comes before the i386 one, so long mode wins.
        assert!(both.find("/live-amd64/").unwrap() < both.find("/live-i386/").unwrap());
        let arm = grub_cfg(&spec, ad.as_ref(), &[(Arch::Arm64, arts())]);
        assert!(
            !arm.contains("cpuid"),
            "non-x86 media carry no x86-only commands"
        );
    }

    #[test]
    fn installed_mode_boots_from_labelled_root() {
        let mut spec = BuildSpec::new(
            "ubuntu",
            Output::Image {
                path: "x.img".into(),
                size_mib: 2048,
            },
            "w".into(),
        );
        spec.persistence = Persistence::Installed;
        let ad = adapters::get("ubuntu").unwrap();
        let cfg = grub_cfg(
            &spec,
            ad.as_ref(),
            &[(Arch::Amd64, arts()), (Arch::Arm64, arts())],
        );
        assert!(cfg.contains("root=LABEL=root-amd64"));
        assert!(cfg.contains("root=LABEL=root-arm64"));
        assert!(!cfg.contains("boot=live"));
    }

    #[test]
    fn embedded_config_is_robust() {
        let c = embedded_cfg("JANUS_LIVE");
        assert!(
            !c.contains("prefix"),
            "overriding prefix hides the built-in modules"
        );
        assert!(c.contains("--label JANUS_LIVE"));
        for m in ["ext2", "iso9660", "fat", "part_gpt"] {
            assert!(c.contains(&format!("insmod {m}")), "missing insmod {m}");
        }
        // A failed search must not fall through to configfile.
        let search = c.find("search").unwrap();
        let guard = c.find("-z \"$medium\"").unwrap();
        let cfg = c.find("configfile").unwrap();
        assert!(search < guard && guard < cfg);
    }

    #[test]
    fn single_arch_config_has_fallback() {
        let spec = BuildSpec::new(
            "ubuntu",
            Output::Iso {
                path: "x.iso".into(),
            },
            "w".into(),
        );
        let ad = adapters::get("ubuntu").unwrap();
        let cfg = grub_cfg(&spec, ad.as_ref(), &[(Arch::Arm64, arts())]);
        assert!(!cfg.contains("live-amd64"));
        assert!(cfg.contains("Unsupported CPU architecture"));
    }
}
