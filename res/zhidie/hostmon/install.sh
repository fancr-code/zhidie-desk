#!/bin/sh
set -u
PATH=${PATH:-/usr/bin:/bin:/usr/sbin:/sbin}
U=${ZH_USER:-}
D=${CPM_D:-/usr/local/cloudpc-monitor}
PL=${CPM_PL:-/Library/LaunchDaemons/com.cloudpc.monitor.plist}
LAUNCHCTL=${CPM_LAUNCHCTL:-launchctl}
SUDO=${CPM_SUDO:-sudo}
CHOWN=${CPM_CHOWN:-chown}
# Exit 2: refused before touching anything (the caller does not take ownership); exit 1: failed midway.

[ "$(id -u)" = 0 ] || exit 2
case "$U" in
    ''|root|loginwindow|_mbsetupuser|*[!A-Za-z0-9._-]*) echo 'Invalid console user'; exit 2 ;;
esac
[ "${#U}" -le 64 ] || exit 2
[ -n "${ZH_STAGE:-}" ] || exit 2
if [ -L "$D" ] || [ -L "$PL" ]; then
    echo 'Refusing monitor symlink'
    exit 2
fi

"$LAUNCHCTL" bootout system/com.cloudpc.monitor 2>/dev/null || :
mkdir -p "$D" || exit 1
"$CHOWN" "$U" "$D" || exit 1
chmod 700 "$D" || exit 1
# Root opens the private staging files; only the console user opens destinations.
for file in agent.sh config headers; do
    "$SUDO" -u "$U" /bin/sh -c 'umask 077; rm -f "$1" && cat > "$1"' sh "$D/$file" < "$ZH_STAGE/$file" || exit 1
done
"$SUDO" -u "$U" /bin/sh -c '
    D=$1
    rm -f "$D/last" "$D/vmlast" "$D/interval" "$D/code" "$D/err" "$D/resp" "$D/nf" "$D/nr" "$D/nt" "$D/ne" "$D/nd" || exit 1
    rm -f "$D/dklast" || exit 1
    echo $(( $(date +%s) - 3200 )) > "$D/dklast" || exit 1
    rmdir "$D/.lock" 2>/dev/null || :
    chmod 600 "$D/config" "$D/headers" || exit 1
    chmod 755 "$D/agent.sh"
' sh "$D" || exit 1
cat > "$PL" <<CPM_PLIST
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
CPM_PLIST
[ "$?" = 0 ] || exit 1
"$CHOWN" root:wheel "$PL" || exit 1
chmod 644 "$PL" || exit 1
"$SUDO" -u "$U" /bin/sh "$D/agent.sh" || :
code=''
if [ -r "$D/code" ]; then
    read -r code rip < "$D/code" || :
fi
[ -n "$code" ] || code='没有结果'
"$LAUNCHCTL" bootstrap system "$PL" 2>/dev/null || "$LAUNCHCTL" load -w "$PL" || exit 1
printf 'code=%s\n' "$code"
exit 0
