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
from contextlib import closing, redirect_stdout
from concurrent.futures import ThreadPoolExecutor
from email.message import Message
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit


SPEC = importlib.util.spec_from_file_location("zhidie_platform", Path(__file__).with_name("zhidie_platform.py"))
p = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(p)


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
        self.fake = FakeServices()
        for name, value in {
            "DB": str(self.root / "platform.db"), "OPS_ENV": str(self.ops),
            "ADMIN_TOKEN_FILE": str(self.token_file), "api": self.fake.api, "hs": self.fake.hs,
            "rdapi_username": lambda b: {"Bearer customer1": "kh1", "Bearer customer2": "kh2"}.get(b, ""),
            "cloudpc_hosts": lambda: {"rd.fancr.top": "192.0.2.1"},
        }.items():
            patcher = patch.object(p, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        p.db().close()

    def request(self, path, body=None, method="POST", auth=None, ip="127.0.0.1", headers=None, raw=None):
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
        replies = []
        handler.reply = lambda status, result: replies.append((status, result))
        getattr(handler, "do_" + method)()
        self.assertEqual(len(replies), 1)
        return replies[0]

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

    def test_admin_auth_every_route_uses_socket_address_and_token(self):
        routes = [("POST", r) for r in ("codes", "device/state", "device/rename", "device/revoke", "users", "users/reset")]
        routes += [("GET", r) for r in ("devices", "users?username=kh1", "lan")]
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
                self.assertEqual([device[k] for k in ("ref", "lease_until", "kick", "salt", "support_allow", "debug_h1")],
                                 ["", 0, 0, "", 1, ""])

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
