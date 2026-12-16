#!/bin/sh
# Embedded in the Mac client. All parameters are release constants, never IPC payloads.
set -eu
PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH
umask 077
bundle="/Applications/$app.app"
support="/Library/Application Support/$app"
service="$support/LanService"
live="$service/$app.app"
previous="$service/previous.app"
plist="/Library/LaunchDaemons/$label.plist"
job="system/$label"
[ "$(id -u)" = 0 ] || exit 1

trusted() {
    [ -d "$1" ] && [ ! -L "$1" ] && [ "$(stat -f %u "$1")" = 0 ] || return 1
    mode=$(stat -f %Lp "$1") || return 1
    [ $((0$mode & 0022)) = 0 ]
}

private_dir() {
    if [ ! -e "$1" ]; then
        mkdir "$1" || [ -d "$1" ]
    fi
    trusted "$1"
    chmod -N "$1"
    chown root:wheel "$1"
    chmod "$2" "$1"
}

bootout() {
    if launchctl print "$job" >/dev/null 2>&1; then
        launchctl bootout "$job" || return 1
        i=0
        while launchctl print "$job" >/dev/null 2>&1; do
            [ "$i" -lt 60 ] || return 1
            sleep 0.25
            i=$((i + 1))
        done
    fi
}

# The daemon writes its PID only after a complete round trip on the new socket.
start() {
    rm -f "$service/ready" "$support/lan.sock" || return 1
    launchctl bootstrap system "$plist" || return 1
    i=0
    while [ "$i" -lt 80 ]; do
        if [ -S "$support/lan.sock" ] && [ -s "$service/ready" ]; then
            pid=$(cat "$service/ready") || return 1
            if launchctl print "$job" | grep -Eq "^[[:space:]]*pid = $pid$"; then
                return 0
            fi
        fi
        sleep 0.25
        i=$((i + 1))
    done
    return 1
}

build_number() {
    info="$1/Contents/Info.plist"
    [ -f "$info" ] && [ ! -L "$info" ] || return 1
    value=$(plutil -extract ZhidieBuild raw -expect integer -o - "$info") || return 1
    case "$value" in ''|*[!0-9]*) return 1 ;; esac
    [ "$value" -gt 0 ] || return 1
    printf '%s\n' "$value"
}

arm64() {
    [ -f "$1" ] && [ ! -L "$1" ] && [ -x "$1" ] || return 1
    # Thin MH_MAGIC_64 and CPU_TYPE_ARM64. lipo requires developer tools.
    [ "$(od -An -tx1 -N8 "$1" | tr -d '[:space:]')" = cffaedfe0c000001 ]
}

trusted /Library
trusted "/Library/Application Support"
trusted /Library/LaunchDaemons
if [ "$action" = refresh ]; then
    trusted "$support"
    [ "$(stat -f %g "$support")" = 0 ] || exit 1
    lock_wait=0
else
    private_dir "$support" 0755
    lock_wait=15
fi

# Keep the PID lock outside the removable service tree. shlock reclaims a dead owner's lock.
private_dir "$support/.lan-locks" 0700
lock="$support/.lan-locks/transaction.pid"
lock_deadline=$(( $(date +%s) + lock_wait ))
until /usr/bin/shlock -p "$$" -f "$lock"; do
    [ "$(date +%s)" -lt "$lock_deadline" ] || exit 1
    sleep 0.25
done
work=
worker=
restore=0
was_loaded=0
swap=none
plist_written=0
created_service=0
reap_worker() {
    kill -KILL "$worker" 2>/dev/null || true
    wait "$worker" 2>/dev/null || true
    worker=
}
run_limited() {
    deadline=$(( $(date +%s) + $1 ))
    shift
    "$@" &
    worker=$!
    while kill -0 "$worker" 2>/dev/null; do
        if [ "$(date +%s)" -ge "$deadline" ]; then
            reap_worker
            return 124
        fi
        sleep 0.25
    done
    result=0
    wait "$worker" || result=$?
    worker=
    return "$result"
}
rollback() {
    bootout || return 1
    if [ ! -s "$service/trial" ]; then rm -f "$service/trial" || return 1; fi
    if [ "$plist_written" = 1 ]; then
        if [ -f "$work/old.plist" ]; then
            mv -f "$work/old.plist" "$plist" || return 1
        else
            rm -f "$plist" || return 1
        fi
    fi
    case "$swap" in
        exchange) "$copy/Contents/MacOS/$app" --lan-service-swap "$copy" || return 1 ;;
        first)
            rm -rf "$live" || return 1
            rm -f "$service/ready" "$support/lan.sock" || return 1
            if [ ! -e "$work/had_state" ]; then
                rm -rf "$support/lan" "$support/lan.json" || return 1
            fi
            ;;
    esac
    for marker in trial attempts failed; do
        if [ -f "$work/$marker" ]; then
            mv -f "$work/$marker" "$service/$marker" || return 1
        fi
    done
    if [ "$was_loaded" = 1 ]; then
        start || return 1
    fi
}
finish() {
    rc=$?
    trap - EXIT
    trap '' TERM
    if [ -n "$worker" ]; then reap_worker; fi
    if [ "$restore" = 1 ] && ! rollback; then
        echo "LAN rollback failed, backup retained in $work" >&2
        work=
        rc=1
    fi
    if [ -n "$work" ]; then rm -rf "$work" || rc=1; fi
    if [ "$created_service" = 1 ] && [ "$rc" -ne 0 ]; then
        rmdir "$service" 2>/dev/null || true
    fi
    rm -f "$lock" || rc=1
    exit "$rc"
}
trap finish EXIT
trap 'exit 143' TERM

if [ "$action" = uninstall ]; then
    bootout
    rm -f "$plist" "$support/lan.sock" "$support/lan.json"
    rm -rf "$support/lan" "$service" "$support/.lan-lock"
    exit 0
fi

[ "$action" = install ] || [ "$action" = refresh ] || exit 1
[ -d "$bundle" ] && [ ! -L "$bundle" ] || exit 1
if [ "$action" = refresh ]; then
    trusted "$service"
    [ "$(stat -f %g "$service")" = 0 ] || exit 1
    current=$(build_number "$live")
    offered=$(build_number "$bundle")
    [ "$offered" -gt "$current" ] || exit 0
    [ ! -f "$service/failed" ] || [ "$offered" != "$(cat "$service/failed")" ] || exit 0
else
    if [ ! -e "$service" ]; then created_service=1; fi
    private_dir "$service" 0700
fi

work=$(mktemp -d "$service/.stage.XXXXXX")
copy="$work/$app.app"
[ -d "$bundle" ] && [ ! -L "$bundle" ] || exit 1
# -P also applies to the command-line path if the app is renamed after the check.
run_limited 60 /bin/cp -RP "$bundle" "$copy"
[ -d "$copy" ] && [ ! -L "$copy" ] || exit 1
# Permit framework links such as Versions/Current, never an external target.
find "$copy" -type l -exec /bin/sh -ec '
    for link do
        case "$link" in *.framework/*) ;; *) exit 1 ;; esac
        target=$(readlink "$link")
        case "/$target/" in //*|*/../*) exit 1 ;; esac
    done
' sh {} +
chown -Rh root:wheel "$copy"
chmod -RN "$copy"
chmod -R go-w,ug-s "$copy"
for dir in "$copy" "$copy/Contents" "$copy/Contents/MacOS" "$copy/Contents/Helpers"; do
    trusted "$dir"
done
leaf='certificate leaf = H"5af7e265fbb924c2388014beb9e297e17d7499e1"'
codesign --verify --deep --strict "$copy"
codesign -v -R="identifier \"top.fancr.zhidiedesk\" and $leaf" "$copy"
[ "$(plutil -extract CFBundleExecutable raw -o - "$copy/Contents/Info.plist")" = "$app" ]
arm64 "$copy/Contents/MacOS/$app"
for helper in "$daemon" "$cli"; do
    bin="$copy/Contents/Helpers/$helper"
    arm64 "$bin"
    codesign -v -R="identifier \"$helper\" and $leaf" "$bin"
done
xattr -r -d com.apple.quarantine "$copy" || true
candidate=$(build_number "$copy")
if [ "$action" = refresh ]; then
    [ "$candidate" = "$offered" ] && [ "$candidate" -gt "$current" ] || exit 1
fi
run_limited 30 "$copy/Contents/MacOS/$app" --lan-service-check

if [ "$action" = refresh ]; then
    rm -rf "$previous"
    mv "$copy" "$previous"
    rm -f "$service/attempts"
    printf '%s\n' "$candidate" > "$work/trial"
    mv "$work/trial" "$service/trial"
    if ! "$previous/Contents/MacOS/$app" --lan-service-swap "$previous"; then
        rm -f "$service/trial"
        exit 1
    fi
    # The supervisor drops the old helper and exits. KeepAlive starts the new copy.
    exit 10
fi

# Count attempts outside the candidate, so even a failure in dyld can roll back.
cat > "$work/lan.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>$label</string>
<key>WorkingDirectory</key><string>$service</string>
<key>ProgramArguments</key><array>
<string>/bin/sh</string><string>-c</string>
EOF
cat >> "$work/lan.plist" <<'LAUNCHER'
<string><![CDATA[
set -eu
umask 077
rm -f ready
if [ -s trial ]; then
    if [ -f attempts ] && [ "$(wc -l < attempts)" -ge 3 ]; then
        "$PWD/previous.app/Contents/MacOS/ZhidieDesk" --lan-service-swap "$PWD/previous.app"
        mv -f trial failed
    else
        echo 1 >> attempts
        (sleep 30; if [ -s trial ]; then kill -KILL "$$"; fi) </dev/null >/dev/null 2>&1 &
    fi
fi
exec "$0" "$@"
]]></string>
LAUNCHER
cat >> "$work/lan.plist" <<EOF
<string>$live/Contents/MacOS/$app</string><string>--lan-service</string>
</array>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><true/>
</dict></plist>
EOF
plutil -lint "$work/lan.plist"
chown root:wheel "$work/lan.plist"
chmod 0644 "$work/lan.plist"
if [ -e "$plist" ] || [ -L "$plist" ]; then
    [ -f "$plist" ] && [ ! -L "$plist" ] || exit 1
    cp -p "$plist" "$work/old.plist"
fi
if [ -e "$live" ] || [ -L "$live" ]; then
    trusted "$live"
    [ "$candidate" -ge "$(build_number "$live")" ]
fi
if [ -e "$support/lan" ] || [ -e "$support/lan.json" ]; then
    touch "$work/had_state"
fi
if launchctl print "$job" >/dev/null 2>&1; then
    # Never re-bootstrap a legacy job pointing into /Applications as root.
    if [ -d "$live" ] && [ -f "$work/old.plist" ]; then was_loaded=1; fi
fi
restore=1
bootout
if [ -d "$live" ]; then
    "$copy/Contents/MacOS/$app" --lan-service-swap "$copy"
    swap=exchange
else
    mv "$copy" "$live"
    swap=first
fi
mv -f "$work/lan.plist" "$plist"
plist_written=1
for marker in trial attempts failed; do
    if [ -f "$service/$marker" ]; then
        mv "$service/$marker" "$work/$marker"
    fi
done
# The supervisor probes any trial file. Only a nonempty build number enables launcher rollback.
: > "$service/trial"
start
restore=0
