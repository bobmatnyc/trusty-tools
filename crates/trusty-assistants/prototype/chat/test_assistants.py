"""Headless tests for the assistant selector and the Foundry design assets.

Why: the third iteration of MB1796 (#12453) gives each assistant its own
state, history, clips, files and briefs, and requires that a reply arriving
after the owner switched assistant lands in its own assistant's thread.
What: mock-mode tests drive the two scripted assistants; live-mode tests run
against a fake console that lists two instances and can hold one ask open
until the test releases it. Design tests check the page loads the repo's
token files and carries no colour literal of its own.

Run: ``python3 -m unittest -v test_assistants`` from this directory.
"""

from __future__ import annotations

import json
import re
import socket
import sys
import threading
import time
import unittest
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import capability  # noqa: E402
import console_backend  # noqa: E402
import design_assets  # noqa: E402
import mock_stream  # noqa: E402
import server  # noqa: E402
from test_live import FakeConsole, FakeHandler  # noqa: E402
from test_server import ServerCase, parse_sse, tailnet  # noqa: E402

server.ChatHandler.log_message = lambda *_args: None

A, B = "mock-a", "mock-b"
ANSWERS = {"uat": "ORCHID-7 from the fake console", "other": "MAPLE-3 from other"}
TURNS = {
    "uat": [{"at": "2026-12-03T07:00:00+00:00", "question": "uat question", "answer": "uat answer"}],
    "other": [{"at": "2026-12-03T07:05:00+00:00", "question": "other question", "answer": "other answer"}],
}


class Client:
    """JSON calls against ``self.base``; a non-2xx answer is returned, not raised."""

    base: str

    def call(self, path: str, body: Any = None, raw: bytes | None = None) -> tuple[int, Any]:
        data = raw if raw is not None else (None if body is None else json.dumps(body).encode())
        req = urllib.request.Request(self.base + path, data=data, headers={"Origin": self.base})  # #13159: the page's Origin
        try:
            with urllib.request.urlopen(req, timeout=10) as r:
                return r.status, json.load(r)
        except urllib.error.HTTPError as e:
            with e:
                return e.code, json.load(e)

    def stream(self, aid: str, turn_id: str) -> list[tuple[str, dict]]:
        url = f"{self.base}/api/assistants/{aid}/chat/stream/{turn_id}"
        with urllib.request.urlopen(url, timeout=10) as r:
            return parse_sse(r.read().decode("utf-8"))

    def turn(self, aid: str, text: str = "what is on this week?") -> str:
        status, body = self.call(f"/api/assistants/{aid}/chat/turn", {"text": text})
        assert status == 200, body
        return body["turn_id"]


class MockCase(ServerCase, Client):
    def finished(self, aid: str) -> str:
        turn_id = self.turn(aid)
        self.stream(aid, turn_id)
        return turn_id


class MockSelectorTests(MockCase):
    def test_lists_two_scripted_assistants_with_own_instructions(self) -> None:
        status, body = self.call("/api/assistants")
        self.assertEqual(status, 200, body)
        self.assertEqual((body["mode"], body["default"]), ("mock", A))
        listed = {a["id"]: a for a in body["assistants"]}
        self.assertEqual(list(listed), [A, B])
        self.assertNotEqual(listed[A]["instructions"], listed[B]["instructions"])
        self.assertEqual({a["state"] for a in listed.values()}, {"idle"})

    def test_each_assistant_streams_its_own_script(self) -> None:
        turn_id = self.turn(B)
        events = self.stream(B, turn_id)
        chunks = [d["text"] for e, d in events if e == "chunk"]
        self.assertEqual(chunks, mock_stream.text_chunks(mock_stream.SCRIPT_B))
        ledger = self.srv.ledger.for_turn(turn_id)
        self.assertEqual({e["assistant"] for e in ledger}, {B})
        self.assertEqual(self.srv.assistant(A).reply_of(turn_id), None)

    def test_unknown_assistant_is_404(self) -> None:
        for path in ("/api/assistants/nope/chat/history", "/api/assistants/nope/clips"):
            self.assertEqual(self.call(path)[0], 404, path)
        self.assertEqual(self.call("/api/assistants/nope/chat/turn", {"text": "hi"})[0], 404)
        self.assertEqual(self.call("/api/assistants/..%2Fx/chat/turn", {"text": "hi"})[0], 404)


class IsolationTests(MockCase):
    def test_files_are_per_assistant(self) -> None:
        status, att = self.call(f"/api/assistants/{A}/chat/attach?name=a.txt", raw=b"fixture")
        self.assertEqual(status, 200, att)
        self.assertEqual(self.srv.assistant(A).workspace.attachment_path(att["id"]).parent.parent.name, A)
        status, body = self.call(f"/api/assistants/{B}/chat/turn", {"text": "x", "attachments": [att["id"]]})
        self.assertEqual(status, 400, body)
        status, _ = self.call(f"/api/assistants/{A}/chat/turn", {"text": "x", "attachments": [att["id"]]})
        self.assertEqual(status, 200)

    def test_clips_and_briefs_are_per_assistant(self) -> None:
        turn_a = self.finished(A)
        status, clip = self.call(f"/api/assistants/{A}/clips", {"turn_id": turn_a, "excerpt": "three entries"})
        self.assertEqual(status, 200, clip)
        self.assertEqual(self.call(f"/api/assistants/{B}/clips")[1], {"clips": []})
        # B cannot clip A's turn, nor build a brief from A's clip.
        self.assertEqual(self.call(f"/api/assistants/{B}/clips", {"turn_id": turn_a, "excerpt": "three entries"})[0], 404)
        self.assertEqual(self.call(f"/api/assistants/{B}/briefs", {"clip_ids": [clip["id"]]})[0], 400)
        status, brief = self.call(f"/api/assistants/{A}/briefs", {"clip_ids": [clip["id"]]})
        self.assertEqual(status, 200, brief)
        self.assertEqual(self.call(f"/api/assistants/{B}/briefs/{brief['id']}/share", {"target": "slack"})[0], 404)
        self.assertEqual(self.call(f"/api/assistants/{B}/briefs", {"from": "chat"})[0], 409)
        status, chat_a = self.call(f"/api/assistants/{A}/briefs", {"from": "chat"})
        self.assertEqual(status, 200)
        self.assertIn(turn_a, chat_a["refs"])


class FakeTwoConsole(FakeConsole):
    """Lists ``uat`` and ``other``; an ask for an id in ``hold`` waits for its event."""

    def __init__(self) -> None:
        super().__init__()
        self.RequestHandlerClass = TwoHandler
        self.hold: dict[str, threading.Event] = {}
        self.list_status = 200
        self.statuses: dict[str, tuple[int, Any]] = {}  # #14811: id -> (HTTP status, body); else 404
        self.status_gate: threading.Event | None = None  # set: a status read waits on it


class TwoHandler(FakeHandler):
    server: FakeTwoConsole
    PATH = re.compile(r"^/api/console/assistants/([^/?]+)/(ask|turns)")

    def do_GET(self) -> None:  # noqa: N802
        self._record(b"")
        if self.path == "/api/console/assistants":
            if self.server.list_status != 200:
                self._reply(self.server.list_status, {"error": "cannot read the assistants root"})
                return
            self._reply(200, {"instances": [{"id": "uat"}, {"id": "other"}]})
            return
        if self.path.endswith("/status"):
            if self.server.status_gate is not None:
                self.server.status_gate.wait(5)
            self._reply(*self.server.statuses.get(self.path.split("/")[-2], (404, {"error": "not found"})))
            return
        aid = self.PATH.match(self.path).group(1)
        self._reply(200, {"instance": aid, "turns": TURNS[aid]})

    def do_POST(self) -> None:  # noqa: N802
        self._record(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
        aid = self.PATH.match(self.path).group(1)
        gate = self.server.hold.get(aid)
        if gate is not None:
            gate.wait(10)
        self._reply(200, {"instance": aid, "answer": ANSWERS[aid]})


class LiveSelectorTests(unittest.TestCase, Client):
    ALLOW: list[str] | None = ["uat", "other"]

    def setUp(self) -> None:
        self.fake = FakeTwoConsole()
        threading.Thread(target=self.fake.serve_forever, daemon=True).start()
        backend = console_backend.ConsoleBackend(port=self.fake.server_address[1])
        self.srv = server.make_server(port=0, delay=0.0, backend=backend, allow=self.ALLOW, label="Test build")
        self.base = "http://127.0.0.1:%d" % self.srv.server_address[1]
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def tearDown(self) -> None:
        for gate in self.fake.hold.values():
            gate.set()
        self.srv.shutdown()
        self.srv.server_close()
        self.fake.shutdown()
        self.fake.server_close()

    def test_list_comes_from_the_console(self) -> None:
        status, body = self.call("/api/assistants")
        self.assertEqual(status, 200, body)
        self.assertEqual([a["id"] for a in body["assistants"]], ["uat", "other"])
        self.assertEqual(body["default"], "uat")
        self.assertIn("/api/console/assistants", [r["path"] for r in self.fake.requests])
        self.fake.list_status = 500
        status, body = self.call("/api/assistants")
        self.assertEqual(status, 502)
        self.assertIn("HTTP 500", body["error"])

    def test_history_is_per_assistant(self) -> None:
        for aid in ("uat", "other"):
            status, body = self.call(f"/api/assistants/{aid}/chat/history")
            self.assertEqual(status, 200, body)
            self.assertEqual([t["question"] for t in body["turns"]], [TURNS[aid][0]["question"]])
        paths = [r["path"] for r in self.fake.requests if r["method"] == "GET"]
        self.assertIn("/api/console/assistants/other/turns?limit=50", paths)

    def test_late_reply_lands_in_its_own_assistant(self) -> None:
        """Slow turn on uat, switch to other and finish a turn there, then release uat."""
        self.call("/api/assistants")  # the page loads the list first
        self.fake.hold["uat"] = threading.Event()
        turn_a = self.turn("uat", "slow question for uat")
        got: dict[str, Any] = {}
        reader = threading.Thread(target=lambda: got.update(events=self.stream("uat", turn_a)))
        reader.start()
        deadline = time.time() + 5
        while not any(r["path"].endswith("/uat/ask") for r in self.fake.requests) and time.time() < deadline:
            time.sleep(0.01)
        states = {a["id"]: a["state"] for a in self.call("/api/assistants")[1]["assistants"]}
        self.assertEqual(states, {"uat": "answering", "other": "idle"})
        # The owner switches to other and completes a turn there while uat is still out.
        turn_b = self.turn("other", "quick question for other")
        self.assertEqual(self.stream("other", turn_b), [("chunk", {"text": ANSWERS["other"]}), ("done", {})])
        self.fake.hold["uat"].set()
        reader.join(10)
        self.assertEqual(got["events"], [("chunk", {"text": ANSWERS["uat"]}), ("done", {})])
        uat, other = self.srv.assistant("uat"), self.srv.assistant("other")
        self.assertEqual(uat.reply_of(turn_a), ANSWERS["uat"])
        self.assertIsNone(other.reply_of(turn_a))
        self.assertNotIn(ANSWERS["uat"], json.dumps(other.chat_log()))
        self.assertEqual(self.call(f"/api/assistants/other/clips", {"turn_id": turn_a, "excerpt": "ORCHID-7"})[0], 404)
        status, brief_b = self.call("/api/assistants/other/briefs", {"from": "chat"})
        self.assertEqual(status, 200, brief_b)
        self.assertNotIn(ANSWERS["uat"], brief_b["body"])
        status, brief_a = self.call("/api/assistants/uat/briefs", {"from": "chat"})
        self.assertIn(ANSWERS["uat"], brief_a["body"])
        self.assertNotIn(ANSWERS["other"], brief_a["body"])


class AllowlistTests(LiveSelectorTests):
    """Console mode with no ``--assistants``: ``uat`` only, though the console lists ``other``."""

    ALLOW = None

    def other_requests(self) -> list[dict[str, Any]]:
        return [r for r in self.fake.requests if "/other" in r["path"]]

    # The inherited cases need ``other``; this class runs only its own.
    test_list_comes_from_the_console = None  # type: ignore[assignment]
    test_history_is_per_assistant = None  # type: ignore[assignment]
    test_late_reply_lands_in_its_own_assistant = None  # type: ignore[assignment]

    def test_other_is_not_listed_and_every_route_404s_without_a_console_request(self) -> None:
        status, body = self.call("/api/assistants")
        self.assertEqual(status, 200, body)
        self.assertEqual([a["id"] for a in body["assistants"]], ["uat"])
        self.assertEqual(body["label"], "Test build")
        n = len(self.fake.requests)
        self.assertEqual(self.call("/api/assistants/other/chat/history")[0], 404)
        self.assertEqual(self.call("/api/assistants/other/clips")[0], 404)
        self.assertEqual(self.call("/api/assistants/other/chat/turn", {"text": "hi"})[0], 404)
        self.assertEqual(self.call("/api/assistants/other/clips", {"turn_id": "t", "excerpt": "x"})[0], 404)
        self.assertEqual(self.call("/api/assistants/other/briefs", {"from": "chat"})[0], 404)
        self.assertEqual(self.call("/api/assistants/other/chat/attach?name=a.txt", raw=b"x")[0], 404)
        self.assertEqual(self.status_of(self.base + "/api/assistants/other/chat/stream/turn_x"), 404)
        self.assertEqual(len(self.fake.requests), n, "a refused id reached the console")
        self.assertEqual(self.other_requests(), [])
        turn = self.turn("uat", "allowed question")
        self.assertEqual(self.stream("uat", turn), [("chunk", {"text": ANSWERS["uat"]}), ("done", {})])
        self.assertEqual(self.other_requests(), [])

    def status_of(self, url: str) -> int:
        try:
            with urllib.request.urlopen(url, timeout=5) as r:
                return r.status
        except urllib.error.HTTPError as e:
            with e:
                return e.code

    def test_bad_allowlists_are_refused(self) -> None:
        for allow in ([], ["../x"], ["uat,other"]):
            with self.assertRaises(ValueError, msg=allow):
                server.make_server(port=0, backend=self.srv.backend, allow=allow)


class FeatureTests(LiveSelectorTests):
    """#14811: each entry carries its daemon's ``features``, as the console sent them."""

    test_list_comes_from_the_console = None  # type: ignore[assignment]
    test_history_is_per_assistant = None  # type: ignore[assignment]
    test_late_reply_lands_in_its_own_assistant = None  # type: ignore[assignment]

    def features(self) -> dict[str, Any]:
        """``{id: features}``; an entry with no ``features`` key is left out."""
        status, body = self.call("/api/assistants")
        self.assertEqual(status, 200, body)
        return {a["id"]: a["features"] for a in body["assistants"] if "features" in a}

    def status_reads(self) -> int:
        return sum(r["path"].endswith("/status") for r in self.fake.requests)

    def fresh(self, case: tuple[int, Any]) -> dict[str, Any]:
        self.srv.features = capability.FeatureCache()
        self.fake.statuses["uat"] = case
        return self.features()

    def test_the_console_list_passes_unchanged_per_assistant(self) -> None:
        sent = ["spoken_turn_v1", "a_later_feature", 7]
        self.fake.statuses["uat"] = (200, {"instance": "uat", "running": True, "features": sent})
        self.fake.statuses["other"] = (200, {"instance": "other", "running": True, "features": []})
        self.assertEqual(self.features(), {"uat": sent, "other": []})

    def test_a_status_with_no_running_daemon_leaves_the_key_out(self) -> None:
        for sent in ([], ["spoken_turn_v1"]):
            with self.subTest(features=sent):
                self.assertNotIn("uat", self.fresh((200, {"instance": "uat", "running": False, "features": sent})))

    def test_a_daemon_that_answered_without_the_marker_gives_an_empty_list(self) -> None:
        cases = ((200, {"running": True}), (200, {"features": "spoken_turn_v1"}),
                 (200, {"features": {"spoken_turn_v1": True}}),
                 (502, {"error": "old daemon", "kind": "protocol_mismatch"}))
        for case in cases:
            with self.subTest(case=case):
                self.assertEqual(self.fresh(case).get("uat"), [])

    def test_no_answer_leaves_the_key_out(self) -> None:
        cases = ((404, {"error": "not found"}), (500, {"error": "no", "features": ["spoken_turn_v1"]}),
                 (503, {"error": "unavailable"}), (502, {"error": "no daemon", "kind": "ask"}),
                 (200, ["spoken_turn_v1"]))
        for case in cases:
            with self.subTest(case=case):
                self.assertNotIn("uat", self.fresh(case))

    def test_an_unreachable_console_is_no_answer(self) -> None:
        with socket.socket() as s:  # a loopback port with no listener
            s.bind(("127.0.0.1", 0))
            dead = s.getsockname()[1]
        found = capability.FeatureCache().of(console_backend.ConsoleBackend(port=dead), ["uat"])
        self.assertEqual(found, {"uat": None})

    def test_a_slow_status_leaves_the_key_out_and_the_list_still_answers(self) -> None:
        self.fake.statuses["uat"] = (200, {"features": ["spoken_turn_v1"]})
        self.fake.status_gate = threading.Event()
        self.addCleanup(self.fake.status_gate.set)
        with mock.patch.object(console_backend, "STATUS_TIMEOUT", 0.2):
            self.assertEqual(self.features(), {})

    def test_a_read_is_kept_for_the_ttl_only(self) -> None:
        now = [0.0]
        self.srv.features = capability.FeatureCache(clock=lambda: now[0])
        self.fake.statuses["uat"] = (200, {"features": ["spoken_turn_v1"]})
        self.assertEqual(self.features()["uat"], ["spoken_turn_v1"])
        self.fake.statuses["uat"] = (200, {"features": []})
        now[0] = capability.TTL - 1
        self.assertEqual(self.features()["uat"], ["spoken_turn_v1"])
        self.assertEqual(self.status_reads(), 2)
        now[0] = capability.TTL
        self.assertEqual(self.features()["uat"], [])


class MockFeatureTests(MockCase):
    def test_mock_mode_has_no_features(self) -> None:
        status, body = self.call("/api/assistants")
        self.assertEqual(status, 200, body)
        self.assertEqual([a.get("features") for a in body["assistants"]], [[], []])


class AllowOriginTests(unittest.TestCase):
    EXACT = "https://" + tailnet("chat-test")

    def test_exact_origin_passes_and_other_tailnet_origin_is_403(self) -> None:
        srv = server.make_server(port=0, delay=0.0, allow_origins=(self.EXACT,))
        base = "http://127.0.0.1:%d" % srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            def post(origin: str) -> int:
                req = urllib.request.Request(base + "/api/chat/turn", data=b'{"text": "hi"}', headers={"Origin": origin})
                try:
                    with urllib.request.urlopen(req, timeout=5) as r:
                        return r.status
                except urllib.error.HTTPError as e:
                    with e:
                        return e.code

            self.assertEqual(post(self.EXACT), 200)
            self.assertEqual(post("https://" + tailnet("other-box")), 403)  # ts.net, but not Host and not listed
            self.assertEqual(post(self.EXACT + ".evil.example"), 403)
        finally:
            srv.shutdown()
            srv.server_close()
        allowed = server.origin_allowed
        self.assertTrue(allowed(self.EXACT, "127.0.0.1:47615", 47615, (self.EXACT,)))
        self.assertFalse(allowed("https://" + tailnet("other-box"), "127.0.0.1:47615", 47615, (self.EXACT,)))
        # The Host rule is unchanged: a ts.net Host still admits its own https origin.
        self.assertTrue(allowed("https://" + tailnet("box"), tailnet("box"), 47615, ()))

    def test_only_exact_https_ts_net_origins_are_accepted_as_flags(self) -> None:
        for bad in ("http://" + tailnet("chat"), "https://evil.example", "https://" + tailnet("chat") + "/", "*"):
            with self.assertRaises(ValueError, msg=bad):
                server.make_server(port=0, allow_origins=(bad,))


class DesignTests(MockCase):
    def page(self) -> str:
        with urllib.request.urlopen(self.base + "/", timeout=5) as r:
            return r.read().decode("utf-8")

    def test_assets_are_the_repo_files(self) -> None:
        for url, (rel, ctype) in design_assets.ASSETS.items():
            with urllib.request.urlopen(self.base + url, timeout=5) as r:
                self.assertEqual(r.headers["Content-Type"], ctype, url)
                self.assertEqual(r.read(), (design_assets.REPO_ROOT / rel).read_bytes(), url)
        self.assertIn("--trusty-accent", (design_assets.REPO_ROOT / design_assets.DESIGN_DIR / "tokens.css").read_text())

    def test_unlisted_design_path_is_404(self) -> None:
        for path in ("/design/../README.md", "/design/tokens.css.bak", "/design/fonts/x.woff2", "/design/"):
            self.assertEqual(self.status_of(self.base + path), 404, path)

    def test_page_uses_tokens_not_its_own_colours(self) -> None:
        page = self.page()
        for href in ('/design/tokens.css?v=', '/design/foundry.css?v=', '/design/favicon.svg"'):
            self.assertIn(f'href="{href}', page)
        style = page.split("<style>", 1)[1].split("</style>", 1)[0]
        self.assertIsNone(re.search(r"#[0-9a-fA-F]{3,8}\b|rgba?\(|hsla?\(", style), "colour literal in page CSS")
        for src in re.findall(r"src: url\('([^']+)'\)", style):
            self.assertIn(src, design_assets.ASSETS)
        self.assertNotIn("googleapis", page)

    def test_page_keys_each_stream_by_its_turn_owner(self) -> None:
        page = self.page()
        self.assertIn("const turnOwner = new Map();", page)
        self.assertIn('openTurnStream(route(turnOwner.get(turnId), "/api/chat/stream/"', page)
        self.assertIn('addEvent(owner().thread, "assistant streaming"', page)


if __name__ == "__main__":
    unittest.main(verbosity=2)
