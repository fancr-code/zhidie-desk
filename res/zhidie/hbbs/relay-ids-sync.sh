#!/bin/sh
# r1: pull the RustDesk IDs our relay may serve from the platform (over WireGuard) for hbbs.
# Keeps the last good list when the platform is unreachable or answers with an empty list.
set -u
OUT=/etc/zhidie/cloudpc-ids.txt
TOKEN_FILE=/etc/zhidie/relay-ids.token
URL=http://10.66.0.1:21120/zhidie/relay-ids
TMP=$(mktemp "$OUT.XXXXXX") || exit 1
trap 'rm -f "$TMP"' EXIT

if ! curl -fsS --max-time 10 -H "Authorization: Bearer $(cat "$TOKEN_FILE")" "$URL" -o "$TMP"; then
    echo "fetch failed, keeping previous list" >&2
    exit 0
fi
if grep -qvE '^[[:space:]]*([A-Za-z0-9_-]{1,64})?[[:space:]]*$' "$TMP"; then
    echo "unexpected content, keeping previous list" >&2
    exit 0
fi
new=$(grep -cE '[A-Za-z0-9]' "$TMP")
old=$(grep -cE '[A-Za-z0-9]' "$OUT" 2>/dev/null || echo 0)
if [ "$new" -eq 0 ] && [ "$old" -gt 0 ]; then
    echo "empty list, keeping previous $old ids" >&2
    exit 0
fi
if ! cmp -s "$TMP" "$OUT"; then
    chmod 644 "$TMP" && mv -f "$TMP" "$OUT" && echo "updated: $new ids"
fi
