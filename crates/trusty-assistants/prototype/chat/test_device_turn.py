"""Mac-signed device turns: begin, sign, result, stream refusal (device_turn.py, device_prompt.py).

Why: the phone sends the Mac-signed request to Bedrock verbatim, so the Mac
must author the body, sign exactly those bytes, accept only the owner, and
record the phone's reply once.
What: an in-process chat server over a temp assistants dir holding a
synthetic ``izzie`` home, with a fake credential and a fake account check, so
no test reaches AWS. The signing tests need botocore and are skipped without
it (the CI job installs it). ``PromptTests`` and ``TurnLogTests`` cover
``device_prompt`` alone.
Run: ``python3 -m unittest -v test_device_turn`` from this directory.
"""

from __future__ import annotations

import base64
import datetime as dt
import fcntl
import importlib.util
import json
import os
import re
import secrets
import sys
import tempfile
import threading
import time
import unittest
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import console_backend  # noqa: E402
import device_prompt  # noqa: E402
import device_turn  # noqa: E402
import owner_route  # noqa: E402
import server  # noqa: E402
import thread_names  # noqa: E402
import threads  # noqa: E402
from workspace import WorkspaceError  # noqa: E402

server.ChatHandler.log_message = lambda *_args: None
HAS_BOTOCORE = importlib.util.find_spec("botocore") is not None
TOKEN = secrets.token_hex(32)  # made per run; never a literal
SUFFIX = "4321"
INSTRUCTIONS = "You are a synthetic test assistant.\n"
FIXED = dt.datetime(2026, 12, 9, 23, 59, 0, tzinfo=dt.timezone.utc)


def fake_creds() -> Any:
    from botocore.credentials import ReadOnlyCredentials

    return ReadOnlyCredentials("AKID" + "TESTONLY" * 2, "s" * 40, None)


def converse(text: str, stop: str = "end_turn") -> bytes:
    return json.dumps({"output": {"message": {"role": "assistant", "content": [{"text": text}]}},
                       "stopReason": stop, "usage": {"inputTokens": 1, "outputTokens": 1, "totalTokens": 2}}).encode()


class DeviceCase(unittest.TestCase):
    """A live-mode server allowing ``izzie``; the console is never called."""

    allow = ["izzie"]
    backend_mode = True

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory(prefix="ta-device-")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.home = self.root / "agents" / "izzie"
        (self.home / "stores").mkdir(parents=True)
        (self.home / "instructions.md").write_text(INSTRUCTIONS)
        (self.root / "user.toml").write_text('timezone = "America/New_York"\n')
        patcher = mock.patch.object(device_prompt, "PROFILE_PATH", self.root / "user.toml")
        patcher.start()
        self.addCleanup(patcher.stop)
        token_file = self.root / "owner-token"
        token_file.write_text(TOKEN)
        os.chmod(token_file, 0o600)
        self.now = [time.time()]
        self.account_checks = 0
        backend = console_backend.ConsoleBackend(port=9) if self.backend_mode else None
        self.srv = server.make_server(port=0, delay=0.0, run_dir=self.root / "state", backend=backend,
                                      allow=self.allow)
        self.srv.owner_route = owner_route.OwnerRoute(token_file)
        self.srv.assistants_dir = self.root / "agents"
        self.srv.device_turns = device_turn.DeviceTurns(
            device_turn.DeviceConfig(SUFFIX), device_turn.Signer(SUFFIX, fake_creds, self.account),
            clock=lambda: self.now[0])
        self.base = "http://127.0.0.1:%d" % self.srv.server_address[1]
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.addCleanup(self.srv.server_close)
        self.addCleanup(self.srv.shutdown)

    def account(self, _creds: Any, account: str = "00000000" + SUFFIX) -> str:
        self.account_checks += 1
        return account

    def call(self, path: str, body: Any = None, raw: bytes | None = None, headers: dict | None = None,
             method: str | None = None) -> tuple[int, Any]:
        data = raw if raw is not None else (None if body is None else json.dumps(body).encode())
        req = urllib.request.Request(self.base + path, data=data, method=method,
                                     headers={"Content-Type": "application/json", "Origin": self.base,  # #13159
                                              **(headers or {})})
        try:
            with urllib.request.urlopen(req, timeout=10) as r:
                return r.status, json.loads(r.read())
        except urllib.error.HTTPError as e:
            with e:
                return e.code, json.loads(e.read())

    def begin(self, text: str = "What is on this afternoon?", thread: str | None = None,
              aid: str = "izzie", token: str | None = TOKEN, **extra: Any) -> tuple[int, Any]:
        body = {"text": text, "device_inference": device_turn.VERSION, **extra}
        if thread:
            body["thread_id"] = thread
        headers = {owner_route.OWNER_TOKEN_HEADER: token} if token else {}
        return self.call(f"/api/assistants/{aid}/chat/turn", body, headers=headers)

    def result(self, turn_id: str, raw: bytes, status: int = 200, rnd: str = "1",
               token: str | None = TOKEN) -> tuple[int, Any]:
        headers = {device_turn.ROUND_HEADER: rnd, device_turn.STATUS_HEADER: str(status)}
        if token:
            headers[owner_route.OWNER_TOKEN_HEADER] = token
        return self.call(f"/api/assistants/izzie/chat/turn/{turn_id}/bedrock-result", raw=raw, headers=headers)

    def thread_turn(self, tid: str, turn_id: str) -> dict[str, Any]:
        status, item = self.call(f"/api/assistants/izzie/threads/{tid}")
        self.assertEqual(status, 200, item)
        return next(t for t in item["turns"] if t["turn_id"] == turn_id)

    def logged(self) -> list[dict[str, Any]]:
        path = self.home / device_prompt.TURN_LOG
        return [json.loads(x) for x in path.read_text().splitlines()] if path.exists() else []


class AuthTests(DeviceCase):
    def test_owner_token_is_required_without_origin(self) -> None:
        for token in (None, "x" * 64):
            status, d = self.begin(token=token)
            self.assertEqual((status, d), (403, {"error": "owner_required"}))
        self.assertEqual(self.account_checks, 0, "no AWS call before the owner check")
        self.assertEqual(self.result("turn_0123456789abcdef", b"{}", token=None), (403, {"error": "owner_required"}))

    def test_unknown_version_is_422(self) -> None:
        status, d = self.call("/api/assistants/izzie/chat/turn", {"text": "hi", "device_inference": "v0"},
                              headers={owner_route.OWNER_TOKEN_HEADER: TOKEN})
        self.assertEqual((status, d), (422, {"error": "device_inference_unsupported"}))

    def test_without_the_account_suffix_every_sign_is_refused(self) -> None:
        self.srv.device_turns = device_turn.DeviceTurns(device_turn.DeviceConfig())
        self.assertEqual(self.begin(), (503, {"error": "signer_unavailable"}))


class NonIzzieTests(DeviceCase):
    allow = ["mock-a"]
    backend_mode = False

    def test_a_non_izzie_instance_is_422(self) -> None:
        status, d = self.begin(aid="mock-a")
        self.assertEqual((status, d), (422, {"error": "device_inference_unsupported"}))


@unittest.skipUnless(HAS_BOTOCORE, "botocore is not installed")
class BeginTests(DeviceCase):
    def test_signed_body_has_the_mac_prompt_and_no_tool_config(self) -> None:
        status, d = self.begin()
        self.assertEqual(status, 200, d)
        req = d["bedrock_request"]
        self.assertEqual(req["url"], device_turn.URL)
        self.assertEqual(d["model_id"], "us.anthropic.claude-sonnet-4-6")
        self.assertEqual(d["device_inference"], device_turn.VERSION)
        body = json.loads(base64.b64decode(req["body"]))
        self.assertNotIn("toolConfig", body)
        system = body["system"][0]["text"]
        self.assertTrue(system.startswith(INSTRUCTIONS.rstrip() + "\n\n---\nPrimary OKG: "), system[:120])
        self.assertIn("Your tools are read-only", system)
        self.assertIn("Current date and time: ", system)
        self.assertEqual(body["messages"], [{"role": "user", "content": [
            {"text": thread_names.ask_text("What is on this afternoon?")}]}])
        self.assertEqual(body["inferenceConfig"], {"maxTokens": 512})
        auth = req["headers"]["Authorization"]
        self.assertIn("SignedHeaders=content-type;host;x-amz-date,", auth)
        self.assertIn("/us-east-1/bedrock/aws4_request", auth)
        self.assertEqual(req["headers"]["Content-Type"], "application/json")
        self.assertEqual(self.thread_turn(d["thread"]["id"], d["turn_id"])["state"], "open")

    def test_the_replay_is_the_thread_s_logged_turns_only(self) -> None:
        _, first = self.begin()
        tid = first["thread"]["id"]
        self.assertEqual(self.result(first["turn_id"], converse("Two meetings."))[0], 200)
        device_prompt.append_turn(self.home, "other window", "other answer", "thr_" + "f" * 16, "x")
        _, second = self.begin("And tomorrow?", thread=tid)
        msgs = json.loads(base64.b64decode(second["bedrock_request"]["body"]))["messages"]
        self.assertEqual([m["role"] for m in msgs], ["user", "assistant", "user"])
        self.assertEqual(msgs[1]["content"][0]["text"], "Two meetings.")
        self.assertNotIn("other", json.dumps(msgs))

    def test_reply_feedback_is_context_only(self):
        _, first = self.begin()
        tid = first["thread"]["id"]
        turn = first["turn_id"]
        self.assertEqual(self.result(turn, converse("A plan.\nthread-name: Plans"))[0], 200)
        status, _ = self.call(f"/api/assistants/izzie/threads/{tid}/feedback",
                              {"turn_id": turn, "feedback": "up"})
        self.assertEqual(status, 200)
        _, next_turn = self.begin("Continue.", thread=tid)
        data = json.loads(base64.b64decode(next_turn["bedrock_request"]["body"]))
        self.assertIn("oldest first: helpful", data["system"][0]["text"])
        self.assertEqual([m["role"] for m in data["messages"]], ["user", "assistant", "user"])
        self.assertNotIn("Feedback on", json.dumps(data["messages"]))

    def test_expires_at_is_the_amz_date_plus_300_seconds(self) -> None:
        self.assertEqual(device_turn.expires_at("20261209T235900Z"), "2026-12-10T00:04:00Z")
        self.assertEqual(device_turn.expires_at("20261231T235800Z"), "2027-01-01T00:03:00Z")
        _, d = self.begin()
        signed = dt.datetime.strptime(d["bedrock_request"]["headers"]["X-Amz-Date"], "%Y%m%dT%H%M%SZ")
        self.assertEqual(d["expires_at"], (signed + dt.timedelta(seconds=300)).strftime("%Y-%m-%dT%H:%M:%SZ"))

    def test_a_wrong_account_is_503_and_opens_no_turn(self) -> None:
        self.srv.device_turns.signer = device_turn.Signer(SUFFIX, fake_creds, lambda c: self.account(c, "000000001111"))
        self.assertEqual(self.begin(), (503, {"error": "signer_unavailable"}))
        self.assertEqual(self.call("/api/threads")[1]["threads"], [])

    def test_no_credential_or_a_failed_account_check_is_503(self) -> None:
        def refused(_creds: Any) -> str:
            raise RuntimeError("STS refused")

        for signer in (device_turn.Signer(SUFFIX, lambda: None, self.account),
                       device_turn.Signer(SUFFIX, fake_creds, refused)):
            self.srv.device_turns.signer = signer
            self.assertEqual(self.begin(), (503, {"error": "signer_unavailable"}))
        self.assertEqual(self.account_checks, 0, "no account check without a credential")

    def test_a_second_open_turn_in_a_thread_is_429(self) -> None:
        _, d = self.begin()
        status, again = self.begin("again", thread=d["thread"]["id"])
        self.assertEqual((status, again), (429, {"error": "rate_limited"}))

    def test_eleven_signs_in_a_minute_is_429(self) -> None:
        for _ in range(device_turn.SIGNS_PER_MINUTE):
            self.assertEqual(self.begin()[0], 200)
        self.assertEqual(self.begin(), (429, {"error": "rate_limited"}))
        self.now[0] += 61
        self.assertEqual(self.begin()[0], 200)


@unittest.skipUnless(HAS_BOTOCORE, "botocore is not installed")
class SignatureTests(unittest.TestCase):
    def test_flipping_one_body_byte_changes_the_signature(self) -> None:
        signer = device_turn.Signer(SUFFIX, fake_creds, lambda _c: "00000000" + SUFFIX)
        body = device_prompt.converse_body("system", [], "question", 16)
        flipped = bytearray(body)
        flipped[-5] ^= 0x01
        with mock.patch("botocore.auth.get_current_datetime", return_value=FIXED.replace(tzinfo=None)):
            a, b, c = signer.sign(body), signer.sign(body), signer.sign(bytes(flipped))
        self.assertEqual(a["X-Amz-Date"], "20261209T235900Z")
        self.assertEqual(a["Authorization"], b["Authorization"], "same bytes, same date: same signature")
        self.assertNotEqual(a["Authorization"], c["Authorization"])


@unittest.skipUnless(HAS_BOTOCORE, "botocore is not installed")
class ResultTests(DeviceCase):
    def test_a_result_commits_once_and_a_different_body_conflicts(self) -> None:
        _, d = self.begin()
        tid, turn_id = d["thread"]["id"], d["turn_id"]
        reply = converse("You have two meetings.\nthread-name: Afternoon plans")
        ok = (200, {"committed": True, "turn_id": turn_id, "reply": "You have two meetings."})
        self.assertEqual(self.result(turn_id, reply), ok)
        self.assertEqual(self.result(turn_id, reply), ok, "a retry of the same body")
        self.assertEqual(self.result(turn_id, converse("Something else.")), (409, {"error": "result_conflict"}))
        log = self.logged()
        self.assertEqual(len(log), 1)
        self.assertEqual({k: log[0][k] for k in ("v", "thread_key", "origin")},
                         {"v": 1, "thread_key": tid, "origin": "device-reported"})
        self.assertEqual(log[0]["question"], thread_names.ask_text("What is on this afternoon?"))
        turn = self.thread_turn(tid, turn_id)
        self.assertEqual((turn["state"], turn["reply"]), ("done", "You have two meetings."))
        self.assertEqual(self.call(f"/api/assistants/izzie/threads/{tid}")[1]["name"], "Afternoon plans")

    # See #13169 criterion 2
    def test_a_device_turn_makes_no_console_call_and_adds_only_the_turn_log(self) -> None:
        # Memory is written only inside a console ask; a device turn makes no console call at all.
        before = set(self.home.rglob("*"))
        with mock.patch.object(console_backend.ConsoleBackend, "_call",
                               side_effect=console_backend.BackendError("no console in this test")) as call:
            _, d = self.begin()
            self.assertEqual(self.result(d["turn_id"], converse("Two meetings."))[0], 200)
        self.assertEqual(call.call_count, 0, call.call_args_list)
        self.assertEqual(set(self.home.rglob("*")) - before, {self.home / device_prompt.TURN_LOG})

    def test_a_spoken_yes_on_a_device_turn_can_approve_nothing(self) -> None:
        # #14811: no ask reaches the daemon, the model gets no tools, and the one record is not an owner turn.
        with mock.patch.object(console_backend.ConsoleBackend, "_call",
                               side_effect=console_backend.BackendError("no console in this test")) as call:
            status, d = self.begin("yes", spoken=True)
            self.assertEqual(status, 200, d)
            self.assertNotIn("toolConfig", json.loads(base64.b64decode(d["bedrock_request"]["body"])))
            self.assertEqual(self.call(f"/api/assistants/izzie/chat/stream/{d['turn_id']}"),
                             (409, {"error": "device_turn"}))
            self.assertEqual(self.result(d["turn_id"], converse("Done."))[0], 200)
        self.assertEqual(call.call_count, 0, call.call_args_list)
        self.assertEqual([t["origin"] for t in self.logged()], ["device-reported"])  # the daemon counts cli, chat_owner

    def test_the_reply_is_the_stored_display_text_without_a_request_fence(self) -> None:
        _, d = self.begin()
        fence = '```ta-request\n{"id": "r1", "question": "Which day?", "fields": [{"name": "day", "label": "Day", "kind": "text", "required": true}]}\n```'
        status, body = self.result(d["turn_id"], converse(f"Pick a day.\n\n{fence}\nthread-name: Days"))
        self.assertEqual((status, body["reply"]), (200, "Pick a day."))
        turn = self.thread_turn(d["thread"]["id"], d["turn_id"])
        self.assertTrue(turn["reply"].startswith("Pick a day."), turn["reply"])
        self.assertNotIn("thread-name", turn["reply"])
        self.assertEqual(turn["request"]["id"], "r1")

    def test_an_earlier_quoted_fence_and_the_tail_stay_in_the_reply(self) -> None:
        _, d = self.begin()
        quoted = '```ta-request\n{"id": "example"}\n```'
        fence = '```ta-request\n{"id": "r1", "question": "Which day?", "fields": [{"name": "day", "label": "Day", "kind": "text", "required": true}]}\n```'
        text = f"Format looks like:\n\n{quoted}\n\nThat is the shape.\n\n{fence}"
        status, body = self.result(d["turn_id"], converse(text))
        self.assertEqual(status, 200, body)
        self.assertIn(quoted, body["reply"])
        self.assertIn("That is the shape.", body["reply"])
        self.assertEqual(body["reply"], self.thread_turn(d["thread"]["id"], d["turn_id"])["reply"].rstrip(),
                         "two fences store no request, so nothing is stripped (as the web page draws it)")

    def test_an_invalid_closing_fence_with_no_request_stays_in_the_reply(self) -> None:
        _, d = self.begin()
        text = "Here you go.\n\n```ta-request\nnot json\n```"
        status, body = self.result(d["turn_id"], converse(text))
        self.assertEqual((status, body["reply"]), (200, text))
        self.assertNotIn("request", self.thread_turn(d["thread"]["id"], d["turn_id"]))

    def test_a_swept_turn_reports_a_refused_thread_write(self) -> None:
        _, d = self.begin()
        self.now[0] += device_turn.COMMIT_WINDOW + 1
        with mock.patch.object(threads.ThreadStore, "finish_turn", side_effect=WorkspaceError(500, "disk full")):
            self.srv.device_turns.sweep()
        stored = self.srv.device_turns._turns[d["turn_id"]].outcome
        self.assertEqual(stored[1:], (410, {"error": "turn_expired", "thread_saved": False}))
        self.assertEqual(self.result(d["turn_id"], converse("late")),
                         (410, {"error": "turn_expired", "thread_saved": False}))

    def test_a_refused_thread_write_is_reported_in_the_answer(self) -> None:
        _, d = self.begin()
        with mock.patch.object(threads.ThreadStore, "finish_turn", side_effect=WorkspaceError(500, "disk full")):
            first = self.result(d["turn_id"], converse("Two meetings."))
        self.assertEqual(first, (200, {"committed": True, "turn_id": d["turn_id"], "reply": "Two meetings.",
                                       "thread_saved": False}))
        self.assertEqual(self.result(d["turn_id"], converse("Two meetings.")), first, "the retry sees it too")

    def test_an_unwritable_turn_log_leaves_the_turn_open_and_a_retry_appends_once(self) -> None:
        _, d = self.begin()
        log = self.home / device_prompt.TURN_LOG
        log.write_bytes(b'{"v":1,"at":"x","question":"q","answer":"a')  # a Rust append cut short
        reply = converse("Two meetings.")
        self.assertEqual(self.result(d["turn_id"], reply), (500, {"error": "turn_log_unwritable"}))
        self.assertEqual(self.thread_turn(d["thread"]["id"], d["turn_id"])["state"], "open")
        log.write_bytes(log.read_bytes() + b'"}\n')  # the Rust loader's recovery, in effect
        self.assertEqual(self.result(d["turn_id"], reply)[0], 200)
        self.assertEqual(len(self.logged()), 2, "the old line and exactly one device line")
        self.assertEqual(self.logged()[1]["origin"], "device-reported")

    def test_the_ordinary_stream_of_a_device_turn_is_409(self) -> None:
        _, d = self.begin()
        status, body = self.call(f"/api/assistants/izzie/chat/stream/{d['turn_id']}")
        self.assertEqual((status, body), (409, {"error": "device_turn"}))

    def test_tool_use_and_a_second_round_are_409(self) -> None:
        _, d = self.begin()
        self.assertEqual(self.result(d["turn_id"], converse("x"), rnd="2"), (409, {"error": "rounds_unsupported"}))
        self.assertEqual(self.result(d["turn_id"], converse("x", stop="tool_use")), (409, {"error": "rounds_unsupported"}))
        self.assertEqual(self.thread_turn(d["thread"]["id"], d["turn_id"])["state"], "failed")
        self.assertEqual(self.logged(), [])

    def test_an_aws_error_settles_the_turn_failed_and_logs_nothing(self) -> None:
        _, d = self.begin()
        err = json.dumps({"message": "The security token included in the request is expired"}).encode()
        self.assertEqual(self.result(d["turn_id"], err, status=403), (200, {"committed": True, "turn_id": d["turn_id"]}),
                         "no reply on a non-200 status")
        turn = self.thread_turn(d["thread"]["id"], d["turn_id"])
        self.assertEqual(turn["state"], "failed")
        self.assertIn("403", turn["error"])
        self.assertEqual(self.logged(), [])

    def test_a_late_result_is_410_and_the_turn_failed(self) -> None:
        _, d = self.begin()
        self.now[0] += device_turn.COMMIT_WINDOW + 1
        self.assertEqual(self.result(d["turn_id"], converse("late")), (410, {"error": "turn_expired"}))
        self.assertEqual(self.thread_turn(d["thread"]["id"], d["turn_id"])["state"], "failed")
        self.assertEqual(self.logged(), [])

    def test_unknown_turn_and_bad_headers(self) -> None:
        self.assertEqual(self.result("turn_0123456789abcdef", converse("x")), (404, {"error": "unknown_turn"}))
        _, d = self.begin()
        self.assertEqual(self.result(d["turn_id"], converse("x"), status=0), (400, {"error": "bad_request"}))
        self.assertEqual(self.result(d["turn_id"], b"not json"), (400, {"error": "bad_request"}))
        self.assertEqual(self.thread_turn(d["thread"]["id"], d["turn_id"])["state"], "open", "a bad body settles nothing")


class PartialLineTests(unittest.TestCase):
    def test_an_append_never_joins_a_partial_last_line(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            (home / "stores").mkdir()
            log = home / device_prompt.TURN_LOG
            partial = b'{"v":1,"at":"x","question":"q","answer":"a'
            log.write_bytes(partial)
            with self.assertRaises(device_prompt.PromptError):
                device_prompt.append_turn(home, "q", "a", "thr_x", "t")
            self.assertEqual(log.read_bytes(), partial)
            log.write_bytes(b"")
            device_prompt.append_turn(home, "q", "a", "thr_x", "t")  # an empty log takes a line
            self.assertEqual(len(log.read_text().splitlines()), 1)


class PromptTests(unittest.TestCase):
    def test_the_schedule_block_says_an_edit_is_a_new_proposal_and_an_owner_delete(self) -> None:
        # #13920: the same two sentences as src/ask/prompt.rs `SCHEDULE_BLOCK`.
        for sentence in ("You cannot change a scheduled task.",
                         "To edit one, propose a new one and ask the owner to delete the old one."):
            self.assertIn(sentence, device_prompt.SCHEDULE_BLOCK)

    # #14325: the two copies are one text, so a zone rule changed in one place fails here.
    def test_the_schedule_block_is_the_rust_text(self) -> None:
        rust = (Path(__file__).resolve().parents[2] / "src" / "ask" / "prompt.rs").read_text(encoding="utf-8")
        literal = rust.split('const SCHEDULE_BLOCK: &str = "', 1)[1].split('";\n', 1)[0]
        text = re.sub(r"\\\n\s*", "", literal).replace(r"\"", '"').replace(r"\n", "\n")
        self.assertEqual(device_prompt.SCHEDULE_BLOCK, text)
        self.assertIn('add a top-level "tz" with its IANA name', text)

    def test_the_time_line_matches_the_rust_format(self) -> None:
        now = dt.datetime(2026, 12, 9, 18, 59, tzinfo=dt.timezone(dt.timedelta(hours=-5)))
        self.assertEqual(device_prompt.time_line(now),
                         "Current date and time: Wednesday, 2026-12-09 18:59 (UTC-05:00). Resolve today, tomorrow, "
                         "this week and other relative dates from it, never from memory.")

    def test_the_replay_window_keeps_the_newest_turns_within_both_limits(self) -> None:
        turns = [{"question": "q" * 10, "answer": "a" * 10, "n": i} for i in range(5)]
        self.assertEqual([t["n"] for t in device_prompt.replay_window(turns, 3, 1000)], [2, 3, 4])
        self.assertEqual([t["n"] for t in device_prompt.replay_window(turns, 20, 45)], [3, 4])
        self.assertEqual(device_prompt.replay_window(turns, 20, 19), [])


class TurnLogTests(unittest.TestCase):
    def test_an_append_waits_for_the_rust_writer_s_lock(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            (home / "stores").mkdir()
            log = home / device_prompt.TURN_LOG
            log.write_text("")
            holder = open(log, "ab")
            fcntl.flock(holder, fcntl.LOCK_EX)
            writer = threading.Thread(target=device_prompt.append_turn, args=(home, "q", "a", "thr_x", "t"))
            writer.start()
            writer.join(0.3)
            self.assertTrue(writer.is_alive(), "the append must wait for the lock")
            self.assertEqual(log.read_text(), "")
            fcntl.flock(holder, fcntl.LOCK_UN)
            holder.close()
            writer.join(5)
            line = json.loads(log.read_text())
            self.assertEqual(list(line), ["v", "at", "asked_at", "question", "answer", "thread_key", "origin"])


if __name__ == "__main__":
    unittest.main()
