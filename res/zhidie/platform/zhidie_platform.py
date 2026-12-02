#!/usr/bin/env python3
"""知迭云电脑 cloud-PC binding service and admin CLI.

Runs on the ID server next to rustdesk-api (stdlib only). Public routes, reached through
https://rdapi.fancr.top/zhidie/... :
  POST /zhidie/enroll     {code, name, id, uuid, hostname, hash} -> {token}
  POST /zhidie/heartbeat  {id, token}                            -> {rotate, revoked}
  POST /zhidie/rotated    {id, token, hash}                      -> {ok}
Only machines bound with a one-time code ever talk to it; it stores the password hash a
controller would store, never a password.

CLI (root, on the server):
  zhidie_platform.py serve
  zhidie_platform.py new-code [--uses N] [--hours H]
  zhidie_platform.py devices
  zhidie_platform.py assign <peer_id> <username> [--expire YYYY-MM-DD]
  zhidie_platform.py expire <peer_id>          # card greyed out + password rotated
  zhidie_platform.py release <peer_id>         # removed from the customer + password rotated
"""
import argparse
import hashlib
import json
import secrets
import sqlite3
import sys
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

DB = "/opt/zhidie-platform/platform.db"
# Reached locally and from the HK entry over WireGuard; nft (zhidie_guard) drops other sources.
LISTEN = ("0.0.0.0", 21120)
RDAPI = "http://127.0.0.1:21114/api"
OPS_ENV = "/etc/zhidie/rdapi-ops.env"
# Direct addresses for bound cloud PCs (they sit next to the servers and skip the HK entry).
# Override without a client rebuild by writing the same JSON to /etc/zhidie/cloudpc-hosts.json.
CLOUDPC_HOSTS_FILE = "/etc/zhidie/cloudpc-hosts.json"
CLOUDPC_HOSTS_DEFAULT = {"rd.fancr.top": "47.80.64.97", "relay.fancr.top": "43.160.221.131"}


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
    CREATE TABLE IF NOT EXISTS devices (id TEXT PRIMARY KEY, name TEXT, hostname TEXT, uuid TEXT,
      hash TEXT, token_hash TEXT, customer TEXT DEFAULT '', expire TEXT DEFAULT '',
      rotate INTEGER DEFAULT 0, revoked INTEGER DEFAULT 0, last_seen REAL, last_ip TEXT, enrolled REAL);
    """)
    return con


def h(s):
    return hashlib.sha256(s.encode()).hexdigest()


# ---------------- rustdesk-api admin ----------------
def _ops():
    env = dict(l.strip().split("=", 1) for l in open(OPS_ENV) if "=" in l)
    return env["RDAPI_OPS_USER"], env["RDAPI_OPS_PASSWORD"]


def api(method, path, body=None, token=None):
    req = urllib.request.Request(RDAPI + path, method=method,
                                 data=json.dumps(body).encode() if body is not None else None)
    req.add_header("Content-Type", "application/json")
    if token:
        req.add_header("api-token", token)
    with urllib.request.urlopen(req, timeout=15) as r:
        res = json.loads(r.read().decode())
    if res.get("code") not in (0, None):
        raise RuntimeError(f"{path}: {res.get('message')}")
    return res.get("data")


def api_login():
    u, p = _ops()
    return api("POST", "/admin/login", {"username": u, "password": p, "platform": "web"})["token"]


def user_id(tok, username):
    data = api("GET", f"/admin/user/list?page=1&page_size=100&username={username}", token=tok)
    for u in data.get("list") or []:
        if u["username"] == username:
            return u["id"]
    raise SystemExit(f"rustdesk-api 里没有用户 {username}")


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


def set_ab_hash(peer_id, new_hash):
    tok = api_login()
    for r in ab_rows(tok, peer_id):
        r["hash"] = new_hash
        api("POST", "/admin/address_book/update", r, tok)


# ---------------- HTTP service ----------------
class Handler(BaseHTTPRequestHandler):
    server_version = "zhidie-platform"

    def log_message(self, fmt, *args):
        sys.stderr.write("%s %s\n" % (self.headers.get("CF-Connecting-IP", "-"), fmt % args))

    def reply(self, code, obj):
        data = json.dumps(obj, ensure_ascii=False).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        try:
            n = min(int(self.headers.get("Content-Length", 0)), 8192)
            body = json.loads(self.rfile.read(n) or b"{}")
            route = {"/zhidie/enroll": self.enroll, "/zhidie/heartbeat": self.heartbeat,
                     "/zhidie/rotated": self.rotated}.get(self.path)
            if not route:
                return self.reply(404, {"error": "not found"})
            route(body)
        except Exception as e:  # never leak internals to clients
            sys.stderr.write(f"error: {e!r}\n")
            self.reply(500, {"error": "平台内部错误，请稍后再试"})

    def ip(self):
        return self.headers.get("CF-Connecting-IP") or self.client_address[0]

    def enroll(self, b):
        for k in ("code", "name", "id", "hash"):
            if not str(b.get(k, "")).strip():
                return self.reply(400, {"error": f"缺少 {k}"})
        con = db()
        with con:
            row = con.execute("SELECT * FROM codes WHERE code_hash=?", (h(b["code"].strip()),)).fetchone()
            if not row or row["uses_left"] <= 0 or row["expires"] < time.time():
                return self.reply(403, {"error": "绑定码无效或已过期"})
            con.execute("UPDATE codes SET uses_left=uses_left-1 WHERE code_hash=?", (row["code_hash"],))
            token = secrets.token_urlsafe(32)
            con.execute("""INSERT INTO devices (id, name, hostname, uuid, hash, token_hash, last_seen, last_ip, enrolled)
                VALUES (?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET name=excluded.name,
                hostname=excluded.hostname, uuid=excluded.uuid, hash=excluded.hash,
                token_hash=excluded.token_hash, rotate=0, revoked=0, last_seen=excluded.last_seen,
                last_ip=excluded.last_ip""",
                        (b["id"], b["name"].strip()[:64], str(b.get("hostname", ""))[:64],
                         str(b.get("uuid", ""))[:128], b["hash"], h(token), time.time(), self.ip(), time.time()))
        cust = con.execute("SELECT customer FROM devices WHERE id=?", (b["id"],)).fetchone()["customer"]
        if cust:
            set_ab_hash(b["id"], b["hash"])
        self.reply(200, {"token": token})

    def device(self, b):
        con = db()
        row = con.execute("SELECT * FROM devices WHERE id=?", (str(b.get("id", "")),)).fetchone()
        if not row or not b.get("token") or row["token_hash"] != h(b["token"]):
            self.reply(403, {"error": "设备凭证无效"})
            return None, None
        return con, row

    def heartbeat(self, b):
        con, row = self.device(b)
        if not row:
            return
        with con:
            con.execute("UPDATE devices SET last_seen=?, last_ip=? WHERE id=?", (time.time(), self.ip(), row["id"]))
        self.reply(200, {"rotate": bool(row["rotate"]), "revoked": bool(row["revoked"]),
                         "hosts": {} if row["revoked"] else cloudpc_hosts()})

    def rotated(self, b):
        con, row = self.device(b)
        if not row:
            return
        if not str(b.get("hash", "")).strip():
            return self.reply(400, {"error": "缺少 hash"})
        with con:
            con.execute("UPDATE devices SET hash=?, rotate=0, last_seen=? WHERE id=?", (b["hash"], time.time(), row["id"]))
        if row["customer"] and row["expire"] != "expired":
            set_ab_hash(row["id"], b["hash"])
        self.reply(200, {"ok": True})


# ---------------- CLI ----------------
def cmd_new_code(a):
    code = "-".join(secrets.token_hex(2).upper() for _ in range(3))
    con = db()
    with con:
        con.execute("INSERT INTO codes VALUES (?,?,?,?)", (h(code), a.uses, time.time() + a.hours * 3600, time.time()))
    print(f"绑定码：{code}（可用 {a.uses} 次，{a.hours} 小时内有效）")


def cmd_devices(a):
    now = time.time()
    for r in db().execute("SELECT * FROM devices ORDER BY name"):
        online = "在线" if r["last_seen"] and now - r["last_seen"] < 900 else "离线"
        print(f"{r['id']:>12}  {r['name']:<16} {online}  客户={r['customer'] or '-'}  到期={r['expire'] or '-'}"
              f"  待换密码={'是' if r['rotate'] else '否'}")


def cmd_assign(a):
    con = db()
    row = con.execute("SELECT * FROM devices WHERE id=?", (a.peer_id,)).fetchone()
    if not row:
        raise SystemExit("这台云电脑还没有绑定到平台")
    tok = api_login()
    if row["customer"] and row["customer"] != a.username:
        old = user_id(tok, row["customer"])
        for r in ab_rows(tok, a.peer_id, old):
            api("POST", "/admin/address_book/delete", {"row_id": r["row_id"], "id": r["row_id"]}, tok)
    uid = user_id(tok, a.username)
    tags = [f"到期:{a.expire}"] if a.expire else []
    existing = ab_rows(tok, a.peer_id, uid)
    body = {"id": a.peer_id, "alias": row["name"], "hostname": row["hostname"], "platform": "Windows",
            "user_id": uid, "collection_id": 0, "tags": tags, "hash": row["hash"]}
    if existing:
        body["row_id"] = existing[0]["row_id"]
        api("POST", "/admin/address_book/update", body, tok)
    else:
        api("POST", "/admin/address_book/create", body, tok)
    changed_owner = bool(row["customer"]) and row["customer"] != a.username
    with con:
        con.execute("UPDATE devices SET customer=?, expire=?, rotate=? WHERE id=?",
                    (a.username, a.expire or "", 1 if changed_owner else row["rotate"], a.peer_id))
    print(f"已分配 {a.peer_id}（{row['name']}）给 {a.username}" + ("，旧客户已移除，密码将在 5 分钟内更换" if changed_owner else ""))


def _end(a, remove):
    con = db()
    row = con.execute("SELECT * FROM devices WHERE id=?", (a.peer_id,)).fetchone()
    if not row or not row["customer"]:
        raise SystemExit("这台云电脑当前没有分配给客户")
    tok = api_login()
    for r in ab_rows(tok, a.peer_id, user_id(tok, row["customer"])):
        if remove:
            api("POST", "/admin/address_book/delete", {"row_id": r["row_id"], "id": r["row_id"]}, tok)
        else:
            r["tags"], r["hash"] = ["已到期"], ""
            api("POST", "/admin/address_book/update", r, tok)
    with con:
        con.execute("UPDATE devices SET rotate=1, expire=?, customer=? WHERE id=?",
                    ("expired" if not remove else "", "" if remove else row["customer"], a.peer_id))
    print(f"{a.peer_id} 已{'收回' if remove else '标记到期'}，密码将在 5 分钟内更换，旧客户保存的密码随即失效")


def main():
    p = argparse.ArgumentParser()
    sub = p.add_subparsers(dest="cmd", required=True)
    sub.add_parser("serve")
    s = sub.add_parser("new-code"); s.add_argument("--uses", type=int, default=1); s.add_argument("--hours", type=float, default=24)
    sub.add_parser("devices")
    s = sub.add_parser("assign"); s.add_argument("peer_id"); s.add_argument("username"); s.add_argument("--expire", default="")
    s = sub.add_parser("expire"); s.add_argument("peer_id")
    s = sub.add_parser("release"); s.add_argument("peer_id")
    a = p.parse_args()
    if a.cmd == "serve":
        db().close()
        ThreadingHTTPServer(LISTEN, Handler).serve_forever()
    else:
        {"new-code": cmd_new_code, "devices": cmd_devices, "assign": cmd_assign,
         "expire": lambda x: _end(x, False), "release": lambda x: _end(x, True)}[a.cmd](a)


if __name__ == "__main__":
    main()
