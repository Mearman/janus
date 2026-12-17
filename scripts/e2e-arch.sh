#!/usr/bin/env bash
# Checks for one additional architecture, paired with amd64:
#   scripts/e2e-arch.sh riscv64|armhf|i386|loongarch64
# Boots the architecture on its own (RAM-only), shares /home with amd64 through
# a data-only persistence volume, and checks that a full-persistence system
# overlay stays on the architecture's own volume.
# Env: DISTRO (ubuntu|debian|alpine|fedora|arch|bazzite), WORK, KERNEL, TIMEOUT (seconds per boot).
set -euo pipefail
cd "$(dirname "$0")/.."
ARCH=${1:?usage: $0 <arch>}
JANUS=${JANUS:-target/release/janus}
WORK=${WORK:-janus-work}
DISTRO=${DISTRO:-ubuntu}
# Debian, Fedora, Arch, and Bazzite name their kernel packages per architecture/family, so each adapter's own choice is used unless KERNEL is set.
case "$DISTRO" in
  alpine) KERNEL=${KERNEL:-linux-virt} ;;
  debian|fedora|arch|bazzite) KERNEL=${KERNEL:-} ;;
  *) KERNEL=${KERNEL:-linux-image-virtual} ;;
esac
KERNEL_ARGS=(${KERNEL:+--kernel-package "$KERNEL"})
TIMEOUT=${TIMEOUT:-1700}
mkdir -p "$WORK/out"
fail=0

case "$ARCH" in
  riscv64) M=riscv64; LABEL=riscv64 ;;
  armhf) M=armv7l; LABEL=armhf ;;
  i386) M=i686; LABEL=i386 ;;
  loongarch64) M=loongarch64; LABEL=loong64 ;;
  *) echo "unknown architecture $ARCH"; exit 2 ;;
esac

check() { # name, log, pattern
  if grep -aq -- "$3" "$2"; then echo "  ok    $1"; else echo "  FAIL  $1 (expected: $3)"; fail=1; fi
}
boot() { # iso arch log [disks...]
  local iso=$1 arch=$2 log=$3 d; shift 3
  local args=()
  for d in "$@"; do args+=(--disk "$d"); done
  "$JANUS" test-boot --iso "$iso" --arch "$arch" "${args[@]}" --timeout "$TIMEOUT" --log "$log" >/dev/null 2>&1 || true
}
build() { # mode iso
  "$JANUS" build --distro "$DISTRO" --arch "amd64,$ARCH" "${KERNEL_ARGS[@]}" --selftest \
    --persistence "$1" --iso "$2" --workdir "$WORK" >/dev/null
}

echo "== $ARCH on $DISTRO: boots alone with RAM-only overlays"
build none "$WORK/out/$ARCH-none.iso"
boot "$WORK/out/$ARCH-none.iso" "$ARCH" "$WORK/$ARCH-none.log"
check "$ARCH reaches the self-test marker" "$WORK/$ARCH-none.log" "JANUS-DONE"
check "$ARCH reports its own CPU" "$WORK/$ARCH-none.log" "JANUS-BOOT-OK arch=$M"
if grep -aq "JANUS-HOME-SOURCE: /dev/" "$WORK/$ARCH-none.log"; then
  echo "  FAIL  /home unexpectedly on a block device"; fail=1
else echo "  ok    /home is not persistent"; fi

echo "== $ARCH: /home shared with amd64 (data-only)"
build data-only "$WORK/out/$ARCH-data.iso"
d="$WORK/persist-$ARCH-data"; rm -rf "$d"
"$JANUS" persist --distro "$DISTRO" --arch "amd64,$ARCH" --persistence data-only --out-dir "$d" >/dev/null
boot "$WORK/out/$ARCH-data.iso" amd64 "$WORK/$ARCH-data-amd64.log" "$d/persistence.img"
check "amd64 wrote its marker" "$WORK/$ARCH-data-amd64.log" "JANUS-HOME-FILE: written-on-x86_64"
boot "$WORK/out/$ARCH-data.iso" "$ARCH" "$WORK/$ARCH-data.log" "$d/persistence.img"
check "$ARCH sees the file written on amd64" "$WORK/$ARCH-data.log" "JANUS-HOME-FILE: written-on-x86_64"

echo "== $ARCH: per-architecture system overlay (full)"
build full "$WORK/out/$ARCH-full.iso"
d="$WORK/persist-$ARCH-full"; rm -rf "$d"
"$JANUS" persist --distro "$DISTRO" --arch "amd64,$ARCH" --persistence full --out-dir "$d" >/dev/null
boot "$WORK/out/$ARCH-full.iso" "$ARCH" "$WORK/$ARCH-full.log" "$d/persistence.img" "$d/persist-$LABEL.img"
check "$ARCH boots with the overlay" "$WORK/$ARCH-full.log" "JANUS-BOOT-OK arch=$M"
check "$ARCH /etc is an overlay" "$WORK/$ARCH-full.log" "JANUS-ETC-FS: overlay"
if debugfs -R "cat /etc/rw/janus-sysfile" "$d/persist-$LABEL.img" 2>/dev/null | grep -q "sys-written-on-$M"; then
  echo "  ok    $ARCH system change persisted on persist-$LABEL"
else echo "  FAIL  $ARCH system change missing from persist-$LABEL"; fail=1; fi
if debugfs -R "cat /etc/rw/janus-sysfile" "$d/persistence.img" 2>/dev/null | grep -q sys-written; then
  echo "  FAIL  system change leaked into the shared volume"; fail=1
else echo "  ok    shared volume holds no system changes"; fi

[ "$fail" = 0 ] && echo "ALL PASSED" || { echo "SOME CHECKS FAILED"; exit 1; }
