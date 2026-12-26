"""A paired phone reads usage, the profile and sign-ins, and changes nothing (#14339).

What: a live MobileServer over one fake local service that stands for both the chat server
and the console; it records every request and answers from ``Local.replies``.
Run: ``python3 -B -m unittest -v test_phone_reads`` from this directory.
"""

import copy
import io
import json
import time
import unittest
from unittest import mock

import access_log
import gateway
import mobile_gateway
import phone_reads
import test_mobile_gateway as harness
from test_phone_owner import PhoneCase, spellings

USAGE = "/api/usage"
CONFIG = "/api/console/assistants/"
PROFILE = CONFIG + "settings/profile"
SIGN_INS = CONFIG + "writer/sign-ins"
ZONE = "America/New_York"
BODY = json.dumps({"zone": ZONE}).encode()
READS = [("POST", USAGE, BODY), ("GET", PROFILE, b""), ("GET", SIGN_INS, b"")]
UPSTREAM_USAGE = "/api/usage?zone=America%2FNew_York"
# The domain as a Host header spells it, from the gateway's own pattern.
FUNNEL_NAME = "mac.sample." + phone_reads.FUNNEL_DOMAIN.replace("\\", "")
SECRET = "PRIVATE-c0ffee-/Users/someone/keys"

ANSWERS = {
    USAGE: {"zone": ZONE, "assistants": {"writer": "Writer"}, "missing": ["izzie"], "excluded": 1, "unmetered": 2,
            "rows": [{"day": "2026-12-25", "assistant": "writer", "thread": "thr_1", "title": "Notes",
                      "requests": 3, "tokens": 40, "nanos": 5, "unpriced": 0}]},
    PROFILE: {"name": "Pat", "email": "pat@example.com", "timezone": ZONE, "location": None,
              "preferred_model": "m", "created_at": "2026-01-01T00:00:00Z"},
    SIGN_INS: {"instance": "writer", "accounts": [
        {"provider": "gworkspace", "identity": "work", "state": "signed_in", "cause": None},
        {"provider": "slack", "identity": "team", "state": "sign_in_needed",
         "cause": "Sign in to this account on your Mac."},
        {"provider": "slack", "identity": "old", "state": "unavailable", "cause": "Check this account on your Mac."}]},
}


def upstream_answer(path):
    """What the service sends for ``path``: the phone's fields plus fields it must not get."""
    data = copy.deepcopy(ANSWERS[path])
    data["token"] = SECRET
    if path == USAGE:
        data["rows"][0]["path"] = SECRET
    elif path == PROFILE:
        data["revision"] = SECRET
    else:
        for row in data["accounts"]:
            row["credential_ref"] = SECRET
            row["cause"] = SECRET if row["cause"] else None
    return data


class Local(harness.Upstream):
    """Fake chat server and console: ``replies`` maps a path to (status, bytes, extra headers)."""

    seen, replies, hook = [], {}, None

    def do_GET(self):
        Local.seen.append((self.command, self.path, dict(self.headers.items())))
        if Local.hook:
            Local.hook()
        status, body, extra = Local.replies.get(self.path, (404, b"{}", {}))
        self.send_response(status)
        for name, value in {"Content-Type": "application/json", "Content-Length": str(len(body)), **extra}.items():
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(body)

    do_POST = do_PUT = do_PATCH = do_DELETE = do_GET


class ReadCase(PhoneCase):
    def setUp(self):
        with mock.patch("test_phone_owner.Recording", Local):
            super().setUp()
        Local.seen, Local.hook, Local.replies = [], None, {}
        self.origin = f"http://127.0.0.1:{self.backend.server_port}"
        self.reply("/api/assistants", {"backend": "console " + self.origin})
        for path in ANSWERS:
            self.answer_with(path, upstream_answer(path))

    def reply(self, path, data, status=200, headers=None):
        body = data if isinstance(data, bytes) else json.dumps(data).encode()
        Local.replies[path] = (status, body, headers or {})

    def answer_with(self, path, data, status=200, headers=None):
        self.reply(UPSTREAM_USAGE if path == USAGE else path, data, status, headers)

    def read(self, method, path, body=b"", extra=None):
        status, received = self.signed(method, path, body, extra)
        return status, received, received.split("\n", 2)[2]

    def assert_refused(self, received, status, *wanted):
        self.assertIn(status, wanted)
        for word in (SECRET, "Pat", "gworkspace", "Notes", "Traceback"):
            self.assertNotIn(word, received)


class AllowedTests(ReadCase):
    def test_each_read_returns_exactly_the_named_fields(self):
        for method, path, body in READS:
            with self.subTest(path=path):
                status, received, text = self.read(method, path, body)
                self.assertEqual((status, json.loads(text)), (200, ANSWERS[path]))
                self.assertNotIn(SECRET, received)
                self.assertIn("no-store", received)

    def test_the_upstream_request_is_a_fixed_get(self):
        extra = {"Accept": SECRET, "X-TA-Owner-Token": SECRET, "X-Instance": SECRET, "Cookie": SECRET}
        for method, path, body in READS:
            with self.subTest(path=path):
                Local.seen.clear()
                self.assertEqual(self.read(method, path, body, extra)[0], 200)
                last_method, last_path, headers = Local.seen[-1]
                self.assertEqual((last_method, last_path), ("GET", UPSTREAM_USAGE if path == USAGE else path))
                self.assertEqual({k: v for k, v in headers.items() if k not in ("Host", "Accept-Encoding")},
                                 {"Accept": "application/json", **({} if path == USAGE else {"Origin": self.origin})})
                self.assertEqual([seen[1] for seen in Local.seen[:-1]], [] if path == USAGE else ["/api/assistants"])

    def test_an_older_usage_answer_has_no_unmetered_count(self):
        data = upstream_answer(USAGE)
        del data["unmetered"]
        self.answer_with(USAGE, data)
        status, _, text = self.read("POST", USAGE, BODY)
        self.assertEqual(status, 200)
        self.assertNotIn("unmetered", json.loads(text))

    def test_the_funnel_host_is_accepted(self):
        for host in (FUNNEL_NAME + ":8443", FUNNEL_NAME, "localhost:47620"):
            with self.subTest(host=host):
                self.assertEqual(self.read("GET", PROFILE, extra={"Host": host})[0], 200)


class RefusalTests(ReadCase):
    def test_no_valid_session_signature_or_address_reads_nothing(self):
        for method, path, body in READS:
            good = self.headers(self.session, path, method, body)
            cases = {
                "no headers": ({}, 401),
                "owner header only": ({"X-TA-Owner-Token": harness.OWNER_TOKEN}, 401),
                "no signature": ({k: v for k, v in good.items() if k != "X-TA-Signature"}, 401),
                "no nonce": ({k: v for k, v in good.items() if k != "X-TA-Nonce"}, 401),
                "unknown session": ({**good, "X-TA-Session": "0" * 64}, 401),
                "malformed session": ({**good, "X-TA-Session": "x"}, 401),
                "signature of another path": ({**good, "X-TA-Signature": self.headers(
                    self.session, "/api/threads", method, body)["X-TA-Signature"]}, 401),
                "signature of another body": (self.headers(self.session, path, method, b"other"), 401),
                "foreign host": ({**good, "Host": "example.test"}, 403),
                "host with a trusted prefix": ({**good, "Host": FUNNEL_NAME + ".example.test"}, 403),
                "foreign origin": ({**good, "Origin": "https://example.test"}, 403),
                "console origin": ({**good, "Origin": self.origin}, 403),
                "null origin": ({**good, "Origin": "null"}, 403),
            }
            for name, (headers, wanted) in cases.items():
                with self.subTest(path=path, case=name):
                    status, received = self.send(method, path, body, headers)
                    self.assert_refused(received, status, wanted)
        self.assertEqual(Local.seen, [])

    def test_replayed_expired_retired_and_revoked_sessions_read_nothing(self):
        for method, path, body in READS:
            headers = self.headers(self.session, path, method, body)
            self.assertEqual(self.send(method, path, body, headers)[0], 200)
            self.assertEqual(self.send(method, path, body, headers)[0], 409)
        Local.seen.clear()
        old, self.session = self.session, self.unlock()  # a new sign-in retires the old session
        for name, change in (
                ("retired", lambda row: None),
                ("expired", lambda row: row.update(expires=time.monotonic() - 1)),
                ("past the sign-in cap", lambda row: row.update(signed_in_at=(0.0, 0.0)))):
            handle = old if name == "retired" else self.session
            row = self.server.sessions.sessions[handle]
            kept = dict(row)
            change(row)
            for method, path, body in READS:
                with self.subTest(path=path, case=name):
                    status, received = self.send(method, path, body, self.headers(handle, path, method, body))
                    self.assert_refused(received, status, 401)
            row.update(kept)
        self.assertEqual(self.read("GET", PROFILE)[0], 200)
        Local.seen.clear()
        self.assertTrue(self.store.revoke(self.store.devices()[0]["id"]))
        for method, path, body in READS:
            with self.subTest(path=path, case="revoked"):
                status, received, _ = self.read(method, path, body)
                self.assert_refused(received, status, 401)
        self.assertEqual(Local.seen, [])

    def test_a_device_revoked_during_the_read_gets_no_data(self):
        device = self.store.devices()[0]["id"]
        # The periodic check would also cut the connection; stop it so this proves the check in serve.
        with mock.patch.object(mobile_gateway.MobileServer, "service_actions"):
            Local.hook = lambda: self.store.revoke(device)
            status, received, _ = self.read("GET", PROFILE)
        self.assertTrue(Local.seen)
        self.assert_refused(received, status, 401)

    def test_every_write_method_and_other_path_is_refused(self):
        self.grant_workspace(True)
        others = [CONFIG + leaf for leaf in (
            "settings/projects", "settings/sign-ins", "settings", "writer/project", "writer/search-indexes",
            "writer/skills", "writer/hooks", "writer/memory", "writer/channels", "writer/connectors",
            "writer/instructions", "writer/profile", "writer", "a/b/sign-ins", "a.b/sign-ins",
            "x" * 65 + "/sign-ins", "wr%69ter/sign-ins", "writer/sign%2Dins", "../sign-ins")]
        allowed = {(method, path) for method, path, _ in READS}
        for exact in [USAGE, PROFILE, SIGN_INS, *others]:
            paths = spellings(exact) + [exact + "?", exact + "?zone=UTC", exact + "#x", exact + "/x", exact + "%0a",
                                        exact.upper(), exact[:-1]] if exact not in others else [exact]
            for path in paths:
                for method in ("GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"):
                    if (method, path) in allowed:
                        continue
                    with self.subTest(method=method, path=path):
                        body = BODY if method != "GET" else b""
                        status, received, _ = self.read(method, path, body)
                        self.assert_refused(received, status, 404 if method in ("GET", "POST", "PUT", "PATCH") else 501)
        self.assertEqual(Local.seen, [])

    def test_a_folded_double_slash_is_refused_even_when_signed_as_the_folded_path(self):
        for method, path, body in READS:
            with self.subTest(path=path):
                headers = self.headers(self.session, path, method, body)
                self.assertEqual(self.send(method, "/" + path, body, headers)[0], 404)
        self.assertEqual(Local.seen, [])

    def test_a_body_the_route_does_not_take_is_refused(self):
        bad = [b"", b"{}", b"[]", b"null", b"x", b'{"zone":1}', b'{"zone":"No/Such"}', b'{"zone":"America"}',
               b'{"zone":"../etc"}', b'{"zone":"/etc/passwd"}', b'{"zone":"UTC&x=1"}', b'{"zone":"UTC","path":"/x"}',
               json.dumps({"zone": "a" * 129}).encode(), b"[" * 1000]
        for body in bad:
            with self.subTest(body=body[:30]):
                self.assertEqual(self.read("POST", USAGE, body)[0], 400)
        self.assertEqual(self.read("POST", USAGE, b" " * 1025)[0], 413)
        self.assertEqual(self.read("POST", USAGE, BODY, {"Content-Length": "+5"})[0], 400)
        for path in (PROFILE, SIGN_INS):
            self.assertEqual(self.read("GET", path, b"{}")[0], 400)
            self.assertEqual(self.read("GET", path, extra={"Transfer-Encoding": "chunked"})[0], 400)
        self.assertEqual(Local.seen, [])


def changed(path, *steps):
    """The upstream answer for ``path`` with the value at ``steps[:-1]`` replaced by the last step."""
    data = upstream_answer(path)
    *walk, key, value = steps
    target = data
    for step in walk:
        target = target[step]
    if value is KeyError:
        del target[key]
    else:
        target[key] = value
    return data


class UpstreamTests(ReadCase):
    def assert_unavailable(self, method, path, body):
        status, received, text = self.read(method, path, body)
        self.assert_refused(received, status, 503)
        self.assertEqual(json.loads(text), {"error": "This information is unavailable right now.",
                                            "kind": "unavailable"})

    def test_upstream_failures_become_one_fixed_reason(self):
        failure = {"error": SECRET, "kind": SECRET}
        redirect = {"Location": self.origin + "/api/assistants"}
        for method, path, body in READS:
            good = upstream_answer(path)
            limit = 4 * 1024 * 1024 if path == USAGE else 64 * 1024
            cases = {
                **{f"status {code}": (failure, code, {}) for code in (400, 401, 403, 404, 409, 500, 502, 504)},
                "data on an error status": (good, 500, {}),
                "redirect": (good, 302, redirect),
                "empty": (b"", 200, {}),
                "not JSON": (SECRET.encode(), 200, {}),
                "NaN": (json.dumps({**good, "x": float("nan")}).encode(), 200, {}),
                "not UTF-8": (b'{"name":"\xff"}', 200, {}),
                "deep": (b"[" * 60000, 200, {}),
                "a list": ([good], 200, {}),
                "cut short": (json.dumps(good).encode()[:-1], 200, {}),
                "too large": ({**good, "x": "y" * limit}, 200, {}),
                "too large, valid when cut": (json.dumps(good).encode() + b" " * limit, 200, {}),
                "an empty object":({}, 200, {}),
            }
            for name, (data, status, headers) in cases.items():
                with self.subTest(path=path, case=name):
                    self.answer_with(path, data, status, headers)
                    self.assert_unavailable(method, path, body)

    def test_a_field_of_another_shape_refuses_the_whole_answer(self):
        cases = {
            USAGE: [("zone", "UTC"), ("assistants", []), ("assistants", {SECRET: "x"}), ("assistants", "writer", {}),
                    ("missing", [SECRET]), ("missing", KeyError), ("excluded", "1"), ("excluded", True),
                    ("unmetered", -1), ("rows", {}), ("rows", [SECRET]), ("rows", 0, "day", SECRET),
                    ("rows", 0, "assistant", SECRET), ("rows", 0, "title", {"x": SECRET}), ("rows", 0, "thread", 1),
                    ("rows", 0, "tokens", 1.5), ("rows", 0, "nanos", 2**63), ("rows", 0, "requests", KeyError)],
            PROFILE: [("name", None), ("name", {"x": SECRET}), ("email", [SECRET]), ("created_at", KeyError)],
            SIGN_INS: [("instance", "izzie"), ("instance", KeyError), ("accounts", None), ("accounts", {}),
                       ("accounts", [SECRET]), ("accounts", 0, "state", SECRET), ("accounts", 0, "state", []),
                       ("accounts", 0, "identity", {"x": SECRET}), ("accounts", 0, "provider", KeyError)],
        }
        for method, path, body in READS:
            for steps in cases[path]:
                with self.subTest(path=path, steps=steps):
                    self.answer_with(path, changed(path, *steps))
                    self.assert_unavailable(method, path, body)

    def test_a_missing_profile_is_named_without_upstream_text(self):
        for path in (PROFILE, SIGN_INS):
            self.answer_with(path, {"error": SECRET, "kind": "not_found"}, 404)
            status, received, text = self.read("GET", path)
            self.assert_refused(received, status, 404)
            self.assertEqual(json.loads(text), {"error": "This information has not been set up.", "kind": "not_found"})

    def test_no_advertised_local_console_reads_nothing(self):
        for backend in ("mock", "console http://example.test:7788", SECRET, None):
            with self.subTest(backend=backend):
                self.reply("/api/assistants", {"backend": backend})
                Local.seen.clear()
                for path in (PROFILE, SIGN_INS):
                    self.assert_unavailable("GET", path, b"")
                self.assertEqual({seen[1] for seen in Local.seen}, {"/api/assistants"})

    def test_a_stopped_local_service_is_unavailable(self):
        with gateway.ThreadingHTTPServer(("127.0.0.1", 0), Local) as unused:
            port = unused.server_port
        with mock.patch.object(self.server.RequestHandlerClass, "upstream_port", port):
            for method, path, body in READS:
                with self.subTest(path=path):
                    self.assert_unavailable(method, path, body)


class LogTests(ReadCase):
    def test_log_lines_name_the_route_and_hold_no_data(self):
        self.server.access_log = access_log.AccessLog(self.owner_file.with_name("access.jsonl"))
        with mock.patch("sys.stderr", io.StringIO()) as errors:
            for method, path, body in READS:
                self.assertEqual(self.read(method, path, body)[0], 200)
                self.answer_with(path, SECRET.encode(), 500)
                self.assertEqual(self.read(method, path, body)[0], 503)
            self.read("GET", PROFILE, extra={"Origin": "https://" + SECRET})
            deadline = time.monotonic() + 5
            text = ""
            while text.count("\n") < 7 and time.monotonic() < deadline:
                time.sleep(0.02)
                text = self.server.access_log.path.read_text()
        records = [json.loads(line) for line in text.splitlines()]
        self.assertEqual(sorted((r["route"], r["status"], r["action"], r["auth_fail"] or "") for r in records), sorted(
            [(path, status, "read", "") for _, path, _ in READS for status in (200, 503)]
            + [(PROFILE, 403, "read", "origin")]))
        for word in (SECRET, "Pat", "example.test", "gworkspace", "New_York", self.session, harness.OWNER_TOKEN):
            self.assertNotIn(word, text + errors.getvalue())
        self.assertEqual(errors.getvalue(), "")


if __name__ == "__main__":
    unittest.main()
