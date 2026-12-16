#!/bin/sh
# Mount the Janus live squashfs + overlay + persistence volumes onto $NEWROOT.

type getarg >/dev/null 2>&1 || . /lib/dracut-lib.sh

janus_media=$(getarg janus.media=)
if [ -n "$janus_media" ] && ! ismounted "$NEWROOT"; then
    janus_persist=$(getarg janus.persist=)
    . /lib/janus/live-init.sh

    log() {
        if command -v info >/dev/null 2>&1; then
            info "janus: $*"
        else
            echo "janus: $*" >/dev/console 2>&1
        fi
    }
    die() {
        log "FATAL: $*"
        if command -v emergency_shell >/dev/null 2>&1; then
            emergency_shell -n janus "FATAL: $*"
        else
            exec /bin/sh </dev/console >/dev/console 2>&1
        fi
    }

    for _m in loop squashfs overlay ext4 vfat isofs sr_mod \
        nls_cp437 nls_ascii nls_iso8859-1 nls_utf8 \
        virtio_mmio virtio_blk virtio_scsi virtio_pci \
        ahci nvme usb_storage uas sd_mod xhci_pci ehci_pci; do
        modprobe "$_m" 2>/dev/null || true
    done

    janus_mount_live "$janus_media" "$janus_persist" "$NEWROOT" /run/janus no
fi
