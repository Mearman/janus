#!/bin/sh
# janus-init: initramfs init for distributions without a live-boot equivalent.
#
# Kernel parameters:
#   janus.media=/live-<arch>   directory on the medium holding filesystem.squashfs and, when the
#                              architectures share files, common.squashfs (mounted below it)
#   janus.persist=a,b          labels of persistence volumes (persistence.conf format)
#   root=LABEL=x               installed mode: mount that filesystem as the root
#
# Written for busybox ash: no bashisms.

PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH
/bin/busybox --install -s /bin 2>/dev/null

mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t devtmpfs devtmpfs /dev
mkdir -p /run /ro /ro-common /rw /medium /pv /newroot

log() { echo "janus-init: $*" >/dev/console 2>&1; }
die() { log "FATAL: $*"; log "dropping to a shell"; exec /bin/sh </dev/console >/dev/console 2>&1; }

MEDIA=""; PERSIST=""; ROOT=""
for p in $(cat /proc/cmdline); do
    case "$p" in
        janus.media=*)   MEDIA="${p#janus.media=}" ;;
        janus.persist=*) PERSIST="${p#janus.persist=}" ;;
        root=*)          ROOT="${p#root=}" ;;
    esac
done

for m in loop squashfs overlay ext4 vfat isofs sr_mod virtio_mmio virtio_blk virtio_scsi virtio_pci \
         ahci nvme usb_storage uas sd_mod xhci_pci ehci_pci; do
    modprobe "$m" 2>/dev/null
done

# Run a command until it succeeds, for up to $1 seconds (devices appear late).
retry() {
    t=$1; shift
    while [ "$t" -gt 0 ]; do
        "$@" && return 0
        sleep 1
        t=$((t - 1))
    done
    "$@"
}

find_by_label() { dev=$(findfs "LABEL=$1" 2>/dev/null) && [ -n "$dev" ] && echo "$dev"; }

# ---------------------------------------------------------------- installed
if [ -z "$MEDIA" ] && [ -n "$ROOT" ]; then
    case "$ROOT" in
        LABEL=*) rootdev=$(retry 30 find_by_label "${ROOT#LABEL=}") || die "root ${ROOT} not found" ;;
        *)       rootdev="$ROOT" ;;
    esac
    mount -t ext4 -o rw "$rootdev" /newroot || die "cannot mount $rootdev"
else
# --------------------------------------------------------------------- live
    [ -n "$MEDIA" ] || die "no janus.media= and no root= on the kernel command line"
    find_medium() {
        for sys in /sys/class/block/*; do
            n="${sys##*/}"
            d="/dev/$n"
            [ -b "$d" ] || continue
            # A disk that has partitions is searched through them: mounting the whole
            # disk (valid for a hybrid ISO) would keep its partitions from mounting later.
            for part in "$sys"/"$n"?*; do [ -e "$part/partition" ] && continue 2; done
            if mount -o ro "$d" /medium 2>/dev/null; then
                if [ -f "/medium$MEDIA/filesystem.squashfs" ]; then
                    return 0
                fi
                umount /medium
            fi
        done
        return 1
    }
    retry 30 find_medium || die "no device holds $MEDIA/filesystem.squashfs"
    mount -t squashfs -o ro,loop "/medium$MEDIA/filesystem.squashfs" /ro || die "cannot mount squashfs"
    # What every architecture holds identically is stored once, as a second, lower layer.
    lower=/ro
    if [ -f "/medium$MEDIA/common.squashfs" ]; then
        mount -t squashfs -o ro,loop "/medium$MEDIA/common.squashfs" /ro-common || die "cannot mount the shared squashfs"
        lower=/ro:/ro-common
    fi
    mount -t tmpfs -o mode=0755 tmpfs /rw
    mkdir -p /rw/upper /rw/work
    mount -t overlay overlay -o "lowerdir=$lower,upperdir=/rw/upper,workdir=/rw/work" /newroot \
        || die "cannot mount the overlay root"

    # Persistence volumes: same persistence.conf format as Debian's live-boot.
    #   /path          bind-mount <volume>/path over /path (seeded on first use)
    #   /path union    overlay <volume>/path/rw over /path
    for label in $(echo "$PERSIST" | tr ',' ' '); do
        [ -n "$label" ] || continue
        dev=$(retry 15 find_by_label "$label") || { log "persistence volume '$label' not found; skipping"; continue; }
        pv="/pv/$label"
        mkdir -p "$pv"
        mount -o rw "$dev" "$pv" || { log "cannot mount $dev; skipping"; continue; }
        [ -f "$pv/persistence.conf" ] || { log "$label has no persistence.conf; skipping"; continue; }
        while read -r path opts; do
            case "$path" in ''|'#'*) continue ;; esac
            mkdir -p "/newroot$path"
            if [ "$opts" = "union" ]; then
                mkdir -p "$pv$path/rw" "$pv$path/work"
                mount -t overlay overlay \
                    -o "lowerdir=/newroot$path,upperdir=$pv$path/rw,workdir=$pv$path/work" \
                    "/newroot$path" || log "union mount of $path failed"
            else
                if [ ! -d "$pv$path" ]; then
                    mkdir -p "$pv$path"
                    cp -a "/newroot$path/." "$pv$path/" 2>/dev/null
                fi
                mount --bind "$pv$path" "/newroot$path" || log "bind mount of $path failed"
            fi
        done <"$pv/persistence.conf"
    done
    mkdir -p /newroot/run/janus/medium /newroot/run/janus/pv
    mount --move /medium /newroot/run/janus/medium
fi

mkdir -p /newroot/proc /newroot/sys /newroot/dev /newroot/run
mount --move /proc /newroot/proc
mount --move /sys /newroot/sys
mount --move /dev /newroot/dev
exec switch_root /newroot /sbin/init
