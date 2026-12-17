#!/usr/bin/env bash
# A medium written to a block device with 4096-byte sectors (a loop device) boots when the guest
# is given 4096-byte blocks: scripts/e2e-4kn.sh
# Env: DISTRO, KERNEL, WORK, TIMEOUT, JANUS. Needs root (loop devices, chroot) and amd64 firmware.
set -euo pipefail
cd "$(dirname "$0")/.."
JANUS=${JANUS:-target/release/janus}
WORK=${WORK:-janus-work}
DISTRO=${DISTRO:-alpine}
# Debian names its kernel package per architecture, so the adapter's own choice is used unless KERNEL is set.
case "$DISTRO" in
  alpine) KERNEL=${KERNEL:-linux-virt} ;;
  debian|fedora|arch|bazzite) KERNEL=${KERNEL:-} ;;
  *) KERNEL=${KERNEL:-linux-image-virtual} ;;
esac
KERNEL_ARGS=(${KERNEL:+--kernel-package "$KERNEL"})
TIMEOUT=${TIMEOUT:-600}
mkdir -p "$WORK/out"
file="$WORK/out/4kn.img"
rm -f "$file"; truncate -s 3G "$file"
dev=$(losetup --sector-size 4096 --find --show "$file")
trap 'losetup -d "$dev" 2>/dev/null || true' EXIT
[ "$(blockdev --getss "$dev")" = 4096 ] || { echo "  FAIL  $dev does not have 4096-byte sectors"; exit 1; }
"$JANUS" build --distro "$DISTRO" --arch amd64 "${KERNEL_ARGS[@]}" --selftest --workdir "$WORK" \
  --persistence data-only --device "$dev" --yes-erase "$dev" >/dev/null
sfdisk -d "$dev" | grep -q "sector-size: 4096" || { echo "  FAIL  table is not in 4096-byte sectors"; exit 1; }
"$JANUS" test-boot --arch amd64 --disk "$dev" --sector-size 4096 --timeout "$TIMEOUT" --log "$WORK/4kn-boot.log" >/dev/null 2>&1 || true
if grep -aq "JANUS-BOOT-OK arch=x86_64" "$WORK/4kn-boot.log"; then echo "  ok    boots from a 4096-byte-sector device"; else echo "  FAIL  no boot marker in $WORK/4kn-boot.log"; exit 1; fi
