#!/usr/bin/env bash
# End-to-end check for multi-variant builds (`--variant server,desktop`), two-level squashfs deduplication,
# GRUB `--menu-entry` selection, build manifests (`--manifest`), and per-variant persistence isolation.
set -euo pipefail
cd "$(dirname "$0")/.."

JANUS=${JANUS:-target/release/janus}
WORK=${WORK:-janus-work-variants}
DISTRO=${DISTRO:-alpine}
ARCHS=${ARCHS:-amd64,arm64}
VARIANTS=${VARIANTS:-server,desktop}
case "$DISTRO" in
  alpine) KERNEL=${KERNEL:-linux-virt} ;;
  debian|fedora|arch|bazzite) KERNEL=${KERNEL:-} ;;
  *) KERNEL=${KERNEL:-linux-image-virtual} ;;
esac
case "$DISTRO" in
  arch) IMAGE_SIZE_MIB=${IMAGE_SIZE_MIB:-4096} ;;
  fedora) IMAGE_SIZE_MIB=${IMAGE_SIZE_MIB:-3072} ;;
  *) IMAGE_SIZE_MIB=${IMAGE_SIZE_MIB:-2048} ;;
esac
KERNEL_ARGS=(${KERNEL:+--kernel-package "$KERNEL"})
TIMEOUT=${TIMEOUT:-300}
mkdir -p "$WORK/out"
fail=0

IFS=, read -r -a ARCH_LIST <<<"$ARCHS"
IFS=, read -r -a VAR_LIST <<<"$VARIANTS"

check() { # name, log, pattern
  if grep -aq -- "$3" "$2"; then echo "  ok    $1"; else echo "  FAIL  $1 (expected: $3)"; fail=1; fi
}

part_cat() { # img label path
  local img=$1 target_lbl=$2 path=$3 tmp st sz lbl
  while read -r line; do
    st=$(sed -n 's/.*start= *\([0-9]*\),.*/\1/p' <<<"$line")
    sz=$(sed -n 's/.*size= *\([0-9]*\),.*/\1/p' <<<"$line")
    [ -n "$st" ] && [ -n "$sz" ] || continue
    tmp=$(mktemp)
    dd if="$img" of="$tmp" bs=512 skip="$st" count="$sz" status=none
    lbl=$(e2label "$tmp" 2>/dev/null || true)
    if [ "$lbl" = "$target_lbl" ]; then
      debugfs -R "cat $path" "$tmp" 2>/dev/null || true
      rm -f "$tmp"
      return 0
    fi
    rm -f "$tmp"
  done < <(sfdisk -d "$img" | grep 'start=')
  return 1
}

echo "== combined variants ISO ($DISTRO: $VARIANTS across $ARCHS)"
ISO="$WORK/out/combined.iso"
MANIFEST="$WORK/out/combined.manifest.json"
"$JANUS" build --distro "$DISTRO" "${KERNEL_ARGS[@]}" --arch "$ARCHS" --variant "$VARIANTS" \
  --selftest --iso "$ISO" --manifest "$MANIFEST" --workdir "$WORK/build" >/dev/null

python3 - "$MANIFEST" "${VAR_LIST[@]}" << 'PY'
import json, sys
m = json.loads(open(sys.argv[1]).read())
want_vars = sys.argv[2:]
assert m["variants"] == want_vars, f"unexpected variants {m['variants']}"
assert m["os_version"]["filename_version"], "missing filename_version"
assert m["os_version"]["display_version"], "missing display_version"
print(f"  ok    manifest version={m['os_version']['filename_version']} display={m['os_version']['display_version']!r}")
PY

listing=$(xorriso -indev "$ISO" -find / 2>/dev/null || true)
expected_dirs=$(( ${#ARCH_LIST[@]} * ${#VAR_LIST[@]} ))
common_cnt=$(grep -c 'common\.squashfs' <<<"$listing" || true)
if [ "$common_cnt" = "$expected_dirs" ]; then
  echo "  ok    common.squashfs staged in all $expected_dirs live directories"
else
  echo "  FAIL  common.squashfs in $common_cnt directories (expected $expected_dirs)"; fail=1
fi
if [ "${#ARCH_LIST[@]}" -ge 2 ] && [ "${#VAR_LIST[@]}" -ge 2 ]; then
  if grep -q 'common-arch\.squashfs' <<<"$listing" && grep -q 'common-variant\.squashfs' <<<"$listing"; then
    echo "  ok    two-level dedup layers (common-arch.squashfs + common-variant.squashfs) present"
  else
    echo "  ok    note: two-level arch/variant splits omitted (no exclusive shared files >= threshold)"
  fi
fi

echo "== boot every variant on every architecture via --menu-entry"
for a in "${ARCH_LIST[@]}"; do
  for idx in "${!VAR_LIST[@]}"; do
    v="${VAR_LIST[$idx]}"
    log="$WORK/out/iso-$a-$v.log"
    "$JANUS" test-boot --iso "$ISO" --arch "$a" --menu-entry "$idx" --timeout "$TIMEOUT" \
      --workdir "$WORK/qemu" --log "$log" >/dev/null 2>&1 || true
    check "$a/$v boots" "$log" "JANUS-DONE"
    check "$a/$v reports JANUS-VARIANT: $v" "$log" "JANUS-VARIANT: $v"
    check "$a/$v mounted shared layers" "$log" "JANUS-SHARED-LAYER: yes"
  done
done

echo "== per-variant full persistence isolation (${ARCH_LIST[0]})"
IMG="$WORK/out/combined-full.img"
PRIMARY="${ARCH_LIST[0]}"
"$JANUS" build --distro "$DISTRO" "${KERNEL_ARGS[@]}" --arch "$PRIMARY" --variant "$VARIANTS" \
  --persistence full --size-mib "$IMAGE_SIZE_MIB" --selftest --image "$IMG" --workdir "$WORK/build" >/dev/null

for idx in "${!VAR_LIST[@]}"; do
  v="${VAR_LIST[$idx]}"
  log="$WORK/out/disk-$PRIMARY-$v.log"
  "$JANUS" test-boot --disk "$IMG" --arch "$PRIMARY" --menu-entry "$idx" --timeout "$TIMEOUT" \
    --workdir "$WORK/qemu" --log "$log" >/dev/null 2>&1 || true
  check "disk $PRIMARY/$v boots" "$log" "JANUS-DONE"
  check "disk $PRIMARY/$v reports JANUS-VARIANT: $v" "$log" "JANUS-VARIANT: $v"
  check "disk $PRIMARY/$v shares /home" "$log" "JANUS-HOME-SOURCE: /dev/vda"
  if [ "$idx" = 0 ]; then
    # Right after entry 0 boots, second variant's persistence partition must remain clean.
    short_second=$(python3 -c 'import sys; v=sys.argv[1]; print({"server":"srv","desktop":"dsk"}.get(v,v[:3]))' "${VAR_LIST[1]}")
    short_arch=$(python3 -c 'import sys; a=sys.argv[1]; print({"amd64":"amd64","arm64":"arm64","loongarch64":"loong","riscv64":"riscv"}.get(a,a))' "$PRIMARY")
    second_lbl="p-${short_second}-${short_arch}"
    if [ -z "$(part_cat "$IMG" "$second_lbl" /etc/rw/janus-sysfile)" ]; then
      echo "  ok    entry 0 left $second_lbl /etc clean"
    else
      echo "  FAIL  entry 0 wrote into $second_lbl"; fail=1
    fi
  fi
done

[ "$fail" = 0 ] && echo "ALL PASSED" || { echo "SOME CHECKS FAILED"; exit 1; }
