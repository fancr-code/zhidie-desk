#!/bin/sh
# Embedded in the Mac client. All parameters are release constants, never IPC payloads.
set -eu
PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH
umask 022
bundle="/Applications/$app.app"
support="/Library/Application Support/$app"
plist="/Library/LaunchDaemons/$label.plist"
job="system/$label"
bootout() {
    if launchctl print "$job" >/dev/null 2>&1; then
        launchctl bootout "$job"
    fi
}

if [ "$action" = uninstall ]; then
    if [ -d "$support" ]; then
        [ ! -L "$support" ] && [ "$(stat -f %u "$support")" = 0 ] || exit 1
    fi
    bootout
    rm -f "$plist" "/var/run/$label.sock"
    rm -rf "/var/run/$app-lan"
    rm -f "$support/lan.json"
    rm -rf "$support/lan"
    exit 0
fi

[ "$action" = install ] && [ -d "$bundle" ] && [ ! -L "$bundle" ] || exit 1
# An in-place chown leaves already-open writable descriptors valid. Verify a fresh
# private copy and swap it into place before registering anything with launchd.
work=$(mktemp -d "/Applications/.$app-lan.XXXXXX")
trap 'rm -rf "$work"' EXIT
copy="$work/$app.app"
ditto --noacl "$bundle" "$copy"
chown -R root:wheel "$copy"
chmod -RN "$copy"
chmod -R go-w,ug-s "$copy"
leaf='certificate leaf = H"5af7e265fbb924c2388014beb9e297e17d7499e1"'
codesign --verify --deep --strict "$copy"
codesign -v -R="identifier \"top.fancr.zhidiedesk\" and $leaf" "$copy"
[ -x "$copy/Contents/MacOS/$app" ]
for helper in "$daemon" "$cli"; do
    bin="$copy/Contents/Helpers/$helper"
    [ -f "$bin" ] && [ ! -L "$bin" ] && [ -x "$bin" ] || exit 1
    codesign -v -R="identifier \"$helper\" and $leaf" "$bin"
done
cat > "$work/lan.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>$label</string>
<key>ProgramArguments</key><array>
<string>$bundle/Contents/MacOS/$app</string><string>--lan-service</string>
</array>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><true/>
</dict></plist>
EOF
plutil -lint "$work/lan.plist"
chown root:wheel "$work/lan.plist"
chmod 0644 "$work/lan.plist"
bootout
mv "$bundle" "$work/old.app"
if ! mv "$copy" "$bundle"; then
    mv "$work/old.app" "$bundle" || { trap - EXIT; exit 1; }
    exit 1
fi
mv -f "$work/lan.plist" "$plist"
launchctl bootstrap system "$plist"
