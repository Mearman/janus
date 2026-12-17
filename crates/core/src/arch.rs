//! Supported CPU architectures and every per-architecture fact the rest of
//! the tool needs. Adding an architecture means adding a variant and one
//! entry to [`INFO`]; nothing else in `core` matches on the variant.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Arch {
    Amd64,
    Arm64,
    Armhf,
    I386,
    Riscv64,
    Loongarch64,
}

/// How QEMU runs and finds firmware for an architecture.
pub struct QemuInfo {
    pub binary: &'static str,
    pub machine: &'static str,
    /// CPU model under emulation (`host` is used instead when KVM applies). arm64 uses a fixed core because Debian 12's 6.1 kernel hangs before its first message under `max`.
    pub cpu: &'static str,
    /// Attach the ISO through virtio-scsi (machines without an IDE controller).
    pub scsi_cdrom: bool,
    /// Virtio devices sit on virtio-mmio transports rather than PCI (a kernel without a
    /// generic PCI host driver, such as Alpine's armv7 one, only sees those).
    pub virtio_mmio: bool,
    /// Candidate firmware code images (pflash), first existing wins.
    pub code: &'static [&'static str],
    /// Candidate writable UEFI variable store templates.
    pub vars: &'static [&'static str],
    /// Package that provides the firmware on Debian/Ubuntu hosts.
    pub firmware_package: &'static str,
    /// Load the firmware with `-bios` (no pflash, no variable store) for
    /// machines that cannot attach pflash drives.
    pub firmware_as_bios: bool,
}

/// How to run foreign binaries of this architecture through qemu-user.
pub struct BinfmtInfo {
    pub name: &'static str,
    pub interpreter: &'static str,
    /// ELF class, data encoding and `e_machine` identify the architecture.
    pub elf_class: u8,
    pub e_machine: [u8; 2],
}

pub struct ArchInfo {
    pub arch: Arch,
    /// Canonical name, used on the command line and in messages.
    pub name: &'static str,
    /// Name used by Debian/Ubuntu (`dpkg --print-architecture`).
    pub deb: &'static str,
    /// Compact identifier used in qualified per-(variant, arch) ext4 volume labels (`<= 16` chars).
    pub short: &'static str,
    /// `uname -m` as reported by a running system.
    pub machine: &'static str,
    /// `std::env::consts::ARCH` when the host itself is this architecture.
    pub rust_arch: &'static str,
    /// Alpine architecture name.
    pub apk: &'static str,
    /// File UEFI firmware looks for on a removable-media ESP.
    pub efi_fallback: &'static str,
    /// GRUB platform directory (`grub-mkstandalone -O`).
    pub grub_platform: &'static str,
    /// Value of GRUB's `$grub_cpu` on this architecture.
    pub grub_cpu: &'static str,
    /// Debian package holding the GRUB modules for this platform.
    pub grub_package: &'static str,
    /// Whether GRUB's `serial` command works (x86 ports only).
    pub grub_serial: bool,
    /// Whether machines of this architecture can boot through legacy PC BIOS (x86 only), which needs GRUB's `i386-pc` modules.
    pub bios: bool,
    /// Kernel console that QEMU's default serial port appears as.
    pub serial_console: &'static str,
    /// Kernel metapackage on plain Debian.
    pub debian_kernel: &'static str,
    pub qemu: QemuInfo,
    pub binfmt: BinfmtInfo,
}

/// GRUB platform directory for legacy PC BIOS, shared by amd64 and i386.
pub const BIOS_GRUB_PLATFORM: &str = "i386-pc";

const OVMF: &[&str] = &[
    "/usr/share/OVMF/OVMF_CODE_4M.fd",
    "/usr/share/OVMF/OVMF_CODE.fd",
    "/usr/share/edk2/ovmf/OVMF_CODE.fd",
];
const OVMF_VARS: &[&str] = &[
    "/usr/share/OVMF/OVMF_VARS_4M.fd",
    "/usr/share/OVMF/OVMF_VARS.fd",
    "/usr/share/edk2/ovmf/OVMF_VARS.fd",
];

pub const INFO: [ArchInfo; 6] = [
    ArchInfo {
        arch: Arch::Amd64,
        name: "amd64",
        deb: "amd64",
        short: "amd64",
        machine: "x86_64",
        rust_arch: "x86_64",
        apk: "x86_64",
        efi_fallback: "BOOTX64.EFI",
        grub_platform: "x86_64-efi",
        grub_cpu: "x86_64",
        grub_package: "grub-efi-amd64-bin",
        grub_serial: true,
        bios: true,
        serial_console: "ttyS0",
        debian_kernel: "linux-image-amd64",
        qemu: QemuInfo {
            binary: "qemu-system-x86_64",
            machine: "q35",
            cpu: "max",
            scsi_cdrom: false,
            virtio_mmio: false,
            code: OVMF,
            vars: OVMF_VARS,
            firmware_package: "ovmf",
            firmware_as_bios: false,
        },
        binfmt: BinfmtInfo {
            name: "qemu-x86_64",
            interpreter: "/usr/bin/qemu-x86_64-static",
            elf_class: 2,
            e_machine: [0x3e, 0x00],
        },
    },
    ArchInfo {
        arch: Arch::Arm64,
        name: "arm64",
        deb: "arm64",
        short: "arm64",
        machine: "aarch64",
        rust_arch: "aarch64",
        apk: "aarch64",
        efi_fallback: "BOOTAA64.EFI",
        grub_platform: "arm64-efi",
        grub_cpu: "arm64",
        grub_package: "grub-efi-arm64-bin",
        grub_serial: false,
        bios: false,
        serial_console: "ttyAMA0",
        debian_kernel: "linux-image-arm64",
        qemu: QemuInfo {
            binary: "qemu-system-aarch64",
            machine: "virt",
            cpu: "cortex-a72",
            scsi_cdrom: true,
            virtio_mmio: false,
            code: &[
                "/usr/share/AAVMF/AAVMF_CODE.fd",
                "/usr/share/edk2/aarch64/QEMU_EFI-pflash.raw",
            ],
            vars: &[
                "/usr/share/AAVMF/AAVMF_VARS.fd",
                "/usr/share/edk2/aarch64/vars-template-pflash.raw",
            ],
            firmware_package: "qemu-efi-aarch64",
            firmware_as_bios: false,
        },
        binfmt: BinfmtInfo {
            name: "qemu-aarch64",
            interpreter: "/usr/bin/qemu-aarch64-static",
            elf_class: 2,
            e_machine: [0xb7, 0x00],
        },
    },
    ArchInfo {
        arch: Arch::Armhf,
        name: "armhf",
        deb: "armhf",
        short: "armhf",
        machine: "armv7l",
        rust_arch: "arm",
        apk: "armv7",
        efi_fallback: "BOOTARM.EFI",
        grub_platform: "arm-efi",
        grub_cpu: "arm",
        grub_package: "grub-efi-arm-bin",
        grub_serial: false,
        bios: false,
        serial_console: "ttyAMA0",
        debian_kernel: "linux-image-armmp",
        qemu: QemuInfo {
            binary: "qemu-system-arm",
            machine: "virt",
            cpu: "max",
            scsi_cdrom: true,
            virtio_mmio: true,
            code: &[
                "/usr/share/AAVMF/AAVMF32_CODE.fd",
                "/usr/share/edk2/arm/QEMU_EFI-pflash.raw",
            ],
            vars: &[
                "/usr/share/AAVMF/AAVMF32_VARS.fd",
                "/usr/share/edk2/arm/vars-template-pflash.raw",
            ],
            firmware_package: "qemu-efi-arm",
            firmware_as_bios: false,
        },
        binfmt: BinfmtInfo {
            name: "qemu-arm",
            interpreter: "/usr/bin/qemu-arm-static",
            elf_class: 1,
            e_machine: [0x28, 0x00],
        },
    },
    ArchInfo {
        arch: Arch::I386,
        name: "i386",
        deb: "i386",
        short: "i386",
        machine: "i686",
        rust_arch: "x86",
        apk: "x86",
        efi_fallback: "BOOTIA32.EFI",
        grub_platform: "i386-efi",
        grub_cpu: "i386",
        grub_package: "grub-efi-ia32-bin",
        grub_serial: true,
        bios: true,
        serial_console: "ttyS0",
        debian_kernel: "linux-image-686-pae",
        qemu: QemuInfo {
            binary: "qemu-system-i386",
            machine: "q35",
            cpu: "max",
            scsi_cdrom: false,
            virtio_mmio: false,
            code: &[
                "/usr/share/OVMF/OVMF32_CODE_4M.fd",
                "/usr/share/OVMF/OVMF32_CODE_4M.secboot.fd",
            ],
            vars: &["/usr/share/OVMF/OVMF32_VARS_4M.fd"],
            firmware_package: "ovmf-ia32",
            firmware_as_bios: false,
        },
        binfmt: BinfmtInfo {
            name: "qemu-i386",
            interpreter: "/usr/bin/qemu-i386-static",
            elf_class: 1,
            e_machine: [0x03, 0x00],
        },
    },
    ArchInfo {
        arch: Arch::Riscv64,
        name: "riscv64",
        deb: "riscv64",
        short: "rv64",
        machine: "riscv64",
        rust_arch: "riscv64",
        apk: "riscv64",
        efi_fallback: "BOOTRISCV64.EFI",
        grub_platform: "riscv64-efi",
        grub_cpu: "riscv64",
        grub_package: "grub-efi-riscv64-bin",
        grub_serial: false,
        bios: false,
        serial_console: "ttyS0",
        debian_kernel: "linux-image-riscv64",
        qemu: QemuInfo {
            binary: "qemu-system-riscv64",
            // ACPI makes edk2 withhold the device tree, which this kernel needs.
            machine: "virt,acpi=off",
            cpu: "rv64",
            scsi_cdrom: true,
            virtio_mmio: false,
            code: &[
                "/usr/share/qemu-efi-riscv64/RISCV_VIRT_CODE.fd",
                "/usr/share/edk2/riscv/RISCV_VIRT_CODE.fd",
            ],
            vars: &[
                "/usr/share/qemu-efi-riscv64/RISCV_VIRT_VARS.fd",
                "/usr/share/edk2/riscv/RISCV_VIRT_VARS.fd",
            ],
            firmware_package: "qemu-efi-riscv64",
            firmware_as_bios: false,
        },
        binfmt: BinfmtInfo {
            name: "qemu-riscv64",
            interpreter: "/usr/bin/qemu-riscv64-static",
            elf_class: 2,
            e_machine: [0xf3, 0x00],
        },
    },
    ArchInfo {
        arch: Arch::Loongarch64,
        name: "loongarch64",
        deb: "loong64",
        short: "la64",
        machine: "loongarch64",
        rust_arch: "loongarch64",
        apk: "loongarch64",
        efi_fallback: "BOOTLOONGARCH64.EFI",
        grub_platform: "loongarch64-efi",
        grub_cpu: "loongarch64",
        grub_package: "grub-efi-loong64-bin",
        grub_serial: false,
        bios: false,
        serial_console: "ttyS0",
        debian_kernel: "linux-image-loong64",
        qemu: QemuInfo {
            binary: "qemu-system-loongarch64",
            machine: "virt",
            cpu: "la464",
            scsi_cdrom: true,
            virtio_mmio: false,
            code: &[
                "/usr/share/qemu-efi-loongarch64/QEMU_EFI.fd",
                "/usr/share/edk2/loongarch64/QEMU_EFI-pflash.raw",
            ],
            vars: &[],
            firmware_package: "qemu-efi-loongarch64",
            firmware_as_bios: true,
        },
        binfmt: BinfmtInfo {
            name: "qemu-loongarch64",
            interpreter: "/usr/bin/qemu-loongarch64-static",
            elf_class: 2,
            e_machine: [0x02, 0x01],
        },
    },
];

impl BinfmtInfo {
    /// Paths the static interpreter may have, in order of preference: Debian's `qemu-user-static`
    /// names it `qemu-<arch>-static`, Ubuntu's `qemu-user` (26.04 onwards) `qemu-<arch>`.
    pub fn interpreter_candidates(&self) -> [&'static str; 2] {
        [
            self.interpreter,
            self.interpreter.trim_end_matches("-static"),
        ]
    }

    /// The `binfmt_misc` register string for `interpreter`, one of [`Self::interpreter_candidates`].
    pub fn register_string(&self, interpreter: &str) -> String {
        let mut magic = String::from(r"\x7fELF");
        magic.push_str(&format!(r"\x{:02x}\x01\x01", self.elf_class));
        magic.push_str(&r"\x00".repeat(9));
        magic.push_str(r"\x02\x00");
        magic.push_str(&format!(
            r"\x{:02x}\x{:02x}",
            self.e_machine[0], self.e_machine[1]
        ));
        let mask =
            r"\xff\xff\xff\xff\xff\xff\xff\x00\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff";
        format!(":{}:M::{magic}:{mask}:{interpreter}:F", self.name)
    }
}

impl Arch {
    /// Every architecture the tool knows.
    pub const ALL: [Arch; 6] = [
        Arch::Amd64,
        Arch::Arm64,
        Arch::Armhf,
        Arch::I386,
        Arch::Riscv64,
        Arch::Loongarch64,
    ];
    /// What a build targets when none is requested.
    pub const DEFAULT: [Arch; 2] = [Arch::Amd64, Arch::Arm64];

    pub fn info(self) -> &'static ArchInfo {
        INFO.iter()
            .find(|i| i.arch == self)
            .expect("every architecture has a table entry")
    }

    /// Canonical name.
    pub fn name(self) -> &'static str {
        self.info().name
    }

    /// Name used by Debian/Ubuntu (`dpkg --print-architecture`). Also used in
    /// directory and volume labels, so it stays short.
    pub fn deb(self) -> &'static str {
        self.info().deb
    }

    /// Compact identifier used in qualified per-(variant, arch) ext4 labels.
    pub fn short(self) -> &'static str {
        self.info().short
    }

    /// `uname -m` as a running system reports it.
    pub fn machine(self) -> &'static str {
        self.info().machine
    }

    /// Alpine architecture name.
    pub fn apk(self) -> &'static str {
        self.info().apk
    }

    /// The file UEFI firmware looks for on a removable-media ESP.
    pub fn efi_fallback_file(self) -> &'static str {
        self.info().efi_fallback
    }

    /// GRUB platform directory name (`grub-mkstandalone -O`).
    pub fn grub_platform(self) -> &'static str {
        self.info().grub_platform
    }

    /// Value of GRUB's `$grub_cpu` variable on this architecture.
    pub fn grub_cpu(self) -> &'static str {
        self.info().grub_cpu
    }

    /// Kernel console device that QEMU's default serial port appears as.
    pub fn serial_console(self) -> &'static str {
        self.info().serial_console
    }

    /// Directory (relative to the medium root) holding this architecture's live system.
    pub fn live_dir(self) -> String {
        format!("live-{}", self.deb())
    }
}

impl fmt::Display for Arch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Arch {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "amd64" | "x86_64" | "x64" | "x86-64" => Ok(Arch::Amd64),
            "arm64" | "aarch64" => Ok(Arch::Arm64),
            "armhf" | "arm" | "armv7" | "armv7l" => Ok(Arch::Armhf),
            "i386" | "i686" | "x86" | "ia32" => Ok(Arch::I386),
            "riscv64" | "riscv" | "rv64" => Ok(Arch::Riscv64),
            "loongarch64" | "loong64" | "loongarch" => Ok(Arch::Loongarch64),
            other => bail!(
                "unknown architecture '{other}' (expected one of: {})",
                Arch::ALL
                    .iter()
                    .map(|a| a.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_aliases() {
        assert_eq!("x86_64".parse::<Arch>().unwrap(), Arch::Amd64);
        assert_eq!("AARCH64".parse::<Arch>().unwrap(), Arch::Arm64);
        assert_eq!("riscv64".parse::<Arch>().unwrap(), Arch::Riscv64);
        assert_eq!("loong64".parse::<Arch>().unwrap(), Arch::Loongarch64);
        assert_eq!("armv7".parse::<Arch>().unwrap(), Arch::Armhf);
        assert_eq!("ia32".parse::<Arch>().unwrap(), Arch::I386);
        assert!("sparc".parse::<Arch>().is_err());
    }

    #[test]
    fn table_covers_every_architecture_once() {
        for a in Arch::ALL {
            assert_eq!(INFO.iter().filter(|i| i.arch == a).count(), 1, "{a}");
            assert_eq!(a.name().parse::<Arch>().unwrap(), a);
        }
    }

    #[test]
    fn per_architecture_names_are_unique() {
        let uniq = |f: fn(&ArchInfo) -> &'static str| {
            let mut v: Vec<_> = INFO.iter().map(f).collect();
            v.sort();
            v.dedup();
            v.len() == INFO.len()
        };
        assert!(uniq(|i| i.efi_fallback));
        assert!(uniq(|i| i.grub_platform));
        assert!(uniq(|i| i.grub_cpu));
        assert!(uniq(|i| i.deb));
        assert!(uniq(|i| i.short));
        assert!(uniq(|i| i.machine));
        assert!(uniq(|i| i.binfmt.name));
    }

    #[test]
    fn efi_loader_names_match_the_uefi_spec() {
        assert_eq!(Arch::Arm64.efi_fallback_file(), "BOOTAA64.EFI");
        assert_eq!(Arch::Armhf.efi_fallback_file(), "BOOTARM.EFI");
        assert_eq!(Arch::I386.efi_fallback_file(), "BOOTIA32.EFI");
        assert_eq!(Arch::Riscv64.efi_fallback_file(), "BOOTRISCV64.EFI");
        assert_eq!(Arch::Loongarch64.efi_fallback_file(), "BOOTLOONGARCH64.EFI");
    }

    #[test]
    fn volume_labels_fit_in_ext4() {
        for a in Arch::ALL {
            assert!(format!("persist-{}", a.deb()).len() <= 16, "{a}");
            assert!(format!("root-{}", a.deb()).len() <= 16, "{a}");
        }
    }

    #[test]
    fn interpreter_is_found_under_either_package_name() {
        let c = Arch::Arm64.info().binfmt.interpreter_candidates();
        assert_eq!(c, ["/usr/bin/qemu-aarch64-static", "/usr/bin/qemu-aarch64"]);
    }

    #[test]
    fn binfmt_string_matches_the_known_aarch64_entry() {
        let s = Arch::Arm64
            .info()
            .binfmt
            .register_string("/usr/bin/qemu-aarch64-static");
        assert_eq!(
            s,
            r":qemu-aarch64:M::\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\xb7\x00:\xff\xff\xff\xff\xff\xff\xff\x00\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff:/usr/bin/qemu-aarch64-static:F"
        );
    }
}
