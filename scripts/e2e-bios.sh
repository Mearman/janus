#!/usr/bin/env bash
# End-to-end check of legacy BIOS boot (x86 only) next to UEFI: scripts/e2e-bios.sh Builds an amd64 ISO and raw image and an i386 ISO, then boots each under SeaBIOS and under UEFI, and boots the amd64 ISO written to a drive (its hybrid MBR) under BIOS. Needs root (chroot/mount), qemu-system-x86_64, OVMF and the build tools (run `janus doctor`).
set -euo pipefail
cd "$(dirname "$0")/.."
JANUS=${JANUS:-target/release/janus}
WORK=${WORK:-janus-work-bios}
DISTRO=${DISTRO:-alpine}
case "$DISTRO" in
  alpine) KERNEL=${KERNEL:-linux-virt}; KERNEL_I386=${KERNEL_I386:-linux-lts} ;;
  debian) KERNEL=${KERNEL:-}; KERNEL_I386=${KERNEL_I386:-} ;;
  *) KERNEL=${KERNEL:-linux-image-virtual}; KERNEL_I386=${KERNEL_I386:-$KERNEL} ;;
esac
TIMEOUT=${TIMEOUT:-300}
mkdir -p "$WORK"
fail=0

build() { # kernel args...
  local kernel=$1; shift
  "$JANUS" build --distro "$DISTRO" ${kernel:+--kernel-package "$kernel"} --selftest --workdir "$WORK/build" "$@" >/dev/null
}

boot() { # name arch firmware(bios|uefi) log boot-args...
  local name=$1 arch=$2 fw=$3 log=$WORK/$4.log; shift 4
  local flag=""; [ "$fw" = bios ] && flag=--bios
  local out
  if out=$("$JANUS" test-boot --distro "$DISTRO" --arch "$arch" $flag --timeout "$TIMEOUT" --log "$log" "$@" 2>&1); then
    echo "  ok    $name"
  elif [ "$fw" = uefi ] && grep -q "UEFI firmware for .* not found" <<<"$out"; then
    # Some distributions do not package this architecture's UEFI firmware; say so rather than pass or fail.
    echo "  skip  $name (no UEFI firmware on this host: $(grep -o 'install [^)]*' <<<"$out"))"
  else
    echo "  FAIL  $name (see $log)"; fail=1
  fi
}

echo "== amd64 ISO"
build "$KERNEL" --arch amd64 --iso "$WORK/amd64.iso"
boot "amd64 ISO boots under BIOS" amd64 bios amd64-iso-bios --iso "$WORK/amd64.iso"
boot "amd64 ISO boots under UEFI" amd64 uefi amd64-iso-uefi --iso "$WORK/amd64.iso"
boot "amd64 ISO written to a drive boots under BIOS" amd64 bios amd64-hybrid-bios --disk "$WORK/amd64.iso"

echo "== amd64 raw image"
build "$KERNEL" --arch amd64 --image "$WORK/amd64.img"
boot "amd64 image boots under BIOS" amd64 bios amd64-img-bios --disk "$WORK/amd64.img"
boot "amd64 image boots under UEFI" amd64 uefi amd64-img-uefi --disk "$WORK/amd64.img"

echo "== i386 ISO"
build "$KERNEL_I386" --arch i386 --iso "$WORK/i386.iso"
boot "i386 ISO boots under BIOS" i386 bios i386-iso-bios --iso "$WORK/i386.iso"
boot "i386 ISO boots under UEFI" i386 uefi i386-iso-uefi --iso "$WORK/i386.iso"

[ "$fail" = 0 ] && echo "ALL PASSED" || { echo "SOME CHECKS FAILED"; exit 1; }
