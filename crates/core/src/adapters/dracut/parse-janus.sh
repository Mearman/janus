#!/bin/sh
# Recognize janus.media= on the kernel command line so dracut hands root mounting
# to 90janus/mount-janus.sh; installed mode (root=LABEL=...) leaves this unused.

type getarg >/dev/null 2>&1 || . /lib/dracut-lib.sh

janus_media=$(getarg janus.media=)
if [ -n "$janus_media" ]; then
    root="janus:$janus_media"
    rootok=1
fi
