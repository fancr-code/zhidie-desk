#!/bin/sh
# sg1 and hk2: daily cleanup of the installer download folder. Per product (the name before the
# first '-', e.g. ZhidieHost, ZhidieDesk) it keeps the KEEP newest files and anything younger than
# DAYS days, so a machine still updating, or one pointed back at an older build, can always download.
# DRY_RUN=1 only prints what it would delete.
set -eu
DIR=${1:-/srv/zhidie-dl}
KEEP=${KEEP:-5}
DAYS=${DAYS:-30}
cd "$DIR"

for product in $(ls -1 | grep -- - | cut -d - -f 1 | sort -u); do
    ls -1t -- "$product"-* | tail -n +$((KEEP + 1)) | while IFS= read -r f; do
        [ -f "$f" ] || continue
        [ -n "$(find "./$f" -maxdepth 0 -mtime +"$DAYS")" ] || continue
        if [ "${DRY_RUN:-0}" = 1 ]; then
            echo "would remove $f"
        else
            rm -f -- "./$f" && echo "removed $f"
        fi
    done
done

# Leftovers of uploads cut off mid-transfer (sg1's zhidie-dl-put).
if [ -d "$DIR-tmp" ] && [ "${DRY_RUN:-0}" != 1 ]; then
    find "$DIR-tmp" -maxdepth 1 -type f -mtime +1 -delete
fi
