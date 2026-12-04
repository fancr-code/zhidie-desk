#!/usr/bin/env bash
set -euo pipefail
# Git Bash otherwise copies a link's target, which would not exercise refusal.
export MSYS="${MSYS:+$MSYS }winsymlinks:nativestrict"
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
WORK=$(mktemp -d "$ROOT/.hostmon-test.XXXXXX")
cleanup() {
    case "$WORK" in
        "$ROOT"/.hostmon-test.*) rm -rf -- "$WORK" ;;
        *) printf 'Unsafe test cleanup path: %s\n' "$WORK" >&2; exit 1 ;;
    esac
}
trap cleanup EXIT
fail() { printf 'FAIL: %s\n' "$*" >&2; exit 1; }
# Prechecks must refuse with exit 2 (nothing touched), so the service does not claim the monitor.
refused() { label=$1; shift; rc=0; "$@" > "$WORK/output" || rc=$?; [ "$rc" = 2 ] || fail "$label (exit $rc)"; }
mkdir -p "$WORK/bin" "$WORK/stage" "$WORK/LaunchDaemons"
export CPM_D="$WORK/monitor dir" CPM_PL="$WORK/LaunchDaemons/monitor.plist"
export ZH_STAGE="$WORK/stage" ZH_USER='demo.user-1' CPM_TEST_LOG="$WORK/calls"
export CPM_LAUNCHCTL="$WORK/bin/launchctl" CPM_SUDO="$WORK/bin/sudo" CPM_CHOWN="$WORK/bin/chown"
export PATH="$WORK/bin:$PATH"
cat > "$WORK/bin/id" <<'SH'
#!/bin/sh
[ "$1" = -u ] || exit 1
echo "${CPM_TEST_UID:-0}"
SH
cat > "$WORK/bin/chown" <<'SH'
#!/bin/sh
printf 'chown %s\n' "$*" >> "$CPM_TEST_LOG"
SH
cat > "$WORK/bin/sudo" <<'SH'
#!/bin/sh
[ "$1" = -u ] && [ "$2" = "$ZH_USER" ] || exit 1
printf 'sudo %s\n' "$*" >> "$CPM_TEST_LOG"
shift 2
exec "$@"
SH
cat > "$WORK/bin/launchctl" <<'SH'
#!/bin/sh
printf 'launchctl %s\n' "$*" >> "$CPM_TEST_LOG"
case "$1" in
    bootout|print) exit 1 ;;
    bootstrap) [ "${CPM_TEST_BOOTSTRAP_FAIL:-0}" = 0 ] ;;
    load) [ "${CPM_TEST_LOAD_FAIL:-0}" = 0 ] ;;
    *) exit 1 ;;
esac
SH
chmod +x "$WORK/bin/"*
cat > "$ZH_STAGE/agent.sh" <<'SH'
#!/bin/sh
[ -r "$CPM_D/config" ] && [ -r "$CPM_D/headers" ] || exit 1
printf 'agent\n' >> "$CPM_TEST_LOG"
printf '%s 192.0.2.1\n' "${CPM_TEST_HTTP:-200}" > "$CPM_D/code"
exit "${CPM_TEST_AGENT_EXIT:-0}"
SH
printf "URL=https://example.test\nHOST_ID=12\nHOST_NAME='Mac'\n" > "$ZH_STAGE/config"
printf 'X-Monitor-Token: test\nCF-Access-Client-Id: id\nCF-Access-Client-Secret: secret\n' > "$ZH_STAGE/headers"

# Verbatim plist template from the desk's mon_installer.
cat > "$WORK/plist-template" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>com.cloudpc.monitor</string>
<key>ProgramArguments</key><array><string>/bin/sh</string><string>$D/agent.sh</string></array>
<key>UserName</key><string>$U</string>
<key>StartInterval</key><integer>60</integer>
<key>RunAtLoad</key><true/>
<key>ProcessType</key><string>Background</string>
<key>Nice</key><integer>19</integer>
<key>LowPriorityIO</key><true/>
<key>LowPriorityBackgroundIO</key><true/>
<key>StandardOutPath</key><string>/dev/null</string>
<key>StandardErrorPath</key><string>/dev/null</string>
</dict></plist>
PLIST
REF="$ROOT/.ccodex/20261204-1334-mac-host/ref-mon_installer.py.txt"
if [ -r "$REF" ]; then
    tr -d '\r' < "$REF" | sed -n '/^<?xml version=/,/^CPM_PLIST$/p' | sed '$d' > "$WORK/reference-template"
    cmp "$WORK/plist-template" "$WORK/reference-template" || fail 'reference plist changed'
fi
D=$CPM_D U=$ZH_USER
while IFS= read -r line; do
    line=${line//\$D/$D}
    printf '%s\n' "${line//\$U/$U}"
done < "$WORK/plist-template" > "$WORK/expected.plist"

mode() { stat -c '%a' "$1" 2>/dev/null || stat -f '%Lp' "$1"; }
touch "$WORK/mode-probe"
chmod 600 "$WORK/mode-probe"
CHECK_MODES=0
if [ "$(mode "$WORK/mode-probe")" = 600 ]; then CHECK_MODES=1; fi
check_files() {
    for file in agent.sh config headers; do cmp "$ZH_STAGE/$file" "$D/$file"; done
    cmp "$WORK/expected.plist" "$CPM_PL" || fail 'plist differs from reference'
    if [ "$CHECK_MODES" = 1 ]; then
        [ "$(mode "$D")" = 700 ] || fail 'directory mode'
        [ "$(mode "$D/agent.sh")" = 755 ] || fail 'agent mode'
        [ "$(mode "$D/config")" = 600 ] || fail 'config mode'
        [ "$(mode "$D/headers")" = 600 ] || fail 'headers mode'
        [ "$(mode "$CPM_PL")" = 644 ] || fail 'plist mode'
    fi
    grep -Fx "chown $U $D" "$CPM_TEST_LOG" >/dev/null || fail 'directory ownership'
    grep -Fx "chown root:wheel $CPM_PL" "$CPM_TEST_LOG" >/dev/null || fail 'plist ownership'
    [ "$(grep -c '^sudo -u ' "$CPM_TEST_LOG")" = 5 ] || fail 'file writes and agent must use sudo'
    [ "$(sed -n '1p' "$CPM_TEST_LOG")" = 'launchctl bootout system/com.cloudpc.monitor' ] || fail 'bootout order'
    [ "$(tail -n 2 "$CPM_TEST_LOG" | head -n 1)" = agent ] || fail 'first run precedes bootstrap'
}

before=$(date +%s)
sh "$ROOT/res/zhidie/hostmon/install.sh" > "$WORK/output"
after=$(date +%s)
[ "$(tail -n 1 "$WORK/output")" = code=200 ] || fail 'HTTP code output'
check_files
dk=$(cat "$D/dklast")
[ "$dk" -ge "$((before - 3200))" ] && [ "$dk" -le "$((after - 3200))" ] || fail 'dklast'
for file in last vmlast interval code err resp nf nr nt ne nd; do printf 'stale\n' > "$D/$file"; done
printf 'keep\n' > "$D/keep"
mkdir "$D/.lock"
: > "$CPM_TEST_LOG"
sh "$ROOT/res/zhidie/hostmon/install.sh" > "$WORK/output"
check_files
for file in last vmlast interval err resp nf nr nt ne nd .lock; do
    [ ! -e "$D/$file" ] || fail "stale file remains: $file"
done
[ "$(cat "$D/keep")" = keep ] || fail 'unrelated monitor file removed'
[ "$(cat "$D/code")" = '200 192.0.2.1' ] || fail 'agent did not run again'

CPM_TEST_BOOTSTRAP_FAIL=1 CPM_TEST_HTTP=503 CPM_TEST_AGENT_EXIT=1 sh "$ROOT/res/zhidie/hostmon/install.sh" > "$WORK/output"
[ "$(tail -n 1 "$WORK/output")" = code=503 ] || fail 'installed despite HTTP failure'
[ "$(tail -n 1 "$CPM_TEST_LOG")" = "launchctl load -w $CPM_PL" ] || fail 'launchctl fallback'
if CPM_TEST_BOOTSTRAP_FAIL=1 CPM_TEST_LOAD_FAIL=1 sh "$ROOT/res/zhidie/hostmon/install.sh" > "$WORK/output"; then
    fail 'launchctl failure reported success'
fi
for user in '' root loginwindow _mbsetupuser 'bad user' 'bad;user' "$(printf 'u%.0s' {1..65})"; do
    refused "accepted user: $user" env ZH_USER="$user" sh "$ROOT/res/zhidie/hostmon/install.sh"
done
refused 'non-root install' env CPM_TEST_UID=501 sh "$ROOT/res/zhidie/hostmon/install.sh"
if CPM_TEST_UID=501 sh "$ROOT/res/zhidie/hostmon/uninstall.sh"; then fail 'non-root uninstall'; fi
sh "$ROOT/res/zhidie/hostmon/uninstall.sh"
[ ! -e "$D" ] && [ ! -e "$CPM_PL" ] || fail 'uninstall cleanup'
sh "$ROOT/res/zhidie/hostmon/uninstall.sh"

mkdir "$WORK/victim"
printf 'untouched\n' > "$WORK/victim/keep"
ln -s "$WORK/victim" "$D"
refused 'directory symlink accepted' sh "$ROOT/res/zhidie/hostmon/install.sh"
[ "$(cat "$WORK/victim/keep")" = untouched ] || fail 'symlink target changed'
rm "$D"
printf 'untouched\n' > "$WORK/plist-victim"
ln -s "$WORK/plist-victim" "$CPM_PL"
refused 'plist symlink accepted' sh "$ROOT/res/zhidie/hostmon/install.sh"
[ "$(cat "$WORK/plist-victim")" = untouched ] || fail 'plist symlink target changed'
rm "$CPM_PL"
printf 'PASS: install, reinstall, reference plist, fallback, uninstall, user/root gates, symlink refusal (mode checks=%s)\n' "$CHECK_MODES"
