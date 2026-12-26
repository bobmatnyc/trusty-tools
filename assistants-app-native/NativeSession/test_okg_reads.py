"""A paired phone with the switch on reads one assistant's knowledge tree, and changes nothing (#14392).

What: the live MobileServer and the fake local service of ``test_phone_reads``, which stands for
the console here. All values are invented.
Run: ``python3 -B -m unittest -v test_okg_reads`` from this directory.
"""

import contextlib
import copy
import io
import json
import socket
import sqlite3
import time
import unittest
from unittest import mock

import access_log
import gateway
import mobile_gateway
import okg_switch
import test_mobile_gateway as harness
import test_phone_reads as phone
from test_phone_owner import spellings
from test_phone_reads import Local as FakeService

SECRET = phone.SECRET
BASE = "/api/console/assistants/writer/okg/"
CURSOR = "20.0123456789abcdef"
# Every property in which ingest or import writes a source's path, item id, thread id or address.
SOURCE_PROPERTIES = ("sources", "resource", "source_item_id", "source_path", "drive_file_id", "url", "thread_id",
                     "source_revision", "source_fields")
BODIES = {
    "types": {}, "list": {"type": "person", "limit": 20}, "suggest": {"query": "har"},
    "search": {"query": "Hafengeb\u00fchr", "cursor": CURSOR}, "neighbours": {"id": "people/one"},
    "show": {"id": "people/one", "limit": 5},
}
ENTRY = {"id": "people/one", "title": "Z\u00fcrich", "type": "person", "sources_total": 2,
         "sources": [{"source_id": "notes", "kind": "file", "timestamp": "2026-01-02", "trust": "owner"}]}
NEIGHBOUR = {"label": "works_at", "direction": "out", "state": "ambiguous", "link": "Two", "entry": None,
             "candidates": [ENTRY], "candidates_total": 12}
PAGE = {"total": 41, "limit": 20, "next_cursor": CURSOR}


def fields(verb):
    """What the phone must get for ``verb``."""
    result = {"version": 1, "command": verb, "instance": "writer",
              "skipped": {"total": 1, "reasons": {"not_text": 1}}}
    if verb == "show":
        return {**result, "entry": ENTRY, "properties_total": 5, "next_cursor": None, "properties": [
            {"name": "aliases", "value": ["One", {"n": 1.5, "x": None}], "cut": False}],
            "body": {"text": "line\nZ\u00fcrich", "from": 0, "end": 12, "total": 12, "cut": False},
            "links": {**PAGE, "items": [NEIGHBOUR]}}
    items = {"types": {"type": "person", "count": 3}, "neighbours": {**NEIGHBOUR, "entry": ENTRY},
             "search": {**ENTRY, "passage": {"field": "body", "before": "a ", "hit": "b", "after": " c"}}}
    if verb == "neighbours":
        result["entry"] = ENTRY
    return {**result, **PAGE, "items": [items.get(verb, ENTRY)]}


def console_answer(verb):
    """What the console sends: the phone's fields plus fields the phone must not get."""

    def salted(value):
        if isinstance(value, list):
            return [salted(one) for one in value]
        if not isinstance(value, dict):
            return value
        value = {key: salted(one) for key, one in value.items()}
        if "sources" in value:
            value["sources"][0].update(item_id=SECRET, resource=SECRET)
            value["sources"].append({"resource": SECRET})
        return value

    data = salted(copy.deepcopy(fields(verb)))
    data["token"] = SECRET
    for row in data.get("items", []):
        row["path"] = SECRET
    if verb == "show":
        data["body"]["path"] = SECRET
        data["properties"] += [{"name": name, "value": [SECRET], "cut": False} for name in SOURCE_PROPERTIES]
    return data


class Console(FakeService):
    """The fake service that also records each request body."""

    bodies = []

    def do_POST(self):
        Console.bodies.append(self.rfile.read(int(self.headers["Content-Length"])))
        self.do_GET()


class OkgCase(phone.ReadCase):
    def setUp(self):
        # For the whole test: the fake service reads its replies through this name.
        patcher = mock.patch.object(phone, "Local", Console)
        patcher.start()
        self.addCleanup(patcher.stop)
        super().setUp()
        Console.bodies = []
        for verb in BODIES:
            self.reply(BASE + verb, console_answer(verb))
        self.device = self.store.devices()[0]["id"]
        okg_switch.turn(self.store, self.device, "writer", True)

    def ask(self, verb, body=None, extra=None):
        """One signed read: status, everything received, and the JSON answer or None."""
        body = json.dumps(BODIES[verb]).encode() if body is None else body
        status, received, text = self.read("POST", BASE + verb, body, extra)
        try:
            return status, received, json.loads(text)
        except ValueError:
            return status, received, None

    def assert_fixed(self, verb, status, kind):
        code, received, data = self.ask(verb)
        self.assertEqual((code, data["kind"], set(data)), (status, kind, {"error", "kind"}), received)
        self.assertNotIn(SECRET, received)


class AllowedTests(OkgCase):
    def test_each_read_returns_exactly_the_named_fields(self):
        for verb in BODIES:
            with self.subTest(verb=verb):
                status, received, data = self.ask(verb)
                self.assertEqual((status, data), (200, fields(verb)))
                self.assertNotIn(SECRET, received)
                self.assertIn("no-store", received)
                self.assertNotIn("\\u", received)

    def test_no_property_with_the_place_or_id_of_a_source_goes_out(self):
        for name in SOURCE_PROPERTIES:
            with self.subTest(name=name):
                data = fields("show")
                data["properties"].append({"name": name, "value": SECRET, "cut": False})
                self.reply(BASE + "show", data)
                self.assertEqual(self.ask("show")[2]["properties"], fields("show")["properties"])

    def test_the_upstream_request_is_a_fixed_post_without_the_owner_token(self):
        self.owner_file.unlink()  # a read needs no token file
        for verb, body in BODIES.items():
            with self.subTest(verb=verb):
                Console.seen.clear()
                extra = {gateway.OWNER_TOKEN_HEADER: "untrusted", "Cookie": SECRET, "X-TA-Console-Read": "1"}
                self.assertEqual(self.ask(verb, extra=extra)[0], 200)
                directory, (method, path, headers) = Console.seen
                self.assertEqual((directory[1], method, path), ("/api/assistants", "POST", BASE + verb))
                self.assertEqual(json.loads(Console.bodies[-1]), body)
                self.assertEqual({key.lower() for key in headers}, {
                    "host", "accept-encoding", "accept", "origin", "content-type", "content-length"})
                self.assertEqual(headers["Origin"], self.origin)


class RefusalTests(OkgCase):
    def test_a_device_without_the_switch_is_told_so_and_reads_nothing(self):
        okg_switch.turn(self.store, self.device, "writer", False)
        self.grant_workspace(True)  # the switch for files opens no tree
        for verb in BODIES:
            with self.subTest(verb=verb):
                self.assert_fixed(verb, 403, "okg_off")
                self.assertEqual(self.ask(verb, b"x")[2]["kind"], "okg_off")
        self.assertEqual(Console.seen, [])
        self.assertEqual(self.read("GET", phone.PROFILE)[0], 200)

    def test_a_switch_opens_no_other_assistant(self):
        other = "/api/console/assistants/izzie/okg/"
        for verb, fields_sent in BODIES.items():
            self.reply(other + verb, console_answer(verb))
            for body in (json.dumps(fields_sent).encode(), b"{}"):
                with self.subTest(verb=verb, body=body):
                    status, received, text = self.read("POST", other + verb, body)
                    self.assertEqual((status, json.loads(text)["kind"]), (403, "okg_off"), received)
        self.assertEqual(Console.seen, [])
        self.assertEqual(self.ask("types")[0], 200)

    def test_an_empty_show_tells_the_app_whether_the_switch_is_on(self):
        """The app asks this for each assistant (``ChatAPI.allowedOKG``); it must cost no read."""
        self.assertEqual(self.ask("show", b"{}")[2]["kind"], "invalid_input")
        okg_switch.turn(self.store, self.device, "writer", False)
        self.assertEqual(self.ask("show", b"{}")[2]["kind"], "okg_off")
        self.assertEqual(Console.seen, [])

    def test_no_valid_session_signature_or_address_reads_nothing(self):
        for verb, fields_sent in BODIES.items():
            path, body = BASE + verb, json.dumps(fields_sent).encode()
            good = self.headers(self.session, path, "POST", body)
            cases = {
                "no headers": ({}, 401),
                "owner header only": ({gateway.OWNER_TOKEN_HEADER: harness.OWNER_TOKEN}, 401),
                "no signature": ({k: v for k, v in good.items() if k != "X-TA-Signature"}, 401),
                "unknown session": ({**good, "X-TA-Session": "0" * 64}, 401),
                "signature of another body": (self.headers(self.session, path, "POST", b"{}x"), 401),
                "signature of another assistant": (self.headers(
                    self.session, path.replace("writer", "izzie"), "POST", body), 401),
                "foreign host": ({**good, "Host": "example.test"}, 403),
                "console origin": ({**good, "Origin": self.origin}, 403),
            }
            for name, (headers, wanted) in cases.items():
                with self.subTest(verb=verb, case=name):
                    status, received = self.send("POST", path, body, headers)
                    self.assert_refused(received, status, wanted)
        self.assertEqual(Console.seen, [])

    def test_replayed_expired_and_revoked_sessions_read_nothing(self):
        path, body = BASE + "search", json.dumps(BODIES["search"]).encode()
        headers = self.headers(self.session, path, "POST", body)
        self.assertEqual(self.send("POST", path, body, headers)[0], 200)
        self.assertEqual(self.send("POST", path, body, headers)[0], 409)
        Console.seen.clear()
        row = self.server.sessions.sessions[self.session]
        kept = row["expires"]
        row["expires"] = time.monotonic() - 1
        self.assertEqual(self.ask("search")[0], 401)
        row["expires"] = kept
        self.assertTrue(self.store.revoke(self.device))
        self.assertEqual(self.ask("search")[0], 401)
        self.assertEqual(Console.seen, [])

    def test_a_device_revoked_or_switched_off_during_the_read_gets_no_data(self):
        okg_switch.turn(self.store, self.device, "izzie", True)  # stays on, and does not count here
        for change, wanted in ((lambda: okg_switch.turn(self.store, self.device, "writer", False), 403),
                               (lambda: self.store.revoke(self.device), 401)):
            with self.subTest(wanted=wanted), mock.patch.object(mobile_gateway.MobileServer, "service_actions"):
                Console.seen.clear()
                Console.hook = change
                status, received, _ = self.ask("show")
                Console.hook = None
                self.assertEqual(status, wanted, received)
                self.assertNotIn("rich", received)
                self.assertEqual(Console.seen[-1][1], BASE + "show")
                if wanted == 403:
                    okg_switch.turn(self.store, self.device, "writer", True)

    def test_a_database_error_before_or_after_the_read_gives_no_knowledge(self):
        path, body = BASE + "show", json.dumps(BODIES["show"]).encode()
        real, broken = okg_switch._on, sqlite3.OperationalError("database is locked")
        for name, answers, reads in (("before", [broken], 0), ("after", [real(self.store), broken], 1)):
            with self.subTest(name), mock.patch.object(okg_switch, "_on", side_effect=answers) as asked, \
                    mock.patch.object(self.server, "handle_error"):
                Console.seen.clear()
                headers = self.headers(self.session, path, "POST", body)
                received = b""
                with contextlib.closing(socket.create_connection(self.server.server_address, timeout=5)) as conn:
                    head = "".join(f"{key}: {value}\r\n" for key, value in headers.items())
                    conn.sendall(f"POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {len(body)}\r\n"
                                 f"{head}\r\n".encode() + body)
                    while part := conn.recv(65536):
                        received += part
                self.assertEqual(received, b"", "the connection ends without an answer")
                self.assertEqual(asked.call_count, reads + 1)
                self.assertEqual([seen[1] for seen in Console.seen].count(path), reads)

    def test_every_other_method_and_path_is_refused(self):
        exact = [BASE + verb for verb in BODIES]
        others = [BASE + "ingest", BASE + "graph", BASE, BASE[:-1], "/api/console/assistants/a.b/okg/list",
                  "/api/console/assistants/settings/okg/list", "/api/console/assistants/../okg/list",
                  "/api/console/assistants/" + "x" * 65 + "/okg/list", "/api/assistants/writer/okg/list"]
        for path in [*exact, *others]:
            forms = [path] if path in others else spellings(path) + [path + "?query=x", path + "/x", path.upper()]
            for form in forms:
                for method in ("GET", "POST", "PUT", "PATCH", "DELETE"):
                    if method == "POST" and form in exact:
                        continue
                    with self.subTest(method=method, path=form):
                        status = self.read(method, form, b"" if method == "GET" else b"{}")[0]
                        self.assertEqual(status, 501 if method == "DELETE" else 404)
        self.assertEqual(Console.seen, [])

    def test_a_body_the_read_does_not_take_is_refused(self):
        for verb, bad in {
            "types": [b"", b"[]", b"null", b"x", b'{"query":"a"}', b'{"limit":"5"}', b'{"limit":true}',
                      b'{"limit":1.5}', b'{"limit":null}', b'{"cursor":5}', b"[" * 5000],
            "list": [b'{"id":"a"}', b'{"type":["a"]}'],
            "suggest": [b"{}", b'{"query":5}', b'{"query":null}', b'{"query":"a","path":"/x"}'],
            "neighbours": [b"{}", b'{"query":"a"}'], "show": [b"{}", b'{"id":{"a":1}}'],
        }.items():
            for body in bad:
                with self.subTest(verb=verb, body=body[:30]):
                    status, _, data = self.ask(verb, body)
                    self.assertEqual((status, data["kind"]), (400, "invalid_input"))
        self.assertEqual(self.ask("types", b" " * 8193)[0], 413)
        self.assertEqual(self.ask("types", extra={"Transfer-Encoding": "chunked"})[0], 400)
        self.assertEqual(Console.seen, [])


class UpstreamTests(OkgCase):
    def test_each_console_refusal_has_its_kind_and_a_fixed_text(self):
        for status, kind, wanted in (
                (400, "invalid_input", (400, "invalid_input")), (404, "not_found", (404, "not_found")),
                (409, "ambiguous", (409, "ambiguous")), (409, "changed", (409, "changed")),
                (409, "superseded", (409, "superseded")), (429, "busy", (429, "busy")),
                (500, "unreadable", (500, "unreadable")), (503, "ta_outdated", (503, "outdated")),
                (503, "ta_missing", (503, "outdated"))):
            with self.subTest(status=status, kind=kind):
                self.reply(BASE + "show", {"error": SECRET, "kind": kind, "instance": SECRET}, status)
                self.assert_fixed("show", *wanted)

    def test_any_other_answer_is_unavailable(self):
        good = console_answer("list")
        huge = {**good, "x": "y" * 1024 * 1024}
        cases = {
            **{f"status {code}": ({"error": SECRET, "kind": SECRET}, code) for code in (201, 400, 404, 409, 500, 502)},
            "a kind with another status": ({"kind": "not_found"}, 400),
            "no kind": ({"error": SECRET}, 404),
            "a list as kind": ({"kind": ["not_found"]}, 404),
            "the session kind": ({"kind": "session"}, 401),
            "data on an error status": (good, 500), "HTML": (b"<html>" + SECRET.encode(), 404),
            "empty": (b"", 200), "a list": ([good], 200), "too large": (huge, 200),
            "NaN": (json.dumps({**good, "total": float("nan")}).encode(), 200),
        }
        for name, (data, status) in cases.items():
            with self.subTest(case=name):
                self.reply(BASE + "list", data, status)
                self.assert_fixed("list", 503, "unavailable")
        with mock.patch.object(gateway, "local_console_port", side_effect=ValueError(SECRET)):
            self.assert_fixed("list", 503, "unavailable")

    def test_a_field_of_another_shape_refuses_the_whole_answer(self):
        cases = {
            "types": [("items", 0, "count", "3"), ("items", 0, "type", None)],
            "list": [("instance", "izzie"), ("version", 2), ("command", "types"), ("total", -1), ("items", {}),
                     ("next_cursor", SECRET), ("skipped", None), ("skipped", "reasons", {SECRET: 1}),
                     ("items", 0, "title", {"x": SECRET}), ("items", 0, "sources", None),
                     ("items", 0, "sources", 0, "kind", [SECRET]), ("items", 0, "sources_total", True)],
            "search": [("items", 0, "passage", "x"), ("items", 0, "passage", "field", SECRET)],
            "neighbours": [("entry", None), ("items", 0, "state", SECRET), ("items", 0, "candidates", 0, "id", 1)],
            "show": [("entry", "instance"), ("body", "text", None), ("body", "cut", 0), ("links", None),
                     ("properties", {}), ("properties", 0, "name", []), ("next_cursor", 5)],
        }
        for verb, changes in cases.items():
            for *walk, key, value in changes:
                with self.subTest(verb=verb, key=key, value=str(value)[:20]):
                    data = target = console_answer(verb)
                    for step in walk:
                        target = target[step]
                    target[key] = value
                    self.reply(BASE + verb, data)
                    self.assert_fixed(verb, 503, "unavailable")

    def test_a_value_json_cannot_carry_is_unavailable(self):
        raw = json.dumps(console_answer("show")).encode()
        self.assertIn(b"1.5", raw)
        for value in (b"1e999", b'"\\ud800"'):
            with self.subTest(value=value):
                self.reply(BASE + "show", raw.replace(b"1.5", value))
                self.assert_fixed("show", 503, "unavailable")


class LogTests(OkgCase):
    def test_log_lines_name_the_read_and_hold_no_content(self):
        self.server.access_log = access_log.AccessLog(self.owner_file.with_name("access.jsonl"))
        sent = []
        with mock.patch("sys.stderr", io.StringIO()) as errors:
            for verb in BODIES:
                self.assertEqual(self.ask(verb)[0], 200)
                self.reply(BASE + verb, SECRET.encode(), 500)
                self.assertEqual(self.ask(verb)[0], 503)
                sent += [(BASE + verb, 200), (BASE + verb, 503)]
            okg_switch.turn(self.store, self.device, "writer", False)
            self.assertEqual(self.ask("list")[0], 403)
            sent.append((BASE + "list", 403))
            deadline = time.monotonic() + 5
            text = ""
            while text.count("\n") < len(sent) and time.monotonic() < deadline:
                time.sleep(0.02)
                text = self.server.access_log.path.read_text()
        records = [json.loads(line) for line in text.splitlines()]
        self.assertEqual(sorted((r["route"], r["status"]) for r in records), sorted(sent))
        self.assertEqual({r["action"] for r in records}, {"read"})
        for word in (SECRET, "people", "person", "har", "Hafen", "rich", CURSOR, self.session, harness.OWNER_TOKEN):
            self.assertNotIn(word, text)
        self.assertEqual(errors.getvalue(), "")


if __name__ == "__main__":
    unittest.main()
