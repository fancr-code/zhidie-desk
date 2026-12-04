#!/bin/sh
# sg1: forced command for the platform's upload key (user zhidie-dl). Usage from the support server:
#   ssh -i /etc/zhidie/sg1-dl-upload.key zhidie-dl@43.160.221.131 put ZhidieHost-<build>.exe < file
# Accepts only ZhidieHost-*.exe, never replaces an existing file, and publishes the file under its
# name only once it is complete, so a download can never see a partial upload.
set -euf
umask 022
DIR=/srv/zhidie-dl
TMPDIR=/srv/zhidie-dl-tmp
MAX=$((400 * 1024 * 1024))

set -- ${SSH_ORIGINAL_COMMAND:-}
if [ "$#" -ne 2 ] || [ "$1" != put ]; then
    echo "usage: put ZhidieHost-<build>.exe < file" >&2
    exit 2
fi
name=$2
if ! printf '%s\n' "$name" | grep -qxE 'ZhidieHost-[A-Za-z0-9._-]{1,64}\.exe'; then
    echo "bad name: $name" >&2
    exit 2
fi
if [ -e "$DIR/$name" ]; then
    echo "exists: $name" >&2
    exit 3
fi
tmp=$(mktemp "$TMPDIR/upload.XXXXXX")
trap 'rm -f "$tmp"' EXIT
head -c $((MAX + 1)) > "$tmp"
size=$(stat -c %s "$tmp")
if [ "$size" -eq 0 ] || [ "$size" -gt "$MAX" ]; then
    echo "bad size: $size" >&2
    exit 4
fi
chmod 644 "$tmp"
if ! ln "$tmp" "$DIR/$name" 2>/dev/null; then
    echo "exists: $name" >&2
    exit 3
fi
echo "ok $name $size $(sha256sum "$DIR/$name" | cut -d ' ' -f 1)"
