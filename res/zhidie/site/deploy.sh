#!/bin/sh
# Publish the download page (this folder) to sg1 and switch dl.fancr.top's Caddy block to serve it.
# Run from Git Bash on the admin PC:  sh res/zhidie/site/deploy.sh [--site-only | --no-privacy]
#   --site-only   only re-upload the page files (Caddy already serves /srv/zhidie-site)
#   --no-privacy  like --site-only, but leave privacy.html out entirely (it stays unpublished while it is
#                 a draft); refused if index.html still links to it
# What it does on sg1 (43.160.221.131, reached through the support server):
#   1. uploads the page into a fresh /srv/zhidie-site.new, then swaps it in (old copy kept as .prev);
#   2. unless --site-only: backs up /etc/caddy/Caddyfile to Caddyfile.bak-site-<UTC time>, installs
#      res/zhidie/platform/Caddyfile.sg1, runs `caddy validate` and reloads; a failed validate leaves the
#      live file untouched, a failed reload puts the backup back.
# /srv/zhidie-dl (the installers under /zhidie/) is never touched.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../../.." && pwd)
key=${ZHIDIE_SG_KEY:-$HOME/.ssh/id_ed25519_fancr_sg}
proxy="ssh -i $key -o BatchMode=yes -p 5522 -W %h:%p root@47.80.64.97"
sg1() { ssh -i "$key" -o BatchMode=yes -o ConnectTimeout=20 -o "ProxyCommand=$proxy" root@43.160.221.131 "$@"; }

mode=${1:-}
# privacy.html is uploaded and index.html links to it, so a normal deploy would publish it. A draft still
# holds placeholders: refuse to deploy until they are gone and the user has approved the text. --no-privacy
# skips the page instead, and then index.html must not link to it.
if [ "$mode" = --no-privacy ]; then
  if grep -q -F 'privacy.html' "$here/index.html"; then
    echo "--no-privacy: index.html still links to privacy.html (lines $(grep -n -F 'privacy.html' "$here/index.html" | cut -d: -f1 | tr '\n' ' '))" >&2
    exit 1
  fi
  draft=""
else
  draft=$(grep -n -F -e '未设定' -e '待补充' -e 'class="unset"' "$here/privacy.html" || true)
fi
if [ -n "$draft" ]; then
  echo "隐私说明未定稿，先由用户批准：privacy.html 还有占位（未设定 / 待补充 / class=\"unset\"），本次不部署。" >&2
  echo "privacy.html 占位所在行：$(echo "$draft" | cut -d: -f1 | tr '\n' ' ')" >&2
  echo "index.html 链到它的行：$(grep -n -F 'privacy.html' "$here/index.html" | cut -d: -f1 | tr '\n' ' ')" >&2
  echo "改法：用户定好期限、批准全文后，删掉这些占位再部署。" >&2
  exit 1
fi

# The page's built-in download (used when /api/latest.json cannot be read or checked) must still exist:
# zhidie-dl-prune.sh drops old installers, so bump it in index.html after a few releases.
# The page links either to a fixed installer on dl.fancr.top or to the platform's fixed download link, which
# redirects to the current signed stable installer.
builtin=$(grep -o 'https://dl[.]fancr[.]top/zhidie/ZhidieDesk-[0-9A-Za-z._-]*[.]exe' "$here/index.html" | sort -u || true)
fixed=https://rdapi.fancr.top/zhidie/client/download
if [ -n "$builtin" ]; then
  if [ "$(printf '%s\n' "$builtin" | wc -l)" -ne 1 ]; then
    echo "index.html: expected one built-in installer URL, got: $builtin" >&2; exit 1
  fi
  code=$(curl -s -o /dev/null -I -m 20 -w '%{http_code}' "$builtin")
  if [ "$code" != 200 ]; then echo "built-in installer $builtin answers $code: update it in index.html" >&2; exit 1; fi
elif grep -q -F "$fixed" "$here/index.html"; then
  code=$(curl -s -o /dev/null -m 20 -w '%{http_code}' "$fixed")
  if [ "$code" != 302 ]; then echo "fixed download link $fixed answers $code, expected 302" >&2; exit 1; fi
else
  echo "index.html: no installer link (neither dl.fancr.top/zhidie/ZhidieDesk-*.exe nor $fixed)" >&2; exit 1
fi

# Only the page itself: no scripts, no notes. (icon.svg is force-added in git: *svg is ignored repo-wide.)
pages="index.html privacy.html icon.svg"
[ "$mode" = --no-privacy ] && pages="index.html icon.svg"
files="$pages $(cd "$here" && ls img/*.webp img/*.png img/*.jpg 2>/dev/null || true)"
for f in $pages; do [ -f "$here/$f" ] || { echo "missing $f" >&2; exit 1; }; done

echo "== upload page"
(cd "$here" && tar cf - $files) | sg1 'set -e; rm -rf /srv/zhidie-site.new; mkdir -p /srv/zhidie-site.new;
  tar xf - -C /srv/zhidie-site.new --no-same-owner; chmod -R a+rX /srv/zhidie-site.new;
  if [ -d /srv/zhidie-site ]; then rm -rf /srv/zhidie-site.prev; mv /srv/zhidie-site /srv/zhidie-site.prev; fi;
  mv /srv/zhidie-site.new /srv/zhidie-site; ls -la /srv/zhidie-site /srv/zhidie-site/img 2>/dev/null'

if [ "$mode" != --site-only ] && [ "$mode" != --no-privacy ]; then
  echo "== caddy"
  sg1 'set -e; t=$(date -u +%Y%m%dT%H%M%SZ); cp -p /etc/caddy/Caddyfile /etc/caddy/Caddyfile.bak-site-$t;
    cat > /etc/caddy/Caddyfile.next;
    if ! caddy validate --config /etc/caddy/Caddyfile.next --adapter caddyfile; then
      rm -f /etc/caddy/Caddyfile.next; echo "validate failed, live Caddyfile unchanged" >&2; exit 1; fi;
    mv /etc/caddy/Caddyfile.next /etc/caddy/Caddyfile;
    if systemctl reload caddy; then echo "reloaded; backup Caddyfile.bak-site-$t";
    else cp -p /etc/caddy/Caddyfile.bak-site-$t /etc/caddy/Caddyfile; systemctl reload caddy || true;
      echo "reload failed: restored Caddyfile.bak-site-$t" >&2; exit 1; fi' \
    < "$repo/res/zhidie/platform/Caddyfile.sg1"
fi

echo "== check"
fail=0
urls="https://dl.fancr.top/ https://dl.fancr.top/api/latest.json"
[ "$mode" = --no-privacy ] || urls="$urls https://dl.fancr.top/privacy.html"
for u in $urls; do
  code=$(curl -s -o /dev/null -m 20 -w '%{http_code}' "$u"); echo "$code $u"; [ "$code" = 200 ] || fail=1
done
if [ -n "$builtin" ]; then
  code=$(curl -s -o /dev/null -I -m 20 -w '%{http_code}' "$builtin"); echo "$code $builtin"; [ "$code" = 200 ] || fail=1
else
  code=$(curl -s -o /dev/null -m 20 -w '%{http_code}' "$fixed"); echo "$code $fixed"; [ "$code" = 302 ] || fail=1
fi
curl -s -m 20 https://dl.fancr.top/api/latest.json | grep -q '"sig"' || { echo "latest.json has no signature envelope" >&2; fail=1; }
exit $fail
