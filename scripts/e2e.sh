#!/usr/bin/env bash
# End-to-end checks: build ISOs and boot them under QEMU on both architectures.
#   scripts/e2e.sh none|data|full|image|installed|hybrid|all
# Needs root (chroot/mount), qemu-system-*, OVMF/AAVMF, and the build tools
# (run `janus doctor`). Rootfs trees are cached under $WORK, so only the first
# run is slow.
set -euo pipefail
cd "$(dirname "$0")/.."
JANUS=${JANUS:-target/release/janus}
WORK=${WORK:-janus-work}
DISTRO=${DISTRO:-ubuntu}   # ubuntu | debian | alpine | fedora | arch | bazzite
# Debian, Fedora, Arch, and Bazzite use each adapter's own kernel package unless KERNEL is set.
case "$DISTRO" in
  alpine) KERNEL=${KERNEL:-linux-virt} ;;
  debian|fedora|arch|bazzite) KERNEL=${KERNEL:-} ;;
  *) KERNEL=${KERNEL:-linux-image-virtual} ;;
esac
case "$DISTRO" in
  bazzite)
    IMAGE_SIZE_MIB=${IMAGE_SIZE_MIB:-16384}
    INSTALLED_SIZE_MIB=${INSTALLED_SIZE_MIB:-20480}
    ;;
  arch)
    IMAGE_SIZE_MIB=${IMAGE_SIZE_MIB:-4096}
    INSTALLED_SIZE_MIB=${INSTALLED_SIZE_MIB:-6144}
    ;;
  fedora)
    IMAGE_SIZE_MIB=${IMAGE_SIZE_MIB:-3072}
    INSTALLED_SIZE_MIB=${INSTALLED_SIZE_MIB:-6144}
    ;;
  *)
    IMAGE_SIZE_MIB=${IMAGE_SIZE_MIB:-2048}
    INSTALLED_SIZE_MIB=${INSTALLED_SIZE_MIB:-5120}
    ;;
esac
KERNEL_ARGS=(${KERNEL:+--kernel-package "$KERNEL"})
VARIANT=${VARIANT:-}
VARIANT_ARGS=(${VARIANT:+--variant "$VARIANT"})
TIMEOUT=${TIMEOUT:-570}
mkdir -p "$WORK/out"
fail=0

check() { # name, log, pattern
  if grep -q -- "$3" "$2"; then echo "  ok    $1"; else echo "  FAIL  $1 (expected: $3)"; fail=1; fi
}

build() { # mode
  "$JANUS" build --distro "$DISTRO" "${KERNEL_ARGS[@]}" "${VARIANT_ARGS[@]}" --selftest --persistence "$1" \
    --iso "$WORK/out/$1.iso" --workdir "$WORK" "${@:2}" >/dev/null
}

boot_disk() { # arch log disk
  "$JANUS" test-boot --arch "$1" --disk "$3" --timeout "$TIMEOUT" --log "$2" >/dev/null 2>&1 || true
}

boot() { # mode arch log [disks...]
  local mode=$1 arch=$2 log=$3 d; shift 3
  local args=()
  for d in "$@"; do args+=(--disk "$d"); done
  "$JANUS" test-boot --iso "$WORK/out/$mode.iso" --arch "$arch" "${args[@]}" \
    --timeout "$TIMEOUT" --log "$log" >/dev/null 2>&1 || true
}

scenario_none() {
  echo "== no persistence: RAM-only overlay"
  build none
  for a in amd64 arm64; do
    boot none $a "$WORK/none-$a.log"
    check "$a boots" "$WORK/none-$a.log" "JANUS-DONE"
  done
  check "amd64 is x86_64" "$WORK/none-amd64.log" "JANUS-BOOT-OK arch=x86_64"
  check "arm64 is aarch64" "$WORK/none-arm64.log" "JANUS-BOOT-OK arch=aarch64"
  # No persistent device: /home must not come from a block device.
  if grep -q "JANUS-HOME-SOURCE: /dev/" "$WORK/none-amd64.log"; then
    echo "  FAIL  /home unexpectedly on a block device"; fail=1
  else echo "  ok    /home is not persistent"; fi
}

scenario_data() {
  echo "== data-only persistence: /home shared across architectures"
  build data-only
  cp "$WORK/out/data-only.iso" "$WORK/out/data.iso"
  local d="$WORK/persist-data"; rm -rf "$d"
  "$JANUS" persist --distro "$DISTRO" --persistence data-only --out-dir "$d" >/dev/null
  boot data amd64 "$WORK/data-amd64.log" "$d/persistence.img"
  check "amd64 wrote its marker" "$WORK/data-amd64.log" "JANUS-HOME-FILE: written-on-x86_64"
  boot data arm64 "$WORK/data-arm64.log" "$d/persistence.img"
  check "arm64 booted" "$WORK/data-arm64.log" "JANUS-BOOT-OK arch=aarch64"
  check "arm64 sees file written on amd64" "$WORK/data-arm64.log" "JANUS-HOME-FILE: written-on-x86_64"
}

scenario_full() {
  echo "== full persistence: shared /home + per-architecture system overlay"
  build full
  local d="$WORK/persist-full"; rm -rf "$d"
  "$JANUS" persist --distro "$DISTRO" --persistence full --out-dir "$d" >/dev/null
  boot full amd64 "$WORK/full-amd64.log" "$d/persistence.img" "$d/persist-amd64.img"
  check "amd64 boots" "$WORK/full-amd64.log" "JANUS-BOOT-OK arch=x86_64"
  check "amd64 /etc is an overlay" "$WORK/full-amd64.log" "JANUS-ETC-FS: overlay"
  boot full arm64 "$WORK/full-arm64.log" "$d/persistence.img" "$d/persist-arm64.img"
  check "arm64 boots" "$WORK/full-arm64.log" "JANUS-BOOT-OK arch=aarch64"
  check "arm64 shares /home with amd64" "$WORK/full-arm64.log" "JANUS-HOME-FILE: written-on-x86_64"
  check "arm64 has its own system overlay" "$WORK/full-arm64.log" "JANUS-SYS-FILE: sys-written-on-aarch64"
  # The amd64 system file must live only on the amd64 volume.
  if debugfs -R "cat /etc/rw/janus-sysfile" "$d/persist-amd64.img" 2>/dev/null | grep -q sys-written-on-x86_64; then
    echo "  ok    amd64 system change persisted on its own volume"
  else echo "  FAIL  amd64 system change missing from persist-amd64"; fail=1; fi
  if debugfs -R "cat /etc/rw/janus-sysfile" "$d/persistence.img" 2>/dev/null | grep -q sys-written; then
    echo "  FAIL  system change leaked into the shared volume"; fail=1
  else echo "  ok    shared volume holds no system changes"; fi
}

# Print the content of PATH inside partition N of disk image IMG.
part_cat() { # img n path
  local img=$1 n=$2 path=$3 line st sz tmp
  line=$(sfdisk -d "$img" | grep "^$img$n ")
  st=$(echo "$line" | sed 's/.*start= *\([0-9]*\),.*/\1/')
  sz=$(echo "$line" | sed 's/.*size= *\([0-9]*\),.*/\1/')
  tmp=$(mktemp); dd if="$img" of="$tmp" bs=512 skip="$st" count="$sz" status=none
  debugfs -R "cat $path" "$tmp" 2>/dev/null; rm -f "$tmp"
}

scenario_image() {
  echo "== disk image, full persistence: one GPT disk boots both architectures"
  local img="$WORK/out/full.img"
  "$JANUS" build --distro "$DISTRO" "${KERNEL_ARGS[@]}" "${VARIANT_ARGS[@]}" --selftest --persistence full \
    --image "$img" --size-mib "$IMAGE_SIZE_MIB" --workdir "$WORK" >/dev/null
  check "image has 5 partitions" <(sfdisk -d "$img") 'full.img5'
  boot_disk amd64 "$WORK/img-amd64.log" "$img"
  check "amd64 boots from the disk" "$WORK/img-amd64.log" "JANUS-BOOT-OK arch=x86_64"
  check "amd64 /home is on partition 3" "$WORK/img-amd64.log" "JANUS-HOME-SOURCE: /dev/vda3"
  boot_disk arm64 "$WORK/img-arm64.log" "$img"
  check "arm64 boots from the same disk" "$WORK/img-arm64.log" "JANUS-BOOT-OK arch=aarch64"
  check "arm64 sees amd64's /home file" "$WORK/img-arm64.log" "JANUS-HOME-FILE: written-on-x86_64"
  check "arm64 has its own system overlay" "$WORK/img-arm64.log" "JANUS-SYS-FILE: sys-written-on-aarch64"
  [ "$(part_cat "$img" 4 /etc/rw/janus-sysfile)" = sys-written-on-x86_64 ] \
    && echo "  ok    persist-amd64 holds only amd64's change" \
    || { echo "  FAIL  persist-amd64 content"; fail=1; }
  [ "$(part_cat "$img" 5 /etc/rw/janus-sysfile)" = sys-written-on-aarch64 ] \
    && echo "  ok    persist-arm64 holds only arm64's change" \
    || { echo "  FAIL  persist-arm64 content"; fail=1; }
  [ -z "$(part_cat "$img" 3 /etc/rw/janus-sysfile)" ] \
    && echo "  ok    shared volume holds no system changes" \
    || { echo "  FAIL  system change leaked into the shared volume"; fail=1; }
}

scenario_installed() {
  echo "== installed: a writable root per architecture + shared /home"
  local img="$WORK/out/installed.img"
  "$JANUS" build --distro "$DISTRO" "${KERNEL_ARGS[@]}" "${VARIANT_ARGS[@]}" --selftest --persistence installed \
    --image "$img" --size-mib "$INSTALLED_SIZE_MIB" --workdir "$WORK" >/dev/null
  boot_disk amd64 "$WORK/inst-amd64.log" "$img"
  check "amd64 boots from root-amd64" "$WORK/inst-amd64.log" "root=LABEL=root-amd64"
  check "amd64 /home is its own mount" "$WORK/inst-amd64.log" "JANUS-HOME-SOURCE: /dev/vda[0-9]* ext4"
  boot_disk arm64 "$WORK/inst-arm64.log" "$img"
  check "arm64 boots from root-arm64" "$WORK/inst-arm64.log" "root=LABEL=root-arm64"
  check "arm64 sees amd64's /home file" "$WORK/inst-arm64.log" "JANUS-HOME-FILE: written-on-x86_64"
  [ "$(part_cat "$img" 3 /etc/janus-sysfile)" = sys-written-on-x86_64 ] \
    && echo "  ok    root-amd64 holds amd64's change" || { echo "  FAIL  root-amd64 content"; fail=1; }
  [ "$(part_cat "$img" 4 /etc/janus-sysfile)" = sys-written-on-aarch64 ] \
    && echo "  ok    root-arm64 holds arm64's change" || { echo "  FAIL  root-arm64 content"; fail=1; }
}

scenario_hybrid() {
  echo "== hybrid ISO written to a drive gains a data partition found by label"
  build data-only
  local img="$WORK/out/hybrid-usb.img"
  cp "$WORK/out/data-only.iso" "$img"
  local grow=$(( $(stat -c %s "$img") / 1048576 + 600 ))
  [ "$grow" -lt 1200 ] && grow=1200
  "$JANUS" persist-add --distro "$DISTRO" --target "$img" --persistence data-only --grow-to-mib "$grow" --workdir "$WORK" >/dev/null
  check "partition labelled persistence was appended" <(sfdisk -d "$img") 'name="persistence"'
  boot_disk amd64 "$WORK/hyb-amd64.log" "$img"
  check "amd64 finds it by label" "$WORK/hyb-amd64.log" "JANUS-HOME-SOURCE: /dev/vda4"
  boot_disk arm64 "$WORK/hyb-arm64.log" "$img"
  check "arm64 shares the same /home" "$WORK/hyb-arm64.log" "JANUS-HOME-FILE: written-on-x86_64"
}

case "${1:-all}" in
  none) scenario_none ;;
  data) scenario_data ;;
  full) scenario_full ;;
  image) scenario_image ;;
  installed) scenario_installed ;;
  hybrid) scenario_hybrid ;;
  all) scenario_none; scenario_data; scenario_full; scenario_image; scenario_installed; scenario_hybrid ;;
  *) echo "usage: $0 none|data|full|image|installed|hybrid|all"; exit 2 ;;
esac
[ "$fail" = 0 ] && echo "ALL PASSED" || { echo "SOME CHECKS FAILED"; exit 1; }
