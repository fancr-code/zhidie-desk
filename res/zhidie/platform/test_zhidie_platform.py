"""Local contract tests; no rustdesk-api, Headscale or production network access."""
import argparse
import base64
import copy
import datetime
import hashlib
import hmac
import importlib.util
import io
import json
import os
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
from unittest.mock import MagicMock, call, patch
from urllib.parse import parse_qs, urlsplit


SPEC = importlib.util.spec_from_file_location("zhidie_platform", Path(__file__).with_name("zhidie_platform.py"))
p = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(p)
rdapi_request = p.api
HEADSCALE_REQUEST = p.hs

SIGN_SPEC = importlib.util.spec_from_file_location("sign_client_manifest", Path(__file__).with_name("sign_client_manifest.py"))
s = importlib.util.module_from_spec(SIGN_SPEC)
SIGN_SPEC.loader.exec_module(s)

HOST_SIGN_SPEC = importlib.util.spec_from_file_location("sign_host_update", Path(__file__).with_name("sign_host_update.py"))
h = importlib.util.module_from_spec(HOST_SIGN_SPEC)
with patch.dict("sys.modules", {"sign_client_manifest": s}):
    HOST_SIGN_SPEC.loader.exec_module(h)


class FakeServices:
    def __init__(self):
        self.users = {"kh1": 1, "kh2": 2, "zhidie-staff": 3}
        self.rows = []
        self.nodes = []
        self.keys = []
        self.calls = []
        self.hs_calls = []
        self.policy = ""
        self.passwords = {}
        self.user_status = {}
        self.user_remarks = {}
        self.user_groups = {}
        self.fail_password_change = False
        self.next_row = 1

    def api(self, method, path, body=None, token=None):
        self.calls.append((method, path, copy.deepcopy(body)))
        url = urlsplit(path)
        q = parse_qs(url.query)
        if path == "/admin/login":
            return {"token": "ops-token"}
        assert token == "ops-token", (method, path)
        if url.path == "/admin/user/list":
            username = q["username"][0].lower()
            rows = [{"username": u, "id": uid, "status": self.user_status.get(u, 1),
                     "remark": self.user_remarks.get(u, ""), "group_id": self.user_groups.get(u, 1)}
                    for u, uid in self.users.items() if username in u.lower()]
            size = int(q["page_size"][0])
            start = (int(q["page"][0]) - 1) * size
            return {"list": rows[start:start + size]}
        if path == "/admin/user/create":
            assert set(body) == {"username", "nickname", "group_id", "status", "remark"}
            username = body["username"].lower()
            assert username not in self.users
            self.users[username] = max(self.users.values(), default=0) + 1
            self.user_remarks[username] = body["remark"]
            self.user_groups[username] = body["group_id"]
            self.user_status[username] = body["status"]
            return None
        if path == "/admin/user/update":
            username = body["username"]
            assert (body["id"], body["group_id"], body["remark"]) == (
                self.users[username], self.user_groups[username], self.user_remarks[username])
            self.user_status[username] = body["status"]
            return None
        if path == "/admin/user/changePwd":
            assert set(body) == {"id", "password"}
            assert 4 <= len(body["password"]) <= 32
            if self.fail_password_change:
                raise RuntimeError("simulated password service failure")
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
        self.hs_calls.append((method, path, copy.deepcopy(body)))
        if path == "/policy":
            if method == "PUT":
                self.policy = body["policy"]
            else:
                assert method == "GET", (method, path, body)
                if not self.policy:
                    raise p.urllib.error.HTTPError(path, 500, "no policy stored", Message(), None)
            return {"policy": self.policy, "updatedAt": "2026-01-01T00:00:00Z"}
        if method == "GET" and path == "/node":
            return {"nodes": copy.deepcopy(self.nodes)}
        if method == "DELETE" and path.startswith("/node/"):
            self.nodes = [n for n in self.nodes if str(n["id"]) != path.rsplit("/", 1)[1]]
            return {}
        if path.startswith("/user?name="):
            return {"users": [{"id": "hs-user"}]}
        if path == "/preauthkey":
            if method == "GET":
                return {"preAuthKeys": copy.deepcopy(self.keys)}
            return {"preAuthKey": {"key": "test-lan-key"}}
        if method == "POST" and path == "/preauthkey/expire":
            next(key for key in self.keys if key["id"] == body["id"])["expiration"] = "2000-01-01T00:00:00Z"
            return {}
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
        self.device_tokens = {}
        for name, value in {
            "DB": str(self.root / "platform.db"), "OPS_ENV": str(self.ops),
            "UPDATES": str(self.root / "updates"),
            "ADMIN_TOKEN_FILE": str(self.token_file), "api": self.fake.api, "hs": self.fake.hs,
            "RELAY_TOKEN_FILE": str(self.relay_token_file),
            "OTP_KEY_FILE": str(self.root / "otp.key"), "GRANT_KEY_FILE": str(self.root / "relay-grant.key"),
            "GRANT_WARNING_AT": None, "REDEEM_BUCKETS": {}, "REDEEM_GLOBAL": [300.0, time.monotonic()],
            "T3_JOBS": {}, "T3_REQUESTS": {}, "LAN_REQUESTS": {}, "AUTH_FAILURES": {},
            "CUSTOMER_PASSWORD_FAILURES": {},
            "LAN_POLICY_ERROR": "",
            "HS_CACHE": {"nodes": None, "error": "", "updated": 0}, "SYNC_WAKE": threading.Event(),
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
        handler.connection = MagicMock()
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

    def enroll(self, peer="1001", ref="vm:123", token=""):
        code = self.ok("/zhidie/admin/codes", {"ref": ref})["code"]
        token = self.ok("/zhidie/enroll", {"code": code, "id": peer, "name": "云电脑", "hostname": "host",
                                         "hash": "initial-hash", "salt": "test-salt", "token": token})["token"]
        self.device_tokens[peer] = token
        return token

    def assign(self, peer="1001", user="kh1", until=None):
        return self.ok("/zhidie/admin/device/state", {
            "id": peer, "state": "assigned", "customer": user,
            "expire": "2099-12-31", "until": time.time() + 3600 if until is None else until})

    def test_mutations_complete_when_external_services_time_out(self):
        token = self.enroll()
        self.assign()
        p.run_sync_jobs()
        code = p.new_code()["code"]
        routes = [
            ("rotated", {"id": "1001", "token": token, "hash": "fresh"}, None),
            ("support/host", {"id": "1001", "token": token, "allow": True}, None),
            ("support", {"id": "1001", "allow": True}, "Bearer customer1"),
            ("enroll", {"code": code, "id": "1002", "name": "new", "hash": "fresh"}, None),
            ("admin/device/rename", {"id": "1001", "name": "renamed"}, None),
            ("admin/device/state", {"id": "1001", "state": "expired"}, None),
            ("heartbeat", {"id": "1001", "token": token}, None),
            ("admin/device/state", {"id": "1001", "state": "free"}, None),
            ("admin/device/revoke", {"id": "1001"}, None),
        ]
        with patch.object(p, "api", side_effect=TimeoutError("offline")) as api, \
                patch.object(p, "hs", side_effect=TimeoutError("offline")) as hs:
            for route, body, auth in routes:
                with self.subTest(route=route):
                    self.ok("/zhidie/" + route, body, auth=auth)
            api.assert_not_called()
            self.assertTrue(hs.called)
        with closing(p.db()) as con:
            jobs = {(j["device"], j["kind"], j["arg"]) for j in con.execute("SELECT * FROM sync_jobs")}
        self.assertEqual(jobs, {("1001", "ab", ""), ("1002", "ab", ""),
                                ("1001", "lan", ""), ("1001", "ab_drop", "kh1"),
                                ("", "lan_personal", "kh1")})
        self.assertTrue(p.SYNC_WAKE.is_set())

    def test_assignment_and_handover_validate_customer_and_sync_policy(self):
        self.enroll()
        with patch.object(p, "api_login", return_value="validation"), \
                patch.object(p, "user_id", return_value=1) as validate, \
                patch.object(p, "api", side_effect=TimeoutError("offline")) as api, \
                patch.object(p, "hs_sync_policy") as policy:
            self.assign()
            validate.assert_called_once_with("validation", "kh1")
            self.assertEqual(policy.call_count, 2)
            policy.assert_any_call(("1001", "kh1"))
            policy.assert_called_with()
            policy.reset_mock()
            self.assign()
            policy.assert_called_once_with()
            policy.reset_mock()
            self.assign(user="trial-42")
            self.assertEqual(policy.call_count, 2)
            policy.assert_any_call(("1001", "trial-42"))
            policy.assert_called_with()
            policy.reset_mock()
            validate.reset_mock()
            self.ok("/zhidie/admin/device/state", {"id": "1001", "state": "assigned", "customer": "kh2",
                    "until": 0, "handover_from": "trial-42"})
            validate.assert_called_once_with("validation", "kh2")
            api.assert_not_called()
            self.assertEqual(policy.call_count, 2)
            policy.assert_any_call(("1001", "kh2"))
            policy.assert_called_with()
        self.assertEqual(self.request("/zhidie/admin/device/state", {"id": "1001", "state": "assigned",
                         "customer": "missing", "until": 0})[0], 400)

    def test_slow_background_address_book_does_not_block_mutations(self):
        token = self.enroll()
        self.assign()
        entered, release = threading.Event(), threading.Event()

        def slow_sync(*args):
            entered.set()
            if not release.wait(10):
                raise TimeoutError("test sync was not released")

        with patch.object(p, "_sync_address_books", side_effect=slow_sync), ThreadPoolExecutor(max_workers=2) as pool:
            job = pool.submit(p.run_sync_jobs)
            try:
                self.assertTrue(entered.wait(5))
                for route, body in (("rotated", {"id": "1001", "token": token, "hash": "fresh"}),
                                    ("support/host", {"id": "1001", "token": token, "allow": True}),
                                    ("admin/device/state", {"id": "1001", "state": "free"})):
                    request = pool.submit(self.request, "/zhidie/" + route, body)
                    self.assertEqual(request.result(timeout=5)[0], 200)
            finally:
                release.set()
            job.result(timeout=5)
        self.assertTrue(p.device_view(p.get_device("1001"))["sync"]["pending"])

    def test_sync_retry_backoff_and_errors_never_store_secrets(self):
        with patch.object(p.time, "time", return_value=1000):
            self.enroll()
        now = 1000
        message = "token=private-token password=private-password https://example.test/node?key=private-query " * 10
        with patch.object(p, "_sync_address_books", side_effect=TimeoutError(message)) as sync:
            for attempts, delay in enumerate((10, 30, 120, 300, 900, 900), 1):
                p.run_sync_jobs(now=now)
                state = p.device_view(p.get_device("1001"))["sync"]
                self.assertEqual((state["pending"], state["attempts"], state["since"]), (True, attempts, 1000))
                with closing(p.db()) as con:
                    job = dict(con.execute("SELECT * FROM sync_jobs").fetchone())
                self.assertEqual(job["next_at"], now + delay)
                self.assertEqual(job["updated"], now)
                self.assertTrue(0 < len(job["last_error"]) <= 200)
                for secret in ("private-token", "private-password", "private-query", "?key=", "https://"):
                    self.assertNotIn(secret, job["last_error"])
                with patch.object(p.time, "time", return_value=now + 1):
                    p.enqueue_sync("1001", "ab")
                p.run_sync_jobs(now=now + delay - 1)
                self.assertEqual(sync.call_count, attempts)
                now += delay
        p.run_sync_jobs(now=now)
        self.assertEqual(p.device_view(p.get_device("1001"))["sync"],
                         {"pending": False, "attempts": 0, "error": "", "since": 0})
        self.assertEqual(self.book("zhidie-staff")["hash"], "initial-hash")

    def test_reenqueue_during_execution_survives_success(self):
        self.enroll()
        with patch.object(p, "_sync_address_books", side_effect=lambda peer, tok: p.enqueue_sync(peer, "ab")):
            p.run_sync_jobs()
        with closing(p.db()) as con:
            jobs = con.execute("SELECT * FROM sync_jobs").fetchall()
        self.assertEqual(len(jobs), 1)
        self.assertEqual(jobs[0]["seq"], 2)
        p.run_sync_jobs()
        self.assertFalse(p.device_view(p.get_device("1001"))["sync"]["pending"])

    def test_lan_job_uses_current_assignment_and_keeps_new_customer_node(self):
        self.enroll()
        self.assign()
        self.ok("/zhidie/admin/device/state", {"id": "1001", "state": "free"})
        self.assign(user="kh2")
        self.fake.nodes = [{"id": i, "name": "zd-1001", "tags": [p.cloudpc_tag(peer)]}
                           for i, peer in ((1, "1002"), (2, "1001"))]
        p.run_sync_jobs(peer="1001")
        self.assertEqual([node["id"] for node in self.fake.nodes], [2])
        self.assertEqual(self.book("kh2")["hash"], "")

    def test_old_address_book_drop_does_not_delete_restored_customer(self):
        self.enroll()
        self.assign()
        p.run_sync_jobs()
        self.assign(user="kh2")
        self.assign(user="kh1")
        p.run_sync_jobs()
        self.assertEqual({r["user_id"] for r in self.fake.rows}, {1, 3})

    def test_lan_job_keeps_customer_assigned_during_node_query(self):
        self.enroll()
        self.assign()
        p.enqueue_sync("1001", "lan")
        self.fake.nodes = [{"id": i, "name": "zd-1001", "tags": [p.cloudpc_tag(peer)]}
                           for i, peer in ((1, "1002"), (2, "1001"))]

        def reassign():
            with patch.object(p, "hs_nodes", return_value=copy.deepcopy(self.fake.nodes)):
                self.assign(user="kh2")
            return copy.deepcopy(self.fake.nodes)

        with patch.object(p, "hs_nodes", side_effect=reassign):
            p.run_sync_jobs()
        self.assertEqual(self.fake.nodes, [])

    def test_ab_drop_keeps_customer_restored_during_row_query(self):
        self.enroll()
        self.assign()
        p.run_sync_jobs()
        row_id = self.book("kh1")["row_id"]
        self.assign(user="kh2")
        ab_rows = p.ab_rows

        def restore(tok, peer_id, uid=None):
            rows = ab_rows(tok, peer_id, uid)
            if uid == self.fake.users["kh1"]:
                self.assign(user="kh1")
            return rows

        with patch.object(p, "ab_rows", side_effect=restore):
            p.run_sync_jobs()
        self.assertEqual(self.book("kh1")["row_id"], row_id)

    def test_device_sync_summary_is_batched_and_reports_all_jobs(self):
        with patch.object(p.time, "time", return_value=1000):
            self.enroll()
        self.enroll("1002")
        with patch.object(p.time, "time", return_value=1005):
            p.enqueue_sync("1001", "lan")
        with patch.object(p, "_sync_address_books", side_effect=RuntimeError("secret")):
            p.run_sync_jobs(now=1006, peer="1001")
        traced, original = [], p.db

        def traced_db():
            con = original()
            con.set_trace_callback(traced.append)
            return con

        with patch.object(p, "db", side_effect=traced_db):
            views = self.ok("/zhidie/admin/devices", method="GET")["devices"]
        self.assertEqual(len([sql for sql in traced if sql.startswith("SELECT * FROM sync_jobs")]), 1)
        state = next(view["sync"] for view in views if view["id"] == "1001")
        self.assertEqual(state, {"pending": True, "attempts": 1, "error": "外部同步失败", "since": 1000})
        reply = self.ok("/zhidie/admin/device/state", {"id": "1001", "state": "free"})
        self.assertEqual(reply["device"]["sync"], state)

    def test_sync_jobs_survive_module_reload_and_new_connection(self):
        self.enroll()
        with patch.object(p, "_sync_address_books", side_effect=TimeoutError("offline")):
            p.run_sync_jobs()
        with closing(p.db()) as con:
            before = dict(con.execute("SELECT * FROM sync_jobs").fetchone())
        spec = importlib.util.spec_from_file_location("restarted_platform", Path(p.__file__))
        restarted = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(restarted)
        with patch.object(restarted, "DB", p.DB), patch.object(restarted, "OPS_ENV", p.OPS_ENV), \
                patch.object(restarted, "api", self.fake.api):
            with closing(restarted.db()) as con:
                self.assertEqual(dict(con.execute("SELECT * FROM sync_jobs").fetchone()), before)
            restarted.run_sync_jobs(now=before["next_at"], peer="1001")
            with closing(restarted.db()) as con:
                self.assertEqual(con.execute("SELECT COUNT(*) FROM sync_jobs").fetchone()[0], 0)
        self.assertEqual(self.book("zhidie-staff")["hash"], "initial-hash")

    def test_cached_headscale_reads_and_refresh_failure(self):
        token = self.enroll()
        self.assign()
        with redirect_stderr(io.StringIO()), patch.object(p, "hs", side_effect=TimeoutError("private")) as hs:
            self.assertEqual(self.ok("/zhidie/admin/lan", method="GET"), {"nodes": []})
            self.assertTrue(p.HS_CACHE["error"])
            hs.assert_not_called()
        self.fake.nodes = [{"id": 1, "name": "zd-1001", "tags": [p.cloudpc_tag("1001")],
                            "online": True, "ipAddresses": ["100.88.0.5"]}]
        p.refresh_nodes()
        with redirect_stderr(io.StringIO()), patch.object(p, "hs", side_effect=TimeoutError("private")) as hs:
            self.assertNotIn("authkey", self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})["lan"])
            self.assertEqual(self.ok("/zhidie/admin/devices", method="GET")["devices"][0]["lan"]["ip"], "100.88.0.5")
            self.assertEqual(len(self.ok("/zhidie/admin/lan", method="GET")["nodes"]), 1)
            hs.assert_not_called()
            p.refresh_nodes()
            self.assertEqual(p.optional_nodes(), [])
            self.assertNotIn("private", p.HS_CACHE["error"])

    def test_cloudpc_heartbeat_syncs_policy_before_tagged_authkey(self):
        token = self.enroll()
        self.assign()
        self.fake.policy = ""
        self.fake.hs_calls.clear()
        lan = self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})["lan"]
        tag, user = p.cloudpc_tag("1001"), p.hs_user_name("kh1")
        self.assertEqual((lan["authkey"], lan["user"]), ("test-lan-key", user))
        self.assertEqual([(method, path) for method, path, _ in self.fake.hs_calls if method in ("PUT", "POST")],
                         [("PUT", "/policy"), ("POST", "/preauthkey")])
        key = next(body for _, path, body in self.fake.hs_calls if path == "/preauthkey")
        self.assertEqual(set(key), {"reusable", "ephemeral", "expiration", "aclTags"})
        self.assertEqual((key["reusable"], key["ephemeral"], key["aclTags"]), (False, False, [tag]))
        self.assertGreater(datetime.datetime.fromisoformat(key["expiration"]).timestamp(), time.time())
        policy = {"tagOwners": {tag: ["zhidie-platform@"]}, "grants": [
            {"src": ["autogroup:member"], "dst": ["autogroup:self"], "ip": ["*"]},
            {"src": [user + "@"], "dst": [tag], "ip": ["*"]},
            {"src": [tag], "dst": [user + "@"], "ip": ["tcp:3774"]}]}
        self.assertEqual(json.loads(self.fake.policy), policy)
        self.fake.policy = json.dumps(policy, indent=2)
        p.hs_sync_policy()
        self.assertEqual(sum(method == "PUT" for method, _, _ in self.fake.hs_calls), 1)
        extra_tag = p.cloudpc_tag("9999")
        self.fake.nodes = [{"tags": [extra_tag, "tag:other"]}, {"tags": None}]
        p.hs_sync_policy()
        policy["tagOwners"][extra_tag] = ["zhidie-platform@"]
        self.assertEqual(json.loads(self.fake.policy), policy)
        assignments = {"1002": "kh2", "1003": "kh1", "1001": "kh1"}
        rendered = p.render_lan_policy(assignments, [extra_tag])
        self.assertEqual(rendered, p.render_lan_policy(dict(reversed(list(assignments.items()))), [extra_tag]))
        tags = sorted([tag, p.cloudpc_tag("1003")])
        self.assertEqual(rendered["grants"][1:3], [
            {"src": [user + "@"], "dst": tags, "ip": ["*"]},
            {"src": tags, "dst": [user + "@"], "ip": ["tcp:3774"]}])
        key_count = sum(method == "POST" and path == "/preauthkey" for method, path, _ in self.fake.hs_calls)

        def reassigned_nodes():
            with closing(p.db()) as con, con:
                con.execute("UPDATE devices SET customer='kh2' WHERE id='1001'")
            return []

        with patch.object(p, "hs_nodes", side_effect=reassigned_nodes):
            self.assertEqual(self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})["lan"],
                             {"want": True, "user": user})
        self.assertEqual(sum(method == "POST" and path == "/preauthkey" for method, path, _ in self.fake.hs_calls),
                         key_count)

    def test_reassignment_writes_verified_policy_before_changing_customer(self):
        token = self.enroll()
        self.assign()
        self.assertEqual(self.request("/zhidie/health", method="GET"), (200, {"ok": True}))
        original_policy = self.fake.policy
        tag = p.cloudpc_tag("1001")
        for failure in ("put", "readback", "timeout", "mismatch", "expire", "delete", None):
            with self.subTest(failure=failure):
                self.fake.policy = original_policy
                self.fake.hs_calls.clear()
                key = {"id": 1, "aclTags": [tag], "used": False, "expiration": "2099-01-01T00:00:00Z"}
                self.fake.keys = [key, {**key, "id": 2, "used": True},
                                  {**key, "id": 3, "expiration": "2000-01-01T00:00:00Z"},
                                  {**key, "id": 4, "aclTags": [p.cloudpc_tag("1002")]}]
                self.fake.nodes = [{"id": 11, "name": "renamed", "tags": [tag]},
                                   {"id": 12, "name": p.cloudpc_node_name("1001")},
                                   {"id": 13, "name": "other"}]
                written = []

                def sync(method, path, body=None):
                    if path == "/policy":
                        if method == "PUT":
                            self.assertEqual(p.get_device("1001")["customer"], "kh1")
                            written.append(json.loads(body["policy"]))
                            if failure == "put":
                                raise TimeoutError("offline")
                            if failure == "mismatch" and len(written) == 1:
                                body = {"policy": json.dumps({"grants": []})}
                        elif written:
                            if failure == "timeout":
                                raise TimeoutError("offline readback")
                            if failure == "readback":
                                raise p.urllib.error.HTTPError(path, 500, "unavailable", Message(), None)
                    if path == "/preauthkey/expire" or method == "DELETE":
                        self.assertEqual(p.get_device("1001")["customer"], "kh1")
                        self.assertEqual(written, [])
                        if (failure == "expire" and path == "/preauthkey/expire") or (
                                failure == "delete" and method == "DELETE"):
                            raise TimeoutError("revocation failed")
                    return self.fake.hs(method, path, body)

                with redirect_stderr(io.StringIO()), patch.object(p, "hs", side_effect=sync):
                    status, result = self.request("/zhidie/admin/device/state", {
                        "id": "1001", "state": "assigned", "customer": "kh2", "until": 0})
                if failure:
                    self.assertEqual((status, result), (503, {"error": "虚拟局域网策略写入失败，请稍后重试"}))
                    self.assertEqual(p.get_device("1001")["customer"], "kh1")
                    if failure in ("readback", "timeout"):
                        error = p.LAN_POLICY_ERROR
                        self.assertTrue(error)
                        self.assertEqual(self.request("/zhidie/health", method="GET"),
                                         (503, {"ok": False, "error": error}))
                        with redirect_stderr(io.StringIO()) as output, \
                                patch.object(p, "hs", side_effect=AssertionError("LAN is paused")):
                            lan = self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})["lan"]
                        self.assertEqual(lan, {"want": True, "user": p.hs_user_name("kh1")})
                        self.assertEqual(len(output.getvalue().splitlines()), 1)
                        p.hs_sync_policy()
                    self.assertEqual(self.request("/zhidie/health", method="GET"), (200, {"ok": True}))
                    self.assertEqual(json.loads(self.fake.policy), json.loads(original_policy))
                else:
                    self.assertEqual(status, 200, result)
                    self.assertEqual(p.get_device("1001")["customer"], "kh2")
                    self.assertEqual([body for method, path, body in self.fake.hs_calls
                                      if method == "POST" and path == "/preauthkey/expire"], [{"id": 1}])
                    self.assertEqual(self.fake.keys[0]["expiration"], "2000-01-01T00:00:00Z")
                    self.assertEqual(self.fake.nodes, [{"id": 13, "name": "other"}])
                    tag, user = p.cloudpc_tag("1001"), p.hs_user_name("kh2") + "@"
                    self.assertEqual(json.loads(self.fake.policy)["grants"], [
                        {"src": ["autogroup:member"], "dst": ["autogroup:self"], "ip": ["*"]},
                        {"src": [user], "dst": [tag], "ip": ["*"]},
                        {"src": [tag], "dst": [user], "ip": ["tcp:3774"]}])

    def test_policy_sync_rechecks_assignments_after_put(self):
        self.enroll()
        self.assign()
        for unstable in (False, True):
            with self.subTest(unstable=unstable):
                self.fake.policy = ""
                written = []

                def sync(method, path, body=None):
                    if method == "PUT" and path == "/policy":
                        written.append(json.loads(body["policy"]))
                        if len(written) == 1 or unstable:
                            with closing(p.db()) as con, con:
                                con.execute("UPDATE devices SET customer=CASE customer WHEN 'kh1' THEN 'kh2' "
                                            "ELSE 'kh1' END WHERE id='1001'")
                    return self.fake.hs(method, path, body)

                with patch.object(p, "hs", side_effect=sync):
                    if unstable:
                        with self.assertRaises(RuntimeError):
                            p.hs_sync_policy()
                    else:
                        p.hs_sync_policy()
                self.assertEqual(len(written), 4 if unstable else 2)
                self.assertEqual(self.request("/zhidie/health", method="GET")[0], 503 if unstable else 200)
                if unstable:
                    p.hs_sync_policy()
                self.assertEqual(json.loads(self.fake.policy),
                                 p.render_lan_policy({"1001": p.get_device("1001")["customer"]}, []))
                self.assertEqual(self.request("/zhidie/health", method="GET"), (200, {"ok": True}))

    def test_sync_loop_restores_missing_policy_after_refresh(self):
        self.enroll()
        self.assign()
        self.enroll("1002")
        self.assign("1002", user="kh2", until=time.time() - 1)
        self.enroll("1003")
        inactive_tags = [p.cloudpc_tag(peer) for peer in ("1002", "1003")]
        self.fake.nodes = [{"tags": inactive_tags}]
        self.fake.policy = ""
        self.fake.hs_calls.clear()
        stop = threading.Event()
        with patch.object(p, "run_sync_jobs", side_effect=stop.set):
            p.sync_loop(stop)
        self.assertTrue(any(method == "PUT" and path == "/policy" for method, path, _ in self.fake.hs_calls))
        policy = json.loads(self.fake.policy)
        self.assertEqual(policy, p.render_lan_policy({"1001": "kh1"}, inactive_tags))
        for tag in inactive_tags:
            self.assertIn(tag, policy["tagOwners"])
            self.assertFalse(any(tag in grant["src"] or tag in grant["dst"] for grant in policy["grants"]))

    def test_cloudpc_heartbeat_migrates_untagged_nodes_and_keeps_tagged_nodes(self):
        token = self.enroll()
        self.assign()
        p.run_sync_jobs()
        self.fake.nodes = [{"id": 1, "name": "zd-1001", "user": {"name": p.hs_user_name("kh1")}}]
        p.refresh_nodes()
        self.assertEqual(self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})["lan"]["authkey"],
                         "test-lan-key")
        current = {"id": 2, "name": "zd-1001-renamed", "tags": [p.cloudpc_tag("1001")]}
        self.fake.nodes.append(current)
        p.run_sync_jobs()
        self.assertEqual(self.fake.nodes, [current])
        p.refresh_nodes()
        self.assertNotIn("authkey", self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})["lan"])
        with redirect_stdout(io.StringIO()) as output:
            p.cmd_lan(None)
        self.assertIn(p.cloudpc_tag("1001"), output.getvalue())

    def test_heartbeat_only_enqueues_needed_lan_cleanup(self):
        token = self.enroll()
        self.assign()
        p.run_sync_jobs()
        current = {"id": 1, "name": "zd-1001", "tags": [p.cloudpc_tag("1001")]}
        for extra in ([], [{**current, "id": 2, "tags": [p.cloudpc_tag("1002")]}],
                      [{**current, "id": 3, "expiry": "2000-01-01T00:00:00Z"}]):
            with self.subTest(extra=extra):
                self.fake.nodes = [current, {"id": 4, "name": "zd-1002"}, *extra]
                p.refresh_nodes()
                with patch.object(p, "hs", side_effect=AssertionError("cached heartbeat reached Headscale")):
                    for _ in range(2):
                        self.assertNotIn("authkey", self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})["lan"])
                    self.assertEqual(p.device_view(p.get_device("1001"))["sync"]["pending"], bool(extra))
                p.run_sync_jobs()
                self.assertEqual(self.fake.nodes, [current, {"id": 4, "name": "zd-1002"}])

    def test_heartbeat_cache_miss_checks_live_nodes_before_issuing_authkey(self):
        token = self.enroll()
        self.assign()
        current = {"name": "zd-1001", "tags": [p.cloudpc_tag("1001")]}
        for nodes, error, age in ((None, "", 0), ([], "", 0), ([current], "failed", 0), ([current], "", 31)):
            with self.subTest(nodes=nodes, error=error, age=age):
                p.HS_CACHE.update(nodes=nodes, error=error, updated=time.time() - age)
                with patch.object(p, "hs_nodes", side_effect=[[], [current]]) as live, \
                        patch.object(p, "hs_cloudpc_authkey", return_value="join-key") as authkey:
                    self.assertEqual(self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})["lan"]["authkey"], "join-key")
                    for _ in range(2):
                        self.assertNotIn("authkey", self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})["lan"])
                    self.assertEqual(live.call_count, 2)
                    authkey.assert_called_once_with("1001", "kh1")
                self.assertEqual(p.HS_CACHE["nodes"], [current])
                self.assertEqual(p.HS_CACHE["error"], "")

    def test_heartbeat_omits_lan_when_cache_and_live_query_fail(self):
        token = self.enroll()
        self.assign()
        p.run_sync_jobs()
        for nodes in (None, [{"name": "zd-1001", "tags": [p.cloudpc_tag("1001")]}]):
            with self.subTest(nodes=nodes), redirect_stderr(io.StringIO()):
                p.HS_CACHE.update(nodes=nodes, error="failed", updated=time.time())
                with patch.object(p, "hs_nodes", side_effect=TimeoutError("offline")) as live, \
                        patch.object(p, "hs_cloudpc_authkey") as authkey:
                    self.assertNotIn("lan", self.ok("/zhidie/heartbeat", {"id": "1001", "token": token}))
                    live.assert_called_once_with()
                    authkey.assert_not_called()
                self.assertFalse(p.device_view(p.get_device("1001"))["sync"]["pending"])

    def test_inactive_heartbeat_only_enqueues_when_cache_has_device_nodes(self):
        token = self.enroll()
        p.run_sync_jobs()
        own = [{"id": 1, "name": "zd-1001"}]
        for nodes, error, age, pending in ((None, "", 0, False), ([], "", 0, False),
                ([{"name": "zd-1002"}], "", 0, False), (own, "failed", 0, False),
                (own, "", 31, False), (own, "", 0, True)):
            with self.subTest(nodes=nodes, error=error, age=age):
                p.HS_CACHE.update(nodes=nodes, error=error, updated=time.time() - age)
                with patch.object(p, "hs", side_effect=AssertionError("inactive heartbeat reached Headscale")):
                    self.assertEqual(self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})["lan"], {"want": False})
                self.assertEqual(p.device_view(p.get_device("1001"))["sync"]["pending"], pending)

    def test_sync_jobs_for_missing_devices_are_deleted(self):
        self.enroll()
        p.enqueue_sync("1001", "lan")
        p.enqueue_sync("1001", "ab_drop", "kh1")
        with closing(p.db()) as con, con:
            con.execute("DELETE FROM devices WHERE id=?", ("1001",))
        with patch.object(p, "api") as api, patch.object(p, "hs") as hs:
            p.run_sync_jobs()
            api.assert_not_called()
            hs.assert_not_called()
        with closing(p.db()) as con:
            self.assertEqual(con.execute("SELECT COUNT(*) FROM sync_jobs").fetchone()[0], 0)

    def test_t3_lan_check_uses_cache_before_live_fallback(self):
        self.t3_device()
        p.refresh_nodes()
        body = {"id": "1001", "action": "status", "pk": base64.b64encode(b"k" * 32).decode()}
        with patch.object(p, "hs_nodes", side_effect=TimeoutError("offline")) as nodes:
            self.ok("/zhidie/t3", body, auth="Bearer customer1")
            nodes.assert_not_called()
        p.T3_JOBS.clear()
        p.HS_CACHE["nodes"] = []
        with patch.object(p, "hs_nodes", return_value=self.fake.nodes) as nodes:
            self.ok("/zhidie/t3", body, auth="Bearer customer1")
            nodes.assert_called_once_with()

    def test_serve_starts_both_workers_with_same_stop_event(self):
        with patch("sys.argv", ["zhidie_platform.py", "serve"]), \
                patch.object(p.threading, "Thread") as thread, patch.object(p, "serve_http"):
            p.main()
        self.assertEqual([call.kwargs["target"] for call in thread.call_args_list], [p.expiry_loop, p.sync_loop])
        stops = [call.kwargs["args"][0] for call in thread.call_args_list]
        self.assertIs(stops[0], stops[1])
        self.assertTrue(stops[0].is_set())

    def device_signature(self, path, body, key=None, ts=None, nonce=None, raw=None):
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
        from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
        key = key or Ed25519PrivateKey.generate()
        raw = json.dumps(body).encode() if raw is None else raw
        ts = str(int(time.time()) if ts is None else ts)
        nonce = nonce or base64.urlsafe_b64encode(os.urandom(16)).decode().rstrip("=")
        message = ("zhidie-dev-v1\n" + path + "\n" + ts + "\n" + nonce + "\n"
                   + hashlib.sha256(raw).hexdigest()).encode()
        return key, {"X-Zhidie-Ts": ts, "X-Zhidie-Nonce": nonce,
                     "X-Zhidie-Pub": base64.b64encode(key.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)).decode(),
                     "X-Zhidie-Sig": base64.b64encode(key.sign(message)).decode()}

    def test_security_enroll_registers_signed_key_and_rejects_bad_signatures(self):
        path = "/zhidie/enroll"
        body = {"code": p.new_code()["code"], "id": "1001", "name": "host", "hash": "hash"}
        key, headers = self.device_signature(path, body)
        for bad in ({**headers, "X-Zhidie-Sig": "bad"}, {"X-Zhidie-Ts": headers["X-Zhidie-Ts"]}):
            self.assertEqual(self.request(path, body, headers=bad)[0], 401)
        _, wrong_path = self.device_signature("/zhidie/heartbeat", body, key)
        self.assertEqual(self.request(path, body, headers=wrong_path)[0], 401)
        self.assertEqual(self.request(path, {**body, "hash": "changed"}, headers=headers)[0], 401)
        response = self.ok(path, body, headers=headers)
        self.assertFalse(response["device_key_reset"])
        self.assertEqual(p.get_device("1001")["key_pub"], headers["X-Zhidie-Pub"])
        self.assertEqual(self.request(path, body, headers=headers)[0], 401)
        heartbeat = {"id": "1001", "token": response["token"]}
        self.assertEqual(self.request("/zhidie/heartbeat", heartbeat)[0], 401)
        _, signed = self.device_signature("/zhidie/heartbeat", heartbeat, key)
        self.ok("/zhidie/heartbeat", heartbeat, headers=signed)

    def test_security_enroll_registered_key_requires_staff_revoke(self):
        path = "/zhidie/enroll"
        for peer, signed_rebind in (("1001", True), ("1002", False)):
            body = {"code": p.new_code(uses=3)["code"], "id": peer, "name": "host", "hash": "hash"}
            key, signed = self.device_signature(path, body)
            body["token"] = self.ok(path, body, headers=signed)["token"]
            self.assign(peer)
            _, wrong_key = self.device_signature(path, body)
            for headers in ({}, {"X-Zhidie-Pub": signed["X-Zhidie-Pub"]}, wrong_key):
                self.assertEqual(self.request(path, body, headers=headers), (403, {
                    "error": "这台云电脑已登记设备密钥，请联系客服撤销绑定后重试"}))
            self.ok("/zhidie/admin/device/revoke", {"id": peer})
            headers = self.device_signature(path, body)[1] if signed_rebind else {}
            response = self.ok(path, body, headers=headers)
            self.assertEqual(response["device_key_reset"], not signed_rebind)
            self.assertEqual(p.get_device(peer)["key_pub"], headers.get("X-Zhidie-Pub", ""))

    def test_security_enroll_retry_same_code_key_600_seconds(self):
        path = "/zhidie/enroll"
        with patch.object(p.time, "time", return_value=1000) as clock:
            code = p.new_code(uses=3)["code"]
            body = {"code": code, "id": "1001", "name": "host", "hash": "hash"}
            key, signed = self.device_signature(path, body)
            first = self.ok(path, body, headers=signed)
            self.assign()
            with closing(p.db()) as con, con:
                self.assertEqual(con.execute("SELECT uses_left FROM codes").fetchone()[0], 2)
                con.execute("UPDATE codes SET uses_left=0, expires=1000")
            # A lost response leaves no current token, even for an assigned device.
            for now in (1001, 1600):
                clock.return_value = now
                _, signed = self.device_signature(path, body, key)
                response = self.ok(path, body, headers=signed)
                self.assertNotEqual(response["token"], first["token"])
                self.assertFalse(response["device_key_reset"])
                with closing(p.db()) as con:
                    self.assertEqual(con.execute("SELECT uses_left FROM codes").fetchone()[0], 0)
            clock.return_value = 1601
            _, signed = self.device_signature(path, body, key)
            self.assertEqual(self.request(path, body, headers=signed)[0], 403)
            with closing(p.db()) as con, con:
                con.execute("UPDATE codes SET uses_left=2, expires=2000")
            body["token"] = response["token"]
            _, signed = self.device_signature(path, body, key)
            response = self.ok(path, body, headers=signed)
            with closing(p.db()) as con:
                self.assertEqual(con.execute("SELECT uses_left FROM codes").fetchone()[0], 1)
            body.update(code=p.new_code(uses=2)["code"], token=response["token"])
            _, signed = self.device_signature(path, body, key)
            self.ok(path, body, headers=signed)
            with closing(p.db()) as con:
                self.assertEqual(con.execute("SELECT uses_left FROM codes WHERE code_hash=?",
                                             (p.h(body["code"]),)).fetchone()[0], 1)

    def test_security_bearer_auth_does_not_hold_mutation_lock(self):
        for path in ("/zhidie/support", "/zhidie/lan/join"):
            entered, release = threading.Event(), threading.Event()

            def slow_auth(bearer):
                entered.set()
                if not release.wait(5):
                    raise TimeoutError("auth test was not released")
                return ""

            with patch.object(p, "rdapi_username", side_effect=slow_auth), ThreadPoolExecutor(max_workers=2) as pool:
                request = pool.submit(self.request, path, {}, auth="Bearer forged")
                try:
                    self.assertTrue(entered.wait(5))
                    write = pool.submit(self.request, "/zhidie/admin/codes", {})
                    self.assertEqual(write.result(timeout=2)[0], 200)
                finally:
                    release.set()
                self.assertEqual(request.result(timeout=2)[0], 401)

    def test_security_bearer_failure_rate_limit_uses_only_r1_forwarded_ip(self):
        with patch.object(p.time, "monotonic", return_value=1000) as clock, \
                patch.object(p, "rdapi_username", return_value="") as auth:
            for i in range(20):
                path = "/zhidie/support" if i % 2 else "/zhidie/lan/join"
                self.assertEqual(self.request(path, {}, auth="Bearer forged", ip="192.0.2.1",
                                 headers={"X-Forwarded-For": f"203.0.113.{i}"})[0], 401)
            self.assertEqual(self.request(path, {}, auth="Bearer forged", ip="192.0.2.1")[0], 429)
            self.assertEqual(auth.call_count, 20)
            self.assertEqual(self.request(path, {}, auth="Bearer forged", ip="10.66.0.2",
                             headers={"X-Forwarded-For": "198.51.100.1, 192.0.2.1"})[0], 429)
            self.assertEqual(self.request(path, {}, auth="Bearer forged", ip="192.0.2.2")[0], 401)
            self.assertEqual(self.request(path, {}, auth="Bearer forged", ip="10.66.0.2",
                             headers={"X-Forwarded-For": "192.0.2.2"})[0], 401)
            self.assertEqual(self.request(path, {}, auth="Bearer forged", ip="10.66.0.2",
                             headers={"X-Forwarded-For": "invalid"})[0], 401)
            clock.return_value = 1060
            self.assertEqual(self.request(path, {}, auth="Bearer forged", ip="192.0.2.1")[0], 401)

    def test_security_bearer_concurrent_failures_reserve_rate_limit(self):
        arrived, release = threading.Event(), threading.Event()
        count = 0
        count_lock = threading.Lock()

        def mark_arrived():
            nonlocal count
            with count_lock:
                count += 1
                if count == 25:
                    arrived.set()

        def slow_auth(bearer):
            mark_arrived()
            if not release.wait(5):
                raise TimeoutError("auth test was not released")
            return ""

        def request():
            result = self.request("/zhidie/support", {}, auth="Bearer forged")
            if result[0] == 429:
                mark_arrived()
            return result[0]

        with patch.object(p, "rdapi_username", side_effect=slow_auth) as auth, \
                ThreadPoolExecutor(max_workers=25) as pool:
            pending = [pool.submit(request) for _ in range(25)]
            try:
                self.assertTrue(arrived.wait(5))
            finally:
                release.set()
            statuses = [future.result(timeout=5) for future in pending]
        self.assertLessEqual(auth.call_count, 20)
        self.assertEqual(statuses.count(401), 20)
        self.assertEqual(statuses.count(429), 5)

    def test_security_bearer_success_refunds_only_its_reservation(self):
        self.enroll()
        self.assign()
        entered, release = threading.Event(), threading.Event()

        def auth(bearer):
            if bearer == "Bearer customer1":
                entered.set()
                if not release.wait(5):
                    raise TimeoutError("auth test was not released")
                return "kh1"
            return ""

        with patch.object(p.time, "monotonic", return_value=1000), \
                patch.object(p, "rdapi_username", side_effect=auth), ThreadPoolExecutor(max_workers=1) as pool:
            success = pool.submit(self.request, "/zhidie/lan/join", {}, auth="Bearer customer1")
            try:
                self.assertTrue(entered.wait(5))
                self.assertEqual(self.request("/zhidie/support", {}, auth="Bearer forged")[0], 401)
            finally:
                release.set()
            self.assertEqual(success.result(timeout=5)[0], 200)
            for _ in range(19):
                self.assertEqual(self.request("/zhidie/support", {}, auth="Bearer forged")[0], 401)
            self.assertEqual(self.request("/zhidie/support", {}, auth="Bearer forged")[0], 429)

    def test_security_listen_defaults_environment_and_wireguard_fallback(self):
        spec = importlib.util.spec_from_file_location("listen_platform", Path(p.__file__))
        isolated = importlib.util.module_from_spec(spec)
        with patch.dict(os.environ, {}, clear=True):
            spec.loader.exec_module(isolated)
        self.assertEqual(isolated.LISTEN, ("10.66.0.1", 21120))
        self.assertEqual(isolated.LISTEN_LOCAL, ("127.0.0.1", 21120))
        with patch.dict(os.environ, {"ZHIDIE_LISTEN_WG": "192.0.2.1", "ZHIDIE_LISTEN_LOCAL": "127.0.0.2",
                                    "ZHIDIE_LISTEN_PORT": "21220"}):
            spec.loader.exec_module(isolated)
        self.assertEqual(isolated.LISTEN, ("192.0.2.1", 21220))
        self.assertEqual(isolated.LISTEN_LOCAL, ("127.0.0.2", 21220))
        for fail in (False, True):
            local, wireguard = MagicMock(), MagicMock()
            local.__enter__.return_value = local
            wireguard.__enter__.return_value = wireguard
            local.serve_forever.side_effect = KeyboardInterrupt
            with patch.object(p, "ThreadingHTTPServer", side_effect=[local, OSError("no WG") if fail else wireguard]) as server, \
                    redirect_stderr(io.StringIO()) as errors, self.assertRaises(KeyboardInterrupt):
                p.serve_http()
            self.assertEqual(server.call_args_list[0].args, (p.LISTEN_LOCAL, p.Handler))
            self.assertEqual(server.call_args_list[1].args, (p.LISTEN, p.Handler))
            local.serve_forever.assert_called_once()
            local.__exit__.assert_called_once()
            if fail:
                self.assertIn("no WG", errors.getvalue())
                self.assertIn(str(p.LISTEN), errors.getvalue())
            else:
                wireguard.serve_forever.assert_called_once()
                wireguard.shutdown.assert_called_once()
                wireguard.__exit__.assert_called_once()

    def test_security_wireguard_listener_retries_until_bound_and_stops(self):
        stop, wireguard = MagicMock(), MagicMock()
        stop.wait.side_effect = [False, False, False, True]
        wireguard.__enter__.return_value = wireguard
        with patch.object(p, "ThreadingHTTPServer", side_effect=[OSError("no WG"), OSError("no WG"), wireguard]) as server, \
                patch.object(p.threading, "Thread") as thread, \
                patch.object(p.time, "monotonic", side_effect=[0, 60, 65]), redirect_stderr(io.StringIO()) as errors:
            p.retry_wireguard_listener(stop)
        self.assertEqual(server.call_count, 3)
        self.assertTrue(all(call.args == (p.LISTEN, p.Handler) for call in server.call_args_list))
        self.assertEqual([call.args for call in stop.wait.call_args_list], [(5,), (5,), (5,), ()])
        self.assertEqual(errors.getvalue().count("no WG"), 1)
        thread.assert_called_once_with(target=wireguard.serve_forever, daemon=True)
        thread.return_value.start.assert_called_once()
        wireguard.shutdown.assert_called_once()
        thread.return_value.join.assert_called_once()
        wireguard.__exit__.assert_called_once()

    def test_security_download_socket_timeouts_and_slot_release(self):
        handler = p.Handler.__new__(p.Handler)
        handler.request = MagicMock()
        with patch.object(p.BaseHTTPRequestHandler, "setup"):
            handler.setup()
        self.assertTrue(0 < p.HTTP_READ_TIMEOUT <= 30)
        self.assertTrue(0 < p.HOST_DOWNLOAD_TIMEOUT <= 60)
        handler.request.settimeout.assert_called_once_with(p.HTTP_READ_TIMEOUT)
        body = {"id": "1001", "token": self.enroll()}
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ timeout")
        p.publish_host(installer, 10)
        handler.connection = MagicMock()
        handler.headers = Message()
        handler.send_response = handler.send_header = handler.end_headers = MagicMock()
        handler.wfile = MagicMock()
        handler.wfile.write.side_effect = TimeoutError("slow reader")
        with redirect_stderr(io.StringIO()) as errors:
            handler.update_download(body)
        self.assertIn("slow reader", errors.getvalue())
        self.assertEqual([c.args for c in handler.connection.settimeout.call_args_list],
                         [(p.HOST_DOWNLOAD_TIMEOUT,), (p.HTTP_READ_TIMEOUT,)])
        self.assertEqual(self.ok("/zhidie/update/download", body), installer.read_bytes())

    def test_security_promote_host_heartbeat_waits_for_flock_without_state_lock(self):
        body = {"id": "1001", "token": self.enroll()}
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ promote lock")
        p.set_device_channel("1001", "test")
        p.publish_host(installer, 10, channel="test", signed=self.host_envelope_file(installer, 10))
        p.set_device_channel("1001", "stable")
        spec = importlib.util.spec_from_file_location("promoting_platform", Path(p.__file__))
        promoter = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(promoter)
        promoting, waiting, release = threading.Event(), threading.Event(), threading.Event()
        rollout = promoter.new_host_rollout

        def slow_rollout(*args):
            promoting.set()
            if not release.wait(8):
                raise TimeoutError("promote test was not released")
            return rollout(*args)

        if os.name == "nt":
            import msvcrt as locking
            name, exclusive = "locking", locking.LK_LOCK
        else:
            import fcntl as locking
            name, exclusive = "flock", locking.LOCK_EX
        acquire = getattr(locking, name)

        def observed_lock(file, mode, *args):
            if mode == exclusive and promoting.is_set():
                waiting.set()
            return acquire(file, mode, *args)

        # Independent module locks model the CLI process sharing host.lock with the server.
        with patch.multiple(promoter, DB=p.DB, UPDATES=p.UPDATES), \
                patch.object(promoter, "new_host_rollout", side_effect=slow_rollout), \
                patch.object(locking, name, side_effect=observed_lock), ThreadPoolExecutor(max_workers=3) as pool:
            promotion = pool.submit(promoter.promote_host)
            try:
                self.assertTrue(promoting.wait(5))
                heartbeat = pool.submit(self.request, "/zhidie/heartbeat", body)
                self.assertTrue(waiting.wait(5))
                write = pool.submit(self.request, "/zhidie/admin/codes", {})
                self.assertEqual(write.result(timeout=2)[0], 200)
            finally:
                release.set()
            self.assertEqual(promotion.result(timeout=5)["build"], 10)
            self.assertEqual(heartbeat.result(timeout=5)[0], 200)

    def test_device_key_tofu_and_all_authenticated_routes(self):
        body = {"id": "1001", "token": self.enroll(), "hash": "new-hash", "allow": True}
        self.assign()
        path = "/zhidie/heartbeat"
        self.ok(path, body)
        self.assertEqual(p.get_device("1001")["key_pub"], "")
        key, headers = self.device_signature(path, body)
        self.ok(path, body, headers=headers)
        self.assertEqual(p.get_device("1001")["key_pub"], headers["X-Zhidie-Pub"])
        for route in ("heartbeat", "rotated", "kicked", "t3/result", "support/host", "update/download"):
            with self.subTest(route=route):
                self.assertEqual(self.request("/zhidie/" + route, body)[0], 401)
                _, signed = self.device_signature("/zhidie/" + route, body, key)
                signed.pop("X-Zhidie-Pub")
                # Authentication succeeds even if this route needs further application state.
                self.assertNotIn(self.request("/zhidie/" + route, body, headers=signed)[0], (401, 403, 500))

    def test_unregistered_device_gets_no_key_reset_unless_revoked(self):
        # Only a staff revoke tells a host to drop its key. An unsigned heartbeat from an
        # unregistered device gets no reset: a late reset could delete a key that a request
        # already in flight registers (permanent 401).
        body = {"id": "1001", "token": self.enroll()}
        path = "/zhidie/heartbeat"
        first = self.ok(path, body)
        self.assertNotIn("device_key_reset", first)
        self.assertNotIn("device_key_unregistered", first)
        key, headers = self.device_signature(path, body)
        self.assertNotIn("device_key_reset", self.ok(path, body, headers=headers))
        self.assertEqual(p.get_device("1001")["key_pub"], headers["X-Zhidie-Pub"])

    def test_device_signature_rejects_missing_wrong_path_and_changed_body(self):
        body = {"id": "1001", "token": self.enroll()}
        path = "/zhidie/heartbeat"
        key, headers = self.device_signature(path, body)
        self.ok(path, body, headers=headers)
        for missing in ("X-Zhidie-Ts", "X-Zhidie-Nonce", "X-Zhidie-Sig"):
            _, signed = self.device_signature(path, body, key)
            signed.pop(missing)
            self.assertEqual(self.request(path, body, headers=signed)[0], 401)
        for signed in (self.device_signature(path, body)[1],
                       self.device_signature("/zhidie/kicked", body, key)[1],
                       self.device_signature(path, {**body, "build": 123}, key)[1]):
            self.assertEqual(self.request(path, body, headers=signed)[0], 401)
        raw = json.dumps(body).encode()
        _, signed = self.device_signature(path, body, key, raw=raw)
        self.assertEqual(self.request(path, raw=raw + b" ", headers=signed)[0], 401)
        signed["X-Zhidie-Sig"] = base64.b64encode(bytes(64)).decode()
        self.assertEqual(self.request(path, body, headers=signed)[0], 401)

    def test_device_tofu_rejects_invalid_registration(self):
        body = {"id": "1001", "token": self.enroll()}
        path = "/zhidie/heartbeat"
        for field, value in (("X-Zhidie-Pub", "bad"), ("X-Zhidie-Sig", "bad"),
                             ("X-Zhidie-Sig", base64.b64encode(bytes(64)).decode()),
                             ("X-Zhidie-Nonce", "bad"), ("X-Zhidie-Ts", "nan")):
            _, signed = self.device_signature(path, body)
            signed[field] = value
            self.assertEqual(self.request(path, body, headers=signed)[0], 401)
            self.assertEqual(p.get_device("1001")["key_pub"], "")
        self.ok(path, body)

    def test_device_clock_error_returns_now_and_fresh_retry_succeeds(self):
        body = {"id": "1001", "token": self.enroll()}
        path, now = "/zhidie/heartbeat", int(time.time())
        key, headers = self.device_signature(path, body, ts=now)
        self.ok(path, body, headers=headers)
        with patch.object(p.time, "time", return_value=now):
            for delta in (-301, 301):
                _, signed = self.device_signature(path, body, key, ts=now + delta)
                self.assertEqual(self.request(path, body, headers=signed), (401, {"error": "clock", "now": now}))
            for delta in (-300, 300):
                _, signed = self.device_signature(path, body, key, ts=now + delta)
                self.ok(path, body, headers=signed)

    def test_device_nonce_replay_is_atomic_and_old_entries_are_cleaned(self):
        body = {"id": "1001", "token": self.enroll()}
        path, now = "/zhidie/heartbeat", int(time.time())
        key, headers = self.device_signature(path, body, ts=now - 300)
        with ThreadPoolExecutor(max_workers=2) as pool:
            results = list(pool.map(lambda _: self.request(path, body, headers=headers)[0], range(2)))
        self.assertEqual(sorted(results), [200, 401])
        _, same_nonce = self.device_signature(path, body, key, nonce=headers["X-Zhidie-Nonce"])
        self.assertEqual(self.request(path, body, headers=same_nonce)[0], 401)
        with closing(p.db()) as con, con:
            con.execute("INSERT INTO nonces VALUES (?,?,?)", ("1001", "old", now - 601))
            con.execute("INSERT INTO nonces VALUES (?,?,?)", ("1001", "recent", now - 590))
        _, signed = self.device_signature(path, body, key)
        self.ok(path, body, headers=signed)
        with closing(p.db()) as con:
            self.assertEqual(con.execute("SELECT COUNT(*) FROM nonces WHERE nonce='old'").fetchone()[0], 0)
            self.assertEqual(con.execute("SELECT COUNT(*) FROM nonces WHERE nonce='recent'").fetchone()[0], 1)

    def test_device_revoke_and_reenroll_clear_key(self):
        path = "/zhidie/heartbeat"
        body = {"id": "1001", "token": self.enroll()}
        key, signed = self.device_signature(path, body)
        self.ok(path, body, headers=signed)
        self.assign()
        code = self.ok("/zhidie/admin/codes", {})["code"]
        enroll = {"code": code, "id": "1001", "name": "host", "hash": "hash"}
        self.assertEqual(self.request("/zhidie/enroll", enroll)[0], 403)
        self.assertTrue(p.get_device("1001")["key_pub"])
        enroll["token"] = body["token"]
        self.assertEqual(self.request("/zhidie/enroll", enroll)[0], 403)
        _, signed = self.device_signature("/zhidie/enroll", enroll, key)
        response = self.ok("/zhidie/enroll", enroll, headers=signed)
        self.assertFalse(response["device_key_reset"])
        self.assertEqual(p.get_device("1001")["key_pub"], signed["X-Zhidie-Pub"])
        body["token"] = response["token"]
        self.assertEqual(self.request(path, body)[0], 401)
        _, signed = self.device_signature(path, body, key)
        self.ok(path, body, headers=signed)
        self.ok("/zhidie/admin/device/revoke", {"id": "1001"})
        self.assertEqual(p.get_device("1001")["key_pub"], "")
        self.assertTrue(self.ok(path, body)["device_key_reset"])
        _, signed = self.device_signature(path, body, key)
        self.ok(path, body, headers=signed)
        self.assertEqual(p.get_device("1001")["key_pub"], "")
        body["token"] = self.enroll()
        _, signed = self.device_signature(path, body)
        self.ok(path, body, headers=signed)
        self.assertEqual(p.get_device("1001")["key_pub"], signed["X-Zhidie-Pub"])
        # Even an unassigned device must retain its registered key until staff revokes it.
        self.assertEqual(self.request("/zhidie/enroll", enroll)[0], 403)
        self.ok("/zhidie/admin/device/revoke", {"id": "1001"})
        body["token"] = self.enroll()
        self.assertEqual(p.get_device("1001")["key_pub"], "")

    def test_device_crypto_missing_stops_http_startup(self):
        module = "cryptography.hazmat.primitives.asymmetric.ed25519"
        with patch.dict("sys.modules", {module: None}), patch("sys.argv", ["zhidie_platform.py", "serve"]), \
                patch.object(p, "ThreadingHTTPServer") as server, patch.object(p, "otp_key") as otp:
            with self.assertRaises(ImportError):
                p.main()
            server.assert_not_called()
            otp.assert_not_called()

    def book(self, user, peer="1001"):
        return next(r for r in self.fake.rows if r["user_id"] == self.fake.users[user] and r["id"] == peer)

    def t3_device(self, peer="1001"):
        token = self.enroll(peer)
        self.assign(peer)
        suffix = len(self.fake.nodes) + 2
        self.fake.nodes.append({"id": peer, "name": "zd-" + peer,
                                "online": True, "tags": [p.cloudpc_tag(peer)], "ipAddresses": [f"100.88.0.{suffix}"]})
        p.publish_t3("0.1.13", "a" * 64, 170018815, "https://dl.fancr.top/zhidie/t3.zip")
        return {"id": peer, "token": token, "t3_cleanup_keys": True, "t3_cleanup_sid": True, "t3_cleanup_snapshot": True}

    def t3_start(self, peer="1001", action="install", **extra):
        if action in ("bridge-off", "connect-off", "uninstall", "ssh-remove"):
            extra = {"confirm": True, "privacy_lease": p.get_device(peer)["privacy_lease"], **extra}
        return self.request("/zhidie/t3", {"id": peer, "action": action,
                            "pk": base64.b64encode(bytes(32)).decode(), **extra}, auth="Bearer customer1")

    def test_t3_ownership_lease_trial_and_input(self):
        body = self.t3_device()
        request = {"id": body["id"], "action": "install", "pk": base64.b64encode(bytes(32)).decode()}
        self.assertEqual(self.request("/zhidie/t3", request)[0], 401)
        self.assertEqual(self.request("/zhidie/t3", request, auth="Bearer customer2")[0], 403)
        for extra in ({"action": "exec"}, {"pk": "!"}, {"pk": base64.b64encode(bytes(31)).decode()}):
            self.assertEqual(self.t3_start(**extra)[0], 400)
        with closing(p.db()) as con, con:
            con.execute("UPDATE devices SET lease_until=?", (time.time() - 1,))
        self.assertEqual(self.t3_start()[0], 403)
        with closing(p.db()) as con, con:
            con.execute("UPDATE devices SET customer='trial-example', lease_until=?", (time.time() + 3600,))
        with patch.object(p, "rdapi_username", return_value="trial-example"):
            self.assertEqual(self.t3_start()[0], 403)

    def test_zhidie_privacy_jobs_keys_and_owner(self):
        body = {"id": "1001", "token": self.enroll(), "t3_cleanup_sid": True}
        self.assign()
        scan = ""
        for action in ("privacy-scan", "privacy-clear"):
            request = {"id": "1001", "action": action, "pk": base64.b64encode(bytes(32)).decode(), "keys": ["bridge"]}
            self.assertIn(action, p.T3_ACTIONS)
            if action == "privacy-clear":
                request.update(confirm=True, privacy_lease=p.get_device("1001")["privacy_lease"], scan_id=scan)
            self.assertEqual(self.request("/zhidie/t3", request)[0], 401)
            self.assertEqual(self.request("/zhidie/t3", request, auth="Bearer customer2")[0], 403)
            job = self.ok("/zhidie/t3", request, auth="Bearer customer1")["job"]
            offered = self.ok("/zhidie/heartbeat", body)["t3"]
            self.assertEqual(offered["action"], action)
            self.assertEqual(offered.get("keys"), ["bridge"] if action == "privacy-clear" else None)
            sealed = base64.b64encode(bytes(300)).decode()
            self.ok("/zhidie/t3/result", {**body, "job": job, "state": "done", "sealed": sealed,
                    "privacy_lease": offered["privacy_lease"], "cleanup_sid": "S-1-5-21-100-200-300-1001",
                    **({"scanned_keys": ["bridge"]} if action == "privacy-scan" else {})})
            scan = job
            self.ok("/zhidie/heartbeat", {**body, "privacy_idle_job": job})
            self.assertEqual(self.request("/zhidie/t3/poll", {"id": "1001", "job": job}, auth="Bearer customer2")[0], 403)
            self.assertEqual(self.ok("/zhidie/t3/poll", {"id": "1001", "job": job}, auth="Bearer customer1")["sealed"], sealed)
        for keys in (None, [], "all", ["claude_login"], ["browser"], ["all", "bridge"], ["bridge", "bridge"], [1], [{}]):
            self.assertEqual(self.request("/zhidie/t3", {**request, "keys": keys}, auth="Bearer customer1")[0], 400)
        self.assertEqual(self.request("/zhidie/t3", {**request, "action": "privacy-exec"}, auth="Bearer customer1")[0], 400)
        with closing(p.db()) as con, con:
            con.execute("UPDATE devices SET lease_until=?", (time.time() - 1,))
        for action in ("privacy-scan", "privacy-clear"):
            self.assertEqual(self.request("/zhidie/t3", {**request, "action": action}, auth="Bearer customer1")[0], 403)
        with closing(p.db()) as con, con:
            con.execute("UPDATE devices SET customer='trial-example',lease_until=?", (time.time() + 3600,))
        with patch.object(p, "rdapi_username", return_value="trial-example"):
            for action in ("privacy-scan", "privacy-clear"):
                self.assertEqual(self.request("/zhidie/t3", {**request, "action": action}, auth="Bearer customer1")[0], 403)

    def test_privacy_clear_requires_categories_from_the_confirmed_scan(self):
        body = {**self.t3_device(), "t3_cleanup_sid": True}
        auth = "Bearer customer1"
        envelope = {"id": body["id"], "pk": base64.b64encode(bytes(32)).decode()}
        scan = self.ok("/zhidie/t3", {**envelope, "action": "privacy-scan"}, auth=auth)["job"]
        offered = self.ok("/zhidie/heartbeat", body)["t3"]
        lease = offered["privacy_lease"]
        self.ok("/zhidie/t3/result", {**body, "job": scan, "privacy_lease": lease, "state": "done",
                     "cleanup_sid": "S-1-5-21-100-200-300-1001", "scanned_keys": ["bridge"]})
        self.ok("/zhidie/heartbeat", {**body, "privacy_idle_job": scan})
        clear = {**envelope, "action": "privacy-clear", "confirm": True, "scan_id": scan, "privacy_lease": lease}
        for keys in (["all"], ["git_credentials"], ["bridge", "git_credentials"]):
            self.assertEqual(self.request("/zhidie/t3", {**clear, "keys": keys}, auth=auth)[0], 400)
        self.assertNotIn("scanned_keys", self.ok("/zhidie/t3/poll", {"id": body["id"], "job": scan}, auth=auth))
        self.ok("/zhidie/t3", {**clear, "keys": ["bridge"]}, auth=auth)
        self.assertEqual(self.ok("/zhidie/heartbeat", body)["t3"]["keys"], ["bridge"])

    def test_customer_cleanup_confirmation_is_bound_to_scan_items_and_sid(self):
        body = self.t3_device()
        auth = "Bearer customer1"
        envelope = {"id": body["id"], "pk": base64.b64encode(bytes(32)).decode()}
        scan = self.ok("/zhidie/t3", {**envelope, "action": "cleanup-scan"}, auth=auth)["job"]
        lease = self.ok("/zhidie/heartbeat", body)["privacy_lease"]
        sid = "S-1-5-21-100-200-300-1001"
        item = {"key": "desktop", "label": "桌面", "count": 1, "bytes": 5, "skipped": False, "note": ""}
        self.ok("/zhidie/t3/result", {**body, "job": scan, "privacy_lease": lease, "state": "done",
                                     "items": [item], "cleanup_sid": sid, "cleanup_snapshot": True})
        run = {**envelope, "action": "cleanup-run", "scan_id": scan, "privacy_lease": lease, "confirm": True}
        self.assertEqual(self.request("/zhidie/t3", {**run, "keys": ["downloads"]}, auth=auth)[0], 400)
        job = self.ok("/zhidie/t3", {**run, "keys": ["desktop"]}, auth=auth)["job"]
        self.assertEqual(self.ok("/zhidie/heartbeat", body)["t3"]["cleanup_sid"], sid)
        self.assertEqual(self.request("/zhidie/t3", {**run, "keys": ["desktop"]}, auth=auth)[0], 409)
        poll = self.ok("/zhidie/t3/poll", {"id": body["id"], "job": job}, auth=auth)
        self.assertNotIn("cleanup_sid", poll)

    def test_zhidie_privacy_log_current_lease_and_customer(self):
        body = {"id": "1001", "token": self.enroll()}
        until = time.time() + 7200
        self.assign(until=until)
        lease = self.ok("/zhidie/heartbeat", body)["privacy_lease"]
        start = int(time.time() * 1000)
        entry = {"session": "a" * 32, "lease": lease, "peer_id": "2001", "auth": "unknown", "start_ms": start, "end_ms": None}
        self.ok("/zhidie/heartbeat", {**body, "privacy_sessions": [entry]})
        log = self.ok("/zhidie/t3/privacy-log", {"id": "1001"}, auth="Bearer customer1")
        self.assertEqual(log["lease_end_ms"], int(until * 1000))
        self.assertEqual(len(log["entries"]), 1)
        self.assertEqual(log["entries"][0]["who"], "未识别的登录方式")
        self.assertEqual(self.request("/zhidie/t3/privacy-log", {"id": "1001"}, auth="Bearer customer2")[0], 403)
        self.ok("/zhidie/heartbeat", {**body, "privacy_sessions": [{**entry, "end_ms": start + 1}]})
        self.assertEqual(self.ok("/zhidie/t3/privacy-log", {"id": "1001"}, auth="Bearer customer1")["entries"][0]["end_ms"], start + 1)
        self.assign(until=until + 600)
        self.assertEqual(p.get_device("1001")["privacy_lease"], lease)
        self.assign(user="kh2", until=until)
        self.ok("/zhidie/heartbeat", {**body, "privacy_sessions": [entry]})
        self.assertEqual(self.ok("/zhidie/t3/privacy-log", {"id": "1001"}, auth="Bearer customer2")["entries"], [])
        self.assign(user="kh1", until=until)
        self.assertEqual(self.ok("/zhidie/t3/privacy-log", {"id": "1001"}, auth="Bearer customer1")["entries"], [])

    def test_zhidie_privacy_heartbeat_validation_and_link_issuer(self):
        body = {"id": "1001", "token": self.enroll()}
        self.assign()
        lease = self.ok("/zhidie/heartbeat", body)["privacy_lease"]
        ticket = self.ok("/zhidie/admin/tickets", {"id": "1001", "by": "客服甲"})
        with closing(p.db()) as con:
            prefix = con.execute("SELECT otp_h1 FROM tickets WHERE ticket_hash=?", (p.h(ticket["ticket"]),)).fetchone()[0][:12]
        entry = {"session": "b" * 32, "lease": lease, "peer_id": "2002", "auth": "link", "ticket": prefix,
                 "start_ms": int(time.time() * 1000), "end_ms": None}
        self.ok("/zhidie/heartbeat", {**body, "privacy_sessions": [entry]})
        log = self.ok("/zhidie/t3/privacy-log", {"id": "1001"}, auth="Bearer customer1")
        self.assertEqual((log["entries"][0]["kind"], log["entries"][0]["who"]), ("link", "一次性链接（客服甲）"))
        for extra in ({"start_ms": True}, {"end_ms": 0}, {"auth": "admin"}, {"peer_id": "x" * 65},
                      {"session": "bad"}, {"lease": "bad"}, {"ticket": "!"}, {"start_ms": 10**30}):
            response = self.ok("/zhidie/heartbeat", {**body, "privacy_sessions": [{**entry, **extra}, {**entry, "session": "c" * 32}]})
            self.assertEqual(response["privacy_sessions_dropped"], 1)
        for entries in ([entry] * 21, {}, [None]):
            self.assertEqual(self.ok("/zhidie/heartbeat", {**body, "privacy_sessions": entries})["privacy_sessions_dropped"], 1)
        self.ok("/zhidie/heartbeat", {**body, "privacy_sessions": [{**entry, "session": f"{i:032x}"} for i in range(20)]})
        self.assertEqual(self.request("/zhidie/heartbeat", {**body, "token": "wrong", "privacy_sessions": [entry]})[0], 403)

    def test_zhidie_bridge_lease_owner_false_does_not_leak_deadline(self):
        self.enroll()
        until = time.time() + 3600
        self.assign(until=until)
        request = {"id": "1001"}
        self.assertEqual(self.request("/zhidie/t3/privacy-owner", request)[0], 401)
        self.assertEqual(self.ok("/zhidie/t3/privacy-owner", request, auth="Bearer customer1"),
                         {"owner": True, "lease_end_ms": int(until * 1000), "privacy_lease": p.get_device("1001")["privacy_lease"]})
        self.assertEqual(self.ok("/zhidie/t3/privacy-owner", request, auth="Bearer customer2"), {"owner": False, "lease_end_ms": 0})
        for changes in ({"lease_until": time.time() - 1}, {"customer": "trial-example"}, {"revoked": 1}):
            with closing(p.db()) as con, con:
                con.execute("UPDATE devices SET customer='kh1',lease_until=?,revoked=0", (until,))
                for key, value in changes.items():
                    con.execute(f"UPDATE devices SET {key}=?", (value,))
            with patch.object(p, "rdapi_username", return_value=changes.get("customer", "kh1")):
                self.assertEqual(self.ok("/zhidie/t3/privacy-owner", request, auth="Bearer customer1"),
                                 {"owner": False, "lease_end_ms": 0})

    def test_zhidie_privacy_stale_job_rejected_after_handover(self):
        body = {"id": "1001", "token": self.enroll(), "t3_cleanup_sid": True}
        self.assign()
        lease = p.get_device("1001")["privacy_lease"]
        request = {"id": "1001", "action": "privacy-clear", "keys": ["bridge"],
                   "pk": base64.b64encode(bytes(32)).decode()}
        self.assertEqual(self.request("/zhidie/t3", request, auth="Bearer customer1")[0], 400)
        self.assertEqual(self.request("/zhidie/t3", {**request, "confirm": True, "privacy_lease": lease},
                                      auth="Bearer customer1")[0], 409)
        p.T3_REQUESTS.clear()
        scan = self.ok("/zhidie/t3", {**request, "action": "privacy-scan"}, auth="Bearer customer1")["job"]
        self.ok("/zhidie/heartbeat", body)
        self.ok("/zhidie/t3/result", {**body, "job": scan, "privacy_lease": lease, "state": "done",
                                      "cleanup_sid": "S-1-5-21-100-200-300-1001", "scanned_keys": ["bridge"]})
        job = self.ok("/zhidie/t3", {**request, "confirm": True, "privacy_lease": lease, "scan_id": scan},
                      auth="Bearer customer1")["job"]
        self.assertEqual(self.ok("/zhidie/heartbeat", body)["t3"]["job"], job)
        self.ok("/zhidie/t3/result", {**body, "job": job, "privacy_lease": lease, "state": "running"})
        self.assign(user="kh2")
        self.assertNotEqual(p.get_device("1001")["privacy_lease"], lease)
        self.assertNotIn("t3", self.ok("/zhidie/heartbeat", body))
        for state in ("running", "done", "failed"):
            self.assertEqual(self.request("/zhidie/t3/result", {**body, "job": job,
                             "privacy_lease": lease, "state": state})[0], 409)

    def test_zhidie_privacy_generation_change_rejects_old_progress(self):
        body = {"id": "1001", "token": self.enroll()}
        self.assign()
        job = self.ok("/zhidie/t3", {"id": "1001", "action": "privacy-scan",
                      "pk": base64.b64encode(bytes(32)).decode()}, auth="Bearer customer1")["job"]
        lease = self.ok("/zhidie/heartbeat", body)["t3"]["privacy_lease"]
        with closing(p.db()) as con, con:
            con.execute("UPDATE devices SET lease_until=?", (time.time() - 1,))
        self.ok("/zhidie/heartbeat", {**body, "privacy_idle_job": job})
        self.assign(until=0)
        self.assertNotEqual(p.get_device("1001")["privacy_lease"], lease)
        self.assertEqual(self.request("/zhidie/t3/result", {**body, "job": job,
                         "privacy_lease": lease, "state": "running"})[0], 409)

    def test_zhidie_privacy_credential_labels(self):
        body = {"id": "1001", "token": self.enroll()}
        self.assign()
        lease = self.ok("/zhidie/heartbeat", body)["privacy_lease"]
        entries = [{"session": f"{i:032x}", "lease": lease, "peer_id": "2001", "auth": auth,
                    "start_ms": int(time.time() * 1000), "end_ms": None}
                   for i, auth in enumerate(("staff", "customer", "unknown"))]
        response = self.ok("/zhidie/heartbeat", {**body, "privacy_sessions": [None, *entries]})
        self.assertEqual(response["privacy_sessions_dropped"], 1)
        records = self.ok("/zhidie/t3/privacy-log", {"id": "1001"}, auth="Bearer customer1")["entries"]
        self.assertEqual({(r["kind"], r["who"]) for r in records},
                         {("staff", "调试密码登录"), ("customer", "客户账号密码"), ("customer", "未识别的登录方式")})

    def test_t3_address_change_report_updates_existing_pair_result(self):
        body = self.t3_device()
        job = self.t3_start(action="pair")[1]["job"]
        self.ok("/zhidie/heartbeat", body)
        sealed = base64.b64encode(b"ciphertext" * 20).decode()
        self.ok("/zhidie/t3/result", {**body, "job": job, "state": "done", "ip": "100.88.0.7",
                                    "version": "0.1.13", "port": 3773, "sealed": sealed, "healthy": True})
        report = {**body, "job": "address", "ip": "100.88.0.1"}
        self.assertEqual(self.request("/zhidie/t3/result", {**report, "token": "wrong"})[0], 403)
        self.assertEqual(self.request("/zhidie/t3/result", {**report, "ip": "0.0.0.0"})[0], 400)
        self.assertEqual(self.request("/zhidie/t3/result", report)[0], 409)
        self.fake.nodes[0]["ipAddresses"] = ["100.88.0.1"]
        self.ok("/zhidie/t3/result", report)
        row = p.get_device(body["id"])
        self.assertEqual((row["t3_ip"], row["t3_state"], row["t3_version"]), ("100.88.0.1", "done", "0.1.13"))
        self.assertEqual(p.T3_JOBS[body["id"]]["ip"], "100.88.0.1")
        reply = self.ok("/zhidie/t3/poll", {"id": body["id"], "job": job}, auth="Bearer customer1")
        self.assertEqual((reply["ip"], reply["sealed"]), ("100.88.0.1", sealed))

    def test_t3_lan_ip_address_change_is_owner_only_and_keeps_unknown_empty(self):
        body = self.t3_device()
        report = {**body, "job": "address", "ip": "100.88.0.1"}
        self.fake.nodes.append({"id": "other", "name": "zd-1001", "online": True, "ipAddresses": ["100.88.0.1"]})
        self.assertEqual(self.request("/zhidie/t3/result", report)[0], 409)
        query = {"id": body["id"]}
        self.assertEqual(self.request("/zhidie/t3/lan-ip", query)[0], 401)
        self.assertEqual(self.request("/zhidie/t3/lan-ip", query, auth="Bearer customer2")[0], 403)
        old = self.ok("/zhidie/t3/lan-ip", query, auth="Bearer customer1")
        self.assertEqual(old, {"lan_ip": "100.88.0.2", "t3_ip": ""})
        self.fake.nodes[1]["ipAddresses"] = ["100.88.0.9"]
        self.fake.nodes[0]["ipAddresses"] = ["100.88.0.1"]
        p.refresh_nodes()
        self.ok("/zhidie/t3/result", report)
        self.assertEqual(self.ok("/zhidie/t3/lan-ip", query, auth="Bearer customer1"),
                         {"lan_ip": "100.88.0.1", "t3_ip": "100.88.0.1"})
        self.fake.nodes[0]["online"] = False
        self.fake.nodes[1]["ipAddresses"] = ["100.88.0.1"]
        self.assertEqual(self.ok("/zhidie/t3/lan-ip", query, auth="Bearer customer1"),
                         {"lan_ip": "", "t3_ip": ""})
        self.fake.nodes.clear()
        p.refresh_nodes()
        self.assertEqual(self.ok("/zhidie/t3/lan-ip", query, auth="Bearer customer1")["lan_ip"], "")
        with closing(p.db()) as con, con:
            con.execute("UPDATE devices SET lease_until=?", (time.time() - 1,))
        self.assertEqual(self.request("/zhidie/t3/lan-ip", query, auth="Bearer customer1")[0], 403)

    def test_t3_peers_address_change_refreshes_without_a_new_job(self):
        with patch.dict(os.environ, {"ZHIDIE_T3_NARROW": "1"}):
            body = self.t3_device()
            customer = {"name": "my-pc", "user": {"name": p.hs_user_name("kh1")}, "ipAddresses": ["100.88.0.7"]}
            self.fake.nodes.append(customer)
            p.refresh_nodes()
            self.assertEqual(self.ok("/zhidie/heartbeat", body)["t3"]["peers"], ["100.88.0.7"])
            job = self.t3_start(action="status")[1]["job"]
            customer["ipAddresses"] = ["100.88.0.1"]
            p.refresh_nodes()
            self.assertEqual(self.ok("/zhidie/heartbeat", body)["t3"]["peers"], ["100.88.0.1"])
            self.ok("/zhidie/t3/result", {**body, "job": job, "state": "done"})
            self.assertEqual(self.ok("/zhidie/heartbeat", body)["t3"]["peers"], ["100.88.0.1"])
            self.fake.nodes.remove(customer)
            p.refresh_nodes()
            self.assertEqual(self.ok("/zhidie/heartbeat", body)["t3"]["peers"], [])

    def test_t3_connect_actions_require_own_active_device(self):
        body = self.t3_device()
        for action in ("connect-on", "connect-off", "connect-status"):
            with self.subTest(action=action):
                request = {"id": body["id"], "action": action, "pk": base64.b64encode(bytes(32)).decode()}
                self.assertIn(action, p.T3_ACTIONS)
                self.assertEqual(self.request("/zhidie/t3", request)[0], 401)
                self.assertEqual(self.request("/zhidie/t3", request, auth="Bearer customer2")[0], 403)
                job = self.t3_start(action=action)[1]["job"]
                self.assertEqual(self.ok("/zhidie/heartbeat", body)["t3"]["action"], action)
                self.ok("/zhidie/t3/result", {**body, "job": job, "state": "done"})
                with closing(p.db()) as con, con:
                    con.execute("UPDATE devices SET lease_until=?", (time.time() - 1,))
                self.assertEqual(self.t3_start(action=action)[0], 403)
                with closing(p.db()) as con, con:
                    con.execute("UPDATE devices SET lease_until=?", (time.time() + 3600,))
        for action in ("connect", "connect-login", "connect-publish", "connect-on --publish"):
            self.assertEqual(self.t3_start(action=action)[0], 400)

    def test_zhidie_t3_connect_forwards_only_sealed_prompt(self):
        body = self.t3_device()
        sealed = base64.b64encode(b"x" * 128).decode()
        with redirect_stderr(io.StringIO()) as stderr:
            job = self.t3_start(action="connect-on")[1]["job"]
            self.ok("/zhidie/heartbeat", body)
            self.ok("/zhidie/t3/result", {**body, "job": job, "state": "done", "sealed": sealed,
                    "connect_active": True,
                    "login_url": "https://example.test/device?test-only", "code": "TEST-CODE"})
            poll = {"id": body["id"], "job": job}
            self.assertEqual(self.request("/zhidie/t3/poll", poll, auth="Bearer customer2")[0], 403)
            result = self.ok("/zhidie/t3/poll", poll, auth="Bearer customer1")
            self.assertEqual(result.pop("sealed"), sealed)
            self.assertIs(result["connect_active"], True)
            self.assertNotIn("login_url", result)
            self.assertNotIn("code", result)
            self.assertNotIn("sealed", self.ok("/zhidie/t3/poll", poll, auth="Bearer customer1"))
        with closing(p.db()) as con:
            stored = "\n".join(con.iterdump())
        for secret in (sealed, "https://example.test/device?test-only", "TEST-CODE"):
            self.assertNotIn(secret, stored)
            self.assertNotIn(secret, stderr.getvalue())

    def test_zhidie_t3_connect_blocks_pair_until_off_even_after_restart(self):
        body = self.t3_device()
        job = self.t3_start(action="connect-on")[1]["job"]
        paused = (409, {"error": "手机连接开启中，请在电脑上用同一个 T3 账号经 T3 Connect 连接"})
        self.assertEqual(self.t3_start(action="pair"), paused)
        self.ok("/zhidie/heartbeat", body)
        self.ok("/zhidie/t3/result", {**body, "job": job, "state": "done", "connect_active": True})
        p.T3_JOBS.clear()
        p.db().close()
        self.assertEqual(self.t3_start(action="pair"), paused)
        job = self.t3_start(action="connect-status")[1]["job"]
        self.ok("/zhidie/heartbeat", body)
        self.assertEqual(self.request("/zhidie/t3/result", {**body, "job": job, "state": "done",
                         "connect_active": "true"})[0], 400)
        self.ok("/zhidie/t3/result", {**body, "job": job, "state": "done", "connect_active": True})
        result = self.ok("/zhidie/t3/poll", {"id": body["id"], "job": job}, auth="Bearer customer1")
        self.assertIs(result["connect_active"], True)
        job = self.t3_start(action="connect-off")[1]["job"]
        self.ok("/zhidie/heartbeat", body)
        self.ok("/zhidie/t3/result", {**body, "job": job, "state": "failed", "connect_active": False,
                                   "msg": "设备解绑失败，请在 T3 Connect 账号页面移除此设备"})
        self.assertEqual(self.t3_start(action="pair")[0], 200)

    def test_zhidie_t3_handover_waits_for_connect_cutoff_before_releasing_password(self):
        body = self.t3_device()
        self.t3_start(action="connect-on")
        old = self.ok("/zhidie/heartbeat", body)["privacy_lease"]
        self.assign(user="kh2")
        heartbeat = self.ok("/zhidie/heartbeat", body)
        self.assertTrue(heartbeat["t3_connect_retire"])
        self.assertNotIn("t3", heartbeat)
        rotation = {**body, "hash": "fresh"}
        self.assertEqual(self.request("/zhidie/rotated", rotation)[0], 409)
        ack = {**body, "job": "connect-retired", "privacy_lease": old}
        self.assertEqual(self.request("/zhidie/t3/result", ack)[0], 409)
        self.ok("/zhidie/t3/result", {**ack, "privacy_lease": heartbeat["privacy_lease"]})
        self.ok("/zhidie/rotated", rotation)
        self.assertFalse(self.ok("/zhidie/heartbeat", body)["t3_connect_retire"])

    def test_t3_cloudpc_requires_device_tag_instead_of_user(self):
        self.t3_device()
        current = self.fake.nodes[0]
        for tags in (None, [], [p.cloudpc_tag("1002")]):
            with self.subTest(tags=tags):
                self.fake.nodes = [{**current, "tags": tags, "user": {"name": p.hs_user_name("kh1")}}]
                p.refresh_nodes()
                self.assertEqual(self.t3_start(), (409, {"error": "云电脑尚未加入虚拟局域网"}))
        self.fake.nodes = [{**current, "name": "renamed"}]
        p.refresh_nodes()
        self.assertEqual(self.t3_start()[0], 200)

    def test_t3_lan_manifest_and_install_slots(self):
        bodies = [self.t3_device(str(peer)) for peer in (1001, 1002, 1003)]
        nodes, self.fake.nodes = self.fake.nodes, []
        self.assertEqual(self.t3_start(), (409, {"error": "云电脑尚未加入虚拟局域网"}))
        self.fake.nodes = nodes
        (Path(p.UPDATES) / "t3.json").unlink()
        self.assertEqual(self.t3_start(), (409, {"error": "T3 Code 尚未发布"}))
        p.publish_t3("0.1.13", "a" * 64, 170018815, "https://dl.fancr.top/zhidie/t3.zip")
        for body in bodies:
            self.assertEqual(self.t3_start(body["id"], url="https://evil.test", sha256="bad")[0], 200)
        self.assertEqual(self.t3_start()[0], 409)
        replies = [self.ok("/zhidie/heartbeat", body) for body in bodies]
        for reply in replies[:2]:
            self.assertEqual(reply["t3"]["url"], "https://dl.fancr.top/zhidie/t3.zip")
            self.assertEqual(reply["t3"]["sha256"], "a" * 64)
            self.assertEqual(reply["t3"]["size"], 170018815)
            self.assertEqual(reply["t3"]["version"], "0.1.13")
        self.assertNotIn("t3", replies[2])
        self.assertTrue(all(reply["next"] == 10 for reply in replies))
        self.ok("/zhidie/t3/result", {**bodies[0], "job": replies[0]["t3"]["job"], "state": "done"})
        self.assertIn("t3", self.ok("/zhidie/heartbeat", bodies[2]))

    def test_t3_heartbeat_expires_in_includes_queued_time(self):
        bodies = [self.t3_device(str(peer)) for peer in (1001, 1002, 1003)]
        now = time.time()
        with patch.object(p.time, "time", return_value=now):
            for body in bodies:
                self.assertEqual(self.t3_start(body["id"])[0], 200)
            for body in bodies[:2]:
                self.assertEqual(self.ok("/zhidie/heartbeat", body)["t3"]["expires_in"], 900)
            self.assertNotIn("t3", self.ok("/zhidie/heartbeat", bodies[2]))
        with patch.object(p.time, "time", return_value=now + 700.25):
            self.assertEqual(self.ok("/zhidie/heartbeat", bodies[0])["t3"]["expires_in"], 199)
            self.ok("/zhidie/t3/result", {**bodies[0], "job": p.T3_JOBS["1001"]["job"], "state": "done"})
            self.assertEqual(self.ok("/zhidie/heartbeat", bodies[2])["t3"]["expires_in"], 199)
        with patch.object(p.time, "time", return_value=now + 899.5):
            self.assertEqual(self.ok("/zhidie/heartbeat", bodies[2])["t3"]["expires_in"], 0)
        with patch.object(p.time, "time", return_value=now + 900):
            self.assertNotIn("t3", self.ok("/zhidie/heartbeat", bodies[2]))

    def test_t3_sealed_once_result_auth_summary_and_timeout(self):
        body = self.t3_device()
        job = self.t3_start()[1]["job"]
        self.ok("/zhidie/heartbeat", body)
        sealed = base64.b64encode(b"ciphertext" * 20).decode()
        result = {**body, "job": job, "state": "done", "sealed": sealed,
                  "version": "0.1.13", "ip": "100.88.0.2", "port": 3773, "healthy": True}
        self.assertEqual(self.request("/zhidie/t3/result", {**result, "token": "bad"})[0], 403)
        self.ok("/zhidie/t3/result", result)
        poll = {"id": body["id"], "job": job}
        self.assertEqual(self.request("/zhidie/t3/poll", poll, auth="Bearer customer2")[0], 403)
        with ThreadPoolExecutor(max_workers=2) as pool:
            replies = list(pool.map(lambda _: self.ok("/zhidie/t3/poll", poll, auth="Bearer customer1"), range(2)))
        self.assertEqual([reply["sealed"] for reply in replies if "sealed" in reply], [sealed])
        self.ok("/zhidie/t3/result", result)  # Retried reports cannot restore an already consumed secret.
        self.assertNotIn("sealed", self.ok("/zhidie/t3/poll", poll, auth="Bearer customer1"))
        self.assertNotIn("sealed", p.T3_JOBS[body["id"]])
        summary = self.ok("/zhidie/admin/devices", method="GET")["devices"][0]["t3"]
        self.assertEqual({k: summary[k] for k in ("version", "ip", "port", "state")},
                         {"version": "0.1.13", "ip": "100.88.0.2", "port": 3773, "state": "done"})
        with closing(p.db()) as con:
            self.assertNotIn(sealed, " ".join(con.iterdump()))
        job = self.t3_start(action="status")[1]["job"]
        with patch.object(p.time, "time", return_value=time.time() + 901):
            self.assertEqual(self.ok("/zhidie/t3/poll", {**poll, "job": job}, auth="Bearer customer1")["state"], "failed")
        self.assertNotIn("t3", self.ok("/zhidie/heartbeat", body))

    def test_t3_rate_limit_and_publish_validation(self):
        self.t3_device()
        for _ in range(6):
            self.t3_start()
        self.assertEqual(self.t3_start()[0], 429)
        with patch.object(p.time, "time", return_value=time.time() + 61):
            self.assertEqual(self.t3_start()[0], 409)  # The still-pending job, rather than the rate limit.
        handler = p.Handler.__new__(p.Handler)
        handler.path = "/zhidie/t3/poll?sealed=private&pk=private"
        with redirect_stderr(io.StringIO()) as logs:
            handler.log_message('"%s" %s %s', handler.path, 200, 10)
        self.assertNotIn("private", logs.getvalue())
        valid = {"version": "0.1.13", "sha256": "A" * 64, "size": 12, "url": "https://fancr.top/t3.zip"}
        for extra in ({"version": "../x"}, {"version": "1.2"}, {"sha256": "a" * 63}, {"sha256": "z" * 64},
                      {"size": 0}, {"size": True}, {"url": "http://fancr.top/t3.zip"},
                      {"url": "https://fancr.top.evil/t3.zip"}, {"url": "https://user@fancr.top/t3.zip"}):
            with self.subTest(extra=extra), self.assertRaises(p.PlatformError):
                p.publish_t3(**{**valid, **extra})
        with patch.object(p.os, "replace", wraps=os.replace) as replace:
            p.publish_t3(**valid)
            self.assertEqual(replace.call_count, 1)
        self.assertEqual(p.t3_manifest()["sha256"], "a" * 64)
        with patch.object(p.sys, "argv", ["zhidie", "publish-t3", "--version", "0.1.13", "--sha256", "b" * 64,
                                         "--size", "13", "--url", "https://dl.fancr.top/t3.zip"]), redirect_stdout(io.StringIO()):
            p.main()
        self.assertEqual(p.t3_manifest()["size"], 13)

    def test_t3_desktop_manifest_auth_without_device_ownership(self):
        path = "/zhidie/t3/desktop"
        for auth in (None, "Bearer invalid", "Basic customer1"):
            self.assertEqual(self.request(path, auth=auth), (401, {"error": "请先登录"}))
        self.assertEqual(self.request(path, auth="Bearer customer1"),
                         (409, {"error": "T3 Code 桌面版尚未发布"}))
        manifest = p.publish_t3_desktop("0.1.13", "244f6992aade889b9fae763d8bc41d194992d8f89f70d9a3fdbbfab15ba68594",
                                       395318896, "https://dl.fancr.top/zhidie/T3-Code-0.1.13-x64.exe")
        for auth in ("Bearer customer1", "Bearer customer2"):
            self.assertEqual(self.ok(path, auth=auth), manifest)
        self.assertEqual(self.request(path)[0], 401)
        self.assertEqual(self.request(path, method="GET", auth="Bearer customer1")[0], 404)

    def test_t3_cloud_and_desktop_versions_publish_together(self):
        cloud = {"sha256": "a" * 64, "size": 12, "url": "https://dl.fancr.top/zhidie/t3.zip"}
        desktop = {"sha256": "b" * 64, "size": 13, "url": "https://dl.fancr.top/zhidie/T3.exe"}
        p.publish_t3("0.1.13", **cloud)
        p.publish_t3_desktop("0.1.13", **desktop)
        with self.assertRaises(p.PlatformError) as refused:
            p.publish_t3("0.1.14", **cloud)
        self.assertEqual(refused.exception.status, 409)
        with self.assertRaises(p.PlatformError):
            p.publish_t3_desktop("0.1.14", **desktop)
        self.assertEqual((p.t3_manifest()["version"], p.t3_desktop_manifest()["version"]), ("0.1.13", "0.1.13"))
        with self.assertRaises(p.PlatformError):
            p.publish_t3_pair("0.1.14", **cloud, desktop_sha256="b" * 64, desktop_size=1024 ** 3 + 1,
                              desktop_url=desktop["url"])
        self.assertEqual(p.t3_manifest()["version"], "0.1.13")
        with patch.object(p.sys, "argv", ["zhidie", "publish-t3-pair", "--version", "0.1.14", "--sha256", "c" * 64,
                                         "--size", "14", "--url", cloud["url"], "--desktop-sha256", "d" * 64,
                                         "--desktop-size", "15", "--desktop-url", desktop["url"]]), \
                redirect_stdout(io.StringIO()) as output:
            p.main()
        self.assertEqual(json.loads(output.getvalue()), {"t3": p.t3_manifest(), "desktop": p.t3_desktop_manifest()})
        self.assertEqual((p.t3_manifest()["version"], p.t3_desktop_manifest()["version"]), ("0.1.14", "0.1.14"))

    def test_t3_desktop_publish_validation_and_atomic_cli(self):
        valid = {"version": "0.1.13", "sha256": "A" * 64, "size": 1024 ** 3,
                 "url": "https://dl.fancr.top/zhidie/T3-Code-0.1.13-x64.exe"}
        for extra in ({"version": "../x"}, {"version": "1.2"}, {"sha256": "a" * 63}, {"sha256": "z" * 64},
                      {"size": 0}, {"size": True}, {"size": 1.5}, {"size": 1024 ** 3 + 1},
                      {"url": "http://fancr.top/t3.exe"}, {"url": "https://fancr.top.evil/t3.exe"},
                      {"url": "https://user@fancr.top/t3.exe"}, {"url": "https://fancr.top/t3.exe?token=private"}):
            with self.subTest(extra=extra), self.assertRaises(p.PlatformError):
                p.publish_t3_desktop(**{**valid, **extra})
        with patch.object(p.os, "replace", wraps=os.replace) as replace:
            p.publish_t3_desktop(**valid)
            self.assertEqual(replace.call_count, 1)
        self.assertEqual(p.t3_desktop_manifest(), {**valid, "sha256": "a" * 64})
        self.assertIsNone(p.t3_manifest())
        with patch.object(p.sys, "argv", ["zhidie", "publish-t3-desktop", "--version", "0.1.13", "--sha256", "b" * 64,
                                         "--size", "395318896", "--url", valid["url"]]), redirect_stdout(io.StringIO()) as output:
            p.main()
        self.assertEqual(json.loads(output.getvalue()), p.t3_desktop_manifest())
        self.assertEqual(p.t3_desktop_manifest()["size"], 395318896)
        self.assertEqual(list(Path(p.UPDATES).iterdir()), [Path(p.UPDATES) / "t3-desktop.json"])

    def test_t3_desktop_rejects_invalid_published_manifest(self):
        Path(p.UPDATES).mkdir()
        path = Path(p.UPDATES) / "t3-desktop.json"
        valid = {"version": "0.1.13", "sha256": "a" * 64, "size": 12, "url": "https://dl.fancr.top/t3.exe"}
        for value in ("{", "[]", json.dumps({**valid, "size": 1024 ** 3 + 1}),
                      json.dumps({**valid, "url": "https://evil.test/t3.exe"})):
            path.write_text(value, encoding="utf-8")
            self.assertEqual(self.request("/zhidie/t3/desktop", auth="Bearer customer1"),
                             (409, {"error": "T3 Code 桌面版尚未发布"}))

    def test_assignment_reservation_rejects_new_local_cleanup(self):
        token = self.enroll()
        host = {"id": "1001", "token": token, "t3_cleanup_snapshot": True}
        self.ok("/zhidie/heartbeat", host)
        in_handover = threading.Event()
        proceed = threading.Event()
        real = p.lan_hand_over

        def handover(peer, username):
            in_handover.set()
            if not proceed.wait(5):
                raise TimeoutError()
            real(peer, username)

        with patch.object(p, "lan_hand_over", side_effect=handover), ThreadPoolExecutor(max_workers=2) as pool:
            running = pool.submit(self.assign)
            try:
                self.assertTrue(in_handover.wait(5))
                beat = self.ok("/zhidie/heartbeat", host)
                self.assertEqual(self.request("/zhidie/cleanup-local", {**host, "job": "d" * 32,
                    "privacy_lease": beat["privacy_lease"], "epoch": beat["cleanup_epoch"]})[0], 409)
            finally:
                proceed.set()
            running.result(timeout=5)

    def test_managed_connect_checks_customer_and_staff_access_across_expiry(self):
        id_ = "1001"
        host = {"id": id_, "token": self.enroll(), "managed_auth": True, "salt": "test-salt"}
        until = time.time() + 3600
        self.assign(until=until)
        self.ok("/zhidie/heartbeat", host)
        self.ok("/zhidie/rotated", {**host, "hash": "rotated-local-password"})
        code = p.new_code(ref="vm:999")["code"]
        self.assertEqual(self.request("/zhidie/enroll", {**host, "code": code,
                         "name": "changed slot", "hash": "changed slot"})[0], 409)
        grant_route, verify_route = "/zhidie/connect/grant", "/zhidie/connect/verify"
        challenge = "test-challenge"

        def request_proof(password):
            h1 = hashlib.sha256((password + host["salt"]).encode()).digest()
            proof = base64.b64encode(hashlib.sha256(h1 + challenge.encode()).digest()).decode()
            return {**host, "challenge": challenge, "proof": proof}

        self.assertEqual(self.request(grant_route, {"id": id_}, auth="Bearer customer2")[0], 403)
        self.assertEqual(self.request(verify_route, request_proof("local-password"))[0], 403)
        customer = self.ok(grant_route, {"id": id_}, auth="Bearer customer1")["password"]
        self.assertEqual(self.ok(verify_route, request_proof(customer))["role"], "customer")
        user = p.rdapi_username
        self.fake.users["agent1"] = 4
        with (patch.object(p, "staff_roles", return_value={"agent1": "support"}),
              patch.object(p, "rdapi_username", side_effect=lambda token: "agent1" if token == "Bearer staff" else user(token))):
            self.assertEqual(self.request(grant_route, {"id": id_}, auth="Bearer staff")[1]["code"], "consent_required")
            staff = self.ok(grant_route, {"id": id_, "consent": True}, auth="Bearer staff")["password"]
            self.assertEqual(self.ok(verify_route, request_proof(staff))["role"], "staff")
            debug = {"id": id_, "debug_password": "debug-secret"}
            self.ok("/zhidie/support", {**debug, "allow": False}, auth="Bearer customer1")
            self.ok("/zhidie/rotated", {**host, "hash": "debug-rotation"})
            status, error = self.request(grant_route, debug, auth="Bearer staff")
            self.assertEqual((status, error["code"]), (403, "consent_required"))
            for body in ({"id": id_}, {**debug, "debug_password": "wrong-password"}):
                self.assertEqual(self.request(grant_route, {**body, "consent": True}, auth="Bearer staff")[0], 403)
            staff = self.ok(grant_route, {**debug, "consent": True}, auth="Bearer staff")["password"]
            verified = self.ok(verify_route, request_proof(staff))
            self.assertEqual((verified["role"], verified["until"]), ("staff", until))

            with patch.object(p.time, "time", return_value=until + 1):
                for processed in (False, True):
                    if processed:
                        p.expire_leases()
                        self.ok("/zhidie/rotated", {**host, "hash": "expiry-rotation"})
                    self.assertEqual(self.request(verify_route, request_proof(customer))[0], 403)
                    self.assertEqual(self.request(grant_route, {"id": id_}, auth="Bearer customer1")[0], 403)
                    staff = self.ok(grant_route, {"id": id_}, auth="Bearer staff")["password"]
                    verified = self.ok(verify_route, request_proof(staff))
                    self.assertEqual((verified["role"], verified["until"]), ("staff", 0))
                    session = {**host, "session": verified["session"]}
                    self.assertEqual(self.ok("/zhidie/connect/session", session), {"ok": True})
        self.assertEqual(self.ok("/zhidie/connect/known", {"ids": [id_, "2002"]},
                                 auth="Bearer customer1"), {"ids": [id_]})

    def test_round5_disabling_staff_revokes_every_open_session(self):
        username = "zhidie-staff"
        host = {"id": "1001", "token": self.enroll(ref="host:123"),
                "managed_auth": True, "salt": "test-salt"}
        other = {**host, "id": "1002", "token": self.enroll(peer="1002", ref="host:456")}
        check_route = "/zhidie/connect/session"
        with (patch.object(p, "staff_roles", return_value={username: "admin"}),
              patch.object(p, "rdapi_username", return_value=username)):
            sessions = []
            for device in (host, other):
                self.ok("/zhidie/heartbeat", device)
                grant = self.ok("/zhidie/connect/grant", {"id": device["id"]}, auth="Bearer staff")
                h1 = hashlib.sha256((grant["password"] + device["salt"]).encode()).digest()
                proof = base64.b64encode(hashlib.sha256(h1 + b"challenge").digest()).decode()
                request = {**device, "challenge": "challenge", "proof": proof}
                verified = self.ok("/zhidie/connect/verify", request)
                sessions.append(({**device, "session": verified.get("session", "")}, request))
            for session, _ in sessions:
                self.assertEqual(self.ok(check_route, session), {"ok": True})
            self.assertEqual(self.request(check_route, {**sessions[0][0], "session": sessions[1][0]["session"]})[0], 403)
            self.fake.user_status[username] = 2
            self.assertEqual(self.request(check_route, sessions[0][0])[0], 403)
            self.assertEqual(self.request("/zhidie/connect/verify", sessions[0][1])[0], 403)
            self.fake.user_status[username] = 1
            for session, _ in sessions:
                self.assertEqual(self.request(check_route, session)[0], 403)

    def test_support_link_grant_requires_the_current_unique_slot(self):
        peer, ref = "1001", "vm:123"
        host = {"id": peer, "token": self.enroll(ref=ref),
                "managed_auth": True, "salt": "test-salt"}
        until = time.time() + 3600
        self.assign(until=until)
        self.ok("/zhidie/heartbeat", host)
        self.ok("/zhidie/rotated", {**host, "hash": "rotated-local-password"})
        route, verify = "/zhidie/connect/grant", "/zhidie/connect/verify"
        request = {"id": peer, "ref": ref}
        denied = (403, {"error": "连接未获平台授权"})
        self.fake.users["agent1"] = 4

        def verify_request(grant):
            h1 = hashlib.sha256((grant["password"] + host["salt"]).encode()).digest()
            proof = base64.b64encode(hashlib.sha256(h1 + b"challenge").digest()).decode()
            return {**host, "challenge": "challenge", "proof": proof}

        with (patch.object(p, "staff_roles", return_value={"agent1": "support"}),
              patch.object(p, "rdapi_username", return_value="agent1"),
              patch.object(p.time, "time", return_value=until + 1)):
            status, error = self.request(route, {"id": peer, "ref": "vm:456"}, auth="Bearer staff")
            self.assertEqual((status, error.get("code")), (409, "device_ref_mismatch"))
            grant = self.ok(route, request, auth="Bearer staff")
            self.assertEqual(grant.get("ref"), ref)
            old_proof = verify_request(grant)
            self.enroll(peer="1002", ref=ref)
            self.assertEqual(self.request(route, request, auth="Bearer staff")[0], 409)
            self.assertEqual(self.request(verify, old_proof), denied)
            self.ok("/zhidie/admin/device/revoke", {"id": "1002", "ref": ref})
            self.assertEqual(self.request(verify, old_proof), denied)
            fresh_proof = verify_request(self.ok(route, request, auth="Bearer staff"))
            verified = self.ok(verify, fresh_proof)
            self.assertEqual((verified["role"], verified["until"]), ("staff", 0))
            self.assertEqual(self.request(verify, fresh_proof), denied)

    def test_slot_grant_is_invalidated_by_unbinding_rebinding_or_lease_change(self):
        peer, ref = "1001", "vm:123"
        host = {"id": peer, "token": self.enroll(ref=ref), "managed_auth": True, "salt": "test-salt"}
        self.assign()
        self.ok("/zhidie/heartbeat", host)
        self.ok("/zhidie/rotated", {**host, "hash": "rotated-local-password"})
        lease = p.get_device(peer)["privacy_lease"]
        denied = (403, {"error": "连接未获平台授权"})
        for changed_ref, changed_lease in (("", lease), ("vm:456", lease), (ref, "new-generation")):
            with self.subTest(ref=changed_ref, lease_changed=changed_lease != lease):
                grant = self.ok("/zhidie/connect/grant", {"id": peer, "ref": ref}, auth="Bearer customer1")
                h1 = hashlib.sha256((grant["password"] + host["salt"]).encode()).digest()
                proof = base64.b64encode(hashlib.sha256(h1 + b"challenge").digest()).decode()
                request = {**host, "challenge": "challenge", "proof": proof}
                with closing(p.db()) as con, con:
                    con.execute("UPDATE devices SET ref=?, privacy_lease=? WHERE id=?", (changed_ref, changed_lease, peer))
                result = self.request("/zhidie/connect/verify", request)
                with closing(p.db()) as con, con:
                    con.execute("UPDATE devices SET ref=?, privacy_lease=? WHERE id=?", (ref, lease, peer))
                self.assertEqual(result, denied)
                self.assertEqual(self.request("/zhidie/connect/verify", request), denied)

    def test_vm_grant_retry_requires_the_original_scope_and_keeps_the_deadline(self):
        peer, ref = "1001", "vm:123"
        host = {"id": peer, "token": self.enroll(ref=ref), "managed_auth": True, "salt": "test-salt"}
        self.assign()
        self.ok("/zhidie/heartbeat", host)
        self.ok("/zhidie/rotated", {**host, "hash": "rotated-local-password"})
        issue, verify = "/zhidie/connect/grant", "/zhidie/connect/verify"
        self.fake.users.update(agent1=4, agent2=5)

        def proof(grant, challenge):
            h1 = hashlib.sha256((grant["password"] + host["salt"]).encode()).digest()
            return {**host, "challenge": challenge,
                    "proof": base64.b64encode(hashlib.sha256(h1 + challenge.encode()).digest()).decode()}

        now = time.time()
        with (patch.object(p, "staff_roles", return_value={"agent1": "support", "agent2": "support"}),
              patch.object(p, "rdapi_username", side_effect=["agent1", "agent2", "agent1", "agent1", "agent1"]),
              patch.object(p.time, "time", return_value=now) as clock):
            req = {"id": peer, "ref": ref}
            initial = self.ok(issue, {**req, "consent": True}, auth="Bearer staff")
            self.assertIs(initial["retry_vm_grant"], True)
            self.assertEqual(self.ok(verify, proof(initial, "open"))["role"], "staff")
            self.assertEqual(self.request(verify, proof(initial, "reconnect"))[0], 403)
            retry = {**req, "retry_password": initial["password"]}
            self.assertEqual(self.request(issue, retry, auth="Bearer other-staff")[0], 403)
            clock.return_value = now + 40
            renewed = self.ok(issue, retry, auth="Bearer staff")
            self.assertNotEqual(renewed["password"], initial["password"])
            self.assertEqual(self.ok(verify, proof(renewed, "reconnect"))["role"], "staff")
            self.assertEqual(self.request(verify, proof(renewed, "after-reconnect"))[0], 403)
            outstanding = self.ok(issue, retry, auth="Bearer staff")
            clock.return_value = now + 91
            self.assertEqual(self.request(verify, proof(outstanding, "after-deadline"))[0], 403)
            self.assertEqual(self.request(issue, retry, auth="Bearer staff")[0], 403)

    def test_device_status_reports_the_lease_start_across_renewal_and_expiry(self):
        self.enroll()
        state = "/zhidie/admin/device/state"
        status = "/zhidie/admin/device/status?id=1001&ref=vm%3A123"
        self.assertIsNone(self.ok(status, method="GET")["device"]["lease_started_at"])
        before = time.time()
        self.assign(until=before + 3600)
        started = self.ok(status, method="GET")["device"]["lease_started_at"]
        self.assertGreaterEqual(started, before - 0.01)
        self.assertLessEqual(started, time.time())
        assignment = {"id": "1001", "customer": "kh1", "state": "assigned", "until": before + 7200}
        self.assertEqual(self.ok(state, assignment)["device"]["lease_started_at"], started)
        expired = self.ok(state, {"id": "1001", "customer": "kh1", "state": "expired"})["device"]
        self.assertEqual(expired["lease_started_at"], started)
        reactivated = self.ok(state, assignment)["device"]
        self.assertGreater(reactivated["lease_started_at"], started)
        self.assertEqual(self.request(state, {"id": "1001", "ref": "vm:123", "state": "free",
                                              "lease_generation": expired["lease_generation"]})[0], 409)

    def test_round5_expired_legacy_host_accepts_its_existing_customers_renewal(self):
        token = self.enroll()
        self.assign()
        state = "/zhidie/admin/device/state"
        device = self.ok(state, {"id": "1001", "ref": "vm:123", "state": "expired",
                                 "customer": "kh1"})["device"]
        renewed = {"id": "1001", "ref": "vm:123", "state": "assigned", "customer": "kh1",
                   "until": time.time() + 7200, "lease_generation": device["lease_generation"]}
        self.assertEqual(self.request(state, {**renewed, "customer": "kh2"})[0], 409)
        result = self.ok(state, renewed)["device"]
        self.assertEqual((result["state"], result["lease_until"]), ("assigned", renewed["until"]))
        self.ok("/zhidie/rotated", {"id": "1001", "token": token, "hash": "renewed-legacy"})
        self.assertEqual(self.ok("/zhidie/connect/grant", {"id": "1001", "legacy_customer": True},
                                 auth="Bearer customer1"), {"mode": "legacy"})

    def test_device_status_checks_unique_registration_for_delivery(self):
        self.enroll()
        self.enroll(peer="1002")
        status = "/zhidie/admin/device/status?id=1001&ref=vm%3A123&require_unique_ref=1"
        self.assertEqual(self.request(status, method="GET")[0], 409)
        self.ok("/zhidie/admin/device/revoke", {"id": "1002", "ref": "vm:123"})
        self.assertEqual(self.ok(status, method="GET")["device"]["id"], "1001")

    def test_legacy_connection_only_for_current_customer_of_legacy_vm(self):
        host = {"id": "1001", "token": self.enroll(), "salt": "test-salt"}
        route = "/zhidie/connect/grant"
        request = {"id": host["id"], "legacy_customer": True}
        self.assign()
        self.ok("/zhidie/heartbeat", host)
        self.assertEqual(self.request(route, request, auth="Bearer customer1")[0], 403)
        self.ok("/zhidie/rotated", {**host, "hash": "rotated-local-password"})
        self.assertEqual(self.ok(route, request, auth="Bearer customer1"), {"mode": "legacy"})
        self.assertEqual(self.request(route, request, auth="Bearer customer2")[0], 403)
        self.assertEqual(self.request(route, {"id": host["id"]}, auth="Bearer customer1")[0], 403)
        self.ok("/zhidie/heartbeat", {**host, "managed_auth": True})
        self.assertTrue(self.ok(route, request, auth="Bearer customer1")["password"])
        self.ok("/zhidie/heartbeat", host)
        with patch.object(p.time, "time", return_value=p.get_device(host["id"])["lease_until"] + 1):
            self.assertEqual(self.request(route, request, auth="Bearer customer1")[0], 403)

    def test_new_lease_invalidates_local_scan_without_cleanup_admission(self):
        body = self.t3_device()
        current = self.ok("/zhidie/heartbeat", body)
        old_scan = {**body, "job": "a" * 32, "privacy_lease": current["privacy_lease"],
                    "epoch": current["cleanup_epoch"]}
        self.assign(user="kh2")
        self.assertEqual(self.request("/zhidie/cleanup-local", old_scan)[0], 409)
        for action in ("cleanup-admit", "cleanup-scan", "cleanup-check", "wipe"):
            with self.subTest(action=action):
                self.assertEqual(self.request("/zhidie/admin/device/" + action, {"id": body["id"]})[0], 404)

    def test_uu_handover_waits_for_local_deletion_and_invalidates_the_old_scan(self):
        token = self.enroll()
        p.run_sync_jobs()
        host = {"id": "1001", "token": token}
        beat = self.ok("/zhidie/heartbeat", host)
        permit = {**host, "privacy_lease": beat["privacy_lease"], "epoch": beat["cleanup_epoch"]}
        reservation = {**permit, "job": "a" * 32}
        route = "/zhidie/admin/device/uu-handover"
        handover = {"id": host["id"], "ref": "vm:123"}

        self.ok("/zhidie/cleanup-local", reservation)
        self.assertEqual(self.request(route, handover)[0], 409)
        self.ok("/zhidie/cleanup-local", {**reservation, "finish": True})
        self.ok(route, handover)
        self.assertEqual(self.request("/zhidie/cleanup-local", {**permit, "job": "b" * 32})[0], 409)

    def test_uu_handover_waits_for_zhidie_revocation_receipts(self):
        token = self.enroll()
        host = {"id": "1001", "token": token}
        route = "/zhidie/admin/device/uu-handover"
        handover = {"id": host["id"], "ref": "vm:123"}
        self.assign()
        self.assertEqual(self.request(route, handover)[0], 409)
        self.ok("/zhidie/admin/device/state", {"id": host["id"], "state": "free"})
        self.assertEqual(self.request(route, handover)[0], 409)
        self.ok("/zhidie/rotated", {**host, "hash": "rotated", "privacy_lease": p.get_device(host["id"])["privacy_lease"]})
        self.ok("/zhidie/kicked", host)
        self.assertEqual(self.request(route, handover)[0], 409)
        p.run_sync_jobs()
        old_generation = p.get_device(host["id"])["privacy_lease"]
        self.ok(route, handover)
        stale_assignment = {**handover, "state": "assigned", "customer": "kh1",
                            "until": time.time() + 3600, "lease_generation": old_generation}
        status, result = self.request("/zhidie/admin/device/state", stale_assignment)
        self.assertEqual((status, result["error"]), (409, "租约已变更，请重新对账"))

    def test_assignment_succeeds_during_local_cleanup_then_host_acknowledges(self):
        body = self.t3_device()
        current = self.ok("/zhidie/heartbeat", body)
        reservation = {**body, "job": "a" * 32, "privacy_lease": current["privacy_lease"],
                       "epoch": current["cleanup_epoch"]}
        self.ok("/zhidie/cleanup-local", reservation)
        self.assign(user="kh2")
        beat = self.ok("/zhidie/heartbeat", body)
        self.assertEqual(beat["local_cleanup_job"], reservation["job"])
        rotated = {**body, "hash": "new-customer-hash", "privacy_lease": beat["privacy_lease"]}
        self.ok("/zhidie/rotated", rotated)
        self.assertTrue(self.ok("/zhidie/heartbeat", body)["rotate"])
        self.ok("/zhidie/cleanup-local", {**reservation, "job": "b" * 32, "finish": True})
        self.assertEqual(self.ok("/zhidie/heartbeat", body)["local_cleanup_job"], reservation["job"])
        self.ok("/zhidie/cleanup-local", {**reservation, "finish": True})
        self.ok("/zhidie/rotated", rotated)
        self.assertFalse(self.ok("/zhidie/heartbeat", body)["rotate"])

    def test_t3_owner_extensions_releases_expiry_and_trial_handover(self):
        for peer, operation in (("2001", "extension"), ("2002", "release_same"),
                                ("2003", "release_other"), ("2004", "expiry_same")):
            with self.subTest(operation=operation):
                self.enroll(peer)
                self.assign(peer)
                if operation.startswith("release"):
                    self.ok("/zhidie/admin/device/state", {"id": peer, "state": "free"})
                if operation == "expiry_same":
                    self.ok("/zhidie/admin/device/state", {"id": peer, "state": "expired"})
                self.assertEqual(p.get_device(peer)["t3_owner"], "kh1")
                body = {"id": peer, "token": self.device_tokens[peer]}
                self.assertNotIn("t3", self.ok("/zhidie/heartbeat", body))
                p.do_assign(peer, "kh2" if operation == "release_other" else "kh1", until=time.time() + 7200)
                self.assertNotIn("t3", self.ok("/zhidie/heartbeat", body))
                self.ok("/zhidie/admin/tickets", {"id": peer, "by": "客服"})
        self.enroll("2005")
        self.assign("2005", user="trial-42")
        self.ok("/zhidie/admin/device/state", {"id": "2005", "state": "assigned", "customer": "kh1",
                "until": time.time() + 7200, "handover_from": "trial-42"})
        self.assertEqual(p.get_device("2005")["t3_owner"], "kh1")
        self.assertNotIn("t3", self.ok("/zhidie/heartbeat",
                                      {"id": "2005", "token": self.device_tokens["2005"]}))

    def test_migration_retires_old_admin_jobs_and_keeps_local_reservation(self):
        body = self.t3_device()
        current = self.ok("/zhidie/heartbeat", body)
        reservation = {**body, "job": "a" * 32, "privacy_lease": current["privacy_lease"],
                       "epoch": current["cleanup_epoch"]}
        self.ok("/zhidie/cleanup-local", reservation)
        with closing(p.db()) as con, con:
            con.execute("ALTER TABLE devices ADD COLUMN t3_wipe INTEGER DEFAULT 0")
            con.execute("DROP TRIGGER cleanup_lease_boundary")
            con.execute("""CREATE TRIGGER cleanup_lease_boundary AFTER UPDATE OF privacy_lease ON devices
                           BEGIN UPDATE devices SET t3_wipe=0 WHERE id=NEW.id; END""")
            con.execute("""UPDATE devices SET t3_wipe=1, cleanup=json_set(cleanup,
                           '$.scan.state','queued','$.run.state','queued')""")
        beat = self.ok("/zhidie/heartbeat", body)
        self.assertNotIn("t3", beat)
        self.assertEqual(beat["cleanup_epoch"], reservation["epoch"])
        self.assertEqual(beat["local_cleanup_job"], reservation["job"])
        with closing(p.db()) as con:
            row = con.execute("SELECT t3_wipe,cleanup FROM devices").fetchone()
            self.assertEqual(row["t3_wipe"], 0)
            self.assertEqual(set(json.loads(row["cleanup"])), {"epoch", "local_run"})

    def test_t3_peer_narrowing_is_opt_in_and_excludes_foreign_nodes(self):
        for enabled, peer in (("0", "3001"), ("1", "3002")):
            with self.subTest(enabled=enabled), patch.dict(os.environ, {"ZHIDIE_T3_NARROW": enabled}):
                body = self.t3_device(peer)
                self.fake.nodes = [n for n in self.fake.nodes if n.get("id") == peer]
                self.fake.nodes.extend([
                    {"name": "my-pc", "user": {"name": p.hs_user_name("kh1")},
                     "ipAddresses": ["100.88.0.3", "fd00::1", "100.89.0.1", "100.88.0.999"]},
                    {"name": "other-pc", "user": {"name": p.hs_user_name("kh2")}, "ipAddresses": ["100.88.0.4"]}])
                self.assertEqual(self.t3_start(peer, action="status", peers=["100.88.0.4"])[0], 200)
                job = self.ok("/zhidie/heartbeat", body)["t3"]
                if enabled == "1":
                    self.assertEqual(job["peers"], ["100.88.0.3"])
                else:
                    self.assertNotIn("peers", job)

    def test_t3_bridge_on_points_only_at_the_accounts_own_pc(self):
        body = self.t3_device("3003")
        self.fake.nodes.extend([
            {"name": "my-pc", "user": {"name": p.hs_user_name("kh1")}, "ipAddresses": ["100.88.0.3"]},
            {"name": "other-pc", "user": {"name": p.hs_user_name("kh2")}, "ipAddresses": ["100.88.0.4"]}])
        for extra in ({}, {"bridge_ip": "100.89.0.3", "bridge_port": 3774},
                      {"bridge_ip": "100.88.0.3", "bridge_port": 80},
                      {"bridge_ip": "100.88.0.3", "bridge_port": True},
                      {"bridge_ip": "100.88.0.3", "bridge_port": "3774"}):
            with self.subTest(extra=extra):
                self.assertEqual(self.t3_start("3003", action="bridge-on", **extra)[0], 400)
        for foreign in ("100.88.0.4", "100.88.0.2"):  # another account's PC, the cloud PC itself
            self.assertEqual(self.t3_start("3003", action="bridge-on", bridge_ip=foreign, bridge_port=3774),
                             (409, {"error": "本机不在当前账号的虚拟局域网中"}))
        self.assertEqual(self.t3_start("3003", action="bridge-on", bridge_ip="100.88.0.3", bridge_port=3774)[0], 200)
        job = self.ok("/zhidie/heartbeat", body)["t3"]
        self.assertEqual((job["action"], job["bridge_ip"], job["bridge_port"]), ("bridge-on", "100.88.0.3", 3774))
        self.ok("/zhidie/t3/result", {**body, "job": job["job"], "state": "done"})
        self.assertEqual(self.t3_start("3003", action="bridge-off")[0], 200)
        job = self.ok("/zhidie/heartbeat", body)["t3"]
        self.assertEqual(job["action"], "bridge-off")
        self.assertNotIn("bridge_ip", job)

    def test_t3_ssh_targets_are_validated_and_passed_to_the_host(self):
        body = self.t3_device("3004")
        target = {"ssh_alias": "example-com", "ssh_name": "测试服务器", "ssh_host": "example.com",
                  "ssh_port": 22, "ssh_user": "root"}
        bad = [{}, {"ssh_alias": "-x"}, {"ssh_alias": "Example"}, {"ssh_host": "-oProxyCommand=x"},
               {"ssh_host": "a b"}, {"ssh_host": "a\nb"}, {"ssh_user": "-root"}, {"ssh_user": "a;b"},
               {"ssh_name": "a b"}, {"ssh_name": "$(x)"}, {"ssh_name": "x\ny"}, {"ssh_port": 0}, {"ssh_port": "22"}]
        for change in bad:
            with self.subTest(change=change):
                fields = {} if change == {} else {**target, **change}
                self.assertEqual(self.t3_start("3004", action="ssh-add-target", **fields)[0], 400)
        self.assertEqual(self.t3_start("3004", action="ssh-add-target", **target)[0], 200)
        job = self.ok("/zhidie/heartbeat", body)["t3"]
        self.assertEqual({k: job[k] for k in target}, target)
        self.ok("/zhidie/t3/result", {**body, "job": job["job"], "state": "done"})
        self.assertEqual(self.t3_start("3004", action="ssh-test", ssh_alias="bad alias")[0], 400)
        self.assertEqual(self.t3_start("3004", action="ssh-test", ssh_alias="example-com", ssh_host="x")[0], 200)
        job = self.ok("/zhidie/heartbeat", body)["t3"]
        self.assertEqual((job["action"], job["ssh_alias"]), ("ssh-test", "example-com"))
        self.assertNotIn("ssh_host", job)

    def test_t3_ssh_host_rejects_scope_whitespace_and_controls(self):
        target = {"ssh_alias": "example-com", "ssh_name": "服务器", "ssh_host": "::1",
                  "ssh_port": 22, "ssh_user": "root"}
        for host in ("fe80::1%eth0", "fe80::1%bad\nProxyCommand whoami", "::1 ", " ::1",
                     "::1\t", "::1\r", "::1\0", "example.\x7fcom", "::1\u2003"):
            with self.subTest(host=host), self.assertRaises(p.PlatformError):
                p.t3_ssh_target({**target, "ssh_host": host}, "ssh-add-target")
        for host in ("::1", "2001:db8::1", "10.0.0.5", "srv-1.example.com"):
            with self.subTest(host=host):
                self.assertEqual(p.t3_ssh_target({**target, "ssh_host": host}, "ssh-add-target")["ssh_host"], host)

    def test_t3_orphan_jobs_empty_progress_and_old_rate_buckets(self):
        body = self.t3_device()
        self.t3_start()
        with closing(p.db()) as con, con:
            con.execute("DELETE FROM devices WHERE id='1001'")
        other = self.t3_device("1002")
        self.assertEqual(self.request("/zhidie/heartbeat", other)[0], 200)
        self.assertNotIn("1001", p.T3_JOBS)
        job = self.t3_start("1002")[1]["job"]
        self.ok("/zhidie/heartbeat", other)
        progress = {**other, "job": job, "state": "running", "version": "0.1.13", "ip": "100.88.0.2", "port": 3773}
        self.ok("/zhidie/t3/result", progress)
        self.ok("/zhidie/t3/result", {**progress, "step": "working", "version": "", "ip": ""})
        row = p.get_device("1002")
        self.assertEqual((row["t3_version"], row["t3_ip"], row["t3_state"]), ("0.1.13", "100.88.0.2", "running"))
        p.T3_REQUESTS["stale"] = [time.time() - 61]
        p.T3_REQUESTS["mixed"] = [time.time() - 61, time.time()]
        self.t3_start("1002")
        self.assertNotIn("stale", p.T3_REQUESTS)
        self.assertEqual(len(p.T3_REQUESTS["mixed"]), 1)

    def test_t3_secrets_never_reach_database_or_stderr(self):
        body = self.t3_device()
        pk = base64.b64encode(b"public-key-only-in-memory".ljust(32, b"!")).decode()
        sealed = base64.b64encode(b"sealed-only-in-memory" * 8).decode()
        url, app = "http://100.88.0.2:3773/pair#private-pairing", "t3code://pair?private-app-link"
        with redirect_stderr(io.StringIO()) as logs:
            job = self.t3_start(pk=pk)[1]["job"]
            self.ok("/zhidie/heartbeat", body)
            self.ok("/zhidie/t3/result", {**body, "job": job, "state": "done", "sealed": sealed, "url": url, "app": app})
            self.ok("/zhidie/t3/poll", {"id": "1001", "job": job}, auth="Bearer customer1")
            handler = p.Handler.__new__(p.Handler)
            handler.path = "/zhidie/t3/result?pk=" + pk + "&sealed=" + sealed
            handler.log_message('"%s" %s %s', handler.path, 200, 0)
        with closing(p.db()) as con:
            dump = "\n".join(con.iterdump())
        for value in (pk, sealed, url, app, body["token"]):
            self.assertNotIn(value, dump)
            self.assertNotIn(value, logs.getvalue())
            self.assertNotIn(value.encode(), Path(p.DB).read_bytes())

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
        with closing(p.db()) as con, con:
            for peer in ("6006\n7007", "8008\r", "９００９", "1" * 11, "bad/id"):
                con.execute("INSERT INTO devices (id) VALUES (?)", (peer,))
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
        routes = [("POST", r) for r in ("codes", "device/state", "device/rename", "device/revoke", "device/hostmon", "users", "users/reset", "tickets", "tickets/revoke")]
        routes += [("GET", r) for r in ("devices", "update", "users?username=kh1", "lan", "tickets?id=1001")]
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
                CREATE TABLE connection_grants (device TEXT NOT NULL, lease TEXT NOT NULL, account TEXT NOT NULL,
                role TEXT NOT NULL, h1 TEXT NOT NULL, until REAL NOT NULL, support TEXT NOT NULL, PRIMARY KEY(device, h1));
                INSERT INTO codes VALUES ('legacy-code',2,123456,789);
                INSERT INTO devices VALUES ('42','old','host','uuid','old-hash','token','kh1','2099-01-01',0,0,123,'ip',99);
                INSERT INTO connection_grants VALUES ('42','lease','kh1','customer','proof',123456,'allowed');""")
        with patch.object(p, "DB", str(legacy)):
            for _ in range(2):
                with closing(p.db()) as con:
                    code = dict(con.execute("SELECT * FROM codes").fetchone())
                    device = dict(con.execute("SELECT * FROM devices").fetchone())
                    grant = con.execute("SELECT device, lease FROM connection_grants").fetchone()
                self.assertEqual(tuple(grant), ("42", "lease"))
                self.assertEqual((code["code_hash"], code["uses_left"], code["expires"], code["created"], code["ref"]),
                                 ("legacy-code", 2, 123456, 789, ""))
                self.assertEqual((device["hash"], device["customer"], device["enrolled"]), ("old-hash", "kh1", 99))
                self.assertEqual([device[k] for k in ("ref", "lease_until", "kick", "salt", "support_allow", "debug_h1",
                                                      "metrics", "metrics_at", "build", "os", "hostmon", "hostmon_sha", "hostmon_state")],
                                 ["", 0, 0, "", 1, "", "{}", 0, 0, "windows", "", "", ""])

    def test_previous_platform_can_insert_grants_after_rolling_back(self):
        with closing(p.db()) as con, con:
            con.execute("INSERT INTO connection_grants VALUES ('42','lease','kh1','customer','normal',123456,'allowed')")
            con.execute("ALTER TABLE connection_grants ADD COLUMN ref TEXT NOT NULL DEFAULT ''")
            con.execute("INSERT INTO connection_grants VALUES ('42','lease','kh1','customer','scoped',123456,'allowed','vm:42')")
        with closing(p.db()) as con, con:
            con.execute("INSERT INTO connection_grants VALUES ('42','lease','kh1','customer','rollback',123456,'allowed')")
            self.assertEqual([row["h1"] for row in con.execute("SELECT h1 FROM connection_grants ORDER BY h1")],
                             ["normal", "rollback"])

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

    def client_envelope(self, build=12, *, private=None, indent=None):
        data = {"build": build, "version": "1.2.0", "sha256": "a" * 64, "size": 123,
                "url": "https://dl.fancr.top/zhidie/ZhidieDesk-1.2.0.exe", "notes": "用户选择更新",
                "published": 1796342400}
        payload = json.dumps(data, ensure_ascii=False, indent=indent)
        signature = private.sign(payload.encode()) if private else bytes(64)
        return {"data": payload, "sig": base64.b64encode(signature).decode()}

    def client_publish_key(self):
        private, _, public = self.local_client_key()
        patcher = patch.object(p, "CLIENT_UPDATE_KEY", public)
        patcher.start()
        self.addCleanup(patcher.stop)
        return private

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

    def test_local_host_signer_round_trip_cli_and_atomic_write(self):
        private, key, _ = self.local_client_key()
        original = key.read_bytes()
        installer, out = self.root / "host.exe", self.root / "host-signed.json"
        payload = b"MZ" + bytes(range(256)) * 600
        installer.write_bytes(payload)
        with patch.object(h.sys, "argv", ["sign-host", str(installer), "--build", "12", "--version", "1.5.4", "--key", str(key),
                                           "--out", str(out)]), redirect_stdout(io.StringIO()) as output:
            h.main()
        envelope = json.loads(out.read_bytes())
        private.public_key().verify(base64.b64decode(envelope["sig"], validate=True), envelope["data"].encode("utf-8"))
        expected = {"build": 12, "url": p.HOST_DL_TEMPLATE.format(build=12), "size": len(payload),
                    "sha256": hashlib.sha256(payload).hexdigest()}
        self.assertEqual(json.loads(envelope["data"]), {"kind": "host", "version": "1.5.4", **expected})
        self.assertEqual(p.validate_host_envelope(out.read_bytes(), expected), envelope)
        with self.assertRaises(p.PlatformError):
            p.validate_client_manifest(out.read_bytes())
        self.assertEqual(key.read_bytes(), original)
        self.assertNotIn("PRIVATE KEY", output.getvalue())
        saved = out.read_bytes()
        files = set(self.root.iterdir())
        with patch.object(h.os, "replace", side_effect=OSError("disk full")), self.assertRaises(OSError):
            h.sign_host_update(installer, 12, key=key, out=out, version="1.5.4")
        self.assertEqual(out.read_bytes(), saved)
        self.assertEqual(set(self.root.iterdir()), files)

    def test_local_host_signer_rejects_bad_input_and_wrong_key(self):
        _, key, _ = self.local_client_key()
        installer, out = self.root / "host.exe", self.root / "host-signed.json"
        installer.write_bytes(b"MZ-test")
        out.write_bytes(b"old manifest")
        for extra in ({"build": 0}, {"build": True}, {"url": "https://evil.test/host.exe"},
                      {"out": key}, {"out": installer}):
            with self.subTest(extra=extra), self.assertRaises(ValueError):
                h.sign_host_update(**{"exe": installer, "build": 12, "key": key, "out": out, "version": "1.5.4", **extra})
        with patch.object(h, "pinned_public_key", return_value=base64.b64encode(bytes(32)).decode()), \
                patch.object(h.sys, "argv", ["sign-host", str(installer), "--build", "12", "--version", "1.5.4", "--key", str(key),
                                             "--out", str(out)]), redirect_stderr(io.StringIO()) as errors, \
                self.assertRaises(SystemExit) as refused:
            h.main()
        self.assertEqual(refused.exception.code, 1)
        self.assertNotIn("PRIVATE KEY", errors.getvalue())
        with patch.object(h, "Ed25519PrivateKey", None), self.assertRaisesRegex(ValueError, "cryptography"):
            h.sign_host_update(installer, 12, key=self.root / "never-read.pem", out=out, version="1.5.4")
        installer.write_bytes(b"")
        with self.assertRaisesRegex(ValueError, "不能为空"):
            h.sign_host_update(installer, 12, key=key, out=out, version="1.5.4")
        self.assertEqual(out.read_bytes(), b"old manifest")

    def test_client_channels_publish_route_and_promote_preserve_envelope(self):
        private = self.client_publish_key()
        signed = self.root / "signed.json"
        stable = json.dumps(self.client_envelope(private=private)).encode()
        signed.write_bytes(stable)
        p.publish_client(signed)
        envelope = self.client_envelope(99, private=private, indent=2)
        encoded = json.dumps(envelope, indent=4).encode()
        signed.write_bytes(encoded)
        with patch.object(p.sys, "argv", ["zhidie", "publish-client", str(signed), "--channel", "test"]), \
                redirect_stdout(io.StringIO()):
            p.main()
        for path, expected in (("latest.json", stable), ("test/latest.json", encoded)):
            with patch.object(p, "db", side_effect=AssertionError("anonymous route accessed DB")):
                self.assertEqual(self.ok("/zhidie/client/" + path, method="GET"), expected)
        for path in ("test/latest.json?x=1", "test/../latest.json", "test/host.exe", "stable/latest.json"):
            self.assertEqual(self.request("/zhidie/client/" + path, method="GET")[0], 404)
        self.assertEqual(self.request("/zhidie/client/test/latest.json")[0], 404)
        with patch.object(p.sys, "argv", ["zhidie", "promote-client"]), redirect_stdout(io.StringIO()) as out:
            p.main()
        self.assertEqual(json.loads(out.getvalue()), envelope)
        self.assertEqual(p.client_manifest_path("stable").read_bytes(), encoded)
        self.assertEqual(p.client_manifest_path("test").read_bytes(), encoded)
        p.client_manifest_path("stable").write_bytes(stable)
        with patch.object(p.os, "replace", side_effect=OSError("disk full")), self.assertRaises(p.PlatformError):
            p.promote_client()
        self.assertEqual(p.client_manifest_path("stable").read_bytes(), stable)
        p.client_manifest_path("test").write_bytes(b'{"data":"{}","sig":"bad"}')
        with self.assertRaises(p.PlatformError):
            p.promote_client()
        self.assertEqual(p.client_manifest_path("stable").read_bytes(), stable)

    def test_client_test_channel_rejects_symlinks_and_missing_manifest(self):
        private = self.client_publish_key()
        self.assertEqual(self.request("/zhidie/client/test/latest.json", method="GET")[0], 404)
        with self.assertRaises(p.PlatformError):
            p.promote_client()
        signed = self.root / "signed.json"
        signed.write_text(json.dumps(self.client_envelope(private=private)), encoding="utf-8")
        p.publish_client(signed, "test")
        path = p.client_manifest_path("test")
        for target in (path, path.parent, path.parent.parent):
            with self.subTest(target=target), patch.object(Path, "is_symlink", autospec=True,
                    side_effect=lambda value: value == target):
                self.assertEqual(self.request("/zhidie/client/test/latest.json", method="GET")[0], 404)
                with self.assertRaises(p.PlatformError):
                    p.promote_client()
                with self.assertRaises(p.PlatformError):
                    p.publish_client(signed, "test")

    def test_client_publish_and_promote_reject_invalid_signature_without_replacing_stable(self):
        private = self.client_publish_key()
        stable = p.client_manifest_path("stable")
        stable.parent.mkdir(parents=True)
        encoded = json.dumps(self.client_envelope(private=private)).encode()
        stable.write_bytes(encoded)
        candidate = p.client_manifest_path("test")
        candidate.parent.mkdir()
        candidate.write_text(json.dumps(self.client_envelope(99)), encoding="utf-8")
        for publish in (lambda: p.publish_client(candidate), p.promote_client):
            with self.assertRaisesRegex(p.PlatformError, "验签失败"):
                publish()
            self.assertEqual(stable.read_bytes(), encoded)
        self.assertEqual(self.request("/zhidie/client/download", method="GET", auth="")[0], 302)

    def test_promote_client_requires_newer_build_and_valid_stable(self):
        private = self.client_publish_key()
        signed = self.root / "signed.json"
        envelope = self.client_envelope(private=private)
        signed.write_text(json.dumps(envelope), encoding="utf-8")
        p.publish_client(signed, "test")
        self.assertEqual(p.promote_client(), envelope)
        path = p.client_manifest_path("stable")
        for build in (12, 13):
            envelope = self.client_envelope(build, private=private)
            before = json.dumps(envelope).encode()
            path.write_bytes(before)
            with self.assertRaisesRegex(
                    p.PlatformError, "test 版本不高于 stable，无需晋级") as refused:
                p.promote_client()
            self.assertEqual(refused.exception.status, 409)
            self.assertEqual(path.read_bytes(), before)
        path.write_bytes(b"invalid stable")
        with self.assertRaisesRegex(p.PlatformError, "stable") as refused:
            p.promote_client()
        self.assertEqual(refused.exception.status, 409)
        self.assertEqual(path.read_bytes(), b"invalid stable")

    def test_client_publish_promote_concurrent_and_sequential(self):
        private = self.client_publish_key()
        signed = self.root / "signed.json"
        for build, channel in ((10, "stable"), (11, "test")):
            envelope = self.client_envelope(build, private=private)
            signed.write_text(json.dumps(envelope), encoding="utf-8")
            p.publish_client(signed, channel)
        envelope = self.client_envelope(private=private)
        encoded = json.dumps(envelope).encode()
        signed.write_bytes(encoded)
        script = """
import sys
import zhidie_platform as p
p.UPDATES = sys.argv[1]
p.CLIENT_UPDATE_KEY = sys.argv[2]
replace = p.os.replace
def gated_replace(source, target):
    print("ready", flush=True)
    if sys.stdin.readline().strip() != "continue":
        raise RuntimeError("promotion gate closed")
    return replace(source, target)
p.os.replace = gated_replace
p.promote_client()
"""
        process = p.subprocess.Popen([p.sys.executable, "-u", "-c", script, p.UPDATES, p.CLIENT_UPDATE_KEY],
            cwd=Path(__file__).resolve().parent, stdin=p.subprocess.PIPE,
            stdout=p.subprocess.PIPE, stderr=p.subprocess.PIPE, text=True)
        try:
            with ThreadPoolExecutor(max_workers=2) as pool:
                try:
                    self.assertEqual(pool.submit(process.stdout.readline).result(timeout=5).strip(), "ready")
                    published = pool.submit(p.publish_client, signed)
                    with self.assertRaises(TimeoutError):
                        published.result(timeout=0.2)
                finally:
                    process.stdin.write("continue\n")
                    process.stdin.flush()
                    _, errors = process.communicate(timeout=5)
                self.assertEqual(process.returncode, 0, errors)
                self.assertEqual(published.result(timeout=5), envelope)
        finally:
            if process.poll() is None:
                process.kill()
                process.communicate()
        self.assertEqual(p.client_manifest_path("stable").read_bytes(), encoded)
        with self.assertRaises(p.PlatformError) as refused:
            p.promote_client()
        self.assertEqual(refused.exception.status, 409)
        self.assertEqual(p.client_manifest_path("stable").read_bytes(), encoded)

    def test_device_channel_cli_admin_migration_and_reenroll(self):
        self.enroll()
        self.assertEqual(p.get_device("1001")["channel"], "stable")
        with closing(p.db()) as con:
            column = next(r for r in con.execute("PRAGMA table_info(devices)") if r["name"] == "channel")
        self.assertEqual((column["type"], column["notnull"], column["dflt_value"]), ("TEXT", 1, "'stable'"))
        route, body = "/zhidie/admin/device/channel", {"id": "1001", "channel": "test"}
        for kwargs in ({"ip": "10.66.0.2"}, {"auth": "Bearer invalid"}):
            self.assertEqual(self.request(route, body, **kwargs)[0], 403)
        for channel in (None, "", "TEST", "unknown", [], {}, True):
            self.assertEqual(self.request(route, {**body, "channel": channel})[0], 400)
        self.assertEqual(self.request(route, {**body, "id": "9999"})[0], 404)
        self.assertEqual(self.ok(route, body), {"ok": True})
        self.assertEqual(self.ok("/zhidie/admin/devices", method="GET")["devices"][0]["channel"], "test")
        self.ok("/zhidie/admin/device/revoke", {"id": "1001"})
        self.assertEqual(p.get_device("1001")["channel"], "test")
        self.enroll()
        self.assertEqual(p.get_device("1001")["channel"], "test")
        for channel in ("stable", "test"):
            with patch.object(p.sys, "argv", ["zhidie", "channel", "1001", channel]), redirect_stdout(io.StringIO()):
                p.main()
            self.assertEqual(p.get_device("1001")["channel"], channel)
            self.assertFalse(p.device_view(p.get_device("1001"))["sync"]["pending"])

    def test_host_channel_effective_rules_heartbeat_and_fallback(self):
        for stable, test, expected in ((None, None, "stable"), (None, 10, "test"),
                (10, None, "stable"), (10, 9, "stable"), (10, 10, "test"), (10, 11, "test")):
            manifests = {"stable": {"build": stable} if stable else None,
                         "test": {"build": test} if test else None}
            self.assertEqual(p.effective_host_channel({"channel": "test"}, manifests), expected)
            self.assertEqual(p.effective_host_channel({"channel": "stable"}, manifests), "stable")
        bodies = {peer: {"id": peer, "token": self.enroll(peer), "build": 1} for peer in ("1001", "1002")}
        p.set_device_channel("1002", "test")
        installer, signed = self.root / "host.exe", self.root / "signed.json"
        def publish(build, channel, payload):
            installer.write_bytes(payload)
            envelope = self.host_envelope(payload, build)
            signed.write_text(json.dumps(envelope), encoding="utf-8")
            return p.publish_host(installer, build, signed=signed, channel=channel), envelope
        test, test_signed = publish(11, "test", b"MZ test")
        self.assertNotIn("update", self.ok("/zhidie/heartbeat", bodies["1001"]))
        self.assertEqual(self.ok("/zhidie/heartbeat", bodies["1002"])["update_signed"], test_signed)
        self.assertEqual(self.ok("/zhidie/update/download", bodies["1002"]), b"MZ test")
        stable, stable_signed = publish(12, "stable", b"MZ stable")
        self.assertEqual(self.ok("/zhidie/heartbeat", bodies["1001"])["update_signed"], stable_signed)
        self.ok("/zhidie/heartbeat", {**bodies["1001"], "build": 12})
        fallback = self.ok("/zhidie/heartbeat", bodies["1002"])
        self.assertEqual(fallback["update_signed"], stable_signed)
        self.assertEqual(fallback["update"], {k: stable[k] for k in ("build", "sha256", "size", "url")})
        self.assertEqual(self.ok("/zhidie/update/download", bodies["1002"]), b"MZ stable")
        devices = self.ok("/zhidie/admin/devices", method="GET")["devices"]
        self.assertEqual(next(d["update_build"] for d in devices if d["id"] == "1002"), 12)
        self.assertEqual(p.update_status(channel="test")["devices"], [])

    def test_public_host_download_redirects_to_stable_only(self):
        route = "/zhidie/host/download"
        installer = Path(p.UPDATES) / "host.exe"
        installer.parent.mkdir()
        payload = b"MZ host"
        installer.write_bytes(payload)
        stable = {"build": 10, "file": installer.name, "size": len(payload),
                  "sha256": hashlib.sha256(payload).hexdigest(), "url": "https://dl.fancr.top/ZhidieHost-10.exe"}
        p.save_host_manifest({**stable, "build": 11, "url": "https://dl.fancr.top/ZhidieHost-11.exe"}, "test")
        with patch.object(p, "db", side_effect=AssertionError("anonymous route accessed DB")):
            self.assertEqual(self.request(route, method="GET", auth="")[0], 404)
            p.save_host_manifest(stable)
            headers = {}
            self.assertEqual(self.request(route, method="GET", auth="", response_headers=headers), (302, b""))
            self.assertEqual(headers["Location"], stable["url"])
            self.assertEqual(headers["Cache-Control"], "no-store")

    def test_host_download_and_admin_update_follow_the_arm64_release_once_it_exists(self):
        self.enroll()
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ x64 host")
        x64 = p.publish_host(installer, 10, signed=self.host_envelope_file(installer, 10))
        route, headers = "/zhidie/host/download", {}
        self.assertEqual(self.request(route, method="GET", auth="", response_headers=headers)[0], 302)
        self.assertEqual(headers["Location"], x64["url"])
        self.assertEqual(self.ok("/zhidie/admin/update", method="GET")["build"], 10)
        installer.write_bytes(b"MZ arm64 host")
        arm = p.publish_host(installer, 11, arch="arm64", signed=self.host_envelope_file(installer, 11, arch="arm64"))
        self.assertNotEqual(arm["url"], x64["url"])
        self.assertEqual(self.request(route, method="GET", auth="", response_headers=headers)[0], 302)
        self.assertEqual(headers["Location"], arm["url"])
        status = self.ok("/zhidie/admin/update", method="GET")
        self.assertEqual((status["build"], status["arch"]), (11, "arm64"))

    def test_manual_host_check_and_download_use_stable_without_advancing_rollout(self):
        body = {"id": "1001", "token": self.enroll(), "build": 9}
        self.enroll("1002")
        p.set_device_channel("1001", "test")
        installer, signed = self.root / "host.exe", self.root / "signed.json"
        for channel, build, peer, payload in (("stable", 10, "1002", b"MZ stable"),
                                               ("test", 11, "1001", b"MZ test")):
            installer.write_bytes(payload)
            envelope = self.host_envelope(payload, build)
            data = {**json.loads(envelope["data"]), "version": "1.5.4"}
            envelope["data"] = json.dumps(data)
            signed.write_text(json.dumps(envelope), encoding="utf-8")
            p.publish_host(installer, build, signed=signed, channel=channel, canary=peer)
        stable = p.host_manifest()
        before = p.host_manifest_path("stable").read_bytes()
        row = dict(p.get_device("1001"))
        check, download = "/zhidie/update/check", "/zhidie/update/download"
        self.assertEqual(self.ok(check, body), {"status": "available", "update_signed": stable["signed"]})
        self.assertEqual(self.ok(check, {**body, "build": 10}), {"status": "latest"})
        self.assertEqual(self.request(check, {**body, "build": 0})[0], 400)
        self.assertEqual(self.request(check, {**body, "token": "wrong"})[0], 403)
        self.assertEqual(dict(p.get_device("1001")), row)
        self.assertEqual(p.host_manifest_path("stable").read_bytes(), before)
        self.assertEqual(self.ok(download, {**body, "channel": "stable", "build": 10}), b"MZ stable")
        self.assertEqual(self.request(download, {**body, "channel": "stable", "build": 11})[0], 409)
        self.assertEqual(self.ok(download, body), b"MZ test")
        stable["rollout"]["paused"] = True
        p.save_host_manifest(stable)
        self.assertEqual(self.ok(check, body), {"status": "paused"})
        self.assertEqual(self.request(download, {**body, "channel": "stable", "build": 10})[0], 409)
        self.assertEqual(self.ok("/zhidie/heartbeat", body)["update"]["build"], 11)
        self.ok("/zhidie/admin/device/revoke", {"id": "1001"})
        self.assertEqual(self.request(check, body)[0], 403)

    def test_host_channel_rollouts_are_isolated_and_release_switched_devices(self):
        bodies = {peer: {"id": peer, "token": self.enroll(peer), "build": 1}
                  for peer in ("1001", "1002", "1003", "1004")}
        for peer in ("1003", "1004"):
            p.set_device_channel(peer, "test")
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ channels")
        p.publish_host(installer, 10, batch=1)
        p.publish_host(installer, 11, batch=1, channel="test")
        for channel, wrong in (("stable", "1003"), ("test", "1001")):
            with self.assertRaises(p.PlatformError):
                p.publish_host(installer, 10 if channel == "stable" else 11, canary=wrong, channel=channel)
        self.assertIn("update", self.ok("/zhidie/heartbeat", bodies["1001"]))
        self.assertIn("update", self.ok("/zhidie/heartbeat", bodies["1003"]))
        self.ok("/zhidie/heartbeat", {**bodies["1003"], "build": 11})
        self.assertEqual(self.ok("/zhidie/heartbeat", bodies["1004"])["update"]["build"], 11)
        self.assertNotIn("update", self.ok("/zhidie/heartbeat", bodies["1002"]))
        self.ok("/zhidie/heartbeat", {**bodies["1001"], "build": 10})
        self.assertEqual(self.ok("/zhidie/heartbeat", bodies["1002"])["update"]["build"], 10)
        self.assertEqual(set(p.host_manifest()["rollout"]["devices"]), {"1001", "1002"})
        self.assertEqual(set(p.host_manifest("test")["rollout"]["devices"]), {"1003", "1004"})
        stable_bytes = p.host_manifest_path("stable").read_bytes()
        p.set_device_channel("1004", "stable")
        with patch.object(p.time, "time", return_value=time.time() + 1000):
            test_status = p.update_status(channel="test")
        self.assertFalse(test_status["rollout"]["paused"])
        self.assertEqual([d["id"] for d in test_status["devices"]], ["1003"])
        self.assertEqual(p.host_manifest_path("stable").read_bytes(), stable_bytes)

    def test_heartbeat_rollout_reads_only_related_devices(self):
        bodies = {peer: {"id": peer, "token": self.enroll(peer), "build": 1}
                  for peer in ("1001", "1002", "1003", "1004", "1005")}
        with patch.object(p, "rollout_rows") as reads, patch.object(p, "refresh_channel_rollout") as refresh:
            self.assertNotIn("update", self.ok("/zhidie/heartbeat", bodies["1001"]))
        reads.assert_not_called()
        refresh.assert_not_called()
        p.set_device_channel("1003", "test")
        p.set_device_channel("1004", "test")
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ related")
        p.publish_host(installer, 10, canary="1001", batch=1)
        p.publish_host(installer, 11, channel="test", canary="1003")
        self.ok("/zhidie/heartbeat", bodies["1003"])
        with patch.object(p, "rollout_rows", wraps=p.rollout_rows) as reads:
            self.assertNotIn("update", self.ok("/zhidie/heartbeat", bodies["1002"]))
        reads.assert_called_once_with({"1001", "1002", "1003"})
        self.ok("/zhidie/heartbeat", bodies["1001"])
        self.ok("/zhidie/heartbeat", {**bodies["1001"], "build": 10})
        self.ok("/zhidie/heartbeat", bodies["1002"])
        with patch.object(p, "rollout_rows", wraps=p.rollout_rows) as reads:
            self.assertNotIn("update", self.ok("/zhidie/heartbeat", bodies["1005"]))
        reads.assert_called_once_with({"1001", "1002", "1003", "1005"})
        self.ok("/zhidie/heartbeat", {**bodies["1002"], "build": 10})
        self.assertIn("update", self.ok("/zhidie/heartbeat", bodies["1005"]))
        stop = threading.Event()
        with patch.object(p, "expire_leases"), patch.object(stop, "wait", side_effect=lambda _: stop.set()), \
                patch.object(p, "rollout_rows", wraps=p.rollout_rows) as reads:
            p.expiry_loop(stop)
        self.assertEqual(reads.call_args_list, [unittest.mock.call(), unittest.mock.call()])
        self.assertEqual(p.host_manifest()["rollout"]["phase"], "batches")

    def test_heartbeat_reselects_paused_canary_and_requires_channel_resume(self):
        bodies = {peer: {"id": peer, "token": self.enroll(peer), "build": 1}
                  for peer in ("1001", "1002", "1003")}
        for peer in ("1001", "1002"):
            p.set_device_channel(peer, "test")
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ reselect")
        p.publish_host(installer, 10, channel="test", canary="1001")
        self.ok("/zhidie/heartbeat", bodies["1001"])
        with patch.object(p.time, "time", return_value=time.time() + 601):
            self.assertTrue(p.update_status(channel="test")["rollout"]["paused"])
        reason = p.host_manifest("test")["rollout"]["reason"]
        p.set_device_channel("1001", "stable")
        with patch.object(p, "rollout_rows", wraps=p.rollout_rows) as reads:
            self.assertNotIn("update", self.ok("/zhidie/heartbeat", bodies["1003"]))
        self.assertEqual(reads.call_args_list,
                         [unittest.mock.call({"1001", "1003"}), unittest.mock.call()])
        with patch.object(p.sys, "argv", ["zhidie", "update-status"]), redirect_stdout(io.StringIO()) as out:
            p.main()
        status = json.loads(out.getvalue())["test"]
        self.assertEqual(status["rollout"]["canary"], "1002")
        self.assertEqual(status["rollout"]["reason"], reason)
        self.assertIn(reason, status["resume_hint"])
        self.assertIn("update-resume --channel test", status["resume_hint"])
        self.assertNotIn("update", self.ok("/zhidie/heartbeat", bodies["1002"]))
        with patch.object(p.sys, "argv", ["zhidie", "update-resume", "--channel", "test"]), \
                redirect_stdout(io.StringIO()):
            p.main()
        self.assertIn("update", self.ok("/zhidie/heartbeat", bodies["1002"]))

    def test_promote_host_reuses_signed_artifact_and_restarts_rollout(self):
        bodies = {peer: {"id": peer, "token": self.enroll(peer), "build": 1}
                  for peer in ("1001", "1002", "1003")}
        p.set_device_channel("1003", "test")
        installer, signed = self.root / "host.exe", self.root / "signed.json"
        payload = b"MZ promote"
        installer.write_bytes(payload)
        p.publish_host(installer, 10)
        envelope = self.host_envelope(payload, 11)
        signed.write_text(json.dumps(envelope, indent=2), encoding="utf-8")
        with patch.object(p.sys, "argv", ["zhidie", "publish-host", str(installer), "--build", "11", "--version", "1.5.4",
                "--channel", "test", "--signed", str(signed)]), redirect_stdout(io.StringIO()):
            p.main()
        self.ok("/zhidie/heartbeat", bodies["1003"])
        self.ok("/zhidie/heartbeat", {**bodies["1003"], "build": 11})
        test = p.host_manifest("test")
        test_bytes = p.host_manifest_path("test").read_bytes()
        with patch.object(p, "upload_host") as upload, patch.object(p, "check_host_url") as probe, \
                patch.object(p.sys, "argv", ["zhidie", "promote-host", "--canary", "1002", "--batch", "1"]), \
                redirect_stdout(io.StringIO()) as out:
            p.main()
        upload.assert_not_called()
        probe.assert_not_called()
        stable = json.loads(out.getvalue())
        for field in ("build", "file", "sha256", "size", "url", "notes", "signed"):
            self.assertEqual(stable[field], test[field])
        self.assertEqual(stable["rollout"], {"phase": "canary", "canary": "1002", "batch": 1,
                         "paused": False, "reason": "", "devices": {}})
        self.assertEqual(p.host_manifest_path("test").read_bytes(), test_bytes)
        self.assertNotIn("update", self.ok("/zhidie/heartbeat", bodies["1001"]))
        self.assertEqual(self.ok("/zhidie/heartbeat", bodies["1002"])["update_signed"], envelope)
        self.assertEqual(self.ok("/zhidie/update/download", bodies["1002"]), payload)
        p.publish_host(installer, 10)
        before = p.host_manifest_path("stable").read_bytes()
        with patch.object(p.os, "replace", side_effect=OSError("disk full")), self.assertRaises(p.PlatformError):
            p.promote_host()
        self.assertEqual(p.host_manifest_path("stable").read_bytes(), before)
        (Path(p.UPDATES) / test["file"]).write_bytes(b"X" * len(payload))
        with self.assertRaises(p.PlatformError):
            p.promote_host()
        self.assertEqual(p.host_manifest_path("stable").read_bytes(), before)

    def test_promote_host_requires_newer_build(self):
        for peer in ("1001", "1002"):
            self.enroll(peer)
        p.set_device_channel("1002", "test")
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ promote")
        p.publish_host(installer, 10, channel="test", signed=self.host_envelope_file(installer, 10))
        self.assertEqual(p.promote_host()["build"], 10)
        path = p.host_manifest_path("stable")
        for build in (10, 11):
            p.publish_host(installer, build)
            before = path.read_bytes()
            with self.assertRaisesRegex(
                    p.PlatformError, "test 版本不高于 stable，无需晋级") as refused:
                p.promote_host()
            self.assertEqual(refused.exception.status, 409)
            self.assertEqual(path.read_bytes(), before)

    def test_update_status_displays_both_channels_and_resume_is_scoped(self):
        self.enroll("1001")
        self.enroll("1002")
        p.set_device_channel("1002", "test")
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ status")
        p.publish_host(installer, 10)
        p.publish_host(installer, 11, channel="test")
        for channel in ("stable", "test"):
            manifest = p.host_manifest(channel)
            manifest["rollout"].update(paused=True, reason="paused for test")
            p.save_host_manifest(manifest, channel)
        with patch.object(p.sys, "argv", ["zhidie", "update-status"]), redirect_stdout(io.StringIO()) as out:
            p.main()
        status = json.loads(out.getvalue())
        self.assertEqual(set(status), {"stable", "test"})
        self.assertEqual([status[c]["build"] for c in ("stable", "test")], [10, 11])
        self.assertEqual([[d["id"] for d in status[c]["devices"]] for c in ("stable", "test")], [["1001"], ["1002"]])
        with patch.object(p.sys, "argv", ["zhidie", "update-resume", "--channel", "test"]), redirect_stdout(io.StringIO()):
            p.main()
        self.assertFalse(p.host_manifest("test")["rollout"]["paused"])
        self.assertTrue(p.host_manifest()["rollout"]["paused"])

    def test_publish_client_validation_cli_and_atomic_manifest(self):
        private = self.client_publish_key()
        signed = self.root / "signed.json"
        envelope = self.client_envelope(private=private)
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

    def test_public_stable_download_redirect_rejects_disallowed_destinations(self):
        path = p.client_manifest_path("stable")
        path.parent.mkdir(parents=True)
        route = "/zhidie/client/download"
        private, _, public = self.local_client_key()
        self.assertEqual(self.request(route, method="GET", auth="")[0], 404)
        for url in ("https://dl.fancr.top/zhidie/ZhidieDesk-1.exe",
                    "https://relay-sg.fancr.top/zhidie/dl/ZhidieDesk-2.exe",
                    "https://fancr.top.evil.example/ZhidieDesk.exe"):
            envelope = self.client_envelope()
            payload = json.loads(envelope["data"])
            payload["url"] = url
            envelope["data"] = json.dumps(payload)
            envelope["sig"] = base64.b64encode(private.sign(envelope["data"].encode())).decode()
            path.write_text(json.dumps(envelope), encoding="utf-8")
            headers = {}
            with (patch.object(p, "db", side_effect=AssertionError("anonymous route accessed DB")),
                  patch.object(p, "CLIENT_UPDATE_KEY", public)):
                code, _ = self.request(route, method="GET", auth="", response_headers=headers)
            if p.client_url(url):
                self.assertEqual((code, headers["Location"], headers["Cache-Control"]), (302, url, "no-store"))
            else:
                self.assertEqual(code, 404)
                self.assertNotIn("Location", headers)
        payload["url"] = "https://dl.fancr.top/zhidie/tampered.exe"
        path.write_text(json.dumps({**envelope, "data": json.dumps(payload)}), encoding="utf-8")
        with patch.object(p, "CLIENT_UPDATE_KEY", public):
            self.assertEqual(self.request(route, method="GET", auth="")[0], 404)
        self.assertEqual(self.request(route, auth="")[0], 404)

    def host_envelope(self, payload, build=10, *, arch="x64"):
        data = {"kind": "host", "build": build, "version": "1.5.4", "url": p.HOST_DL_TEMPLATE.format(build=build),
                "size": len(payload), "sha256": hashlib.sha256(payload).hexdigest()}
        if arch == "arm64":
            data.update(arch=arch, url=p.HOST_ARM64_DL_TEMPLATE.format(build=build))
        return {"data": json.dumps(data, indent=2), "sig": base64.b64encode(bytes(64)).decode()}

    def host_envelope_file(self, installer, build, url=None, *, arch="x64"):
        path = self.root / "fixture-host-envelope.json"
        envelope = self.host_envelope(installer.read_bytes(), build, arch=arch)
        if url:
            envelope["data"] = json.dumps({**json.loads(envelope["data"]), "url": url})
        path.write_text(json.dumps(envelope), encoding="utf-8")
        return path

    def test_arch_ac1_legacy_heartbeat_targets_arm64_with_x64_fallback(self):
        body = {"id": "1001", "token": self.enroll(), "build": 9}
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ legacy")
        signed = self.host_envelope_file(installer, 10)
        manifest = p.publish_host(installer, 10, signed=signed)
        before, now = dict(p.get_device("1001")), time.time()
        with patch.object(p.time, "time", return_value=now), patch.object(p, "lan_for_device", return_value=None):
            reply = self.ok("/zhidie/heartbeat", body)
        self.assertEqual(reply, {"rotate": False, "revoked": False, "lease_left": 0, "kick": False,
            "next": 60, "otp": [], "privacy_lease": before["privacy_lease"],
            "cleanup_epoch": before["privacy_lease"], "t3_connect_retire": False, "privacy_sessions_dropped": 0,
            "support": {"allow": True, "debug_h1": ""}, "hosts": {"rd.fancr.top": "192.0.2.1"}, "lan": None,
            "update": {k: manifest[k] for k in ("build", "sha256", "size", "url")}, "update_signed": manifest["signed"]})
        self.assertEqual(dict(p.get_device("1001")), {**before, "build": 9, "last_seen": now, "last_ip": "127.0.0.1"})
        manifest["rollout"]["devices"] = {"1001": {"state": "offered", "offered_at": now}}
        self.assertEqual(p.host_manifest(), manifest)
        self.assertEqual((before["arch"], before["machine"]), ("x64", ""))
        with closing(p.db()) as con:
            defaults = {r["name"]: r["dflt_value"] for r in con.execute("PRAGMA table_info(devices)")}
        self.assertEqual((defaults["arch"], defaults["machine"]), ("'x64'", "''"))
        for value in (None, "ARM64", "aarch64", True, [], {}):
            with self.subTest(value=value):
                self.ok("/zhidie/heartbeat", {**body, "arch": value, "machine": value})
                row = p.get_device("1001")
                self.assertEqual((row["arch"], row["machine"]), ("x64", ""))
        self.assertEqual(self.ok("/zhidie/update/check", body), {"status": "available", "update_signed": manifest["signed"]})
        self.assertEqual(self.ok("/zhidie/update/download", body), b"MZ legacy")
        installer.write_bytes(b"MZ legacy ARM64")
        arm = p.publish_host(installer, 10, arch="arm64", signed=self.host_envelope_file(installer, 10, arch="arm64"))
        self.assertEqual(self.ok("/zhidie/heartbeat", body)["update_signed"], arm["signed"])

    def test_arch_ac2_equal_build_crossgrade_and_device_target(self):
        body = {"id": "1001", "token": self.enroll(), "build": 10, "arch": "x64", "machine": "arm64"}
        self.ok("/zhidie/heartbeat", body)
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ x64 fallback")
        x64 = p.publish_host(installer, 11, signed=self.host_envelope_file(installer, 11))
        self.assertEqual(self.ok("/zhidie/heartbeat", body)["update_signed"], x64["signed"])
        installer.write_bytes(b"MZ arm64")
        arm = p.publish_host(installer, 10, arch="arm64", signed=self.host_envelope_file(installer, 10, arch="arm64"))
        self.assertEqual(self.ok("/zhidie/heartbeat", body)["update_signed"], arm["signed"])
        self.assertEqual(self.ok("/zhidie/update/check", body), {"status": "available", "update_signed": arm["signed"]})
        self.assertEqual(self.ok("/zhidie/update/download", body), b"MZ arm64")
        device = self.ok("/zhidie/admin/devices", method="GET")["devices"][0]
        self.assertEqual((device["arch"], device["machine"], device["update_build"]), ("x64", "arm64", 10))
        self.assertEqual(p.device_view(p.get_device("1001"))["update_build"], 10)
        lower = {**arm, "build": 9, "url": p.HOST_ARM64_DL_TEMPLATE.format(build=9),
                 "signed": self.host_envelope(installer.read_bytes(), 9, arch="arm64")}
        p.save_host_manifest(lower, arch="arm64")
        self.assertNotIn("update", self.ok("/zhidie/heartbeat", body))
        self.assertEqual(self.ok("/zhidie/update/check", body), {"status": "latest"})
        self.assertEqual(p.device_view(p.get_device("1001"))["update_build"], 0)

    def test_arch_ac3_arm64_never_falls_back_to_x64(self):
        self.enroll("1002")
        body = {"id": "1001", "token": self.enroll(), "build": 9, "arch": "arm64"}
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ x64")
        p.publish_host(installer, 20, canary="1002", signed=self.host_envelope_file(installer, 20))
        for machine in ("arm64", "x64", ""):
            with self.subTest(machine=machine):
                current = {**body, "machine": machine}
                self.assertNotIn("update", self.ok("/zhidie/heartbeat", current))
                self.assertEqual(self.ok("/zhidie/update/check", current), {"status": "latest"})
                self.assertEqual(self.request("/zhidie/update/download", current)[0], 404)
                self.assertEqual(self.request("/zhidie/update/download", {**current, "channel": "stable", "build": 20})[0], 404)
                self.assertEqual(p.device_view(p.get_device("1001"))["update_build"], 0)
        installer.write_bytes(b"MZ native arm64")
        arm = p.publish_host(installer, 10, arch="arm64", signed=self.host_envelope_file(installer, 10, arch="arm64"))
        self.assertEqual(self.ok("/zhidie/heartbeat", body)["update_signed"], arm["signed"])
        self.assertEqual(self.ok("/zhidie/update/download", {**body, "channel": "stable", "build": 10}), b"MZ native arm64")
        arm["signed"] = self.host_envelope(installer.read_bytes(), 10)
        p.save_host_manifest(arm, arch="arm64")
        with redirect_stderr(io.StringIO()):
            self.assertNotIn("update", self.ok("/zhidie/heartbeat", body))
            self.assertEqual(self.ok("/zhidie/update/check", body), {"status": "latest"})
            self.assertEqual(self.request("/zhidie/update/download", body)[0], 404)

    def test_arch_ac4_only_explicit_x64_machines_keep_x64(self):
        arm = {"id": "1001", "token": self.enroll(), "build": 1, "arch": "arm64", "machine": "arm64"}
        self.ok("/zhidie/heartbeat", arm)
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ arm64")
        native = p.publish_host(installer, 10, arch="arm64", signed=self.host_envelope_file(installer, 10, arch="arm64"))
        bodies = []
        for peer, fields in (("1002", {"arch": "x64", "machine": "x64"}), ("1003", {"arch": "x64", "machine": ""}),
                             ("1004", {})):
            body = {"id": peer, "token": self.enroll(peer), "build": 1, **fields}
            bodies.append(body)
            self.assertNotIn("update", self.ok("/zhidie/heartbeat", body))
            if fields.get("machine") == "x64":
                self.assertEqual(self.request("/zhidie/update/download", body)[0], 404)
            else:
                self.assertEqual(self.ok("/zhidie/update/download", body), b"MZ arm64")
        installer.write_bytes(b"MZ x64")
        x64 = p.publish_host(installer, 11, signed=self.host_envelope_file(installer, 11))
        for body in bodies:
            manifest = x64 if body.get("machine") == "x64" else native
            self.assertEqual(self.ok("/zhidie/update/check", {**body, "arch": "arm64", "machine": "arm64"}),
                             {"status": "available", "update_signed": manifest["signed"]})
            self.assertEqual(self.ok("/zhidie/update/download", body), b"MZ x64" if manifest is x64 else b"MZ arm64")
            reply = self.ok("/zhidie/heartbeat", body)
            if "update_signed" in reply:
                self.assertEqual(reply["update_signed"], manifest["signed"])

    def test_arch_ac5_rollout_completion_stall_and_resume_are_isolated(self):
        bodies = {peer: {"id": peer, "token": self.enroll(peer), "build": 10, "arch": "x64",
                         "machine": "arm64" if peer in ("1003", "1004") else "x64"}
                  for peer in ("1001", "1002", "1003", "1004")}
        now = time.time()
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ rollout")
        with patch.object(p.time, "time", return_value=now):
            for body in bodies.values():
                self.ok("/zhidie/heartbeat", body)
            p.publish_host(installer, 11, canary="1001", batch=1, signed=self.host_envelope_file(installer, 11))
            p.publish_host(installer, 10, canary="1003", batch=1, arch="arm64",
                           signed=self.host_envelope_file(installer, 10, arch="arm64"))
            for peer in ("1001", "1003"):
                self.assertIn("update", self.ok("/zhidie/heartbeat", bodies[peer]))
            for peer in ("1002", "1004"):
                self.assertNotIn("update", self.ok("/zhidie/heartbeat", bodies[peer]))
            status = p.update_status(arch="arm64")
            self.assertEqual(status["rollout"]["phase"], "canary")
            self.assertEqual(status["rollout"]["devices"]["1003"]["state"], "offered")
            x64_bytes = p.host_manifest_path("stable").read_bytes()
            self.ok("/zhidie/heartbeat", {**bodies["1003"], "arch": "arm64"})
            self.assertEqual(p.host_manifest_path("stable").read_bytes(), x64_bytes)
            self.assertEqual(p.update_status(arch="arm64")["rollout"]["phase"], "batches")
            self.assertIn("update", self.ok("/zhidie/heartbeat", bodies["1004"]))
            self.assertEqual(p.update_status()["rollout"]["phase"], "canary")
            self.ok("/zhidie/heartbeat", {**bodies["1001"], "build": 11})
            self.assertIn("update", self.ok("/zhidie/heartbeat", bodies["1002"]))
        with patch.object(p.time, "time", return_value=now + 601):
            stop = threading.Event()
            with patch.object(p, "expire_leases"), patch.object(stop, "wait", side_effect=lambda _: stop.set()):
                p.expiry_loop(stop)
            for arch, peers in (("x64", {"1001", "1002"}), ("arm64", {"1003", "1004"})):
                status = p.update_status(arch=arch)
                self.assertTrue(status["rollout"]["paused"])
                self.assertEqual({d["id"] for d in status["devices"]}, peers)
            x64_bytes = p.host_manifest_path("stable").read_bytes()
            with patch.object(p.sys, "argv", ["zhidie", "update-resume", "--arch", "arm64"]), redirect_stdout(io.StringIO()):
                p.main()
            self.assertEqual(p.host_manifest_path("stable").read_bytes(), x64_bytes)
            self.assertFalse(p.update_status(arch="arm64")["rollout"]["paused"])
            self.assertTrue(p.update_status()["rollout"]["paused"])
            self.ok("/zhidie/heartbeat", {**bodies["1004"], "arch": "arm64"})
            self.assertEqual(p.update_status(arch="arm64")["rollout"]["devices"]["1004"]["state"], "done")
            test_body = {"id": "1005", "token": self.enroll("1005"), "build": 10, "arch": "x64", "machine": "arm64"}
            self.ok("/zhidie/heartbeat", test_body)
            p.set_device_channel("1005", "test")
            p.publish_host(installer, 12, arch="arm64", channel="test", canary="1005",
                           signed=self.host_envelope_file(installer, 12, arch="arm64"))
            self.assertIn("update", self.ok("/zhidie/heartbeat", test_body))
            stable_bytes = p.host_manifest_path("stable", "arm64").read_bytes()
        with patch.object(p.time, "time", return_value=now + 1202):
            status = p.update_status(channel="test", arch="arm64")
            self.assertTrue(status["rollout"]["paused"])
            self.assertIn("update-resume --channel test --arch arm64", status["resume_hint"])
            with patch.object(p.sys, "argv", ["zhidie", "update-resume", "--channel", "test", "--arch", "arm64"]), \
                    redirect_stdout(io.StringIO()):
                p.main()
            self.assertFalse(p.update_status(channel="test", arch="arm64")["rollout"]["paused"])
            self.assertEqual(p.host_manifest_path("stable", "arm64").read_bytes(), stable_bytes)
            self.assertEqual(p.host_manifest_path("stable").read_bytes(), x64_bytes)

    def test_arch_ac6_host_cli_files_promotion_and_envelope_validation(self):
        self.enroll("1002")
        body = {"id": "1001", "token": self.enroll(), "build": 1, "arch": "arm64", "machine": ""}
        self.ok("/zhidie/heartbeat", body)
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ host arch")
        p.publish_host(installer, 100, canary="1002", signed=self.host_envelope_file(installer, 100))
        x64_bytes = p.host_manifest_path("stable").read_bytes()
        signed = self.host_envelope_file(installer, 10, arch="arm64")
        p.set_device_channel("1001", "test")
        with patch.object(p.sys, "argv", ["zhidie", "publish-host", str(installer), "--build", "10", "--version", "1.5.4",
                                          "--signed", str(signed), "--channel", "test", "--arch", "arm64"]), redirect_stdout(io.StringIO()):
            p.main()
        self.assertIn("ZhidieHost-10-arm64.exe", self.remote_sizes)
        test_path = Path(p.UPDATES) / "host-test-arm64.json"
        arm_bytes = test_path.read_bytes()
        p.set_device_channel("1001", "stable")
        with patch.object(p.sys, "argv", ["zhidie", "promote-host", "--arch", "arm64"]), redirect_stdout(io.StringIO()):
            p.main()
        self.assertEqual(test_path.read_bytes(), arm_bytes)
        self.assertEqual(p.host_manifest_path("stable").read_bytes(), x64_bytes)
        arm = p.host_manifest(arch="arm64")
        self.assertEqual(p.host_manifest_path("stable", "arm64").name, "host-arm64.json")
        self.assertEqual(arm["file"], f"host-10-arm64-{arm['sha256']}.exe")
        self.assertEqual(arm["url"], "https://relay-sg.fancr.top/zhidie/dl/ZhidieHost-10-arm64.exe")
        for arch in ("x64", "arm64"):
            manifest = p.host_manifest(arch=arch)
            envelope = manifest["signed"]
            self.assertEqual(p.validate_host_envelope(json.dumps(envelope).encode(), manifest, arch=arch), envelope)
            data = json.loads(envelope["data"])
            for value in (None, "x64", "arm64"):
                bad = {**data, "arch": value}
                if arch == "arm64" and value == "arm64":
                    del bad["arch"]
                encoded = json.dumps({**envelope, "data": json.dumps(bad)}).encode()
                with self.subTest(arch=arch, value=value), self.assertRaises(p.PlatformError):
                    p.validate_host_envelope(encoded, manifest, arch=arch)
                signed.write_bytes(encoded)
                before = p.host_manifest_path("stable", arch).read_bytes()
                with patch.object(p, "upload_host", side_effect=AssertionError("mismatched architecture uploaded")), \
                        self.assertRaises(p.PlatformError):
                    p.publish_host(installer, manifest["build"], signed=signed, arch=arch)
                self.assertEqual(p.host_manifest_path("stable", arch).read_bytes(), before)
        for arch in ("x64", "arm64"):
            with patch.object(p.sys, "argv", ["zhidie", "update-status", "--arch", arch]), redirect_stdout(io.StringIO()) as out:
                p.main()
            status = json.loads(out.getvalue())
            if arch == "arm64":
                self.assertEqual(status["stable"]["arch"], "arm64")
            else:
                self.assertEqual(status["build"], 100)

    def test_arm64_republish_same_build_preserves_other_channel_installer(self):
        body = {"id": "1001", "token": self.enroll(), "build": 9, "arch": "x64", "machine": "arm64"}
        self.ok("/zhidie/heartbeat", body)
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ stable arm64")
        stable = p.publish_host(installer, 10, arch="arm64", signed=self.host_envelope_file(installer, 10, arch="arm64"))
        stable_bytes = p.host_manifest_path("stable", "arm64").read_bytes()
        p.set_device_channel("1001", "test")
        installer.write_bytes(b"MZ different test arm64")
        with redirect_stderr(io.StringIO()):
            test = p.publish_host(installer, 10, arch="arm64", channel="test", no_upload=True, skip_url_check=True,
                                  signed=self.host_envelope_file(installer, 10, arch="arm64"))
        self.assertNotEqual(stable["file"], test["file"])
        for manifest in (stable, test):
            self.assertEqual(manifest["file"], f"host-10-arm64-{manifest['sha256']}.exe")
        self.assertEqual(p.host_manifest_path("stable", "arm64").read_bytes(), stable_bytes)
        self.assertEqual(p.host_manifest(arch="arm64"), stable)
        self.assertEqual(self.ok("/zhidie/update/download", {**body, "channel": "stable", "build": 10}), b"MZ stable arm64")
        self.assertEqual(self.ok("/zhidie/update/download", body), b"MZ different test arm64")

    def test_device_list_and_heartbeat_reuse_arch_manifests(self):
        bodies = {peer: {"id": peer, "token": self.enroll(peer), "build": 9, "arch": "x64",
                         "machine": "x64" if peer == "1003" else "arm64"}
                  for peer in ("1001", "1002", "1003")}
        for body in bodies.values():
            self.ok("/zhidie/heartbeat", body)
        installer = self.root / "host.exe"
        installer.write_bytes(b"MZ cached manifests")
        arm = p.publish_host(installer, 10, arch="arm64", signed=self.host_envelope_file(installer, 10, arch="arm64"))
        x64 = p.publish_host(installer, 11, canary="1003", signed=self.host_envelope_file(installer, 11))
        with patch.object(p, "host_manifests", wraps=p.host_manifests) as reads:
            devices = self.ok("/zhidie/admin/devices", method="GET")["devices"]
        self.assertEqual({d["id"]: d["update_build"] for d in devices}, {"1001": 10, "1002": 10, "1003": 11})
        self.assertCountEqual(reads.call_args_list, [call("x64"), call("arm64")])
        for peer, manifest in (("1001", arm), ("1003", x64)):
            with patch.object(p, "host_manifests", wraps=p.host_manifests) as reads:
                self.assertEqual(self.ok("/zhidie/heartbeat", bodies[peer])["update_signed"], manifest["signed"])
            self.assertCountEqual(reads.call_args_list, [call("arm64")] if peer == "1001" else [call("x64"), call("arm64")])

    def test_arch_ac7_client_routes_publish_and_promote_use_separate_storage(self):
        private = self.client_publish_key()
        signed = self.root / "signed-client.json"
        old = {}
        for channel, build in (("stable", 99), ("test", 100)):
            signed.write_text(json.dumps(self.client_envelope(build, private=private)), encoding="utf-8")
            p.publish_client(signed, channel)
            old[channel] = p.client_manifest_path(channel).read_bytes()
        self.assertEqual(self.request("/zhidie/client/arm64/latest.json", method="GET")[0], 404)
        encoded = None
        for channel, build in (("stable", 10), ("test", 11)):
            data = json.loads(self.client_envelope(build)["data"])
            data["url"] = "https://dl.fancr.top/zhidie/ZhidieDesk-1.2.0-arm64.exe"
            data = json.dumps(data, ensure_ascii=False, indent=2)
            encoded = json.dumps({"data": data, "sig": base64.b64encode(private.sign(data.encode())).decode()}, indent=2).encode()
            signed.write_bytes(encoded)
            with patch.object(p.sys, "argv", ["zhidie", "publish-client", str(signed), "--channel", channel, "--arch", "arm64"]), \
                    redirect_stdout(io.StringIO()):
                p.main()
        with patch.object(p.sys, "argv", ["zhidie", "promote-client", "--arch", "arm64"]), redirect_stdout(io.StringIO()):
            p.main()
        with patch.object(p, "db", side_effect=AssertionError("anonymous route accessed DB")):
            for channel, prefix in (("stable", "/zhidie/client/"), ("test", "/zhidie/client/test/")):
                self.assertEqual(self.ok(prefix + "arm64/latest.json", method="GET"), encoded)
                self.assertEqual(self.ok(prefix + "latest.json", method="GET"), old[channel])
                self.assertEqual(p.client_manifest_path(channel).read_bytes(), old[channel])
                self.assertEqual(p.client_manifest_path(channel, "arm64").read_bytes(), encoded)
                for suffix in ("?x=1", "/extra"):
                    self.assertEqual(self.request(prefix + "arm64/latest.json" + suffix, method="GET")[0], 404)
        # The installer's name is the only thing that tells the two builds apart: a mixed-up --arch is refused.
        for arch in ("x64", "arm64"):
            data = json.loads(self.client_envelope(200)["data"])
            if arch == "x64":
                data["url"] = "https://dl.fancr.top/zhidie/ZhidieDesk-1.2.0-arm64.exe"
            data = json.dumps(data, ensure_ascii=False, indent=2)
            signed.write_text(json.dumps({"data": data, "sig": base64.b64encode(private.sign(data.encode())).decode()}),
                              encoding="utf-8")
            with self.assertRaises(p.PlatformError) as mismatch:
                p.publish_client(signed, "test", arch=arch)
            self.assertIn("--arch", str(mismatch.exception.args))
        self.assertEqual(p.client_manifest_path("test").read_bytes(), old["test"])
        self.assertEqual(p.client_manifest_path("test", "arm64").read_bytes(), encoded)
        path = p.client_manifest_path("test", "arm64")
        for target in (path, path.parent, path.parent.parent, path.parent.parent.parent):
            with patch.object(Path, "is_symlink", autospec=True, side_effect=lambda value: value == target):
                self.assertEqual(self.request("/zhidie/client/test/arm64/latest.json", method="GET")[0], 404)
                with self.assertRaises(p.PlatformError):
                    p.promote_client(arch="arm64")

    def test_arch_ac8_signer_arm64_and_byte_identical_x64_default(self):
        private, key, _ = self.local_client_key()
        installer, out = self.root / "host.exe", self.root / "signed.json"
        installer.write_bytes(b"MZ signer")
        fields = {"kind": "host", "build": 12, "version": "1.5.4", "url": p.HOST_DL_TEMPLATE.format(build=12),
                  "size": 9, "sha256": hashlib.sha256(installer.read_bytes()).hexdigest()}
        data = json.dumps(fields, ensure_ascii=False, separators=(",", ":"))
        expected = json.dumps({"data": data, "sig": base64.b64encode(private.sign(data.encode())).decode()},
                              ensure_ascii=False, separators=(",", ":")).encode()
        h.sign_host_update(installer, 12, key=key, out=out, version="1.5.4")
        self.assertEqual(out.read_bytes(), expected)
        h.sign_host_update(installer, 12, key=key, out=out, version="1.5.4", arch="x64")
        self.assertEqual(out.read_bytes(), expected)
        with patch.object(h.sys, "argv", ["sign-host", str(installer), "--build", "12", "--version", "1.5.4",
                                          "--key", str(key), "--out", str(out), "--arch", "arm64"]), redirect_stdout(io.StringIO()):
            h.main()
        envelope = json.loads(out.read_bytes())
        self.assertEqual(json.loads(envelope["data"]), {**fields, "arch": "arm64", "url": p.HOST_ARM64_DL_TEMPLATE.format(build=12)})
        private.public_key().verify(base64.b64decode(envelope["sig"]), envelope["data"].encode())

    def test_publish_signed_host_and_legacy_heartbeat_fields(self):
        body = {"id": "1001", "token": self.enroll(), "build": 9}
        installer, signed = self.root / "host.exe", self.root / "host-signed.json"
        payload = b"MZ-test"
        installer.write_bytes(payload)
        envelope = self.host_envelope(payload)
        signed.write_text(json.dumps(envelope), encoding="utf-8")
        with patch.object(p.sys, "argv", ["zhidie", "publish-host", str(installer), "--build", "10", "--version", "1.5.4",
                                          "--signed", str(signed)]), redirect_stdout(io.StringIO()) as output:
            p.main()
        manifest = json.loads(output.getvalue())
        self.assertEqual(manifest["signed"], envelope)
        for _ in range(2):
            reply = self.ok("/zhidie/heartbeat", body)
            self.assertEqual(reply["update_signed"], envelope)
            self.assertEqual(reply["update"], {k: manifest[k] for k in ("build", "url", "size", "sha256")})
        self.assertEqual(p.host_manifest()["signed"], envelope)
        self.assertEqual(self.ok("/zhidie/admin/update", method="GET")["signed"], envelope)
        self.assertNotIn("update_signed", self.ok("/zhidie/heartbeat", {**body, "build": 10}))
        with self.assertRaises(p.PlatformError):
            p.validate_client_manifest(signed.read_bytes())

    def test_publish_host_rejects_bad_or_mismatched_envelopes(self):
        self.enroll()
        installer, signed = self.root / "host.exe", self.root / "host-signed.json"
        payload = b"MZ-test"
        installer.write_bytes(payload)
        saved = p.publish_host(installer, 10)
        envelope = self.host_envelope(payload, 11)
        data = json.loads(envelope["data"])
        invalid = [[], {"data": "{}"}, {**envelope, "data": {}}, {**envelope, "data": "not JSON"},
                   {**envelope, "sig": "bad"}, {**envelope, "sig": base64.b64encode(bytes(63)).decode()},
                   {**envelope, "extra": 1}, {**envelope, "data": "x" * (64 * 1024)}]
        for field, value in (("kind", "client"), ("kind", None), ("build", 10), ("build", True),
                             ("url", "https://fancr.top/other.exe"), ("size", len(payload) + 1),
                             ("size", True), ("sha256", "a" * 64)):
            invalid.append({**envelope, "data": json.dumps({**data, field: value})})
        invalid.append({**envelope, "data": json.dumps({k: v for k, v in data.items() if k != "version"})})
        for bad in invalid:
            with self.subTest(envelope=bad):
                signed.write_text(json.dumps(bad), encoding="utf-8")
                with patch.object(p, "upload_host", side_effect=AssertionError("bad envelope uploaded")), \
                        self.assertRaises(p.PlatformError) as refused:
                    p.publish_host(installer, 11, signed=signed)
                self.assertEqual(refused.exception.status, 400)
                self.assertEqual(p.host_manifest(), saved)
        manifest_path = Path(p.UPDATES) / "host.json"
        manifest_path.write_text(json.dumps({**saved, "signed": envelope}), encoding="utf-8")
        with redirect_stderr(io.StringIO()):
            self.assertIsNone(p.host_manifest())

    def test_publish_host_cli_requires_signed_or_explicit_unsigned(self):
        def args(signed=None, unsigned=False):
            return argparse.Namespace(installer="host.exe", build=11, notes="", url=None, canary=None, batch=5,
                                      no_upload=False, skip_url_check=False, signed=signed, unsigned=unsigned,
                                      channel="test" if unsigned else "stable", version="1.5.4")
        with patch.object(p, "publish_host", side_effect=AssertionError("published")):
            for bad in (args(), args(Path("s.json"), True)):
                with self.subTest(signed=bad.signed, unsigned=bad.unsigned), self.assertRaises(p.PlatformError) as refused:
                    p.cmd_publish_host(bad)
                self.assertEqual(refused.exception.status, 400)
        with patch.object(p, "publish_host", return_value={"build": 11}) as publish, \
                redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()) as err:
            p.cmd_publish_host(args(unsigned=True))
        self.assertIn("未签名", err.getvalue())
        self.assertIsNone(publish.call_args.args[-1])
        with patch.object(p, "publish_host", return_value={"build": 11}) as publish, \
                redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()) as err:
            p.cmd_publish_host(args(Path("s.json")))
        self.assertEqual(err.getvalue(), "")
        self.assertEqual(publish.call_args.args[-1], Path("s.json"))

    def test_publish_manifest_cli_and_update_offers(self):
        token = self.enroll()
        body = {"id": "1001", "token": token}
        self.assertNotIn("update", self.ok("/zhidie/heartbeat", {**body, "build": 0}))
        installer = self.root / "ZhidieHost-install.exe"
        payload = b"MZ" + bytes(range(256)) * 600
        installer.write_bytes(payload)
        manifest = p.publish_host(installer, 10, notes="监控升级")  # Previously deployed legacy manifest.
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
            self.assertNotIn("update_signed", result)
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
        signed = self.host_envelope_file(installer, 10, url)
        with patch.object(p.subprocess, "run") as upload, \
                patch.object(p.sys, "argv", ["zhidie", "publish-host", str(installer), "--build", "10", "--version", "1.5.4",
                    "--url", url, "--canary", "1001", "--batch", "2", "--no-upload", "--signed", str(signed)]), \
                redirect_stderr(io.StringIO()), redirect_stdout(io.StringIO()) as output:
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
        handler.connection = MagicMock()
        handler.send_response = lambda status: None
        handler.headers = Message()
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
        p.run_sync_jobs()
        self.assertEqual(self.book("zhidie-staff")["hash"], "initial-hash")
        token2 = self.enroll(ref="vm:456")
        self.assertNotEqual(token, token2)
        self.assertEqual(p.get_device("1001")["ref"], "vm:456")
        p.run_sync_jobs()
        self.assertEqual(len(self.fake.rows), 1)
        self.assertEqual(self.request("/zhidie/heartbeat", {"id": "1001", "token": token})[0], 403)
        for body in ({"uses": 0}, {"uses": True}, {"hours": -1}, {"hours": float("inf")}):
            self.assertEqual(self.request("/zhidie/admin/codes", body)[0], 400)
        code = p.new_code(uses=2)["code"]
        with closing(p.db()) as con, con:
            con.execute("UPDATE codes SET expires=0 WHERE code_hash=?", (p.h(code),))
        self.assertEqual(self.request("/zhidie/enroll", {"code": code, "id": "2", "name": "x", "hash": "h"})[0], 403)

    def test_enroll_rejects_assigned_takeover_and_allows_current_token_reinstall(self):
        token = self.enroll()
        self.assign()
        code = p.new_code(ref="vm:reinstall")["code"]
        body = {"code": code, "id": "1001", "name": "重装", "hash": "new-hash", "salt": "test-salt"}
        before, books = dict(p.get_device("1001")), copy.deepcopy(self.fake.rows)
        for credential in (None, "wrong-token"):
            with self.subTest(token=credential):
                attempt = body if credential is None else {**body, "token": credential}
                self.assertEqual(self.request("/zhidie/enroll", attempt)[0], 403)
                self.assertEqual(dict(p.get_device("1001")), before)
                self.assertEqual(self.fake.rows, books)
        new_token = self.ok("/zhidie/enroll", {**body, "token": token})["token"]
        after = p.get_device("1001")
        self.assertNotEqual(new_token, token)
        self.assertEqual((after["customer"], after["lease_until"], after["ref"]),
                         ("kh1", before["lease_until"], "vm:reinstall"))
        p.run_sync_jobs()
        self.assertEqual(self.book("kh1")["hash"], "new-hash")
        self.assertEqual(self.request("/zhidie/heartbeat", {"id": "1001", "token": token})[0], 403)
        self.ok("/zhidie/heartbeat", {"id": "1001", "token": new_token})
        self.ok("/zhidie/admin/device/state", {"id": "1001", "state": "expired"})
        body["code"] = p.new_code()["code"]
        self.assertEqual(self.request("/zhidie/enroll", body)[0], 403)

    def test_reinstall_after_staff_revoke_and_replacement(self):
        token = self.enroll()
        self.assign()
        self.ok("/zhidie/admin/device/revoke", {"id": "1001"})
        replacement = self.enroll()
        self.assertNotEqual(replacement, token)
        self.assign()
        self.assertFalse(self.ok("/zhidie/heartbeat", {"id": "1001", "token": replacement})["revoked"])
        self.ok("/zhidie/admin/device/revoke", {"id": "1001"})
        replacement = self.enroll("1002")
        self.assign("1002")
        self.assertEqual(self.ok("/zhidie/admin/users?username=kh1", method="GET")["devices"], ["1002"])
        self.assertGreater(self.ok("/zhidie/heartbeat", {"id": "1002", "token": replacement})["lease_left"], 0)

    def test_enroll_types_and_ids_rejected_before_spending_code(self):
        body = {"code": p.new_code(uses=5)["code"], "id": "1001", "name": "云电脑", "hash": "hash"}
        for key in ("code", "name", "id", "hash", "hostname", "uuid", "salt", "token"):
            for value in (None, 123, {}, []):
                with self.subTest(key=key, value=value):
                    self.assertEqual(self.request("/zhidie/enroll", {**body, key: value})[0], 400)
        for peer in ("1001\n1002", "1001\n", " 1001", "1001\r", "１001", "1" * 11, "short", "a" * 17, "bad/id"):
            self.assertEqual(self.request("/zhidie/enroll", {**body, "id": peer})[0], 400)
        for peer in ("1001", "1234567890", "pc-001", "a" * 16):
            self.ok("/zhidie/enroll", {**body, "id": peer})

    def test_enroll_sync_failure_returns_committed_token_and_ignores_cf_ip(self):
        token = self.enroll()
        self.assign()
        code = p.new_code()["code"]
        with patch.object(p, "sync_address_books", side_effect=RuntimeError("offline")), redirect_stderr(io.StringIO()):
            token = self.ok("/zhidie/enroll", {"code": code, "id": "1001", "name": "重装", "hash": "fresh",
                                             "token": token}, ip="192.0.2.1",
                            headers={"CF-Connecting-IP": "203.0.113.9"})["token"]
        self.assertEqual(p.get_device("1001")["last_ip"], "192.0.2.1")
        self.ok("/zhidie/heartbeat", {"id": "1001", "token": token}, ip="192.0.2.2",
                headers={"CF-Connecting-IP": "203.0.113.10"})
        self.assertEqual(p.get_device("1001")["last_ip"], "192.0.2.2")

    def ticket(self, peer="1001", **fields):
        return self.ok("/zhidie/admin/tickets", {"id": peer, "by": "客服甲", **fields})

    def test_relay_grant_pinned_signing_vector(self):
        key_line = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8="
        expected = ("zg1.eyJwIjoiMTIzNDU2Nzg5IiwiZSI6MTc5NjQwMDAwMCwiaiI6IjAwMTEyMjMzNDQ1NTY2Nzc4ODk5YWFiYmNjZGRlZWZmIn0."
                    "lw5KHEsFQatCQKSCyf5YS4uKsIisnVu8j48pc4dABJU")
        key = base64.b64decode(key_line, validate=True)
        self.assertEqual(key, bytes(range(32)))
        jti = "00112233445566778899aabbccddeeff"
        self.assertEqual(p.sign_relay_grant(key, "123456789", 1796400000, jti), expected)
        Path(p.GRANT_KEY_FILE).write_text(key_line + "\n", encoding="ascii")
        with patch.object(p.secrets, "token_hex", return_value=jti):
            self.assertEqual(p.relay_grant("123456789", 1796399700), (expected, 1796400000))

    def test_bad_grant_keys_redeem_without_grant_and_throttle_safe_warning(self):
        token = self.enroll()
        self.assign()
        path = Path(p.GRANT_KEY_FILE)
        logs, secrets = io.StringIO(), []
        bad_keys = (None, b"not-base64-key-material!", base64.b64encode(b"x" * 31),
                    base64.b64encode(b"x" * 33), base64.b64encode(b"x" * 32).rstrip(b"="))
        read_bytes = Path.read_bytes

        def unreadable_key(source):
            if source == path:
                raise PermissionError("unreadable-key-material")
            return read_bytes(source)

        with redirect_stderr(logs), patch.object(p.time, "monotonic", return_value=1000):
            p.REDEEM_GLOBAL[:] = [300.0, 1000]
            for index, bad in enumerate((*bad_keys, b"unreadable")):
                with self.subTest(key_case=index):
                    if bad is None:
                        path.unlink(missing_ok=True)
                    else:
                        path.write_bytes(bad)
                    ticket = self.ticket()["ticket"]
                    password = p.otp_password(ticket)
                    secrets.extend((ticket, password))
                    self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})
                    with patch.object(Path, "read_bytes", unreadable_key if bad == b"unreadable" else read_bytes):
                        result = self.ok("/zhidie/go/redeem", {"t": ticket})
                    self.assertEqual((result["id"], result["password"], result["grant"], result["grant_expires"]),
                                     ("1001", password, "", 0))
            self.assertEqual(len(logs.getvalue().splitlines()), 1)
        path.unlink()
        with redirect_stderr(logs), patch.object(p.time, "monotonic", return_value=1060):
            self.assertEqual(p.relay_grant("1001", time.time()), ("", 0))
        self.assertEqual(len(logs.getvalue().splitlines()), 2)
        for secret in (*secrets, "not-base64-key-material", "unreadable-key-material", str(path)):
            self.assertNotIn(secret, logs.getvalue())

    def test_tickets_survive_fresh_platform_module_and_handlers(self):
        token = self.enroll()
        self.assign()
        delivered = self.ticket()["ticket"]
        body = {"id": "1001", "token": token}
        before = self.ok("/zhidie/heartbeat", body)["otp"]
        waiting = self.ticket()["ticket"]
        restarted = importlib.util.module_from_spec(SPEC)
        SPEC.loader.exec_module(restarted)
        with patch.multiple(restarted, DB=p.DB, OTP_KEY_FILE=p.OTP_KEY_FILE, GRANT_KEY_FILE=p.GRANT_KEY_FILE,
                            UPDATES=p.UPDATES, ADMIN_TOKEN_FILE=p.ADMIN_TOKEN_FILE, hs=p.hs,
                            cloudpc_hosts=p.cloudpc_hosts), patch.object(p, "Handler", restarted.Handler):
            self.assertEqual(self.request("/zhidie/go/redeem", {"t": waiting}), (202, {"wait": 5}))
            otp = self.ok("/zhidie/heartbeat", body)["otp"]
            self.assertEqual(otp[:1], before)
            self.assertEqual(len(otp), 2)
            self.assertEqual(self.ok("/zhidie/go/redeem", {"t": delivered})["password"], p.otp_password(delivered))
            self.assertEqual(self.ok("/zhidie/go/redeem", {"t": waiting})["password"], p.otp_password(waiting))

    def test_salt_changes_permanently_invalidate_ticket_hashes(self):
        token = self.enroll()
        self.assign()
        for change in ("heartbeat", "reenroll"):
            with self.subTest(change=change):
                body = {"id": "1001", "token": token}
                self.ok("/zhidie/heartbeat", {**body, "salt": "old-salt"})
                ticket = self.ticket()["ticket"]
                self.ok("/zhidie/heartbeat", body)
                if change == "heartbeat":
                    self.ok("/zhidie/heartbeat", {**body, "salt": "new-salt"})
                else:
                    token = self.enroll(token=token)
                    body["token"] = token
                self.assertEqual(self.ok("/zhidie/heartbeat", {**body, "salt": "old-salt"})["otp"], [])
                self.assertEqual(self.request("/zhidie/go/redeem", {"t": ticket}),
                                 (404, {"error": "链接无效或已过期"}))

    def test_trial_placeholder_handover_disconnects_and_invalidates_old_link(self):
        token = self.enroll()
        self.fake.calls.clear()
        self.assign(user="trial-42")
        token = self.enroll(token=token)
        p.run_sync_jobs(peer="1001")
        self.assertNotIn("trial-42", self.fake.users)
        self.assertFalse(any(path == "/admin/user/create" or "trial-42" in path for _, path, _ in self.fake.calls))
        self.assertTrue(all(row["user_id"] == self.fake.users["zhidie-staff"] for row in self.fake.rows))
        ticket = self.ticket()["ticket"]
        body = {"id": "1001", "token": token}
        before = self.ok("/zhidie/heartbeat", body)
        self.assertTrue(before["otp"])
        until = int(time.time() // 60) * 60 + 3600
        self.assertTrue(self.ok("/zhidie/admin/device/state", {"id": "1001", "state": "assigned", "customer": "kh1",
                             "until": until, "handover_from": "trial-42"})["changed"])
        after = self.ok("/zhidie/heartbeat", body)
        self.assertEqual((after["rotate"], after["kick"], after["otp"]), (True, True, []))
        self.assertEqual((p.get_device("1001")["customer"], p.get_device("1001")["lease_until"]), ("kh1", until))
        p.run_sync_jobs()
        self.assertEqual(self.book("kh1")["hash"], "")
        self.ok("/zhidie/rotated", {**body, "hash": "new-order-hash"})
        p.run_sync_jobs()
        self.assertEqual(self.book("kh1")["hash"], "new-order-hash")
        self.assertEqual(self.request("/zhidie/go/redeem", {"t": ticket})[0], 404)
        self.assign(user="kh2")  # Ordinary ownership changes retain rotation/disconnection.
        after = self.ok("/zhidie/heartbeat", body)
        self.assertEqual((after["rotate"], after["kick"]), (True, True))

    def test_trial_handover_mismatch_returns_409_without_changes(self):
        self.enroll()
        for customer, source in (("trial-42", "trial-other"), ("kh1", "kh1"),
                                 ("trial-42", ""), ("trial-42", None), ("trial-42", 123)):
            with self.subTest(customer=customer, handover_from=source):
                self.assign(user=customer)
                before, books = dict(p.get_device("1001")), copy.deepcopy(self.fake.rows)
                self.fake.calls.clear()
                self.assertEqual(self.request("/zhidie/admin/device/state", {"id": "1001", "state": "assigned",
                                 "customer": "kh2", "until": time.time() + 7200, "handover_from": source})[0], 409)
                self.assertEqual(dict(p.get_device("1001")), before)
                self.assertEqual(self.fake.rows, books)
                self.assertEqual(self.fake.calls, [])

    def test_trial_handover_revokes_and_writes_policy_before_the_database(self):
        self.enroll()
        self.assign(user="trial-42")
        tag = p.cloudpc_tag("1001")
        request = {"id": "1001", "state": "assigned", "customer": "kh1", "until": time.time() + 7200,
                   "handover_from": "trial-42"}
        for fail in (True, False):
            with self.subTest(fail=fail):
                self.fake.keys = [{"id": 1, "aclTags": [tag], "used": False, "expiration": "2099-01-01T00:00:00Z"}]
                self.fake.hs_calls.clear()

                def hs(method, path, body=None):
                    if (path == "/preauthkey/expire" or (method == "PUT" and path == "/policy")) and fail is False:
                        self.assertEqual(p.get_device("1001")["customer"], "trial-42")
                    if fail and method == "PUT" and path == "/policy":
                        raise TimeoutError("offline")
                    return self.fake.hs(method, path, body)

                with redirect_stderr(io.StringIO()), patch.object(p, "hs", side_effect=hs):
                    status, _ = self.request("/zhidie/admin/device/state", request)
                self.assertEqual(status, 503 if fail else 200)
                self.assertEqual(p.get_device("1001")["customer"], "trial-42" if fail else "kh1")
                self.assertIn(("POST", "/preauthkey/expire", {"id": 1}), self.fake.hs_calls)
        self.assertNotIn(tag, json.dumps([g for g in json.loads(self.fake.policy)["grants"]
                                          if p.hs_user_name("trial-42") + "@" in g["src"] + g["dst"]]))

    def test_ticket_expiry_limits_validation_and_storage(self):
        self.enroll()
        now = int(time.time() // 60) * 60
        self.assign(until=now + 900)
        with patch.object(p.time, "time", return_value=now):
            issued = [self.ticket(), self.ticket(minutes=1), self.ticket(until=now + 120)]
            self.assertEqual([t["expires"] for t in issued], [now + 600, now + 60, now + 120])
            self.assertEqual(self.request("/zhidie/admin/tickets", {"id": "1001", "by": "甲"})[0], 409)
            self.ok("/zhidie/admin/tickets/revoke", {"id": "1001"})
            self.assertEqual(self.ticket(minutes=60)["expires"], now + 900)
            for minutes in (0, 61, True, 1.5, "10", None):
                self.assertEqual(self.request("/zhidie/admin/tickets", {"id": "1001", "by": "甲", "minutes": minutes})[0], 400)
            for until in (None, -1, True, "123", float("inf"), float("nan")):
                self.assertEqual(self.request("/zhidie/admin/tickets", {"id": "1001", "by": "甲", "until": until})[0], 400)
            for by in ("", "x" * 65, 12):
                self.assertEqual(self.request("/zhidie/admin/tickets", {"id": "1001", "by": by})[0], 400)
            self.assertEqual(self.request("/zhidie/admin/tickets", {"id": "1001", "by": "甲", "until": now}),
                             (409, {"error": "租期已结束，不能生成链接"}))
        # Expired tickets do not occupy the three outstanding slots.
        with patch.object(p.time, "time", return_value=now + 901):
            self.assign(until=now + 1800)
            item = self.ticket(by="x" * 64)
        self.assertRegex(item["ticket"], r"^[A-Za-z0-9_-]{43}$")
        self.assertEqual(len(base64.urlsafe_b64decode(item["ticket"] + "=")), 32)
        self.assertEqual(item["url"], "https://rdapi.fancr.top/zhidie/go#t=" + item["ticket"])
        with closing(p.db()) as con:
            stored = dict(con.execute("SELECT * FROM tickets WHERE ticket_hash=?", (p.h(item["ticket"]),)).fetchone())
        self.assertEqual(set(stored), {"ticket_hash", "device", "by", "created", "expires", "delivered_at", "used_at", "otp_h1", "salt", "lease_generation"})
        self.assertEqual(stored["lease_generation"], p.get_device("1001")["privacy_lease"])
        self.assertEqual((stored["device"], stored["delivered_at"], stored["used_at"]), ("1001", None, None))
        expected_h1 = base64.b64encode(hashlib.sha256((p.otp_password(item["ticket"]) + "test-salt").encode()).digest()).decode()
        self.assertEqual((stored["otp_h1"], stored["salt"]), (expected_h1, "test-salt"))
        self.assertNotIn(item["ticket"].encode(), Path(p.DB).read_bytes())

    def test_ticket_issuance_refusals(self):
        body = {"id": "missing", "by": "客服"}
        self.assertEqual(self.request("/zhidie/admin/tickets", body)[0], 404)
        token = self.enroll()
        self.assign(until=time.time() - 1)
        body["id"] = "1001"
        self.assertEqual(self.request("/zhidie/admin/tickets", body), (409, {"error": "租期已结束，不能生成链接"}))
        self.assign()
        self.ok("/zhidie/support/host", {"id": "1001", "token": token, "allow": False,
                "debug_h1": base64.b64encode(b"h" * 32).decode()})
        self.assertEqual(self.request("/zhidie/admin/tickets", body),
                         (409, {"error": "客户已关闭客服调试，无法生成连接链接，请让客户提供调试密码"}))
        self.ok("/zhidie/admin/device/revoke", {"id": "1001"})
        self.assertEqual(self.request("/zhidie/admin/tickets", body)[0], 404)

    def test_otp_key_creation_password_grant_and_single_redemption(self):
        token = self.enroll()
        self.assign()
        ticket = self.ticket()["ticket"]
        key = Path(p.OTP_KEY_FILE).read_bytes()
        self.assertEqual(len(key), 32)
        if os.name != "nt":
            self.assertEqual(Path(p.OTP_KEY_FILE).stat().st_mode & 0o777, 0o600)
        expected = base64.urlsafe_b64encode(hmac.new(key, b"zhidie-otp\0" + ticket.encode(), hashlib.sha256).digest()).decode().rstrip("=")[:20]
        self.assertEqual(p.otp_key(), key)
        self.assertEqual(p.otp_password(ticket), expected)
        h1 = base64.b64encode(hashlib.sha256((expected + "test-salt").encode()).digest()).decode()
        for _ in range(2):
            self.assertEqual(self.request("/zhidie/go/redeem", {"t": ticket}), (202, {"wait": 5}))
        self.assertEqual(self.ok("/zhidie/admin/tickets?id=1001", method="GET")[0]["used"], False)
        heartbeat = self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})
        self.assertEqual(heartbeat["otp"][0]["h1"], h1)
        grant_key = bytes(range(32))
        Path(p.GRANT_KEY_FILE).write_bytes(base64.b64encode(grant_key) + b"\n")
        now = int(time.time())
        with patch.object(p.time, "time", return_value=now):
            result = self.ok("/zhidie/go/redeem", {"t": ticket})
        self.assertEqual((result["id"], result["name"], result["password"], result["grant_expires"]),
                         ("1001", "云电脑", expected, now + 300))
        prefix, payload, signature = result["grant"].split(".")
        self.assertEqual(prefix, "zg1")
        claims = json.loads(base64.urlsafe_b64decode(payload + "=" * (-len(payload) % 4)))
        self.assertEqual((claims["p"], claims["e"]), ("1001", now + 300))
        self.assertRegex(claims["j"], r"^[0-9a-f]{32}$")
        expected_sig = base64.urlsafe_b64encode(hmac.new(grant_key, ("zg1." + payload).encode(), hashlib.sha256).digest()).decode().rstrip("=")
        self.assertEqual(signature, expected_sig)
        self.assertEqual(self.request("/zhidie/go/redeem", {"t": ticket}), (404, {"error": "链接无效或已过期"}))
        self.assertEqual(self.ok("/zhidie/heartbeat", {"id": "1001", "token": token, "otp_used": [h1[:12]]})["otp"], [])
        listing = self.ok("/zhidie/admin/tickets?id=1001", method="GET")
        self.assertEqual(set(listing[0]), {"created", "expires", "by", "delivered", "used"})
        self.assertEqual((listing[0]["delivered"], listing[0]["used"]), (True, True))
        for secret in (ticket, expected, result["grant"]):
            self.assertNotIn(secret.encode(), Path(p.DB).read_bytes())

    def test_heartbeat_otp_full_list_used_prefix_device_isolation_and_revoke(self):
        token = self.enroll()
        other = self.enroll("1002")
        self.assign()
        self.assign(peer="1002")
        tickets = [self.ticket(), self.ticket(), self.ticket(peer="1002")]
        body = {"id": "1001", "token": token}
        first = self.ok("/zhidie/heartbeat", body)
        self.assertEqual((len(first["otp"]), first["next"]), (2, 10))
        self.assertEqual([v["until"] for v in first["otp"]], [v["expires"] for v in tickets[:2]])
        again = self.ok("/zhidie/heartbeat", {**body, "otp_used": [first["otp"][0]["h1"][:11], None, 123]})
        self.assertEqual((again["otp"], again["next"]), (first["otp"], 60))
        other_h1 = self.ok("/zhidie/heartbeat", {"id": "1002", "token": other})["otp"][0]["h1"]
        self.assertEqual(self.ok("/zhidie/heartbeat", {**body, "otp_used": [other_h1[:12]]})["otp"], first["otp"])
        used = self.ok("/zhidie/heartbeat", {**body, "otp_used": [first["otp"][0]["h1"][:12]]})
        self.assertEqual(used["otp"], first["otp"][1:])
        self.assertEqual(self.request("/zhidie/go/redeem", {"t": tickets[0]["ticket"]})[0], 404)
        self.ticket()  # A used ticket no longer occupies a slot.
        self.assertEqual(self.ok("/zhidie/admin/tickets/revoke", {"id": "1001"}), {"revoked": 2})
        self.assertEqual(self.ok("/zhidie/admin/tickets/revoke", {"id": "1001"}), {"revoked": 0})
        self.assertEqual(self.ok("/zhidie/heartbeat", body)["otp"], [])
        self.assertEqual(self.request("/zhidie/go/redeem", {"t": tickets[1]["ticket"]})[0], 404)
        self.assertEqual(len(self.ok("/zhidie/heartbeat", {"id": "1002", "token": other})["otp"]), 1)

    def test_redeem_missing_grant_key_and_atomic_single_use(self):
        token = self.enroll()
        self.assign()
        ticket = self.ticket()["ticket"]
        self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})
        with ThreadPoolExecutor(max_workers=4) as pool:
            results = list(pool.map(lambda _: self.request("/zhidie/go/redeem", {"t": ticket}), range(4)))
        self.assertEqual(sorted(status for status, _ in results), [200, 404, 404, 404])
        result = next(body for status, body in results if status == 200)
        self.assertEqual((result["grant"], result["grant_expires"]), ("", 0))
        self.assertEqual((result["id"], result["password"]), ("1001", p.otp_password(ticket)))
        self.assertFalse(Path(p.GRANT_KEY_FILE).exists())

    def test_redeem_invalid_expired_revoked_disabled_and_salt_change_are_uniform(self):
        token = self.enroll()
        self.assign()
        body = {"id": "1001", "token": token}
        invalid = (404, {"error": "链接无效或已过期"})
        for raw in (b"not json", b"[]", b'{"t":null}', b'{"t":"short"}', b'{"t":7}', b"x" * 8193):
            self.assertEqual(self.request("/zhidie/go/redeem", raw=raw), invalid)
        self.assertEqual(self.request("/zhidie/go/redeem", {"t": "x" * 43}), invalid)
        ticket = self.ticket()
        self.ok("/zhidie/heartbeat", body)
        with patch.object(p.time, "time", return_value=ticket["expires"]):
            self.assertEqual(self.request("/zhidie/go/redeem", {"t": ticket["ticket"]}), invalid)
            self.assertEqual(self.ok("/zhidie/heartbeat", body)["otp"], [])
        for action in ("salt", "customer_support", "host_support", "owner", "lease", "revoke"):
            with self.subTest(action=action):
                p.REDEEM_BUCKETS.clear()
                self.assign()
                ticket = self.ticket()["ticket"]
                self.ok("/zhidie/heartbeat", body)
                if action == "salt":
                    self.assertEqual(self.ok("/zhidie/heartbeat", {**body, "salt": "new-salt"})["otp"], [])
                elif action == "customer_support":
                    self.ok("/zhidie/support", {"id": "1001", "allow": False, "debug_password": "debug-secret"}, auth="Bearer customer1")
                elif action == "host_support":
                    self.ok("/zhidie/support/host", {**body, "allow": False, "debug_h1": base64.b64encode(b"h" * 32).decode()})
                elif action == "owner":
                    self.assign(user="kh2")
                elif action == "lease":
                    self.assign(until=time.time() - 1)
                elif action == "revoke":
                    self.ok("/zhidie/admin/device/revoke", {"id": "1001"})
                self.assertEqual(self.request("/zhidie/go/redeem", {"t": ticket}), invalid)
                self.assertEqual(self.ok("/zhidie/heartbeat", body)["otp"], [])
                if action == "revoke":
                    token = self.enroll()
                    body["token"] = token
                if action in ("customer_support", "host_support"):
                    self.ok("/zhidie/support", {"id": "1001", "allow": True}, auth="Bearer customer1")

    def test_go_preview_static_no_database_no_consume_and_download(self):
        token = self.enroll()
        self.assign()
        ticket = self.ticket()["ticket"]
        headers = {}
        with patch.object(p, "db", side_effect=AssertionError("landing must not access DB")):
            page = self.ok("/zhidie/go?t=" + ticket, method="GET", response_headers=headers).decode()
        self.assertEqual(headers["Cache-Control"], "no-store")
        self.assertIn("text/html", headers["Content-Type"])
        self.assertNotIn(ticket, page)
        for text in ("location.hash", "[A-Za-z0-9_-]{43}", "ticket.length === 43", "MicroMessenger|QQ", "点右上角，在浏览器中打开",
                     "zhidiedesk://zhidie-go/", "2000", "visibilityState", "打开知迭客户端", "下载安装知迭客户端",
                     'href="https://rdapi.fancr.top/zhidie/client/download"'):
            self.assertIn(text, page)
        self.assertNotIn("fetch(", page)
        self.assertNotIn("XMLHttpRequest", page)
        manifest = Path(p.UPDATES) / "client" / "latest.json"
        manifest.parent.mkdir(parents=True)
        manifest.write_text(json.dumps(self.client_envelope()), encoding="utf-8")
        self.assertIn(b'https://rdapi.fancr.top/zhidie/client/download', self.ok("/zhidie/go", method="GET"))
        self.assertEqual(self.ok("/zhidie/admin/tickets?id=1001", method="GET")[0]["used"], False)
        self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})
        self.assertEqual(self.ok("/zhidie/go/redeem", {"t": ticket})["id"], "1001")

    def test_redeem_ip_global_token_buckets_and_trusted_xff_last_hop(self):
        with patch.object(p.time, "monotonic", return_value=1000):
            p.REDEEM_GLOBAL[:] = [300.0, 1000]
            for i in range(10):
                self.assertEqual(self.request("/zhidie/go/redeem", {}, ip="192.0.2.1",
                    headers={"X-Forwarded-For": f"198.51.100.{i}", "CF-Connecting-IP": f"198.51.100.{i}"})[0], 404)
            self.assertEqual(self.request("/zhidie/go/redeem", {}, ip="192.0.2.1")[0], 429)
            for i in range(10):
                self.assertEqual(self.request("/zhidie/go/redeem", {}, ip="10.66.0.2",
                    headers={"X-Forwarded-For": f"198.51.100.{i}, 203.0.113.1"})[0], 404)
            self.assertEqual(self.request("/zhidie/go/redeem", {}, ip="10.66.0.2",
                headers={"X-Forwarded-For": "198.51.100.50, 203.0.113.1"})[0], 429)
            self.assertEqual(self.request("/zhidie/go/redeem", {}, ip="10.66.0.2",
                headers={"X-Forwarded-For": "203.0.113.2"})[0], 404)
            p.REDEEM_BUCKETS.clear()
            p.REDEEM_GLOBAL[:] = [300.0, 1000]
            for i in range(300):
                self.assertEqual(self.request("/zhidie/go/redeem", {}, ip=f"198.51.{i // 256}.{i % 256}")[0], 404)
            self.assertEqual(self.request("/zhidie/go/redeem", {}, ip="203.0.113.90")[0], 429)
        with patch.object(p.time, "monotonic", return_value=1000.2):
            self.assertEqual(self.request("/zhidie/go/redeem", {}, ip="203.0.113.90")[0], 404)
        with patch.object(p.time, "monotonic", return_value=1061):
            self.assertEqual(self.request("/zhidie/go/redeem", {}, ip="192.0.2.1")[0], 404)

    def test_go_default_access_and_error_logs_never_include_secrets(self):
        token = self.enroll()
        self.assign()
        ticket = self.ticket()["ticket"]
        self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})
        Path(p.GRANT_KEY_FILE).write_bytes(base64.b64encode(b"g" * 32))
        password, grant = p.otp_password(ticket), p.relay_grant("1001", time.time())[0]
        logs = io.StringIO()
        handler = p.Handler.__new__(p.Handler)
        handler.path = "/zhidie/go/redeem?" + ticket + "/" + password + "/" + grant
        handler.request_version = "HTTP/1.1"
        handler.requestline = "POST " + handler.path + " HTTP/1.1"
        handler.command = "POST"
        handler.client_address = ("127.0.0.1", 12345)
        handler.headers = Message()
        handler.headers["CF-Connecting-IP"] = ticket
        raw = json.dumps({"t": ticket}).encode()
        handler.headers["Content-Length"] = str(len(raw))
        handler.rfile, handler.wfile = io.BytesIO(raw), io.BytesIO()
        with redirect_stderr(logs):
            handler.do_POST()
            handler.log_error("code %d, message %s", 400, password + grant + ticket)
            issued_grant = json.loads(handler.wfile.getvalue().split(b"\r\n\r\n", 1)[1])["grant"]
            fresh = self.ticket()["ticket"]
            self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})
            with patch.object(p, "otp_password", side_effect=RuntimeError(ticket + password + grant)):
                self.request("/zhidie/go/redeem", {"t": fresh})
                self.request("/zhidie/admin/tickets", {"id": "1001", "by": "客服"})
        self.assertIn("/zhidie/go/redeem 200", logs.getvalue())
        self.assertIn("/zhidie/go/redeem 400", logs.getvalue())
        self.assertIn("one-time link: internal error", logs.getvalue())
        self.assertIn(b"Cache-Control: no-store", handler.wfile.getvalue())
        for secret in (ticket, password, grant, issued_grant, fresh):
            self.assertNotIn(secret, logs.getvalue())

    def test_same_customer_minute_lease_extension_no_rotation_kick_shortening_and_expiry(self):
        token = self.enroll()
        now = int(time.time() // 60) * 60
        body = {"id": "1001", "state": "assigned", "customer": "kh1", "until": now + 300}
        self.ok("/zhidie/admin/device/state", body)
        p.run_sync_jobs()
        heartbeat = {"id": "1001", "token": token}
        self.ok("/zhidie/rotated", {**heartbeat, "hash": "initial-hash"})
        p.run_sync_jobs()
        with patch.object(p.time, "time", return_value=now):
            ticket = self.ticket()
            self.ok("/zhidie/admin/device/state", {**body, "until": now + 3600})
            res = self.ok("/zhidie/heartbeat", heartbeat)
            self.assertEqual((res["rotate"], res["kick"], res["lease_left"]), (False, False, 3600))
            p.run_sync_jobs()
            self.assertEqual(self.book("kh1")["hash"], "initial-hash")
            self.assertEqual(ticket["expires"], now + 300)  # Existing ticket lifetime is not extended.
            self.ok("/zhidie/admin/device/state", {**body, "until": now + 60})
            res = self.ok("/zhidie/heartbeat", heartbeat)
            self.assertEqual((res["rotate"], res["kick"], res["lease_left"], res["otp"][0]["until"]),
                             (False, False, 60, now + 60))
        with patch.object(p.time, "time", return_value=now + 60):
            self.assertEqual(self.request("/zhidie/go/redeem", {"t": ticket["ticket"]})[0], 404)
            p.expire_leases()
            res = self.ok("/zhidie/heartbeat", heartbeat)
            self.assertEqual((res["rotate"], res["kick"], res["lease_left"], res["otp"]), (True, True, 0, []))
            p.run_sync_jobs()
            self.assertEqual(self.book("kh1")["hash"], "")

    def test_state_assignment_renewal_expiry_release_idempotence(self):
        token = self.enroll()
        until = time.time() + 3600
        self.assertTrue(self.assign(until=until)["changed"])
        self.assertFalse(self.assign(until=until)["changed"])
        self.ok("/zhidie/rotated", {"id": "1001", "token": token, "hash": "initial-hash"})
        p.run_sync_jobs()
        self.assertEqual(self.book("kh1")["hash"], "initial-hash")
        self.ok("/zhidie/admin/device/state", {"id": "1001", "state": "expired", "customer": "kh1"})
        p.run_sync_jobs()
        self.assertEqual((self.book("kh1")["hash"], self.book("kh1")["tags"]), ("", ["已到期"]))
        self.assertFalse(self.ok("/zhidie/admin/device/state", {"id": "1001", "state": "expired"})["changed"])
        self.ok("/zhidie/rotated", {"id": "1001", "token": token, "hash": "after-expiry"})
        p.run_sync_jobs()
        self.assertEqual(self.book("kh1")["hash"], "")
        self.assertTrue(self.assign(until=until + 600)["changed"])
        p.run_sync_jobs()
        self.assertEqual(self.book("kh1")["hash"], "")
        for expected in (True, False):
            self.assertEqual(self.ok("/zhidie/admin/device/state", {"id": "1001", "state": "free"})["changed"], expected)
        p.run_sync_jobs()
        self.assertFalse(any(r["user_id"] == 1 for r in self.fake.rows))
        self.assertEqual((p.get_device("1001")["rotate"], p.get_device("1001")["kick"]), (1, 1))

    def test_owner_change_revokes_device_lan_resets_support_and_requires_rotation(self):
        token = self.enroll()
        self.assign()
        self.ok("/zhidie/support", {"id": "1001", "allow": False, "debug_password": "debug-secret"}, auth="Bearer customer1")
        self.fake.nodes = [{"id": 9, "name": "zd-1001", "tags": [p.cloudpc_tag("1001")]}]
        self.assign(user="kh2")
        p.run_sync_jobs()
        self.assertEqual(self.fake.nodes, [])
        self.assertFalse(any(r["user_id"] == 1 for r in self.fake.rows))
        self.assertEqual(self.book("kh2")["hash"], "")
        row = p.get_device("1001")
        self.assertEqual((row["kick"], row["rotate"], row["support_allow"], row["debug_h1"]), (1, 1, 1, ""))
        self.ok("/zhidie/rotated", {"id": "1001", "token": token, "hash": "new-owner-hash"})
        p.run_sync_jobs()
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
        p.run_sync_jobs()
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

    def test_slow_cache_refresh_does_not_block_requests(self):
        token = self.enroll()
        self.assign()
        self.fake.nodes = [{"name": "zd-1001", "tags": [p.cloudpc_tag("1001")]}]
        p.refresh_nodes()
        entered, release = threading.Event(), threading.Event()

        def slow_hs(method, path, body=None):
            if method == "GET" and path == "/node":
                entered.set()
                if not release.wait(10):
                    raise TimeoutError("Headscale test was not released")
            return self.fake.hs(method, path, body)

        with patch.object(p, "hs", slow_hs), ThreadPoolExecutor(max_workers=2) as pool:
            refresh = pool.submit(p.refresh_nodes)
            try:
                self.assertTrue(entered.wait(5), "refresh did not reach Headscale")
                for route in ("devices", "lan"):
                    admin = pool.submit(self.request, "/zhidie/admin/" + route, method="GET")
                    self.assertEqual(admin.result(timeout=5)[0], 200)
                heartbeat = pool.submit(self.request, "/zhidie/heartbeat", {"id": "1001", "token": token})
                status, result = heartbeat.result(timeout=5)
                self.assertEqual(status, 200)
                self.assertTrue(result["lan"]["want"])
            finally:
                release.set()
            refresh.result(timeout=5)

    def test_external_services_do_not_block_heartbeat(self):
        token = self.enroll()
        self.assign()
        heartbeat_body = {"id": "1001", "token": token}
        cases = [
            ("support", "rdapi_username", {"id": "1001", "allow": False, "debug_password": "secret"}, "Bearer customer1"),
            ("lan/join", "hs_authkey", {"hostname": "pc"}, "Bearer customer1"),
            ("admin/device/state", "api_login", {"id": "1001", "state": "assigned", "customer": "kh2", "until": 0}, None),
        ]
        for route, service, body, auth in cases:
            with self.subTest(route=route):
                entered, release = threading.Event(), threading.Event()
                original = getattr(p, service)

                def slow_service(*args, **kwargs):
                    if not entered.is_set():
                        entered.set()
                        if not release.wait(10):
                            raise TimeoutError("external service test was not released")
                    return original(*args, **kwargs)

                with patch.object(p, service, slow_service), ThreadPoolExecutor(max_workers=2) as pool:
                    request = pool.submit(self.request, "/zhidie/" + route, body, auth=auth)
                    try:
                        self.assertTrue(entered.wait(5), "request did not reach external service")
                        heartbeat = pool.submit(self.request, "/zhidie/heartbeat", heartbeat_body)
                        self.assertEqual(heartbeat.result(timeout=5)[0], 200)
                    finally:
                        release.set()
                    self.assertEqual(request.result(timeout=5)[0], 200)

    def test_lan_join_rate_limit_is_per_user_and_expires(self):
        self.enroll()
        self.assign()
        self.enroll("1002")
        self.assign("1002", user="kh2")
        with patch.object(p.time, "monotonic", return_value=1000):
            self.assertEqual(self.request("/zhidie/lan/join")[0], 401)
            for index in range(6):
                self.ok("/zhidie/lan/join", auth="Bearer customer1", headers={"CF-Connecting-IP": f"192.0.2.{index}"})
            with patch.object(p, "hs_authkey", side_effect=AssertionError("rate limited request reached Headscale")):
                self.assertEqual(self.request("/zhidie/lan/join", auth="Bearer customer1")[0], 429)
            self.ok("/zhidie/lan/join", auth="Bearer customer2")
        with patch.object(p.time, "monotonic", return_value=1060):
            self.ok("/zhidie/lan/join", auth="Bearer customer1")

    def test_lan_join_requires_a_current_lease_or_staff_role(self):
        self.enroll()
        self.assign(until=time.time() - 1)
        path = "/zhidie/lan/join"
        error = {"error": "云电脑到期后不能再使用虚拟局域网；续费后可以重新加入"}
        self.fake.hs_calls.clear()
        for token in ("customer1", "customer2"):
            with self.subTest(token=token):
                self.assertEqual(self.request(path, auth=f"Bearer {token}"), (403, error))
        self.assertEqual(self.fake.hs_calls, [])

        # The grace period is already included in the timestamp from the admin console.
        now = p.datetime.datetime.now(p.datetime.timezone(p.datetime.timedelta(hours=8)))
        expire = (now.date() - p.datetime.timedelta(days=1)).isoformat()
        self.ok("/zhidie/admin/device/state", {"id": "1001", "state": "assigned", "customer": "kh1",
                "expire": expire, "until": now.timestamp() + 3600})
        self.assertEqual(self.ok(path, auth="Bearer customer1")["authkey"], "test-lan-key")
        roles = {"support1": "support", "admin1": "admin"}
        with patch.object(p, "rdapi_username", side_effect=lambda auth: auth.removeprefix("Bearer ")), \
                patch.object(p, "staff_roles", return_value=roles):
            for staff in roles:
                self.assertEqual(self.ok(path, auth=f"Bearer {staff}")["authkey"], "test-lan-key")

    def test_ending_last_lease_removes_only_the_former_customers_personal_nodes_and_keys(self):
        for peer in ("1001", "1002", "1003"):
            self.enroll(peer)
            self.assign(peer, user="kh2" if peer == "1003" else "kh1")
        self.enroll("1004")
        users = {user: {"name": p.hs_user_name(user), "displayName": user} for user in ("kh1", "kh2", "staff1")}
        self.fake.nodes = [{"id": 11, "name": "laptop", "user": users["kh1"]},
                           {"id": 12, "name": "phone", "user": users["kh1"]},
                           {"id": 13, "name": "other", "user": users["kh2"]},
                           {"id": 14, "name": "staff", "user": users["staff1"]},
                           {"id": 15, "name": "cloudpc", "user": users["kh1"], "tags": [p.cloudpc_tag("1003")]},
                           {"id": 16, "name": p.cloudpc_node_name("1004"), "user": users["kh1"]}]
        key = {"user": users["kh1"], "id": 1, "used": False, "expiration": "2099-01-01T00:00:00Z"}
        self.fake.keys = [key, {**key, "id": 2, "used": True}, {**key, "id": 3, "user": users["staff1"]},
                          {**key, "id": 4, "user": users["kh2"]},
                          {**key, "id": 5, "aclTags": [p.cloudpc_tag("1003")]}]
        with patch.object(p, "staff_roles", return_value={"staff1": "support"}):
            self.ok("/zhidie/admin/device/state", {"id": "1001", "state": "expired"})
            p.run_sync_jobs()
            self.assertEqual([n["id"] for n in self.fake.nodes], [11, 12, 13, 14, 15, 16])
            self.assertFalse(any(path == "/preauthkey/expire" for _, path, _ in self.fake.hs_calls))
            self.ok("/zhidie/admin/device/revoke", {"id": "1002"})
            p.run_sync_jobs()
        self.assertEqual([n["id"] for n in self.fake.nodes], [13, 14, 15])
        self.assertEqual([body for _, path, body in self.fake.hs_calls if path == "/preauthkey/expire"], [{"id": 1}])

    def test_lan_cleanup_waits_for_readable_staff_roles(self):
        staff = {"name": p.hs_user_name("staff1"), "displayName": "staff1"}
        former = {"name": p.hs_user_name("former"), "displayName": "former"}
        nodes = [{"id": 11, "user": staff}, {"id": 12, "user": former}]
        keys = [{"id": 1, "user": staff}, {"id": 2, "user": former}]
        configured = self.ops.read_text() + 'RDAPI_STAFF_ROLES={"staff1":"support"}\n'
        now = time.time() + 1
        missing = self.root / "missing.env"
        for env, roles in ((missing, configured), (self.ops, "RDAPI_STAFF_ROLES={\n")):
            with self.subTest(env=env.name):
                self.ops.write_text(roles, encoding="utf-8")
                self.fake.nodes, self.fake.keys = copy.deepcopy((nodes, keys))
                p.enqueue_sync("", "lan_personal")
                with patch.object(p, "OPS_ENV", str(env)), redirect_stderr(io.StringIO()) as log:
                    p.run_sync_jobs(now=now)
                self.assertEqual((self.fake.nodes, self.fake.keys), (nodes, keys))
                self.assertIn("员工角色配置", log.getvalue())
                self.ops.write_text(configured, encoding="utf-8")
                p.run_sync_jobs(now=now + 10)
                self.assertEqual(self.fake.nodes, nodes[:1])
                self.assertEqual(self.fake.keys[0], keys[0])
                self.assertIn("expiration", self.fake.keys[1])

    def test_lan_cleanup_retries_invalid_headscale_lists(self):
        user = {"name": p.hs_user_name("former"), "displayName": "former"}
        self.ops.write_text("HS_API_KEY=test-key\n", encoding="utf-8")
        now = time.time() + 1
        for bad_path in ("/preauthkey", "/node"):
            for body in (b"", b"{}"):
                with self.subTest(path=bad_path, body=body):
                    self.fake.nodes = [{"id": 11, "user": user}]
                    self.fake.keys = [{"id": 1, "user": user}]
                    p.enqueue_sync("", "lan_personal")
                    with patch.object(p, "HS_ENV", str(self.ops)), \
                            patch.object(p, "hs", side_effect=lambda method, path, data=None:
                                HEADSCALE_REQUEST(method, path, data) if (method, path) == ("GET", bad_path)
                                else self.fake.hs(method, path, data)), \
                            patch.object(p.urllib.request, "urlopen", return_value=io.BytesIO(body)), \
                            redirect_stderr(io.StringIO()) as log:
                        p.run_sync_jobs(now=now)
                    self.assertIn("retry in 10s", log.getvalue())
                    p.run_sync_jobs(now=now + 9)
                    self.assertEqual([node["id"] for node in self.fake.nodes], [11])
                    p.run_sync_jobs(now=now + 10)
                    self.assertEqual(self.fake.nodes, [])
                    self.assertIn("expiration", self.fake.keys[0])

    def test_lan_reconciliation_retries_failed_cleanup_for_a_historical_account(self):
        # This account has no device row. Older versions issued it a key anyway.
        user = {"name": p.hs_user_name("former"), "displayName": "former"}
        staff = {"name": p.hs_user_name("staff1"), "displayName": "staff1"}
        self.fake.nodes = [{"id": 11, "name": "personal", "user": user},
                           {"id": 12, "name": "staff", "user": staff}]
        self.fake.keys = [{"user": user, "id": 1, "used": False, "expiration": "2099-01-01T00:00:00Z"}]
        now = time.time()
        stop = threading.Event()
        run = p.run_sync_jobs

        def run_once():
            run(now=now)
            stop.set()

        def fail_delete(method, path, body=None):
            if (method, path) == ("DELETE", "/node/11"):
                raise TimeoutError("Headscale offline")
            return self.fake.hs(method, path, body)

        with patch.object(p.time, "time", return_value=now), \
                patch.object(p, "staff_roles", return_value={"staff1": "admin"}), \
                patch.object(p, "hs", side_effect=fail_delete), patch.object(p, "run_sync_jobs", side_effect=run_once):
            p.sync_loop(stop)
        self.assertIn(("POST", "/preauthkey/expire", {"id": 1}), self.fake.hs_calls)
        self.assertEqual([n["id"] for n in self.fake.nodes], [11, 12])
        with patch.object(p, "staff_roles", return_value={"staff1": "admin"}):
            run(now=now + 9)
            self.assertEqual([n["id"] for n in self.fake.nodes], [11, 12])
            run(now=now + 10)
        self.assertEqual([n["id"] for n in self.fake.nodes], [12])

    def test_headscale_z_nanosecond_expiry_keeps_only_live_nodes(self):
        token = self.enroll()
        self.assign()
        for expiry, keep in (("2099-12-31T00:00:00.123456789Z", True), ("2000-01-01T00:00:00.123456789Z", False)):
            with self.subTest(expiry=expiry):
                self.fake.nodes = [{"id": 9, "name": "zd-1001", "expiry": expiry,
                                    "tags": [p.cloudpc_tag("1001")]}]
                p.refresh_nodes()
                lan = self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})["lan"]
                p.run_sync_jobs()
                self.assertTrue(lan["want"])
                self.assertEqual(bool(self.fake.nodes), keep)
                self.assertEqual("authkey" in lan, not keep)

    def test_support_only_hash_persisted_staff_and_customer_get_different_hashes(self):
        token = self.enroll()
        self.assign()
        body = {"id": "1001", "allow": False, "debug_password": "debug-secret"}
        self.assertEqual(self.ok("/zhidie/support", body, auth="Bearer customer1"), {"allow": False, "has_debug": True})
        expected = base64.b64encode(hashlib.sha256(b"debug-secrettest-salt").digest()).decode()
        self.assertEqual(p.get_device("1001")["debug_h1"], expected)
        p.run_sync_jobs()
        self.assertEqual(self.book("zhidie-staff")["hash"], "")
        heartbeat = self.ok("/zhidie/heartbeat", {"id": "1001", "token": token, "salt": "test-salt"})
        self.assertEqual((heartbeat["rotate"], heartbeat["kick"], heartbeat["support"]),
                         (True, True, {"allow": False, "debug_h1": expected}))
        self.ok("/zhidie/rotated", {"id": "1001", "token": token, "hash": "customer-only"})
        p.run_sync_jobs()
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
        p.run_sync_jobs()
        self.assertEqual(self.book("zhidie-staff")["hash"], "customer-only")
        self.assertEqual(p.get_device("1001")["debug_h1"], "")

    def test_support_host_hash_rotation_books_and_customer_route_compatibility(self):
        token = self.enroll()
        self.assign()
        digest = base64.b64encode(hashlib.sha256(b"host-secret-test-salt").digest()).decode()
        body = {"id": "1001", "token": token, "allow": False, "debug_h1": digest}
        self.assertEqual(self.ok("/zhidie/support/host", body), {"allow": False, "has_debug": True})
        self.assertEqual(p.get_device("1001")["debug_h1"], digest)
        p.run_sync_jobs()
        self.assertEqual(self.book("zhidie-staff")["hash"], "")
        self.assertEqual(self.ok("/zhidie/support", {"id": "1001"}, auth="Bearer customer1"),
                         {"allow": False, "has_debug": True})
        heartbeat = self.ok("/zhidie/heartbeat", {"id": "1001", "token": token})
        self.assertGreater(heartbeat["lease_left"], 0)
        self.assertEqual((heartbeat["rotate"], heartbeat["kick"], heartbeat["support"]),
                         (True, True, {"allow": False, "debug_h1": digest}))
        self.ok("/zhidie/rotated", {"id": "1001", "token": token, "hash": "customer-only"})
        p.run_sync_jobs()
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
        p.run_sync_jobs()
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
        self.assertEqual((row["support_allow"], row["debug_h1"], row["rotate"], row["kick"]), (1, "", 1, 1))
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
        token = self.enroll()
        self.assign()
        self.ok("/zhidie/support", {"id": "1001", "allow": False, "debug_password": "debug-secret"}, auth="Bearer customer1")
        before = p.get_device("1001")
        self.enroll(ref="vm:updated", token=token)
        after = p.get_device("1001")
        self.assertEqual((after["support_allow"], after["debug_h1"], after["lease_until"]),
                         (0, before["debug_h1"], before["lease_until"]))
        p.run_sync_jobs()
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
                            "ipAddresses": ["100.88.0.5"], "tags": [p.cloudpc_tag("1001")],
                            "user": {"name": "tagged-devices", "displayName": "Tagged Devices"}}]
        p.refresh_nodes()
        self.ok("/zhidie/admin/device/rename", {"id": "1001", "name": "新名字"})
        p.run_sync_jobs()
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
        p.run_sync_jobs()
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
        self.assertNotEqual(result["password_generation"], reset["password_generation"])
        lookup = self.ok("/zhidie/admin/users?username=kh123&password_generation=1", method="GET")
        self.assertEqual(lookup["password_generation"], reset["password_generation"])
        self.assertNotIn("password", lookup)
        self.assertNotIn(password.encode(), Path(p.DB).read_bytes())
        self.assertNotIn(reset["password"].encode(), Path(p.DB).read_bytes())
        self.assertEqual(self.request("/zhidie/admin/users/reset", {"username": "missing"})[0], 400)

    def test_legacy_customer_create_conflict_triggers_explicit_reset(self):
        route = "/zhidie/admin/users"
        payload = {"username": "kh123", "note": "客服台客户#123"}
        issued = self.ok(route, payload)["password"]
        status, _ = self.request(route, payload)
        self.assertEqual(status, 409)
        self.assertEqual(self.fake.passwords[self.fake.users["kh123"]], issued)
        reset = self.ok(route + "/reset", {"username": "kh123"})
        self.assertEqual(self.fake.passwords[self.fake.users["kh123"]], reset["password"])

    def test_customer_reset_blocks_access_before_upstream_and_restores_only_on_rejection(self):
        reset, state, redeem = "/zhidie/admin/users/reset", "/zhidie/account/state", "/zhidie/go/redeem"
        issue, verify = "/zhidie/connect/grant", "/zhidie/connect/verify"
        peer, ref, bearer = "1001", "vm:123", "Bearer customer1"
        host = {"id": peer, "token": self.enroll(peer, ref), "managed_auth": True, "salt": "test-salt"}
        self.assign()
        self.ok("/zhidie/heartbeat", host)
        self.ok("/zhidie/rotated", {**host, "hash": "local-password"})
        delivered, waiting = ({"t": self.ticket()["ticket"]} for _ in range(2))
        self.ok("/zhidie/heartbeat", host)
        passwords = [self.ok(issue, {"id": peer, **scope}, auth=bearer)["password"] for scope in ({}, {"ref": ref})]
        passwords.append(self.ok(redeem, delivered)["password"])
        proofs = []
        for password in passwords:
            h1 = hashlib.sha256((password + host["salt"]).encode()).digest()
            proof = base64.b64encode(hashlib.sha256(h1 + b"challenge").digest()).decode()
            proofs.append({**host, "challenge": "challenge", "proof": proof})

        observed = []

        def upstream(method, path, body=None, token=None):
            if path != "/admin/user/changePwd":
                return self.fake.api(method, path, body, token)
            observed.append((self.ok(state, method="GET", auth=bearer)["password_change_required"],
                             self.request(redeem, waiting)[0], [self.request(verify, proof)[0] for proof in proofs]))
            return rdapi_request(method, path, body, token)

        def lose_reply(request, timeout):
            self.fake.passwords[self.fake.users["kh1"]] = json.loads(request.data)["password"]
            raise TimeoutError()

        with patch.object(p, "api", side_effect=upstream):
            for code, message in ((101, "Item not found."), (101, "Params validation failed.bad input"),
                                  (403, "Please log in first.")):
                with self.subTest(rejection=message), patch.object(p.urllib.request, "urlopen", return_value=io.BytesIO(
                        json.dumps({"code": code, "message": message, "data": None}).encode())) as send:
                    status, _ = self.request(reset, {"username": "kh1"})
                    self.assertEqual(observed[-1], (True, 403, [403, 403, 403]))
                    self.assertEqual(status, 502)
                    self.assertEqual(send.call_args.args[0].get_header("Accept-language"), "en")
                    self.assertEqual(self.ok(state, method="GET", auth=bearer), {"password_change_required": False})
                    # Check the reusable grant so the one-use grants survive for the timeout case.
                    self.assertEqual(self.request(verify, proofs[0])[0], 200)
            with patch.object(p.urllib.request, "urlopen", side_effect=lose_reply):
                self.assertEqual(self.request(reset, {"username": "kh1"})[0], 502)
        self.assertEqual(observed[-1], (True, 403, [403, 403, 403]))
        self.assertEqual(self.ok(state, method="GET", auth=bearer), {"password_change_required": True})
        self.assertEqual(self.request(redeem, waiting)[0], 403)
        self.assertEqual([self.request(verify, proof)[0] for proof in proofs], [403, 403, 403])

    def test_customer_lookup_pages_past_150_partial_matches(self):
        uid = self.fake.users.pop("kh1")
        self.fake.users.update({f"kh1{suffix}": suffix + 100 for suffix in range(150)})
        self.fake.users["kh1"] = uid
        users = "/zhidie/admin/users"
        self.assertEqual(self.ok(users + "?username=kh1", method="GET"), {"exists": True, "devices": []})
        self.assertEqual(self.request(users, {"username": "kh1"})[0], 409)
        reset = self.ok(users + "/reset", {"username": "kh1"})
        self.assertEqual(self.fake.passwords, {uid: reset["password"]})
        with patch.object(p, "verify_customer_password", return_value=True):
            self.ok("/zhidie/account/password", {"old_password": reset["password"], "new_password": "Replacement2"},
                    auth="Bearer customer1")
        self.assertEqual(self.fake.passwords, {uid: "Replacement2"})

    def test_customer_password_requirement_updates_lan_policy_on_reset_and_change(self):
        for peer, ref, owner in (("1001", "vm:123", "kh1"), ("1002", "vm:124", "kh2"), ("1003", "vm:125", "kh1")):
            self.enroll(peer, ref)
            if peer != "1003":
                self.assign(peer, owner)
        tag1, tag3 = (p.cloudpc_tag(peer) for peer in ("1001", "1003"))
        self.fake.nodes = [{"tags": [tag1]}]
        initial = p.render_lan_policy({"1001": "kh1", "1002": "kh2"}, [])
        blocked = p.render_lan_policy({"1002": "kh2"}, [tag1])
        self.assertEqual(json.loads(self.fake.policy), initial)
        with patch.object(p, "hs_sync_policy", wraps=p.hs_sync_policy) as sync:
            issued = self.ok("/zhidie/admin/users/reset", {"username": "kh1"})
            sync.assert_called_once_with()
        self.assertEqual(json.loads(self.fake.policy), blocked)
        self.fake.hs_calls.clear()
        self.assign("1003", "kh1")
        blocked_with_assignment = p.render_lan_policy({"1002": "kh2"}, [tag1, tag3])
        updates = [json.loads(body["policy"]) for method, _, body in self.fake.hs_calls if method == "PUT"]
        self.assertEqual(updates, [blocked_with_assignment])
        self.assertEqual(json.loads(self.fake.policy), blocked_with_assignment)
        with (patch.object(p, "verify_customer_password", return_value=True),
              patch.object(p, "hs_sync_policy", wraps=p.hs_sync_policy) as sync):
            self.ok("/zhidie/account/password", {"old_password": issued["password"], "new_password": "Replacement2"},
                    auth="Bearer customer1")
            sync.assert_called_once_with()
        self.assertEqual(json.loads(self.fake.policy),
                         p.render_lan_policy({"1001": "kh1", "1002": "kh2", "1003": "kh1"}, []))

    def test_customer_password_requirement_syncs_only_owned_legacy_address_books(self):
        for peer, ref, owner in (("1001", "vm:123", "kh1"), ("1002", "vm:124", "kh2"), ("1003", "vm:125", "kh1")):
            host = {"id": peer, "token": self.enroll(peer, ref), "managed_auth": peer == "1003"}
            self.assign(peer, owner)
            self.ok("/zhidie/heartbeat", host)
            self.ok("/zhidie/rotated", {**host, "hash": "local-" + peer})

        def hashes():
            return {(r["id"], r["user_id"]): r["hash"] for r in self.fake.rows}

        p.run_sync_jobs()
        initial = hashes()
        customer_key = ("1001", self.fake.users["kh1"])
        self.assertEqual(initial[customer_key], "local-1001")
        self.assertEqual(initial[("1003", self.fake.users["kh1"])], "")
        for required in (True, False):
            with self.subTest(required=required):
                if required:
                    issued = self.ok("/zhidie/admin/users/reset", {"username": "kh1"})
                else:
                    with patch.object(p, "verify_customer_password", return_value=True):
                        self.ok("/zhidie/account/password",
                                {"old_password": issued["password"], "new_password": "Replacement2"}, auth="Bearer customer1")
                with patch.object(p, "sync_address_books", wraps=p.sync_address_books) as sync:
                    p.run_sync_jobs()
                    sync.assert_called_once_with("1001")
                self.assertEqual(hashes(), {**initial, customer_key: "" if required else initial[customer_key]})

    def test_customer_password_requires_customer_login_and_valid_new_password(self):
        route = "/zhidie/account/password"
        body = {"old_password": "Original1", "new_password": "Replacement2"}
        with patch.object(p, "verify_customer_password") as verify:
            self.assertEqual(self.request(route, body)[0], 401)
            for value in (None, "", "abc12", "a1" * 16 + "a", "lettersOnly", "12345678", body["old_password"]):
                with self.subTest(new_password=value):
                    self.assertEqual(self.request(route, {**body, "new_password": value}, auth="Bearer customer1")[0], 400)
            with p.closing(p.db()) as con, con:
                con.execute("INSERT INTO staff_accounts(owner, username, disabled, updated_at) VALUES ('agent', 'agent1', 1, 0)")
            self.ops.write_text(self.ops.read_text() +
                                'RDAPI_STAFF_USER=shared\nRDAPI_STAFF_ROLES={"Legacy":"support","LegacyAdmin":"admin"}\n', encoding="utf-8")
            for name in ("AGENT1", "admin", "ops", "shared", "Legacy", "legacy", "LegacyAdmin"):
                with self.subTest(username=name), patch.object(p, "rdapi_username", return_value=name):
                    self.assertEqual(self.request(route, body, auth="Bearer staff"),
                                     (403, {"error": "员工请在客服台「我的知迭」里修改密码"}))
            verify.assert_not_called()
            self.assertEqual(self.fake.calls, [])

    def test_customer_password_limits_failures_per_account_and_separates_the_login_ip(self):
        route = "/zhidie/account/password"
        body = {"old_password": "Incorrect1", "new_password": "Replacement2"}

        def check_login(method, path, body, headers):
            self.assertEqual((method, path), ("POST", "/api/login"))
            login = json.loads(body)
            self.assertIn(login["username"], ("kh1", "kh2"))
            self.assertEqual((login["password"], login["type"]), ("Incorrect1", "account"))

        with patch.object(p.http.client, "HTTPConnection") as verify, \
                patch.object(p.time, "monotonic", return_value=1000) as clock:
            conn = verify.return_value
            conn.request.side_effect = check_login
            conn.getresponse.return_value.__enter__.return_value.status = 400
            for _ in range(5):
                self.assertEqual(self.request(route, body, auth="Bearer customer1"), (400, {"error": "原密码错误"}))
            verify.assert_called_with("127.0.0.1:21114", timeout=15, source_address=("127.0.0.2", 0))
            clock.return_value = 1599
            self.assertEqual(self.request(route, body, auth="Bearer customer1", ip="192.0.2.1")[0], 429)
            self.assertEqual(verify.call_count, 5)
            self.assertEqual(self.request(route, body, auth="Bearer customer2")[0], 400)
            clock.return_value = 1600
            self.assertEqual(self.request(route, body, auth="Bearer customer1")[0], 400)
            self.assertEqual(verify.call_count, 7)
            self.assertEqual(self.fake.calls, [])

    def test_customer_password_replaces_delivery_generation_and_redacts_passwords(self):
        route = "/zhidie/account/password"
        lookup = "/zhidie/admin/users?username=kh1&password_generation=1"
        issued = self.ok("/zhidie/admin/users/reset", {"username": "kh1"})
        new = "New2" * 8

        def check_login(method, path, body, headers):
            self.assertEqual(json.loads(body)["password"], self.fake.passwords[self.fake.users["kh1"]])

        with patch.object(p.http.client, "HTTPConnection") as login:
            conn = login.return_value
            conn.request.side_effect = check_login
            response = conn.getresponse.return_value.__enter__.return_value
            response.status = 200
            response.read.return_value = b'{"type":"access_token","access_token":"temporary-token"}'
            self.assertEqual(self.ok(route, {"old_password": issued["password"], "new_password": new},
                                     auth="Bearer customer1"), {"ok": True})
            generation = self.ok(lookup, method="GET")["password_generation"]
            self.assertTrue(generation)
            self.assertNotEqual(generation, issued["password_generation"])
            self.assertEqual(self.fake.passwords[self.fake.users["kh1"]], new)
            self.assertNotIn(new.encode(), Path(p.DB).read_bytes())

            replacement = "Replacement3Password"

            def lost_reply(method, path, body=None, token=None):
                result = self.fake.api(method, path, body, token)
                if path == "/admin/user/changePwd":
                    raise TimeoutError(f"upstream echoed {new} and {body['password']}")
                return result

            with redirect_stderr(io.StringIO()) as logs, patch.object(p, "api", side_effect=lost_reply):
                status, reply = self.request(route, {"old_password": new, "new_password": replacement},
                                             auth="Bearer customer1")
                handler = p.Handler.__new__(p.Handler)
                handler.path = route + "?ignored=" + replacement
                handler.log_message('"%s" %s %s', handler.path, status, 0)
            self.assertEqual((status, reply), (200, {"ok": True}))
            for secret in (issued["password"], new, replacement):
                self.assertNotIn(secret, logs.getvalue() + json.dumps(reply))
            self.assertNotEqual(self.ok(lookup, method="GET")["password_generation"], generation)

    def test_customer_password_recovers_an_upstream_error_only_when_new_password_works(self):
        route = "/zhidie/account/password"
        lookup = "/zhidie/admin/users?username=kh1&password_generation=1"
        issued = self.ok("/zhidie/admin/users/reset", {"username": "kh1"})
        body = {"old_password": issued["password"], "new_password": "Replacement2"}
        uid = self.fake.users["kh1"]

        def upstream(method, path, data=None, token=None):
            if path == "/admin/user/changePwd":
                return rdapi_request(method, path, data, token)
            return self.fake.api(method, path, data, token)

        def password_matches(username, password):
            return password == self.fake.passwords[self.fake.users[username]]

        for changed in (False, True):
            with self.subTest(password_was_changed=changed):
                def rejected(request, timeout):
                    if changed:
                        self.fake.passwords[uid] = json.loads(request.data)["password"]
                    return io.BytesIO(b'{"code":101,"message":"operation failed","data":null}')

                with (patch.object(p, "api", side_effect=upstream),
                      patch.object(p.urllib.request, "urlopen", side_effect=rejected),
                      patch.object(p, "verify_customer_password", side_effect=password_matches) as verify):
                    status, response = self.request(route, body, auth="Bearer customer1")
                generation = self.ok(lookup, method="GET")["password_generation"]
                state = self.ok("/zhidie/account/state", method="GET", auth="Bearer customer1")
                self.assertEqual(verify.call_args_list.count(call("kh1", body["new_password"])), 1)
                self.assertEqual(state, {"password_change_required": not changed})
                if changed:
                    self.assertEqual((status, response), (200, {"ok": True}))
                    self.assertTrue(generation)
                    self.assertNotEqual(generation, issued["password_generation"])
                else:
                    self.assertEqual(status, 502)
                    self.assertIn("拒绝修改", response["error"])
                    self.assertEqual(generation, issued["password_generation"])

    def test_customer_password_revokes_grants_when_only_old_password_is_confirmed_invalid(self):
        peer, ref, bearer = "1001", "vm:123", "Bearer customer1"
        host = {"id": peer, "token": self.enroll(peer, ref), "managed_auth": True, "salt": "test-salt"}
        self.assign()
        self.ok("/zhidie/heartbeat", host)
        self.ok("/zhidie/rotated", {**host, "hash": "local-password"})
        proofs = []
        for scope in ({}, {"ref": ref}):
            grant = self.ok("/zhidie/connect/grant", {"id": peer, **scope}, auth=bearer)
            h1 = hashlib.sha256((grant["password"] + host["salt"]).encode()).digest()
            proof = base64.b64encode(hashlib.sha256(h1 + b"challenge").digest()).decode()
            proofs.append({**host, "challenge": "challenge", "proof": proof})

        def upstream(method, path, body=None, token=None):
            if path == "/admin/user/changePwd":
                raise TimeoutError()
            return self.fake.api(method, path, body, token)

        started_at = time.time_ns()
        with (patch.object(p, "api", side_effect=upstream),
              patch.object(p, "verify_customer_password", side_effect=[True, p.PlatformError(502, "offline"), False])):
            self.assertEqual(self.request("/zhidie/account/password",
                                          {"old_password": "Original1", "new_password": "Replacement2"}, auth=bearer)[0], 502)
        self.assertEqual([self.request("/zhidie/connect/verify", proof)[0] for proof in proofs], [403, 403])
        with closing(p.db()) as con:
            state = p.customer_password_state(con, "kh1")
        self.assertGreater(state["changed_at"], started_at)
        self.assertEqual(state["change_required"], 0)

    def test_customer_password_revokes_existing_connection_grants_for_that_account(self):
        issue, verify = "/zhidie/connect/grant", "/zhidie/connect/verify"
        proofs = []
        for peer, ref, username, bearer in (("1001", "vm:123", "kh1", "Bearer customer1"),
                                           ("1002", "vm:124", "kh2", "Bearer customer2")):
            host = {"id": peer, "token": self.enroll(peer, ref), "managed_auth": True, "salt": "test-salt"}
            self.assign(peer, username)
            self.ok("/zhidie/heartbeat", host)
            self.ok("/zhidie/rotated", {**host, "hash": "rotated-local-password"})
            for scope in ({}, {"ref": ref}):
                grant = self.ok(issue, {"id": peer, **scope}, auth=bearer)
                h1 = hashlib.sha256((grant["password"] + host["salt"]).encode()).digest()
                proof = base64.b64encode(hashlib.sha256(h1 + b"challenge").digest()).decode()
                proofs.append({**host, "challenge": "challenge", "proof": proof})

        with patch.object(p, "verify_customer_password", return_value=True):
            self.ok("/zhidie/account/password", {"old_password": "Original1", "new_password": "Replacement2"},
                    auth="Bearer customer1")
        self.assertEqual([self.request(verify, body)[0] for body in proofs], [403, 403, 200, 200])

    def test_customer_password_rejects_a_grant_authenticated_during_the_change(self):
        peer, ref = "1001", "vm:123"
        host = {"id": peer, "token": self.enroll(peer, ref), "managed_auth": True, "salt": "test-salt"}
        self.assign(peer, "kh1")
        self.ok("/zhidie/heartbeat", host)
        self.ok("/zhidie/rotated", {**host, "hash": "rotated-local-password"})
        issue = "/zhidie/connect/grant"
        grant_body = {"id": peer, "ref": ref}
        authenticated, release = threading.Event(), threading.Event()
        authenticate = p.Handler.customer_auth

        def delayed_auth(handler):
            username = authenticate(handler)
            if handler.path == issue:
                authenticated.set()
                if not release.wait(5):
                    raise AssertionError("password change did not finish")
            return username

        with (patch.object(p.Handler, "customer_auth", delayed_auth),
              patch.object(p, "verify_customer_password", return_value=True),
              ThreadPoolExecutor(max_workers=1) as pool):
            attempt = pool.submit(self.request, issue, grant_body, auth="Bearer customer1")
            try:
                self.assertTrue(authenticated.wait(5))
                self.ok("/zhidie/account/password", {"old_password": "Original1", "new_password": "Replacement2"},
                        auth="Bearer customer1")
            finally:
                release.set()
            self.assertEqual(attempt.result(timeout=5)[0], 401)
        self.ok(issue, grant_body, auth="Bearer customer1")

    def test_customer_password_transport_failure_preserves_delivery_generation(self):
        lookup = "/zhidie/admin/users?username=kh1&password_generation=1"
        issued = self.ok("/zhidie/admin/users/reset", {"username": "kh1"})

        def upstream(method, path, body=None, token=None):
            if path == "/admin/user/changePwd":
                return rdapi_request(method, path, body, token)
            return self.fake.api(method, path, body, token)

        for outcome in (p.urllib.error.URLError(ConnectionRefusedError()), TimeoutError(), b"{}"):
            with self.subTest(upstream=type(outcome).__name__):
                def unreliable(request, timeout):
                    if isinstance(outcome, OSError):
                        raise outcome
                    return io.BytesIO(outcome)

                with (patch.object(p, "api", side_effect=upstream),
                      patch.object(p.urllib.request, "urlopen", side_effect=unreliable),
                      patch.object(p, "verify_customer_password", side_effect=lambda _, password: password == issued["password"])):
                    status, _ = self.request("/zhidie/account/password",
                                             {"old_password": issued["password"], "new_password": "Replacement2"},
                                             auth="Bearer customer1")
                self.assertEqual(self.ok(lookup, method="GET")["password_generation"], issued["password_generation"])
                self.assertEqual(status, 502)

    def test_initial_and_reset_passwords_block_customer_connections_until_changed(self):
        users, state = "/zhidie/admin/users", "/zhidie/account/state"
        issue, redeem, lan = "/zhidie/connect/grant", "/zhidie/go/redeem", "/zhidie/lan/join"
        bearer = "Bearer customer1"
        blocked = (403, {"error": "请先修改初始密码", "code": "password_change_required"})
        created = self.ok(users, {"username": "firstcustomer"})
        self.assertEqual(self.request(state, method="GET")[0], 401)
        with patch.object(p, "rdapi_username", return_value="firstcustomer"):
            self.assertEqual(self.ok(state, method="GET", auth=bearer), {"password_change_required": True})
        self.assertTrue(created["password"])
        host = {"id": "1001", "token": self.enroll(), "managed_auth": True, "salt": "test-salt"}
        self.assign()
        self.ok("/zhidie/heartbeat", host)
        self.ok("/zhidie/rotated", {**host, "hash": "rotated-local-password"})
        ticket = {"t": self.ticket()["ticket"]}
        self.ok("/zhidie/heartbeat", host)
        reset = self.ok(users + "/reset", {"username": "kh1"})
        self.assertEqual(self.ok(state, method="GET", auth=bearer), {"password_change_required": True})
        self.assertEqual(self.request(issue, {"id": "1001"}, auth=bearer), blocked)
        self.assertEqual(self.request(lan, {}, auth=bearer), blocked)
        self.assertEqual(self.request(redeem, ticket), blocked)
        with (patch.object(p, "rdapi_username", return_value="zhidie-staff"),
              patch.object(p, "staff_roles", return_value={"zhidie-staff": "support"})):
            self.ok(issue, {"id": "1001", "consent": True}, auth="Bearer staff")
        with patch.object(p, "verify_customer_password", return_value=True):
            self.ok("/zhidie/account/password", {"old_password": reset["password"], "new_password": "Replacement2"},
                    auth=bearer)
        self.assertEqual(self.ok(state, method="GET", auth=bearer), {"password_change_required": False})
        self.ok(issue, {"id": "1001"}, auth=bearer)
        self.ok(redeem, ticket)
        self.ok(lan, {"hostname": "customer-pc"}, auth=bearer)

    def test_previous_program_can_record_a_password_reset_after_schema_upgrade(self):
        # Reproduce the three-column schema from the round-seven candidate.
        with p.closing(sqlite3.connect(p.DB)) as con, con:
            con.execute("ALTER TABLE customer_password_completions ADD COLUMN generation TEXT NOT NULL DEFAULT ''")
            con.execute("INSERT INTO customer_password_completions VALUES ('kh1', ?, 'previous-generation')",
                        (self.fake.users["kh1"],))
        route = "/zhidie/admin/users?username=kh1&password_generation=1"
        self.assertEqual(self.ok(route, method="GET")["password_generation"], "previous-generation")
        # The previous program uses this positional INSERT after changing the RustDesk password.
        with p.closing(sqlite3.connect(p.DB)) as con, con:
            con.execute("INSERT OR REPLACE INTO customer_password_completions VALUES (?, ?)",
                        ("kh1", self.fake.users["kh1"]))
        self.assertIsNone(self.ok(route, method="GET")["password_generation"])

    def test_round5_failed_first_password_is_set_on_provisioning_retry(self):
        route = "/zhidie/admin/users"
        payload = {"username": "kh123", "note": "客户#123", "require_password": True}
        self.fake.fail_password_change = True
        self.assertEqual(self.request(route, payload)[0], 500)
        self.fake.fail_password_change = False
        uid = self.fake.users["kh123"]
        self.assertNotIn(uid, self.fake.passwords)
        self.assertEqual(self.request(route, {**payload, "note": "another customer"})[0], 409)
        result = self.ok(route, payload)
        self.assertEqual(result.get("username"), "kh123")
        self.assertTrue(result.get("password"))
        self.assertEqual(result["password"], self.fake.passwords[uid])
        self.assertEqual(sum(call[1] == "/admin/user/create" for call in self.fake.calls), 1)

    def test_first_password_retry_cannot_reset_provisioned_or_legacy_account(self):
        route = "/zhidie/admin/users"
        payload = {"username": "kh123", "note": "客户#123", "require_password": True}
        issued = self.ok(route, payload)["password"]
        legacy = {**payload, "username": "kh1", "note": "客户#1"}
        self.fake.user_remarks["kh1"] = "客户#1"
        self.fake.passwords[self.fake.users["kh1"]] = "legacy-test-password"
        for request, password in ((payload, issued), (legacy, "legacy-test-password")):
            with self.subTest(username=request["username"]):
                self.assertEqual(self.request(route, request)[0], 409)
                self.assertEqual(self.fake.passwords[self.fake.users[request["username"]]], password)

    def test_lost_first_password_response_can_be_recovered_by_ownership_lookup(self):
        route = "/zhidie/admin/users"
        payload = {"username": "kh123", "note": "客服台客户#123", "require_password": True}
        issued = self.ok(route, payload)["password"]
        self.assertEqual(self.request(route, payload)[0], 409)
        for username, note, owned in (("kh123", payload["note"], True),
                                      ("kh123", "客服台客户#456", False), ("missing", payload["note"], False)):
            with self.subTest(username=username, owned=owned):
                lookup = self.ok(route + "?" + p.urlencode({"username": username, "note": note}), method="GET")
                self.assertIs(lookup["owned"], owned)
                self.assertIs(lookup["password_set"], owned)
                self.assertNotIn("note", lookup)
                self.assertNotIn("password", lookup)
        self.assertEqual(self.fake.passwords[self.fake.users["kh123"]], issued)

    def test_customer_created_before_pending_record_is_not_reported_as_password_set(self):
        route = "/zhidie/admin/users"
        payload = {"username": "kh123", "note": "客服台客户#123", "require_password": True}
        query = route + "?" + p.urlencode({k: payload[k] for k in ("username", "note")})
        with patch.object(p, "user_id", side_effect=p.PlatformError(503, "simulated create interruption")):
            self.assertEqual(self.request(route, payload)[0], 503)
        self.assertEqual(self.request(route, payload)[0], 409)
        self.assertEqual(self.ok(query, method="GET"),
                         {"exists": True, "devices": [], "owned": True, "password_set": False})
        self.assertNotIn(self.fake.users["kh123"], self.fake.passwords)
        self.ok(route + "/reset", {"username": "kh123"})
        self.assertIs(self.ok(query, method="GET")["password_set"], True)

    def test_staff_account_create_change_password_and_role(self):
        route = "/zhidie/admin/staff/account"
        lookup = route + "?owner=alice"
        payload = {"owner": "alice", "username": "Agent_1", "password": "a" * 31 + "1", "role": "support"}
        self.ops.write_text(self.ops.read_text() + 'RDAPI_STAFF_GROUP_ID=7\n'
                            'RDAPI_STAFF_ROLES={"agent_1":"admin","oldagent":"support"}\n', encoding="utf-8")
        self.assertEqual(self.request(route, payload, auth="Bearer wrong")[0], 403)
        self.assertEqual(self.request(lookup, method="GET", ip="192.0.2.2")[0], 403)
        self.assertEqual(self.ok(lookup, method="GET"), {"account": None})
        self.assertEqual(self.ok("/zhidie/admin/staff/sync", {"owner": "alice", "role": None, "disabled": True}),
                         {"ok": True, "account": None})
        self.assertEqual(self.ok(route, payload), {"username": "agent_1", "role": "support", "created": True})
        uid = self.fake.users["agent_1"]
        self.assertEqual((self.fake.user_groups["agent_1"], self.fake.user_remarks["agent_1"],
                          self.fake.user_status["agent_1"]), (7, "staff:alice", 1))
        self.assertEqual(self.fake.passwords[uid], payload["password"])
        self.assertEqual(p.staff_roles(), {"agent_1": "support", "oldagent": "support"})
        self.assertEqual(self.ok(route, {**payload, "password": " Changed2 ", "role": "admin"}),
                         {"username": "agent_1", "role": "admin", "created": False})
        self.assertEqual(self.fake.passwords[uid], " Changed2 ")
        self.assertEqual(self.ok(lookup, method="GET"), {"username": "agent_1", "role": "admin", "disabled": False})
        self.ok("/zhidie/heartbeat", {"id": "1001", "token": self.enroll(ref="host:123"), "managed_auth": True})
        p.run_sync_jobs()
        self.book("agent_1")
        self.assertEqual(self.ok("/zhidie/admin/staff/sync", {"owner": "alice", "role": "support", "disabled": False}),
                         {"ok": True, "account": {"username": "agent_1", "role": "support", "disabled": False}})
        self.assertEqual(p.staff_roles()["agent_1"], "support")
        self.assertTrue(p.device_view(p.get_device("1001"))["sync"]["pending"])
        with patch.object(p, "rdapi_username", return_value="agent_1"):
            self.assertEqual(self.request("/zhidie/connect/grant", {"id": "1001"}, auth="Bearer staff")[0], 403)

    def test_staff_account_rejects_reserved_invalid_and_occupied_names(self):
        route = "/zhidie/admin/staff/account"
        payload = {"owner": "alice", "username": "agent1", "password": "Example1", "role": "support"}
        self.ops.write_text(self.ops.read_text() + "RDAPI_STAFF_USER=shared-agent\n", encoding="utf-8")
        self.fake.users["CustomerAlias"] = 8
        for username in ("KhRange", "trial-1", "ADMIN", "OPS", "Shared-Agent", "Zhidie-ops", "2bad", "a b", "ab"):
            with self.subTest(username=username):
                self.assertEqual(self.request(route, {**payload, "username": username})[0], 400)
        for password in ("Abcd123", "a" * 32 + "1", "onlyletters", "01234567"):
            with self.subTest(password_length=len(password)):
                self.assertEqual(self.request(route, {**payload, "password": password})[0], 400)
        self.assertEqual(self.request(route, {**payload, "role": "owner"})[0], 400)
        self.assertEqual(self.request(route, {**payload, "username": "customeralias"}),
                         (409, {"error": "账号名已被占用"}))
        self.ok(route, payload)
        self.assertEqual(self.request(route, {**payload, "username": "agent2"}),
                         (409, {"error": "你已有知迭账号 agent1"}))
        self.assertEqual(self.request(route, {**payload, "owner": "bob", "username": "AGENT1"}),
                         (409, {"error": "账号名已被占用"}))

    def test_staff_upstream_replacement_cannot_use_an_existing_binding(self):
        route = "/zhidie/admin/staff/account"
        payload = {"owner": "alice", "username": "agent1", "password": "Example1", "role": "admin"}
        self.ok(route, payload)
        host = {"id": "1001", "token": self.enroll(ref="host:123"), "managed_auth": True, "salt": "test-salt"}
        self.ok("/zhidie/heartbeat", host)
        grant_route = "/zhidie/connect/grant"
        with patch.object(p, "rdapi_username", return_value="agent1"):
            grant = self.ok(grant_route, {"id": host["id"]}, auth="Bearer staff")
            h1 = hashlib.sha256((grant["password"] + host["salt"]).encode()).digest()
            proof = base64.b64encode(hashlib.sha256(h1 + b"challenge").digest()).decode()
            verify = {**host, "challenge": "challenge", "proof": proof}
            session = self.ok("/zhidie/connect/verify", verify)["session"]
            self.fake.users["agent1"] += 10  # New upstream identity, even if the remark was copied.
            self.assertEqual(self.request(grant_route, {"id": host["id"]}, auth="Bearer staff")[0], 403)
            self.assertEqual(self.request("/zhidie/connect/session", {**host, "session": session})[0], 403)
            self.assertEqual(self.request("/zhidie/connect/verify", verify)[0], 403)
        self.assertEqual(self.request(route, payload)[0], 409)

    def test_staff_account_rejects_names_in_platform_customer_records(self):
        self.enroll()
        now = time.time()
        with closing(p.db()) as con, con:
            con.executemany("""INSERT INTO devices(id, customer, lease_until, revoked) VALUES (?,?,?,?)""", (
                ("1002", "activecustomer", now + 3600, 0),
                ("1003", "expiredcustomer", now - 3600, 0),
                ("1004", "RevokedCustomer", now + 3600, 1),
                ("1005", "kh1", now - 3600, 1),
            ))
            con.execute("INSERT INTO pending_customer_passwords VALUES ('pendingcustomer', 21)")
            con.execute("INSERT INTO customer_password_completions VALUES ('pastcustomer', 22)")
            con.execute("INSERT INTO customer_password_generations VALUES ('resetcustomer', 'receipt')")
            con.execute("""INSERT INTO privacy_sessions VALUES
                ('1001', 'old-lease', 'historycustomer', 'old-session', '2222', 'customer', 'customer', '', 1, 2)""")
        p.enqueue_sync("1001", "ab_drop", "dropcustomer")
        route = "/zhidie/admin/staff/account"
        for name in ("activecustomer", "expiredcustomer", "revokedcustomer", "kh1", "pendingcustomer", "pastcustomer",
                     "resetcustomer", "historycustomer", "dropcustomer"):
            with self.subTest(username=name):
                payload = {"owner": name, "username": name, "password": "Example1", "role": "admin"}
                self.assertEqual(self.request(route, payload), (409, {"error": "账号名已被占用"}))

    def staff_connection_requests(self, host):
        requests = []
        with patch.object(p, "rdapi_username", return_value="agent1"):
            for scope in ({}, {"ref": "vm:123"}):
                grant = self.ok("/zhidie/connect/grant", {"id": host["id"], **scope}, auth="Bearer staff")
                h1 = hashlib.sha256((grant["password"] + host["salt"]).encode()).digest()
                proof = base64.b64encode(hashlib.sha256(h1 + b"challenge").digest()).decode()
                requests.append({**host, "challenge": "challenge", "proof": proof})
        session = self.ok("/zhidie/connect/verify", requests[0])["session"]
        return requests, {**host, "session": session}

    def test_staff_account_recreation_revokes_legacy_sessions_and_grants(self):
        route = "/zhidie/admin/staff/account"
        payload = {"owner": "alice", "username": "agent1", "password": "Example1", "role": "admin"}
        self.ops.write_text(self.ops.read_text() + 'RDAPI_STAFF_ROLES={"agent1":"admin"}\n', encoding="utf-8")
        self.fake.users["agent1"] = 42
        host = {"id": "1001", "token": self.enroll(), "managed_auth": True, "salt": "test-salt"}
        self.ok("/zhidie/heartbeat", host)
        grants, session = self.staff_connection_requests(host)
        del self.fake.users["agent1"]
        self.assertTrue(self.ok(route, payload)["created"])
        self.assertNotEqual(self.fake.users["agent1"], 42)
        self.assertEqual([self.request("/zhidie/connect/verify", grant)[0] for grant in grants], [403, 403])
        self.assertEqual(self.request("/zhidie/connect/session", session)[0], 403)

    def test_staff_account_password_change_disconnects_open_sessions_and_revokes_grants(self):
        route = "/zhidie/admin/staff/account"
        payload = {"owner": "alice", "username": "agent1", "password": "Example1", "role": "admin"}
        self.ok(route, payload)
        host = {"id": "1001", "token": self.enroll(), "managed_auth": True, "salt": "test-salt"}
        self.ok("/zhidie/heartbeat", host)
        grants, session = self.staff_connection_requests(host)
        self.ok("/zhidie/connect/session", session)
        with patch.object(self.fake, "fail_password_change", True):
            self.assertEqual(self.request(route, {**payload, "password": "Changed2"})[0], 502)
        self.ok("/zhidie/connect/session", session)
        self.assertFalse(self.ok(route, {**payload, "password": "Changed2"})["created"])
        self.assertEqual(self.request("/zhidie/connect/session", session)[0], 403)
        self.assertEqual([self.request("/zhidie/connect/verify", grant)[0] for grant in grants], [403, 403])
        self.staff_connection_requests(host)

    def test_staff_account_creation_allows_immediate_uu_and_zhidie_delivery(self):
        for peer, ref in (("1001", "vm:123"), ("1002", "vm:124")):
            self.ok("/zhidie/heartbeat", {"id": peer, "token": self.enroll(peer, ref=ref), "managed_auth": True})
        p.run_sync_jobs()
        self.ok("/zhidie/admin/staff/account", {"owner": "alice", "username": "agent1",
                "password": "Example1", "role": "support"})
        for endpoint, payload in (
                ("device/uu-handover", {"id": "1001", "ref": "vm:123"}),
                ("device/state", {"id": "1002", "ref": "vm:124", "state": "assigned", "customer": "kh1",
                                  "until": time.time() + 3600})):
            with self.subTest(endpoint=endpoint):
                self.ok("/zhidie/admin/" + endpoint, payload)

    def test_staff_account_disable_revokes_grants_sessions_and_address_book_entries(self):
        route = "/zhidie/admin/staff/account"
        sync = "/zhidie/admin/staff/sync"
        grant_route, verify_route = "/zhidie/connect/grant", "/zhidie/connect/verify"
        payload = {"owner": "alice", "username": "agent1", "password": "Example1", "role": "support"}
        host = {"id": "1001", "token": self.enroll(), "managed_auth": True, "salt": "test-salt"}
        self.assign()
        self.ok("/zhidie/heartbeat", host)
        self.ok("/zhidie/rotated", {**host, "hash": "assigned-hash"})
        p.run_sync_jobs()
        customer_row = self.book("kh1").copy()

        def proof_for(body):
            grant = self.ok(grant_route, body, auth="Bearer staff")
            h1 = hashlib.sha256((grant["password"] + host["salt"]).encode()).digest()
            proof = base64.b64encode(hashlib.sha256(h1 + b"challenge").digest()).decode()
            return {**host, "challenge": "challenge", "proof": proof}

        self.ok(route, payload)
        def lose_create_response(method, path, body=None, token=None):
            result = self.fake.api(method, path, body, token)
            if path == "/admin/address_book/create":
                raise TimeoutError()
            return result

        with patch.object(p, "api", side_effect=lose_create_response):
            p.run_sync_jobs()
        self.assertEqual(self.book("agent1")["hash"], "")
        p.run_sync_jobs(now=time.time() + 11)
        self.assertEqual(self.book("agent1")["tags"], customer_row["tags"][1:])
        personal_row = {**self.book("agent1"), "row_id": 1000, "collection_id": 42, "alias": "个人收藏",
                        "tags": ["个人标签"], "hash": "personal-hash"}
        self.fake.rows.append(personal_row.copy())
        self.ops.write_text(self.ops.read_text() + 'RDAPI_STAFF_ROLES={"agent1":"admin"}\n', encoding="utf-8")
        with patch.object(p, "rdapi_username", return_value="agent1"):
            request = {"id": "1001", "consent": True}
            ordinary = proof_for(request)
            slot = proof_for({**request, "ref": "vm:123"})
            session = {**host, "session": self.ok(verify_route, ordinary)["session"]}
            self.ok("/zhidie/connect/session", session)
            disabled = {"username": "agent1", "role": None, "disabled": True}
            self.assertEqual(self.ok(sync, {"owner": "alice", "role": None, "disabled": False}),
                             {"ok": True, "account": disabled})
            self.assertEqual(self.fake.user_status["agent1"], 0)
            self.assertNotIn("agent1", p.staff_roles())
            self.assertEqual(self.ok(route + "?owner=alice", method="GET"), disabled)
            self.assertEqual(self.request(grant_route, request, auth="Bearer staff")[0], 403)
            self.assertEqual(self.request("/zhidie/connect/session", session)[0], 403)

            p.run_sync_jobs()
            self.assertEqual(self.fake.rows, [customer_row, personal_row])
            self.assertFalse(self.ok(route, {**payload, "password": "Example2"})["created"])
            self.assertEqual(self.fake.user_status["agent1"], 1)
            self.assertEqual(self.request(verify_route, ordinary)[0], 403)
            self.assertEqual(self.request(verify_route, slot)[0], 403)
            self.assertEqual(self.request("/zhidie/connect/session", session)[0], 403)
            self.assertIn("session", self.ok(verify_route, proof_for(request)))
            p.run_sync_jobs()
            self.assertIn(personal_row, self.fake.rows)
            self.assertEqual(len([r for r in self.fake.rows if r["user_id"] == personal_row["user_id"]]), 2)

        def ignore_zero_status(method, path, body=None, token=None):
            if path == "/admin/user/update" and body["status"] == 0:
                return None
            return self.fake.api(method, path, body, token)

        with patch.object(p, "api", side_effect=ignore_zero_status):
            self.assertEqual(self.ok(sync, {"owner": "alice", "role": "admin", "disabled": True}),
                             {"ok": True, "account": disabled})
        self.assertEqual(self.fake.user_status["agent1"], 2)

    def test_staff_password_failure_is_private_and_retryable(self):
        route = "/zhidie/admin/staff/account"
        password = "SensitivePassword42"
        payload = {"owner": "alice", "username": "agent1", "password": password, "role": "support"}

        def api(method, path, body=None, token=None):
            if path == "/admin/user/changePwd":
                raise p.PlatformError(500, password, upstream={"password": password})
            return self.fake.api(method, path, body, token)

        handler = p.Handler.__new__(p.Handler)
        handler.path = route + "?password=" + password
        handler.requestline = "POST " + handler.path + " HTTP/1.1"
        handler.headers = Message()
        with redirect_stderr(io.StringIO()) as logs, patch.object(p, "api", side_effect=api):
            status, error = self.request(handler.path, payload)
            handler.log_error("code %d, message %s", 400, password)
        self.assertEqual(status, 502)
        self.assertNotIn(password, json.dumps(error))
        self.assertNotIn(password, logs.getvalue())
        self.assertNotIn(password.encode(), Path(p.DB).read_bytes())
        self.assertNotIn("agent1", p.staff_roles())
        self.assertEqual(self.ok(route + "?owner=alice", method="GET"),
                         {"username": "agent1", "role": None, "disabled": False, "pending": True})
        pending = self.ok("/zhidie/admin/staff/sync", {"owner": "alice", "role": "admin", "disabled": False})
        self.assertEqual(pending, {"ok": True, "account": {"username": "agent1", "role": None, "disabled": True}})
        self.assertEqual(self.ok(route, {**payload, "password": "Example2"}),
                         {"username": "agent1", "role": "support", "created": False})

    def test_staff_disable_after_lost_password_response(self):
        route = "/zhidie/admin/staff/account"
        payload = {"owner": "alice", "username": "agent1", "password": "Example1", "role": "support"}

        def lose_password_response(method, path, body=None, token=None):
            result = self.fake.api(method, path, body, token)
            if path == "/admin/user/changePwd":
                raise TimeoutError()
            return result

        with patch.object(p, "api", side_effect=lose_password_response):
            self.assertEqual(self.request(route, payload)[0], 502)
        self.assertEqual(self.fake.passwords[self.fake.users["agent1"]], payload["password"])
        self.assertEqual(self.fake.user_status["agent1"], 1)
        query = route + "?owner=alice"
        self.assertEqual(self.ok(query, method="GET"),
                         {"username": "agent1", "role": None, "disabled": False, "pending": True})
        disabled = {"username": "agent1", "role": None, "disabled": True}
        self.assertEqual(self.ok("/zhidie/admin/staff/sync", {"owner": "alice", "disabled": True}),
                         {"ok": True, "account": disabled})
        self.assertEqual(self.fake.user_status["agent1"], 0)
        self.assertEqual(self.ok(query, method="GET"), disabled)

    def test_staff_disable_clears_pending_binding_if_upstream_user_is_missing(self):
        route = "/zhidie/admin/staff/account"
        payload = {"owner": "alice", "username": "agent1", "password": "Example1", "role": "support"}
        with patch.object(self.fake, "fail_password_change", True):
            self.assertEqual(self.request(route, payload)[0], 502)
        del self.fake.users["agent1"]
        self.assertEqual(self.ok("/zhidie/admin/staff/sync", {"owner": "alice", "disabled": True}),
                         {"ok": True, "account": None})
        self.assertEqual(self.ok(route + "?owner=alice", method="GET"), {"account": None})
        self.assertTrue(self.ok(route, {**payload, "username": "agent2"})["created"])

    def test_staff_account_create_rejection_allows_a_different_name(self):
        route = "/zhidie/admin/staff/account"
        payload = {"owner": "alice", "username": "agent1", "password": "Example1", "role": "admin"}

        def reject_create(method, path, body=None, token=None):
            if path == "/admin/user/create":
                raise RuntimeError("upstream refused to create account")
            return self.fake.api(method, path, body, token)

        with patch.object(p, "api", side_effect=reject_create):
            self.assertEqual(self.request(route, payload)[0], 502)
        self.assertNotIn("agent1", self.fake.users)
        self.assertEqual(self.ok(route + "?owner=alice", method="GET"), {"account": None})
        self.assertTrue(self.ok(route, {**payload, "username": "agent2"})["created"])

    def test_staff_account_create_timeout_keeps_the_original_name_reserved(self):
        route = "/zhidie/admin/staff/account"
        payload = {"owner": "alice", "username": "agent1", "password": "Example1", "role": "admin"}

        def lose_create_response(method, path, body=None, token=None):
            result = self.fake.api(method, path, body, token)
            if path == "/admin/user/create":
                raise TimeoutError()
            return result

        with patch.object(p, "api", side_effect=lose_create_response):
            self.assertEqual(self.request(route, payload)[0], 502)
        self.assertEqual(self.request(route, {**payload, "username": "agent2"})[0], 409)
        self.assertFalse(self.ok(route, payload)["created"])

    def test_staff_missing_is_quiet_and_custom_staff_user_is_supported(self):
        del self.fake.users["zhidie-staff"]
        self.enroll()
        p.run_sync_jobs()
        self.assertEqual(self.fake.rows, [])
        self.assign()
        p.run_sync_jobs()
        self.assertEqual(len(self.fake.rows), 1)
        self.fake.users["support-team"] = 8
        self.ops.write_text(self.ops.read_text() + "RDAPI_STAFF_USER=support-team\n", encoding="utf-8")
        p.enqueue_sync("1001", "ab")
        p.run_sync_jobs()
        self.assertEqual(self.book("support-team")["hash"], "")

    def test_cli_commands_and_date_default_are_preserved(self):
        self.enroll()
        self.enroll("1002")
        with redirect_stdout(io.StringIO()) as output:
            p.cmd_assign(argparse.Namespace(peer_id="1001", username="kh1", expire="2026-12-31", until=None))
            self.assertFalse(p.device_view(p.get_device("1001"))["sync"]["pending"])
            self.assertTrue(p.device_view(p.get_device("1002"))["sync"]["pending"])
            self.assertEqual(self.book("kh1")["hash"], "")
            p.cmd_devices(None)
            p.cmd_lan(None)
            p.cmd_new_code(argparse.Namespace(uses=1, hours=24))
        expected = datetime.datetime(2027, 1, 1, tzinfo=datetime.timezone(datetime.timedelta(hours=8))).timestamp()
        self.assertEqual(p.get_device("1001")["lease_until"], expected)
        self.assertIn("1001", output.getvalue())
        with redirect_stdout(io.StringIO()):
            p.cmd_assign(argparse.Namespace(peer_id="1001", username="kh1", expire="", until=0))
            p._end(argparse.Namespace(peer_id="1001"), False)
            self.assertFalse(p.device_view(p.get_device("1001"))["sync"]["pending"])
            self.assertEqual(self.book("kh1")["tags"], ["已到期"])
            p._end(argparse.Namespace(peer_id="1001"), True)
            self.assertFalse(p.device_view(p.get_device("1001"))["sync"]["pending"])
            self.assertFalse(any(r["user_id"] == 1 for r in self.fake.rows))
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
