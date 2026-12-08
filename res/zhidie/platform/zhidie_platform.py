#!/usr/bin/env python3
"""知迭云电脑 cloud-PC binding service and admin CLI.

Runs on the ID server next to rustdesk-api (requires cryptography). Public routes, reached through
https://rdapi.fancr.top/zhidie/... :
  POST /zhidie/enroll     {code, name, id, uuid, hostname, hash} -> {token}
  POST /zhidie/heartbeat  {id, token, salt, metrics, build}      -> {rotate, kick, lease_left, next, support, update?, ...}
  POST /zhidie/update/check {id, token, build}                  -> stable host offer
  POST /zhidie/update/download {id, token[, channel, build]}    -> installer stream
  POST /zhidie/rotated    {id, token, hash}                      -> {ok}
  POST /zhidie/kicked     {id, token}                            -> {ok}
  POST /zhidie/support    {id, allow?, debug_password?} + Bearer -> {allow, has_debug}
  POST /zhidie/support/host {id, token, allow, debug_h1?}        -> {allow, has_debug}
  POST /zhidie/lan/join   {hostname} + Bearer rustdesk-api token  -> {login_server, authkey}
Bound machines use the authenticated routes; ordinary clients only GET the public signed
client manifest here. Installers live on the download host. The service stores password hashes, never passwords.

CLI (root, on the server):
  zhidie_platform.py serve
  zhidie_platform.py new-code [--uses N] [--hours H]
  zhidie_platform.py devices
  zhidie_platform.py assign <peer_id> <username> [--expire YYYY-MM-DD] [--until EPOCH]
  zhidie_platform.py expire <peer_id>          # card greyed out + password rotated
  zhidie_platform.py release <peer_id>         # removed from the customer + password rotated
  zhidie_platform.py lan                       # virtual LAN nodes per customer
  zhidie_platform.py publish-host <installer.exe> --build N (--signed FILE | --unsigned) [--url URL] [--canary ID] [--batch N]
  zhidie_platform.py publish-client <signed-latest.json>
  zhidie_platform.py channel <peer_id> test|stable
  zhidie_platform.py promote-client
  zhidie_platform.py promote-host [--canary ID] [--batch N]
  zhidie_platform.py update-status
  zhidie_platform.py update-resume

Virtual LAN (知迭虚拟局域网): device tags identify cloud PCs; policy is written before reassignment,
allowing customers unrestricted access to their cloud PCs and cloud PCs only TCP 3774 back,
while keeping cloud PCs and different customers isolated through Headscale on sg1.
"""
import argparse
import base64
import datetime
import hashlib
import hmac
import html
import http.client
import ipaddress
import json
import math
import os
import re
import secrets
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from contextlib import ExitStack, closing, contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlencode, urlsplit

DB = "/opt/zhidie-platform/platform.db"
# Reached locally and from the HK entry over WireGuard.
LISTEN_PORT = int(os.environ.get("ZHIDIE_LISTEN_PORT", "21120"))
LISTEN = (os.environ.get("ZHIDIE_LISTEN_WG", "10.66.0.1"), LISTEN_PORT)
LISTEN_LOCAL = (os.environ.get("ZHIDIE_LISTEN_LOCAL", "127.0.0.1"), LISTEN_PORT)
HTTP_READ_TIMEOUT = 15
HOST_DOWNLOAD_TIMEOUT = 30
RDAPI = "http://127.0.0.1:21114/api"
OPS_ENV = "/etc/zhidie/rdapi-ops.env"
ADMIN_TOKEN_FILE = "/etc/zhidie/platform-admin.token"
RELAY_TOKEN_FILE = "/etc/zhidie/relay-ids.token"
OTP_KEY_FILE = "/etc/zhidie/otp.key"
GRANT_KEY_FILE = "/etc/zhidie/relay-grant.key"
GRANT_WARNING_AT = None
REDEEM_BUCKETS = {}
REDEEM_GLOBAL = [300.0, time.monotonic()]
STATE_LOCK = threading.RLock()
# External address-book work must not block local service mutations.
SERVICE_LOCK = threading.RLock()
MUTATION_LOCK = threading.RLock()
STAFF_ACCOUNT_PENDING = 2
SYNC_RUN_LOCK = threading.Lock()
SYNC_WAKE = threading.Event()
HS_CACHE = {"nodes": None, "error": "", "updated": 0}
UPDATES = "/opt/zhidie-platform/updates"
MAX_HOST_SIZE = 2 * 1024 ** 3
MAX_HOST_UPLOAD_SIZE = 400 * 1024 ** 2
HOST_DL_TEMPLATE = "https://relay-sg.fancr.top/zhidie/dl/ZhidieHost-{build}.exe"
HOST_ARM64_DL_TEMPLATE = "https://relay-sg.fancr.top/zhidie/dl/ZhidieHost-{build}-arm64.exe"
HOST_DL_KEY = "/etc/zhidie/sg1-dl-upload.key"
HOST_DL_KNOWN_HOSTS = "/etc/zhidie/sg1-dl-known_hosts"
HOST_DL_TARGET = "zhidie-dl@43.160.221.131"
HOST_DOWNLOAD_SLOT = threading.BoundedSemaphore(1)
MAX_BUILD = 2 ** 63 - 1
CLIENT_UPDATE_KEY = "ur/ms/MvzXncMdlkeG9zi6t876WIhSW+GKFNsimluHE="
# Direct addresses for bound cloud PCs (they sit next to the servers and skip the HK entry).
# Override without a client rebuild by writing the same JSON to /etc/zhidie/cloudpc-hosts.json.
CLOUDPC_HOSTS_FILE = "/etc/zhidie/cloudpc-hosts.json"
CLOUDPC_HOSTS_DEFAULT = {"rd.fancr.top": "210.16.123.182", "relay.fancr.top": "43.160.221.131",
                         "hs.fancr.top": "43.160.221.131", "derp.fancr.top": "43.160.221.131"}
# Headscale REST API. This server maps hs.fancr.top to sg1 in /etc/hosts: sg1's Caddy serves
# /api/* only to this server's address, and the HK entry refuses /api/* altogether.
HS_URL = "https://hs.fancr.top"
HS_ENV = "/etc/zhidie/headscale.env"
LAN_KEY_SECONDS = 600
POLICY_LOCK = threading.RLock()
LAN_POLICY_ERROR = ""
LAN_REQUESTS = {}
AUTH_FAILURES = {}
CUSTOMER_PASSWORD_FAILURES = {}
T3_JOBS = {}
CLEANUP_ASSIGNMENTS = set()
T3_REQUESTS = {}
# bridge-on/bridge-off point the cloud PC's agents at the customer's own PC (知迭本机桥).
# ssh-* give the cloud PC's agents key-only SSH access to servers the customer enters.
T3_ACTIONS = ("install", "uninstall", "pair", "status", "bridge-on", "bridge-off",
              "ssh-add-target", "ssh-test", "ssh-remove", "connect-on", "connect-off", "connect-status",
              "privacy-scan", "privacy-clear", "cleanup-scan", "cleanup-run")
T3_CONNECT_PAIR_PAUSED = "手机连接开启中，请在电脑上用同一个 T3 账号经 T3 Connect 连接"
SSH_FIELDS = ("ssh_alias", "ssh_name", "ssh_host", "ssh_port", "ssh_user")
PRIVACY_KEYS = ("ssh_keys", "git_credentials", "bridge", "api_keys")
PERSONAL_KEYS = ("desktop", "documents", "downloads", "pictures", "videos", "music", "recycle",
                 "temp", "recent", "clipboard", "browser_edge", "browser_chrome")
PRIVACY_SESSION_LIMIT = 20
CLEANUP_CONFIRM_TTL = 600


def cleanup_keys(value, allowed):
    if (not isinstance(value, list) or not 1 <= len(value) <= len(allowed)
            or any(not isinstance(k, str) or k not in allowed for k in value)
            or len(set(value)) != len(value)):
        raise PlatformError(400, "keys 必须为非空、不重复的清理类别列表，不支持 all")
    return value


def cleanup_fields(value, scan, allowed):
    fields = {"key", "label", "count", "bytes", "skipped", "note"} if scan else {"key", "removed", "failed", "note"}
    numbers = ("count", "bytes") if scan else ("removed", "failed")
    if not isinstance(value, list) or len(value) > len(allowed):
        raise PlatformError(400, "清理结果无效")
    seen = set()
    for item in value:
        if (not isinstance(item, dict) or set(item) != fields or not isinstance(item.get("key"), str)
                or item["key"] not in allowed or item["key"] in seen
                or any(type(item[k]) is not int or not 0 <= item[k] <= 2**63-1 for k in numbers)
                or any(not isinstance(item[k], str) or len(item[k]) > 80 for k in (("label", "note") if scan else ("note",)))
                or scan and type(item["skipped"]) is not bool):
            raise PlatformError(400, "清理结果字段无效")
        seen.add(item["key"])
    return value


def cleanup_view(row):
    return json.loads(row["cleanup"] or "{}")


def cleanup_save(con, peer, value):
    con.execute("UPDATE devices SET cleanup=? WHERE id=?", (json.dumps(value, ensure_ascii=False), peer))


def valid_cleanup_sid(value):
    if not isinstance(value, str) or not re.fullmatch(r"S-1-[0-9]{1,15}(?:-[0-9]{1,10}){1,15}", value):
        return False
    authority, *parts = [int(part) for part in value.split("-")[2:]]
    return authority < 2**48 and all(part < 2**32 for part in parts)


@contextmanager
def cleanup_assignment(peer, changing_lease):
    if not changing_lease:
        yield
        return
    with STATE_LOCK:
        with closing(db()) as con, con:
            value = cleanup_view(get_device(peer))
            value["epoch"] = secrets.token_hex(16)
            cleanup_save(con, peer, value)
        job = T3_JOBS.get(peer, {})
        if job.get("action") in ("cleanup-scan", "privacy-scan"):
            job.update(state="failed", msg="设备已安排交付，请重新扫描")
        CLEANUP_ASSIGNMENTS.add(peer)
    try:
        yield
    finally:
        with STATE_LOCK:
            CLEANUP_ASSIGNMENTS.remove(peer)


def require_cleanup_available(peer):
    if peer in CLEANUP_ASSIGNMENTS:
        raise PlatformError(409, "设备正在交接租约，请重新扫描")


def require_device_ref(row, body):
    if "ref" in body and body["ref"] != row["ref"]:
        raise PlatformError(409, "设备与客服台机位不一致", code="device_ref_mismatch")


def require_confirmation(b, row):
    if b.get("confirm") is not True or not isinstance(b.get("privacy_lease"), str) or not b["privacy_lease"]:
        raise PlatformError(400, "请确认操作并提供 privacy_lease")
    if b["privacy_lease"] != row["privacy_lease"]:
        raise PlatformError(409, "租约代次已改变，请重新扫描并确认")


def privacy_sessions(value):
    if not isinstance(value, list):
        return [], 1
    result = []
    dropped = max(0, len(value) - PRIVACY_SESSION_LIMIT)
    now = int(time.time() * 1000)
    for entry in value[:PRIVACY_SESSION_LIMIT]:
        try:
            if not isinstance(entry, dict):
                raise PlatformError(400, "连接记录无效")
            session, lease, peer = (text_field(entry, k, limit=64) for k in ("session", "lease", "peer_id"))
            auth = entry.get("auth")
            start, end = entry.get("start_ms"), entry.get("end_ms")
            if (not re.fullmatch(r"[0-9a-f]{32}", session) or not re.fullmatch(r"[0-9a-f]{32}", lease)
                    or auth not in ("customer", "staff", "link", "unknown")
                    or type(start) is not int or not 0 < start <= now + 300000
                    or end is not None and (type(end) is not int or not start <= end <= now + 300000)):
                raise PlatformError(400, "连接记录字段无效")
            ticket = text_field(entry, "ticket", False, 12)
            if ticket and (auth != "link" or not re.fullmatch(r"[A-Za-z0-9+/]{12}", ticket)):
                raise PlatformError(400, "连接票据标识无效")
            result.append((session, lease, peer, auth, start, end, ticket))
        except PlatformError:
            dropped += 1
    return result, dropped


def store_privacy_sessions(con, row, entries):
    for session, lease, peer, auth, start, end, ticket in entries:
        if not active_lease(row) or not row["privacy_lease"] or lease != row["privacy_lease"]:
            continue
        # Peer IDs and account names supplied by the remote peer are not account authentication.
        # Only the host's one-time-password proof can be mapped to a known issuing staff member.
        kind, who = "customer", "未识别的登录方式"
        if auth == "link":
            issuer = con.execute("SELECT by FROM tickets WHERE device=? AND substr(otp_h1,1,12)=?",
                                 (row["id"], ticket)).fetchone() if ticket else None
            kind, who = "link", "一次性链接" + (f"（{issuer['by']}）" if issuer else "")
        elif auth == "customer":
            who = "客户账号密码"
        elif auth == "staff":
            kind, who = "staff", "调试密码登录"
        con.execute("""INSERT INTO privacy_sessions
            (device, lease, customer, session, peer_id, auth, kind, who, start_ms, end_ms)
            VALUES (?,?,?,?,?,?,?,?,?,?) ON CONFLICT(device,lease,session) DO UPDATE SET
            end_ms=COALESCE(privacy_sessions.end_ms, excluded.end_ms)
            WHERE privacy_sessions.start_ms=excluded.start_ms AND privacy_sessions.peer_id=excluded.peer_id""",
                    (row["id"], lease, row["customer"], session, peer, auth, kind, who, start, end))


def validate_t3_manifest(value):
    if (not isinstance(value, dict) or not isinstance(value.get("version"), str)
            or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", value["version"])
            or not isinstance(value.get("sha256"), str)
            or not re.fullmatch(r"[0-9a-fA-F]{64}", value["sha256"])
            or type(value.get("size")) is not int or not 0 < value["size"] <= MAX_HOST_SIZE
            or not client_url(value.get("url"))):
        raise PlatformError(400, "T3 Code 清单无效")
    return {k: value[k].lower() if k == "sha256" else value[k]
            for k in ("version", "sha256", "size", "url")}


def t3_manifest():
    try:
        return validate_t3_manifest(json.loads((Path(UPDATES) / "t3.json").read_text(encoding="utf-8")))
    except (OSError, ValueError, PlatformError):
        return None


def require_same_t3_version(version, other, kind):
    """T3 Code refuses to work when the desktop app and the cloud PC's server differ in version."""
    if other is not None and other["version"] != version:
        raise PlatformError(409, f"已发布的 T3 Code {kind}是 {other['version']}，两者必须同版本；"
                                 "用 publish-t3-pair 同时发布云电脑版和桌面版")


def publish_t3(version, sha256, size, url, pair=False):
    manifest = validate_t3_manifest({"version": version, "sha256": sha256, "size": size, "url": url})
    if not pair:
        require_same_t3_version(manifest["version"], t3_desktop_manifest(), "桌面版")
    Path(UPDATES).mkdir(parents=True, exist_ok=True)
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=UPDATES, delete=False) as dest:
            temporary = Path(dest.name)
            json.dump(manifest, dest)
            dest.flush()
            os.fsync(dest.fileno())
        os.replace(temporary, Path(UPDATES) / "t3.json")
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)
    return manifest


def validate_t3_desktop_manifest(value):
    manifest = validate_t3_manifest(value)
    if manifest["size"] > 1024 ** 3:
        raise PlatformError(400, "T3 Code 桌面版清单无效")
    return manifest


def t3_desktop_manifest():
    try:
        return validate_t3_desktop_manifest(json.loads((Path(UPDATES) / "t3-desktop.json").read_text(encoding="utf-8")))
    except (OSError, ValueError, PlatformError):
        return None


def publish_t3_desktop(version, sha256, size, url, pair=False):
    manifest = validate_t3_desktop_manifest({"version": version, "sha256": sha256, "size": size, "url": url})
    if not pair:
        require_same_t3_version(manifest["version"], t3_manifest(), "云电脑版")
    Path(UPDATES).mkdir(parents=True, exist_ok=True)
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=UPDATES, delete=False) as dest:
            temporary = Path(dest.name)
            json.dump(manifest, dest)
            dest.flush()
            os.fsync(dest.fileno())
        os.replace(temporary, Path(UPDATES) / "t3-desktop.json")
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)
    return manifest


def t3_summary(peer, job):
    with closing(db()) as con, con:
        con.execute("""UPDATE devices SET
            t3_version=CASE WHEN ?<>'' THEN ? ELSE t3_version END,
            t3_ip=CASE WHEN ?<>'' THEN ? ELSE t3_ip END, t3_port=?, t3_state=?, t3_at=? WHERE id=?""",
                    (job["version"], job["version"], job["ip"], job["ip"], job["port"], job["state"], time.time(), peer))


def t3_assigned(con, row, customer, handover=False):
    if row["t3_owner"] == customer:
        return
    t3_cancel_privacy(row)
    con.execute("UPDATE devices SET t3_owner=? WHERE id=?", (customer, row["id"]))


def t3_cancel_privacy(row):
    job = T3_JOBS.get(row["id"])
    if job and job["state"] in ("queued", "running"):
        job.update(state="failed", step="", msg="租约交接，密钥任务已取消")
        job.pop("sealed", None)


def t3_prepare_assignment(peer, customer, expire="", until=None, handover=False):
    # Called outside assignment/LAN functions, before they can publish a new owner.
    assignment_until(expire, until)
    if not customer:
        raise PlatformError(400, "assigned 需要 customer")
    with STATE_LOCK:
        row = get_device(peer)
        if row["revoked"]:
            raise PlatformError(409, "设备已解绑，请重新绑定")
        if row["customer"] == customer and active_lease(row):
            return
        t3_cancel_privacy(row)


def prune_t3_requests(now):
    for peer, timestamps in list(T3_REQUESTS.items()):
        current = [at for at in timestamps if now - at < 60]
        if current:
            T3_REQUESTS[peer] = current
        else:
            del T3_REQUESTS[peer]


def t3_peers(nodes, row):
    peers = set()
    for node in nodes:
        if (node.get("name") == cloudpc_node_name(row["id"])
                or (node.get("user") or {}).get("name") != hs_user_name(row["customer"])):
            continue
        for value in node.get("ipAddresses") or []:
            try:
                ip = ipaddress.IPv4Address(value)
                if ip in ipaddress.IPv4Network("100.88.0.0/16"):
                    peers.add(str(ip))
            except (ValueError, TypeError):
                continue
    return sorted(peers)


def expire_t3():
    # Call with STATE_LOCK held; all tasks, including queued downloads, share this deadline.
    now = time.time()
    prune_t3_requests(now)
    for peer, job in list(T3_JOBS.items()):
        try:
            row = get_device(peer)
        except PlatformError as error:
            if error.status != 404:
                raise
            del T3_JOBS[peer]
            continue
        if job["state"] != "failed" and (job["state"] in ("queued", "running") and now - job["created"] >= 900
                or row["customer"] != job["owner"] or row["token_hash"] != job["token_hash"]
                or row["privacy_lease"] != job.get("privacy_lease")
                or not active_lease(row)):
            job.update(state="failed", step="", msg="任务超时或设备授权已失效")
            job.pop("sealed", None)
            job.pop("scanned_keys", None)
            if not job["action"].startswith(("privacy-", "cleanup-")):
                t3_summary(peer, job)


def heartbeat_t3(row):
    expire_t3()
    job = T3_JOBS.get(row["id"])
    if not job or job["state"] not in ("queued", "running") or row["os"] == "macos":
        if active_lease(row) and row["os"] != "macos" and os.environ.get("ZHIDIE_T3_NARROW") == "1":
            return {"peers": t3_peers(optional_nodes(), row)}, bool(row["privacy_job"])
        return None, bool(row["privacy_job"])
    if job["state"] == "queued":
        if job["action"] == "install":
            if sum(j["action"] == "install" and j["state"] == "running" for j in T3_JOBS.values()) >= 2:
                return None, True
        job.update(state="running", step="准备")
    result = {k: job[k] for k in ("job", "action", "pk", "version", "url", "sha256", "size")}
    result["expires_in"] = max(0, int(job["created"] + 900 - time.time()))
    if "peers" in job:
        result["peers"] = t3_peers(optional_nodes(), row)
    for key in ("bridge_ip", "bridge_port", *SSH_FIELDS, "keys", "privacy_lease", "cleanup_sid", "scan_id"):
        if key in job:
            result[key] = job[key]
    return result, True


def t3_bridge_target(b):
    """The controller PC's LAN address for bridge-on; ownership is checked against the nodes later."""
    bridge_ip, port = text_field(b, "bridge_ip", limit=15), b.get("bridge_port")
    try:
        valid_ip = ipaddress.ip_address(bridge_ip) in ipaddress.ip_network("100.88.0.0/16")
    except ValueError:
        valid_ip = False
    if not valid_ip or type(port) is not int or port != 3774:
        raise PlatformError(400, "bridge_ip 或 bridge_port 无效")
    return {"bridge_ip": bridge_ip, "bridge_port": port}


SSH_NAME_FORBIDDEN = set("\"'`$;&|<>*?(){}[]!#%^\\/~=,")


def t3_ssh_target(b, action):
    """Mirrors zhidie_t3.rs: nothing that ssh_config, a path, a command line or a title could
    read as anything else. ssh-add-target carries the whole target, the others only the alias."""
    alias = text_field(b, "ssh_alias", limit=32)
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,31}", alias):
        raise PlatformError(400, "ssh_alias 无效")
    if action != "ssh-add-target":
        return {"ssh_alias": alias}
    name, host, user, port = (b.get("ssh_name"), b.get("ssh_host"), b.get("ssh_user"), b.get("ssh_port"))
    if not all(isinstance(v, str) for v in (name, host, user)) or type(port) is not int:
        raise PlatformError(400, "服务器参数无效")
    valid_name = (1 <= len(name) <= 40 and not name.startswith("-")
                  and all(c.isprintable() and not c.isspace() and c not in SSH_NAME_FORBIDDEN for c in name))
    try:
        ipaddress.ip_address(host)
        valid_host = True
    except ValueError:
        valid_host = 1 <= len(host) <= 253 and all(
            re.fullmatch(r"[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?", label) for label in host.split("."))
    valid_host = valid_host and "%" not in host and all(c.isprintable() and not c.isspace() for c in host)
    valid_user = bool(re.fullmatch(r"[A-Za-z0-9._][A-Za-z0-9._-]{0,31}", user))
    if not (valid_name and valid_host and valid_user and 1 <= port <= 65535):
        raise PlatformError(400, "服务器参数无效")
    return {"ssh_alias": alias, "ssh_name": name, "ssh_host": host, "ssh_port": port, "ssh_user": user}


def own_lan_address(nodes, row, username, ip):
    """ip belongs to one of this account's own LAN nodes other than the cloud PC itself, so a
    cloud PC can only ever be pointed at its customer's machines."""
    return any(n.get("name") != cloudpc_node_name(row["id"])
               and (n.get("user") or {}).get("name") == hs_user_name(username)
               and ip in (n.get("ipAddresses") or []) for n in nodes)


def cloudpc_hosts():
    try:
        with open(CLOUDPC_HOSTS_FILE, encoding="utf-8") as f:
            return json.load(f)
    except (OSError, ValueError):
        return CLOUDPC_HOSTS_DEFAULT


def db():
    con = sqlite3.connect(DB, timeout=10)
    con.row_factory = sqlite3.Row
    con.executescript("""
    CREATE TABLE IF NOT EXISTS codes (code_hash TEXT PRIMARY KEY, uses_left INTEGER, expires REAL, created REAL);
    CREATE TABLE IF NOT EXISTS pending_customer_passwords (username TEXT PRIMARY KEY, user_id INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS customer_password_completions (username TEXT PRIMARY KEY, user_id INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS customer_password_generations (username TEXT PRIMARY KEY, generation TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS customer_password_state (username TEXT PRIMARY KEY,
      changed_at INTEGER NOT NULL, change_required INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS staff_accounts (owner TEXT PRIMARY KEY, username TEXT NOT NULL UNIQUE,
      role TEXT, disabled INTEGER NOT NULL, updated_at REAL NOT NULL, rdapi_user_id INTEGER);
    CREATE TABLE IF NOT EXISTS staff_address_book_entries (device TEXT NOT NULL, user_id INTEGER NOT NULL,
      marker TEXT NOT NULL, row_id INTEGER, PRIMARY KEY(device, user_id));
    CREATE TABLE IF NOT EXISTS devices (id TEXT PRIMARY KEY, name TEXT, hostname TEXT, uuid TEXT,
      hash TEXT, token_hash TEXT, customer TEXT DEFAULT '', expire TEXT DEFAULT '',
      rotate INTEGER DEFAULT 0, revoked INTEGER DEFAULT 0, last_seen REAL, last_ip TEXT, enrolled REAL);
    CREATE TABLE IF NOT EXISTS tickets (ticket_hash TEXT PRIMARY KEY, device TEXT, by TEXT,
      created REAL, expires REAL, delivered_at REAL, used_at REAL);
    CREATE INDEX IF NOT EXISTS tickets_device ON tickets(device);
    CREATE TABLE IF NOT EXISTS nonces (device TEXT NOT NULL, nonce TEXT NOT NULL, ts INTEGER NOT NULL,
      PRIMARY KEY (device, nonce));
    CREATE INDEX IF NOT EXISTS nonces_ts ON nonces(ts);
    CREATE TABLE IF NOT EXISTS connection_grants (device TEXT NOT NULL, lease TEXT NOT NULL,
      account TEXT NOT NULL, role TEXT NOT NULL, h1 TEXT NOT NULL, until REAL NOT NULL, support TEXT NOT NULL,
      PRIMARY KEY(device, h1));
    CREATE INDEX IF NOT EXISTS connection_grants_until ON connection_grants(until);
    CREATE TABLE IF NOT EXISTS vm_connection_grants (device TEXT NOT NULL, lease TEXT NOT NULL,
      account TEXT NOT NULL, role TEXT NOT NULL, h1 TEXT NOT NULL, until REAL NOT NULL, support TEXT NOT NULL,
      ref TEXT NOT NULL, used INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(device, h1));
    CREATE INDEX IF NOT EXISTS vm_connection_grants_until ON vm_connection_grants(until);
    CREATE TABLE IF NOT EXISTS staff_connections (
      session_hash TEXT PRIMARY KEY, device TEXT NOT NULL, lease TEXT NOT NULL,
      account TEXT NOT NULL, support TEXT NOT NULL, until REAL NOT NULL);
    CREATE INDEX IF NOT EXISTS staff_connections_account ON staff_connections(account);
    CREATE TABLE IF NOT EXISTS sync_jobs (device TEXT NOT NULL, kind TEXT NOT NULL,
      arg TEXT NOT NULL DEFAULT '', seq INTEGER NOT NULL DEFAULT 1,
      attempts INTEGER NOT NULL DEFAULT 0, next_at REAL NOT NULL, last_error TEXT NOT NULL DEFAULT '',
      created REAL NOT NULL, updated REAL NOT NULL, PRIMARY KEY (device, kind, arg));
    CREATE INDEX IF NOT EXISTS sync_jobs_next_at ON sync_jobs(next_at);
    CREATE TABLE IF NOT EXISTS privacy_sessions (device TEXT NOT NULL, lease TEXT NOT NULL,
      customer TEXT NOT NULL, session TEXT NOT NULL, peer_id TEXT NOT NULL, auth TEXT NOT NULL,
      kind TEXT NOT NULL, who TEXT NOT NULL, start_ms INTEGER NOT NULL, end_ms INTEGER,
      PRIMARY KEY(device,lease,session));
    """)
    with STATE_LOCK, con:
        if any(r["name"] == "generation" for r in con.execute("PRAGMA table_info(customer_password_completions)")):
            con.execute("""INSERT OR REPLACE INTO customer_password_generations
                SELECT username, generation FROM customer_password_completions WHERE generation<>''""")
            con.execute("ALTER TABLE customer_password_completions DROP COLUMN generation")
        # Older programs still replace the two-column receipt after setting a password.
        con.execute("""CREATE TRIGGER IF NOT EXISTS invalidate_customer_password_generation
            AFTER INSERT ON customer_password_completions
            BEGIN DELETE FROM customer_password_generations WHERE username=NEW.username; END""")
        for table, additions in {
            "codes": {"ref": "TEXT DEFAULT ''"},
            "tickets": {"otp_h1": "TEXT DEFAULT ''", "salt": "TEXT DEFAULT ''", "lease_generation": "TEXT DEFAULT ''"},
            "staff_accounts": {"rdapi_user_id": "INTEGER"},
            "devices": {"ref": "TEXT DEFAULT ''", "lease_until": "REAL DEFAULT 0",
                        "key_pub": "TEXT DEFAULT ''", "enroll_code_hash": "TEXT DEFAULT ''",
                        "enroll_at": "REAL DEFAULT 0",
                        "kick": "INTEGER DEFAULT 0", "salt": "TEXT DEFAULT ''",
                        "support_allow": "INTEGER DEFAULT 1", "debug_h1": "TEXT DEFAULT ''",
                        "metrics": "TEXT DEFAULT '{}'", "metrics_at": "REAL DEFAULT 0",
                        "build": "INTEGER DEFAULT 0", "os": "TEXT DEFAULT 'windows'",
                        "arch": "TEXT DEFAULT 'x64'", "machine": "TEXT DEFAULT ''",
                        "channel": "TEXT NOT NULL DEFAULT 'stable'",
                        "hostmon": "TEXT DEFAULT ''", "hostmon_sha": "TEXT DEFAULT ''",
                        "hostmon_state": "TEXT DEFAULT ''",
                        "t3_version": "TEXT DEFAULT ''", "t3_ip": "TEXT DEFAULT ''",
                        "t3_port": "INTEGER DEFAULT 0", "t3_state": "TEXT DEFAULT ''",
                        "t3_at": "REAL DEFAULT 0", "t3_owner": "TEXT DEFAULT ''",
                        "privacy_lease": "TEXT DEFAULT ''",
                        "privacy_job": "TEXT DEFAULT ''", "t3_connect_active": "INTEGER DEFAULT 0",
                        "t3_connect_lease": "TEXT DEFAULT ''",
                        "cleanup": "TEXT DEFAULT '{}'", "managed_auth": "INTEGER DEFAULT 0",
                        "cleanup_capable": "INTEGER DEFAULT 0", "lease_started_at": "REAL"},
        }.items():
            columns = {r["name"] for r in con.execute(f"PRAGMA table_info({table})")}
            for name, definition in additions.items():
                if name not in columns:
                    con.execute(f"ALTER TABLE {table} ADD COLUMN {name} {definition}")
                    if table == "devices" and name == "t3_owner":
                        con.execute("UPDATE devices SET t3_owner=customer WHERE customer<>''")
        if any(r["name"] == "ref" for r in con.execute("PRAGMA table_info(connection_grants)")):
            # A rolled-back platform uses positional inserts and cannot verify slot-bound grants.
            con.execute("DELETE FROM connection_grants WHERE ref<>''")
            con.execute("ALTER TABLE connection_grants DROP COLUMN ref")
        # Keep assignment/LAN transactions intact; a lease boundary invalidates the reporting epoch.
        trigger = con.execute("SELECT sql FROM sqlite_master WHERE type='trigger' AND name='privacy_lease_boundary'").fetchone()
        if trigger and "NEW.lease_until=0" not in trigger["sql"]:
            con.execute("DROP TRIGGER privacy_lease_boundary")
        con.execute("""CREATE TRIGGER IF NOT EXISTS privacy_lease_boundary
            AFTER UPDATE OF customer, expire, revoked, lease_until ON devices
            WHEN NEW.customer<>OLD.customer OR (NEW.expire='expired')<>(OLD.expire='expired')
              OR NEW.revoked<>OLD.revoked
              OR (OLD.lease_until>0 AND OLD.lease_until<=(julianday('now')-2440587.5)*86400
                  AND (NEW.lease_until=0 OR NEW.lease_until>OLD.lease_until))
            BEGIN UPDATE devices SET privacy_lease=lower(hex(randomblob(16))) WHERE id=NEW.id; END""")
        con.execute("UPDATE devices SET privacy_lease=lower(hex(randomblob(16))) WHERE privacy_lease=''")
        con.execute("""CREATE TRIGGER IF NOT EXISTS lease_start_boundary
            AFTER UPDATE OF customer, expire, lease_until ON devices
            WHEN NEW.customer<>OLD.customer OR (NEW.customer<>'' AND NEW.expire<>'expired'
              AND (OLD.expire='expired' OR (OLD.lease_until>0 AND OLD.lease_until<=(julianday('now')-2440587.5)*86400))
              AND (NEW.lease_until=0 OR NEW.lease_until>(julianday('now')-2440587.5)*86400))
            BEGIN UPDATE devices SET lease_started_at=CASE WHEN NEW.customer<>''
                THEN (julianday('now')-2440587.5)*86400 END WHERE id=NEW.id; END""")
        legacy_cleanup = con.execute("SELECT sql FROM sqlite_master WHERE type='trigger' AND name='cleanup_lease_boundary'").fetchone()
        if legacy_cleanup and "t3_wipe" in legacy_cleanup["sql"]:
            con.execute("DROP TRIGGER cleanup_lease_boundary")
            con.execute("UPDATE devices SET t3_wipe=0, cleanup=json_remove(cleanup, '$.scan', '$.run')")
        con.execute("""CREATE TRIGGER IF NOT EXISTS cleanup_lease_boundary AFTER UPDATE OF privacy_lease ON devices
            WHEN NEW.privacy_lease<>OLD.privacy_lease
            BEGIN UPDATE devices SET privacy_job='' WHERE id=NEW.id; END""")
    return con


def h(s):
    return hashlib.sha256(s.encode()).hexdigest()


def valid_device_id(value):
    return isinstance(value, str) and re.fullmatch(r"(?:[0-9]{1,10}|[A-Za-z][A-Za-z0-9_-]{5,15})", value) is not None


# ---------------- rustdesk-api admin ----------------
class PlatformError(Exception):
    def __init__(self, status, message, **details):
        super().__init__(message)
        self.status = status
        self.details = details


def device_crypto():
    # Keep CLI imports light, but require this before accepting any HTTP requests.
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey
    return Ed25519PublicKey


def clean_metrics(value):
    if not isinstance(value, dict):
        return {}
    v = value.get("active_sessions")
    if isinstance(v, bool) or not isinstance(v, (int, float)):
        return {}
    if isinstance(v, float) and not math.isfinite(v):
        return {}
    return {"active_sessions": int(max(0, min(1000000, v)))}


def reported_build(value):
    return min(value, MAX_BUILD) if type(value) is int and value >= 0 else None


def hostmon_payload(value):
    if not isinstance(value, dict) or type(value.get("v")) is not int:
        raise PlatformError(400, "hostmon.v 必须为整数")
    for key, limit in (("agent", 256 * 1024), ("config", 8 * 1024), ("headers", 8 * 1024)):
        field = value.get(key)
        if not isinstance(field, str):
            raise PlatformError(400, f"hostmon.{key} 必须为字符串")
        try:
            size = len(field.encode("utf-8"))
        except UnicodeError:
            raise PlatformError(400, f"hostmon.{key} 必须为有效 UTF-8") from None
        if size > limit:
            raise PlatformError(400, f"hostmon.{key} 最多 {limit} 字节")
    return {key: value[key] for key in ("v", "agent", "config", "headers")}


def update_channel(channel):
    if channel not in ("test", "stable"):
        raise PlatformError(400, "channel 必须为 test 或 stable")
    return channel


def update_arch(arch):
    if arch not in ("x64", "arm64"):
        raise PlatformError(400, "arch 必须为 x64 或 arm64")
    return arch


def host_manifest_path(channel, arch="x64"):
    suffix = "-arm64" if update_arch(arch) == "arm64" else ""
    return Path(UPDATES) / (("host-test" if update_channel(channel) == "test" else "host") + suffix + ".json")


def host_manifest(channel="stable", arch="x64"):
    try:
        with open(host_manifest_path(channel, arch), encoding="utf-8") as f:
            manifest = json.load(f)
        if not isinstance(manifest, dict):
            raise ValueError("manifest must be an object")
        if (arch == "arm64" and manifest.get("arch") != "arm64"
                or arch == "x64" and "arch" in manifest):
            raise ValueError("host manifest architecture mismatch")
        build, size, name = manifest.get("build"), manifest.get("size"), manifest.get("file")
        digest, notes = manifest.get("sha256"), manifest.get("notes", "")
        if (type(build) is not int or not 0 < build <= MAX_BUILD or type(size) is not int
                or not 0 < size <= MAX_HOST_SIZE or not isinstance(name, str)
                or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]*\.exe", name)
                or not isinstance(digest, str) or not re.fullmatch(r"[0-9a-fA-F]{64}", digest)
                or not isinstance(notes, str) or len(notes) > 8192):
            raise ValueError("invalid host manifest")
        installer = Path(UPDATES) / name
        if installer.is_symlink() or not installer.is_file() or installer.stat().st_size != size:
            raise ValueError("host installer missing or size mismatch")
        url, rollout = manifest.get("url", ""), manifest.get("rollout")
        if not isinstance(url, str) or (url and not client_url(url)):
            raise ValueError("invalid host download URL")
        if rollout is not None:
            if (not client_url(url) or not isinstance(rollout, dict) or rollout.get("phase") not in ("canary", "batches")
                    or not isinstance(rollout.get("canary"), str)
                    or type(rollout.get("batch")) is not int or rollout["batch"] <= 0
                    or type(rollout.get("paused")) is not bool or not isinstance(rollout.get("reason"), str)
                    or type(rollout.get("resumed_at", 0)) not in (int, float)
                    or not math.isfinite(rollout.get("resumed_at", 0)) or rollout.get("resumed_at", 0) < 0
                    or not isinstance(rollout.get("devices"), dict)):
                raise ValueError("invalid host rollout")
            for peer, entry in rollout["devices"].items():
                if (not isinstance(entry, dict) or entry.get("state") not in ("offered", "done", "stalled")
                        or type(entry.get("offered_at")) not in (int, float)
                        or not math.isfinite(entry["offered_at"]) or entry["offered_at"] < 0):
                    raise ValueError("invalid host rollout device")
        result = {"build": build, "file": name, "sha256": digest.lower(), "size": size,
                  "notes": notes, "url": url, "rollout": rollout}
        if arch == "arm64":
            result["arch"] = arch
        if "signed" in manifest:
            result["signed"] = validate_host_envelope(json.dumps(manifest["signed"]).encode("utf-8"), result, arch=arch)
        return result
    except FileNotFoundError:
        return None
    except (OSError, ValueError, UnicodeError, PlatformError):
        sys.stderr.write("host update: invalid release manifest or installer\n")
        return None


@contextmanager
def host_state_lock():
    # Share one process/file lock for host and client manifests to avoid lock ordering.
    directory = Path(UPDATES)
    directory.mkdir(parents=True, exist_ok=True)
    with open(directory / "host.lock", "a+b") as lock:
        if os.name == "nt":
            import msvcrt
            if not os.fstat(lock.fileno()).st_size:
                lock.write(b"\0")
                lock.flush()
            lock.seek(0)
            msvcrt.locking(lock.fileno(), msvcrt.LK_LOCK, 1)
        else:
            import fcntl
            fcntl.flock(lock, fcntl.LOCK_EX)
        try:
            with STATE_LOCK:
                yield
        finally:
            if os.name == "nt":
                lock.seek(0)
                msvcrt.locking(lock.fileno(), msvcrt.LK_UNLCK, 1)
            else:
                fcntl.flock(lock, fcntl.LOCK_UN)


def save_host_manifest(manifest, channel="stable", arch="x64"):
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=UPDATES, delete=False) as dest:
            temporary = Path(dest.name)
            json.dump(manifest, dest, ensure_ascii=False)
            dest.flush()
            os.fsync(dest.fileno())
        os.replace(temporary, host_manifest_path(channel, arch))
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


def check_host_url(url, size):
    try:
        with urllib.request.urlopen(urllib.request.Request(url, method="HEAD"), timeout=30) as response:
            if (not 200 <= response.status < 300 or response.geturl() != url
                    or int(response.headers.get("Content-Length", "-1")) != size):
                raise ValueError("HTTP status, redirect or total size mismatch")
    except (OSError, ValueError) as error:
        raise PlatformError(400, f"静态下载 URL 检查失败：{error}") from None


def upload_host(installer, name, size, sha256):
    if not re.fullmatch(r"ZhidieHost-[A-Za-z0-9._-]{1,64}\.exe", name):
        raise PlatformError(400, "静态下载文件名无效")
    try:
        with open(installer, "rb") as source:
            result = subprocess.run(
                ["ssh", "-i", HOST_DL_KEY, "-o", "BatchMode=yes", "-o",
                 "UserKnownHostsFile=" + HOST_DL_KNOWN_HOSTS, "-o", "StrictHostKeyChecking=yes",
                 HOST_DL_TARGET, "put", name],
                stdin=source, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=1800)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise PlatformError(502, f"静态下载上传失败：{error}") from None
    if result.returncode == 3:
        sys.stderr.write(f"warning: {name} already exists; requiring URL size check\n")
        return False
    meanings = {2: "bad name", 4: "size 0 or >400 MB", 255: "ssh failed"}
    if result.returncode != 0:
        raise PlatformError(502, "静态下载上传失败：" + meanings.get(result.returncode, f"exit {result.returncode}"))
    if result.stdout.strip() != f"ok {name} {size} {sha256}".encode("ascii"):
        raise PlatformError(502, "静态下载上传回执的文件名、大小或 SHA256 不匹配")
    return True


def rollout_rows(peers=None):
    with closing(db()) as con:
        columns = "SELECT id, build, os, revoked, last_seen, channel, arch, machine FROM devices"
        if peers is None:
            return {r["id"]: r for r in con.execute(columns + " ORDER BY id")}
        return {peer: row for peer in peers
                if (row := con.execute(columns + " WHERE id=?", (peer,)).fetchone()) is not None}


def host_manifests(arch="x64"):
    return {channel: host_manifest(channel, arch) for channel in ("stable", "test")}


def effective_host_channel(row, manifests):
    stable, test = manifests["stable"], manifests["test"]
    return "test" if (row["channel"] == "test" and test is not None
                      and (stable is None or test["build"] >= stable["build"])) else "stable"


def current_host_arch():
    # Hosts ship for arm64 only: once a stable arm64 release exists it is the one people download and watch.
    path = host_manifest_path("stable", "arm64")
    return "arm64" if not path.is_symlink() and host_manifest("stable", "arm64") else "x64"


def host_target_arch(row):
    # Old hosts on ARM VMs report no machine and ignore signed arch, so newer native builds work.
    return "arm64" if row["arch"] == "arm64" or row["machine"] != "x64" else "x64"


def effective_host_arch(row, arm_manifests=None):
    arch = host_target_arch(row)
    if arch == "arm64" and row["arch"] != "arm64":
        manifests = host_manifests("arm64") if arm_manifests is None else arm_manifests
        if manifests[effective_host_channel(row, manifests)] is None:
            return "x64"
    return arch


def host_build_needed(row, build, arch="x64"):
    return row["build"] < build or row["build"] == build and row["arch"] != arch


def channel_rows(channel, manifests, rows, arch="x64", arm_manifests=None):
    if arm_manifests is None:
        arm_manifests = manifests if arch == "arm64" else host_manifests("arm64")
    return {peer: row for peer, row in rows.items()
            if effective_host_arch(row, arm_manifests) == arch and effective_host_channel(row, manifests) == channel}


def heartbeat_rollout_rows(manifests, peer, arch="x64", arm_manifests=None):
    if not any(manifests.values()):
        return {}
    rollouts = {channel: manifest["rollout"] for channel, manifest in manifests.items()
                if manifest and manifest.get("rollout")}
    peers = {peer}
    for rollout in rollouts.values():
        peers.update(rollout["devices"])
        peers.add(rollout["canary"])
    rows = rollout_rows(peers)
    for channel, rollout in rollouts.items():
        canary = rows.get(rollout["canary"])
        if rollout["phase"] == "canary" and (canary is None
                or effective_host_channel(canary, manifests) != channel
                or effective_host_arch(canary, manifests if arch == "arm64" else arm_manifests) != arch):
            return rollout_rows()
    return rows


def refresh_channel_rollout(channel, manifests, rows, now, arm_manifests=None):
    manifest = manifests[channel]
    arch = manifest.get("arch", "x64")
    active = channel_rows(channel, manifests, rows, arch, arm_manifests)
    rollout = manifest.get("rollout")
    if rollout:
        for peer in list(rollout["devices"]):
            if peer in rows and peer not in active:
                del rollout["devices"][peer]
        if rollout["phase"] == "canary" and rollout["canary"] not in active:
            rollout["canary"] = next((peer for peer, row in active.items()
                                      if eligible_host(row, manifest["build"], now, arch)), "")
    refresh_rollout(manifest, active, now)
    return active


def new_host_rollout(build, channel, manifests, canary, batch, arch="x64"):
    if type(batch) is not int or batch <= 0:
        raise PlatformError(400, "batch 必须为正整数")
    manifests = {**manifests, channel: {"build": build}}
    rows, now = channel_rows(channel, manifests, rollout_rows(), arch), time.time()
    eligible = [peer for peer, row in rows.items() if eligible_host(row, build, now, arch)]
    canary = eligible[0] if canary is None and eligible else canary
    if canary not in eligible:
        raise PlatformError(400, "canary 必须为本通道生效的在线、未解绑且需要升级的 Windows 设备")
    return {"phase": "canary", "canary": canary, "batch": batch,
            "paused": False, "reason": "", "devices": {}}


def eligible_host(row, build, now, arch="x64"):
    return (not row["revoked"] and row["os"] == "windows" and host_build_needed(row, build, arch)
            and bool(row["last_seen"]) and now - row["last_seen"] < 900)


def refresh_rollout(manifest, rows, now):
    rollout = manifest.get("rollout")
    if not rollout:
        return
    for peer, entry in rollout["devices"].items():
        row = rows.get(peer)
        if row is not None and row["build"] == manifest["build"] and row["arch"] == manifest.get("arch", "x64"):
            entry["state"] = "done"
        elif entry["state"] != "done" and now - max(
                entry["offered_at"], (row["last_seen"] or 0) if row is not None else 0,
                rollout.get("resumed_at", 0)) >= 600:
            entry["state"] = "stalled"
            if not rollout["paused"]:
                rollout["paused"], rollout["reason"] = True, f"{peer}: no heartbeat for 10 min after offer"
    canary = rows.get(rollout["canary"])
    if (canary is not None and canary["build"] == manifest["build"]
            and canary["arch"] == manifest.get("arch", "x64")):
        rollout["phase"] = "batches"


def host_update_offer(manifest, row, now):
    rollout = manifest.get("rollout")
    if not rollout or rollout["paused"] or not eligible_host(row, manifest["build"], now, manifest.get("arch", "x64")):
        return None
    entries = rollout["devices"]
    if row["id"] not in entries:
        if rollout["phase"] == "canary":
            if row["id"] != rollout["canary"]:
                return None
        elif sum(e["state"] != "done" for e in entries.values()) >= rollout["batch"]:
            return None
        entries[row["id"]] = {"state": "offered", "offered_at": now}
    if entries[row["id"]]["state"] != "offered":
        return None
    return {k: manifest[k] for k in ("build", "sha256", "size", "url")}


def update_status(resume=False, channel="stable", arch="x64"):
    update_channel(channel)
    update_arch(arch)
    with host_state_lock():
        manifests = host_manifests(arch)
        manifest = manifests[channel]
        if not manifest:
            return None
        before = json.dumps(manifest)
        rows, now = rollout_rows(), time.time()
        rows = refresh_channel_rollout(channel, manifests, rows, now)
        rollout = manifest.get("rollout")
        if resume and rollout:
            rollout.update(paused=False, reason="", resumed_at=now)
            for entry in rollout["devices"].values():
                if entry["state"] == "stalled":
                    entry["state"] = "offered"
        if json.dumps(manifest) != before:
            save_host_manifest(manifest, channel, arch)
        entries = rollout["devices"] if rollout else {}
        peers = sorted(set(entries) | {peer for peer, r in rows.items()
                                       if r["os"] == "windows" and not r["revoked"]})
        return {**manifest, **({"resume_hint":
            f"Rollout remains paused: {rollout['reason']}; run update-resume --channel {channel}"
            + (" --arch arm64" if arch == "arm64" else "")}
            if rollout and rollout["paused"] else {}), "devices": [{"id": peer, **entries.get(peer, {
            "state": "done" if peer in rows and rows[peer]["build"] == manifest["build"]
            and rows[peer]["arch"] == arch else "waiting",
            "offered_at": None})} for peer in peers]}


def publish_host(installer, build, notes="", url=None, canary=None, batch=5,
                 no_upload=False, skip_url_check=False, signed=None, channel="stable", *, version=None, arch="x64"):
    update_channel(channel)
    update_arch(arch)
    if type(build) is not int or not 0 < build <= MAX_BUILD:
        raise PlatformError(400, "build 必须为正整数")
    if not isinstance(notes, str) or len(notes) > 8192:
        raise PlatformError(400, "notes 最多 8192 字符")
    if Path(installer).suffix.lower() != ".exe":
        raise PlatformError(400, "请发布 Windows exe 安装包")
    template = HOST_ARM64_DL_TEMPLATE if arch == "arm64" else HOST_DL_TEMPLATE
    url = template.format(build=build) if url is None else url
    if not client_url(url):
        raise PlatformError(400, "下载 URL 必须为 fancr.top 或其子域的 HTTPS，无用户信息、端口、查询或片段")
    with host_state_lock():
        rollout = new_host_rollout(build, channel, host_manifests(arch), canary, batch, arch)
    temporary = None
    try:
        directory = Path(UPDATES)
        directory.mkdir(parents=True, exist_ok=True)
        digest, size = hashlib.sha256(), 0
        with open(installer, "rb") as source, tempfile.NamedTemporaryFile(dir=directory, delete=False) as dest:
            temporary = Path(dest.name)
            while chunk := source.read(64 * 1024):
                size += len(chunk)
                if size > MAX_HOST_UPLOAD_SIZE:
                    raise PlatformError(400, "安装包最大 400 MB")
                dest.write(chunk)
                digest.update(chunk)
            dest.flush()
            os.fsync(dest.fileno())
        if not size:
            raise PlatformError(400, "安装包不能为空")
        sha256 = digest.hexdigest()
        envelope = None
        if signed is not None:
            with open(signed, "rb") as source:
                envelope = validate_host_envelope(source.read(64 * 1024 + 1),
                    {"build": build, "url": url, "size": size, "sha256": sha256},
                    require_version=True, version=version, arch=arch)
        suffix = "-arm64" if arch == "arm64" else ""
        uploaded = no_upload or upload_host(temporary, f"ZhidieHost-{build}{suffix}.exe", size, sha256)
        if skip_url_check and uploaded:
            sys.stderr.write("warning: skipping static download URL check\n")
        else:
            check_host_url(url, size)
        name = f"host-{build}{suffix}-{sha256}.exe"
        os.replace(temporary, directory / name)
        temporary = None
        manifest = {"build": build, "file": name, "sha256": sha256, "size": size, "notes": notes,
                    "url": url, "rollout": rollout}
        if arch == "arm64":
            manifest["arch"] = arch
        if envelope is not None:
            manifest["signed"] = envelope
        with host_state_lock():
            manifest["rollout"] = new_host_rollout(build, channel, host_manifests(arch), canary, batch, arch)
            save_host_manifest(manifest, channel, arch)
        return manifest
    except OSError as e:
        raise PlatformError(500, f"发布失败：{e}") from None
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


def promote_host(canary=None, batch=5, arch="x64"):
    update_arch(arch)
    try:
        with host_state_lock():
            manifests = host_manifests(arch)
            test = manifests["test"]
            if test is None:
                raise PlatformError(404, "没有有效的 test 被控端清单")
            stable = manifests["stable"]
            if stable is not None and test["build"] <= stable["build"]:
                raise PlatformError(409, "test 版本不高于 stable，无需晋级")
            if not test.get("signed"):
                raise PlatformError(400, "正式版需要含版本号的被控端签名清单")
            validate_host_envelope(json.dumps(test["signed"]).encode(), test, require_version=True, arch=arch)
            digest = hashlib.sha256()
            with open(Path(UPDATES) / test["file"], "rb") as source:
                while chunk := source.read(64 * 1024):
                    digest.update(chunk)
            if digest.hexdigest() != test["sha256"]:
                raise PlatformError(400, "test 安装包 SHA256 不匹配")
            manifest = {**test, "rollout": new_host_rollout(test["build"], "stable", manifests, canary, batch, arch)}
            save_host_manifest(manifest, arch=arch)
            return manifest
    except OSError as error:
        raise PlatformError(500, f"被控端晋级失败：{error}") from None


def validate_host_envelope(encoded, expected, *, require_version=False, version=None, arch="x64"):
    update_arch(arch)
    try:
        if len(encoded) > 64 * 1024:
            raise ValueError("清单最大 64 KiB")
        envelope = json.loads(encoded)
        if (not isinstance(envelope, dict) or set(envelope) != {"data", "sig"}
                or not isinstance(envelope["data"], str) or not isinstance(envelope["sig"], str)
                or len(base64.b64decode(envelope["sig"], validate=True)) != 64):
            raise ValueError("清单外层或签名格式无效")
        data = json.loads(envelope["data"])
        if (not isinstance(data, dict) or arch == "arm64" and data.get("arch") != "arm64"
                or arch == "x64" and "arch" in data):
            raise ValueError("host 清单架构与发布参数不一致")
        if (not isinstance(data, dict) or data.get("kind") != "host"
                or type(data.get("build")) is not int or type(data.get("size")) is not int
                or any(data.get(k) != expected[k] for k in ("build", "url", "size", "sha256"))):
            raise ValueError("host 清单与安装包或发布参数不一致")
        if (require_version or "version" in data) and (not isinstance(data.get("version"), str)
                                  or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}", data["version"])):
            raise ValueError("host 版本号无效")
        if version is not None and data.get("version") != version:
            raise ValueError("host 版本号与发布参数不一致")
        envelope["data"].encode("utf-8")
        return envelope
    except (ValueError, TypeError, UnicodeError) as error:
        raise PlatformError(400, f"被控端签名清单无效：{error}") from None


def client_url(value):
    if not isinstance(value, str) or not value.startswith("https://"):
        return False
    try:
        parsed = urlsplit(value)
        host = parsed.hostname or ""
        return (bool(host) and (host == "fancr.top" or host.endswith(".fancr.top"))
                and parsed.netloc.lower() == host and parsed.port is None
                and parsed.username is None and parsed.password is None
                and not any(c in value for c in "?#\\")
                and not any(ord(c) <= 32 or ord(c) >= 127 for c in value))
    except ValueError:
        return False


def validate_client_manifest(encoded):
    try:
        if len(encoded) > 64 * 1024:
            raise ValueError("清单最大 64 KiB")
        envelope = json.loads(encoded)
        if (not isinstance(envelope, dict) or set(envelope) != {"data", "sig"}
                or not isinstance(envelope["data"], str) or not isinstance(envelope["sig"], str)
                or len(base64.b64decode(envelope["sig"], validate=True)) != 64):
            raise ValueError("清单外层或签名格式无效")
        data = json.loads(envelope["data"])
        if not isinstance(data, dict) or set(data) != {"build", "version", "sha256", "size", "url", "notes", "published"}:
            raise ValueError("清单字段无效")
        if (type(data["build"]) is not int or not 0 < data["build"] <= MAX_BUILD
                or not isinstance(data["version"], str)
                or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}", data["version"])
                or not isinstance(data["sha256"], str) or not re.fullmatch(r"[0-9a-fA-F]{64}", data["sha256"])
                or type(data["size"]) is not int or not 0 < data["size"] <= MAX_HOST_SIZE
                or not client_url(data["url"])
                or not isinstance(data["notes"], str) or len(data["notes"]) > 8192
                or type(data["published"]) is not int or not 0 <= data["published"] <= 2 ** 64 - 1):
            raise ValueError("清单字段类型或取值无效")
        envelope["data"].encode("utf-8")
        return envelope
    except (ValueError, TypeError, UnicodeError) as error:
        raise PlatformError(400, f"客户端清单无效：{error}") from None


def verified_client_manifest(encoded):
    manifest = validate_client_manifest(encoded)
    crypto = device_crypto()
    from cryptography.exceptions import InvalidSignature
    try:
        key = crypto.from_public_bytes(base64.b64decode(CLIENT_UPDATE_KEY, validate=True))
        key.verify(base64.b64decode(manifest["sig"], validate=True), manifest["data"].encode("utf-8"))
    except (ValueError, InvalidSignature):
        raise PlatformError(400, "客户端清单验签失败") from None
    return manifest


def stable_client_download():
    path = client_manifest_path("stable")
    try:
        if not client_manifest_symlink(path):
            with path.open("rb") as source:
                manifest = verified_client_manifest(source.read(64 * 1024 + 1))
            return json.loads(manifest["data"])["url"]
    except (OSError, PlatformError):
        pass
    return ""


def client_manifest_path(channel, arch="x64"):
    update_arch(arch)
    directory = Path(UPDATES) / "client"
    if update_channel(channel) == "test":
        directory /= "test"
    if arch == "arm64":
        directory /= "arm64"
    return directory / "latest.json"


def client_manifest_symlink(path):
    return (path.is_symlink() or path.parent.is_symlink() or (Path(UPDATES) / "client").is_symlink()
            or path.parent.name == "arm64" and path.parent.parent.is_symlink())


def promote_client(arch="x64"):
    path = client_manifest_path("test", arch)
    if client_manifest_symlink(path) or not path.is_file():
        raise PlatformError(404, "没有有效的 test 客户端清单")
    return publish_client(path, arch=arch, require_newer=True)


def publish_client(manifest, channel="stable", *, require_newer=False, arch="x64"):
    path = client_manifest_path(channel, arch)
    temporary = None
    try:
        with open(manifest, "rb") as source:
            encoded = source.read(64 * 1024 + 1)
        envelope = verified_client_manifest(encoded)
        # Both architectures share one key and format: only the installer's name tells them apart.
        named_arm64 = "arm64" in json.loads(envelope["data"])["url"].rsplit("/", 1)[-1].lower()
        if named_arm64 != (update_arch(arch) == "arm64"):
            raise PlatformError(400, "清单里的安装包和 --arch 不一致：arm64 包文件名要带 arm64，"
                                     "x64 包不能带；请核对 --arch 和签名用的 --url")
        with host_state_lock():
            directory = path.parent
            if client_manifest_symlink(path):
                raise PlatformError(400, "客户端清单不能使用符号链接")
            if require_newer:
                try:
                    with open(path, "rb") as source:
                        stable = validate_client_manifest(source.read(64 * 1024 + 1))
                except FileNotFoundError:
                    stable = None
                except PlatformError:
                    raise PlatformError(409, "stable 客户端清单无效，拒绝晋级") from None
                if stable is not None:
                    test_build = json.loads(envelope["data"])["build"]
                    stable_build = json.loads(stable["data"])["build"]
                    if test_build <= stable_build:
                        raise PlatformError(409, "test 版本不高于 stable，无需晋级")
            directory.mkdir(parents=True, exist_ok=True)
            with tempfile.NamedTemporaryFile(dir=directory, delete=False) as dest:
                temporary = Path(dest.name)
                dest.write(encoded)
                dest.flush()
                os.fsync(dest.fileno())
            os.replace(temporary, path)
            temporary = None
            return envelope
    except OSError as error:
        raise PlatformError(500, f"客户端清单发布失败：{error}") from None
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


def ops_env():
    with open(OPS_ENV, encoding="utf-8") as f:
        return dict(l.strip().split("=", 1) for l in f if "=" in l and not l.lstrip().startswith("#"))


def _ops():
    env = ops_env()
    return env["RDAPI_OPS_USER"], env["RDAPI_OPS_PASSWORD"]


class RdapiResponseError(RuntimeError):
    pass


class RdapiPasswordRejected(RdapiResponseError):
    pass


def api(method, path, body=None, token=None):
    req = urllib.request.Request(RDAPI + path, method=method,
                                 data=json.dumps(body).encode() if body is not None else None)
    req.add_header("Content-Type", "application/json")
    if path == "/admin/user/changePwd":
        req.add_header("Accept-Language", "en")
    if token:
        req.add_header("api-token", token)
    try:
        with urllib.request.urlopen(req, timeout=15) as r:
            res = json.loads(r.read().decode())
    except urllib.error.HTTPError as e:
        if path == "/admin/user/changePwd" and e.code == 401:
            raise RdapiPasswordRejected("password service rejected the request before writing") from None
        raise
    if path == "/admin/user/changePwd":
        if not isinstance(res, dict) or type(res.get("code")) is not int:
            raise ValueError("password service returned no result code")
        # v2.7 also returns code 101 when token revocation fails after the write.
        message = res.get("message")
        if res["code"] == 403 or (res["code"] == 101 and isinstance(message, str) and (
                message in ("Item not found.", "ItemNotFound")
                or message.startswith(("Params validation failed.", "ParamsError")))):
            raise RdapiPasswordRejected("password service rejected the request before writing")
    if res.get("code") not in (0, None):
        raise RdapiResponseError(f"{path}: {res.get('message')}")
    return res.get("data")


def api_login():
    u, p = _ops()
    return api("POST", "/admin/login", {"username": u, "password": p, "platform": "web"})["token"]


def find_user_id(tok, username):
    row = find_user(tok, username)
    return row["id"] if row else None


def find_user(tok, username):
    page = 1
    while True:
        data = api("GET", "/admin/user/list?" + urlencode(
            {"page": page, "page_size": 100, "username": username}), token=tok)
        users = data.get("list") or []
        for user in users:
            if user["username"] == username:
                return user
        if len(users) < 100:
            return None
        page += 1


def user_id(tok, username):
    uid = find_user_id(tok, username)
    if uid is None:
        raise PlatformError(400, f"rustdesk-api 里没有用户 {username}")
    return uid


def ab_rows(tok, peer_id, uid=None):
    q = f"&user_id={uid}" if uid else ""
    rows, page = [], 1
    while True:
        data = api("GET", f"/admin/address_book/list?page={page}&page_size=100{q}", token=tok)
        lst = data.get("list") or []
        rows += [r for r in lst if r["id"] == peer_id]
        if len(lst) < 100:
            return rows
        page += 1


def get_device(peer_id):
    with closing(db()) as con:
        row = con.execute("SELECT * FROM devices WHERE id=?", (peer_id,)).fetchone()
    if row is None:
        raise PlatformError(404, "这台云电脑还没有绑定到平台")
    return row


def lease_left(row, now=None):
    if not row["customer"] or row["expire"] == "expired" or row["revoked"]:
        return 0
    until = row["lease_until"] or 0
    return max(0, until - (time.time() if now is None else now)) if until > 0 else -1


def active_lease(row):
    return lease_left(row) != 0


def configured_staff_roles():
    roles = json.loads(ops_env().get("RDAPI_STAFF_ROLES", "{}"))
    if not isinstance(roles, dict):
        raise ValueError("RDAPI_STAFF_ROLES must be a JSON object")
    return roles


def staff_roles(*, configured_roles=None):
    if configured_roles is None:
        try:
            configured_roles = configured_staff_roles()
        except (OSError, ValueError):
            configured_roles = {}
    # Connection verification can already hold an open SQLite read cursor.
    with closing(sqlite3.connect(DB, timeout=10)) as con:
        accounts = dict(con.execute("SELECT username, CASE WHEN disabled=0 THEN role END FROM staff_accounts"))
    roles = {name: role for name, role in configured_roles.items() if name.lower() not in accounts}
    roles.update((name, role) for name, role in accounts.items() if role is not None)
    return roles


def staff_account(owner):
    with closing(db()) as con:
        return con.execute("SELECT * FROM staff_accounts WHERE owner=?", (owner,)).fetchone()


def staff_binding(username, con=None):
    if con is not None:
        return con.execute("SELECT * FROM staff_accounts WHERE username=?", (username,)).fetchone()
    with closing(sqlite3.connect(DB, timeout=10)) as con:
        con.row_factory = sqlite3.Row
        return staff_binding(username, con)


def staff_account_view(account):
    return {"username": account["username"], "role": account["role"], "disabled": bool(account["disabled"])}


def find_staff_rdapi_user(tok, username):
    page = 1
    while True:
        data = api("GET", "/admin/user/list?" + urlencode(
            {"page": page, "page_size": 100, "username": username}), token=tok)
        users = data.get("list") or []
        for user in users:
            if user["username"].lower() == username:
                return user
        if len(users) < 100:
            return None
        page += 1


def matches_staff_binding(account, user):
    return (user is not None and account["rdapi_user_id"] is not None and user.get("id") == account["rdapi_user_id"]
            and user.get("remark") == f"staff:{account['owner']}")


def active_staff_rdapi_user(account, tok=None):
    if account["disabled"] or account["rdapi_user_id"] is None:
        return None
    user = find_staff_rdapi_user(tok or api_login(), account["username"])
    if matches_staff_binding(account, user) and user.get("status") == 1:
        return user
    return None


def staff_rdapi(call, *args):
    try:
        return call(*args)
    except Exception:
        pass
    # The upstream exception can echo the password or credentials.
    raise PlatformError(502, "员工账号服务操作失败，请稍后重试")


def set_staff_rdapi_status(tok, account, disabled):
    accepted = (0, 2) if disabled else (1,)
    if account["status"] in accepted:
        return
    body = {key: account[key] for key in (
        "id", "username", "group_id", "remark", "email", "nickname", "avatar", "is_admin") if key in account}
    if disabled:
        try:
            api("POST", "/admin/user/update", {**body, "status": 0}, tok)
        except RuntimeError:
            # Stock v2.7 rejects zero; its disabled status is 2.
            pass
        else:
            current = find_user(tok, account["username"])
            if current and current["id"] == account["id"] and current["status"] in accepted:
                return
    api("POST", "/admin/user/update", {**body, "status": 2 if disabled else 1}, tok)


def create_staff_rdapi_user(tok, account, group_id):
    owner, username = account["owner"], account["username"]
    try:
        api("POST", "/admin/user/create", {"username": username, "nickname": username,
            "group_id": group_id, "status": 1, "remark": f"staff:{owner}"}, tok)
    except RuntimeError:
        # api raises RuntimeError for an explicit upstream rejection. Keep the reservation on transport errors.
        if find_staff_rdapi_user(tok, username) is None:
            with STATE_LOCK, closing(db()) as con, con:
                con.execute("""DELETE FROM staff_accounts WHERE owner=? AND username=?
                    AND disabled=? AND rdapi_user_id IS NULL""", (owner, username, STAFF_ACCOUNT_PENDING))
        raise


def revoke_staff_access(con, username):
    con.execute("DELETE FROM staff_connections WHERE account=? COLLATE NOCASE", (username,))
    con.execute("DELETE FROM connection_grants WHERE account=? COLLATE NOCASE", (username,))
    con.execute("DELETE FROM vm_connection_grants WHERE account=? COLLATE NOCASE", (username,))


def save_staff_account_state(account, role, disabled, user_id=None):
    now = time.time()
    changed = user_id is not None or (account["role"], bool(account["disabled"])) != (role, disabled)
    with STATE_LOCK, closing(db()) as con, con:
        con.execute("""UPDATE staff_accounts SET role=?, disabled=?, updated_at=?, rdapi_user_id=COALESCE(rdapi_user_id, ?)
            WHERE owner=?""", (role, disabled, now, user_id, account["owner"]))
        if disabled or user_id is not None:
            revoke_staff_access(con, account["username"])
        if changed:
            # Keep staff sync separate from the customer sync for the same device.
            con.execute("""INSERT INTO sync_jobs(device, kind, arg, next_at, created, updated)
                SELECT id, 'ab', 'staff', ?, ?, ? FROM devices WHERE managed_auth=1 AND revoked=0
                ON CONFLICT(device, kind, arg) DO UPDATE SET seq=sync_jobs.seq+1, updated=excluded.updated""",
                        (now, now, now))
    if changed:
        SYNC_WAKE.set()


def staff_name_used_by_customer(con, username):
    return con.execute("""SELECT 1 FROM devices WHERE customer=:name COLLATE NOCASE
        UNION ALL SELECT 1 FROM pending_customer_passwords WHERE username=:name COLLATE NOCASE
        UNION ALL SELECT 1 FROM customer_password_completions WHERE username=:name COLLATE NOCASE
        UNION ALL SELECT 1 FROM customer_password_generations WHERE username=:name COLLATE NOCASE
        UNION ALL SELECT 1 FROM privacy_sessions WHERE customer=:name COLLATE NOCASE
        UNION ALL SELECT 1 FROM sync_jobs WHERE kind='ab_drop' AND arg=:name COLLATE NOCASE
        LIMIT 1""", {"name": username}).fetchone() is not None


def set_staff_account(b):
    owner = text_field(b, "owner")
    role, password, username = b.get("role"), b.get("password"), b.get("username")
    if role not in ("support", "admin"):
        raise PlatformError(400, "员工角色必须为 support 或 admin")
    if not isinstance(password, str) or not 8 <= len(password) <= 32 or not (
            any(c.isalpha() for c in password) and any(c.isdecimal() for c in password)):
        raise PlatformError(400, "密码须为 8–32 位，并至少包含一个字母和一个数字")
    if not isinstance(username, str) or not re.fullmatch(r"[A-Za-z][A-Za-z0-9_-]{2,31}", username):
        raise PlatformError(400, "知迭账号名格式无效")
    username = username.lower()
    env = ops_env()
    account = staff_account(owner)
    enrolling = (not account or account["username"] != username or account["rdapi_user_id"] is None
                 or account["disabled"] == STAFF_ACCOUNT_PENDING)
    with closing(db()) as con:
        if enrolling and staff_name_used_by_customer(con, username):
            raise PlatformError(409, "账号名已被占用")
        if username.startswith(("kh", "trial-", "zhidie-")) or username in (
                "admin", env.get("RDAPI_OPS_USER", "").lower(), env.get("RDAPI_STAFF_USER", "").lower()):
            raise PlatformError(400, "知迭账号名为保留名称")
        if account and account["username"] != username:
            raise PlatformError(409, f"你已有知迭账号 {account['username']}")
        if con.execute("SELECT 1 FROM staff_accounts WHERE username=? AND owner<>?", (username, owner)).fetchone():
            raise PlatformError(409, "账号名已被占用")
    tok = staff_rdapi(api_login)
    user = staff_rdapi(find_staff_rdapi_user, tok, username)
    remark = f"staff:{owner}"
    if ((user and (not account or user.get("remark") != remark)) or
            (account and account["rdapi_user_id"] is not None and not matches_staff_binding(account, user))):
        raise PlatformError(409, "账号名已被占用")
    created = user is None
    if created:
        group_id = int(env.get("RDAPI_STAFF_GROUP_ID", "1"))
        if not account:
            # Reserve ownership before creating the upstream account so a retry can finish setting its password.
            with STATE_LOCK, closing(db()) as con, con:
                con.execute("""INSERT INTO staff_accounts(owner, username, disabled, updated_at)
                    VALUES (?, ?, ?, ?)""", (owner, username, STAFF_ACCOUNT_PENDING, time.time()))
            account = staff_account(owner)
        staff_rdapi(create_staff_rdapi_user, tok, account, group_id)
        user = staff_rdapi(find_staff_rdapi_user, tok, username)
        if not user or user.get("remark") != remark:
            raise PlatformError(502, "无法确认新建员工账号，请稍后重试")
    if account["rdapi_user_id"] is None and account["disabled"] == STAFF_ACCOUNT_PENDING:
        with STATE_LOCK, closing(db()) as con, con:
            con.execute("UPDATE staff_accounts SET rdapi_user_id=? WHERE owner=?", (user["id"], owner))
            revoke_staff_access(con, username)
        account = staff_account(owner)
    staff_rdapi(api, "POST", "/admin/user/changePwd", {"id": user["id"], "password": password}, tok)
    with STATE_LOCK, closing(db()) as con, con:
        revoke_staff_access(con, username)
    staff_rdapi(set_staff_rdapi_status, tok, user, False)
    save_staff_account_state(account, role, False, user["id"] if account["rdapi_user_id"] is None else None)
    return {"username": username, "role": role, "created": created}


def sync_staff_account(b):
    owner = text_field(b, "owner")
    role, disabled = b.get("role"), b.get("disabled", False)
    if role not in (None, "support", "admin") or type(disabled) is not bool or ("role" not in b and not disabled):
        raise PlatformError(400, "员工角色或停用状态无效")
    account = staff_account(owner)
    if account is None:
        return {"ok": True, "account": None}
    if disabled or role is None:
        pending = account["disabled"] == STAFF_ACCOUNT_PENDING
        if not pending:
            save_staff_account_state(account, None, True)
        tok = staff_rdapi(api_login)
        user = staff_rdapi(find_staff_rdapi_user, tok, account["username"])
        if user:
            if (user.get("remark") != f"staff:{owner}" or
                    (account["rdapi_user_id"] is not None and not matches_staff_binding(account, user))):
                raise PlatformError(409, "账号名已被占用")
            staff_rdapi(set_staff_rdapi_status, tok, user, True)
            if pending:
                save_staff_account_state(account, None, True, user["id"])
        elif pending:
            with STATE_LOCK, closing(db()) as con, con:
                con.execute("DELETE FROM staff_accounts WHERE owner=? AND disabled=?", (owner, STAFF_ACCOUNT_PENDING))
                revoke_staff_access(con, account["username"])
            return {"ok": True, "account": None}
    elif not account["disabled"]:
        save_staff_account_state(account, role, False)
    return {"ok": True, "account": staff_account_view(staff_account(owner))}


def connection_role(row, username, now=None):
    if not username or row["revoked"] or row["kick"] or row["rotate"]:
        return ""
    if row["ref"].startswith("host:"):
        return "staff" if staff_roles().get(username) == "admin" else ""
    if username == row["customer"]:
        return "customer" if lease_left(row, now) != 0 else ""
    return "staff" if staff_roles().get(username) in ("support", "admin") else ""


def connection_support(row):
    return "allowed" if row["support_allow"] else row["debug_h1"]


def save_connection_grant(con, row, account, role, h1, until, now, *, ref=""):
    con.execute("DELETE FROM connection_grants WHERE until<=?", (now,))
    con.execute("DELETE FROM vm_connection_grants WHERE until<=?", (now,))
    device_lease = (row["id"], row["privacy_lease"])
    if con.execute("""SELECT (SELECT COUNT(*) FROM connection_grants WHERE device=? AND lease=?)
                        + (SELECT COUNT(*) FROM vm_connection_grants WHERE device=? AND lease=?)""",
                   device_lease * 2).fetchone()[0] >= 16:
        raise PlatformError(429, "连接授权过多，请稍后重试")
    values = (*device_lease, account, role, h1, until, connection_support(row))
    if ref:
        con.execute("""INSERT INTO vm_connection_grants (device, lease, account, role, h1, until, support, ref)
                    VALUES (?,?,?,?,?,?,?,?)""", (*values, ref))
    else:
        con.execute("INSERT INTO connection_grants VALUES (?,?,?,?,?,?,?)", values)


def delete_ab(tok, rows):
    for r in rows:
        api("POST", "/admin/address_book/delete", {"row_id": r["row_id"], "id": r["row_id"]}, tok)


def sync_address_books(peer_id, tok=None):
    with SERVICE_LOCK:
        return _sync_address_books(peer_id, tok)


def enqueue_sync(peer, kind, arg=""):
    if kind not in ("ab", "ab_drop", "lan", "lan_personal"):
        raise ValueError("unknown sync kind")
    now = time.time()
    with STATE_LOCK, closing(db()) as con, con:
        con.execute("""INSERT INTO sync_jobs(device, kind, arg, next_at, created, updated)
            VALUES (?,?,?,?,?,?) ON CONFLICT(device, kind, arg) DO UPDATE SET
            seq=sync_jobs.seq+1, updated=excluded.updated""", (peer, kind, arg, now, now, now))
    SYNC_WAKE.set()


def sync_error(error):
    # Service exceptions may contain credentials, response bodies or URLs: never persist their text.
    if isinstance(error, TimeoutError):
        return "外部服务超时"
    if isinstance(error, urllib.error.HTTPError):
        return f"外部服务 HTTP {int(error.code)}"
    if isinstance(error, urllib.error.URLError):
        return "外部服务连接失败"
    return "外部同步失败"


def run_sync_jobs(now=None, peer=None):
    with SYNC_RUN_LOCK:
        due = time.time() if now is None else now
        with STATE_LOCK, closing(db()) as con:
            jobs = con.execute("""SELECT * FROM sync_jobs WHERE next_at<=?
                AND (? IS NULL OR device=?) ORDER BY created, device, kind, arg""", (due, peer, peer)).fetchall()
        # Only run the versions claimed in this pass; concurrent enqueues stay pending.
        for job in jobs:
            key = (job["device"], job["kind"], job["arg"], job["seq"])
            try:
                if job["kind"] == "ab":
                    sync_address_books(job["device"])
                elif job["kind"] == "ab_drop":
                    with SERVICE_LOCK:
                        with STATE_LOCK:
                            row = get_device(job["device"])
                        # An old drop must not remove this customer's newly restored assignment.
                        if row["revoked"] or row["customer"] != job["arg"]:
                            tok = api_login()
                            uid = find_user_id(tok, job["arg"])
                            if uid is not None:
                                rows = ab_rows(tok, job["device"], uid)
                                with STATE_LOCK:
                                    row = get_device(job["device"])
                                if row["revoked"] or row["customer"] != job["arg"]:
                                    delete_ab(tok, rows)
                elif job["kind"] == "lan_personal":
                    hs_drop_personal_lan(job["arg"])
                else:
                    def keep_user():
                        with STATE_LOCK:
                            row = get_device(job["device"])
                            return row["customer"] if active_lease(row) else ""
                    hs_drop_cloudpc(job["device"], keep_user=keep_user(), keep=keep_user)
            except Exception as e:
                if isinstance(e, PlatformError) and e.status == 404:
                    with STATE_LOCK, closing(db()) as con, con:
                        con.execute("DELETE FROM sync_jobs WHERE device=? AND kind=? AND arg=? AND seq=?", key)
                    continue
                attempts = job["attempts"] + 1
                delay = (10, 30, 120, 300, 900)[min(attempts - 1, 4)]
                updated = time.time() if now is None else now
                error = sync_error(e)
                with STATE_LOCK, closing(db()) as con, con:
                    con.execute("""UPDATE sync_jobs SET attempts=?, next_at=?, last_error=?, updated=?
                        WHERE device=? AND kind=? AND arg=? AND seq=?""",
                                (attempts, updated + delay, error[:200], updated, *key))
                if job["kind"] == "lan_personal":
                    sys.stderr.write(f"lan personal: {error}, retry in {delay}s\n")
            else:
                with STATE_LOCK, closing(db()) as con, con:
                    con.execute("DELETE FROM sync_jobs WHERE device=? AND kind=? AND arg=? AND seq=?", key)


def sync_states(con, peer=None):
    states = {}
    for job in con.execute("SELECT * FROM sync_jobs WHERE (? IS NULL OR device=?) ORDER BY updated", (peer, peer)):
        state = states.setdefault(job["device"], {"pending": True, "attempts": 0, "error": "", "since": job["created"]})
        state["attempts"] = max(state["attempts"], job["attempts"])
        state["since"] = min(state["since"], job["created"])
        if job["last_error"]:
            state["error"] = job["last_error"]
    return states


def delivery_sync_pending(con, peer):
    return con.execute("""SELECT 1 FROM sync_jobs WHERE device=? AND NOT (kind='ab' AND arg='staff') LIMIT 1""",
                       (peer,)).fetchone() is not None


def refresh_nodes():
    try:
        nodes = hs_nodes()
    except Exception as e:
        with STATE_LOCK:
            HS_CACHE["error"] = sync_error(e)
        sys.stderr.write("lan: 节点缓存刷新失败\n")
    else:
        with STATE_LOCK:
            HS_CACHE.update(nodes=nodes, error="", updated=time.time())


def sync_loop(stop):
    refresh_at = reconcile_at = 0
    while not stop.is_set():
        SYNC_WAKE.clear()
        if time.monotonic() >= refresh_at:
            refresh_nodes()
            try:
                hs_sync_policy()
            except Exception as e:
                sys.stderr.write(f"lan policy: {sync_error(e)}\n")
            refresh_at = time.monotonic() + 30
        try:
            if time.monotonic() >= reconcile_at:
                enqueue_sync("", "lan_personal")
                reconcile_at = time.monotonic() + 180
            run_sync_jobs()
            with STATE_LOCK, closing(db()) as con:
                next_at = con.execute("SELECT MIN(next_at) FROM sync_jobs").fetchone()[0]
            wait = max(0, refresh_at - time.monotonic())
            if next_at is not None:
                wait = min(wait, max(0, next_at - time.time()))
        except Exception:
            sys.stderr.write("sync: 后台队列暂时不可用\n")
            wait = 10
        if not stop.is_set():
            SYNC_WAKE.wait(wait)


def _sync_address_books(peer_id, tok=None):
    with STATE_LOCK:
        row = get_device(peer_id)
    tok = tok or api_login()
    staff = find_user_id(tok, ops_env().get("RDAPI_STAFF_USER", "zhidie-staff"))
    targets = {}
    if row["customer"] and not row["customer"].startswith("trial-"):
        uid = user_id(tok, row["customer"])
        value = ""
        if active_lease(row) and not row["rotate"] and not row["managed_auth"]:
            with STATE_LOCK, closing(db()) as con:
                state = customer_password_state(con, row["customer"])
            if not state or not state["change_required"]:
                value = row["hash"]
        targets[uid] = ([f"到期:{row['expire']}"] if row["expire"] and row["expire"] != "expired" else [],
                        value)
        if not active_lease(row):
            targets[uid] = (["已到期"], "")
    if staff is not None and not row["revoked"] and not row["managed_auth"]:
        targets[staff] = ([], row["hash"] if (row["support_allow"] or not row["customer"])
                          and not row["rotate"] else "")
    managed_staff, staff_entries = {}, {}
    if row["managed_auth"] and not row["revoked"]:
        with STATE_LOCK, closing(db()) as con:
            roles = staff_roles()
            accounts = {a["username"]: a for a in con.execute("SELECT * FROM staff_accounts")}
            staff_entries = {entry["user_id"]: entry for entry in con.execute(
                "SELECT * FROM staff_address_book_entries WHERE device=?", (peer_id,))}
        managed_staff = {a["rdapi_user_id"]: a for a in accounts.values() if a["rdapi_user_id"] is not None}
        for account in accounts.values():
            if account["rdapi_user_id"] is None:
                user = find_staff_rdapi_user(tok, account["username"])
                if user:
                    managed_staff.setdefault(user["id"], account)
        for username, role in roles.items():
            if role == "admin" or role == "support" and not row["ref"].startswith("host:"):
                account = accounts.get(username)
                if account is None:
                    uid = find_user_id(tok, username)
                else:
                    user = active_staff_rdapi_user(account, tok)
                    uid = user["id"] if user else None
                if uid is not None:
                    targets.setdefault(uid, ([], ""))
    existing = ab_rows(tok, peer_id)
    staff_cards = {}
    for r in existing:
        uid = r["user_id"]
        if uid in managed_staff:
            if is_managed_staff_card(r, staff_entries.get(uid)):
                staff_cards[uid] = r
                if managed_staff[uid]["disabled"] and uid not in targets:
                    delete_ab(tok, [r])
                    with STATE_LOCK, closing(db()) as con, con:
                        con.execute("DELETE FROM staff_address_book_entries WHERE device=? AND user_id=?", (peer_id, uid))
        elif row["revoked"] or (staff is not None and uid == staff and staff not in targets):
            delete_ab(tok, [r])
        elif uid not in targets and r.get("hash"):
            r["hash"] = ""
            api("POST", "/admin/address_book/update", r, tok)
    for uid, (tags, value) in targets.items():
        if row["managed_auth"]:
            tags = [*tags, "知迭云电脑"]
            if row["lease_until"] and active_lease(row):
                tags.append(f"访问截止:{int(row['lease_until'])}")
        body = {"id": peer_id, "alias": row["name"], "hostname": row["hostname"], "platform": "Windows",
                "user_id": uid, "collection_id": 0, "tags": tags, "hash": value}
        if uid in managed_staff:
            sync_managed_staff_card(tok, body, existing, staff_cards.get(uid), staff_entries.get(uid))
            continue
        old = next((r for r in existing if r["user_id"] == uid), None)
        if old:
            body = {**old, **body, "collection_id": old.get("collection_id", 0)}
            if all(old.get(k) == v for k, v in body.items()):
                continue
            body["row_id"] = old["row_id"]
        api("POST", "/admin/address_book/" + ("update" if old else "create"), body, tok)


def is_managed_staff_card(card, entry):
    if entry is None or card.get("collection_id", 0) != 0:
        return False
    if entry["row_id"] is None:
        return entry["marker"] in (card.get("tags") or [])
    return entry["row_id"] == card["row_id"]


def sync_managed_staff_card(tok, body, existing, card, entry):
    peer, uid = body["id"], body["user_id"]
    if card is None:
        if any(r["user_id"] == uid and r.get("collection_id", 0) == 0 for r in existing):
            return  # A personal card already occupies the default collection.
        # v2.7 returns no row ID. Record the marker before the remote write so retries can find the card.
        entry = {"marker": "zhidie:" + secrets.token_hex(16), "row_id": None}
        with STATE_LOCK, closing(db()) as con, con:
            con.execute("""INSERT OR REPLACE INTO staff_address_book_entries(device, user_id, marker)
                VALUES (?, ?, ?)""", (peer, uid, entry["marker"]))
        api("POST", "/admin/address_book/create", {**body, "tags": [*body["tags"], entry["marker"]]}, tok)
        card = next((r for r in ab_rows(tok, peer, uid) if is_managed_staff_card(r, entry)), None)
        if card is None:
            raise RuntimeError("cannot identify newly created staff address-book card")
    if entry["row_id"] is None:
        with STATE_LOCK, closing(db()) as con, con:
            con.execute("UPDATE staff_address_book_entries SET row_id=? WHERE device=? AND user_id=?",
                        (card["row_id"], peer, uid))
    if any(card.get(k) != v for k, v in body.items()):
        api("POST", "/admin/address_book/update", {**card, **body}, tok)


# ---------------- Headscale (virtual LAN) ----------------
def hs(method, path, body=None):
    env = dict(l.strip().split("=", 1) for l in open(HS_ENV) if "=" in l)
    req = urllib.request.Request(HS_URL + "/api/v1" + path, method=method,
                                 data=json.dumps(body).encode() if body is not None else None)
    req.add_header("Authorization", "Bearer " + env["HS_API_KEY"])
    req.add_header("Content-Type", "application/json")
    with urllib.request.urlopen(req, timeout=15) as r:
        return json.loads(r.read().decode() or "{}")


def hs_user_name(username):
    # Headscale names are restricted; the hash keeps two similar usernames apart.
    base = re.sub(r"[^a-z0-9-]", "-", username.lower()).strip("-")[:40] or "user"
    return f"{base}-{h(username)[:6]}"


def cloudpc_tag(peer_id):
    return f"tag:cp-{h('cp:' + peer_id)[:12]}"


def render_lan_policy(assignments, extra_tags):
    tags = {cloudpc_tag(peer) for peer in assignments} | set(extra_tags)
    policy = {"tagOwners": {tag: ["zhidie-platform@"] for tag in sorted(tags)},
              "grants": [{"src": ["autogroup:member"], "dst": ["autogroup:self"], "ip": ["*"]}]}
    for customer in sorted(set(assignments.values())):
        user = f"{hs_user_name(customer)}@"
        tags = sorted(cloudpc_tag(peer) for peer, owner in assignments.items() if owner == customer)
        policy["grants"].extend([
            {"src": [user], "dst": tags, "ip": ["*"]},
            # 这条依赖 src/zhidie_bridge.rs 的 BRIDGE_PORT，两边一起改。
            {"src": tags, "dst": [user], "ip": ["tcp:3774"]}])
    return policy


def hs_user_id(username):
    name = hs_user_name(username)
    users = hs("GET", f"/user?name={name}").get("users") or []
    if users:
        return users[0]["id"]
    return hs("POST", "/user", {"name": name, "displayName": username})["user"]["id"]


def hs_authkey(username):
    exp = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=LAN_KEY_SECONDS)
    res = hs("POST", "/preauthkey", {"user": hs_user_id(username), "reusable": False, "ephemeral": False,
                                     "expiration": exp.strftime("%Y-%m-%dT%H:%M:%SZ")})
    return res["preAuthKey"]["key"]


def hs_list(path, field):
    response = hs("GET", path)
    entries = response.get(field) if isinstance(response, dict) else None
    if not isinstance(entries, list):
        raise ValueError(f"Headscale {path} response missing {field} list")
    return entries


def hs_nodes():
    return hs_list("/node", "nodes")


def lan_account_allowed(username, *, configured_roles=None):
    with STATE_LOCK, closing(db()) as con:
        return (staff_roles(configured_roles=configured_roles).get(username) in ("support", "admin") or
                any(active_lease(row) for row in con.execute(
                    "SELECT * FROM devices WHERE customer=? AND revoked=0", (username,))))


def enqueue_personal_lan_cleanup(username):
    if username and not lan_account_allowed(username):
        # Account jobs outlive individual device assignments.
        enqueue_sync("", "lan_personal", username)


def hs_drop_personal_lan(username):
    try:
        roles = configured_staff_roles()
    except (OSError, ValueError):
        sys.stderr.write("lan personal: 员工角色配置读取或解析失败\n")
        raise

    if username and lan_account_allowed(username, configured_roles=roles):
        return

    def owner(record):
        user = record.get("user") or {}
        account = username or user.get("displayName")
        # Only reconcile identities created by hs_user_id, including accounts with no device row.
        return account if account and user.get("name") == hs_user_name(account) else ""

    # Expire outstanding keys before listing nodes to also catch devices that just used a key.
    now = datetime.datetime.now(datetime.timezone.utc)
    for key in hs_list("/preauthkey", "preAuthKeys"):
        account = owner(key)
        if not account or key.get("aclTags") or key.get("used"):
            continue
        expiration = key.get("expiration") or ""
        if not expiration or datetime.datetime.fromisoformat(expiration) > now:
            with MUTATION_LOCK:
                if not lan_account_allowed(account, configured_roles=roles):
                    hs("POST", "/preauthkey/expire", {"id": key["id"]})

    nodes = hs_nodes()
    with STATE_LOCK, closing(db()) as con:
        cloudpc_tags = {cloudpc_tag(row["id"]) for row in con.execute("SELECT id FROM devices")}
    for node in nodes:
        account = owner(node)
        if not account or not cloudpc_tags.isdisjoint(node.get("tags") or ()):
            continue
        with MUTATION_LOCK:
            if not lan_account_allowed(account, configured_roles=roles):
                hs("DELETE", f"/node/{node['id']}")


def lan_policy_assignments(con, override):
    assignments = {row["id"]: row["customer"] for row in con.execute(
        "SELECT * FROM devices WHERE customer<>'' AND revoked=0") if active_lease(row)}
    if override is not None:
        peer, customer = override
        if customer:
            assignments[peer] = customer
        else:
            assignments.pop(peer, None)
    blocked = {row["username"] for row in con.execute(
        "SELECT username FROM customer_password_state WHERE change_required=1")}
    return ({peer: customer for peer, customer in assignments.items() if customer not in blocked},
            {cloudpc_tag(peer) for peer, customer in assignments.items() if customer in blocked})


def hs_sync_policy(override=None):
    global LAN_POLICY_ERROR
    with POLICY_LOCK:
        for _ in range(4):
            with STATE_LOCK, closing(db()) as con:
                assignments, blocked_tags = lan_policy_assignments(con, override)
            tags = {cloudpc_tag(peer) for peer in assignments}
            extra_tags = {tag for node in hs_nodes() for tag in node.get("tags") or []
                          if tag.startswith("tag:cp-") and tag not in tags}
            policy = render_lan_policy(assignments, extra_tags | blocked_tags)
            try:
                current = json.loads(hs("GET", "/policy").get("policy"))
            except (urllib.error.HTTPError, TypeError, ValueError):
                current = None
            if current != policy:
                try:
                    hs("PUT", "/policy", {"policy": json.dumps(policy)})
                    result = hs("GET", "/policy")
                    try:
                        current = json.loads(result.get("policy"))
                    except (TypeError, ValueError):
                        current = None
                except Exception as e:
                    LAN_POLICY_ERROR = f"虚拟局域网策略写入或读回失败：{sync_error(e)}"
                    raise
                if current != policy:
                    LAN_POLICY_ERROR = "虚拟局域网策略写入后校验不一致"
                    raise RuntimeError(LAN_POLICY_ERROR)
            if override is None:
                with STATE_LOCK, closing(db()) as con:
                    latest = lan_policy_assignments(con, None)
                if latest != (assignments, blocked_tags):
                    continue
            LAN_POLICY_ERROR = ""
            return
        LAN_POLICY_ERROR = "虚拟局域网设备映射持续变化，策略同步失败"
        raise RuntimeError(LAN_POLICY_ERROR)


def hs_cloudpc_authkey(peer, customer):
    with POLICY_LOCK:
        hs_sync_policy()
        with STATE_LOCK:
            row = get_device(peer)
        if row["customer"] != customer or row["revoked"] or not active_lease(row):
            return None
        exp = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=LAN_KEY_SECONDS)
        res = hs("POST", "/preauthkey", {"reusable": False, "ephemeral": False,
                                         "expiration": exp.strftime("%Y-%m-%dT%H:%M:%SZ"),
                                         "aclTags": [cloudpc_tag(peer)]})
        return res["preAuthKey"]["key"]


def cloudpc_node_name(peer_id):
    return f"zd-{peer_id}"


def hs_revoke_cloudpc(peer):
    tag, name = cloudpc_tag(peer), cloudpc_node_name(peer)
    now = datetime.datetime.now(datetime.timezone.utc)
    for key in hs_list("/preauthkey", "preAuthKeys"):
        if tag not in (key.get("aclTags") or []) or key.get("used"):
            continue
        expiration = key.get("expiration") or ""
        if not expiration or datetime.datetime.fromisoformat(expiration) > now:
            hs("POST", "/preauthkey/expire", {"id": key["id"]})
    for node in hs_nodes():
        if tag in (node.get("tags") or []) or node.get("name") == name:
            hs("DELETE", f"/node/{node['id']}")


def hs_drop_cloudpc(peer_id, keep_user="", keep=None):
    """Keep unexpired nodes of keep() (or keep_user); return whether any were kept."""
    kept = False
    for n in hs_nodes():
        if n.get("name") != cloudpc_node_name(peer_id) and cloudpc_tag(peer_id) not in (n.get("tags") or []):
            continue
        if keep is not None:
            keep_user = keep()
        if keep_user and cloudpc_tag(peer_id) in (n.get("tags") or []):
            expiry = n.get("expiry") or ""
            if expiry in ("", "0001-01-01T00:00:00Z") or (
                    datetime.datetime.fromisoformat(expiry) >= datetime.datetime.now(datetime.timezone.utc)):
                kept = True
                continue
        hs("DELETE", f"/node/{n['id']}")
    return kept


def lan_cut(peer_id):
    enqueue_sync(peer_id, "lan")


def lan_for_device(row):
    """What a bound cloud PC should do with the LAN: join its customer's, or leave."""
    active = active_lease(row)
    name = cloudpc_node_name(row["id"])
    with STATE_LOCK:
        nodes = HS_CACHE["nodes"] if not HS_CACHE["error"] and time.time() - HS_CACHE["updated"] <= 30 else None
    nodes = [node for node in nodes or [] if node.get("name") == name
             or cloudpc_tag(row["id"]) in (node.get("tags") or [])]
    if not active:
        if nodes:
            enqueue_sync(row["id"], "lan")
        return {"want": False}
    user = hs_user_name(row["customer"])
    if LAN_POLICY_ERROR:
        sys.stderr.write("lan: 虚拟局域网策略异常，暂停签发密钥\n")
        return {"want": True, "user": user}

    def current(node):
        if cloudpc_tag(row["id"]) not in (node.get("tags") or []):
            return False
        expiry = node.get("expiry") or ""
        return expiry in ("", "0001-01-01T00:00:00Z") or (
            datetime.datetime.fromisoformat(expiry) >= datetime.datetime.now(datetime.timezone.utc))

    if any(not current(node) for node in nodes):
        enqueue_sync(row["id"], "lan")
    if not any(current(node) for node in nodes):
        nodes = hs_nodes()
        with STATE_LOCK:
            HS_CACHE.update(nodes=nodes, error="", updated=time.time())
        if not any(current(node) for node in nodes):
            authkey = hs_cloudpc_authkey(row["id"], row["customer"])
            if authkey is not None:
                return {"want": True, "login_server": HS_URL, "authkey": authkey, "hostname": name, "user": user}
    return {"want": True, "user": user}


def rdapi_username(bearer):
    req = urllib.request.Request(RDAPI + "/currentUser", method="POST", data=b"{}")
    req.add_header("Authorization", bearer)
    req.add_header("Content-Type", "application/json")
    try:
        with urllib.request.urlopen(req, timeout=15) as r:
            return (json.loads(r.read().decode()) or {}).get("name") or ""
    except urllib.error.HTTPError:
        return ""


def verify_customer_password(username, password):
    url = urlsplit(RDAPI)
    body = json.dumps({
        "username": username, "password": password, "type": "account",
    }).encode()
    try:
        # Both upstream login routes key their shared limiter by the client IP.
        with closing(http.client.HTTPConnection(url.netloc, timeout=15, source_address=("127.0.0.2", 0))) as conn:
            conn.request("POST", url.path + "/login", body, {"Content-Type": "application/json"})
            with conn.getresponse() as response:
                if response.status in (400, 401, 403):
                    return False
                if response.status == 429:
                    raise PlatformError(429, "原密码验证过于频繁，请稍后再试")
                if response.status != 200:
                    raise PlatformError(502, "暂时无法验证原密码，请稍后再试")
                result = json.load(response)
    except (OSError, ValueError, http.client.HTTPException):
        raise PlatformError(502, "暂时无法验证原密码，请稍后再试") from None
    if isinstance(result, dict):
        if result.get("error"):
            return False
        if result.get("type") == "access_token" and result.get("access_token"):
            return True
    raise PlatformError(502, "暂时无法验证原密码，请稍后再试")


def record_customer_password(con, username, uid):
    con.execute("INSERT OR REPLACE INTO customer_password_completions VALUES (?, ?)", (username, uid))
    generation = secrets.token_hex(16)
    con.execute("INSERT INTO customer_password_generations VALUES (?, ?)", (username, generation))
    con.execute("DELETE FROM pending_customer_passwords WHERE username=?", (username,))
    return generation


def customer_password_state(con, username):
    return con.execute("SELECT changed_at, change_required FROM customer_password_state WHERE username=?",
                       (username,)).fetchone()


def set_customer_password_state(con, username, change_required, *, changed_at=None):
    previous = customer_password_state(con, username)
    if change_required is None:
        con.execute("DELETE FROM customer_password_state WHERE username=?", (username,))
    else:
        con.execute("INSERT OR REPLACE INTO customer_password_state VALUES (?, ?, ?)",
                    (username, time.time_ns() if changed_at is None else changed_at, change_required))
    if bool(previous and previous["change_required"]) == bool(change_required):
        return False
    now = time.time()
    con.execute("""INSERT INTO sync_jobs(device, kind, arg, next_at, created, updated)
        SELECT id, 'ab', '', ?, ?, ? FROM devices WHERE customer=? AND managed_auth=0 AND revoked=0
        ON CONFLICT(device, kind, arg) DO UPDATE SET seq=sync_jobs.seq+1,
            next_at=excluded.next_at, updated=excluded.updated""",
                (now, now, now, username))
    return True


def sync_customer_password_access():
    SYNC_WAKE.set()
    try:
        hs_sync_policy()
    except Exception as e:
        sys.stderr.write(f"lan policy: {sync_error(e)}\n")


def revoke_customer_password_grants(con, username, *, include_links=False):
    grants = con.execute("""DELETE FROM connection_grants WHERE (account=? AND role='customer')
        OR (? AND role='link' AND device IN (SELECT id FROM devices WHERE customer=?)) RETURNING *""",
                         (username, include_links, username)).fetchall()
    vm_grants = con.execute("DELETE FROM vm_connection_grants WHERE account=? AND role='customer' RETURNING *",
                            (username,)).fetchall()
    return grants, vm_grants


def reset_customer_password(con, username, uid, password, token):
    with STATE_LOCK, con:
        previous = customer_password_state(con, username)
        sync = set_customer_password_state(con, username, True)
        grants, vm_grants = revoke_customer_password_grants(con, username, include_links=True)
    if sync:
        sync_customer_password_access()
    try:
        api("POST", "/admin/user/changePwd", {"id": uid, "password": password}, token)
    except RdapiPasswordRejected:
        with STATE_LOCK, con:
            sync = set_customer_password_state(con, username, previous["change_required"] if previous else None,
                                               changed_at=previous["changed_at"] if previous else None)
            now = time.time()
            con.executemany("INSERT OR IGNORE INTO connection_grants VALUES (?,?,?,?,?,?,?)",
                            (grant for grant in grants if grant["until"] > now))
            con.executemany("INSERT OR IGNORE INTO vm_connection_grants VALUES (?,?,?,?,?,?,?,?,?)",
                            (grant for grant in vm_grants if grant["until"] > now))
        if sync:
            sync_customer_password_access()
        raise PlatformError(502, "密码服务拒绝重置密码，请稍后重试") from None
    except (RdapiResponseError, OSError, ValueError, http.client.HTTPException):
        raise PlatformError(502, "无法确认密码重置结果，请稍后重试") from None
    with STATE_LOCK, con:
        return record_customer_password(con, username, uid)


def require_changed_customer_password(con, username, auth_started_at=None):
    state = customer_password_state(con, username)
    if state and state["change_required"]:
        raise PlatformError(403, "请先修改初始密码", code="password_change_required")
    # Successful upstream changes revoke old tokens. This also rejects an in-flight
    # authorization whose upstream token check began before that revocation.
    if state and auth_started_at is not None and auth_started_at <= state["changed_at"]:
        raise PlatformError(401, "请重新登录")


def text_field(body, key, required=True, limit=128):
    value = body.get(key, "")
    if not isinstance(value, str) or len(value) > limit or (required and not value.strip()):
        raise PlatformError(400, f"{key} 无效")
    return value.strip()


def number(value, label):
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise PlatformError(400, f"{label} 必须是非负有限数字")
    try:
        value = float(value)
    except OverflowError:
        raise PlatformError(400, f"{label} 过大") from None
    if not math.isfinite(value) or value < 0:
        raise PlatformError(400, f"{label} 必须是非负有限数字")
    return value


def assignment_until(expire, until):
    if expire:
        try:
            day = datetime.date.fromisoformat(expire)
            if day.isoformat() != expire:
                raise ValueError()
            end = datetime.datetime.combine(day + datetime.timedelta(days=1), datetime.time(),
                                            datetime.timezone(datetime.timedelta(hours=8)))
        except (ValueError, OverflowError):
            raise PlatformError(400, "expire 必须为 YYYY-MM-DD") from None
    return number(until if until is not None else (end.timestamp() if expire else 0), "until")


def lan_hand_over(peer, user):
    """Call with POLICY_LOCK held, before the database names a new customer for peer."""
    global LAN_POLICY_ERROR
    if LAN_POLICY_ERROR:
        raise PlatformError(503, "虚拟局域网策略异常，暂停交付云电脑")
    try:
        hs_revoke_cloudpc(peer)
        hs_sync_policy((peer, user))
    except Exception:
        try:
            hs_sync_policy()
        except Exception as e:
            LAN_POLICY_ERROR = LAN_POLICY_ERROR or f"虚拟局域网策略恢复失败：{sync_error(e)}"
            sys.stderr.write(f"lan policy: {sync_error(e)}\n")
        raise PlatformError(503, "虚拟局域网策略写入失败，请稍后重试") from None


def do_assign(peer, user, expire="", until=None):
    with MUTATION_LOCK:
        until = assignment_until(expire, until)
        with STATE_LOCK:
            row = get_device(peer)
            if row["revoked"]:
                raise PlatformError(409, "设备已解绑，请重新绑定")
        if not user.startswith("trial-"):
            user_id(api_login(), user)
        changed = (row["customer"], row["expire"], row["lease_until"]) != (user, expire, until)
        changed_owner = bool(row["customer"]) and row["customer"] != user
        new_order = not active_lease(row) or row["customer"] != user
        with cleanup_assignment(peer, changed or new_order), POLICY_LOCK:
            if row["customer"] != user:
                lan_hand_over(peer, user)
            with STATE_LOCK, closing(db()) as con, con:
                if changed_owner:
                    revoke_tickets(peer)
                con.execute("""UPDATE devices SET customer=?, expire=?, lease_until=?,
                    rotate=CASE WHEN ? THEN 1 ELSE rotate END, kick=CASE WHEN ? THEN 1 ELSE kick END,
                    support_allow=CASE WHEN ? THEN 1 ELSE support_allow END,
                    debug_h1=CASE WHEN ? THEN '' ELSE debug_h1 END WHERE id=?""",
                            (user, expire, until, new_order, new_order, changed_owner, changed_owner, peer))
                t3_assigned(con, row, user)
            if changed_owner or (changed and 0 < until <= time.time()):
                enqueue_personal_lan_cleanup(row["customer"])
            try:
                hs_sync_policy()
            except Exception as e:
                sys.stderr.write(f"lan policy: {sync_error(e)}\n")
        if changed_owner:
            if not row["customer"].startswith("trial-"):
                enqueue_sync(peer, "ab_drop", row["customer"])
            lan_cut(peer)
        enqueue_sync(peer, "ab")
        return changed


def do_trial_handover(peer, customer, expire, until, handover_from):
    with MUTATION_LOCK:
        with STATE_LOCK:
            row = get_device(peer)
            if (row["revoked"] or not isinstance(handover_from, str) or not handover_from.startswith("trial-")
                    or row["customer"] != handover_from):
                raise PlatformError(409, "试用交接来源与当前客户不一致")
        until = assignment_until(expire, until)
        if not customer.startswith("trial-"):
            user_id(api_login(), customer)
        changed = (row["customer"], row["expire"], row["lease_until"]) != (customer, expire, until)
        with cleanup_assignment(peer, changed), POLICY_LOCK:
            if row["customer"] != customer:
                lan_hand_over(peer, customer)
            with STATE_LOCK, closing(db()) as con, con:
                revoke_tickets(peer)
                con.execute("UPDATE devices SET customer=?, expire=?, lease_until=?, rotate=1, kick=1 WHERE id=?",
                            (customer, expire, until, peer))
                t3_assigned(con, row, customer, handover=True)
            if changed:
                enqueue_personal_lan_cleanup(row["customer"])
            try:
                hs_sync_policy()
            except Exception as e:
                sys.stderr.write(f"lan policy: {sync_error(e)}\n")
        enqueue_sync(peer, "ab")
        return changed


def do_end(peer, remove):
    with MUTATION_LOCK:
        with STATE_LOCK:
            row = get_device(peer)
            changed = bool(row["customer"]) and (remove or row["expire"] != "expired")
            if not row["customer"] and not remove:
                raise PlatformError(400, "这台云电脑当前没有分配给客户")
        if changed:
            with STATE_LOCK, closing(db()) as con, con:
                revoke_tickets(peer)
                con.execute("""UPDATE devices SET rotate=1, kick=1, expire=?, customer=?,
                    lease_until=CASE WHEN ? THEN 0 ELSE lease_until END, support_allow=1, debug_h1='' WHERE id=?""",
                            ("" if remove else "expired", "" if remove else row["customer"], remove, peer))
        if remove and row["customer"] and not row["customer"].startswith("trial-"):
            enqueue_sync(peer, "ab_drop", row["customer"])
        if changed:
            enqueue_personal_lan_cleanup(row["customer"])
            try:
                hs_sync_policy()
            except Exception as e:
                sys.stderr.write(f"lan policy: {sync_error(e)}\n")
            lan_cut(peer)
        enqueue_sync(peer, "ab")
        return changed


def do_state(peer, state, customer="", expire="", until=None, *, release_guard=None):
    if state == "assigned":
        if not customer:
            raise PlatformError(400, "assigned 需要 customer")
        with MUTATION_LOCK:
            t3_prepare_assignment(peer, customer, expire, until)
            return do_assign(peer, customer, expire, until)
    if state not in ("free", "expired"):
        raise PlatformError(400, "state 必须为 assigned、expired 或 free")
    with MUTATION_LOCK:
        with STATE_LOCK:
            row = get_device(peer)
            if release_guard is not None:
                require_device_ref(row, release_guard)
                if release_guard["lease_generation"] != row["privacy_lease"]:
                    raise PlatformError(409, "租约已变更，请重新对账")
            if row["revoked"]:
                raise PlatformError(409, "设备已解绑，请重新绑定")
            if state == "expired" and customer and customer != row["customer"]:
                raise PlatformError(409, "客户与当前分配不一致")
        return do_end(peer, state == "free")


def expire_leases(now=None):
    now = time.time() if now is None else now
    with MUTATION_LOCK:
        with STATE_LOCK, closing(db()) as con:
            peers = [r["id"] for r in con.execute("""SELECT id FROM devices WHERE customer<>''
                AND expire<>'expired' AND revoked=0 AND lease_until>0 AND lease_until<=?""", (now,))]
        for peer in peers:
            try:
                do_end(peer, False)
            except Exception as e:
                sys.stderr.write(f"expire {peer}: {e!r}\n")


def expiry_loop(stop):
    while not stop.is_set():
        try:
            expire_leases()
        except Exception as e:
            sys.stderr.write(f"expire: {e!r}\n")
        try:
            update_status()
            update_status(channel="test")
            update_status(arch="arm64")
            update_status(channel="test", arch="arm64")
        except Exception as e:
            sys.stderr.write(f"host rollout: {e!r}\n")
        stop.wait(30)


def new_code(ref="", uses=1, hours=24):
    if isinstance(uses, bool) or not isinstance(uses, int) or uses <= 0:
        raise PlatformError(400, "uses 必须为正整数")
    hours = number(hours, "hours")
    if hours == 0:
        raise PlatformError(400, "hours 必须大于 0")
    code = "-".join(secrets.token_hex(2).upper() for _ in range(3))
    expires = time.time() + hours * 3600
    if not math.isfinite(expires):
        raise PlatformError(400, "hours 过大")
    with STATE_LOCK, closing(db()) as con, con:
        con.execute("INSERT INTO codes (code_hash, uses_left, expires, created, ref) VALUES (?,?,?,?,?)",
                    (h(code), uses, expires, time.time(), ref))
    return {"code": code, "expires": expires}


def node_ip(node):
    ips = node.get("ipAddresses") or []
    return next((ip for ip in ips if "." in ip), ips[0] if ips else "")


def authenticated_cloudpc(nodes, row):
    if not active_lease(row):
        return None
    tag = cloudpc_tag(row["id"])
    tagged = [node for node in nodes if tag in (node.get("tags") or [])]
    if len(tagged) != 1 or tagged[0].get("online") is not True:
        return None
    node = tagged[0]
    expiry = node.get("expiry") or ""
    try:
        if expiry not in ("", "0001-01-01T00:00:00Z") and datetime.datetime.fromisoformat(expiry) <= datetime.datetime.now(datetime.timezone.utc):
            return None
        ip = node_ip(node)
        if (ipaddress.IPv4Address(ip) in ipaddress.IPv4Network("100.88.0.0/16")
                and not any(other is not node and ip in (other.get("ipAddresses") or []) for other in nodes)):
            return node
    except (TypeError, ValueError):
        pass
    return None


def device_view(row, nodes=(), now=None, update_build=None, sync=None, *, arch=None):
    now = time.time() if now is None else now
    if arch is None:
        arch = effective_host_arch(row)
    if sync is None:
        with STATE_LOCK, closing(db()) as con:
            sync = sync_states(con, row["id"])
    if update_build is None:
        manifests = host_manifests(arch)
        manifest = manifests[effective_host_channel(row, manifests)]
        update_build = manifest["build"] if manifest else 0
    node = authenticated_cloudpc(nodes, row)
    return {**{k: row[k] for k in ("id", "name", "hostname", "ref", "last_seen", "last_ip", "enrolled",
                                   "customer", "expire", "lease_until", "os", "hostmon_state", "channel", "arch", "machine")},
            "hostmon_set": bool(row["hostmon"]),
            "online": bool(row["last_seen"] and now - row["last_seen"] < 900),
            "state": "revoked" if row["revoked"] else "free" if not row["customer"] else
                     "assigned" if active_lease(row) else "expired",
            "rotate_pending": bool(row["rotate"]), "kick_pending": bool(row["kick"]),
            "capabilities": {"managed_auth": bool(row["managed_auth"]), "cleanup": bool(row["cleanup_capable"])},
            "lease_generation": row["privacy_lease"], "lease_started_at": row["lease_started_at"],
            "metrics": clean_metrics(json.loads(row["metrics"])), "metrics_at": row["metrics_at"], "build": row["build"],
            "update_build": update_build if update_build and row["os"] != "macos" and not row["revoked"]
            and host_build_needed(row, update_build, arch) else 0,
            "support": {"allow": bool(row["support_allow"]), "has_debug": bool(row["debug_h1"])},
            "sync": sync.get(row["id"], {"pending": False, "attempts": 0, "error": "", "since": 0}),
            "t3": {k: row["t3_" + k] for k in ("version", "ip", "port", "state", "at")} if row["t3_at"] else None,
            "lan": {"online": bool(node.get("online")), "ip": node_ip(node)} if node else None}


def optional_nodes():
    with STATE_LOCK:
        if HS_CACHE["nodes"] is None and not HS_CACHE["error"]:
            HS_CACHE["error"] = "Headscale 节点缓存尚未就绪"
            sys.stderr.write("lan: 节点缓存尚未就绪\n")
        if HS_CACHE["error"] or time.time() - HS_CACHE["updated"] > 30:
            return []
        return HS_CACHE["nodes"] or []


# ---------------- one-time connection links ----------------
def base64url(value):
    return base64.urlsafe_b64encode(value).decode().rstrip("=")


def otp_key():
    with STATE_LOCK:
        path = Path(OTP_KEY_FILE)
        try:
            if not path.exists():
                path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
                try:
                    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
                except FileExistsError:
                    pass
                else:
                    with os.fdopen(fd, "wb") as dest:
                        dest.write(secrets.token_bytes(32))
            key = path.read_bytes()
            if len(key) != 32:
                raise ValueError()
            os.chmod(path, 0o600)
            return key
        except (OSError, ValueError):
            raise PlatformError(503, "一次性链接密钥不可用") from None


def otp_password(ticket):
    return base64url(hmac.digest(otp_key(), b"zhidie-otp\0" + ticket.encode("ascii"), "sha256"))[:20]


def sign_relay_grant(key, peer, expires, jti):
    payload = base64url(json.dumps({"p": peer, "e": expires, "j": jti}, separators=(",", ":")).encode())
    signed = "zg1." + payload
    return signed + "." + base64url(hmac.digest(key, signed.encode("ascii"), "sha256"))


def relay_grant(peer, now):
    global GRANT_WARNING_AT
    try:
        line = Path(GRANT_KEY_FILE).read_bytes().removesuffix(b"\n").removesuffix(b"\r")
        key = base64.b64decode(line, validate=True)
        if len(key) != 32 or len(line) != 44 or base64.b64encode(key) != line:
            raise ValueError()
    except (OSError, ValueError):
        with STATE_LOCK:
            stamp = time.monotonic()
            if GRANT_WARNING_AT is None or stamp - GRANT_WARNING_AT >= 60:
                sys.stderr.write("relay-grant: key unavailable; continuing without grant\n")
                GRANT_WARNING_AT = stamp
        return "", 0
    expires = int(now) + 300
    return sign_relay_grant(key, peer, expires, secrets.token_hex(16)), expires


def revoke_tickets(peer):
    with STATE_LOCK, closing(db()) as con, con:
        return con.execute("DELETE FROM tickets WHERE device=? AND used_at IS NULL", (peer,)).rowcount


def new_ticket(body):
    peer, by = text_field(body, "id"), text_field(body, "by", limit=64)
    minutes = body.get("minutes", 10)
    if type(minutes) is not int or not 1 <= minutes <= 60:
        raise PlatformError(400, "minutes 必须为 1–60 的整数")
    until = number(body["until"], "until") if "until" in body else None
    with STATE_LOCK:
        row, now = get_device(peer), time.time()
        require_device_ref(row, body)
        if "lease_generation" in body and (body["lease_generation"] != row["privacy_lease"]
                or body.get("customer") != row["customer"] or row["rotate"] or row["kick"]):
            raise PlatformError(409, "设备租约或访问状态已变更，暂不能生成链接")
        if row["revoked"]:
            raise PlatformError(404, "这台云电脑还没有绑定到平台")
        expires = min(now + minutes * 60, until if until is not None else math.inf,
                      row["lease_until"] or math.inf)
        if lease_left(row, now) == 0 or expires <= now:
            raise PlatformError(409, "租期已结束，不能生成链接")
        if not row["support_allow"]:
            raise PlatformError(409, "客户已关闭客服调试，无法生成连接链接，请让客户提供调试密码")
        with closing(db()) as con, con:
            outstanding = con.execute("""SELECT COUNT(*) FROM tickets WHERE device=?
                AND used_at IS NULL AND expires>? AND otp_h1<>'' AND salt=?""", (peer, now, row["salt"])).fetchone()[0]
            if outstanding >= 3:
                raise PlatformError(409, "每台设备最多 3 张未用未过期的票据")
            ticket = secrets.token_urlsafe(32)
            digest = h(ticket)
            h1 = base64.b64encode(hashlib.sha256((otp_password(ticket) + row["salt"]).encode()).digest()).decode()
            con.execute("""INSERT INTO tickets (ticket_hash, device, by, created, expires, otp_h1, salt, lease_generation)
                VALUES (?,?,?,?,?,?,?,?)""", (digest, peer, by, now, expires, h1, row["salt"], row["privacy_lease"]))
    return {"ticket": ticket, "url": "https://rdapi.fancr.top/zhidie/go#t=" + ticket, "expires": expires}


def heartbeat_otp(row, used, now):
    with STATE_LOCK, closing(db()) as con, con:
        tickets = list(con.execute("""SELECT * FROM tickets WHERE device=? AND used_at IS NULL
            AND expires>? AND otp_h1<>'' AND salt=?""", (row["id"], now, row["salt"])))
        prefixes = {v for v in used if isinstance(v, str) and len(v) == 12} if isinstance(used, list) else set()
        otp, pending = [], False
        for ticket in tickets:
            h1 = ticket["otp_h1"]
            if h1[:12] in prefixes:
                con.execute("UPDATE tickets SET used_at=? WHERE ticket_hash=? AND used_at IS NULL",
                            (now, ticket["ticket_hash"]))
            elif lease_left(row, now) != 0 and row["support_allow"]:
                pending = pending or ticket["delivered_at"] is None
                con.execute("UPDATE tickets SET delivered_at=COALESCE(delivered_at, ?) WHERE ticket_hash=?",
                            (now, ticket["ticket_hash"]))
                otp.append({"h1": h1, "until": min(ticket["expires"], row["lease_until"] or math.inf)})
        return otp, pending


def allow_redeem(ip):
    with STATE_LOCK:
        now = time.monotonic()
        REDEEM_GLOBAL[0] = min(300.0, REDEEM_GLOBAL[0] + max(0, now - REDEEM_GLOBAL[1]) * 5)
        REDEEM_GLOBAL[1] = now
        if REDEEM_GLOBAL[0] < 1:
            return False
        # A full bucket has no history to retain; this also bounds idle IP entries.
        for address, bucket in list(REDEEM_BUCKETS.items()):
            if now - bucket[1] >= 60:
                del REDEEM_BUCKETS[address]
        bucket = REDEEM_BUCKETS.setdefault(ip, [10.0, now])
        bucket[0] = min(10.0, bucket[0] + max(0, now - bucket[1]) / 6)
        bucket[1] = now
        if bucket[0] < 1:
            return False
        bucket[0] -= 1
        REDEEM_GLOBAL[0] -= 1
        return True


GO_HTML = r"""<!doctype html>
<html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="referrer" content="no-referrer"><title>知迭云电脑 · 一次性连接</title>
<style>body{font:18px system-ui;margin:12vh auto;padding:24px;max-width:520px;line-height:1.8}
button,a{display:inline-block;margin:12px 12px 0 0;padding:10px;font:inherit} [hidden]{display:none}</style>
<h1>连接知迭云电脑</h1><p id="message">正在打开知迭客户端…</p>
<div id="actions" hidden><button id="retry" type="button">打开知迭客户端</button>
<a href="__DOWNLOAD_URL__" rel="noreferrer">下载安装知迭客户端</a></div>
<script>
const ticket = new URLSearchParams(location.hash.slice(1)).get('t') || '';
const validTicket = ticket.length === 43 && /^[A-Za-z0-9_-]{43}$/.test(ticket);
const message = document.getElementById('message');
const actions = document.getElementById('actions');
function openClient() {
  try { location.href = 'zhidiedesk://zhidie-go/' + ticket; } catch (_) {}
  setTimeout(() => {
    if (document.visibilityState === 'visible') {
      message.textContent = '若未打开客户端，请重试或下载安装知迭客户端。';
      actions.hidden = false;
    }
  }, 2000);
}
if (!validTicket) {
  message.textContent = '链接无效或已过期';
} else if (/MicroMessenger|QQ\//i.test(navigator.userAgent)) {
  message.textContent = '点右上角，在浏览器中打开';
  actions.hidden = false;
} else {
  openClient();
}
document.getElementById('retry').onclick = () => {
  if (validTicket) openClient();
};
</script></html>"""


# ---------------- HTTP service ----------------
class Handler(BaseHTTPRequestHandler):
    def setup(self):
        self.request.settimeout(HTTP_READ_TIMEOUT)
        super().setup()

    server_version = "zhidie-platform"

    def log_message(self, fmt, *args):
        if ("/zhidie/account/password" in getattr(self, "path", "")
                or "/zhidie/account/password" in getattr(self, "requestline", "")):
            sys.stderr.write("/zhidie/account/password request\n")
            return
        if ("/zhidie/admin/staff/" in getattr(self, "path", "")
                or "/zhidie/admin/staff/" in getattr(self, "requestline", "")):
            sys.stderr.write("/zhidie/admin/staff request\n")
            return
        if "/zhidie/update/" in getattr(self, "requestline", ""):
            sys.stderr.write("/zhidie/update request\n")
            return
        if "/zhidie/t3" in getattr(self, "path", "") or "/zhidie/t3" in getattr(self, "requestline", ""):
            sys.stderr.write("/zhidie/t3 request\n")
            return
        if (getattr(self, "path", "").startswith("/zhidie/go")
                or "/zhidie/go" in getattr(self, "requestline", "")):
            prefix = "/zhidie/go/redeem" if getattr(self, "path", "").startswith("/zhidie/go/redeem") else "/zhidie/go"
            status = args[1] if fmt == '"%s" %s %s' and len(args) > 1 else (args[0] if args else "-")
            status = str(status) if re.fullmatch(r"\d{3}", str(status)) else "-"
            sys.stderr.write(f"{prefix} {status}\n")
            return
        sys.stderr.write("%s %s\n" % (self.headers.get("CF-Connecting-IP", "-"), fmt % args))

    def reply(self, code, obj):
        data = json.dumps(obj, ensure_ascii=False).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        if self.path.startswith(("/zhidie/go", "/zhidie/admin/tickets", "/zhidie/t3", "/zhidie/update/", "/zhidie/connect/",
                                 "/zhidie/account/")):
            self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        self.dispatch("POST")

    def do_GET(self):
        self.dispatch("GET")

    def go_page(self):
        download = "https://rdapi.fancr.top/zhidie/client/download"
        data = GO_HTML.replace("__DOWNLOAD_URL__", html.escape(download, quote=True)).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Referrer-Policy", "no-referrer")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def redeem_ip(self):
        address = self.client_address[0]
        if address == "10.66.0.2":
            forwarded = self.headers.get("X-Forwarded-For", "").rsplit(",", 1)[-1].strip()
            try:
                return str(ipaddress.ip_address(forwarded))
            except ValueError:
                pass
        return address

    def redeem(self, body):
        ticket = body.get("t")
        invalid = {"error": "链接无效或已过期"}
        if not isinstance(ticket, str) or not re.fullmatch(r"[A-Za-z0-9_-]{43}", ticket):
            return self.reply(404, invalid)
        with STATE_LOCK, closing(db()) as con, con:
            con.execute("BEGIN IMMEDIATE")
            now = time.time()
            row = con.execute("SELECT * FROM tickets WHERE ticket_hash=?", (h(ticket),)).fetchone()
            device = con.execute("SELECT * FROM devices WHERE id=?", (row["device"],)).fetchone() if row else None
            if (not row or row["used_at"] is not None or row["expires"] <= now or not device
                    or lease_left(device, now) == 0 or not device["support_allow"]
                    or (row["lease_generation"] and row["lease_generation"] != device["privacy_lease"])
                    or not row["otp_h1"] or row["salt"] != device["salt"]):
                return self.reply(404, invalid)
            require_changed_customer_password(con, device["customer"])
            if row["delivered_at"] is None:
                return self.reply(202, {"wait": 5})
            password = otp_password(ticket)
            if device["managed_auth"]:
                save_connection_grant(con, device, "", "link", row["otp_h1"],
                                      min(row["expires"], now + 90), now)
            grant, expires = relay_grant(device["id"], now)
            con.execute("UPDATE tickets SET used_at=? WHERE ticket_hash=? AND used_at IS NULL", (now, row["ticket_hash"]))
            con.commit()
            self.reply(200, {"id": device["id"], "password": password, "grant": grant,
                             "grant_expires": expires, "name": device["name"]})

    def client_manifest(self):
        release = {"/zhidie/client/latest.json": ("stable", "x64"),
                   "/zhidie/client/test/latest.json": ("test", "x64"),
                   "/zhidie/client/arm64/latest.json": ("stable", "arm64"),
                   "/zhidie/client/test/arm64/latest.json": ("test", "arm64")}.get(self.path)
        if release is None:
            return self.reply(404, {"error": "not found"})
        path = client_manifest_path(*release)
        try:
            if client_manifest_symlink(path) or not path.is_file():
                return self.reply(404, {"error": "not found"})
            source = path.open("rb")
        except OSError:
            return self.reply(404, {"error": "not found"})
        with source:
            try:
                self.send_response(200)
                self.send_header("Content-Type", "application/json; charset=utf-8")
                self.send_header("Content-Length", str(os.fstat(source.fileno()).st_size))
                self.end_headers()
                while chunk := source.read(64 * 1024):
                    self.wfile.write(chunk)
            except OSError:
                pass  # A disconnected anonymous download needs only the normal access line.

    def client_download(self):
        url = stable_client_download()
        if not url:
            return self.reply(404, {"error": "当前无可用的稳定版客户端"})
        self.send_response(302)
        self.send_header("Location", url)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", "0")
        self.end_headers()

    def host_download(self):
        arch = current_host_arch()
        manifest = None if host_manifest_path("stable", arch).is_symlink() else host_manifest("stable", arch)
        if not manifest or not manifest["url"]:
            return self.reply(404, {"error": "当前无可用的稳定版被控端"})
        self.send_response(302)
        self.send_header("Location", manifest["url"])
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", "0")
        self.end_headers()

    def relay_ids(self):
        if "X-Forwarded-For" in self.headers or "CF-Connecting-IP" in self.headers:
            return self.reply(404, {"error": "not found"})
        try:
            with open(RELAY_TOKEN_FILE, encoding="utf-8") as f:
                token = f.read().strip()
        except (OSError, UnicodeError):
            raise PlatformError(503, "中继令牌未配置") from None
        if not token:
            raise PlatformError(503, "中继令牌未配置")
        if not hmac.compare_digest(self.headers.get("Authorization", "").encode(),
                                   ("Bearer " + token).encode()):
            raise PlatformError(401, "中继接口拒绝访问")
        with STATE_LOCK, closing(db()) as con:
            data = "".join(r["id"] + "\n" for r in con.execute(
                "SELECT id FROM devices WHERE revoked=0 ORDER BY id") if valid_device_id(r["id"])).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "text/plain; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def admin_auth(self):
        try:
            with open(ADMIN_TOKEN_FILE, encoding="utf-8") as f:
                token = f.read().strip()
        except (OSError, UnicodeError):
            raise PlatformError(503, "管理令牌未配置") from None
        if not token:
            raise PlatformError(503, "管理令牌未配置")
        authorization = self.headers.get("Authorization", "")
        if self.client_address[0] not in ("127.0.0.1", "::1") or not hmac.compare_digest(
                authorization.encode(), ("Bearer " + token).encode()):
            raise PlatformError(403, "管理接口拒绝访问")

    def dispatch(self, method):
        path = ""
        try:
            path = urlsplit(self.path).path
            if method == "GET" and path == "/zhidie/health":
                error = LAN_POLICY_ERROR
                return self.reply(503 if error else 200, {"ok": False, "error": error} if error else {"ok": True})
            if method == "GET" and path == "/zhidie/go":
                return self.go_page()
            if method == "GET" and path == "/zhidie/client/download":
                return self.client_download()
            if method == "GET" and path == "/zhidie/host/download":
                return self.host_download()
            redeem = method == "POST" and path == "/zhidie/go/redeem"
            if redeem and not allow_redeem(self.redeem_ip()):
                return self.reply(429, {"error": "请求过于频繁，请稍后再试"})
            if method == "GET" and path.startswith("/zhidie/client/"):
                return self.client_manifest()
            if method == "GET" and path == "/zhidie/relay-ids":
                return self.relay_ids()
            admin = path.startswith("/zhidie/admin/")
            if admin:
                self.admin_auth()
            body = {}
            if method == "POST":
                limit = 2 * 1024 * 1024 if path == "/zhidie/admin/device/hostmon" else 8192
                try:
                    n = int(self.headers.get("Content-Length", 0))
                    if not 0 <= n <= limit:
                        raise ValueError()
                    self.raw_body = self.rfile.read(n)
                    body = json.loads(self.raw_body or b"{}")
                    if not isinstance(body, dict):
                        raise ValueError()
                except (ValueError, UnicodeError):
                    if redeem:
                        return self.reply(404, {"error": "链接无效或已过期"})
                    raise PlatformError(400, f"请求必须为 JSON 对象（最多 {limit} 字节）") from None
            if redeem:
                return self.redeem(body)
            if admin:
                if method == "GET" and path in ("/zhidie/admin/devices", "/zhidie/admin/device/status",
                                                 "/zhidie/admin/capabilities"):
                    return self.admin(method, path, body)
                with MUTATION_LOCK:
                    return self.admin(method, path, body)
            if method == "POST" and path == "/zhidie/account/password":
                return self.customer_password(body, self.customer_auth())
            if method == "GET" and path == "/zhidie/account/state":
                username = self.customer_auth()
                with closing(db()) as con:
                    state = customer_password_state(con, username)
                return self.reply(200, {"password_change_required": bool(state and state["change_required"])})
            route = {"/zhidie/enroll": self.enroll, "/zhidie/heartbeat": self.heartbeat,
                     "/zhidie/connect/grant": self.connection_grant, "/zhidie/connect/verify": self.connection_verify,
                     "/zhidie/connect/known": self.connection_known,
                     "/zhidie/connect/session": self.connection_session,
                     "/zhidie/cleanup-local": self.cleanup_local,
                     "/zhidie/rotated": self.rotated, "/zhidie/kicked": self.kicked,
                     "/zhidie/support": self.support, "/zhidie/lan/join": self.lan_join,
                     "/zhidie/support/host": self.support_host,
                     "/zhidie/t3": self.t3, "/zhidie/t3/result": self.t3_result,
                     "/zhidie/t3/poll": self.t3_poll,
                     "/zhidie/t3/desktop": self.t3_desktop,
                     "/zhidie/t3/privacy-log": self.privacy_log,
                     "/zhidie/t3/privacy-owner": self.privacy_owner,
                     "/zhidie/t3/lan-ip": self.t3_lan_ip,
                     "/zhidie/update/check": self.update_check,
                     "/zhidie/update/download": self.update_download}.get(path)
            if method != "POST" or not route:
                return self.reply(404, {"error": "not found"})
            if path == "/zhidie/connect/grant":
                auth_started_at = time.time_ns()
                return route(body, self.customer_auth(), auth_started_at)
            if path == "/zhidie/connect/known":
                return route(body, self.customer_auth())
            if path in ("/zhidie/connect/verify", "/zhidie/connect/session", "/zhidie/cleanup-local"):
                return route(body)
            if path in ("/zhidie/heartbeat", "/zhidie/update/check", "/zhidie/update/download", "/zhidie/support/host",
                        "/zhidie/t3", "/zhidie/t3/poll", "/zhidie/t3/result", "/zhidie/t3/desktop",
                        "/zhidie/t3/privacy-log", "/zhidie/t3/privacy-owner", "/zhidie/t3/lan-ip"):
                return route(body)
            if path in ("/zhidie/support", "/zhidie/lan/join"):
                auth_started_at = time.time_ns()
                username = self.customer_auth()
                with MUTATION_LOCK:
                    if path == "/zhidie/lan/join":
                        with closing(db()) as con:
                            require_changed_customer_password(con, username, auth_started_at)
                    return route(body, username)
            with MUTATION_LOCK:
                route(body)
        except PlatformError as e:
            self.reply(e.status, {"error": str(e), **e.details})
        except Exception as e:  # never leak internals to clients
            if path == "/zhidie/account/password":
                sys.stderr.write("customer password: internal error\n")
            elif path.startswith("/zhidie/admin/staff/"):
                sys.stderr.write("staff account: internal error\n")
            elif (path.startswith("/zhidie/t3") or path.startswith("/zhidie/go") or path.startswith("/zhidie/admin/tickets")
                    or "/zhidie/go" in self.path):
                sys.stderr.write("one-time link: internal error\n")
            elif path.startswith("/zhidie/update/"):
                sys.stderr.write("host update: internal error\n")
            else:
                sys.stderr.write(f"error: {e!r}\n")
            self.reply(500, {"error": "平台内部错误，请稍后再试"})

    def admin(self, method, path, b):
        action = (method, path.removeprefix("/zhidie/admin/"))
        if action == ("POST", "staff/account"):
            return self.reply(200, set_staff_account(b))
        if action == ("POST", "staff/sync"):
            return self.reply(200, sync_staff_account(b))
        if action == ("GET", "staff/account"):
            query = parse_qs(urlsplit(self.path).query)
            account = staff_account(text_field({"owner": query.get("owner", [""])[0]}, "owner"))
            if account is None:
                return self.reply(200, {"account": None})
            if account["disabled"] == STAFF_ACCOUNT_PENDING:
                return self.reply(200, {**staff_account_view(account), "disabled": False, "pending": True})
            return self.reply(200, staff_account_view(account))
        if action == ("GET", "capabilities"):
            return self.reply(200, {"device_ref": True, "managed_auth": True, "cleanup_snapshot": True,
                                    "stable_download": bool(stable_client_download())})
        if action == ("POST", "tickets"):
            return self.reply(200, new_ticket(b))
        if action == ("POST", "tickets/revoke"):
            peer = text_field(b, "id")
            require_device_ref(get_device(peer), b)
            return self.reply(200, {"revoked": revoke_tickets(peer)})
        if action == ("GET", "tickets"):
            peer = text_field({"id": parse_qs(urlsplit(self.path).query).get("id", [""])[0]}, "id")
            get_device(peer)
            with closing(db()) as con:
                tickets = [{"created": t["created"], "expires": t["expires"], "by": t["by"],
                            "delivered": t["delivered_at"] is not None, "used": t["used_at"] is not None}
                           for t in con.execute("SELECT * FROM tickets WHERE device=? ORDER BY created", (peer,))]
            return self.reply(200, tickets)
        if action == ("GET", "update"):
            return self.reply(200, update_status(arch=current_host_arch()))
        if action == ("POST", "codes"):
            return self.reply(200, new_code(text_field(b, "ref", False), b.get("uses", 1), b.get("hours", 24)))
        if action == ("GET", "devices"):
            now, nodes = time.time(), optional_nodes()
            manifests = {arch: host_manifests(arch) for arch in ("x64", "arm64")}
            with STATE_LOCK, closing(db()) as con:
                devices = []
                sync = sync_states(con)
                for r in con.execute("SELECT * FROM devices ORDER BY name"):
                    arch = effective_host_arch(r, manifests["arm64"])
                    releases = manifests[arch]
                    manifest = releases[effective_host_channel(r, releases)]
                    devices.append(device_view(r, nodes, now, manifest["build"] if manifest else 0, sync, arch=arch))
            return self.reply(200, {"now": now, "devices": devices})
        if action == ("GET", "device/status"):
            query = parse_qs(urlsplit(self.path).query)
            peer = text_field({"id": query.get("id", [""])[0]}, "id")
            try:
                row = get_device(peer)
            except PlatformError as error:
                if error.status == 404:
                    raise PlatformError(404, str(error), code="device_not_found") from None
                raise
            if "ref" in query:
                require_device_ref(row, {"ref": query["ref"][0]})
                if query.get("require_unique_ref") == ["1"]:
                    with closing(db()) as con:
                        if con.execute("SELECT 1 FROM devices WHERE ref=? AND id<>? AND revoked=0",
                                       (row["ref"], peer)).fetchone():
                            raise PlatformError(409, "同一机位存在多个登记设备，暂停新交付")
            return self.reply(200, {"device": device_view(row, optional_nodes())})
        if action == ("POST", "device/uu-handover"):
            peer, ref = text_field(b, "id"), text_field(b, "ref")
            if not re.fullmatch(r"vm:[1-9][0-9]*", ref):
                raise PlatformError(400, "机位编号无效")
            with STATE_LOCK, closing(db()) as con, con:
                if con.execute("SELECT 1 FROM devices WHERE ref=? AND id<>? AND revoked=0",
                               (ref, peer)).fetchone():
                    raise PlatformError(409, "同一机位存在多个登记设备，暂停新交付")
                row = con.execute("SELECT * FROM devices WHERE id=?", (peer,)).fetchone()
                if row is None:
                    return self.reply(200, {"ok": True})
                if row["ref"] not in ("", ref):
                    raise PlatformError(409, "设备与客服台机位不一致")
                if (row["customer"] or row["rotate"] or row["kick"]
                        or delivery_sync_pending(con, peer)):
                    raise PlatformError(409, "请等待旧知迭租约撤权回执再通过 UU 交付")
                cleanup = cleanup_view(row)
                if cleanup.get("local_run"):
                    raise PlatformError(409, "云电脑正在清理数据，请待删除结束后再通过 UU 交付")
                cleanup["epoch"] = secrets.token_hex(16)
                cleanup_save(con, peer, cleanup)
                # Reject a queued assignment that was read before this UU handover.
                con.execute("UPDATE devices SET privacy_lease=? WHERE id=?", (cleanup["epoch"], peer))
            return self.reply(200, {"ok": True})
        if action == ("POST", "device/state"):
            peer, state = text_field(b, "id"), text_field(b, "state")
            row = get_device(peer)
            require_device_ref(row, b)
            if "lease_generation" in b and b["lease_generation"] != row["privacy_lease"]:
                raise PlatformError(409, "租约已变更，请重新对账")
            if state == "assigned" and "ref" in b and "handover_from" not in b and row["customer"]:
                if row["customer"] != b.get("customer"):
                    raise PlatformError(409, "请先完成上一位客户的撤权")
            if state == "assigned" and "ref" in b and not row["customer"]:
                with closing(db()) as con:
                    if row["rotate"] or row["kick"] or delivery_sync_pending(con, peer):
                        raise PlatformError(409, "请等待旧租约撤权回执再交付")
            if (state == "assigned" and "ref" in b and not active_lease(row)
                    and (not row["customer"] or row["customer"] != b.get("customer"))):
                if not row["managed_auth"] or time.time() - row["last_seen"] >= 900:
                    raise PlatformError(409, "被控端能力不足或离线，暂停新交付")
                with closing(db()) as con:
                    if con.execute("SELECT 1 FROM devices WHERE ref=? AND id<>? AND revoked=0",
                                   (row["ref"], peer)).fetchone():
                        raise PlatformError(409, "同一机位存在多个登记设备，暂停新交付")
            if state == "assigned" and ("until" not in b or b["until"] is None):
                raise PlatformError(400, "assigned 需要 until")
            if "handover_from" in b:
                if state != "assigned":
                    raise PlatformError(409, "试用交接需要 assigned 状态")
                with MUTATION_LOCK:
                    row = get_device(peer)
                    if not isinstance(b["handover_from"], str) or not b["handover_from"].startswith("trial-") or row["customer"] != b["handover_from"]:
                        raise PlatformError(409, "试用交接来源与当前客户不一致")
                    t3_prepare_assignment(peer, text_field(b, "customer"), text_field(b, "expire", False), b.get("until"), handover=True)
                    changed = do_trial_handover(peer, text_field(b, "customer"), text_field(b, "expire", False),
                                                b.get("until"), b["handover_from"])
            else:
                release_guard = b if state == "free" and "lease_generation" in b else None
                changed = do_state(peer, state, text_field(b, "customer", False), text_field(b, "expire", False),
                                   b.get("until"), release_guard=release_guard)
            return self.reply(200, {"ok": True, "changed": changed,
                                    "device": device_view(get_device(peer), optional_nodes())})
        if action == ("POST", "device/channel"):
            set_device_channel(text_field(b, "id"), b.get("channel"))
            return self.reply(200, {"ok": True})
        if action == ("POST", "device/rename"):
            peer, name = text_field(b, "id"), text_field(b, "name", limit=64)
            with STATE_LOCK, closing(db()) as con, con:
                require_device_ref(get_device(peer), b)
                con.execute("UPDATE devices SET name=? WHERE id=?", (name, peer))
            enqueue_sync(peer, "ab")
            return self.reply(200, {"ok": True})
        if action == ("POST", "device/hostmon"):
            peer = text_field(b, "id")
            with STATE_LOCK:
                row = get_device(peer)
            if not row["ref"].startswith("host:"):
                raise PlatformError(409, "只有 host: 设备可以设置监控")
            if "hostmon" not in b:
                raise PlatformError(400, "缺少 hostmon")
            payload, sha = "", ""
            if b["hostmon"] is not None:
                value = hostmon_payload(b["hostmon"])
                payload = json.dumps(value)
                sha = h("\0".join(value[key] for key in ("agent", "config", "headers")))
            with STATE_LOCK, closing(db()) as con, con:
                con.execute("UPDATE devices SET hostmon=?, hostmon_sha=? WHERE id=?", (payload, sha, peer))
            return self.reply(200, {"ok": True})
        if action == ("POST", "device/revoke"):
            peer = text_field(b, "id")
            with STATE_LOCK:
                row = get_device(peer)
                require_device_ref(row, b)
            if not row["revoked"]:
                do_end(peer, True)
                with STATE_LOCK, closing(db()) as con, con:
                    con.execute("""UPDATE devices SET revoked=1, rotate=1, kick=1,
                        support_allow=1, debug_h1='', lease_until=0 WHERE id=?""", (peer,))
                lan_cut(peer)
            with STATE_LOCK, closing(db()) as con, con:
                con.execute("UPDATE devices SET hostmon='', hostmon_sha='', hostmon_state='', key_pub='' WHERE id=?", (peer,))
            enqueue_sync(peer, "ab")
            return self.reply(200, {"ok": True})
        if action in (("POST", "users"), ("POST", "users/reset")):
            username = text_field(b, "username")
            create = action[1] == "users"
            note = text_field(b, "note", False, 1024) if create else ""
            with MUTATION_LOCK, closing(db()) as con:
                tok = api_login()
                account = find_user(tok, username)
                uid = account["id"] if account else None
                if create and account is not None:
                    if b.get("require_password") is not True:
                        raise PlatformError(409, "客户账号已存在")
                    if not note or account.get("remark") != note:
                        raise PlatformError(409, "客户账号已存在，无法确认其归属")
                    if not con.execute("SELECT 1 FROM pending_customer_passwords WHERE username=? AND user_id=?",
                                       (username, uid)).fetchone():
                        raise PlatformError(409, "客户账号已存在，无法确认仍待首次设密，请核对账号后走密码重置流程")
                if not create and uid is None:
                    raise PlatformError(400, "客户账号不存在")
                created = create and uid is None
                if created:
                    api("POST", "/admin/user/create", {"username": username, "nickname": username,
                        "group_id": int(ops_env().get("RDAPI_CUSTOMER_GROUP_ID", "1")), "status": 1, "remark": note}, tok)
                    uid = user_id(tok, username)
                    with con:
                        con.execute("INSERT OR REPLACE INTO pending_customer_passwords VALUES (?, ?)", (username, uid))
                password = "".join(secrets.choice("ABCDEFGHJKMNPQRSTUVWXYZabcdefghjkmnpqrstuvwxyz23456789")
                                   for _ in range(10))
                if create:
                    api("POST", "/admin/user/changePwd", {"id": uid, "password": password}, tok)
                    with STATE_LOCK, con:
                        generation = record_customer_password(con, username, uid)
                        sync = set_customer_password_state(con, username, True)
                        revoke_customer_password_grants(con, username, include_links=True)
                    if sync:
                        sync_customer_password_access()
                else:
                    generation = reset_customer_password(con, username, uid, password, tok)
            result = {"password": password, "password_generation": generation}
            if create:
                result.update(username=username, created=created)
            return self.reply(200, result)
        if action == ("GET", "users"):
            query = parse_qs(urlsplit(self.path).query, keep_blank_values=True)
            username = text_field({"username": query.get("username", [""])[0]}, "username")
            account = find_user(api_login(), username)
            exists = account is not None and account["id"] is not None
            with closing(db()) as con:
                peers = [r["id"] for r in con.execute("SELECT id FROM devices WHERE customer=? AND revoked=0",
                                                     (username,))]
                result = {"exists": exists, "devices": peers}
                if "note" in query or query.get("password_generation") == ["1"]:
                    completion = con.execute(
                        """SELECT g.generation FROM customer_password_completions c
                        LEFT JOIN customer_password_generations g ON g.username=c.username
                        WHERE c.username=? AND c.user_id=?""",
                        (username, account["id"])).fetchone() if exists else None
                    if "note" in query:
                        note = text_field({"note": query["note"][0]}, "note", limit=1024)
                        result["owned"] = exists and account.get("remark") == note
                        result["password_set"] = result["owned"] and completion is not None
                    if query.get("password_generation") == ["1"]:
                        result["password_generation"] = (completion["generation"] or None) if completion else None
            return self.reply(200, result)
        if action == ("GET", "lan"):
            with closing(db()) as con:
                owners = {cloudpc_tag(r["id"]): r["customer"] for r in con.execute(
                    "SELECT id, customer FROM devices WHERE customer<>''")}
            nodes = [{"user": next((owners[t] for t in n.get("tags") or [] if t in owners), "")
                      or (n.get("user") or {}).get("displayName") or (n.get("user") or {}).get("name", ""),
                      "name": n.get("name", ""), "ip": node_ip(n), "online": bool(n.get("online"))}
                     for n in optional_nodes()]
            return self.reply(200, {"nodes": nodes})
        raise PlatformError(404, "not found")

    def ip(self):
        return self.redeem_ip()

    def customer_auth(self):
        ip, now = self.ip(), time.monotonic()
        with STATE_LOCK:
            for source, timestamps in list(AUTH_FAILURES.items()):
                current = [entry for entry in timestamps if now - entry[0] < 60]
                if current:
                    AUTH_FAILURES[source] = current
                else:
                    del AUTH_FAILURES[source]
            if len(AUTH_FAILURES.get(ip, [])) >= 20:
                raise PlatformError(429, "请求过于频繁，请稍后再试")
            reservation = (now, object())
            AUTH_FAILURES.setdefault(ip, []).append(reservation)
        bearer = self.headers.get("Authorization", "")
        username = rdapi_username(bearer) if bearer.startswith("Bearer ") else ""
        if not username:
            raise PlatformError(401, "请先登录")
        with STATE_LOCK:
            current = AUTH_FAILURES.get(ip, [])
            if reservation in current:
                current.remove(reservation)
            if not current:
                AUTH_FAILURES.pop(ip, None)
        return username

    def customer_password(self, body, username):
        name = username.lower()
        staff_message = "员工请在客服台「我的知迭」里修改密码"
        with MUTATION_LOCK, closing(db()) as con:
            env = ops_env()
            if (name in ("admin", env.get("RDAPI_OPS_USER", "").lower(),
                         env.get("RDAPI_STAFF_USER", "zhidie-staff").lower())
                    or con.execute("SELECT 1 FROM staff_accounts WHERE username=? COLLATE NOCASE", (username,)).fetchone()
                    or any(user.lower() == name and role in ("support", "admin")
                           for user, role in staff_roles().items())):
                raise PlatformError(403, staff_message)

            old_password, new_password = body.get("old_password"), body.get("new_password")
            if not isinstance(old_password, str) or not old_password:
                raise PlatformError(400, "请输入原密码")
            if not isinstance(new_password, str) or not 8 <= len(new_password) <= 32 or not (
                    any(c.isalpha() for c in new_password) and any(c.isdecimal() for c in new_password)):
                raise PlatformError(400, "新密码须为 8–32 位，并至少包含一个字母和一个数字")
            if new_password == old_password:
                raise PlatformError(400, "新密码不能与原密码相同")

            now = time.monotonic()
            for user, attempts in list(CUSTOMER_PASSWORD_FAILURES.items()):
                active = [failed_at for failed_at in attempts if now - failed_at < 600]
                if active:
                    CUSTOMER_PASSWORD_FAILURES[user] = active
                else:
                    del CUSTOMER_PASSWORD_FAILURES[user]
            if len(CUSTOMER_PASSWORD_FAILURES.get(name, ())) >= 5:
                raise PlatformError(429, "原密码错误次数过多，请稍后再试")
            if not verify_customer_password(username, old_password):
                CUSTOMER_PASSWORD_FAILURES.setdefault(name, []).append(time.monotonic())
                raise PlatformError(400, "原密码错误")

            token = api_login()
            account = find_user(token, username)
            if not account:
                raise PlatformError(401, "请重新登录")
            if account.get("is_admin"):
                raise PlatformError(403, staff_message)
            try:
                api("POST", "/admin/user/changePwd", {"id": account["id"], "password": new_password}, token)
            except (RdapiResponseError, OSError, ValueError, http.client.HTTPException) as e:
                try:
                    changed = verify_customer_password(username, new_password)
                except PlatformError:
                    changed = False
                if not changed:
                    try:
                        unchanged = verify_customer_password(username, old_password)
                    except PlatformError:
                        unchanged = None
                    if unchanged is False:
                        with STATE_LOCK, con:
                            state = customer_password_state(con, username)
                            set_customer_password_state(con, username, bool(state and state["change_required"]))
                            revoke_customer_password_grants(con, username)
                    if unchanged and isinstance(e, RdapiResponseError):
                        raise PlatformError(502, "密码服务拒绝修改密码，请检查新密码后重试") from None
                    raise PlatformError(502, "无法确认改密结果，请尝试用新密码重新登录") from None
            with STATE_LOCK, con:
                record_customer_password(con, username, account["id"])
                sync = set_customer_password_state(con, username, False)
                revoke_customer_password_grants(con, username)
            if sync:
                sync_customer_password_access()
        self.reply(200, {"ok": True})

    def enroll(self, b):
        for key in ("code", "name", "id", "hash", "hostname", "uuid"):
            if not isinstance(b.get(key, ""), str):
                raise PlatformError(400, f"{key} 无效")
        for key in ("code", "name", "id", "hash"):
            if not b.get(key, "").strip():
                raise PlatformError(400, f"缺少 {key}")
        peer = b.get("id")
        if not valid_device_id(peer):
            raise PlatformError(400, "id 无效")
        salt, current_token = text_field(b, "salt", False), text_field(b, "token", False)
        with STATE_LOCK, closing(db()) as con, con:
            con.execute("BEGIN IMMEDIATE")
            now, code_hash = time.time(), h(b["code"].strip())
            device = con.execute("SELECT * FROM devices WHERE id=?", (peer,)).fetchone()
            bound_key = device["key_pub"] if device and not device["revoked"] else ""
            if bound_key and (not self.headers.get("X-Zhidie-Sig")
                              or self.headers.get("X-Zhidie-Pub", "") != bound_key):
                raise PlatformError(403, "这台云电脑已登记设备密钥，请联系客服撤销绑定后重试")
            key_pub = self.verify_device_signature(con, peer, bound_key)
            retry = bool(bound_key and key_pub and device["enroll_code_hash"] == code_hash
                         and 0 <= now - device["enroll_at"] <= 600)
            row = con.execute("SELECT * FROM codes WHERE code_hash=?", (code_hash,)).fetchone()
            if not row or (not retry and (row["uses_left"] <= 0 or row["expires"] < now)):
                raise PlatformError(403, "绑定码无效或已过期")
            if not retry and device and device["customer"] and not device["revoked"] and (
                    not current_token or not hmac.compare_digest(device["token_hash"], h(current_token))):
                raise PlatformError(403, "这台云电脑已分配给客户，请联系客服撤销绑定后重试")
            if device and device["managed_auth"] and not device["revoked"] and device["ref"] and row["ref"] != device["ref"]:
                raise PlatformError(409, "设备已登记在其他机位，请先完成原机位解绑")
            if not retry:
                con.execute("UPDATE codes SET uses_left=uses_left-1 WHERE code_hash=?", (code_hash,))
            token = secrets.token_urlsafe(32)
            con.execute("""INSERT INTO devices (id, name, hostname, uuid, hash, token_hash, last_seen, last_ip, enrolled, ref, salt,
                key_pub, enroll_code_hash, enroll_at)
                VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET name=excluded.name,
                hostname=excluded.hostname, uuid=excluded.uuid, hash=excluded.hash,
                token_hash=excluded.token_hash, rotate=0, kick=0, revoked=0, last_seen=excluded.last_seen,
                last_ip=excluded.last_ip, ref=excluded.ref,
                debug_h1=CASE WHEN devices.salt<>excluded.salt THEN '' ELSE devices.debug_h1 END,
                salt=excluded.salt, key_pub=excluded.key_pub,
                enroll_code_hash=excluded.enroll_code_hash, enroll_at=excluded.enroll_at""",
                        (peer, b["name"].strip()[:64], b.get("hostname", "")[:64], b.get("uuid", "")[:128],
                          b["hash"], h(token), now, self.ip(), now, row["ref"], salt, key_pub, code_hash,
                          device["enroll_at"] if retry else now))
            con.execute("UPDATE tickets SET otp_h1='' WHERE device=? AND used_at IS NULL AND salt<>?",
                        (peer, salt))
            if not row["ref"].startswith("host:"):
                con.execute("UPDATE devices SET hostmon='', hostmon_sha='', hostmon_state='' WHERE id=?", (peer,))
        enqueue_sync(peer, "ab")
        self.reply(200, {"token": token, "device_key_reset": not bool(key_pub)})

    def device(self, b):
        with STATE_LOCK, closing(db()) as con, con:
            row = con.execute("SELECT * FROM devices WHERE id=?", (text_field(b, "id"),)).fetchone()
            token = b.get("token")
            if not row or not isinstance(token, str) or not token or not hmac.compare_digest(row["token_hash"], h(token)):
                raise PlatformError(403, "设备凭证无效")
            key_pub = self.verify_device_signature(con, row["id"], row["key_pub"])
            if key_pub and not row["key_pub"] and not row["revoked"]:
                con.execute("UPDATE devices SET key_pub=? WHERE id=?", (key_pub, row["id"]))
        return row

    def verify_device_signature(self, con, peer, key_pub=""):
        signed = any(self.headers.get("X-Zhidie-" + name) is not None
                     for name in ("Ts", "Nonce", "Sig", "Pub"))
        if not key_pub and not signed:
            return ""
        ts, nonce = self.headers.get("X-Zhidie-Ts", ""), self.headers.get("X-Zhidie-Nonce", "")
        pub = self.headers.get("X-Zhidie-Pub", "")
        if (not re.fullmatch(r"[0-9]{1,19}", ts)
                or not re.fullmatch(r"[A-Za-z0-9_-]{22}", nonce)):
            raise PlatformError(401, "设备签名无效")
        now = int(time.time())
        if abs(now - int(ts)) > 300:
            raise PlatformError(401, "clock", now=now)
        from cryptography.exceptions import InvalidSignature
        try:
            nonce_bytes = base64.urlsafe_b64decode(nonce + "==")
            if base64.urlsafe_b64encode(nonce_bytes).decode().rstrip("=") != nonce:
                raise ValueError()
            if key_pub and pub and pub != key_pub:
                raise ValueError()
            key = base64.b64decode(key_pub or pub, validate=True)
            sig = base64.b64decode(self.headers.get("X-Zhidie-Sig", ""), validate=True)
            if len(key) != 32 or len(sig) != 64:
                raise ValueError()
            message = ("zhidie-dev-v1\n" + urlsplit(self.path).path + "\n" + ts + "\n" + nonce
                       + "\n" + hashlib.sha256(self.raw_body).hexdigest()).encode("utf-8")
            device_crypto().from_public_bytes(key).verify(sig, message)
        except (ValueError, InvalidSignature):
            raise PlatformError(401, "设备签名无效") from None
        con.execute("DELETE FROM nonces WHERE ts<?", (now - 600,))
        try:
            # Store receipt time: a timestamp at the early edge must remain protected for 600 s.
            con.execute("INSERT INTO nonces(device, nonce, ts) VALUES (?,?,?)", (peer, nonce, now))
        except sqlite3.IntegrityError:
            raise PlatformError(401, "设备请求重放") from None
        return base64.b64encode(key).decode()

    def cleanup_local(self, b):
        with STATE_LOCK, closing(db()) as con, con:
            row = self.device(b)
            value = cleanup_view(row)
            held = value.get("local_run", {})
            job = text_field(b, "job", limit=32)
            if not re.fullmatch(r"[0-9a-f]{32}", job):
                raise PlatformError(400, "清理任务无效")
            if b.get("finish") is True:
                if held.get("job") == job:
                    value.pop("local_run", None)
                    cleanup_save(con, row["id"], value)
            else:
                require_cleanup_available(row["id"])
                if (row["revoked"] or b.get("privacy_lease") != row["privacy_lease"]
                        or b.get("epoch") != value.get("epoch", row["privacy_lease"])):
                    raise PlatformError(409, "扫描已失效，请重新扫描")
                expire_t3()
                if row["privacy_job"] or held or T3_JOBS.get(row["id"], {}).get("state") in ("queued", "running"):
                    raise PlatformError(409, "设备正在执行任务，请稍后")
                value["local_run"] = {"job": job}
                cleanup_save(con, row["id"], value)
        return self.reply(200, {"ok": True})

    def connection_known(self, b, username):
        ids = b.get("ids")
        if not isinstance(ids, list) or len(ids) > 100 or not all(valid_device_id(peer) for peer in ids):
            raise PlatformError(400, "设备列表无效")
        with closing(db()) as con:
            peers = [row["id"] for row in con.execute(
                "SELECT id FROM devices WHERE id IN (" + ",".join("?" for _ in ids) + ")", ids)]
        self.reply(200, {"ids": peers})

    def connection_grant(self, b, username, auth_started_at):
        peer = text_field(b, "id", limit=64)
        binding = staff_binding(username)
        staff_user = active_staff_rdapi_user(binding) if binding is not None else None
        with STATE_LOCK, closing(db()) as con, con:
            row = get_device(peer)
            ref = ""
            if "ref" in b:
                ref = text_field(b, "ref", limit=24)
                if not re.fullmatch(r"(?:vm|host):[1-9][0-9]{0,18}", ref):
                    raise PlatformError(400, "机位编号无效")
                require_device_ref(row, b)
                if con.execute("SELECT 1 FROM devices WHERE ref=? AND id<>? AND revoked=0",
                               (ref, peer)).fetchone():
                    raise PlatformError(409, "同一机位存在多个登记设备，暂停连接")
            now = time.time()
            role = connection_role(row, username, now)
            if role == "customer":
                require_changed_customer_password(con, username, auth_started_at)
            if role == "staff":
                binding = staff_binding(username, con)
                if binding is not None and not matches_staff_binding(binding, staff_user):
                    role = ""
            lease_active = lease_left(row, now) != 0
            retry = "retry_password" in b
            if (not row["managed_auth"] and role == "customer" and row["ref"].startswith("vm:")
                    and b.get("legacy_customer") is True and not retry):
                return self.reply(200, {"mode": "legacy"})
            if not row["managed_auth"] or not row["salt"] or not role:
                raise PlatformError(403, "设备未就绪、租期已结束或当前账号没有连接权限")
            until = now + 90
            if retry:
                previous = text_field(b, "retry_password", limit=64)
                previous_h1 = base64.b64encode(hashlib.sha256((previous + row["salt"]).encode()).digest()).decode()
                grant = con.execute("""SELECT until FROM vm_connection_grants WHERE device=? AND h1=?
                    AND ref=? AND lease=? AND account=? AND role=? AND support=? AND until>?""",
                                    (peer, previous_h1, ref, row["privacy_lease"], username, role,
                                     connection_support(row), now)).fetchone()
                if not grant:
                    raise PlatformError(403, "原连接授权已失效，请重新打开客服机位链接")
                until = grant["until"]
            elif role == "staff" and lease_active:
                if b.get("consent") is not True:
                    raise PlatformError(403, "请先取得客户同意", code="consent_required")
                if not row["support_allow"]:
                    debug = text_field(b, "debug_password", False)
                    supplied = base64.b64encode(hashlib.sha256((debug + row["salt"]).encode()).digest()).decode()
                    if not debug or not hmac.compare_digest(supplied, row["debug_h1"]):
                        raise PlatformError(403, "客户已关闭调试，请取得同意并输入调试密码")
            password = secrets.token_urlsafe(32)
            h1 = base64.b64encode(hashlib.sha256((password + row["salt"]).encode()).digest()).decode()
            if lease_active and row["lease_until"]:
                until = min(until, row["lease_until"])
            save_connection_grant(con, row, username, role, h1, until, now,
                                  ref=ref if ref.startswith("vm:") else "")
        self.reply(200, {"password": password, **({"ref": row["ref"]} if "ref" in b else {}),
                         **({"retry_vm_grant": True} if ref.startswith("vm:") else {})})

    def connection_verify(self, b):
        challenge, proof = text_field(b, "challenge"), text_field(b, "proof", limit=44)
        try:
            supplied = base64.b64decode(proof, validate=True)
        except ValueError:
            supplied = b""
        if len(supplied) != 32:
            raise PlatformError(403, "连接未获平台授权")
        with STATE_LOCK, closing(db()) as con, con:
            row = self.device(b)
            now = time.time()
            session = ""
            result = None
            for grant in con.execute("""SELECT *, '' AS ref FROM connection_grants
                    WHERE device=? AND lease=? AND until>?
                    UNION ALL SELECT device, lease, account, role, h1, until, support, ref FROM vm_connection_grants
                    WHERE device=? AND used=0 AND until>?""", (row["id"], row["privacy_lease"], now, row["id"], now)):
                expect = hashlib.sha256(base64.b64decode(grant["h1"]) + challenge.encode()).digest()
                if not hmac.compare_digest(expect, supplied):
                    continue
                ref = grant["ref"]
                if ref and (row["revoked"] or row["ref"] != ref
                            or (grant["lease"] and grant["lease"] != row["privacy_lease"])
                            or con.execute("SELECT 1 FROM devices WHERE ref=? AND id<>? AND revoked=0",
                                           (ref, row["id"])).fetchone()):
                    con.execute("DELETE FROM vm_connection_grants WHERE device=? AND h1=?", (row["id"], grant["h1"]))
                    break
                role = grant["role"]
                if (row["revoked"] or row["kick"] or row["rotate"] or
                        (role == "link" and (not active_lease(row) or not row["support_allow"])) or
                        (role == "staff" and grant["support"] != connection_support(row)) or
                        (role != "link" and connection_role(row, grant["account"], now) != role)):
                    break
                if ref:
                    con.execute("UPDATE vm_connection_grants SET used=1 WHERE device=? AND h1=?", (row["id"], grant["h1"]))
                elif role == "link":
                    con.execute("DELETE FROM connection_grants WHERE device=? AND h1=?", (row["id"], grant["h1"]))
                until = 0 if role == "staff" and lease_left(row, now) == 0 else row["lease_until"]
                result = {"role": role, "lease": row["privacy_lease"], "until": until}
                if role != "staff":
                    break
                session = secrets.token_urlsafe(32)
                con.execute("DELETE FROM staff_connections WHERE until<=?", (now,))
                con.execute("INSERT INTO staff_connections VALUES (?,?,?,?,?,?)",
                            (h(session), row["id"], row["privacy_lease"], grant["account"], grant["support"], now + 30))
                break
        if result is None:
            raise PlatformError(403, "连接未获平台授权")
        if not session:
            return self.reply(200, result)
        self.check_staff_connection(row["id"], h(session))
        sys.stderr.write(f"remote support authorized device={row['id']} account={grant['account']!r}\n")
        return self.reply(200, {**result, "session": session})

    def connection_session(self, b):
        session_hash = h(text_field(b, "session", limit=64))
        peer = self.device(b)["id"]
        self.check_staff_connection(peer, session_hash)
        return self.reply(200, {"ok": True})

    def check_staff_connection(self, peer, session_hash):
        with STATE_LOCK, closing(db()) as con:
            session = con.execute("SELECT * FROM staff_connections WHERE session_hash=? AND device=? AND until>?",
                                  (session_hash, peer, time.time())).fetchone()
        if session is None:
            raise PlatformError(403, "员工会话已失效")
        username = session["account"]
        account = None
        if staff_roles().get(username) in ("support", "admin"):
            binding = staff_binding(username)
            account = active_staff_rdapi_user(binding) if binding is not None else find_user(api_login(), username)
        if account is None or account.get("status") != 1:
            with STATE_LOCK, closing(db()) as con, con:
                con.execute("DELETE FROM staff_connections WHERE account=?", (username,))
                con.execute("DELETE FROM connection_grants WHERE account=? AND role='staff'", (username,))
                con.execute("DELETE FROM vm_connection_grants WHERE account=? AND role='staff'", (username,))
            raise PlatformError(403, "员工会话已失效")
        with STATE_LOCK, closing(db()) as con, con:
            row = get_device(peer)
            binding = staff_binding(username, con)
            now = time.time()
            if (row["privacy_lease"] != session["lease"] or connection_support(row) != session["support"]
                    or (binding is not None and not matches_staff_binding(binding, account))
                    or connection_role(row, username) != "staff" or not con.execute(
                        "UPDATE staff_connections SET until=? WHERE session_hash=? AND until>?",
                        (now + 30, session_hash, now)).rowcount):
                raise PlatformError(403, "员工会话已失效")

    def heartbeat(self, b):
        metrics, build = clean_metrics(b.get("metrics")), reported_build(b.get("build"))
        arch = b.get("arch") if b.get("arch") in ("x64", "arm64") else "x64"
        machine = b.get("machine") if b.get("machine") in ("x64", "arm64") else ""
        sessions, sessions_dropped = privacy_sessions(b.get("privacy_sessions", []))
        os_name = "macos" if b.get("os") == "macos" else "windows"
        hostmon = b.get("hostmon") if isinstance(b.get("hostmon"), dict) else {}
        with host_state_lock():
            row = self.device(b)
            was_managed = bool(row["managed_auth"])
            if row["privacy_job"] and b.get("privacy_idle_job") == row["privacy_job"]:
                with closing(db()) as con, con:
                    con.execute("UPDATE devices SET privacy_job='' WHERE id=?", (row["id"],))
                row = get_device(row["id"])
            reported = {**dict(row), "arch": arch, "machine": machine}
            arm_manifests = host_manifests("arm64") if host_target_arch(reported) == "arm64" else None
            target = effective_host_arch(reported, arm_manifests)
            manifests, now = arm_manifests if target == "arm64" else host_manifests(target), time.time()
            if arm_manifests is None and any(manifests.values()):
                arm_manifests = host_manifests("arm64")
            before = {channel: json.dumps(manifest) for channel, manifest in manifests.items()}
            rows = heartbeat_rollout_rows(manifests, row["id"], target, arm_manifests)
            for channel, manifest in manifests.items():
                if manifest:
                    refresh_channel_rollout(channel, manifests, rows, now, arm_manifests)
            with closing(db()) as con, con:
                store_privacy_sessions(con, row, sessions)
                con.execute("UPDATE devices SET managed_auth=?, cleanup_capable=? WHERE id=?",
                            (b.get("managed_auth") is True, b.get("t3_cleanup_snapshot") is True, row["id"]))
                con.execute("UPDATE devices SET last_seen=?, last_ip=? WHERE id=?", (time.time(), self.ip(), row["id"]))
                con.execute("UPDATE devices SET os=? WHERE id=?", (os_name, row["id"]))
                con.execute("UPDATE devices SET arch=?, machine=? WHERE id=?", (arch, machine, row["id"]))
                if isinstance(hostmon.get("state"), str):
                    con.execute("UPDATE devices SET hostmon_state=? WHERE id=?", (hostmon["state"][:120], row["id"]))
                if metrics:
                    con.execute("UPDATE devices SET metrics=?, metrics_at=? WHERE id=?",
                                (json.dumps(metrics), time.time(), row["id"]))
                if build is not None:
                    con.execute("UPDATE devices SET build=? WHERE id=?", (build, row["id"]))
                if "salt" in b:
                    salt = text_field(b, "salt", False)
                    con.execute("""UPDATE devices SET salt=?, debug_h1=CASE WHEN salt<>? THEN '' ELSE debug_h1 END
                        WHERE id=?""", (salt, salt, row["id"]))
                    con.execute("UPDATE tickets SET otp_h1='' WHERE device=? AND used_at IS NULL AND salt<>?",
                                (row["id"], salt))
            row = get_device(row["id"])
            if bool(row["managed_auth"]) != was_managed:
                enqueue_sync(row["id"], "ab")
            otp, pending_otp = heartbeat_otp(row, b.get("otp_used"), now)
            t3, pending_t3 = heartbeat_t3(row)
            cleanup = cleanup_view(row)
            res = {"rotate": bool(row["rotate"]), "revoked": bool(row["revoked"]),
                   "lease_left": lease_left(row), "kick": bool(row["kick"]), "next": 10 if pending_otp or pending_t3 or cleanup.get("local_run") else 60,
                   "otp": otp,
                   "privacy_lease": row["privacy_lease"],
                   "cleanup_epoch": cleanup.get("epoch", row["privacy_lease"]),
                   "t3_connect_retire": bool(row["t3_connect_active"] and
                       (not active_lease(row) or row["t3_connect_lease"] != row["privacy_lease"])),
                   "privacy_sessions_dropped": sessions_dropped,
                   "support": {"allow": bool(row["support_allow"]),
                               "debug_h1": row["debug_h1"] if active_lease(row) and not row["support_allow"] else ""},
                   "hosts": {} if row["revoked"] else cloudpc_hosts()}
            if row["revoked"]:
                res["device_key_reset"] = True
            if cleanup.get("local_run"):
                res["local_cleanup_job"] = cleanup["local_run"]["job"]
            if t3 and (t3.get("action") == "cleanup-scan" or "cleanup_sid" in t3) and b.get("t3_cleanup_sid") is not True:
                t3 = None
            if t3 and t3.get("action") == "cleanup-run" and b.get("t3_cleanup_snapshot") is not True:
                t3 = None
            if t3 and (t3.get("action") not in ("cleanup-scan", "cleanup-run") or b.get("t3_cleanup_keys") is True):
                res["t3"] = t3
            if row["ref"].startswith("host:"):
                if row["revoked"] or not row["hostmon"]:
                    res["hostmon"] = {"remove": True}
                elif hostmon.get("sha") == row["hostmon_sha"]:
                    res["hostmon"] = {"sha": row["hostmon_sha"]}
                else:
                    res["hostmon"] = {**json.loads(row["hostmon"]), "sha": row["hostmon_sha"]}
            rows[row["id"]] = row
            effective = effective_host_channel(row, manifests)
            for channel, manifest in manifests.items():
                if not manifest:
                    continue
                refresh_channel_rollout(channel, manifests, rows, now, arm_manifests)
                offer = host_update_offer(manifest, row, now) if build is not None and channel == effective else None
                if offer:
                    res["update"] = offer
                    if "signed" in manifest:
                        res["update_signed"] = manifest["signed"]
                if json.dumps(manifest) != before[channel]:
                    save_host_manifest(manifest, channel, target)
        try:
            res["lan"] = lan_for_device(row)
        except Exception as e:  # the LAN is optional; never fail the heartbeat over it
            sys.stderr.write(f"lan: {e!r}\n")
        self.reply(200, res)

    def update_check(self, b):
        with STATE_LOCK:
            row = self.device(b)
            if row["revoked"] or row["os"] == "macos":
                raise PlatformError(403, "设备不支持被控端更新")
            build = reported_build(b.get("build"))
            if not build:
                raise PlatformError(400, "构建号无效")
            arch = effective_host_arch(row)
            manifest = host_manifest("stable", arch)
            if not manifest:
                if arch == "arm64":
                    return self.reply(200, {"status": "latest"})
                raise PlatformError(404, "没有有效的被控端正式版")
            if not host_build_needed({**dict(row), "build": build}, manifest["build"], arch):
                result = {"status": "latest"}
            elif (manifest.get("rollout") or {}).get("paused"):
                result = {"status": "paused"}
            else:
                result = {"status": "available", "update_signed": manifest.get("signed")}
        self.reply(200, result)

    def update_download(self, b):
        with STATE_LOCK:
            row = self.device(b)
            if row["revoked"]:
                raise PlatformError(403, "设备已解绑")
            arch = effective_host_arch(row)
            if "channel" in b:
                if b["channel"] != "stable" or row["os"] == "macos" or not reported_build(b.get("build")):
                    raise PlatformError(400, "手动下载参数无效")
                manifest = host_manifest("stable", arch)
                if not manifest and arch == "arm64":
                    raise PlatformError(404, "没有已发布的被控端版本")
                if (not manifest or manifest["build"] != b["build"] or not manifest.get("signed")
                        or (manifest.get("rollout") or {}).get("paused")):
                    raise PlatformError(409, "正式版已变更或暂停，请重新检查更新")
            else:
                manifests = host_manifests(arch)
                manifest = manifests[effective_host_channel(row, manifests)]
        if not manifest:
            raise PlatformError(404, "没有已发布的被控端版本")
        if not HOST_DOWNLOAD_SLOT.acquire(blocking=False):
            raise PlatformError(503, "回退下载繁忙，请在下个升级窗口重试")
        try:
            self.connection.settimeout(HOST_DOWNLOAD_TIMEOUT)
            with open(Path(UPDATES) / manifest["file"], "rb") as source:
                self.send_response(200)
                self.send_header("Content-Type", "application/octet-stream")
                self.send_header("Content-Length", str(manifest["size"]))
                self.end_headers()
                try:
                    while chunk := source.read(64 * 1024):
                        self.wfile.write(chunk)
                except OSError as e:
                    sys.stderr.write(f"host download: {e!r}\n")
        finally:
            HOST_DOWNLOAD_SLOT.release()
            self.connection.settimeout(HTTP_READ_TIMEOUT)

    def lan_join(self, b, username):
        if not lan_account_allowed(username):
            raise PlatformError(403, "云电脑到期后不能再使用虚拟局域网；续费后可以重新加入")
        with STATE_LOCK:
            now = time.monotonic()
            for user, timestamps in list(LAN_REQUESTS.items()):
                current = [at for at in timestamps if now - at < 60]
                if current:
                    LAN_REQUESTS[user] = current
                else:
                    del LAN_REQUESTS[user]
            requests = LAN_REQUESTS.get(username, [])
            if len(requests) >= 6:
                raise PlatformError(429, "请求过于频繁，请稍后再试")
            LAN_REQUESTS[username] = requests + [now]
        hostname = re.sub(r"[^A-Za-z0-9-]", "-", str(b.get("hostname", "")))[:48].strip("-") or "pc"
        if hostname.startswith("zd-"):
            hostname = "pc-" + hostname
        self.reply(200, {"login_server": HS_URL, "authkey": hs_authkey(username),
                         "hostname": hostname, "user": hs_user_name(username)})

    def rotated(self, b):
        value = text_field(b, "hash")
        with STATE_LOCK, closing(db()) as con, con:
            row = self.device(b)
            if "privacy_lease" in b and b["privacy_lease"] != row["privacy_lease"]:
                raise PlatformError(409, "换密回报的租约代次已失效")
            if row["t3_connect_active"] and row["t3_connect_lease"] != row["privacy_lease"]:
                raise PlatformError(409, "等待宿主确认上一租约的手机连接已停用")
            # A lease can be assigned while the desktop is stopping an already confirmed deletion.
            if row["rotate"] and active_lease(row) and cleanup_view(row).get("local_run"):
                return self.reply(200, {"ok": True})
            con.execute("UPDATE devices SET hash=?, rotate=0, kick=0, last_seen=? WHERE id=?",
                        (value, time.time(), row["id"]))
        enqueue_sync(row["id"], "ab")
        self.reply(200, {"ok": True})

    def kicked(self, b):
        with STATE_LOCK, closing(db()) as con, con:
            row = self.device(b)
            con.execute("UPDATE devices SET kick=0 WHERE id=?", (row["id"],))
        self.reply(200, {"ok": True})

    def support_host(self, b):
        with MUTATION_LOCK, STATE_LOCK:
            row = self.device(b)
            if not active_lease(row):
                raise PlatformError(403, "仅当前租期内的被控端可操作")
            allow = b.get("allow")
            if not isinstance(allow, bool):
                raise PlatformError(400, "allow 必须为布尔值")
            debug_h1 = ""
            if not allow:
                value = b.get("debug_h1")
                if not isinstance(value, str):
                    raise PlatformError(400, "debug_h1 必须为 32 字节的 Base64")
                try:
                    decoded = base64.b64decode(value, validate=True)
                except ValueError:
                    raise PlatformError(400, "debug_h1 必须为 32 字节的 Base64") from None
                if len(decoded) != 32:
                    raise PlatformError(400, "debug_h1 必须为 32 字节的 Base64")
                if not row["salt"]:
                    raise PlatformError(409, "请等待设备上报安全参数")
                debug_h1 = base64.b64encode(decoded).decode()
            changed = bool(row["support_allow"]) != allow or row["debug_h1"] != debug_h1
            if not allow:
                revoke_tickets(row["id"])
            with closing(db()) as con, con:
                con.execute("""UPDATE devices SET support_allow=?, debug_h1=?,
                    rotate=CASE WHEN ? THEN 1 ELSE rotate END WHERE id=?""",
                            (allow, debug_h1, changed and not allow, row["id"]))
        enqueue_sync(row["id"], "ab")
        self.reply(200, {"allow": allow, "has_debug": bool(debug_h1)})

    def t3_owner(self, b, username):
        row = get_device(text_field(b, "id"))
        if row["customer"] != username or row["customer"].startswith("trial-") or not active_lease(row):
            raise PlatformError(403, "仅当前租期内的设备客户可操作")
        return row

    def t3_user(self):
        bearer = self.headers.get("Authorization", "")
        username = rdapi_username(bearer) if bearer.startswith("Bearer ") else ""
        if not username:
            raise PlatformError(401, "请先登录")
        return username

    def t3_desktop(self, b):
        self.t3_user()
        manifest = t3_desktop_manifest()
        if not manifest:
            raise PlatformError(409, "T3 Code 桌面版尚未发布")
        self.reply(200, manifest)

    def privacy_owner(self, b):
        username = self.t3_user()
        with STATE_LOCK:
            try:
                row = self.t3_owner(b, username)
            except PlatformError as error:
                if error.status not in (403, 404):
                    raise
                return self.reply(200, {"owner": False, "lease_end_ms": 0})
            self.reply(200, {"owner": True, "lease_end_ms": int((row["lease_until"] or 0) * 1000),
                             "privacy_lease": row["privacy_lease"]})

    def privacy_log(self, b):
        username = self.t3_user()
        with STATE_LOCK:
            row = self.t3_owner(b, username)
            with closing(db()) as con:
                entries = [dict(r) for r in con.execute("""SELECT kind,who,start_ms,end_ms FROM privacy_sessions
                    WHERE device=? AND lease=? AND customer=? ORDER BY start_ms DESC LIMIT 1000""",
                    (row["id"], row["privacy_lease"], username))]
            self.reply(200, {"lease_end_ms": int((row["lease_until"] or 0) * 1000), "entries": entries})

    def t3_lan_ip(self, b):
        username = self.t3_user()
        with STATE_LOCK:
            row = self.t3_owner(b, username)
        nodes = hs_nodes()
        with STATE_LOCK:
            current = self.t3_owner(b, username)
            if current["privacy_lease"] != row["privacy_lease"]:
                raise PlatformError(409, "租约代次已改变，请重试")
            node = authenticated_cloudpc(nodes, current)
            ip = node_ip(node) if node else ""
            result = {"lan_ip": ip, "t3_ip": ip if ip == current["t3_ip"] and not current["t3_connect_active"] else ""}
        self.reply(200, result)

    def t3(self, b):
        username = self.t3_user()
        with STATE_LOCK:
            row = self.t3_owner(b, username)
            if row["privacy_job"]:
                raise PlatformError(409, "正在等待旧租约密钥任务退出，请稍后重试")
            action, pk = text_field(b, "action"), text_field(b, "pk", limit=64)
            try:
                valid_pk = len(base64.b64decode(pk, validate=True)) == 32
            except ValueError:
                valid_pk = False
            if action not in T3_ACTIONS or not valid_pk:
                raise PlatformError(400, "action 或 pk 无效")
            if action in ("bridge-off", "ssh-remove", "uninstall", "connect-off", "privacy-clear", "cleanup-run"):
                require_confirmation(b, row)
            pending = T3_JOBS.get(row["id"], {})
            if action == "pair" and (row["t3_connect_active"] or
                    pending.get("action") == "connect-on" and pending.get("state") in ("queued", "running")):
                raise PlatformError(409, T3_CONNECT_PAIR_PAUSED)
            bridge = t3_bridge_target(b) if action == "bridge-on" else {}
            bridge.update(t3_ssh_target(b, action) if action.startswith("ssh-") else {})
            if action == "privacy-clear":
                bridge["keys"] = cleanup_keys(b.get("keys"), PRIVACY_KEYS)
            if action == "cleanup-run":
                bridge["keys"] = cleanup_keys(b.get("keys"), PERSONAL_KEYS)
            if action == "cleanup-scan":
                bridge["keys"] = list(PERSONAL_KEYS)
            now = time.time()
            prune_t3_requests(now)
            requests = T3_REQUESTS.get(row["id"], [])
            if len(requests) >= 6:
                raise PlatformError(429, "请求过于频繁，请稍后再试")
            T3_REQUESTS[row["id"]] = requests + [now]
        if action in ("privacy-scan", "privacy-clear", "cleanup-scan", "cleanup-run"):
            with MUTATION_LOCK, STATE_LOCK:
                row = self.t3_owner(b, username)
                if action in ("privacy-clear", "cleanup-run"):
                    require_confirmation(b, row)
                expire_t3()
                old = T3_JOBS.get(row["id"])
                if (row["privacy_job"] or cleanup_view(row).get("local_run")
                        or old and old["state"] in ("queued", "running")):
                    raise PlatformError(409, "设备正在执行任务，请稍后")
                if action in ("cleanup-run", "privacy-clear"):
                    scan_action = "cleanup-scan" if action == "cleanup-run" else "privacy-scan"
                    if (not old or old["state"] != "done" or old["action"] != scan_action
                            or old["job"] != b.get("scan_id") or old["privacy_lease"] != row["privacy_lease"]
                            or time.time() - old.get("finished_at", 0) >= CLEANUP_CONFIRM_TTL
                            or action == "cleanup-run" and not old.get("snapshot")
                            or not valid_cleanup_sid(old.get("scanned_sid"))):
                        raise PlatformError(409, "扫描已失效，请重新扫描并确认")
                    if action == "cleanup-run" and not set(bridge["keys"]) <= {
                            item["key"] for item in old.get("items", []) if item["count"] > 0 and not item["skipped"]}:
                        raise PlatformError(400, "请只选择本次扫描列出的可清理类别")
                    if action == "privacy-clear" and not set(bridge["keys"]) <= set(old.get("scanned_keys", [])):
                        raise PlatformError(400, "请只选择本次扫描列出的可清理类别")
                    bridge["cleanup_sid"] = old["scanned_sid"]
                    if action == "cleanup-run":
                        bridge["scan_id"] = old["job"]
                # The existing host envelope requires version/hash/size; privacy never downloads it.
                job = {"job": secrets.token_hex(16), "action": action, "pk": pk,
                       "version": "0.0.0", "url": "", "sha256": "0" * 64, "size": 1,
                       "owner": username, "token_hash": row["token_hash"], "created": time.time(),
                       "privacy_lease": row["privacy_lease"],
                       "state": "queued", "step": "排队", "ip": "", "port": 0,
                       "healthy": False, "msg": "", **bridge}
                T3_JOBS[row["id"]] = job
            return self.reply(200, {"job": job["job"]})
        nodes = optional_nodes()
        if not authenticated_cloudpc(nodes, row):
            nodes = hs_nodes()
        if not authenticated_cloudpc(nodes, row):
            raise PlatformError(409, "云电脑尚未加入虚拟局域网")
        if "bridge_ip" in bridge and not own_lan_address(nodes, row, username, bridge["bridge_ip"]) \
                and not own_lan_address(hs_nodes(), row, username, bridge["bridge_ip"]):
            raise PlatformError(409, "本机不在当前账号的虚拟局域网中")
        manifest = t3_manifest()
        if not manifest:
            raise PlatformError(409, "T3 Code 尚未发布")
        with STATE_LOCK:
            observed_lease = row["privacy_lease"]
            row = self.t3_owner(b, username)
            if row["privacy_lease"] != observed_lease:
                raise PlatformError(409, "租约代次已改变，请重试")
            if action in ("bridge-off", "ssh-remove", "uninstall", "connect-off"):
                require_confirmation(b, row)
            if row["privacy_job"]:
                raise PlatformError(409, "正在等待旧租约密钥任务退出，请稍后重试")
            expire_t3()
            old = T3_JOBS.get(row["id"])
            if action == "pair" and (row["t3_connect_active"] or
                    old and old["action"] == "connect-on" and old["state"] in ("queued", "running")):
                raise PlatformError(409, T3_CONNECT_PAIR_PAUSED)
            if old and old["state"] in ("queued", "running"):
                raise PlatformError(409, "设备已有 T3 Code 任务")
            job = {**manifest, "job": secrets.token_hex(16), "action": action, "pk": pk,
                   "owner": username, "token_hash": row["token_hash"], "created": time.time(),
                   "privacy_lease": row["privacy_lease"],
                   "state": "queued", "step": "排队", "ip": "", "port": 3773,
                   "healthy": False, "msg": "", **bridge}
            if os.environ.get("ZHIDIE_T3_NARROW") == "1":
                job["peers"] = t3_peers(nodes, row)
            if action == "connect-on":
                if row["t3_connect_active"]:
                    raise PlatformError(409, "手机连接已经开启或正在切换")
                with closing(db()) as con, con:
                    con.execute("UPDATE devices SET t3_connect_active=1, t3_connect_lease=? WHERE id=?",
                                (row["privacy_lease"], row["id"]))
            T3_JOBS[row["id"]] = job
            result = {"job": job["job"]}
        self.reply(200, result)

    def t3_result(self, b):
        address_report = b.get("job") == "address"
        if address_report:
            with STATE_LOCK:
                authenticated = self.device(b)
            nodes = hs_nodes()
        with STATE_LOCK:
            # The initial device check also consumes its signed request nonce.
            row = get_device(text_field(b, "id")) if address_report else self.device(b)
            if b.get("job") == "connect-retired":
                if b.get("privacy_lease") != row["privacy_lease"]:
                    raise PlatformError(409, "租约代次已改变，请重试")
                if row["t3_connect_active"] and row["t3_connect_lease"] == row["privacy_lease"] and active_lease(row):
                    raise PlatformError(409, "当前租约的手机连接仍在使用")
                with closing(db()) as con, con:
                    con.execute("UPDATE devices SET t3_connect_active=0, t3_connect_lease='', t3_ip='' WHERE id=?",
                                (row["id"],))
                return self.reply(200, {"ok": True})
            if address_report:
                ip = text_field(b, "ip", limit=15)
                try:
                    if ipaddress.IPv4Address(ip) not in ipaddress.IPv4Network("100.88.0.0/16"):
                        raise ValueError()
                except ValueError:
                    raise PlatformError(400, "ip 无效") from None
                node = authenticated_cloudpc(nodes, row)
                if (row["token_hash"] != authenticated["token_hash"]
                        or row["privacy_lease"] != authenticated["privacy_lease"] or node is None or node_ip(node) != ip):
                    raise PlatformError(409, "无法核验云电脑当前的局域网地址")
                with closing(db()) as con, con:
                    con.execute("UPDATE devices SET t3_ip=? WHERE id=?", (ip, row["id"]))
                if row["id"] in T3_JOBS:
                    T3_JOBS[row["id"]]["ip"] = ip
                return self.reply(200, {"ok": True})
            expire_t3()
            job = T3_JOBS.get(row["id"])
            if not job or job["job"] != text_field(b, "job"):
                raise PlatformError(404, "任务不存在")
            if (row["privacy_lease"] != job.get("privacy_lease")
                    or job["action"].startswith(("privacy-", "cleanup-"))
                    and b.get("privacy_lease") != job.get("privacy_lease")):
                raise PlatformError(409, "密钥任务租约已失效")
            connect_finished = (job["action"] == "connect-on" and job["state"] == "done"
                                and b.get("connect_finished") is True and b.get("privacy_lease") == row["privacy_lease"])
            if job["state"] != "running" and not connect_finished:
                return self.reply(200, {"ok": True})
            state = text_field(b, "state")
            if state not in ("running", "done", "failed"):
                raise PlatformError(400, "state 无效")
            if job["action"].startswith(("privacy-", "cleanup-")) and state == "running":
                with closing(db()) as con, con:
                    con.execute("UPDATE devices SET privacy_job=? WHERE id=?", (job["job"], row["id"]))
            if job["action"].startswith("cleanup-"):
                fields = "items" if job["action"] == "cleanup-scan" else "done"
                checked = cleanup_fields(b.get(fields, []), fields == "items", PERSONAL_KEYS if fields == "items" else job["keys"])
                if state != "running":
                    job[fields] = checked
            if state == "done" and job["action"] == "privacy-scan":
                scanned_keys = b.get("scanned_keys", [])
                job["scanned_keys"] = cleanup_keys(scanned_keys, PRIVACY_KEYS) if scanned_keys != [] else []
            if state == "done" and job["action"] in ("cleanup-scan", "privacy-scan"):
                # Older hosts may still report a read-only scan. Their results cannot authorize deletion.
                sid = b.get("cleanup_sid")
                if valid_cleanup_sid(sid):
                    job["scanned_sid"] = sid
                job["finished_at"] = time.time()
                job["snapshot"] = b.get("cleanup_snapshot") is True
            sealed = text_field(b, "sealed", False, 4096)
            if sealed:
                try:
                    if not 48 < len(base64.b64decode(sealed, validate=True)) <= 3072:
                        raise ValueError()
                except ValueError:
                    raise PlatformError(400, "sealed 无效") from None
            ip = text_field(b, "ip", False, 45)
            if ip:
                try:
                    if ipaddress.ip_address(ip) not in ipaddress.ip_network("100.88.0.0/16"):
                        raise ValueError()
                except ValueError:
                    raise PlatformError(400, "ip 无效") from None
            port = b.get("port", 3773)
            if type(port) is not int or not 0 <= port <= 65535:
                raise PlatformError(400, "port 无效")
            version = text_field(b, "version", False, 64) if "version" in b else job["version"]
            if version and not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
                raise PlatformError(400, "version 无效")
            if state == "running":
                version, ip = version or job["version"], ip or job["ip"]
            if "connect_active" in b:
                if type(b["connect_active"]) is not bool:
                    raise PlatformError(400, "connect_active 必须为布尔值")
                job["connect_active"] = b["connect_active"]
                with closing(db()) as con, con:
                    con.execute("UPDATE devices SET t3_connect_active=?, t3_connect_lease=? WHERE id=?",
                                (b["connect_active"], row["privacy_lease"] if b["connect_active"] else "", row["id"]))
            job.update(state=state, step=text_field(b, "step", False), ip=ip, port=port,
                       version=version, healthy=b.get("healthy") is True, msg=text_field(b, "msg", False, 512))
            if sealed and state == "done":
                job["sealed"] = sealed
            elif state == "failed":
                job.pop("sealed", None)
            if not job["action"].startswith(("privacy-", "cleanup-")):
                t3_summary(row["id"], job)
        self.reply(200, {"ok": True})

    def t3_poll(self, b):
        username = self.t3_user()
        with STATE_LOCK:
            row = self.t3_owner(b, username)
            expire_t3()
            job = T3_JOBS.get(row["id"])
            if not job or job["job"] != text_field(b, "job") or job["owner"] != username:
                raise PlatformError(404, "任务不存在")
            result = {k: job[k] for k in ("state", "step", "version", "ip", "port", "healthy", "msg")}
            result["ip"] = row["t3_ip"]
            for key in ("items", "done"):
                if key in job:
                    result[key] = job[key]
            if "connect_active" in job:
                result["connect_active"] = job["connect_active"]
            if "sealed" in job:
                result["sealed"] = job.pop("sealed")
        self.reply(200, result)

    def support(self, b, username):
        with STATE_LOCK:
            row = get_device(text_field(b, "id"))
            if row["customer"] != username or not active_lease(row):
                raise PlatformError(403, "仅当前租期内的设备客户可操作")
            if "allow" in b:
                allow = b["allow"]
                if not isinstance(allow, bool):
                    raise PlatformError(400, "allow 必须为布尔值")
                debug_h1 = ""
                if not allow:
                    password = b.get("debug_password")
                    if not isinstance(password, str) or not 6 <= len(password) <= 32:
                        raise PlatformError(400, "调试密码必须为 6–32 位")
                    if not row["salt"]:
                        raise PlatformError(409, "请等待设备上报安全参数")
                    debug_h1 = base64.b64encode(hashlib.sha256((password + row["salt"]).encode()).digest()).decode()
                changed = bool(row["support_allow"]) != allow or row["debug_h1"] != debug_h1
                if not allow:
                    revoke_tickets(row["id"])
                with closing(db()) as con, con:
                    con.execute("""UPDATE devices SET support_allow=?, debug_h1=?,
                        rotate=CASE WHEN ? THEN 1 ELSE rotate END WHERE id=?""",
                                (allow, debug_h1, changed and not allow, row["id"]))
        if "allow" in b:
            enqueue_sync(row["id"], "ab")
            with STATE_LOCK:
                row = get_device(row["id"])
        self.reply(200, {"allow": bool(row["support_allow"]), "has_debug": bool(row["debug_h1"])})


# ---------------- CLI ----------------

def retry_wireguard_listener(stop):
    next_warning = time.monotonic() + 60
    while not stop.wait(5):
        try:
            wireguard = ThreadingHTTPServer(LISTEN, Handler)
        except OSError as error:
            now = time.monotonic()
            if now >= next_warning:
                sys.stderr.write(f"listen {LISTEN}: {error!r}; retrying every 5 seconds\n")
                next_warning = now + 60
            continue
        with wireguard:
            worker = threading.Thread(target=wireguard.serve_forever, daemon=True)
            worker.start()
            try:
                stop.wait()
            finally:
                wireguard.shutdown()
                worker.join()
        return


def serve_http():
    with ExitStack() as stack:
        local = stack.enter_context(ThreadingHTTPServer(LISTEN_LOCAL, Handler))
        worker = None
        retry_worker = None
        stop = threading.Event()
        try:
            wireguard = stack.enter_context(ThreadingHTTPServer(LISTEN, Handler))
        except OSError as error:
            sys.stderr.write(f"listen {LISTEN}: {error!r}; continuing on {LISTEN_LOCAL}, retrying every 5 seconds\n")
            retry_worker = threading.Thread(target=retry_wireguard_listener, args=(stop,), daemon=True)
            retry_worker.start()
        else:
            worker = threading.Thread(target=wireguard.serve_forever, daemon=True)
            worker.start()
        try:
            local.serve_forever()
        finally:
            stop.set()
            if retry_worker is not None:
                retry_worker.join()
            if worker is not None:
                wireguard.shutdown()
                worker.join()


def set_device_channel(peer, channel):
    update_channel(channel)
    with STATE_LOCK, closing(db()) as con, con:
        get_device(peer)
        con.execute("UPDATE devices SET channel=? WHERE id=?", (channel, peer))


def cmd_channel(a):
    set_device_channel(a.peer_id, a.channel)
    run_sync_jobs(peer=a.peer_id)
    print(json.dumps({"id": a.peer_id, "channel": a.channel}, ensure_ascii=False))


def cmd_publish_client(a):
    print(json.dumps(publish_client(a.manifest, a.channel, arch=a.arch), ensure_ascii=False))


def cmd_promote_client(a):
    print(json.dumps(promote_client(arch=a.arch), ensure_ascii=False))


def cmd_promote_host(a):
    print(json.dumps(promote_host(a.canary, a.batch, a.arch), ensure_ascii=False))


def publish_t3_pair(version, sha256, size, url, desktop_sha256, desktop_size, desktop_url):
    """Both T3 Code manifests at one version, each checked before either is written."""
    validate_t3_manifest({"version": version, "sha256": sha256, "size": size, "url": url})
    validate_t3_desktop_manifest({"version": version, "sha256": desktop_sha256, "size": desktop_size,
                                  "url": desktop_url})
    return {"t3": publish_t3(version, sha256, size, url, pair=True),
            "desktop": publish_t3_desktop(version, desktop_sha256, desktop_size, desktop_url, pair=True)}


def cmd_publish_t3_pair(a):
    print(json.dumps(publish_t3_pair(a.version, a.sha256, a.size, a.url,
                                     a.desktop_sha256, a.desktop_size, a.desktop_url), ensure_ascii=False))


def cmd_publish_t3(a):
    print(json.dumps(publish_t3(a.version, a.sha256, a.size, a.url), ensure_ascii=False))


def cmd_publish_t3_desktop(a):
    print(json.dumps(publish_t3_desktop(a.version, a.sha256, a.size, a.url), ensure_ascii=False))


def cmd_publish_host(a):
    if (a.signed is None) == (not a.unsigned):
        raise PlatformError(400, "请用 --signed 提供签名清单；仅兼容 v10 的未签名发布须显式加 --unsigned（两者不能同时使用）")
    if a.unsigned:
        if a.channel == "stable":
            raise PlatformError(400, "正式版需要含版本号的被控端签名清单")
        sys.stderr.write("warning: 未签名发布，只有 v10 被控端会更新；v11 及以上会忽略此版本，金丝雀若为 v11 灰度会停住\n")
    print(json.dumps(publish_host(a.installer, a.build, a.notes, a.url, a.canary, a.batch,
                                  a.no_upload, a.skip_url_check, a.signed,
                                  channel=a.channel, version=a.version, arch=getattr(a, "arch", "x64")), ensure_ascii=False))


def cmd_update_status(a):
    if a.cmd == "update-resume":
        result = update_status(resume=True, channel=a.channel, arch=a.arch)
    else:
        stable, test = update_status(arch=a.arch), update_status(channel="test", arch=a.arch)
        result = {"stable": stable, "test": test} if test is not None else stable
    print(json.dumps(result, ensure_ascii=False))


def cmd_new_code(a):
    code = new_code(uses=a.uses, hours=a.hours)["code"]
    print(f"绑定码：{code}（可用 {a.uses} 次，{a.hours} 小时内有效）")


def cmd_devices(a):
    now = time.time()
    with closing(db()) as con:
        for r in con.execute("SELECT * FROM devices ORDER BY name"):
            online = "在线" if r["last_seen"] and now - r["last_seen"] < 900 else "离线"
            print(f"{r['id']:>12}  {r['name']:<16} {online}  客户={r['customer'] or '-'}  到期={r['expire'] or '-'}"
                  f"  待换密码={'是' if r['rotate'] else '否'}  arch={r['arch']}  machine={r['machine'] or '-'}")


def cmd_assign(a):
    with MUTATION_LOCK:
        t3_prepare_assignment(a.peer_id, a.username, a.expire, a.until)
        do_assign(a.peer_id, a.username, a.expire, a.until)
    run_sync_jobs(peer=a.peer_id)
    print(f"已分配 {a.peer_id} 给 {a.username}")


def _end(a, remove):
    do_end(a.peer_id, remove)
    run_sync_jobs(peer=a.peer_id)
    print(f"{a.peer_id} 已{'收回' if remove else '标记到期'}，被控端将在下次心跳换密码并断开会话")


def cmd_lan(a):
    def owner(n):
        u = n.get("user") or {}
        return ",".join(n.get("tags") or []) or u.get("displayName") or u.get("name", "-")
    for n in sorted(hs_nodes(), key=lambda n: (owner(n), n.get("name", ""))):
        ips = ",".join(i for i in n.get("ipAddresses") or [] if "." in i)
        print(f"{owner(n):<16} {n.get('name', ''):<24} {ips:<14} {'在线' if n.get('online') else '离线'}")


def main():
    p = argparse.ArgumentParser()
    sub = p.add_subparsers(dest="cmd", required=True)
    sub.add_parser("serve")
    s = sub.add_parser("new-code"); s.add_argument("--uses", type=int, default=1); s.add_argument("--hours", type=float, default=24)
    sub.add_parser("devices")
    s = sub.add_parser("assign"); s.add_argument("peer_id"); s.add_argument("username"); s.add_argument("--expire", default=""); s.add_argument("--until", type=float)
    s = sub.add_parser("expire"); s.add_argument("peer_id")
    s = sub.add_parser("release"); s.add_argument("peer_id")
    sub.add_parser("lan")
    s = sub.add_parser("channel"); s.add_argument("peer_id"); s.add_argument("channel", choices=("test", "stable"))
    s = sub.add_parser("publish-host"); s.add_argument("installer"); s.add_argument("--build", type=int, required=True); s.add_argument("--notes", default="")
    s.add_argument("--version", required=True)
    s.add_argument("--channel", choices=("test", "stable"), default="stable")
    s.add_argument("--arch", choices=("x64", "arm64"), default="x64")
    s.add_argument("--signed", type=Path); s.add_argument("--unsigned", action="store_true")
    s.add_argument("--url"); s.add_argument("--canary"); s.add_argument("--batch", type=int, default=5)
    s.add_argument("--no-upload", action="store_true"); s.add_argument("--skip-url-check", action="store_true")
    s = sub.add_parser("publish-client"); s.add_argument("manifest")
    s.add_argument("--channel", choices=("test", "stable"), default="stable")
    s.add_argument("--arch", choices=("x64", "arm64"), default="x64")
    s = sub.add_parser("promote-client"); s.add_argument("--arch", choices=("x64", "arm64"), default="x64")
    s = sub.add_parser("promote-host"); s.add_argument("--canary"); s.add_argument("--batch", type=int, default=5)
    s.add_argument("--arch", choices=("x64", "arm64"), default="x64")
    s = sub.add_parser("publish-t3"); s.add_argument("--version", required=True); s.add_argument("--sha256", required=True)
    s.add_argument("--size", type=int, required=True); s.add_argument("--url", required=True)
    s = sub.add_parser("publish-t3-desktop"); s.add_argument("--version", required=True); s.add_argument("--sha256", required=True)
    s.add_argument("--size", type=int, required=True); s.add_argument("--url", required=True)
    s = sub.add_parser("publish-t3-pair"); s.add_argument("--version", required=True); s.add_argument("--sha256", required=True)
    s.add_argument("--size", type=int, required=True); s.add_argument("--url", required=True)
    s.add_argument("--desktop-sha256", required=True); s.add_argument("--desktop-size", type=int, required=True)
    s.add_argument("--desktop-url", required=True)
    s = sub.add_parser("update-status"); s.add_argument("--arch", choices=("x64", "arm64"), default="x64")
    s = sub.add_parser("update-resume"); s.add_argument("--channel", choices=("test", "stable"), default="stable")
    s.add_argument("--arch", choices=("x64", "arm64"), default="x64")
    a = p.parse_args()
    if a.cmd == "serve":
        device_crypto()
        otp_key()
        db().close()
        stop = threading.Event()
        worker = threading.Thread(target=expiry_loop, args=(stop,), daemon=True)
        sync_worker = threading.Thread(target=sync_loop, args=(stop,), daemon=True)
        worker.start()
        sync_worker.start()
        try:
            serve_http()
        finally:
            stop.set()
            SYNC_WAKE.set()
            worker.join(timeout=1)
            sync_worker.join(timeout=1)
    else:
        try:
            {"new-code": cmd_new_code, "devices": cmd_devices, "assign": cmd_assign,
             "expire": lambda x: _end(x, False), "release": lambda x: _end(x, True), "lan": cmd_lan,
             "publish-host": cmd_publish_host, "update-status": cmd_update_status, "update-resume": cmd_update_status,
             "publish-client": cmd_publish_client, "promote-client": cmd_promote_client,
             "promote-host": cmd_promote_host, "channel": cmd_channel, "publish-t3": cmd_publish_t3,
             "publish-t3-desktop": cmd_publish_t3_desktop, "publish-t3-pair": cmd_publish_t3_pair}[a.cmd](a)
        except PlatformError as e:
            raise SystemExit(str(e)) from None


if __name__ == "__main__":
    main()
