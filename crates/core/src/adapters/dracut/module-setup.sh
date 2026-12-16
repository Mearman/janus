#!/bin/sh
# Dracut module 90janus: mount a Janus live medium and persistence volumes.

check() {
    return 0
}

depends() {
    echo base
    return 0
}

installkernel() {
    hostonly="" instmods \
        loop squashfs overlay ext4 vfat isofs sr_mod cdrom sd_mod scsi_mod \
        nls_cp437 nls_ascii nls_iso8859-1 nls_utf8 crc32c libcrc32c \
        virtio virtio_ring virtio_mmio virtio_blk virtio_scsi virtio_pci \
        ahci libahci ata_piix ata_generic nvme nvme_core \
        usb_storage uas xhci_pci xhci_hcd xhci_plat_hcd ehci_pci ehci_hcd \
        ohci_pci uhci_hcd mmc_block sdhci_pci \
        hid_generic usbhid atkbd i8042 unix
}

install() {
    inst_multiple -o findfs blkid mount umount cp mkdir tr awk rm modprobe
    inst_simple "$moddir/live-init.sh" /lib/janus/live-init.sh
    inst_hook cmdline 30 "$moddir/parse-janus.sh"
    inst_hook mount 90 "$moddir/mount-janus.sh"
}
