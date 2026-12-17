#!/usr/bin/env bash
# End-to-end check that files every architecture holds identically are stored once: scripts/e2e-shared.sh Builds a multi-architecture ISO, raw image and block device (a loop device), compares their sizes with the single-architecture builds, checks the shared squashfs is on the medium once, and boots every architecture from the multi-architecture medium (BIOS and UEFI for x86, UEFI for the rest). Needs root (chroot/mount), qemu for each architecture, UEFI firmware and the build tools (run `janus doctor`).
set -euo pipefail
cd "$(dirname "$0")/.."
JANUS=${JANUS:-target/release/janus}
WORK=${WORK:-janus-work-shared}
DISTRO=${DISTRO:-alpine}
ARCHS=${ARCHS:-amd64,arm64,i386}
case "$DISTRO" in
  alpine) KERNEL=${KERNEL:-linux-lts} ;;
  debian|fedora|arch|bazzite) KERNEL=${KERNEL:-} ;;
  *) KERNEL=${KERNEL:-linux-image-virtual} ;;
esac
TIMEOUT=${TIMEOUT:-300}
mkdir -p "$WORK"
fail=0
IFS=, read -r -a LIST <<<"$ARCHS"

build() { # args...
  "$JANUS" build --distro "$DISTRO" ${KERNEL:+--kernel-package "$KERNEL"} --selftest --workdir "$WORK/build" "$@" >/dev/null
}

bytes() { stat -c %s "$1" 2>/dev/null || stat -f %z "$1"; }
allocated() { du -k "$1" | cut -f1; }

boot() { # name arch firmware(bios|uefi) log boot-args...
  local name=$1 arch=$2 fw=$3 log=$WORK/$4.log; shift 4
  local flag=""; [ "$fw" = bios ] && flag=--bios
  local out
  if out=$("$JANUS" test-boot --arch "$arch" $flag --timeout "$TIMEOUT" --log "$log" "$@" 2>&1); then
    # Every medium booted here is the multi-architecture one, so the guest must hold the shared layer.
    if grep -aq "JANUS-SHARED-LAYER: yes" "$log"; then echo "  ok    $name (shared layer mounted)"
    else echo "  FAIL  $name (booted without the shared layer, see $log)"; fail=1; fi
  elif [ "$fw" = uefi ] && grep -q "UEFI firmware for .* not found" <<<"$out"; then
    echo "  skip  $name (no UEFI firmware on this host: $(grep -o 'install [^)]*' <<<"$out"))"
  else
    echo "  FAIL  $name (see $log)"; tail -n 6 <<<"$out" | sed 's/^/        /'; fail=1
  fi
}

x86() { [ "$1" = amd64 ] || [ "$1" = i386 ]; }

echo "== single-architecture ISOs (before)"
before=0
for a in "${LIST[@]}"; do
  build --arch "$a" --iso "$WORK/$a.iso"
  s=$(bytes "$WORK/$a.iso"); before=$((before + s)); echo "  $a $s bytes"
  rm -f "$WORK/$a.iso" # only its size is compared; keeping every one would exhaust a small host
done
echo "  total $before bytes"

echo "== multi-architecture ISO (after)"
build --arch "$ARCHS" --iso "$WORK/all.iso"
after=$(bytes "$WORK/all.iso"); echo "  $after bytes"
if [ "$after" -lt "$before" ]; then echo "  ok    smaller than the single-architecture ISOs together"
else echo "  FAIL  not smaller than the single-architecture ISOs together"; fail=1; fi
# One shared squashfs sits in each architecture's live directory, whatever that directory is called
# (Debian's name for loongarch64 is loong64). Read the whole listing first: `grep -q` closing the
# pipe early fails the pipeline under pipefail.
listing=$(xorriso -indev "$WORK/all.iso" -find / -name common.squashfs 2>/dev/null || true)
copies=$(grep -c common.squashfs <<<"$listing" || true)
if [ "$copies" = "${#LIST[@]}" ]; then
  echo "  ok    common.squashfs is in each of the ${#LIST[@]} live directories"
else
  echo "  FAIL  common.squashfs is in $copies live directories, expected ${#LIST[@]}"; fail=1
fi

echo "== multi-architecture ISO boots"
for a in "${LIST[@]}"; do
  if x86 "$a"; then boot "$a boots from the shared ISO under BIOS" "$a" bios "$a-shared-iso-bios" --iso "$WORK/all.iso"; fi
  boot "$a boots from the shared ISO under UEFI" "$a" uefi "$a-shared-iso-uefi" --iso "$WORK/all.iso"
done

echo "== raw images (before and after, allocated KiB)"
before_img=0
for a in "${LIST[@]}"; do
  build --arch "$a" --image "$WORK/$a.img" --size-mib 4096
  s=$(allocated "$WORK/$a.img"); before_img=$((before_img + s)); echo "  $a $s KiB"
  rm -f "$WORK/$a.img"
done
build --arch "$ARCHS" --image "$WORK/all.img" --size-mib 6144
after_img=$(allocated "$WORK/all.img"); echo "  together $before_img KiB, multi-architecture $after_img KiB"
if [ "$after_img" -lt "$before_img" ]; then echo "  ok    multi-architecture image is smaller than the single-architecture images together"
else echo "  FAIL  multi-architecture image is not smaller"; fail=1; fi
for a in "${LIST[@]}"; do
  if x86 "$a"; then boot "$a boots from the shared image under BIOS" "$a" bios "$a-shared-img-bios" --disk "$WORK/all.img"; fi
  boot "$a boots from the shared image under UEFI" "$a" uefi "$a-shared-img-uefi" --disk "$WORK/all.img"
done

echo "== block device"
# The device output writes the same medium through a loop device, so a drive holds the shared image once too.
file="$WORK/device.img"; rm -f "$file"; truncate -s 6144M "$file"
dev=$(losetup --find --show "$file")
trap 'losetup -d "$dev" 2>/dev/null || true' EXIT
build --arch "$ARCHS" --device "$dev" --yes-erase "$dev"
dev_kib=$(allocated "$file"); echo "  device backing file $dev_kib KiB allocated (single-architecture images together $before_img KiB)"
if [ "$dev_kib" -lt "$before_img" ]; then echo "  ok    the device holds less than the single-architecture images together"
else echo "  FAIL  the device is not smaller than the single-architecture images together"; fail=1; fi
for a in "${LIST[@]}"; do
  if x86 "$a"; then boot "$a boots from the shared device under BIOS" "$a" bios "$a-shared-dev-bios" --disk "$dev"; fi
  boot "$a boots from the shared device under UEFI" "$a" uefi "$a-shared-dev-uefi" --disk "$dev"
done
losetup -d "$dev"; trap - EXIT; rm -f "$file"

[ "$fail" = 0 ] && echo "ALL PASSED" || { echo "SOME CHECKS FAILED"; exit 1; }
