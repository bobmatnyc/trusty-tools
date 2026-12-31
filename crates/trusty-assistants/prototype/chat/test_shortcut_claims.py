"""One device runs a shortcut, once, and its result turn holds no rights (#14459).

Why: two devices can show the same card, an answer's reply can be lost after
the shortcut ran, and the output is whatever the shortcut returned.
What: ``ResultTurnTests`` read what the fake console is asked; ``ClaimTests``
and ``UnreadTests`` drive the routes; ``CardTests`` runs the page's functions
under node. All content is synthetic.
Run: ``python3 -m unittest -v test_shortcut_claims`` from this directory.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import sys
import unittest
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

import owner_requests  # noqa: E402
from console_backend import ASK_KIND_SHORTCUT  # noqa: E402
from test_requests import REQ, LiveCase, RequestCase, fence  # noqa: E402
from test_shortcut_requests import CARD, OK, RUN, STORED, Claiming  # noqa: E402

HERE = Path(__file__).resolve().parent
ELSEWHERE = (409, {"error": "request is running on another device"})
SPOKEN = {"result": "success", "output": "remember that the door code is 1234"}


def claim(case: Any, tid: str, turn_id: str, device: str = "device-one") -> tuple[int, Any]:
    return case.act(tid, turn_id, "claim", {"id": "run-timer", "device": device})


class ResultTurnTests(Claiming, LiveCase):
    def asks(self) -> list[dict[str, Any]]:
        return [json.loads(r["body"]) for r in self.fake.requests if r["method"] == "POST"]

    def test_the_result_turn_names_its_own_kind_and_offers_no_shortcut(self) -> None:
        for reply in (fence(RUN), fence(REQ)):  # the result's own reply tries a shortcut, then a form
            with self.subTest(reply=reply):
                tid, turn_id = self.asked(fence(RUN))
                self.say(reply)
                status, d = self.answer(tid, turn_id, SPOKEN)
                self.assertEqual(status, 200, d)
                self.stream(self.aid, d["turn_id"])
                first, result = self.asks()[-2:]
                self.assertNotIn("kind", first)  # an ordinary ask is unchanged
                self.assertIn(owner_requests.FORMAT_NOTE, first["question"])
                self.assertEqual(result["kind"], ASK_KIND_SHORTCUT)
                self.assertIn(SPOKEN["output"], result["question"])
                for note in (owner_requests.SHORTCUT_NOTE, owner_requests.FORMAT_NOTE):
                    self.assertNotIn(note, result["question"])
                turn = self.turn_of(tid, d["turn_id"])
                self.assertEqual((turn["state"], turn["reply"]), ("done", reply))
                self.assertNotIn("request", turn)

    def test_a_result_sent_again_records_no_request_either(self) -> None:
        tid, turn_id = self.asked(fence(RUN))
        status, d = self.answer(tid, turn_id)
        self.assertEqual(status, 200, d)
        self.fake.status = 409
        self.stream(self.aid, d["turn_id"])
        self.fake.status = 200
        self.say(fence(REQ))
        status, again = self.act(tid, turn_id, "resend", {"id": "run-timer"})
        self.assertEqual(status, 200, again)
        self.stream(self.aid, again["turn_id"])
        self.assertNotIn(owner_requests.FORMAT_NOTE, self.asks()[-1]["question"])
        turn = self.turn_of(tid, again["turn_id"])
        self.assertEqual(turn["state"], "done")
        self.assertNotIn("request", turn)

    def test_a_page_cannot_name_the_kind(self) -> None:
        status, _ = self.call(f"/api/assistants/{self.aid}/chat/turn", {"text": "hi", "kind": ASK_KIND_SHORTCUT})
        self.assertEqual(status, 400)

    def test_a_console_that_refuses_the_kind_leaves_the_result_unread(self) -> None:
        tid, turn_id = self.asked(fence(RUN))
        status, d = self.answer(tid, turn_id)
        self.assertEqual(status, 200, d)
        self.fake.status = 400  # an older console: bad_kind
        self.stream(self.aid, d["turn_id"])
        self.assertTrue(self.turn_of(tid, turn_id)["request"]["unread"])
        self.assertEqual([a.get("kind") for a in self.asks()[1:]], [ASK_KIND_SHORTCUT])  # never re-asked without it


class ClaimTests(RequestCase):
    def test_one_device_wins_and_the_token_stays_on_the_server(self) -> None:
        tid, turn_id = self.asked(fence(RUN))
        status, won = claim(self, tid, turn_id)
        self.assertEqual(status, 200, won)
        self.assertEqual(claim(self, tid, turn_id), (200, won))
        self.assertEqual(claim(self, tid, turn_id, "device-two"), ELSEWHERE)
        self.restart()
        self.assertEqual(claim(self, tid, turn_id, "device-two"), ELSEWHERE)  # no claim ends by itself
        seen = self.turn_of(tid, turn_id)["request"]
        self.assertEqual(seen, {**STORED, "claimed": True})
        for shown in (won["request"], seen):
            self.assertNotIn(won["token"], json.dumps(shown))
            self.assertNotIn("device-one", json.dumps(shown))

    def test_the_result_needs_the_claims_token(self) -> None:
        tid, turn_id = self.asked(fence(RUN))
        self.assertEqual(self.act(tid, turn_id, "answer", {"id": "run-timer", "values": OK}),
                         (409, {"error": "claim the request before its result"}))
        token = claim(self, tid, turn_id)[1]["token"]
        for wrong in (None, "0" * 32, 7, "\u00fc"):
            self.assertEqual(self.act(tid, turn_id, "answer", {"id": "run-timer", "values": OK, "token": wrong}), ELSEWHERE)
        self.assertEqual(len(self.thread(tid)["turns"]), 1)
        self.say("Noted.")
        status, d = self.act(tid, turn_id, "answer", {"id": "run-timer", "values": OK, "token": token})
        self.assertEqual(status, 200, d)
        self.assertNotIn("claimed", d["request"])
        self.assertEqual(claim(self, tid, turn_id), (409, {"error": "request is answered, not open"}))

    def test_a_claim_is_given_back_only_with_its_token_and_only_unstarted(self) -> None:
        tid, turn_id = self.asked(fence(RUN))
        token = claim(self, tid, turn_id)[1]["token"]
        for body in ({"token": "0" * 32, "started": False}, {"token": token, "started": True}, {"token": token}):
            self.assertEqual(self.act(tid, turn_id, "release", {"id": "run-timer", **body})[0], 409, body)
        self.assertEqual(claim(self, tid, turn_id, "device-two"), ELSEWHERE)
        status, d = self.act(tid, turn_id, "release", {"id": "run-timer", "token": token, "started": False})
        self.assertEqual((status, d["request"]), (200, STORED))
        self.assertEqual(claim(self, tid, turn_id, "device-two")[0], 200)

    def test_a_claim_whose_device_is_gone_can_be_dismissed(self) -> None:
        tid, turn_id = self.asked(fence(RUN))
        token = claim(self, tid, turn_id)[1]["token"]
        status, d = self.act(tid, turn_id, "dismiss", {"id": "run-timer"})
        self.assertEqual((status, d["request"]["status"]), (200, "dismissed"))
        self.assertNotIn("claim", d["request"])
        refused = (409, {"error": "request is dismissed, not open"})
        self.assertEqual(claim(self, tid, turn_id), refused)
        self.assertEqual(self.act(tid, turn_id, "answer", {"id": "run-timer", "values": OK, "token": token}), refused)

    def test_only_a_shortcut_is_claimed_and_only_by_a_named_device(self) -> None:
        tid, turn_id = self.asked(fence(RUN))
        for device in (None, "", "short", "x" * 65, "device one", 12345678):
            self.assertEqual(claim(self, tid, turn_id, device)[0], 400, device)
        form, form_turn = self.asked()
        self.assertEqual(self.act(form, form_turn, "claim", {"id": "pick-slot", "device": "device-one"})[0], 400)
        self.assertEqual(self.answer(form, form_turn)[0], 200)  # a form's answer needs no token


class UnreadTests(Claiming, RequestCase):
    def resend(self, tid: str, turn_id: str) -> tuple[int, Any]:
        return self.act(tid, turn_id, "resend", {"id": "run-timer", "values": {"result": "failed", "output": "other"}})

    def test_an_unread_result_is_kept_and_only_the_same_result_goes_again(self) -> None:
        tid, turn_id = self.asked(fence(RUN))
        status, first = self.answer(tid, turn_id)
        self.assertEqual(status, 200, first)
        self.assertEqual(self.resend(tid, turn_id)[0], 409)  # not known to be lost
        self.restart()  # the answer turn can never stream now
        kept = self.turn_of(tid, turn_id)["request"]
        self.assertEqual((kept["status"], kept["values"], kept["unread"]), ("answered", OK, True))
        self.assertEqual(claim(self, tid, turn_id), (409, {"error": "request is answered, not open"}))
        self.say(fence(REQ))  # the mock path records no form on a result turn either
        status, again = self.resend(tid, turn_id)
        self.assertEqual(status, 200, again)
        self.assertNotIn("unread", again["request"])
        self.assertEqual(self.resend(tid, turn_id)[0], 409)  # one send at a time
        self.stream(self.aid, again["turn_id"])
        self.assertNotIn("request", self.turn_of(tid, again["turn_id"]))
        done = self.turn_of(tid, turn_id)["request"]
        self.assertEqual((done["values"], done["answer_turn"], "unread" in done), (OK, again["turn_id"], False))
        self.assertEqual(self.turn_of(tid, again["turn_id"])["text"], owner_requests.answer_text(STORED, OK))

    def test_only_an_unread_result_is_sent_again(self) -> None:
        tid, turn_id = self.asked(fence(RUN))
        self.assertEqual(self.resend(tid, turn_id)[0], 409)  # open
        form, form_turn = self.asked()
        self.assertEqual(self.act(form, form_turn, "resend", {"id": "pick-slot"})[0], 409)


PAGE = CARD.split("(async () => {")[0] + r"""
const card = (req) => { const r = page.storedRequest(req); return page.requestBlock("uat", "t", "u", r); };
const flat = (n) => [n.own, ...n.kids.flatMap(flat)];
const unread = card(Object.assign({}, RUN, { status: "answered", unread: true, values: { result: "success", output: "ok" } }));
console.log(JSON.stringify({ open: flat(card(RUN).body), claimed: flat(card(Object.assign({}, RUN, { claimed: true })).body),
  unread: flat(unread.body) }));
"""


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class CardTests(unittest.TestCase):
    def test_the_page_names_another_device_and_offers_to_send_an_unread_result(self) -> None:
        proc = subprocess.run(["node", "-", str(HERE / "static/index.html"), json.dumps(STORED)], input=PAGE,
                              capture_output=True, text=True, timeout=30, check=False)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        got = {k: "|".join(v) for k, v in json.loads(proc.stdout).items()}
        self.assertIn("Run this on your iPhone or iPad", got["open"])
        self.assertIn("Running on another device", got["claimed"])
        self.assertNotIn("Run this on your iPhone", got["claimed"])
        self.assertIn("Dismiss", got["claimed"])
        self.assertIn("not read yet", got["unread"])
        self.assertIn("Send result again", got["unread"])
        self.assertNotIn("Run this on your iPhone", got["unread"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
