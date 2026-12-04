"""Local contract tests; no rustdesk-api, Headscale or production network access."""
import argparse
import base64
import copy
import datetime
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import sqlite3
import shutil
import threading
import time
import unittest
import uuid
from contextlib import closing, redirect_stderr, redirect_stdout
from concurrent.futures import ThreadPoolExecutor
from email.message import Message
from unittest.mock import MagicMock, patch
from urllib.parse import parse_qs, urlsplit


SPEC = importlib.util.spec_from_file_location("zhidie_platform", Path(__file__).with_name("zhidie_platform.py"))
p = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(p)

SIGN_SPEC = importlib.util.spec_from_file_location("sign_client_manifest", Path(__file__).with_name("sign_client_manifest.py"))
s = importlib.util.module_from_spec(SIGN_SPEC)
SIGN_SPEC.loader.exec_module(s)


class FakeServices:
    def __init__(self):
        self.users = {"kh1": 1, "kh2": 2, "zhidie-staff": 3}
        self.rows = []
        self.nodes = []
        self.calls = []
        self.passwords = {}
        self.next_row = 1

    def api(self, method, path, body=None, token=None):
        self.calls.append((method, path, copy.deepcopy(body)))
        url = urlsplit(path)
        q = parse_qs(url.query)
        if path == "/admin/login":
            return {"token": "ops-token"}
        assert token == "ops-token", (method, path)
        if url.path == "/admin/user/list":
            username = q["username"][0]
            return {"list": [{"username": u, "id": uid} for u, uid in self.users.items() if username in u]}
        if path == "/admin/user/create":
            assert set(body) == {"username", "nickname", "group_id", "status", "remark"}
            assert body["username"] not in self.users
            self.users[body["username"]] = max(self.users.values(), default=0) + 1
            return None
        if path == "/admin/user/changePwd":
            assert set(body) == {"id", "password"}
            assert 4 <= len(body["password"]) <= 32
            self.passwords[body["id"]] = body["password"]
            return None
        if url.path == "/admin/address_book/list":
            rows = self.rows
            if "user_id" in q:
                rows = [r for r in rows if r["user_id"] == int(q["user_id"][0])]
            start = (int(q["page"][0]) - 1) * 100
            return {"list": copy.deepcopy(rows[start:start + 100])}
        if path == "/admin/address_book/create":
            self.rows.append({**copy.deepcopy(body), "row_id": self.next_row})
            self.next_row += 1
            return None
        if path == "/admin/address_book/update":
            row = next(r for r in self.rows if r["row_id"] == body["row_id"])
            row.update(copy.deepcopy(body))
            return None
        if path == "/admin/address_book/delete":
            self.rows = [r for r in self.rows if r["row_id"] != body["row_id"]]
            return None
        raise AssertionError((method, path, body))

    def hs(self, method, path, body=None):
        if method == "GET" and path == "/node":
            return {"nodes": copy.deepcopy(self.nodes)}
        if method == "DELETE" and path.startswith("/node/"):
            self.nodes = [n for n in self.nodes if str(n["id"]) != path.rsplit("/", 1)[1]]
            return {}
        if path.startswith("/user?name="):
            return {"users": [{"id": "hs-user"}]}
        if path == "/preauthkey":
            return {"preAuthKey": {"key": "test-lan-key"}}
        raise AssertionError((method, path, body))


class PlatformTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(__file__).resolve().parent / ("platform-test-" + uuid.uuid4().hex)
        self.root.mkdir()
        self.addCleanup(shutil.rmtree, self.root)
        self.ops = self.root / "ops.env"
        self.ops.write_text("RDAPI_OPS_USER=ops\nRDAPI_OPS_PASSWORD=secret\n", encoding="utf-8")
        self.token_file = self.root / "admin.token"
        self.token_file.write_text("admin-secret\n", encoding="utf-8")
        self.relay_token_file = self.root / "relay-ids.token"
        self.relay_token_file.write_text("  relay-secret\n", encoding="utf-8")
        self.fake = FakeServices()
        for name, value in {
            "DB": str(self.root / "platform.db"), "OPS_ENV": str(self.ops),
            "UPDATES": str(self.root / "updates"),
            "ADMIN_TOKEN_FILE": str(self.token_file), "api": self.fake.api, "hs": self.fake.hs,
            "RELAY_TOKEN_FILE": str(self.relay_token_file),
            "rdapi_username": lambda b: {"Bearer customer1": "kh1", "Bearer customer2": "kh2"}.get(b, ""),
            "cloudpc_hosts": lambda: {"rd.fancr.top": "192.0.2.1"},
        }.items():
            patcher = patch.object(p, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        p.db().close()
        self.remote_sizes = {}
        for target, replacement in ((p.subprocess, {"run": self.upload}),
                                    (p.urllib.request, {"urlopen": self.url_head})):
            for name, value in replacement.items():
                patcher = patch.object(target, name, side_effect=value)
                patcher.start()
                self.addCleanup(patcher.stop)

    def upload(self, args, **kwargs):
        self.assertEqual(args[:-1], ["ssh", "-i", p.HOST_DL_KEY, "-o", "BatchMode=yes", "-o",
                         "UserKnownHostsFile=" + p.HOST_DL_KNOWN_HOSTS, "-o", "StrictHostKeyChecking=yes",
                         p.HOST_DL_TARGET, "put"])
        self.assertEqual(set(kwargs), {"stdin", "stdout", "stderr", "timeout"})
        self.assertGreater(kwargs["timeout"], 0)
        payload = kwargs["stdin"].read()
        self.remote_sizes[args[-1]] = len(payload)
        return p.subprocess.CompletedProcess(args, 0,
            f"ok {args[-1]} {len(payload)} {hashlib.sha256(payload).hexdigest()}\n".encode(), b"")

    def url_head(self, request, timeout):
        self.assertEqual(request.get_method(), "HEAD")
        self.assertGreater(timeout, 0)
        response = MagicMock()
        response.status = 200
        response.geturl.return_value = request.full_url
        response.headers = {"Content-Length": str(self.remote_sizes[Path(urlsplit(request.full_url).path).name])}
        response.__enter__.return_value = response
        return response

    def request(self, path, body=None, method="POST", auth=None, ip="127.0.0.1", headers=None, raw=None,
                response_headers=None):
        handler = p.Handler.__new__(p.Handler)
        handler.path = path
        handler.client_address = (ip, 12345)
        handler.headers = Message()
        if auth is None and path.startswith("/zhidie/admin/"):
            auth = "Bearer admin-secret"
        if auth:
            handler.headers["Authorization"] = auth
        for name, value in (headers or {}).items():
            handler.headers[name] = value
        data = raw if raw is not None else json.dumps(body or {}).encode()
        handler.headers["Content-Length"] = str(len(data))
        handler.rfile = io.BytesIO(data)
        handler.wfile = io.BytesIO()
        replies = []
        handler.send_response = lambda status: replies.append((status, handler.wfile))
        handler.send_header = (response_headers if response_headers is not None else {}).__setitem__
        handler.end_headers = lambda: None
        handler.reply = lambda status, result: replies.append((status, result))
        getattr(handler, "do_" + method)()
        self.assertEqual(len(replies), 1)
        status, result = replies[0]
        return status, result.getvalue() if isinstance(result, io.BytesIO) else result

    def ok(self, path, body=None, **kwargs):
        status, result = self.request(path, body, **kwargs)
        self.assertEqual(status, 200, result)
        return result

    def enroll(self, peer="1001", ref="vm:123"):
        code = self.ok("/zhidie/admin/codes", {"ref": ref})["code"]
        return self.ok("/zhidie/enroll", {"code": code, "id": peer, "name": "云电脑", "hostname": "host",
                                         "hash": "initial-hash", "salt": "test-salt"})["token"]

    def assign(self, peer="1001", user="kh1", until=None):
        return self.ok("/zhidie/admin/device/state", {"id": peer, "state": "assigned", "customer": user,
            "expire": "2099-12-31", "until": time.time() + 3600 if until is None else until})

    def book(self, user, peer="1001"):
        return next(r for r in self.fake.rows if r["user_id"] == self.fake.users[user] and r["id"] == peer)

    def test_relay_ids_header_gates_and_token_errors(self):
        route = "/zhidie/relay-ids"
        unknown = self.request("/zhidie/unknown", method="GET")
        for header in ("X-Forwarded-For", "CF-Connecting-IP"):
            for value in ("10.66.0.1", ""):
                with self.subTest(header=header, value=value):
                    self.assertEqual(self.request(route, method="GET", auth="Bearer relay-secret",
                                                  headers={header: value}), unknown)
        for auth in (None, "Bearer wrong", "Bearer admin-secret", "relay-secret", "Bearer 非令牌"):
            self.assertEqual(self.request(route, method="GET", auth=auth)[0], 401)
        self.relay_token_file.unlink()
        self.assertEqual(self.request(route, method="GET")[0], 503)
        self.assertEqual(self.request(route, method="GET", headers={"X-Forwarded-For": ""}), unknown)
        self.relay_token_file.write_text(" \n", encoding="utf-8")
        self.assertEqual(self.request(route, method="GET")[0], 503)
        with patch("builtins.open", side_effect=PermissionError):
            self.assertEqual(self.request(route, method="GET")[0], 503)

    def test_relay_ids_includes_free_expired_and_host_devices_sorted(self):
        for peer, ref in (("3003", "vm:3"), ("1001", "vm:1"), ("2002", "host:2"),
                          ("4004", ""), ("5005", "host:5")):
            self.enroll(peer, ref)
        self.assign("1001")
        self.ok("/zhidie/admin/device/state", {"id": "1001", "state": "expired"})
        self.assign("2002", user="kh2", until=0)
        self.ok("/zhidie/admin/device/revoke", {"id": "5005"})
        response_headers = {}
        with patch.object(p, "api", side_effect=AssertionError("unexpected rustdesk-api call")), \
                patch.object(p, "hs", side_effect=AssertionError("unexpected Headscale call")):
            result = self.request("/zhidie/relay-ids", method="GET", ip="10.66.0.3",
                                  auth="Bearer relay-secret", response_headers=response_headers)
        self.assertEqual(result, (200, b"1001\n2002\n3003\n4004\n"))
        self.assertEqual(response_headers["Content-Type"], "text/plain; charset=utf-8")
        self.assertEqual(response_headers["Content-Length"], str(len(result[1])))

    def test_relay_ids_empty_list(self):
        self.token_file.unlink()
        self.assertEqual(self.request("/zhidie/relay-ids", method="GET", ip="10.66.0.3",
                                      auth="Bearer relay-secret"), (200, b""))

    def test_admin_auth_every_route_uses_socket_address_and_token(self):
        routes = [("POST", r) for r in ("codes", "device/state", "device/rename", "device/revoke", "device/hostmon", "users", "users/reset")]
        routes += [("GET", r) for r in ("devices", "update", "users?username=kh1", "lan")]
        for method, route in routes:
            for ip, auth in (("10.66.0.2", "Bearer admin-secret"), ("127.0.0.2", "Bearer admin-secret"),
                             ("127.0.0.1", ""), ("::1", "Bearer wrong"), ("127.0.0.1", "Bearer 非令牌")):
                with self.subTest(method=method, route=route, ip=ip, auth=auth):
                    self.assertEqual(self.request("/zhidie/admin/" + route, method=method, ip=ip, auth=auth,
                        headers={"CF-Connecting-IP": "127.0.0.1", "X-Forwarded-For": "127.0.0.1"})[0], 403)
        self.ok("/zhidie/admin/devices", method="GET", ip="::1")
        self.token_file.unlink()
        for method, route in routes:
            self.assertEqual(self.request("/zhidie/admin/" + route, method=method, ip="10.66.0.2")[0], 503)
        self.token_file.write_text("\n", encoding="utf-8")
        self.assertEqual(self.request("/zhidie/admin/devices", method="GET")[0], 503)

    def test_schema_migrates_legacy_database_without_losing_data(self):
        legacy = self.root / "legacy.db"
        with closing(sqlite3.connect(legacy)) as con, con:
            con.executescript("""CREATE TABLE codes (code_hash TEXT PRIMARY KEY, uses_left INTEGER, expires REAL, created REAL);
                CREATE TABLE devices (id TEXT PRIMARY KEY, name TEXT, hostname TEXT, uuid TEXT, hash TEXT,
                token_hash TEXT, customer TEXT DEFAULT '', expire TEXT DEFAULT '', rotate INTEGER DEFAULT 0,
                revoked INTEGER DEFAULT 0, last_seen REAL, last_ip TEXT, enrolled REAL);
                INSERT INTO codes VALUES ('legacy-code',2,123456,789);
                INSERT INTO devices VALUES ('42','old','host','uuid','old-hash','token','kh1','2099-01-01',0,0,123,'ip',99);""")
        with patch.object(p, "DB", str(legacy)):
            for _ in range(2):
                with closing(p.db()) as con:
                    code = dict(con.execute("SELECT * FROM codes").fetchone())
                    device = dict(con.execute("SELECT * FROM devices").fetchone())
                self.assertEqual((code["code_hash"], code["uses_left"], code["expires"], code["created"], code["ref"]),
                                 ("legacy-code", 2, 123456, 789, ""))
                self.assertEqual((device["hash"], device["customer"], device["enrolled"]), ("old-hash", "kh1", 99))
                self.assertEqual([device[k] for k in ("ref", "lease_until", "kick", "salt", "support_allow", "debug_h1",
                                                      "metrics", "metrics_at", "build", "os", "hostmon", "hostmon_sha", "hostmon_state")],
                                 ["", 0, 0, "", 1, "", "{}", 0, 0, "windows", "", "", ""])

    def test_hostmon_admin_validation_storage_and_clear(self):
        self.enroll(ref="host:123")
        route = "/zhidie/admin/device/hostmon"
        value = {"v": 10, "agent": "#!/bin/sh\n监控\n", "config": " URL=secret-config\n", "headers": "Token: secret-header\n"}
        body = {"id": "1001", "hostmon": value}
        with patch.object(p.sys, "stderr", io.StringIO()) as logs:
            self.assertEqual(self.ok(route, body), {"ok": True})
            row = p.get_device("1001")
            self.assertEqual(json.loads(row["hostmon"]), value)
            expected_sha = hashlib.sha256((value["agent"] + "\0" + value["config"] + "\0" + value["headers"]).encode()).hexdigest()
            self.assertEqual(row["hostmon_sha"], expected_sha)
            for invalid in (False, [], "bad", {}, {**value, "v": True}, {**value, "v": "10"}, {**value, "v": 1.5}):
                self.assertEqual(self.request(route, {**body, "hostmon": invalid})[0], 400)
            for key, limit in (("agent", 256 * 1024), ("config", 8 * 1024), ("headers", 8 * 1024)):
                for invalid in (None, 1, [], "\ud800", "é" * (limit // 2 + 1)):
                    with self.subTest(key=key, kind=type(invalid).__name__):
                        self.assertEqual(self.request(route, {**body, "hostmon": {**value, key: invalid}})[0], 400)
                self.assertEqual(self.request(route, {**body, "hostmon": {k: v for k, v in value.items() if k != key}})[0], 400)
            self.assertEqual(p.get_device("1001")["hostmon_sha"], expected_sha)
            self.assertEqual(self.request(route, {"id": "1001"})[0], 400)
            self.assertEqual(self.request(route, {**body, "id": "missing"})[0], 404)
            boundary = {"v": 10, "agent": "\0" * (256 * 1024), "config": "\0" * 8192, "headers": "\0" * 8192}
            self.ok(route, {**body, "hostmon": boundary})
            self.assertEqual(json.loads(p.get_device("1001")["hostmon"]), boundary)
            self.assertEqual(self.request(route, raw=b" " * (2 * 1024 * 1024 + 1))[0], 400)
            self.ok(route, {"id": "1001", "hostmon": None})
            self.assertEqual([p.get_device("1001")[k] for k in ("hostmon", "hostmon_sha")], ["", ""])
            self.assertEqual(logs.getvalue(), "")
        for ref in ("vm:123", "", "HOST:123", "customer:host:123"):
            self.enroll(ref=ref)
            for payload in (value, None):
                self.assertEqual(self.request(route, {**body, "hostmon": payload})[0], 409)

    def test_hostmon_revoke_and_non_host_rebinding_clear_configuration_and_state(self):
        value = {"v": 10, "agent": "agent", "config": "config", "headers": "headers"}
        for action in ("rebind", "revoke"):
            token = self.enroll(ref="host:123")
            self.ok("/zhidie/admin/device/hostmon", {"id": "1001", "hostmon": value})
            self.ok("/zhidie/heartbeat", {"id": "1001", "token": token, "hostmon": {"state": "ok"}})
            if action == "rebind":
                token = self.enroll(ref="host:123")
                self.assertEqual(json.loads(p.get_device("1001")["hostmon"]), value)
                self.assertEqual(p.get_device("1001")["hostmon_state"], "ok")
                token = self.enroll(ref="vm:456")
            else:
                for _ in range(2):
                    self.ok("/zhidie/heartbeat", {"id": "1001", "token": token, "hostmon": {"state": "none"}})
                    self.ok("/zhidie/admin/device/revoke", {"id": "1001"})
            self.assertEqual([p.get_device("1001")[k] for k in ("hostmon", "hostmon_sha", "hostmon_state")], ["", "", ""])
            res = self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})
            if action == "revoke":
                self.assertTrue(res["revoked"])
                self.assertEqual(res["hostmon"], {"remove": True})
            else:
                self.assertNotIn("hostmon", res)

    def test_hostmon_heartbeat_full_digest_and_removal_responses(self):
        token = self.enroll(ref="host:123")
        body = {"id": "1001", "token": token, "os": "macos"}
        value = {"v": 10, "agent": "private-agent", "config": "private-config\n", "headers": "private-headers\n"}
        with patch.object(p.sys, "stderr", io.StringIO()) as logs:
            self.assertEqual(self.ok("/zhidie/heartbeat", body)["hostmon"], {"remove": True})
            self.ok("/zhidie/admin/device/hostmon", {"id": "1001", "hostmon": value})
            sha = hashlib.sha256(b"private-agent\0private-config\n\0private-headers\n").hexdigest()
            for report in (None, [], "bad", {}, {"sha": ""}, {"sha": "old"}):
                self.assertEqual(self.ok("/zhidie/heartbeat", {**body, "hostmon": report})["hostmon"], {**value, "sha": sha})
            res = self.ok("/zhidie/heartbeat", {**body, "hostmon": {"sha": sha, "state": "ok"}})
            self.assertEqual(res["hostmon"], {"sha": sha})
            self.assertEqual(self.request("/zhidie/heartbeat", {**body, "token": "wrong"})[0], 403)
            self.ok("/zhidie/admin/device/hostmon", {"id": "1001", "hostmon": None})
            self.assertEqual(self.ok("/zhidie/heartbeat", {**body, "hostmon": {"sha": sha}})["hostmon"], {"remove": True})
            token = self.enroll(ref="vm:123")
            self.assertNotIn("hostmon", self.ok("/zhidie/heartbeat", {**body, "token": token, "hostmon": {"sha": sha}}))
            self.assertEqual(logs.getvalue(), "")

    def test_hostmon_device_list_os_state_and_windows_only_update(self):
        token = self.enroll(ref="host:123")
        body = {"id": "1001", "token": token, "build": 1}
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZinstaller")
        p.publish_host(installer, 10)
        view = self.ok("/zhidie/admin/devices", method="GET")["devices"][0]
        self.assertEqual((view["os"], view["hostmon_state"], view["hostmon_set"], view["update_build"]), ("windows", "", False, 10))
        value = {"v": 10, "agent": "private-agent", "config": "private-config", "headers": "private-headers"}
        self.ok("/zhidie/admin/device/hostmon", {"id": "1001", "hostmon": value})
        state = "error:" + "错" * 120
        self.assertNotIn("update", self.ok("/zhidie/heartbeat", {**body, "os": "macos", "hostmon": {"state": state}}))
        view = self.ok("/zhidie/admin/devices", method="GET")["devices"][0]
        self.assertEqual((view["os"], view["hostmon_state"], view["hostmon_set"], view["update_build"]), ("macos", state[:120], True, 0))
        self.assertIs(view["hostmon_set"], True)
        self.assertNotIn("hostmon", view)
        self.assertNotIn("hostmon_sha", view)
        for secret in value.values():
            if isinstance(secret, str):
                self.assertNotIn(secret, json.dumps(view))
        for invalid in (None, {}, [], True, 3):
            self.ok("/zhidie/heartbeat", {**body, "os": "macos", "hostmon": {"state": invalid}})
            self.assertEqual(p.get_device("1001")["hostmon_state"], state[:120])
        for os_name in (None, "windows", "linux", "MACOS", [], {}):
            res = self.ok("/zhidie/heartbeat", {**body, "os": os_name})
            self.assertEqual(res["update"]["build"], 10)
            self.assertEqual(p.get_device("1001")["os"], "windows")
        self.ok("/zhidie/heartbeat", {**body, "os": "macos", "hostmon": {"state": "none"}})
        self.assertEqual(p.get_device("1001")["hostmon_state"], "none")
        self.assertIn("update", self.ok("/zhidie/heartbeat", body))
        self.assertEqual(self.ok("/zhidie/admin/devices", method="GET")["devices"][0]["update_build"], 10)
        self.ok("/zhidie/admin/device/hostmon", {"id": "1001", "hostmon": None})
        self.assertIs(self.ok("/zhidie/admin/devices", method="GET")["devices"][0]["hostmon_set"], False)

    def test_metrics_storage_validation_and_legacy_heartbeat(self):
        token = self.enroll()
        body = {"id": "1001", "token": token}
        device = self.ok("/zhidie/admin/devices", method="GET")["devices"][0]
        self.assertEqual((device["metrics"], device["metrics_at"], device["build"], device["update_build"]),
                         ({}, 0, 0, 0))
        before = time.time()
        self.ok("/zhidie/heartbeat", {**body, "build": 7, "metrics": {
            "cpu_percent": 123, "mem_used_mb": 9000, "mem_total_mb": 8192,
            "disk_free_gb": -5, "disk_total_gb": 100, "uptime_s": 600.9,
            "active_sessions": 2, "processes": ["private"], "window_title": "private"}})
        expected = {"active_sessions": 2}
        device = self.ok("/zhidie/admin/devices", method="GET")["devices"][0]
        self.assertEqual((device["metrics"], device["build"]), (expected, 7))
        self.assertGreaterEqual(device["metrics_at"], before)
        row = p.get_device("1001")
        self.assertEqual(json.loads(row["metrics"]), expected)
        with closing(p.db()) as con, con:
            con.execute("UPDATE devices SET metrics=? WHERE id=?",
                        (json.dumps({**expected, "cpu_percent": 50, "uptime_s": 600}), "1001"))
        self.assertEqual(self.ok("/zhidie/admin/devices", method="GET")["devices"][0]["metrics"], expected)
        for build, metrics in ((None, None), (True, []), ("8", "junk"), (-1, {
                "active_sessions": {"bad": 1}, "files": ["private"]}),
                (None, {"cpu_percent": 50, "mem_used_mb": 1024, "mem_total_mb": 8192,
                        "disk_free_gb": 30, "disk_total_gb": 100, "uptime_s": 600}),
                (None, {"active_sessions": True}), (None, {"active_sessions": "2"}),
                (None, {"active_sessions": float("nan")}), (None, {"active_sessions": float("inf")})):
            self.ok("/zhidie/heartbeat", {**body, "build": build, "metrics": metrics})
            latest = self.ok("/zhidie/admin/devices", method="GET")["devices"][0]
            self.assertEqual((latest["metrics"], latest["metrics_at"], latest["build"]),
                             (expected, device["metrics_at"], 7))
        self.ok("/zhidie/heartbeat", body)
        self.assertEqual(p.get_device("1001")["metrics_at"], device["metrics_at"])
        for count, expected_count in ((-2, 0), (10 ** 500, 1000000), (2.9, 2)):
            self.ok("/zhidie/heartbeat", {**body, "metrics": {"active_sessions": count}})
            self.assertEqual(json.loads(p.get_device("1001")["metrics"]), {"active_sessions": expected_count})

    def local_client_key(self):
        if s.Ed25519PrivateKey is None:
            self.skipTest("local signer requires cryptography")
        private = s.Ed25519PrivateKey.generate()
        key = self.root / "test-private.pem"
        key.write_bytes(private.private_bytes(s.serialization.Encoding.PEM, s.serialization.PrivateFormat.PKCS8,
                                             s.serialization.NoEncryption()))
        public = base64.b64encode(private.public_key().public_bytes(
            s.serialization.Encoding.Raw, s.serialization.PublicFormat.Raw)).decode()
        source = self.root / "zhidie_update.rs"
        source.write_text(f'const CLIENT_PUBKEY: &str = "{public}";', encoding="utf-8")
        patcher = patch.object(s, "RUST_UPDATE_FILE", source)
        patcher.start()
        self.addCleanup(patcher.stop)
        return private, key, public

    def client_envelope(self):
        data = {"build": 12, "version": "1.2.0", "sha256": "a" * 64, "size": 123,
                "url": "https://dl.fancr.top/zhidie/ZhidieDesk-1.2.0.exe", "notes": "用户选择更新",
                "published": 1796342400}
        return {"data": json.dumps(data, ensure_ascii=False), "sig": base64.b64encode(bytes(64)).decode()}

    def test_local_client_signer_round_trip_and_notes_cli(self):
        private, key, public = self.local_client_key()
        original = key.read_bytes()
        installer, out, notes = (self.root / name for name in ("client.exe", "latest.json", "notes.txt"))
        payload = b"MZ" + bytes(range(256)) * 600
        installer.write_bytes(payload)
        notes.write_text("用户选择更新\n修复连接", encoding="utf-8")
        with patch.object(s.sys, "argv", ["sign-client", str(installer), "--version", "1.2.0", "--build", "12",
                                          "--notes-file", str(notes), "--key", str(key), "--out", str(out)]), \
                redirect_stdout(io.StringIO()) as output:
            s.main()
        envelope = json.loads(out.read_bytes())
        private.public_key().verify(base64.b64decode(envelope["sig"], validate=True), envelope["data"].encode("utf-8"))
        self.assertEqual(p.validate_client_manifest(out.read_bytes()), envelope)
        data = json.loads(envelope["data"])
        self.assertEqual(data, {"build": 12, "version": "1.2.0", "sha256": hashlib.sha256(payload).hexdigest(),
            "size": len(payload), "url": "https://dl.fancr.top/zhidie/ZhidieDesk-1.2.0.exe",
            "notes": notes.read_text(encoding="utf-8"), "published": data["published"]})
        from cryptography.exceptions import InvalidSignature
        with self.assertRaises(InvalidSignature):
            private.public_key().verify(base64.b64decode(envelope["sig"]), (envelope["data"] + " ").encode("utf-8"))
        self.assertEqual(key.read_bytes(), original)
        self.assertNotIn("PRIVATE KEY", output.getvalue())
        self.assertEqual(s.pinned_public_key(), public)
        changed = s.sign_manifest(installer, "1.2.1", 13, "inline notes", "https://fancr.top/new.exe", key, out)
        self.assertEqual(json.loads(changed["data"])["url"], "https://fancr.top/new.exe")
        with patch.object(s.sys, "argv", ["sign-client", str(installer), "--version", "1.2.0", "--build", "12",
                                          "--notes", "inline", "--notes-file", str(notes)]), \
                redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as refused:
            s.main()
        self.assertEqual(refused.exception.code, 2)

    def test_local_client_signer_pin_mismatch_and_missing_dependency(self):
        rust_file = s.RUST_UPDATE_FILE
        self.assertEqual(s.pinned_public_key(), "ur/ms/MvzXncMdlkeG9zi6t876WIhSW+GKFNsimluHE=")
        private, key, public = self.local_client_key()
        installer, out = self.root / "client.exe", self.root / "latest.json"
        installer.write_bytes(b"MZ-test")
        out.write_bytes(b"old manifest")
        with patch.object(s, "RUST_UPDATE_FILE", rust_file), \
                patch.object(s.sys, "argv", ["sign-client", str(installer), "--version", "1.0", "--build", "12",
                                             "--key", str(key), "--out", str(out)]), \
                redirect_stderr(io.StringIO()) as errors, self.assertRaises(SystemExit) as refused:
            s.main()
        self.assertEqual(refused.exception.code, 1)
        self.assertIn("ur/ms/MvzXncMdlkeG9zi6t876WIhSW+GKFNsimluHE=", errors.getvalue())
        self.assertIn(public, errors.getvalue())
        self.assertNotIn("PRIVATE KEY", errors.getvalue())
        self.assertEqual(out.read_bytes(), b"old manifest")
        with patch.object(s, "Ed25519PrivateKey", None), self.assertRaisesRegex(ValueError, "cryptography"):
            s.sign_manifest(installer, "1.0", 12, key=self.root / "never-read.pem", out=out)

    def test_publish_client_validation_cli_and_atomic_manifest(self):
        signed = self.root / "signed.json"
        envelope = self.client_envelope()
        encoded = json.dumps(envelope, ensure_ascii=False).encode("utf-8")
        signed.write_bytes(encoded)
        with patch.object(p.sys, "argv", ["zhidie", "publish-client", str(signed)]), redirect_stdout(io.StringIO()) as output:
            p.main()
        self.assertEqual(json.loads(output.getvalue()), envelope)
        directory = Path(p.UPDATES) / "client"
        published = directory / "latest.json"
        self.assertEqual(published.read_bytes(), encoded)
        self.assertEqual([f.name for f in directory.iterdir()], ["latest.json"])
        data = json.loads(envelope["data"])
        for field, value in (("build", True), ("version", "../escape"), ("sha256", "bad"), ("size", 0),
                             ("size", True), ("notes", []), ("published", -1), ("published", 1.5),
                             ("url", "https://evilfancr.top/a"), ("url", "https://fancr.top:443/a")):
            with self.subTest(field=field, value=value):
                signed.write_text(json.dumps({**envelope, "data": json.dumps({**data, field: value})}), encoding="utf-8")
                with self.assertRaises(p.PlatformError) as refused:
                    p.publish_client(signed)
                self.assertEqual(refused.exception.status, 400)
                self.assertEqual(published.read_bytes(), encoded)
        for invalid in ({**envelope, "sig": "not-base64"}, {**envelope, "sig": base64.b64encode(bytes(63)).decode()},
                        {**envelope, "data": {}}, {**envelope, "data": "not JSON"}, [], {"data": "{}"}):
            signed.write_text(json.dumps(invalid), encoding="utf-8")
            with self.assertRaises(p.PlatformError):
                p.publish_client(signed)
        signed.write_bytes(encoded)
        with patch.object(p.os, "replace", side_effect=OSError("disk full")), self.assertRaises(p.PlatformError):
            p.publish_client(signed)
        self.assertEqual(published.read_bytes(), encoded)
        self.assertEqual([f.name for f in directory.iterdir()], ["latest.json"])
        with patch.object(p.sys, "argv", ["zhidie", "gen-client-key"]), \
                redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as refused:
            p.main()
        self.assertEqual(refused.exception.code, 2)

    def test_client_manifest_route_only_and_url_gate(self):
        directory = Path(p.UPDATES) / "client"
        directory.mkdir(parents=True)
        (directory / "ZhidieDesk-12.exe").write_bytes(b"MZ-installer")
        encoded = json.dumps(self.client_envelope()).encode()
        (directory / "latest.json").write_bytes(encoded)
        with patch.object(p, "db", side_effect=AssertionError("anonymous route accessed DB")), \
                patch.object(p, "api", side_effect=AssertionError("anonymous route accessed API")), \
                patch.object(p, "rdapi_username", side_effect=AssertionError("anonymous route authenticated")):
            headers = {}
            self.assertEqual(self.ok("/zhidie/client/latest.json", method="GET", ip="203.0.113.1",
                                     response_headers=headers), encoded)
            self.assertEqual(headers["Content-Type"], "application/json; charset=utf-8")
            self.assertEqual(headers["Content-Length"], str(len(encoded)))
            for name in ("ZhidieDesk-12.exe", "ZhidieDesk-1.2.0.exe", "latest.json?x=1", "../secret",
                         "%2e%2e/secret", "latest.json/extra"):
                with self.subTest(name=name):
                    self.assertEqual(self.request("/zhidie/client/" + name, method="GET")[0], 404)
            self.assertEqual(self.request("/zhidie/client/latest.json", method="POST")[0], 404)
        for url in ("https://fancr.top/a", "https://dl.fancr.top/zhidie/a.exe"):
            self.assertTrue(p.client_url(url))
            self.assertTrue(s.valid_url(url))
        for url in ("http://fancr.top/a", "https://evilfancr.top/a", "https://fancr.top.evil/a",
                    "https://user@fancr.top/a", "https://@fancr.top/a", "https://fancr.top:443/a",
                    "https://fancr.top/a?token=1", "https://fancr.top/a#fragment"):
            self.assertFalse(p.client_url(url))
            self.assertFalse(s.valid_url(url))

    def test_publish_manifest_cli_and_update_offers(self):
        token = self.enroll()
        body = {"id": "1001", "token": token}
        self.assertNotIn("update", self.ok("/zhidie/heartbeat", {**body, "build": 0}))
        installer = self.root / "ZhidieHost-install.exe"
        payload = b"MZ" + bytes(range(256)) * 600
        installer.write_bytes(payload)
        with patch.object(p.sys, "argv", ["zhidie", "publish-host", str(installer), "--build", "10",
                                          "--notes", "监控升级"]), redirect_stdout(io.StringIO()) as output:
            p.main()
        manifest = json.loads(output.getvalue())
        self.assertEqual(manifest, {"build": 10, "file": manifest["file"],
            "sha256": hashlib.sha256(payload).hexdigest(), "size": len(payload), "notes": "监控升级",
            "url": p.HOST_DL_TEMPLATE.format(build=10), "rollout": {"phase": "canary", "canary": "1001",
                "batch": 5, "paused": False, "reason": "", "devices": {}}})
        self.assertEqual((Path(p.UPDATES) / manifest["file"]).read_bytes(), payload)
        self.assertEqual(p.host_manifest(), manifest)
        with patch.object(p.sys, "argv", ["zhidie", "update-status"]), redirect_stdout(io.StringIO()) as output:
            p.main()
        self.assertEqual(json.loads(output.getvalue()), {**manifest,
            "devices": [{"id": "1001", "state": "waiting", "offered_at": None}]})
        for build in (0, 9, 10, 11, None, True, "9", -1):
            result = self.ok("/zhidie/heartbeat", {**body, "build": build})
            if type(build) is int and 0 <= build < 10:
                self.assertEqual(result["update"], {k: manifest[k] for k in ("build", "sha256", "size", "url")})
            else:
                self.assertNotIn("update", result)
        self.assertNotIn("update", self.ok("/zhidie/heartbeat", body))
        self.ok("/zhidie/heartbeat", {**body, "build": 9})
        self.assertEqual(self.ok("/zhidie/admin/devices", method="GET")["devices"][0]["update_build"], 10)
        self.ok("/zhidie/heartbeat", {**body, "build": 10})
        self.assertEqual(self.ok("/zhidie/admin/devices", method="GET")["devices"][0]["update_build"], 0)
        with self.assertRaises(p.PlatformError):
            p.publish_host(installer, 0)
        saved_manifest = p.host_manifest()
        replace = p.os.replace
        def fail_manifest(source, dest):
            if Path(dest).name == "host.json":
                raise OSError("disk full")
            return replace(source, dest)
        with patch.object(p.os, "replace", side_effect=fail_manifest), self.assertRaises(p.PlatformError):
            p.publish_host(installer, 11)
        self.assertEqual(p.host_manifest(), saved_manifest)
        manifest_path = Path(p.UPDATES) / "host.json"
        for junk in ({**manifest, "file": "../escape.exe"}, {**manifest, "sha256": "bad"},
                     {**manifest, "size": True}, {**manifest, "build": "10"},
                     {**manifest, "url": "http://fancr.top/host.exe"}, {**manifest, "url": ""},
                     {**manifest, "rollout": {**manifest["rollout"], "batch": 0}},
                     {**manifest, "rollout": {**manifest["rollout"], "resumed_at": float("nan")}}, []):
            manifest_path.write_text(json.dumps(junk), encoding="utf-8")
            with patch.object(p.sys, "stderr", io.StringIO()):
                self.assertIsNone(p.host_manifest())
                self.assertNotIn("update", self.ok("/zhidie/heartbeat", {**body, "build": 0}))

    def test_update_download_requires_bound_device_token_and_returns_installer(self):
        token = self.enroll()
        body = {"id": "1001", "token": token}
        self.assertEqual(self.request("/zhidie/update/download", body)[0], 404)
        installer = self.root / "host.exe"
        payload = b"MZ" + b"installer" * 20000
        installer.write_bytes(payload)
        p.publish_host(installer, 20)
        for credentials in ({**body, "token": "wrong"}, {"id": "1001"}, {**body, "id": "missing"}):
            self.assertEqual(self.request("/zhidie/update/download", credentials)[0], 403)
        self.assertEqual(self.ok("/zhidie/update/download", body), payload)
        self.ok("/zhidie/admin/device/revoke", {"id": "1001"})
        self.assertEqual(self.request("/zhidie/update/download", body)[0], 403)
        self.assertNotIn("update", self.ok("/zhidie/heartbeat", {**body, "build": 0}))
        self.assertEqual(self.ok("/zhidie/admin/devices", method="GET")["devices"][0]["update_build"], 0)

    def test_rollout_canary_batches_cap_and_completion(self):
        bodies = {peer: {"id": peer, "token": self.enroll(peer), "build": 1}
                  for peer in ("1001", "1002", "1003", "1004", "1005", "1006")}
        self.ok("/zhidie/heartbeat", {**bodies["1001"], "os": "macos"})
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ staged")
        manifest = p.publish_host(installer, 10, batch=2)
        self.assertEqual(manifest["rollout"]["canary"], "1002")
        for peer in ("1001", "1003", "1004"):
            body = {**bodies[peer], "os": "macos"} if peer == "1001" else bodies[peer]
            self.assertNotIn("update", self.ok("/zhidie/heartbeat", body))
        self.assertEqual(self.ok("/zhidie/heartbeat", bodies["1002"])["update"]["url"], manifest["url"])
        offered_at = p.update_status()["rollout"]["devices"]["1002"]["offered_at"]
        self.ok("/zhidie/heartbeat", bodies["1002"])
        self.assertEqual(p.update_status()["rollout"]["devices"]["1002"]["offered_at"], offered_at)
        self.ok("/zhidie/heartbeat", {**bodies["1002"], "build": 10})
        peers = ("1003", "1004", "1005", "1006")
        with ThreadPoolExecutor(max_workers=4) as pool:
            responses = list(pool.map(lambda peer: self.ok("/zhidie/heartbeat", bodies[peer]), peers))
        self.assertEqual(sum("update" in response for response in responses), 2)
        status = self.ok("/zhidie/admin/update", method="GET")
        self.assertEqual(status, p.update_status())
        self.assertEqual(status["rollout"]["phase"], "batches")
        self.assertEqual(sorted(d["state"] for d in status["devices"]),
                         ["done", "offered", "offered", "waiting", "waiting"])
        offered = next(d["id"] for d in status["devices"] if d["state"] == "offered")
        waiting = next(d["id"] for d in status["devices"] if d["state"] == "waiting")
        self.ok("/zhidie/heartbeat", {**bodies[offered], "build": 10})
        self.assertIn("update", self.ok("/zhidie/heartbeat", bodies[waiting]))
        states = [d["state"] for d in p.update_status()["devices"]]
        self.assertEqual((states.count("done"), states.count("offered")), (2, 2))

    def test_rollout_stall_pauses_persistently_and_resume_keeps_offer_time(self):
        bodies = {peer: {"id": peer, "token": self.enroll(peer), "build": 1} for peer in ("1001", "1002")}
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ canary")
        p.publish_host(installer, 10, canary="1002", batch=1)
        start = time.time() + 1
        with patch.object(p.time, "time", return_value=start):
            self.assertIn("update", self.ok("/zhidie/heartbeat", bodies["1002"]))
        with patch.object(p.time, "time", return_value=start + 300):
            self.assertIn("update", self.ok("/zhidie/heartbeat", bodies["1002"]))
        with patch.object(p.time, "time", return_value=start + 899):
            self.assertFalse(p.update_status()["rollout"]["paused"])
        with patch.object(p.time, "time", return_value=start + 901):
            # Detect the gap before this late heartbeat overwrites last_seen.
            self.assertNotIn("update", self.ok("/zhidie/heartbeat", bodies["1002"]))
            status = self.ok("/zhidie/admin/update", method="GET")
            self.assertTrue(status["rollout"]["paused"])
            self.assertIn("1002", status["rollout"]["reason"])
            self.assertEqual(status["rollout"]["devices"]["1002"], {"state": "stalled", "offered_at": start})
            self.assertNotIn("update", self.ok("/zhidie/heartbeat", bodies["1001"]))
            with patch.object(p.sys, "argv", ["zhidie", "update-resume"]), redirect_stdout(io.StringIO()) as output:
                p.main()
            resumed = json.loads(output.getvalue())["rollout"]
            self.assertFalse(resumed["paused"])
            self.assertEqual(resumed["reason"], "")
            self.assertEqual(resumed["devices"]["1002"], {"state": "offered", "offered_at": start})
            self.assertIn("update", self.ok("/zhidie/heartbeat", bodies["1002"]))
            self.ok("/zhidie/heartbeat", {**bodies["1002"], "build": 10})
            self.assertIn("update", self.ok("/zhidie/heartbeat", bodies["1001"]))
        with patch.object(p.time, "time", return_value=start + 1502):
            self.assertTrue(p.update_status()["rollout"]["paused"])

    def test_publish_host_upload_validation_and_existing_file_gate(self):
        self.enroll()
        installer = self.root / "host.exe"
        payload = b"MZ static"
        installer.write_bytes(payload)
        manifest = p.publish_host(installer, 10)
        with patch.object(p, "MAX_HOST_UPLOAD_SIZE", len(payload) - 1), \
                patch.object(p.subprocess, "run") as upload, self.assertRaises(p.PlatformError):
            p.publish_host(installer, 11)
        upload.assert_not_called()
        for code, meaning in ((2, "bad name"), (4, "size 0 or >400 MB"), (255, "ssh failed")):
            with self.subTest(code=code), patch.object(p.subprocess, "run", return_value=
                    p.subprocess.CompletedProcess([], code, b"", b"error")):
                with self.assertRaisesRegex(p.PlatformError, meaning):
                    p.publish_host(installer, 11)
                self.assertEqual(p.host_manifest(), manifest)
        for receipt in (b"ok wrong.exe 9 " + b"0" * 64,
                        f"ok ZhidieHost-11.exe 1 {hashlib.sha256(payload).hexdigest()}".encode(),
                        b"ok ZhidieHost-11.exe 9 " + b"0" * 64):
            with patch.object(p.subprocess, "run", return_value=p.subprocess.CompletedProcess([], 0, receipt, b"")):
                with self.assertRaises(p.PlatformError):
                    p.publish_host(installer, 11)
        with patch.object(p.subprocess, "run", side_effect=p.subprocess.TimeoutExpired("ssh", 1800)):
            with self.assertRaises(p.PlatformError):
                p.publish_host(installer, 11)
        with self.assertRaises(p.PlatformError):
            p.upload_host(installer, "ZhidieHost-../escape.exe", len(payload), manifest["sha256"])
        for valid in ("ZhidieHost-a.exe", "ZhidieHost-" + "a" * 64 + ".exe"):
            p.upload_host(installer, valid, len(payload), manifest["sha256"])
        with self.assertRaises(p.PlatformError):
            p.upload_host(installer, "ZhidieHost-" + "a" * 65 + ".exe", len(payload), manifest["sha256"])
        with patch.object(p.subprocess, "run", return_value=p.subprocess.CompletedProcess([], 3, b"", b"")), \
                patch.object(p, "check_host_url", side_effect=p.PlatformError(400, "size mismatch")) as check, \
                redirect_stderr(io.StringIO()) as warnings:
            with self.assertRaises(p.PlatformError):
                p.publish_host(installer, 11, skip_url_check=True)
            check.assert_called_once()
            self.assertIn("already exists", warnings.getvalue())
            self.assertEqual(p.host_manifest(), manifest)
        with patch.object(p.subprocess, "run", return_value=p.subprocess.CompletedProcess([], 3, b"", b"")), \
                redirect_stderr(io.StringIO()) as warnings:
            self.assertEqual(p.publish_host(installer, 10), manifest)
            self.assertIn("already exists", warnings.getvalue())

    def test_publish_host_url_probe_flags_and_eligible_canary(self):
        self.enroll()
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ static")
        for url in ("http://fancr.top/a", "https://fancr.top.evil/a", "https://evilfancr.top/a",
                    "https://user@fancr.top/a", "https://@fancr.top/a", "https://fancr.top:443/a",
                    "https://fancr.top:8443/a", "https://fancr.top/a?token=x", "https://fancr.top/a#x",
                    "https://fancr.top\\evil/a", "https://fancr.top/a\n", "https://%66ancr.top/a"):
            with self.subTest(url=url), self.assertRaises(p.PlatformError):
                p.publish_host(installer, 10, url=url, skip_url_check=True)
        for kwargs in ({"batch": 0}, {"canary": "missing"}):
            with self.assertRaises(p.PlatformError):
                p.publish_host(installer, 10, **kwargs)
        for status, size, location in ((503, 9, "https://fancr.top/a.exe"),
                                       (200, 8, "https://fancr.top/a.exe"),
                                       (200, None, "https://fancr.top/a.exe"),
                                       (200, 9, "https://evil.test/a.exe")):
            response = MagicMock(status=status, headers={"Content-Length": str(size)})
            response.geturl.return_value = location
            response.__enter__.return_value = response
            with patch.object(p.urllib.request, "urlopen", return_value=response), self.assertRaises(p.PlatformError):
                p.publish_host(installer, 10, url="https://fancr.top/a.exe")
            self.assertIsNone(p.host_manifest())
        url = "https://fancr.top/host.exe"
        self.remote_sizes["host.exe"] = installer.stat().st_size
        with patch.object(p.subprocess, "run") as upload, \
                patch.object(p.sys, "argv", ["zhidie", "publish-host", str(installer), "--build", "10",
                    "--url", url, "--canary", "1001", "--batch", "2", "--no-upload"]), \
                redirect_stdout(io.StringIO()) as output:
            p.main()
            upload.assert_not_called()
            self.assertEqual(json.loads(output.getvalue())["url"], url)
        with patch.object(p.urllib.request, "urlopen") as probe, redirect_stderr(io.StringIO()) as warnings:
            p.publish_host(installer, 10, skip_url_check=True)
            probe.assert_not_called()
            self.assertIn("skipping", warnings.getvalue())
        with closing(p.db()) as con, con:
            con.execute("UPDATE devices SET os='macos'")
        with self.assertRaises(p.PlatformError):
            p.publish_host(installer, 11)

    def test_fallback_download_only_one_stream_and_releases_on_disconnect(self):
        body = {"id": "1001", "token": self.enroll()}
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ fallback")
        p.publish_host(installer, 10)
        entered, release = threading.Event(), threading.Event()
        def slow_headers(handler):
            entered.set()
            if not release.wait(5):
                raise TimeoutError("download test was not released")
        # Block a real stream after acquiring the slot; concurrent requests must fail promptly.
        handler = p.Handler.__new__(p.Handler)
        handler.send_response = lambda status: None
        handler.send_header = lambda *args: None
        handler.end_headers = lambda: slow_headers(handler)
        handler.wfile = MagicMock()
        handler.wfile.write.side_effect = BrokenPipeError("disconnected")
        with ThreadPoolExecutor(max_workers=1) as pool, redirect_stderr(io.StringIO()):
            future = pool.submit(handler.update_download, body)
            try:
                self.assertTrue(entered.wait(5))
                self.assertEqual(self.request("/zhidie/update/download", body)[0], 503)
                self.assertEqual(self.request("/zhidie/update/download", {**body, "token": "bad"})[0], 403)
            finally:
                release.set()
            future.result(timeout=5)
        self.assertEqual(self.ok("/zhidie/update/download", body), installer.read_bytes())

    def test_codes_enroll_reference_and_reenroll_staff_book(self):
        token = self.enroll()
        self.assertEqual(p.get_device("1001")["ref"], "vm:123")
        self.assertEqual(self.book("zhidie-staff")["hash"], "initial-hash")
        token2 = self.enroll(ref="vm:456")
        self.assertNotEqual(token, token2)
        self.assertEqual(p.get_device("1001")["ref"], "vm:456")
        self.assertEqual(len(self.fake.rows), 1)
        self.assertEqual(self.request("/zhidie/heartbeat", {"id": "1001", "token": token})[0], 403)
        for body in ({"uses": 0}, {"uses": True}, {"hours": -1}, {"hours": float("inf")}):
            self.assertEqual(self.request("/zhidie/admin/codes", body)[0], 400)
        code = p.new_code(uses=2)["code"]
        with closing(p.db()) as con, con:
            con.execute("UPDATE codes SET expires=0 WHERE code_hash=?", (p.h(code),))
        self.assertEqual(self.request("/zhidie/enroll", {"code": code, "id": "2", "name": "x", "hash": "h"})[0], 403)

    def test_state_assignment_renewal_expiry_release_idempotence(self):
        token = self.enroll()
        until = time.time() + 3600
        self.assertTrue(self.assign(until=until)["changed"])
        self.assertFalse(self.assign(until=until)["changed"])
        self.assertEqual(self.book("kh1")["hash"], "initial-hash")
        self.ok("/zhidie/admin/device/state", {"id": "1001", "state": "expired", "customer": "kh1"})
        self.assertEqual((self.book("kh1")["hash"], self.book("kh1")["tags"]), ("", ["已到期"]))
        self.assertFalse(self.ok("/zhidie/admin/device/state", {"id": "1001", "state": "expired"})["changed"])
        self.ok("/zhidie/rotated", {"id": "1001", "token": token, "hash": "after-expiry"})
        self.assertEqual(self.book("kh1")["hash"], "")
        self.assertTrue(self.assign(until=until + 600)["changed"])
        self.assertEqual(self.book("kh1")["hash"], "after-expiry")
        for expected in (True, False):
            self.assertEqual(self.ok("/zhidie/admin/device/state", {"id": "1001", "state": "free"})["changed"], expected)
        self.assertFalse(any(r["user_id"] == 1 for r in self.fake.rows))
        self.assertEqual((p.get_device("1001")["rotate"], p.get_device("1001")["kick"]), (1, 1))

    def test_owner_change_cuts_lan_resets_support_and_requires_rotation(self):
        token = self.enroll()
        self.assign()
        self.ok("/zhidie/support", {"id": "1001", "allow": False, "debug_password": "debug-secret"}, auth="Bearer customer1")
        self.fake.nodes = [{"id": 9, "name": "zd-1001", "user": {"name": p.hs_user_name("kh1")}}]
        self.assign(user="kh2")
        self.assertEqual(self.fake.nodes, [])
        self.assertFalse(any(r["user_id"] == 1 for r in self.fake.rows))
        self.assertEqual(self.book("kh2")["hash"], "")
        row = p.get_device("1001")
        self.assertEqual((row["kick"], row["rotate"], row["support_allow"], row["debug_h1"]), (1, 1, 1, ""))
        self.ok("/zhidie/rotated", {"id": "1001", "token": token, "hash": "new-owner-hash"})
        self.assertEqual(self.book("kh2")["hash"], "new-owner-hash")

    def test_auto_expiry_cuts_lan_and_does_not_expire_unlimited_or_free(self):
        token = self.enroll()
        self.assign()
        self.ok("/zhidie/support", {"id": "1001", "allow": False, "debug_password": "debug-secret"}, auth="Bearer customer1")
        self.assign(until=time.time() - 1)
        self.enroll("1002")
        self.assign(peer="1002", until=0)
        self.enroll("1003")
        self.fake.nodes = [{"id": 9, "name": "zd-1001"}]
        p.expire_leases()
        row = p.get_device("1001")
        self.assertEqual((row["expire"], row["rotate"], row["kick"]), ("expired", 1, 1))
        self.assertEqual((row["support_allow"], row["debug_h1"]), (1, ""))
        self.assertEqual((self.book("kh1")["tags"], self.book("kh1")["hash"]), (["已到期"], ""))
        self.assertEqual(self.fake.nodes, [])
        self.assertEqual(p.lease_left(p.get_device("1002")), -1)
        self.assertEqual(p.get_device("1003")["rotate"], 0)
        self.ok("/zhidie/rotated", {"id": "1001", "token": token, "hash": "expired-hash"})
        p.expire_leases()
        self.assertEqual(p.get_device("1001")["rotate"], 0)

    def test_heartbeat_salt_fields_and_acknowledgements(self):
        token = self.enroll()
        body = {"id": "1001", "token": token, "salt": "test-salt"}
        res = self.ok("/zhidie/heartbeat", body)
        self.assertEqual((res["lease_left"], res["kick"], res["next"], res["support"]),
                         (0, False, 60, {"allow": True, "debug_h1": ""}))
        self.assign(until=0)
        self.assertEqual(self.ok("/zhidie/heartbeat", body)["lease_left"], -1)
        self.assign()
        self.assertGreater(self.ok("/zhidie/heartbeat", body)["lease_left"], 3500)
        self.ok("/zhidie/admin/device/state", {"id": "1001", "state": "expired"})
        self.assertEqual(self.ok("/zhidie/heartbeat", body)["lease_left"], 0)
        self.ok("/zhidie/kicked", body)
        row = p.get_device("1001")
        self.assertEqual((row["kick"], row["rotate"]), (0, 1))
        self.ok("/zhidie/rotated", {**body, "hash": "fresh"})
        self.assertEqual((p.get_device("1001")["kick"], p.get_device("1001")["rotate"]), (0, 0))
        for route in ("heartbeat", "rotated", "kicked"):
            self.assertEqual(self.request("/zhidie/" + route, {**body, "token": "wrong", "hash": "h"})[0], 403)

    def test_slow_heartbeat_headscale_does_not_block_admin(self):
        token = self.enroll()
        self.assign()
        entered, release = threading.Event(), threading.Event()

        def slow_hs(method, path, body=None):
            if method == "GET" and path == "/node":
                entered.set()
                if not release.wait(10):
                    raise TimeoutError("Headscale test was not released")
            return self.fake.hs(method, path, body)

        with patch.object(p, "hs", slow_hs), ThreadPoolExecutor(max_workers=2) as pool:
            heartbeat = pool.submit(self.request, "/zhidie/heartbeat", {"id": "1001", "token": token})
            try:
                self.assertTrue(entered.wait(5), "heartbeat did not reach Headscale")
                admin = pool.submit(self.request, "/zhidie/admin/users?username=kh1", method="GET")
                status, result = admin.result(timeout=5)
                self.assertEqual((status, result), (200, {"exists": True, "devices": ["1001"]}))
            finally:
                release.set()
            status, result = heartbeat.result(timeout=5)
            self.assertEqual(status, 200)
            self.assertTrue(result["lan"]["want"])

    def test_support_only_hash_persisted_staff_and_customer_get_different_hashes(self):
        token = self.enroll()
        self.assign()
        body = {"id": "1001", "allow": False, "debug_password": "debug-secret"}
        self.assertEqual(self.ok("/zhidie/support", body, auth="Bearer customer1"), {"allow": False, "has_debug": True})
        expected = base64.b64encode(hashlib.sha256(b"debug-secrettest-salt").digest()).decode()
        self.assertEqual(p.get_device("1001")["debug_h1"], expected)
        self.assertEqual(self.book("zhidie-staff")["hash"], "")
        heartbeat = self.ok("/zhidie/heartbeat", {"id": "1001", "token": token, "salt": "test-salt"})
        self.assertEqual((heartbeat["rotate"], heartbeat["kick"], heartbeat["support"]),
                         (True, False, {"allow": False, "debug_h1": expected}))
        self.ok("/zhidie/rotated", {"id": "1001", "token": token, "hash": "customer-only"})
        self.assertEqual(self.book("kh1")["hash"], "customer-only")
        self.assertEqual(self.book("zhidie-staff")["hash"], "")
        self.assertEqual((p.get_device("1001")["rotate"], p.get_device("1001")["kick"]), (0, 0))
        self.ok("/zhidie/support", body, auth="Bearer customer1")
        self.assertEqual(p.get_device("1001")["rotate"], 0)
        view = self.ok("/zhidie/admin/devices", method="GET")["devices"][0]
        self.assertEqual(view["support"], {"allow": False, "has_debug": True})
        self.assertNotIn("debug_h1", view)
        self.assertNotIn("debug-secret", Path(p.DB).read_bytes().decode("latin1"))
        self.ok("/zhidie/support", {"id": "1001", "allow": True}, auth="Bearer customer1")
        self.assertEqual(self.book("zhidie-staff")["hash"], "customer-only")
        self.assertEqual(p.get_device("1001")["debug_h1"], "")

    def test_support_host_hash_rotation_books_and_customer_route_compatibility(self):
        token = self.enroll()
        self.assign()
        digest = base64.b64encode(hashlib.sha256(b"host-secret-test-salt").digest()).decode()
        body = {"id": "1001", "token": token, "allow": False, "debug_h1": digest}
        self.assertEqual(self.ok("/zhidie/support/host", body), {"allow": False, "has_debug": True})
        self.assertEqual(p.get_device("1001")["debug_h1"], digest)
        self.assertEqual(self.book("zhidie-staff")["hash"], "")
        self.assertEqual(self.ok("/zhidie/support", {"id": "1001"}, auth="Bearer customer1"),
                         {"allow": False, "has_debug": True})
        heartbeat = self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})
        self.assertGreater(heartbeat["lease_left"], 0)
        self.assertEqual((heartbeat["rotate"], heartbeat["kick"], heartbeat["support"]),
                         (True, False, {"allow": False, "debug_h1": digest}))
        self.ok("/zhidie/rotated", {"id": "1001", "token": token, "hash": "customer-only"})
        self.assertEqual(self.book("kh1")["hash"], "customer-only")
        self.assertEqual(self.book("zhidie-staff")["hash"], "")
        self.ok("/zhidie/support/host", body)
        self.assertEqual(p.get_device("1001")["rotate"], 0)
        changed = {**body, "debug_h1": base64.b64encode(b"x" * 32).decode()}
        self.ok("/zhidie/support/host", changed)
        row = p.get_device("1001")
        self.assertEqual((row["rotate"], row["kick"], row["debug_h1"]), (1, 0, changed["debug_h1"]))
        self.ok("/zhidie/rotated", {"id": "1001", "token": token, "hash": "new-customer-only"})
        self.assertEqual(self.ok("/zhidie/support/host", {"id": "1001", "token": token, "allow": True}),
                         {"allow": True, "has_debug": False})
        self.assertEqual(p.get_device("1001")["debug_h1"], "")
        self.assertEqual(self.book("zhidie-staff")["hash"], "new-customer-only")
        self.assertNotIn(b"host-secret-", Path(p.DB).read_bytes())

    def test_support_host_requires_device_token_boolean_and_32_byte_base64(self):
        token = self.enroll()
        self.assign()
        body = {"id": "1001", "token": token, "allow": False,
                "debug_h1": base64.b64encode(b"h" * 32).decode()}
        for credentials in ({"token": "wrong"}, {"token": None}, {"id": "missing"}):
            self.assertEqual(self.request("/zhidie/support/host", {**body, **credentials},
                                          auth="Bearer customer1")[0], 403)
        self.assertEqual(self.request("/zhidie/support/host", {k: v for k, v in body.items() if k != "token"})[0], 403)
        for allow in (None, 1, "false"):
            self.assertEqual(self.request("/zhidie/support/host", {**body, "allow": allow})[0], 400)
        self.assertEqual(self.request("/zhidie/support/host", {"id": "1001", "token": token})[0], 400)
        for value in (None, "", True, 123, "not-base64!", "不是Base64", body["debug_h1"] + "\n",
                      base64.b64encode(b"h" * 31).decode(), base64.b64encode(b"h" * 33).decode()):
            self.assertEqual(self.request("/zhidie/support/host", {**body, "debug_h1": value})[0], 400)
        row = p.get_device("1001")
        self.assertEqual((row["support_allow"], row["debug_h1"], row["rotate"], row["kick"]), (1, "", 0, 0))
        self.ok("/zhidie/heartbeat", {"id": "1001", "token": token, "salt": ""})
        self.assertEqual(self.request("/zhidie/support/host", body)[0], 409)

    def test_support_host_lease_resets_and_pending_kick(self):
        token = self.enroll()
        body = {"id": "1001", "token": token, "allow": False,
                "debug_h1": base64.b64encode(b"h" * 32).decode()}
        self.assertEqual(self.request("/zhidie/support/host", body)[0], 403)
        self.assign(until=0)
        self.ok("/zhidie/support/host", body)
        self.ok("/zhidie/support", {"id": "1001", "allow": True}, auth="Bearer customer1")
        self.assertEqual(p.get_device("1001")["debug_h1"], "")
        self.assign(user="kh2", until=0)
        self.ok("/zhidie/support/host", body)
        heartbeat = self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})
        self.assertEqual((heartbeat["lease_left"], heartbeat["rotate"], heartbeat["kick"]), (-1, True, True))
        self.assign(user="kh2", until=time.time() - 1)
        self.assertEqual(self.request("/zhidie/support/host", body)[0], 403)
        self.ok("/zhidie/admin/device/state", {"id": "1001", "state": "expired"})
        row = p.get_device("1001")
        self.assertEqual((row["support_allow"], row["debug_h1"]), (1, ""))
        self.assertEqual(self.request("/zhidie/support/host", body)[0], 403)
        self.assign(user="kh2")
        self.ok("/zhidie/support/host", body)
        self.ok("/zhidie/admin/device/revoke", {"id": "1001"})
        self.assertEqual(self.request("/zhidie/support/host", body)[0], 403)
        self.assertEqual(p.get_device("1001")["debug_h1"], "")

    def test_support_rotation_preserves_pending_kick(self):
        token = self.enroll()
        self.assign()
        self.assign(user="kh2")
        self.ok("/zhidie/support", {"id": "1001", "allow": False, "debug_password": "debug-secret"}, auth="Bearer customer2")
        heartbeat = self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})
        self.assertEqual((heartbeat["rotate"], heartbeat["kick"]), (True, True))

    def test_reenroll_preserves_customer_support_preference(self):
        self.enroll()
        self.assign()
        self.ok("/zhidie/support", {"id": "1001", "allow": False, "debug_password": "debug-secret"}, auth="Bearer customer1")
        before = p.get_device("1001")
        self.enroll(ref="vm:updated")
        after = p.get_device("1001")
        self.assertEqual((after["support_allow"], after["debug_h1"], after["lease_until"]),
                         (0, before["debug_h1"], before["lease_until"]))
        self.assertEqual(self.book("zhidie-staff")["hash"], "")
        self.assertEqual(self.book("kh1")["hash"], "initial-hash")

    def test_support_auth_ownership_active_lease_and_password_validation(self):
        token = self.enroll()
        self.assign()
        for auth, status in (("", 401), ("Bearer invalid", 401), ("Bearer customer2", 403)):
            self.assertEqual(self.request("/zhidie/support", {"id": "1001"}, auth=auth)[0], status)
        for password in ("12345", "x" * 33, None, 123456):
            self.assertEqual(self.request("/zhidie/support", {"id": "1001", "allow": False,
                "debug_password": password}, auth="Bearer customer1")[0], 400)
        for password in ("123456", "x" * 32):
            self.ok("/zhidie/support", {"id": "1001", "allow": False, "debug_password": password}, auth="Bearer customer1")
        self.ok("/zhidie/heartbeat", {"id": "1001", "token": token, "salt": "changed-salt"})
        self.assertEqual(self.ok("/zhidie/support", {"id": "1001"}, auth="Bearer customer1")["has_debug"], False)
        self.ok("/zhidie/heartbeat", {"id": "1001", "token": token, "salt": ""})
        self.assertEqual(self.request("/zhidie/support", {"id": "1001", "allow": False,
            "debug_password": "123456"}, auth="Bearer customer1")[0], 409)
        self.assign(until=time.time() - 1)
        self.assertEqual(self.request("/zhidie/support", {"id": "1001"}, auth="Bearer customer1")[0], 403)

    def test_rename_revoke_lists_and_lan(self):
        token = self.enroll()
        self.assign()
        self.fake.nodes = [{"id": 9, "name": "zd-1001", "online": True,
                            "ipAddresses": ["100.88.0.5"], "user": {"displayName": "kh1"}}]
        self.ok("/zhidie/admin/device/rename", {"id": "1001", "name": "新名字"})
        self.assertTrue(all(r["alias"] == "新名字" for r in self.fake.rows))
        view = self.ok("/zhidie/admin/devices", method="GET")["devices"][0]
        self.assertEqual((view["ref"], view["state"], view["online"], view["lan"]),
                         ("vm:123", "assigned", True, {"online": True, "ip": "100.88.0.5"}))
        self.assertNotIn("hash", view)
        self.assertNotIn("token_hash", view)
        self.assertEqual(self.ok("/zhidie/admin/lan", method="GET")["nodes"][0]["user"], "kh1")
        self.assertEqual(self.ok("/zhidie/admin/users?username=kh1", method="GET"), {"exists": True, "devices": ["1001"]})
        self.assertEqual(self.ok("/zhidie/admin/users?username=missing", method="GET"), {"exists": False, "devices": []})
        for _ in range(2):
            self.ok("/zhidie/admin/device/revoke", {"id": "1001"})
        self.assertEqual(self.fake.rows, [])
        self.assertEqual(self.fake.nodes, [])
        res = self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})
        self.assertEqual((res["revoked"], res["kick"], res["rotate"], res["hosts"]), (True, True, True, {}))

    def test_customer_create_and_reset_no_plaintext_storage(self):
        self.ok("/zhidie/admin/users", {"username": "kh-default"})
        default_create = next(call[2] for call in self.fake.calls if call[1] == "/admin/user/create")
        self.assertEqual(default_create["group_id"], 1)
        self.ops.write_text(self.ops.read_text() + "RDAPI_CUSTOMER_GROUP_ID=7\n", encoding="utf-8")
        result = self.ok("/zhidie/admin/users", {"username": "kh123", "note": "客户#123"})
        password = result["password"]
        self.assertEqual(len(password), 10)
        self.assertFalse(set(password) & set("0O1IlLo"))
        create = next(call[2] for call in self.fake.calls if call[1] == "/admin/user/create" and call[2]["username"] == "kh123")
        self.assertEqual((create["group_id"], create["remark"], create["status"]), (7, "客户#123", 1))
        self.assertEqual(self.fake.passwords[self.fake.users["kh123"]], password)
        self.assertEqual(self.request("/zhidie/admin/users", {"username": "kh123"})[0], 409)
        reset = self.ok("/zhidie/admin/users/reset", {"username": "kh123"})
        self.assertEqual(len(reset["password"]), 10)
        self.assertEqual(self.fake.passwords[self.fake.users["kh123"]], reset["password"])
        self.assertNotIn(password.encode(), Path(p.DB).read_bytes())
        self.assertNotIn(reset["password"].encode(), Path(p.DB).read_bytes())
        self.assertEqual(self.request("/zhidie/admin/users/reset", {"username": "missing"})[0], 400)

    def test_staff_missing_is_quiet_and_custom_staff_user_is_supported(self):
        del self.fake.users["zhidie-staff"]
        self.enroll()
        self.assertEqual(self.fake.rows, [])
        self.assign()
        self.assertEqual(len(self.fake.rows), 1)
        self.fake.users["support-team"] = 8
        self.ops.write_text(self.ops.read_text() + "RDAPI_STAFF_USER=support-team\n", encoding="utf-8")
        p.sync_address_books("1001")
        self.assertEqual(self.book("support-team")["hash"], "initial-hash")

    def test_cli_commands_and_date_default_are_preserved(self):
        self.enroll()
        with redirect_stdout(io.StringIO()) as output:
            p.cmd_assign(argparse.Namespace(peer_id="1001", username="kh1", expire="2026-12-31", until=None))
            p.cmd_devices(None)
            p.cmd_lan(None)
            p.cmd_new_code(argparse.Namespace(uses=1, hours=24))
        expected = datetime.datetime(2027, 1, 1, tzinfo=datetime.timezone(datetime.timedelta(hours=8))).timestamp()
        self.assertEqual(p.get_device("1001")["lease_until"], expected)
        self.assertIn("1001", output.getvalue())
        with redirect_stdout(io.StringIO()):
            p.cmd_assign(argparse.Namespace(peer_id="1001", username="kh1", expire="", until=0))
            p._end(argparse.Namespace(peer_id="1001"), False)
            p._end(argparse.Namespace(peer_id="1001"), True)
        self.assertEqual(p.get_device("1001")["customer"], "")
        self.assertEqual(p.get_device("1001")["lease_until"], 0)

    def test_admin_validation_returns_contract_errors(self):
        self.enroll()
        cases = [("device/state", {"id": "missing", "state": "free"}, 404),
                 ("device/state", {"id": "1001", "state": "unknown"}, 400),
                 ("device/state", {"id": "1001", "state": "assigned", "customer": "kh1"}, 400),
                 ("device/state", {"id": "1001", "state": "assigned", "customer": "missing", "until": 0}, 400),
                 ("device/rename", {"id": "missing", "name": "new"}, 404),
                 ("device/revoke", {"id": "missing"}, 404)]
        for route, body, status in cases:
            self.assertEqual(self.request("/zhidie/admin/" + route, body)[0], status)
        for until in (None, -1, True, "123", float("nan"), float("inf"), 10 ** 500):
            self.assertEqual(self.request("/zhidie/admin/device/state", {"id": "1001", "state": "assigned",
                "customer": "kh1", "until": until})[0], 400)
        for raw in (b"[]", b"bad json", b"x" * 8193):
            self.assertEqual(self.request("/zhidie/admin/codes", raw=raw)[0], 400)
        self.assertEqual(self.request("/zhidie/admin/device/state", {"id": "1001", "state": "assigned",
            "customer": "kh1", "expire": "2026-02-30", "until": 0})[0], 400)


if __name__ == "__main__":
    unittest.main()
