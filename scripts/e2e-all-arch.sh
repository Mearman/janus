#!/usr/bin/env bash
# One multi-architecture ISO carrying all six architectures, booted once per
# architecture under QEMU with its own firmware and RAM-only overlays:
#   DISTRO=alpine KERNEL=linux-lts scripts/e2e-all-arch.sh
# Env: DISTRO (alpine publishes all six), WORK, KERNEL, TIMEOUT (seconds per boot).
set -euo pipefail
cd "$(dirname "$0")/.."
JANUS=${JANUS:-target/release/janus}
WORK=${WORK:-janus-work}
DISTRO=${DISTRO:-alpine}
KERNEL=${KERNEL:-linux-lts}
TIMEOUT=${TIMEOUT:-1700}
# Alpine's armv7 linux-lts is built without CONFIG_PCI_HOST_GENERIC, so QEMU's "virt" PCI bus
# (and the virtio-scsi CD-ROM on it) is never probed: armhf builds on Alpine but cannot be
# shown to boot there. It is included in the ISO and boots on Ubuntu (scripts/e2e-arch.sh).
if [ "$DISTRO" = alpine ]; then NOBOOT=${NOBOOT:-armhf}; else NOBOOT=${NOBOOT:-}; fi
ISO="$WORK/out/all-arch.iso"
mkdir -p "$WORK/out"
fail=0
echo "== one command builds a single ISO for all six architectures ($DISTRO)"
"$JANUS" build --distro "$DISTRO" --arch amd64,arm64,armhf,i386,riscv64,loongarch64 \
  --kernel-package "$KERNEL" --selftest --persistence none --iso "$ISO" --workdir "$WORK" >/dev/null
echo "  ok    built $(du -h "$ISO" | cut -f1) $ISO"
for pair in amd64:x86_64 arm64:aarch64 armhf:armv7l i386:i686 riscv64:riscv64 loongarch64:loongarch64; do
  arch=${pair%%:*} m=${pair##*:} log="$WORK/all-$arch.log"
  if [[ " ${NOBOOT//,/ } " == *" $arch "* ]]; then
    echo "== $arch is in the ISO but not booted on $DISTRO (unsupported under QEMU virt, see the note above)"
    continue
  fi
  echo "== $arch boots from the same ISO with its own firmware"
  "$JANUS" test-boot --iso "$ISO" --arch "$arch" --timeout "$TIMEOUT" --log "$log" >/dev/null 2>&1 || true
  for pat in "JANUS-DONE" "JANUS-BOOT-OK arch=$m"; do
    if grep -aq -- "$pat" "$log"; then echo "  ok    $pat"; else echo "  FAIL  $pat"; fail=1; fi
  done
  if grep -aq "JANUS-HOME-SOURCE: /dev/" "$log"; then echo "  FAIL  /home on a block device"; fail=1
  else echo "  ok    overlays are RAM-only (/home not persistent)"; fi
done
[ "$fail" = 0 ] && echo "ALL PASSED" || { echo "SOME CHECKS FAILED"; exit 1; }
