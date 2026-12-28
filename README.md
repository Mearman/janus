# janus

Build one bootable medium that boots machines of **several CPU architectures**
natively (UEFI), as an ISO, a raw disk image, or written straight to a drive,
with optional persistence that is shared across architectures.

| architecture | `--arch` | EFI loader | verified under QEMU on |
|---|---|---|---|
| x86-64 | `amd64` | `BOOTX64.EFI` | Ubuntu, Alpine, Fedora, Arch Linux, Bazzite |
| ARM64 | `arm64` | `BOOTAA64.EFI` | Ubuntu, Alpine, Fedora, Arch Linux |
| 32-bit ARM | `armhf` | `BOOTARM.EFI` | Ubuntu |
| 32-bit x86 | `i386` | `BOOTIA32.EFI` | Alpine |
| RISC-V 64 | `riscv64` | `BOOTRISCV64.EFI` | Ubuntu |
| LoongArch64 | `loongarch64` | `BOOTLOONGARCH64.EFI` | Alpine |

Media boot under UEFI on every architecture. The two x86 architectures (`amd64` and `i386`) also boot under legacy BIOS from the same ISO, raw image or drive: GRUB picks the 64-bit system when the CPU has long mode and the 32-bit one otherwise. arm64, armhf, riscv64 and loongarch64 have no BIOS firmware, so they are UEFI only. Any subset can share one medium (`--arch amd64,riscv64`). Which distro
publishes which architecture differs: Ubuntu has no i386 or loongarch64 system,
Debian bookworm has no riscv64, Alpine's loongarch64 kernel is `linux-lts`,
Fedora and Arch Linux publish `amd64` and `arm64` only (Arch Linux ARM `arm64` uses `gzip` squashfs compression because `linux-aarch64` omits `zstd`), and Bazzite publishes `amd64` only. The two-architecture suite (`scripts/e2e.sh all`, amd64 and arm64) passes on Debian bookworm, Ubuntu, Alpine, Fedora 45, and Arch Linux (with `scripts/e2e-shared.sh` also passing on Fedora and Arch Linux for `amd64,arm64` under UEFI and `amd64` BIOS); Bazzite passes `amd64` UEFI/BIOS ISO boots and `data-only`/`full` persistence disk checks; arm64 on Debian bookworm is booted under a Cortex-A72 model because its 6.1 kernel hangs under QEMU's `max` model.
A build for an architecture the chosen distro does not publish fails before any
work starts.

### Shared files

A medium holding several architectures or variants stores each shared file once, not once per system. Across two levels, Janus extracts:

1. `common.squashfs` — files identical across every `(variant, arch)` root on the medium (firmware blobs, icons, documentation), stored once by hard link (`xorriso` records one extent and ext4 one inode).
2. `common-arch.squashfs` / `common-variant.squashfs` — files shared per architecture across variants or per variant across architectures.

At boot the live system stacks these shared layers beneath `filesystem.squashfs`. Identical kernels and initramfs images are likewise hard-linked by SHA-256 checksum, files under 16 KiB and `boot/` metadata stay per system, and single-target builds skip shared layers. The global shared image holds a marker file, and a self-test build (`--selftest`) prints `JANUS-SHARED-LAYER: yes` or `no` (plus `JANUS-SHARED-LAYERS: ...`) on the console, while `JANUS-VARIANT: <id>` and `JANUS-OS-VERSION: <name>` identify the booted variant and release. `scripts/e2e-shared.sh` verifies multi-architecture sharing and `scripts/e2e-variants.sh` verifies multi-variant stacking, `--menu-entry` selection, and per-variant persistence isolation.

```
janus build --iso out.iso                                      # RAM-only live system (default variant)
janus build --variant server,desktop --iso combined.iso        # multi-variant + multi-arch ISO
janus build --variant desktop --manifest out.manifest.json --iso dsk.iso
janus build --image disk.img --persistence full                # shared /home + per-system overlays
janus build --device /dev/sdX --yes-erase /dev/sdX --persistence installed
janus persist-add --target usb.img --persistence data-only       # add a data partition to a written ISO
janus build --iso out.iso --arch amd64,riscv64                 # choose architectures
janus test-boot --iso combined.iso --arch amd64 --menu-entry 1 # boot second GRUB menu entry under QEMU
janus doctor [--distro <id>]                                   # check host tools (all or one distribution)
```

### Variants

Every distribution supports `--variant` (repeatable or comma-separated) to build separate single-variant media or combined multi-variant media with a unified GRUB menu and shared `/home` + per-`(variant, arch)` overlay persistence (`p-<var>-<arch>`):

| distribution | default variant | available variants | notes |
|---|---|---|---|
| `ubuntu`, `debian`, `fedora`, `arch`, `alpine` | `server` | `server`, `desktop` | `desktop` installs Xorg + XFCE + LightDM autologin (`NetworkManager` wired DHCP) |
| `bazzite` | `kde` | `kde`, `gnome`, `deck`, `deck-gnome` | maps directly to `ghcr.io/ublue-os/bazzite*` OCI flavors (`amd64` only) |

## Install

Each release on the [releases page](https://github.com/Mearman/janus/releases) carries archives, installers and prebuilt ISOs for every platform it supports.

| platform | install |
|---|---|
| Linux, macOS | `curl -fsSL https://github.com/Mearman/janus/releases/latest/download/install.sh \| sh` |
| Windows | `irm https://github.com/Mearman/janus/releases/latest/download/install.ps1 \| iex` |
| Homebrew | `brew tap Mearman/janus https://github.com/Mearman/janus && brew trust Mearman/janus && brew install janus` (current Homebrew refuses a formula from a tap it has not been told to trust) |
| Scoop | `scoop bucket add janus https://github.com/Mearman/janus && scoop install janus` |
| Debian, Ubuntu | the `.deb` on the release page |
| Fedora, RHEL | the `.rpm` on the release page |
| macOS | the `.pkg` on the release page |
| Windows | the `.msi` on the release page |
| Rust | `cargo install janusboot` (installs the `janus` binary) |

Building media needs a Linux host with root and the tools `janus doctor` lists. On macOS and Windows the tool installs and runs, but `janus build` stops at its first check and names the missing tools.

The release page provides organized direct download links to all versioned archives, installers, checksums, and 15 unofficial prebuilt multi-architecture live ISOs built by Janus (not affiliated with or endorsed by the upstream projects), named `janus-<janus-version>-<distro>-<os-version>-<variant>.iso` with OS release metadata verified from each built medium (using the UTC build date `YYYY.MM.DD` for rolling Arch Linux) and checksums in `SHA256SUMS`. Each of `alpine`, `arch`, `debian`, `fedora`, and `ubuntu` ships separate `server`, separate `desktop`, and combined `server-desktop` multi-architecture ISOs, every asset staying under GitHub's 2 GiB per-asset limit via two-level squashfs deduplication and SHA-256 boot-blob hardlinking (`ubuntu` uses `linux-image-virtual` for headroom). Bazzite (`--distro bazzite --variant kde|gnome|deck|deck-gnome`, `~4.5 GiB` on `amd64`) exceeds GitHub's 2 GiB limit and is built locally via `janus build`. `install.sh`, `install.ps1`, and `SHA256SUMS` keep stable unversioned entrypoints.

Releases are cut automatically from conventional commits on main (`feat` bumps the minor version, `fix` and `perf` the patch, `!` or a `BREAKING CHANGE:` footer a breaking change). [sendforth](https://github.com/ExaDev/sendforth) makes them with the settings in `sendforth.config.toml`, and rewrites the tap (`Formula/janus.rb`) and the bucket (`bucket/janus.json`) in this repository.

## Use as a library

The `janusboot-core` crate is the library the command-line tool and the GUI are built on; it is imported as `janus_core`:

```rust
use janus_core::{Arch, BuildSpec, Output};

let mut spec = BuildSpec::new("alpine", Output::Iso { path: "janus.iso".into() }, "janus-work".into());
spec.archs = vec![Arch::Amd64, Arch::Arm64];
spec.variants = vec!["server".into(), "desktop".into()];
spec.validate()?;
```

`janus_core::build::build(&runner, &reporter, &spec)` runs the build and reports progress as `janus_core::event::Event` values. The other published crates are `janusboot` (the `janus` binary), `janusboot-helper` and `janusboot-gui`.

## Layout

| crate | role |
|---|---|
| `core` | adapter trait, OS metadata, layouts, ISO/disk/hybrid targets, QEMU harness, helper protocol |
| `cli` | `janus` command |
| `helper` | `janus-helper`, the only component that runs as root (via `pkexec`, see `packaging/`) |
| `gui` | GPUI front end; runs as the normal user and talks to the helper |

Every per-architecture fact (loader name, GRUB platform and package, serial
console, QEMU machine and firmware, qemu-user interpreter, distro-specific
names) lives in one table in `crates/core/src/arch.rs`. Adding an architecture
means adding a variant and a table entry, plus any name mappings in the
adapters; the compose, layout and target code does not change.

Distributions are adapters (`ubuntu`, `debian`, `alpine`, `fedora`, `arch`, `bazzite`). An adapter fetches a
root filesystem per `(variant, arch)`, configures it, installs packages and produces
a kernel + initramfs. Everything else is shared.

## Persistence modes

* **none** – RAM overlay, resets on reboot.
* **data-only** – a labelled `persistence` volume keeps `/home`, shared by every architecture and variant.
* **full** – shared `/home` plus a `persist-<arch>` (or `p-<var>-<arch>` for multi-variant media) overlay for `/etc /usr /var /opt`.
* **installed** – a writable root partition per system (`root-<arch>` or `r-<var>-<arch>`) and a shared `/home` (disk outputs only).

## Host requirements for non-native architectures

Building another architecture uses qemu-user (`qemu-user-static`, or `qemu-user` on Ubuntu 26.04, which registers the binfmt handlers itself; otherwise the tool
registers the handler itself). Booting one under QEMU needs its UEFI
firmware (`janus doctor` lists what is found):

| architecture | firmware | notes |
|---|---|---|
| amd64 | `ovmf` | |
| arm64 | `qemu-efi-aarch64` | |
| armhf | `qemu-efi-arm` | not in Ubuntu 26.04's archive; Debian's `qemu-efi-arm` is architecture-independent and installs there with `dpkg -i` |
| i386 | `ovmf-ia32` | the plain image is used; the Secure Boot one faults without SMM. Not in Ubuntu 26.04's archive: Debian's `ovmf-ia32` is architecture-independent and installs there with `dpkg -i`. |
| riscv64 | `qemu-efi-riscv64` | machine runs with `acpi=off` so the firmware passes a device tree |
| loongarch64 | `qemu-efi-loongarch64` (`/usr/share/qemu-efi-loongarch64/QEMU_EFI.fd`) | Debian builds this edk2 image from source; the package is architecture-independent, so on Ubuntu 26.04 it installs with `dpkg -i` from deb.debian.org's `pool/main/e/edk2/`. QEMU loads it with `-bios`. The `scripts/e2e-arch.sh loongarch64` checks (boot, data-only and full persistence) pass with it. Not yet booted on real hardware. |

Also needed: `qemu-system-misc` (loongarch64, and riscv64 on distributions that have not split it out), `qemu-system-riscv` (riscv64 on Ubuntu 26.04 and other releases that package it separately), `qemu-system-arm`, `qemu-system-x86`.

## Testing

CI (`.github/workflows/ci.yml`) runs on every pull request and push to main: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` on Linux. The `check-os` job repeats clippy and the tests on macOS (Apple silicon and Intel) and Windows (x86_64 and arm64), builds the release binary and checks that it starts and that `janus doctor` and `janus build` refuse cleanly, since building media needs Linux. It does not run the QEMU end-to-end scripts below, which need root, firmware and fleet hosts, so those are run by hand.

`cargo test` runs unit tests, including headless GPUI tests covering all six
distributions (including Fedora, Arch, and Bazzite architecture and variant gating), OS metadata parsing, and release script tests via `python3 -m unittest discover -s scripts/release` checking manifest-driven release notes, OS version slugs, and asset verification. `scripts/e2e.sh`
builds media and boots them under QEMU on amd64 and arm64
(`DISTRO=ubuntu|debian|alpine|fedora|arch [VARIANT=desktop] scripts/e2e.sh all`, plus Bazzite `amd64` UEFI/BIOS and `data-only`/`full` persistence disk boots; needs root and the tools `janus doctor` lists).
`scripts/e2e-variants.sh` builds combined `server,desktop` multi-architecture media, checks two-level deduplication and OS metadata manifests, boots every variant via `--menu-entry`, and verifies per-variant `full` persistence isolation.
`scripts/e2e-arch.sh <arch>` checks one added architecture alongside amd64:
RAM-only boot, a `/home` file written on amd64 appearing on it, and its
per-architecture overlay staying on its own volume
(`DISTRO=alpine KERNEL=linux-lts scripts/e2e-arch.sh loongarch64`).
`scripts/e2e-arch-media.sh <arch> [packages|hybrid|device|installed|all]` checks the
output types for an added architecture: `packages.list` skipping unavailable
packages, a hybrid ISO gaining a data partition, a loop block device (refused
without `--yes-erase`) and an installed image with a root per architecture.
All four have passed for riscv64 and armhf on Ubuntu (armhf also after the virtio-mmio change, on an Ubuntu 26.04 host building the noble suite) and for i386 and loongarch64 on Alpine
(`DISTRO=alpine KERNEL=linux-lts`); the other distro and architecture pairings have not been run.
`scripts/e2e-bios.sh` boots an amd64 ISO and raw image and an i386 ISO under SeaBIOS and under UEFI, and boots the ISO written to a drive through its hybrid MBR (`janus test-boot --bios`).

`scripts/e2e-shared.sh` builds a multi-architecture ISO, raw image and block device (a loop device), checks each is smaller than the single-architecture media together, and boots every architecture from them under UEFI, and under BIOS where the architecture has it (`ARCHS=a,b,c DISTRO=alpine|debian|fedora|arch`). CI runs it on pull requests labelled `e2e-bios`, for every architecture each of Alpine, Debian, Ubuntu, Fedora and Arch Linux publishes.
`scripts/e2e-4kn.sh` writes amd64 media to a 4096-byte-sector loop device and boots it with 4096-byte guest blocks.
`scripts/e2e-all-arch.sh` builds one ISO with all six architectures from a single command and boots
each architecture from it with its own firmware (`DISTRO=alpine KERNEL=linux-lts`; Alpine publishes all six). All six boot from one ISO.
armhf's QEMU devices sit on virtio-mmio (Alpine's armv7 kernel has no generic PCI host driver); armhf passes
`scripts/e2e-arch.sh` on both Ubuntu and Alpine.
Building `janus-gui` needs the X11/Wayland development libraries (on Debian and Ubuntu: `libxkbcommon-dev
libxkbcommon-x11-dev libxcb1-dev libwayland-dev libfontconfig-dev`). It was rendered under Xvfb with the
llvmpipe software Vulkan driver and checked by eye: as a normal user it shows the distribution (`ubuntu`, `debian`,
`alpine`, `fedora`, `arch`, `bazzite`), selectable OS variants, the six architectures, output type and persistence; as root it refuses and disables Build.
A GUI test that drives a real build through `janus-helper` runs on request:
`JANUS_REAL_HELPER=... JANUS_REAL_WORKDIR=... cargo test -p janusboot-gui -- --ignored real_helper`.

## Not covered

Secure Boot, disk encryption, non-UEFI boards, non-Linux systems, building on
macOS/Windows. Booting on real hardware has not been tested; verification is
QEMU with UEFI firmware.

### Writing to a block device from the GUI

Checked against `/dev/zram0` (4 GiB, 4096-byte sectors): the GUI refuses mounted drives, requires the exact path typed before the erase button enables, and the helper then partitions the device and writes the image (the GUI showed "Done: /dev/zram0" and the table was correct). This found a bug (partition tables counted 512-byte sectors; they are now sized in MiB). The write completes and the GPT is correct. A medium written to a 4096-byte-sector loop device boots under QEMU when the guest is given 4096-byte blocks (`janus test-boot --sector-size 4096`, `scripts/e2e-4kn.sh`); the earlier squashfs read failure does not occur then, and the guest sees `4096-byte logical blocks`. (Presented with 512-byte blocks the firmware finds no bootable device.) It has not been tried on a physical 4Kn drive. Appending partitions to a hybrid ISO on a 4096-byte-sector drive follows the drive's sector size but has not been booted.
