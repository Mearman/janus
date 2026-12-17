#!/usr/bin/env bash
# Output-type checks for one added architecture, paired with amd64:
#   scripts/e2e-arch-media.sh riscv64|armhf|i386|loongarch64
#   installed  writable root per architecture on a disk image
#   device     the same compose step written to a block device (a loop device)
#   hybrid     an ISO gains a data partition found by label
#   packages   packages.list applied per architecture, unavailable ones skipped
# Env: DISTRO, WORK, KERNEL, TIMEOUT. Needs root (loop devices, chroot).
set -euo pipefail
cd "$(dirname "$0")/.."
ARCH=${1:?usage: $0 <arch>}
JANUS=${JANUS:-target/release/janus}
WORK=${WORK:-janus-work}
DISTRO=${DISTRO:-ubuntu}
# Debian names its kernel package per architecture, so the adapter's own choice is used unless KERNEL is set.
case "$DISTRO" in
  alpine) KERNEL=${KERNEL:-linux-virt} ;;
  debian|fedora|arch|bazzite) KERNEL=${KERNEL:-} ;;
  *) KERNEL=${KERNEL:-linux-image-virtual} ;;
esac
KERNEL_ARGS=(${KERNEL:+--kernel-package "$KERNEL"})
TIMEOUT=${TIMEOUT:-1700}
SCEN=${2:-all}
mkdir -p "$WORK/out"
fail=0
case "$ARCH" in
  riscv64) M=riscv64; LABEL=riscv64 ;;
  armhf) M=armv7l; LABEL=armhf ;;
  i386) M=i686; LABEL=i386 ;;
  loongarch64) M=loongarch64; LABEL=loong64 ;;
  *) echo "unknown architecture $ARCH"; exit 2 ;;
esac
check() { if grep -aq -- "$3" "$2"; then echo "  ok    $1"; else echo "  FAIL  $1 (expected: $3)"; fail=1; fi; }
boot_disk() { "$JANUS" test-boot --arch "$1" --disk "$3" --timeout "$TIMEOUT" --log "$2" >/dev/null 2>&1 || true; }
part_cat() { # img n path
  local img=$1 n=$2 path=$3 line st sz tmp
  line=$(sfdisk -d "$img" | grep "^$img$n ")
  st=$(echo "$line" | sed 's/.*start= *\([0-9]*\),.*/\1/')
  sz=$(echo "$line" | sed 's/.*size= *\([0-9]*\),.*/\1/')
  tmp=$(mktemp); dd if="$img" of="$tmp" bs=512 skip="$st" count="$sz" status=none
  debugfs -R "cat $path" "$tmp" 2>/dev/null; rm -f "$tmp"
}
BUILD=("$JANUS" build --distro "$DISTRO" --arch "amd64,$ARCH" "${KERNEL_ARGS[@]}" --selftest --workdir "$WORK")

scenario_installed() {
  echo "== $ARCH: installed — a writable root per architecture on one disk image"
  local img="$WORK/out/$ARCH-installed.img"
  "${BUILD[@]}" --persistence installed --image "$img" --size-mib 5120 >/dev/null
  check "image has root-amd64 and root-$LABEL" <(sfdisk -d "$img") "root-$LABEL"
  boot_disk "$ARCH" "$WORK/$ARCH-inst.log" "$img"
  check "$ARCH boots from root-$LABEL" "$WORK/$ARCH-inst.log" "root=LABEL=root-$LABEL"
  check "$ARCH reports its own CPU" "$WORK/$ARCH-inst.log" "JANUS-BOOT-OK arch=$M"
  check "$ARCH /home is its own mount" "$WORK/$ARCH-inst.log" "JANUS-HOME-SOURCE: /dev/vda[0-9]* ext4"
  # amd64 root is partition 3, this architecture's is partition 4 (see layout).
  [ "$(part_cat "$img" 4 /etc/janus-sysfile)" = "sys-written-on-$M" ] \
    && echo "  ok    root-$LABEL holds $ARCH's change" || { echo "  FAIL  root-$LABEL content"; fail=1; }
  [ -z "$(part_cat "$img" 3 /etc/janus-sysfile)" ] \
    && echo "  ok    root-amd64 holds no change from $ARCH" || { echo "  FAIL  $ARCH leaked into root-amd64"; fail=1; }
}

scenario_device() {
  echo "== $ARCH: the same compose step written to a block device"
  local file="$WORK/out/$ARCH-device.img" dev
  rm -f "$file"; truncate -s 4G "$file"
  dev=$(losetup --find --show "$file")
  trap 'losetup -d "$dev" 2>/dev/null || true' RETURN
  # Without the typed confirmation nothing may be written.
  if "${BUILD[@]}" --persistence full --device "$dev" >/dev/null 2>&1; then
    echo "  FAIL  wrote to $dev without confirmation"; fail=1
  else echo "  ok    refused without confirmation"; fi
  "${BUILD[@]}" --persistence full --device "$dev" --yes-erase "$dev" >/dev/null
  partprobe "$dev" 2>/dev/null || true
  check "device carries a persist-$LABEL partition" <(sfdisk -d "$dev") "persist-$LABEL"
  losetup -d "$dev"; trap - RETURN
  boot_disk "$ARCH" "$WORK/$ARCH-dev.log" "$file"
  check "$ARCH boots from the written device" "$WORK/$ARCH-dev.log" "JANUS-BOOT-OK arch=$M"
  check "$ARCH /home is on the shared partition" "$WORK/$ARCH-dev.log" "JANUS-HOME-SOURCE: /dev/vda3"
}

scenario_hybrid() {
  echo "== $ARCH: hybrid ISO gains a data partition found by label"
  local iso="$WORK/out/$ARCH-hybrid.iso" img="$WORK/out/$ARCH-hybrid-usb.img"
  "${BUILD[@]}" --persistence data-only --iso "$iso" >/dev/null
  cp "$iso" "$img"
  # Leave room after the ISO whatever its size (an Alpine multi-arch ISO is about 2 GiB).
  local grow=$(( $(stat -c %s "$iso") / 1048576 + 1000 ))
  "$JANUS" persist-add --distro "$DISTRO" --target "$img" --persistence data-only \
    --grow-to-mib "$grow" --workdir "$WORK" >/dev/null
  check "partition labelled persistence was appended" <(sfdisk -d "$img") 'name="persistence"'
  boot_disk "$ARCH" "$WORK/$ARCH-hyb.log" "$img"
  check "$ARCH boots from the hybrid medium" "$WORK/$ARCH-hyb.log" "JANUS-BOOT-OK arch=$M"
  check "$ARCH finds the partition by label" "$WORK/$ARCH-hyb.log" "JANUS-HOME-SOURCE: /dev/vda4"
}

scenario_packages() {
  echo "== $ARCH: packages.list applied per architecture, unavailable ones skipped"
  local list="$WORK/$ARCH-packages.list" out="$WORK/$ARCH-packages.out"
  # htop exists everywhere; libc6-i386 only on amd64 (Debian family); the last never exists.
  printf 'htop\nlibc6-i386\nno-such-package-xyz\n' > "$list"
  "$JANUS" build --distro "$DISTRO" --arch "amd64,$ARCH" "${KERNEL_ARGS[@]}" --workdir "$WORK" \
    --packages-file "$list" --iso "$WORK/out/$ARCH-pkgs.iso" -v > "$out" 2>&1 || true
  check "no-such-package-xyz skipped on $ARCH" "$out" "no-such-package-xyz.*$ARCH\|$ARCH.*no-such-package-xyz"
  # A cached amd64 system was prepared with this same list (it is part of the cache key),
  # so its skip warning was shown when it was built and is not repeated.
  check "no-such-package-xyz skipped on amd64" "$out" "no-such-package-xyz.*amd64\|amd64.*no-such-package-xyz\|reusing cached amd64 system"
  if [ "$DISTRO" != alpine ]; then
    check "libc6-i386 skipped on $ARCH" "$out" "libc6-i386.*$ARCH\|$ARCH.*libc6-i386"
    local root; root=$(ls -d "$WORK"/rootfs/*-"$ARCH" | head -1)
    if [ "$DISTRO" = fedora ] || [ "$DISTRO" = bazzite ]; then
      if chroot "$root" rpm -q htop >/dev/null 2>&1; then echo "  ok    htop installed on $ARCH"
      else echo "  FAIL  htop missing on $ARCH"; fail=1; fi
    elif [ "$DISTRO" = arch ]; then
      if chroot "$root" pacman -Q htop >/dev/null 2>&1; then echo "  ok    htop installed on $ARCH"
      else echo "  FAIL  htop missing on $ARCH"; fail=1; fi
    elif chroot "$root" dpkg -s htop >/dev/null 2>&1; then echo "  ok    htop installed on $ARCH"
    else echo "  FAIL  htop missing on $ARCH"; fail=1; fi
  fi
}

case "$SCEN" in
  installed) scenario_installed ;;
  device) scenario_device ;;
  hybrid) scenario_hybrid ;;
  packages) scenario_packages ;;
  all) scenario_packages; scenario_hybrid; scenario_device; scenario_installed ;;
esac
[ "$fail" = 0 ] && echo "ALL PASSED" || { echo "SOME CHECKS FAILED"; exit 1; }
