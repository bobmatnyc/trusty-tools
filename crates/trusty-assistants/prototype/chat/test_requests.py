"""Requests for a response: record, answer, dismiss and count (#12453 Part F).

Why: an assistant ends a turn with one ``ta-request`` fence; the chat records
it on the turn, takes the owner's answer or dismissal, and counts the open
ones. An answer must never be recorded when its owner turn is not.
What: ``ParseTests`` and ``AnswerFormatTests`` call ``owner_requests``
directly. The other classes start ``server.py`` in-process on a free loopback
port over a temp run dir (mock stream, or live against ``test_live``'s fake
console) and read the routes and the thread files. All content is synthetic.
Run: ``python3 -m unittest -v test_requests`` from this directory.
"""

from __future__ import annotations

import copy
import io
import json
import os
import sys
import threading
import types
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import console_backend  # noqa: E402
import mock_stream  # noqa: E402
import owner_requests  # noqa: E402
import request_routes  # noqa: E402
import test_live  # noqa: E402
import threads  # noqa: E402
import turn_stream  # noqa: E402
from test_threads import ChatCase  # noqa: E402

REQ = {"id": "pick-slot", "question": "Which slot suits the fixture review?", "fields": [
    {"name": "slot", "label": "Slot", "kind": "choice", "choices": ["morning", "afternoon"], "required": True},
    {"name": "remote", "label": "Remote?", "kind": "bool", "required": True},
    {"name": "note", "label": "Note", "kind": "text", "required": False},
]}
STORED = {"id": "pick-slot", "question": REQ["question"], "fields": REQ["fields"], "status": "open"}
VALUES = {"slot": "afternoon", "remote": False, "note": "bring the \"draft\"\nplease"}
ANSWER = 'Answer to request pick-slot:\nslot: "afternoon"\nremote: false\nnote: "bring the \\"draft\\"\\nplease"'


def fence(req: Any, lead: str = "I need one choice before I go on.") -> str:
    body = req if isinstance(req, str) else json.dumps(req)
    return f"{lead}\n\n```ta-request\n{body}\n```"


def with_(**changes: Any) -> dict[str, Any]:
    out = copy.deepcopy(REQ)
    out.update(changes)
    return out


def field(**changes: Any) -> dict[str, Any]:
    return {**{"name": "f", "label": "F", "kind": "text", "required": True}, **changes}


class ParseTests(unittest.TestCase):
    def test_a_valid_fence_at_the_end_is_a_request(self) -> None:
        self.assertEqual(owner_requests.parse(fence(REQ)), STORED)
        self.assertEqual(owner_requests.parse(fence(REQ) + "\n\n  \n"), STORED)  # whitespace after it is allowed

    def test_the_caps_are_inclusive(self) -> None:
        big = with_(id="r" * 64, question="q" * owner_requests.MAX_QUESTION,
                    fields=[field(name=f"f{i}") for i in range(owner_requests.MAX_FIELDS - 1)]
                    + [field(name="pick", kind="choice", choices=[f"c{i}" for i in range(owner_requests.MAX_CHOICES)])])
        self.assertIsNotNone(owner_requests.parse(fence(big)))

    def test_an_invalid_request_records_none(self) -> None:
        cases = {
            "bad JSON": fence('{"id": "x",'),
            "not an object": fence("[1, 2]"),
            "unknown kind": fence(with_(fields=[field(kind="date")])),
            "missing key": fence({k: v for k, v in REQ.items() if k != "fields"}),
            "extra key": fence(with_(extra=1)),
            "field missing required": fence(with_(fields=[{"name": "f", "label": "F", "kind": "text"}])),
            "field missing label": fence(with_(fields=[{"name": "f", "kind": "text", "required": True}])),
            "required not a bool": fence(with_(fields=[field(required="yes")])),
            "bad id": fence(with_(id="has space")),
            "long id": fence(with_(id="r" * 65)),
            "bad field name": fence(with_(fields=[field(name="a/b")])),
            "id with a trailing newline": fence(with_(id="pick\n")),  # #12453: the whole string must match
            "field name with a trailing newline": fence(with_(fields=[field(name="slot\n")])),
            "empty question": fence(with_(question="  ")),
            "question over cap": fence(with_(question="q" * (owner_requests.MAX_QUESTION + 1))),
            "no fields": fence(with_(fields=[])),
            "13 fields": fence(with_(fields=[field(name=f"f{i}") for i in range(owner_requests.MAX_FIELDS + 1)])),
            "no choices": fence(with_(fields=[field(kind="choice", choices=[])])),
            "21 choices": fence(with_(fields=[field(kind="choice", choices=[f"c{i}" for i in range(21)])])),
            "choice not text": fence(with_(fields=[field(kind="choice", choices=[1])])),
            "repeated choice": fence(with_(fields=[field(kind="choice", choices=["a", "a"])])),
            "choices on text": fence(with_(fields=[field(choices=["a"])])),
            "same name twice": fence(with_(fields=[field(), field()])),
            "label with newline": fence(with_(fields=[field(label="a\nb")])),
            "two fences": fence(REQ) + "\n\n" + fence(REQ, lead=""),
            "not last": fence(REQ) + "\n\nThanks.",
            "unclosed": fence(REQ)[: -len("```")],
            "over 8 KiB": fence(" " * owner_requests.MAX_BLOCK + json.dumps(REQ)),
        }
        for name, text in cases.items():
            self.assertIsNone(owner_requests.parse(text), name)
            self.assertEqual(owner_requests.finished(text), {}, name)


    def test_a_parser_recursion_error_records_none(self) -> None:
        # #12453: a stand-in for a deeply nested body; the depth that raises varies by Python version.
        with mock.patch.object(owner_requests, "json", overflowing_json()):
            self.assertIsNone(owner_requests.parse(fence(REQ)))
            self.assertEqual(owner_requests.finished(fence(REQ)), {})


def overflowing_json() -> types.SimpleNamespace:
    """``owner_requests``'s ``json`` with a ``loads`` that raises ``RecursionError``."""
    def loads(_text: str) -> Any:
        raise RecursionError("maximum recursion depth exceeded while decoding a JSON array")
    return types.SimpleNamespace(loads=loads, dumps=json.dumps)


class RouteTests(unittest.TestCase):
    def test_a_request_path_with_a_trailing_newline_is_no_route(self) -> None:
        # #12453: the path pattern matches the whole string; no handler is touched for a near miss.
        path = "/api/threads/thr_0000000000000001/turns/turn_1/request/answer"
        self.assertIsNotNone(request_routes.REQUEST_PATH_RE.fullmatch(path))
        self.assertFalse(request_routes.serve_post(None, None, path + "\n"))


class AnswerFormatTests(unittest.TestCase):
    def test_answer_text_is_the_documented_format(self) -> None:
        self.assertEqual(owner_requests.answer_text(STORED, VALUES), ANSWER)
        self.assertEqual(owner_requests.answer_text(STORED, {"slot": "morning", "remote": True}),
                         'Answer to request pick-slot:\nslot: "morning"\nremote: true\nnote: null')

    def test_values_are_checked_against_the_fields(self) -> None:
        fields = STORED["fields"]
        self.assertEqual(owner_requests.check_values(fields, VALUES), VALUES)
        self.assertEqual(owner_requests.check_values(fields, {"slot": "morning", "remote": True, "note": None}),
                         {"slot": "morning", "remote": True})
        bad = {
            "not an object": ["slot"],
            "unknown name": {**VALUES, "extra": "x"},
            "required missing": {"slot": "morning"},
            "required null": {"slot": None, "remote": True},
            "not a choice": {**VALUES, "slot": "evening"},
            "bool as text": {**VALUES, "remote": "false"},
            "text as number": {**VALUES, "note": 3},
            "text over cap": {**VALUES, "note": "n" * (owner_requests.MAX_VALUE + 1)},
        }
        for name, values in bad.items():
            with self.assertRaises(owner_requests.RequestError, msg=name):
                owner_requests.check_values(fields, values)
        req_text = [{"name": "why", "label": "Why", "kind": "text", "required": True}]
        with self.assertRaises(owner_requests.RequestError):
            owner_requests.check_values(req_text, {"why": "   "})


class RequestCase(ChatCase):
    aid = "mock-a"

    def say(self, text: str) -> None:
        """The mock assistant's next replies: ``text`` as one chunk."""
        self.srv.assistants.get(self.aid).script = (mock_stream.Text(text),)

    def asked(self, text: str = fence(REQ), thread: str | None = None) -> tuple[str, str]:
        """A finished turn whose reply is ``text``; its thread and turn ids."""
        self.say(text)
        d = self.turn(self.aid, "plan the fixture review", thread=thread)
        self.stream(self.aid, d["turn_id"])
        return d["thread"]["id"], d["turn_id"]

    def thread(self, tid: str) -> dict[str, Any]:
        status, d = self.call(f"/api/assistants/{self.aid}/threads/{tid}")
        self.assertEqual(status, 200, d)
        return d

    def turn_of(self, tid: str, turn_id: str) -> dict[str, Any]:
        return next(t for t in self.thread(tid)["turns"] if t["turn_id"] == turn_id)

    def act(self, tid: str, turn_id: str, action: str, body: Any) -> tuple[int, Any]:
        return self.call(f"/api/assistants/{self.aid}/threads/{tid}/turns/{turn_id}/request/{action}", body)

    def answer(self, tid: str, turn_id: str, values: Any = None, rid: str = "pick-slot") -> tuple[int, Any]:
        return self.act(tid, turn_id, "answer", {"id": rid, "values": VALUES if values is None else values})

    def log_len(self) -> int:
        return len(self.srv.assistants.get(self.aid).chat_log())


class RecordTests(RequestCase):
    def test_a_done_turn_records_its_request_and_keeps_the_reply_as_sent(self) -> None:
        self.say(fence(REQ))
        d = self.turn(self.aid, "plan the fixture review")
        events = self.stream(self.aid, d["turn_id"])
        turn = self.turn_of(d["thread"]["id"], d["turn_id"])
        self.assertEqual(turn["request"], STORED)
        self.assertEqual(turn["reply"], fence(REQ))  # byte for byte, the fence kept
        self.assertEqual("".join(e[1]["text"] for e in events if e[0] == "chunk"), fence(REQ))

    def test_a_reply_without_a_valid_fence_records_none_and_keeps_its_text(self) -> None:
        for text in ("No question this time.", fence(with_(fields=[field(kind="date")])),
                     fence(REQ) + "\n\n" + fence(REQ, lead="again"), fence(REQ) + "\n\nThanks."):
            tid, turn_id = self.asked(text)
            turn = self.turn_of(tid, turn_id)
            self.assertNotIn("request", turn, text)
            self.assertEqual(turn["reply"], text)

    def test_an_interrupted_turn_records_no_request(self) -> None:
        class Gone:  # the browser leaves at the tool step, after the whole fence was sent
            def __init__(self, srv: Any) -> None:
                self.server = srv

            def _send_event(self, event: str, _data: Any) -> None:
                if event == "tool":
                    raise BrokenPipeError

        assistant = self.srv.assistants.get(self.aid)
        d = self.turn(self.aid, "plan the fixture review")
        assistant.script = (mock_stream.Text(fence(REQ) + "\n"), mock_stream.Tool("lookup"))
        assistant.claim_turn(d["turn_id"])
        with self.assertRaises(BrokenPipeError):
            turn_stream.emit_script(Gone(self.srv), assistant, d["turn_id"])
        turn = self.turn_of(d["thread"]["id"], d["turn_id"])
        self.assertEqual(turn["state"], "interrupted")
        self.assertIsNotNone(owner_requests.parse(turn["reply"]))  # the whole fence was saved, and still no request
        self.assertNotIn("request", turn)


    def test_a_parser_recursion_error_records_none_and_saves_the_turn(self) -> None:
        # #12453: the error must not end the turn before it is saved.
        self.say(fence(REQ))
        d = self.turn(self.aid, "plan the fixture review")
        with mock.patch.object(owner_requests, "json", overflowing_json()):
            events = self.stream(self.aid, d["turn_id"])
        self.assertEqual(events[-1][0], "done")
        turn = self.turn_of(d["thread"]["id"], d["turn_id"])
        self.assertEqual((turn["state"], turn["reply"]), ("done", fence(REQ)))
        self.assertNotIn("request", turn)
        self.assertEqual(self.listed()[d["thread"]["id"]]["waiting"], 0)


class LiveCase(RequestCase):
    aid = "uat"

    def setUp(self) -> None:
        self.fake = test_live.FakeConsole()
        threading.Thread(target=self.fake.serve_forever, daemon=True).start()
        self.addCleanup(self.fake.server_close)
        self.addCleanup(self.fake.shutdown)
        self.backend = console_backend.ConsoleBackend(port=self.fake.server_address[1])
        super().setUp()

    def say(self, text: str) -> None:
        old = test_live.FAKE_ANSWER
        test_live.FAKE_ANSWER = text
        self.addCleanup(setattr, test_live, "FAKE_ANSWER", old)


class LiveRecordTests(LiveCase):
    def test_a_live_reply_records_its_request_under_its_name_line(self) -> None:
        tid, turn_id = self.asked(fence(REQ) + "\n\nthread-name: Fixture review")
        turn = self.turn_of(tid, turn_id)
        self.assertEqual((turn["request"], turn["reply"]), (STORED, fence(REQ)))
        self.assertEqual(self.listed()[tid]["waiting"], 1)

    def test_a_failed_turn_records_no_request(self) -> None:
        self.say(fence(REQ))
        self.fake.status = 409  # the ask daemon is busy
        tid, turn_id = self.asked(fence(REQ))
        turn = self.turn_of(tid, turn_id)
        self.assertEqual(turn["state"], "failed")
        self.assertNotIn("request", turn)
        self.assertEqual(self.listed()[tid]["waiting"], 0)


class AnswerRouteTests(RequestCase):
    def test_an_answer_posts_one_owner_turn_and_marks_the_request(self) -> None:
        tid, turn_id = self.asked()
        self.assertEqual(self.listed()[tid]["waiting"], 1)
        self.say("Noted, afternoon it is.")
        status, d = self.answer(tid, turn_id)
        self.assertEqual(status, 200, d)
        self.assertEqual(set(d), {"turn_id", "attachments", "thread", "request"})
        self.assertEqual(d["request"]["status"], "answered")
        self.assertEqual((d["request"]["values"], d["request"]["answer_turn"]), (VALUES, d["turn_id"]))
        self.assertEqual(d["thread"]["waiting"], 0)
        turns = self.thread(tid)["turns"]
        self.assertEqual([t["turn_id"] for t in turns], [turn_id, d["turn_id"]])
        self.assertEqual(turns[1]["text"], ANSWER)
        self.assertEqual(turns[0]["request"], d["request"])
        events = self.stream(self.aid, d["turn_id"])  # streams like any owner turn
        self.assertEqual(events[-1][0], "done")
        self.assertEqual(self.turn_of(tid, turn_id)["request"]["status"], "answered")

    def test_a_reused_request_id_resolves_to_one_request(self) -> None:
        tid, first = self.asked()
        _, second = self.asked(thread=tid)  # the same id again, on a later turn
        self.assertEqual(self.listed()[tid]["waiting"], 2)
        status, d = self.answer(tid, second)
        self.assertEqual(status, 200, d)
        self.assertEqual(self.turn_of(tid, first)["request"], STORED)  # the other one is untouched
        self.assertEqual(self.turn_of(tid, second)["request"]["status"], "answered")
        self.assertEqual(self.listed()[tid]["waiting"], 1)


class LiveAnswerTests(LiveCase):
    def test_a_failed_answer_turn_reopens_the_request(self) -> None:
        tid, turn_id = self.asked(fence(REQ))
        status, d = self.answer(tid, turn_id)
        self.assertEqual(status, 200, d)
        self.fake.status = 409  # the assistant is busy when the answer reaches it
        events = self.stream(self.aid, d["turn_id"])
        self.assertIn("failure", [e[0] for e in events])
        self.assertEqual(self.turn_of(tid, turn_id)["request"], STORED)  # exactly as it was
        self.assertEqual(self.listed()[tid]["waiting"], 1)
        self.fake.status = 200
        self.assertEqual(self.answer(tid, turn_id)[0], 200)  # the owner can answer again


    def test_a_failed_answer_turn_whose_save_fails_reports_the_save_error(self) -> None:
        # #12453: the client learns the request could not be reopened; stderr alone is not enough.
        tid, turn_id = self.asked(fence(REQ))
        status, d = self.answer(tid, turn_id)
        self.assertEqual(status, 200, d)
        self.fake.status = 409  # the ask fails ...
        folder = self.run_dir / self.aid / "threads"
        folder.chmod(0o500)  # ... and so does the write of its `failed` state
        self.addCleanup(folder.chmod, 0o700)
        events = self.stream(self.aid, d["turn_id"])
        failures = [e[1]["error"] for e in events if e[0] == "failure"]
        self.assertEqual(len(failures), 1, events)
        self.assertIn("not saved", failures[0])
        self.assertEqual(events[-1][0], "done")
        folder.chmod(0o700)
        self.restart()  # the answer turn is still `open` on disk; no process can finish it
        self.assertEqual(self.turn_of(tid, turn_id)["request"], STORED)
        self.assertEqual(self.turn_of(tid, d["turn_id"])["state"], "interrupted")
        self.fake.status = 200
        self.assertEqual(self.answer(tid, turn_id)[0], 200)


class InterruptedAnswerTests(RequestCase):
    def test_an_interrupted_answer_turn_reopens_the_request(self) -> None:
        # #12453: a cancelled answer turn that never streamed puts its request back exactly as stored.
        tid, turn_id = self.asked()
        status, d = self.answer(tid, turn_id)
        self.assertEqual(status, 200, d)
        status, body = self.call(f"/api/assistants/{self.aid}/chat/cancel/{d['turn_id']}", {})
        self.assertEqual((status, body.get("state")), (200, "interrupted"), body)
        self.assertEqual(self.turn_of(tid, d["turn_id"])["state"], "interrupted")
        self.assertEqual(self.turn_of(tid, turn_id)["request"], STORED)
        self.assertEqual(self.listed()[tid]["waiting"], 1)


class RestartTests(RequestCase):
    def test_an_answer_whose_turn_died_in_a_restart_is_open_again(self) -> None:
        # #12453: the server restarts before the answer streams; no process can finish that turn.
        tid, turn_id = self.asked()
        status, d = self.answer(tid, turn_id)
        self.assertEqual(status, 200, d)
        self.restart()
        self.assertEqual(self.turn_of(tid, turn_id)["request"], STORED)
        self.assertEqual(self.listed()[tid]["waiting"], 1)
        self.assertEqual(self.turn_of(tid, d["turn_id"])["state"], "interrupted")
        self.assertEqual(self.answer(tid, turn_id)[0], 200)

    def test_a_done_answer_turn_and_its_request_survive_a_restart_unchanged(self) -> None:
        tid, turn_id = self.asked()
        _, d = self.answer(tid, turn_id)
        self.say("Noted, afternoon it is.")
        self.assertEqual(self.stream(self.aid, d["turn_id"])[-1][0], "done")
        path = self.run_dir / self.aid / "threads" / f"{tid}.json"
        on_disk, before = path.read_bytes(), self.thread(tid)
        self.restart()
        self.assertEqual((path.read_bytes(), self.thread(tid)), (on_disk, before))
        self.assertEqual(self.turn_of(tid, turn_id)["request"]["status"], "answered")

    def test_a_repair_that_cannot_be_saved_still_starts_and_shows_the_request_open(self) -> None:
        # #12453: the file keeps the dead turn; memory reopens the request, so it is never shown delivered.
        tid, turn_id = self.asked()
        self.assertEqual(self.answer(tid, turn_id)[0], 200)
        folder = self.run_dir / self.aid / "threads"
        on_disk = (folder / f"{tid}.json").read_bytes()
        folder.chmod(0o500)
        self.addCleanup(folder.chmod, 0o700)
        with mock.patch.object(threads.sys, "stderr", new_callable=io.StringIO) as err:
            self.restart()
        self.assertIn(f"thread {tid} not saved", err.getvalue())
        self.assertEqual((folder / f"{tid}.json").read_bytes(), on_disk)
        self.assertEqual(self.turn_of(tid, turn_id)["request"], STORED)
        self.assertEqual(self.listed()[tid]["waiting"], 1)
        status, refused = self.answer(tid, turn_id)
        self.assertEqual(status, 500, refused)
        self.assertIn("not saved", refused["error"])
        folder.chmod(0o700)
        self.assertEqual(self.answer(tid, turn_id)[0], 200)  # the next write carries the repair


class BranchTests(RequestCase):
    def test_a_branch_copies_no_request(self) -> None:
        # #12453: one question is answerable in one thread; the copied reply keeps its fence.
        tid, asked = self.asked()
        self.say("Plain reply.")
        later = self.turn(self.aid, "and then", thread=tid)
        self.stream(self.aid, later["turn_id"])
        parent_before = self.thread(tid)
        status, child = self.call(f"/api/assistants/{self.aid}/threads",
                                  {"parent": tid, "from_turn": later["turn_id"], "from_part": "reply"})
        self.assertEqual(status, 200, child)
        cid = child["id"]
        self.assertEqual((child["waiting"], self.listed()[cid]["waiting"]), (0, 0))
        copied = self.turn_of(cid, asked)
        self.assertNotIn("request", copied)
        self.assertEqual(copied["reply"], fence(REQ))  # the fence text is copied as is
        self.assertEqual(self.answer(cid, asked), (404, {"error": "unknown request"}))
        self.assertEqual(self.act(cid, asked, "dismiss", {"id": "pick-slot"}), (404, {"error": "unknown request"}))
        self.assertEqual(self.thread(tid), parent_before)  # the parent's request is untouched
        self.assertEqual(self.listed()[tid]["waiting"], 1)
        _, raised = self.asked(thread=cid)  # a new turn in the child raises a request as usual
        self.assertEqual(self.listed()[cid]["waiting"], 1)
        self.assertEqual(self.answer(cid, raised)[0], 200)


class AnswerRefusalTests(RequestCase):
    """Every refusal leaves the thread file and the turn table as they were (S5)."""

    def refused(self, tid: str, turn_id: str, want: int, reason: str, **kw: Any) -> None:
        before, log = self.thread(tid), self.log_len()
        path = self.run_dir / self.aid / "threads" / f"{tid}.json"
        on_disk = path.read_bytes()
        status, d = self.answer(tid, turn_id, **kw)
        self.assertEqual((status, d), (want, {"error": reason}))
        self.assertEqual(self.thread(tid), before)
        self.assertEqual(path.read_bytes(), on_disk)
        self.assertEqual(self.log_len(), log)

    def test_invalid_values_are_refused(self) -> None:
        tid, turn_id = self.asked()
        self.refused(tid, turn_id, 400, "field remote is true or false", values={**VALUES, "remote": "no"})
        self.refused(tid, turn_id, 400, "field slot is not one of its choices", values={**VALUES, "slot": "night"})
        self.refused(tid, turn_id, 400, "field slot is required", values={"remote": True})
        self.refused(tid, turn_id, 400, "unknown field when", values={**VALUES, "when": "now"})

    def test_an_unknown_request_is_refused(self) -> None:
        tid, turn_id = self.asked()
        self.refused(tid, turn_id, 404, "unknown request", rid="other-id")
        _, plain = self.asked("No question.", thread=tid)
        self.refused(tid, plain, 404, "unknown request")
        self.refused(tid, "turn_0000000000000000", 404, f"turn turn_0000000000000000 is not in thread {tid}")
        status, d = self.answer("thr_0000000000000000", turn_id)
        self.assertEqual((status, d), (404, {"error": "unknown thread"}))

    def test_a_second_answer_is_refused_and_posts_no_turn(self) -> None:
        tid, turn_id = self.asked()
        self.assertEqual(self.answer(tid, turn_id)[0], 200)
        self.refused(tid, turn_id, 409, "request is answered, not open")

    def test_a_dismissed_request_cannot_be_answered(self) -> None:
        tid, turn_id = self.asked()
        self.assertEqual(self.act(tid, turn_id, "dismiss", {"id": "pick-slot"})[0], 200)
        self.refused(tid, turn_id, 409, "request is dismissed, not open")

    def test_a_busy_assistant_refuses_the_answer(self) -> None:
        tid, turn_id = self.asked()
        assistant = self.srv.assistants.get(self.aid)
        assistant.begin()  # a turn is streaming
        self.addCleanup(assistant.end)
        self.refused(tid, turn_id, 409, "assistant is busy; answer when its turn ends")

    def test_a_failed_write_refuses_the_answer(self) -> None:
        tid, turn_id = self.asked()
        folder = self.run_dir / self.aid / "threads"
        before, log = self.thread(tid), self.log_len()
        folder.chmod(0o500)
        self.addCleanup(folder.chmod, 0o700)
        status, d = self.answer(tid, turn_id)
        self.assertEqual(status, 500, d)
        self.assertIn("not saved", d["error"])
        self.assertEqual((self.thread(tid), self.log_len()), (before, log))


class DismissTests(RequestCase):
    def test_dismiss_marks_the_request_and_posts_no_turn(self) -> None:
        tid, turn_id = self.asked()
        log = self.log_len()
        status, d = self.act(tid, turn_id, "dismiss", {"id": "pick-slot"})
        self.assertEqual(status, 200, d)
        self.assertEqual(d["request"]["status"], "dismissed")
        self.assertEqual(d["thread"]["waiting"], 0)
        self.assertEqual(len(self.thread(tid)["turns"]), 1)
        self.assertEqual(self.log_len(), log)
        self.assertEqual(self.turn_of(tid, turn_id)["request"]["status"], "dismissed")

    def test_dismissing_a_request_that_is_not_open_is_refused(self) -> None:
        tid, turn_id = self.asked()
        self.assertEqual(self.act(tid, turn_id, "dismiss", {"id": "pick-slot"})[0], 200)
        self.assertEqual(self.act(tid, turn_id, "dismiss", {"id": "pick-slot"}),
                         (409, {"error": "request is dismissed, not open"}))
        other, answered = self.asked()
        self.assertEqual(self.answer(other, answered)[0], 200)
        self.assertEqual(self.act(other, answered, "dismiss", {"id": "pick-slot"}),
                         (409, {"error": "request is answered, not open"}))
        self.assertEqual(self.act(other, answered, "dismiss", {"id": "nope"}), (404, {"error": "unknown request"}))


class WaitingTests(RequestCase):
    def test_threads_list_counts_open_requests_per_thread(self) -> None:
        a, a1 = self.asked()
        self.asked(thread=a)
        b, _ = self.asked("No question.")
        c, c1 = self.asked()
        listed = self.listed()
        self.assertEqual({t: listed[t]["waiting"] for t in (a, b, c)}, {a: 2, b: 0, c: 1})
        self.act(a, a1, "dismiss", {"id": "pick-slot"})
        self.answer(c, c1)
        listed = self.listed()
        self.assertEqual({t: listed[t]["waiting"] for t in (a, b, c)}, {a: 1, b: 0, c: 0})

    def test_an_old_thread_file_lists_with_waiting_zero_and_is_not_rewritten(self) -> None:
        folder = self.run_dir / self.aid / "threads"
        folder.mkdir(parents=True, exist_ok=True)
        tid = "thr_00000000000000aa"
        old = {"id": tid, "assistant": self.aid, "name": "Fixture plan", "name_source": "model",
               "project": "Unsorted", "project_source": "unsorted", "parent": None, "origin": "owner",
               "from_turn": None, "from_part": None, "created": 1.0, "updated": 2.0,
               "turns": [{"turn_id": "turn_00000000000000aa", "text": "hello", "attachments": [], "at": 1.5,
                          "reply": "Hi.", "viz": None, "state": "done"}]}
        path = folder / f"{tid}.json"
        path.write_text(json.dumps(old), encoding="utf-8")
        os.utime(path, (1_000_000, 1_000_000))
        on_disk = path.read_bytes()
        self.restart()
        self.assertEqual(self.listed()[tid]["waiting"], 0)
        self.assertNotIn("request", self.thread(tid)["turns"][0])
        self.assertEqual(path.read_bytes(), on_disk)
        self.assertEqual(path.stat().st_mtime, 1_000_000)


class OpenRequestTests(RequestCase):
    def test_an_open_request_blocks_no_turn(self) -> None:
        tid, _ = self.asked()
        self.say("Plain reply.")
        same = self.turn(self.aid, "something else meanwhile", thread=tid)  # asserts 200
        self.assertEqual(self.stream(self.aid, same["turn_id"])[-1][0], "done")
        other = self.turn(self.aid, "a new topic")
        self.assertEqual(self.stream(self.aid, other["turn_id"])[-1][0], "done")
        self.turn("mock-b", "another assistant")
        self.assertEqual(self.listed()[tid]["waiting"], 1)


class StoreTests(unittest.TestCase):
    def test_an_answer_and_its_turn_are_one_write(self) -> None:
        import tempfile
        with tempfile.TemporaryDirectory() as tmp:
            store = threads.ThreadStore(Path(tmp), "mock-a")
            tid = store.create()["id"]
            store.add_turn(tid, "turn_1", "q", [])
            store.finish_turn(tid, "turn_1", fence(REQ), None, **owner_requests.finished(fence(REQ)))
            store.folder.chmod(0o500)
            try:
                with self.assertRaises(threads.ThreadError):
                    store.add_turn(tid, "turn_2", ANSWER, [], answers=("turn_1", "pick-slot", VALUES))
            finally:
                store.folder.chmod(0o700)
            item = store.get(tid)
            self.assertEqual(([t["turn_id"] for t in item["turns"]], item["turns"][0]["request"]), (["turn_1"], STORED))

    def test_a_second_answer_at_the_store_is_refused_under_the_lock(self) -> None:
        # #12453: a racing answer passes the route's check; the store's check under the lock refuses it.
        import tempfile
        with tempfile.TemporaryDirectory() as tmp:
            store = threads.ThreadStore(Path(tmp), "mock-a")
            tid = store.create()["id"]
            store.add_turn(tid, "turn_1", "q", [])
            store.finish_turn(tid, "turn_1", fence(REQ), None, **owner_requests.finished(fence(REQ)))
            store.add_turn(tid, "turn_2", ANSWER, [], answers=("turn_1", "pick-slot", VALUES))
            path = Path(tmp) / f"{tid}.json"
            on_disk, before = path.read_bytes(), store.get(tid)
            with self.assertRaises(threads.ThreadError) as refused:
                store.add_turn(tid, "turn_3", ANSWER, [], answers=("turn_1", "pick-slot", VALUES))
            self.assertEqual(refused.exception.status, 409)
            self.assertEqual((path.read_bytes(), store.get(tid)), (on_disk, before))


if __name__ == "__main__":
    unittest.main(verbosity=2)
