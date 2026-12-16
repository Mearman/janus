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

log() { echo "janus-init: $*" >/dev/console 2>&1; }
die() { log "FATAL: $*"; log "dropping to a shell"; exec /bin/sh </dev/console >/dev/console 2>&1; }

# @LIVE_INIT@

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

mkdir -p /newroot

# ---------------------------------------------------------------- installed
if [ -z "$MEDIA" ] && [ -n "$ROOT" ]; then
    case "$ROOT" in
        LABEL=*) rootdev=$(janus_retry 30 janus_find_by_label "${ROOT#LABEL=}") || die "root ${ROOT} not found" ;;
        *)       rootdev="$ROOT" ;;
    esac
    mount -t ext4 -o rw "$rootdev" /newroot || die "cannot mount $rootdev"
else
# --------------------------------------------------------------------- live
    [ -n "$MEDIA" ] || die "no janus.media= and no root= on the kernel command line"
    janus_mount_live "$MEDIA" "$PERSIST" /newroot "" yes
fi

mkdir -p /newroot/proc /newroot/sys /newroot/dev /newroot/run
mount --move /proc /newroot/proc
mount --move /sys /newroot/sys
mount --move /dev /newroot/dev
exec switch_root /newroot /sbin/init
