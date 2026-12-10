#!/usr/bin/env bash
# Stand-in for `unzip [-q] [-o] ARCHIVE -d DIR`, the call flutter-action's setup.sh makes. Some Windows
# runner images ship Git Bash without unzip; zhidie-build.yml puts this on PATH as `unzip` then.
set -euo pipefail
archive=
dest=.
while [ $# -gt 0 ]; do
  case "$1" in
    -d) dest="$2"; shift 2 ;;
    -*) shift ;;
    *) archive="$1"; shift ;;
  esac
done
[ -n "$archive" ] || { echo "unzip stand-in: no archive given" >&2; exit 2; }
mkdir -p "$dest"
"$(cygpath -u "$SYSTEMROOT")/System32/tar.exe" -xf "$(cygpath -w "$archive")" -C "$(cygpath -w "$dest")"
