# Shared POSIX sh helpers for mounting a Janus live medium and persistence volumes.
#
# Callers must define `log()` and `die()`, and provide `mount`, `umount`, `mkdir`,
# `cp`, `tr`, `awk`, `findfs` (or `blkid`), and `sleep`.
#
# Written for POSIX sh / busybox ash: no bashisms.

# Run a command until it succeeds, for up to $1 seconds (devices appear late).
janus_retry() {
    _jr_t=$1
    shift
    while [ "$_jr_t" -gt 0 ]; do
        "$@" && return 0
        sleep 1
        _jr_t=$((_jr_t - 1))
    done
    "$@"
}

# Resolve a block device by filesystem LABEL.
janus_find_by_label() {
    _jfl_dev=$(findfs "LABEL=$1" 2>/dev/null) || _jfl_dev=$(blkid -L "$1" 2>/dev/null) || return 1
    [ -n "$_jfl_dev" ] && echo "$_jfl_dev"
}

# Probe every non-virtual block device (skipping whole disks that carry partitions)
# until one holds `$2/filesystem.squashfs`.
_janus_find_medium() {
    _jm_dir=$1
    _jm_mnt=$2
    for _sys in /sys/class/block/*; do
        _n="${_sys##*/}"
        case "$_n" in
            loop*|ram*|zram*) continue ;;
        esac
        _d="/dev/$_n"
        [ -b "$_d" ] || continue
        # A disk that has partitions is searched through them: mounting the whole
        # disk (valid for a hybrid ISO) would keep its partitions from mounting later.
        for _part in "$_sys"/"$_n"?*; do
            [ -e "$_part/partition" ] && continue 2
        done
        if mount -o ro "$_d" "$_jm_mnt" 2>/dev/null; then
            if [ -f "$_jm_mnt$_jm_dir/filesystem.squashfs" ]; then
                return 0
            fi
            umount "$_jm_mnt"
        fi
    done
    return 1
}

# Mount the live root filesystem and optional persistence volumes onto $3 ($NEWROOT).
#
# Arguments:
#   $1  media_dir    e.g. /live-amd64
#   $2  persist_csv  comma-separated volume labels (may be empty)
#   $3  newroot      mountpoint for the assembled rootfs
#   $4  work_base    directory holding ro/, ro-common/, rw/, medium/, pv/ (e.g. "" or /run/janus)
#   $5  move_medium  "yes" to move $work_base/medium to $newroot/run/janus/medium
janus_mount_live() {
    _jml_media=$1
    _jml_persist=$2
    _jml_newroot=$3
    _jml_base=$4
    _jml_move=$5

    mkdir -p "$_jml_base/ro" "$_jml_base/rw" "$_jml_base/medium" "$_jml_base/pv" "$_jml_newroot"

    janus_retry 30 _janus_find_medium "$_jml_media" "$_jml_base/medium" \
        || die "no device holds $_jml_media/filesystem.squashfs"
    mount -t squashfs -o ro,loop "$_jml_base/medium$_jml_media/filesystem.squashfs" "$_jml_base/ro" \
        || die "cannot mount squashfs"

    # Stack optional shared layers below filesystem.squashfs (leftmost lowerdir wins).
    _jml_lower="$_jml_base/ro"
    for _jml_layer in common-arch.squashfs common-variant.squashfs common.squashfs; do
        if [ -f "$_jml_base/medium$_jml_media/$_jml_layer" ]; then
            _jml_mp="$_jml_base/ro-${_jml_layer%.squashfs}"
            mkdir -p "$_jml_mp"
            mount -t squashfs -o ro,loop "$_jml_base/medium$_jml_media/$_jml_layer" "$_jml_mp" \
                || die "cannot mount $_jml_layer"
            _jml_lower="$_jml_lower:$_jml_mp"
        fi
    done

    mount -t tmpfs -o mode=0755 tmpfs "$_jml_base/rw"
    mkdir -p "$_jml_base/rw/upper" "$_jml_base/rw/work"
    mount -t overlay overlay \
        -o "lowerdir=$_jml_lower,upperdir=$_jml_base/rw/upper,workdir=$_jml_base/rw/work" \
        "$_jml_newroot" || die "cannot mount the overlay root"

    # Persistence volumes: same persistence.conf format as Debian's live-boot.
    #   /path          bind-mount <volume>/path over /path (seeded on first use)
    #   /path union    overlay <volume>/path/rw over /path
    for _jml_label in $(echo "$_jml_persist" | tr ',' ' '); do
        [ -n "$_jml_label" ] || continue
        _jml_dev=$(janus_retry 15 janus_find_by_label "$_jml_label") || {
            log "persistence volume '$_jml_label' not found; skipping"
            continue
        }
        _jml_pv="$_jml_base/pv/$_jml_label"
        mkdir -p "$_jml_pv"
        mount -o rw "$_jml_dev" "$_jml_pv" || {
            log "cannot mount $_jml_dev; skipping"
            continue
        }
        [ -f "$_jml_pv/persistence.conf" ] || {
            log "$_jml_label has no persistence.conf; skipping"
            continue
        }
        while read -r _jml_path _jml_opts; do
            case "$_jml_path" in
                ''|'#'*) continue ;;
            esac
            mkdir -p "$_jml_newroot$_jml_path"
            if [ "$_jml_opts" = "union" ]; then
                mkdir -p "$_jml_pv$_jml_path/rw" "$_jml_pv$_jml_path/work"
                mount -t overlay overlay \
                    -o "lowerdir=$_jml_newroot$_jml_path,upperdir=$_jml_pv$_jml_path/rw,workdir=$_jml_pv$_jml_path/work" \
                    "$_jml_newroot$_jml_path" || log "union mount of $_jml_path failed"
            else
                if [ ! -d "$_jml_pv$_jml_path" ]; then
                    mkdir -p "$_jml_pv$_jml_path"
                    cp -a "$_jml_newroot$_jml_path/." "$_jml_pv$_jml_path/" 2>/dev/null
                fi
                mount --bind "$_jml_pv$_jml_path" "$_jml_newroot$_jml_path" \
                    || log "bind mount of $_jml_path failed"
            fi
        done <"$_jml_pv/persistence.conf"
    done

    mkdir -p "$_jml_newroot/run"
    if [ "$_jml_move" = "yes" ]; then
        mkdir -p "$_jml_newroot/run/janus/medium" "$_jml_newroot/run/janus/pv"
        mount --move "$_jml_base/medium" "$_jml_newroot/run/janus/medium"
    fi
}
