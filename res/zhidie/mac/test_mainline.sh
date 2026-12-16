#!/usr/bin/env bash
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
WORK=$(mktemp -d "$ROOT/.mainline-test.XXXXXX")
cleanup() {
    case "$WORK" in
        "$ROOT"/.mainline-test.*) rm -rf -- "$WORK" ;;
        *) printf 'Unsafe test cleanup path: %s\n' "$WORK" >&2; exit 1 ;;
    esac
}
trap cleanup EXIT
fail() { printf 'FAIL: %s\n' "$*" >&2; exit 1; }

# macOS's bash 3.2 reads "$name" plus a Chinese character as one longer, unbound name: write ${name}.
if LC_ALL=C grep -nE '\$[A-Za-z_][A-Za-z_0-9]*[^[:print:][:space:]]' "$ROOT"/res/zhidie/mac/*.sh; then
    fail 'put braces around the variable: ${name}'
fi

ZB_MAINLINE_REPO="$WORK/mainline.git"
source "$ROOT/res/zhidie/mac/build_local.sh"
export GIT_AUTHOR_NAME=Test GIT_AUTHOR_EMAIL=test@example.invalid
export GIT_COMMITTER_NAME="$GIT_AUTHOR_NAME" GIT_COMMITTER_EMAIL="$GIT_AUTHOR_EMAIL"
git init -q --bare "$ZB_MAINLINE_REPO"
repo() { git -C "$ZB_MAINLINE_REPO" "$@"; }
tree=$(repo mktree </dev/null)
base=$(repo commit-tree "$tree" -m base)
tip=$(repo commit-tree "$tree" -m release -p "$base")
other=$(repo commit-tree "$tree" -m host -p "$base")
merged=$(repo commit-tree "$tree" -m merged -p "$other" -p "$tip")
repo update-ref refs/heads/zhidie "$tip"
repo update-ref refs/heads/candidate "$merged"
git clone -q --bare "$ZB_MAINLINE_REPO" "$WORK/srcrepo.git"

candidate() {
    SRC="$WORK/$1"
    git init -q "$SRC"
    git -C "$SRC" remote add origin "$WORK/srcrepo.git"
    git -C "$SRC" fetch -q --depth "$3" origin "$2"
    git -C "$SRC" update-ref HEAD "$2"
}
refused() {
    if (require_mainline) >"$WORK/output" 2>&1; then fail "$1 was accepted"; fi
    local part
    for part in 先合并主线 "$(git -C "$SRC" rev-parse HEAD)" ${2:-}; do
        grep -qF "$part" "$WORK/output" || fail "$1 missing $part"
    done
}

candidate contained "$merged" 256
origin=$(git -C "$SRC" remote get-url origin)
require_mainline
[ "$(git -C "$SRC" remote get-url origin)" = "$origin" ] || fail "origin changed"
[ "$(git -C "$SRC" rev-parse HEAD)" = "$merged" ] || fail "HEAD changed"
# An earlier successful fetch must never authorize an offline build.
ZB_MAINLINE_REPO="$WORK/unreachable.git" refused unreachable
candidate diverged "$other" 256
refused diverged "$tip"
candidate shallow "$merged" 1
refused shallow "$tip"
printf 'PASS: contained, diverged, shallow, unreachable\n'
