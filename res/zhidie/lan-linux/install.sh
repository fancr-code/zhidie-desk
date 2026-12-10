#!/bin/sh
set -eu
cd /
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
export LC_ALL=C
umask 077

version='@VERSION@'
sha256_amd64='@SHA256_AMD64@'
sha256_arm64='@SHA256_ARM64@'
bin=/usr/local/bin/zhidie-lan
service=/usr/local/bin/zhidie-lan-service
unit=/etc/systemd/system/zhidie-lan.service
socket=/run/zhidie-lan/zhidie-lan.sock

die() {
    printf '%s\n' "$*" >&2
    exit 1
}

quiet() {
    "$@" >/dev/null 2>&1
}

wait_for_service() {
    attempts=0
    until quiet /usr/bin/timeout 2 "$bin" --socket="$socket" status --json; do
        attempts=$((attempts + 1))
        [ "$attempts" -lt 15 ] || return 1
        /usr/bin/sleep 1
    done
}

tailscale_active() {
    quiet /usr/bin/systemctl is-active --quiet tailscaled.service ||
        [ -e /run/tailscale/tailscaled.sock ] || [ -e /sys/class/net/tailscale0 ]
}

check_tailscale() {
    if tailscale_active; then
        die '这台服务器已在使用 Tailscale，知迭局域网暂不能与它同时运行，请联系客服'
    fi
}

[ "$(/usr/bin/id -u)" = 0 ] || die '请用 sudo 或 root 运行知迭局域网安装脚本'
[ -x /usr/bin/systemctl ] && [ -d /run/systemd/system ] ||
    die '知迭局域网需要正在运行的 systemd'
[ "$#" -eq 1 ] || die '请提供知迭局域网接入码，或使用 --uninstall 卸载'

if [ "$1" = --uninstall ]; then
    if [ -f "$unit" ]; then
        if tailscale_active; then
            printf '%s\n' '检测到官方 Tailscale 正在运行，跳过平台退出登录并继续卸载本机服务' >&2
        elif ! quiet /usr/bin/systemctl start zhidie-lan.service || ! wait_for_service ||
            ! quiet /usr/bin/timeout 30 "$bin" --socket="$socket" logout; then
            printf '%s\n' '无法向知迭平台退出登录，将继续卸载本机服务' >&2
        fi
        quiet /usr/bin/systemctl disable --now zhidie-lan.service || die '无法停止并禁用知迭局域网服务'
    fi
    quiet /usr/bin/rm -f "$unit" "$bin" "$service" &&
        quiet /usr/bin/rm -rf /var/lib/zhidie-lan &&
        quiet /usr/bin/systemctl daemon-reload || die '卸载知迭局域网失败，请重试'
    printf '%s\n' '知迭局域网已卸载'
    exit 0
fi

invalid_code='接入码无效或已过期，请在知迭云电脑里重新生成'
code=$1
case $code in *[!A-Za-z0-9_-]*) die "$invalid_code" ;; esac
[ "${#code}" -ge 20 ] && [ "${#code}" -le 64 ] || die "$invalid_code"
check_tailscale
case "$(/usr/bin/uname -m)" in
    x86_64|amd64) arch=amd64; sha256=$sha256_amd64 ;;
    aarch64|arm64) arch=arm64; sha256=$sha256_arm64 ;;
    *) die '知迭局域网仅支持 amd64 和 arm64' ;;
esac
case $sha256 in *[!0-9a-f]*) die '知迭局域网安装包尚未发布' ;; esac
[ "${#sha256}" -eq 64 ] || die '知迭局域网安装包尚未发布'
for tool in curl tar sha256sum python3 timeout; do
    [ -x "/usr/bin/$tool" ] || die "安装知迭局域网需要 $tool"
done

tmp=$(/usr/bin/mktemp -d /tmp/zhidie-lan.XXXXXXXXXX 2>/dev/null) || die '无法创建知迭局域网安装临时目录'
trap 'quiet /usr/bin/rm -rf "$tmp"' EXIT
trap 'exit 1' HUP INT TERM

package="zhidie-lan-${version}-linux-${arch}.tar.gz"
quiet /usr/bin/curl -q -fLsS --proto '=https' --proto-redir '=https' --connect-timeout 15 \
    --max-time 300 -o "$tmp/$package" "https://dl.fancr.top/zhidie/lan/$package" ||
    die '下载知迭局域网安装包失败'
printf '%s  %s\n' "$sha256" "$tmp/$package" | quiet /usr/bin/sha256sum -c ||
    die '知迭局域网安装包校验失败'
quiet /usr/bin/tar -xzf "$tmp/$package" -C "$tmp" zhidie-lan zhidie-lan-service ||
    die '解压知迭局域网安装包失败'

/usr/bin/cat 2>/dev/null >"$tmp/zhidie-lan.service" <<'UNIT' || die '无法准备知迭局域网服务配置'
[Unit]
Description=知迭局域网
Wants=network-online.target
After=network-online.target

[Service]
RuntimeDirectory=zhidie-lan
RuntimeDirectoryMode=0700
StateDirectory=zhidie-lan
StateDirectoryMode=0700
ExecStart=/usr/local/bin/zhidie-lan-service --statedir=/var/lib/zhidie-lan --state=/var/lib/zhidie-lan/zhidie-lan.state --socket=/run/zhidie-lan/zhidie-lan.sock --tun=zhidie-lan0 --port=0 --no-logs-no-support
Restart=on-failure

[Install]
WantedBy=multi-user.target
UNIT

# Exchange the code before changing an existing installation.
hostname=$(/usr/bin/uname -n 2>/dev/null) || die '无法读取服务器主机名'
printf '%s\n' "$code" | /usr/bin/python3 -I -c '
import json, sys
print(json.dumps(dict(code=sys.stdin.readline().rstrip("\n"), hostname=sys.argv[1], arch=sys.argv[2])))
' "$hostname" "$arch" >"$tmp/request.json" 2>/dev/null || die '无法准备知迭局域网接入请求'
check_tailscale
http=$(/usr/bin/curl -q -sS --connect-timeout 15 --max-time 30 -o "$tmp/reply.json" -w '%{http_code}' \
    -H 'Content-Type: application/json' --data-binary "@$tmp/request.json" \
    https://rdapi.fancr.top/zhidie/lan/server-join 2>/dev/null) ||
    die '无法连接知迭平台。如需重试，请重新生成接入码'
case $http in
    200) ;;
    401) die "$invalid_code" ;;
    *) die '知迭局域网接入失败，请稍后重新生成接入码' ;;
esac

/usr/bin/python3 -I - "$tmp" 2>/dev/null <<'PYTHON' || die '知迭平台返回了无效的接入参数，请重新生成接入码'
import json
import re
import sys
from pathlib import Path
from urllib.parse import urlsplit

work = Path(sys.argv[1])
reply = json.loads((work / "reply.json").read_bytes())
server = reply["login_server"]
url = urlsplit(server)
if url.scheme != "https" or not url.hostname or not re.fullmatch(r"[!-~]+", server):
    sys.exit(1)
for field in ("authkey", "hostname"):
    if not re.fullmatch(r"[!-~]+", reply[field]):
        sys.exit(1)
for field in ("login_server", "authkey", "hostname"):
    (work / field).write_text(reply[field], encoding="ascii")
PYTHON

check_tailscale
quiet /usr/bin/install -m 0755 "$tmp/zhidie-lan" "$bin" &&
    quiet /usr/bin/install -m 0755 "$tmp/zhidie-lan-service" "$service" &&
    quiet /usr/bin/install -m 0644 "$tmp/zhidie-lan.service" "$unit" &&
    quiet /usr/bin/systemctl daemon-reload &&
    quiet /usr/bin/systemctl restart zhidie-lan.service || die '无法安装或启动知迭局域网服务，请重新生成接入码'
wait_for_service || die '知迭局域网服务未就绪，请检查 zhidie-lan.service'

quiet "$bin" --socket="$socket" up --login-server="$(/usr/bin/cat "$tmp/login_server")" --auth-key="file:$tmp/authkey" \
    --hostname="$(/usr/bin/cat "$tmp/hostname")" --accept-dns=false --accept-routes=false \
    --reset --force-reauth --timeout=60s || die '服务器加入知迭局域网失败，请重新生成接入码'
quiet /usr/bin/systemctl enable zhidie-lan.service || die '已加入知迭局域网，但无法设置开机启动'
printf '%s\n' '服务器已加入知迭局域网，请在「服务器直连」中刷新列表'
