"""Feedback is metadata on a single saved assistant reply, never an owner answer."""
import json
import threading
import console_backend
from test_live import FakeConsole, FAKE_ANSWER
from test_threads import ChatCase
from thread_names import split_name, ask_text
from threads import reply_key


class FeedbackTests(ChatCase):
    def test_scope_and_state(self):
        first = self.turn("mock-a", "example")
        tid = first["thread"]["id"]
        path = f"/api/assistants/mock-a/threads/{tid}"
        rating = {"turn_id": first["turn_id"], "feedback": "up"}
        self.assertEqual(409, self.call(path + "/feedback", rating)[0])
        self.stream("mock-a", first["turn_id"])
        for invalid in ("yes", "approve", True, None, []):
            self.assertEqual(400, self.call(path + "/feedback", {**rating, "feedback": invalid})[0])
        self.assertEqual(400, self.call(path + "/feedback", {**rating, "message": "yes"})[0])
        self.assertEqual(404, self.call(path.replace("mock-a", "mock-b") + "/feedback", rating)[0])
        self.assertEqual(404, self.call(path + "/feedback", {**rating, "turn_id": "missing"})[0])
        for vote in ("up", "up", "down"):
            status, receipt = self.call(path + "/feedback", {**rating, "feedback": vote})
            self.assertEqual((status, receipt), (200, {**rating, "assistant": "mock-a", "thread_id": tid, "feedback": vote}))
        self.restart()
        turns = self.call(path)[1]["turns"]
        self.assertEqual(len(turns), 1)
        self.assertEqual(turns[0]["feedback"], "down")
        fork = self.call("/api/assistants/mock-a/threads", {"parent": tid, "from_turn": first["turn_id"]})[1]
        self.assertNotIn("feedback", self.call(path.replace(tid, fork["id"]))[1]["turns"][0])
        self.assertEqual(200, self.call(path + "/feedback", {**rating, "feedback": "none"})[0])
        self.assertNotIn("feedback", self.call(path)[1]["turns"][0])

    def test_delivery(self):
        fake = FakeConsole()
        threading.Thread(target=fake.serve_forever, daemon=True).start()
        self.addCleanup(self.stop, fake)
        self.backend = console_backend.ConsoleBackend(port=fake.server_address[1])
        self.restart()
        first = self.turn("uat", "my question")
        tid = first["thread"]["id"]
        self.stream("uat", first["turn_id"])
        path = f"/api/assistants/uat/threads/{tid}/feedback"
        rating = {"turn_id": first["turn_id"], "feedback": "down"}
        before = len(fake.requests)
        self.assertEqual(200, self.call(path, rating)[0])
        self.assertEqual(before, len(fake.requests))
        for thread in [None, tid, tid]:
            next_turn = self.turn("uat", "follow up", thread)
            self.stream("uat", next_turn["turn_id"])
            body = json.loads(next(req["body"] for req in reversed(fake.requests) if req["method"] == "POST"))
            self.assertEqual(body["question"], ask_text("follow up"))
            if thread is not None and rating["feedback"] == "down":
                self.assertEqual(body["reply_feedback"], [[reply_key("my question", split_name(FAKE_ANSWER)[0]), False]])
                rating["feedback"] = "none"
                self.assertEqual(200, self.call(path, rating)[0])
            else:
                self.assertNotIn("reply_feedback", body)
