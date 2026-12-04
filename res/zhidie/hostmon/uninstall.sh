#!/bin/sh
set -u
D=${CPM_D:-/usr/local/cloudpc-monitor}
PL=${CPM_PL:-/Library/LaunchDaemons/com.cloudpc.monitor.plist}
LAUNCHCTL=${CPM_LAUNCHCTL:-launchctl}

[ "$(id -u)" = 0 ] || exit 1
"$LAUNCHCTL" bootout system/com.cloudpc.monitor 2>/dev/null || :
rm -f "$PL" || exit 1
rm -rf "$D" || exit 1
if [ -e "$D" ] || [ -L "$D" ] || [ -e "$PL" ] || [ -L "$PL" ] ||
    "$LAUNCHCTL" print system/com.cloudpc.monitor >/dev/null 2>&1; then
    echo 'Monitor removal incomplete'
    exit 1
fi
echo 'removed'
