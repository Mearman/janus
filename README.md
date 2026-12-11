# march

Build one bootable medium that boots **x86-64 and ARM64** machines natively
(UEFI), as an ISO, a raw disk image, or written straight to a drive, with
optional persistence that is shared across architectures.

```
march build --iso out.iso                          # RAM-only live system
march build --image disk.img --persistence full    # shared /home + per-arch overlays
march build --device /dev/sdX --yes-erase /dev/sdX --persistence installed
march persist-add --target usb.img --persistence data-only   # add a data partition to a written ISO
march test-boot --iso out.iso --arch arm64         # boot under QEMU (OVMF / AAVMF)
march doctor                                       # check host tools
```

## Layout

| crate | role |
|---|---|
| `core` | adapter trait, layouts, ISO/disk/hybrid targets, QEMU harness, helper protocol |
| `cli` | `march` command |
| `helper` | `march-helper`, the only component that runs as root (via `pkexec`, see `packaging/`) |
| `gui` | GPUI front end; runs as the normal user and talks to the helper |

Distributions are adapters (`ubuntu`, `debian`, `alpine`). An adapter fetches a
root filesystem per architecture, configures it, installs packages and produces
a kernel + initramfs. Everything else is shared.

## Persistence modes

* **none** – RAM overlay, resets on reboot.
* **data-only** – a labelled `persistence` volume keeps `/home`, shared by every architecture.
* **full** – shared `/home` plus a `persist-<arch>` overlay for `/etc /usr /var /opt`.
* **installed** – a writable root partition per architecture and a shared `/home` (disk outputs only).

## Testing

`cargo test` runs unit tests, including headless GPUI tests. `scripts/e2e.sh`
builds media and boots them under QEMU on both architectures
(`DISTRO=ubuntu|alpine scripts/e2e.sh all`; needs root and the tools `march doctor` lists).

## Not covered

Secure Boot, disk encryption, non-UEFI boards, non-Linux systems, building on
macOS/Windows. Booting on real hardware has not been tested; verification is
QEMU with UEFI firmware.
