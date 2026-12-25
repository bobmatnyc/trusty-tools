"""Dedicated relay tests with fake MCP, no real tmux or delivery."""
import os
from pathlib import Path
import secrets
import threading
from unittest.mock import Mock, patch

import architect_chat
import console_backend
import owner_requests
import owner_route
import thread_names
import server
import turn_post
from test_threads import ChatCase
from workspace import WorkspaceError

# See #12453: a reserved non-local origin. start() sets it on the built server, bypassing the
# --allow-origin parser on purpose; the parser's own tests live in test_assistants.AllowOriginTests.
REMOTE_ORIGIN = "https://remote.example"
TURN = "/api/assistants/architect/chat/turn"


class ArchitectTests(ChatCase):
    def start(self, defaults=None):
        env = patch.dict(os.environ, TA_ARCHITECT_ROOT="/test/architect")
        env.start()
        self.addCleanup(env.stop)
        backend = Mock(origin="test")
        backend.list_ids.return_value = ["assistant", "architect", "cto-assistant", "izzie", "researcher", "writing-assistant"]
        self.srv = server.make_server(port=0, delay=0, run_dir=self.run_dir, backend=backend,
                                      allow=backend.list_ids.return_value)
        self.srv.allow_origins = (REMOTE_ORIGIN,)  # already-parsed form; origin_allowed reads it per request
        self.base = "http://127.0.0.1:%d" % self.srv.server_address[1]
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.addCleanup(self.stop, self.srv)

    def test_scope_and_no_replay(self):
        self.assertEqual(self.call("/api/assistants")[1]["assistants"][1]["name"], "Architect")
        with patch("architect_chat.subprocess.run") as tmux, patch.object(architect_chat, "call") as tool:
            tool.side_effect = ["status", "queued id=abcdef012345 kind=question", "acknowledged", "follow-up"]
            turn = self.turn("architect", "Is this ready?")
            tid = turn["thread"]["id"]
            events = self.stream("architect", turn["turn_id"])
            self.assertIn(("chunk", {"text": "acknowledged"}), events)
            self.assertEqual(tmux.call_args.args[0][-3:], ["has-session", "-t", "=tm-architect"])
            self.restart()
            check = self.turn("architect", "/reply", tid)
            self.assertIn(("chunk", {"text": "follow-up"}), self.stream("architect", check["turn_id"]))
            fresh = self.turn("architect", "/reply")
            self.assertIn("no Architect request", self.stream("architect", fresh["turn_id"])[0][1]["text"])
            self.assertEqual([c.args[0] for c in tool.call_args_list],
                             ["architect_status", "architect_send", "architect_get_reply", "architect_get_reply"])
            self.assertEqual(tool.call_args.args[1]["id"], "abcdef012345")
            self.srv.backend.ask.assert_not_called()

    def test_rejects_indirect_requests(self):
        for extra in [{"kind": "digest"}, {"attachments": ["file"]}, {"text": "x"*3701},
                      {"device_inference": "bedrock-converse-v1"}]:
            code, _ = self.call("/api/assistants/architect/chat/turn", {"text": "x", **extra})
            self.assertEqual(code, 400)
        self.assertEqual(self.call("/api/assistants/architect/chat/turn", {"text": "x"},
                                   headers={"Origin": "https://other.invalid"})[0], 403)

    def test_allowed_remote_origin_needs_owner_token(self):
        # See #12453: REMOTE_ORIGIN passes origin_allowed, so only the Architect check can refuse it.
        token = secrets.token_hex(32)
        token_file = Path(self.tmp.name) / "owner-token"
        token_file.write_text(token + "\n")
        os.chmod(token_file, 0o600)
        self.srv.owner_route = owner_route.OwnerRoute(token_file)
        code, body = self.call(TURN, {"text": "x"}, headers={"Origin": REMOTE_ORIGIN})
        self.assertEqual((code, body), (403, {"error": "Open Architect on the local Mac or a paired owner device."}))
        code, body = self.call(TURN, {"text": "x"}, headers={"Origin": REMOTE_ORIGIN, owner_route.OWNER_TOKEN_HEADER: token})
        self.assertEqual(code, 200, body)
        self.assertIn("turn_id", body)

    def test_failed_check_after_delivery_is_not_queued(self):
        # See #12453: a poll error once a receipt exists names the receipt as a failure, never "queued".
        with patch("architect_chat.subprocess.run"), patch.object(architect_chat, "call") as tool:
            tool.side_effect = ["status", "queued id=abcdef012345 kind=question", "acknowledged"]
            turn = self.turn("architect", "Is this ready?")
            self.stream("architect", turn["turn_id"])
            tool.side_effect = OSError("architect unreachable")
            check = self.turn("architect", "/reply", turn["thread"]["id"])
            events = self.stream("architect", check["turn_id"])
        self.assertNotIn("chunk", [kind for kind, _ in events])
        errors = [data["error"] for kind, data in events if kind == "failure"]
        self.assertEqual(len(errors), 1, events)
        self.assertIn("Couldn’t reach Architect to check", errors[0])
        self.assertIn("delivered as abcdef012345", errors[0])
        self.assertEqual(tool.call_args.args, ("architect_get_reply", {"id": "abcdef012345", "wait_seconds": 5}))

    def test_unavailable_never_sends(self):
        with patch("architect_chat.subprocess.run", side_effect=OSError), patch.object(architect_chat, "call") as tool:
            turn = self.turn("architect", "Is this ready?")
            events = self.stream("architect", turn["turn_id"])
            self.assertEqual(events[0][0], "failure")
            tool.assert_not_called()

    def test_code_uses_scoped_ask_for_every_assistant_but_architect(self):
        # See #14124: Architect is refused in test_code_commands_are_refused_before_a_turn.
        backend = self.srv.backend
        backend.ask.return_value = console_backend.Answer("Check your owner session.", owner=False)
        with patch.object(architect_chat, "relay") as relay:
            for name in [n for n in backend.list_ids.return_value if n != "architect"]:
                for command in ("/code fix a test", "/code-status key1"):
                    with self.subTest(name=name, command=command):
                        turn = self.turn(name, command)
                        events = self.stream(name, turn["turn_id"])
                        self.assertIn(("no_write_tools", {}), events)
                        ask = backend.ask.call_args
                        self.assertEqual(ask.args[0], thread_names.ask_text(command))
                        self.assertEqual(ask.kwargs["instance"], name)
                        self.assertEqual(ask.kwargs["thread"], turn["thread"]["id"])
                        self.assertNotIn("kind", ask.kwargs)
            relay.assert_not_called()
            self.assertEqual(backend.ask.call_count, 10)

    def test_mention_is_still_advisory(self):
        with patch.object(architect_chat, "relay", return_value=("ok", None)) as relay:
            for text in ("Discuss /code", "/codebase overview"):
                turn = self.turn("architect", text)
                self.stream("architect", turn["turn_id"])
            self.assertEqual(relay.call_count, 2)
            self.srv.backend.ask.assert_not_called()

    def refused(self, status, body, *needles):
        # See #14124: a 409 naming the reason and the way in, with no turn stored and no model ask.
        self.assertEqual(status, 409, body)
        for needle in (*needles, "Architect chat"):
            self.assertIn(needle, body["error"])
        self.assertNotIn("marker question", body["error"])
        self.srv.backend.ask.assert_not_called()

    def test_code_commands_are_refused_before_a_turn(self):
        # See #14124.
        with patch.object(architect_chat, "relay") as relay:
            for text in ("/code marker question", "/code-status key1", "  /code\tmarker question", "/code"):
                with self.subTest(text=text):
                    status, body = self.call(TURN, {"text": text})
                    self.refused(status, body, "/code-status")
            relay.assert_not_called()
        self.assertEqual(self.listed("architect"), {})

    def test_post_turn_itself_sends_every_turn_to_the_relay(self):
        # See #14124: without check_turn in front, a coding command or an unset relay is no way to the model.
        assistant = self.srv.assistant("architect")
        self.srv.backend.ask.return_value = console_backend.Answer("from the model", owner=False)
        for root in ("/test/architect", ""):
            for text in ("/code fix a test", "/code-status key1", "hello"):
                with self.subTest(root=root, text=text), patch.dict(os.environ, TA_ARCHITECT_ROOT=root), \
                        patch.object(architect_chat, "relay", return_value=("from the relay", None)) as relay:
                    try:
                        turn = turn_post.post_turn(self.srv, assistant, {"text": text})["turn_id"]
                    except WorkspaceError as e:
                        self.fail(f"post_turn did not mark the turn as a relay turn: {e}")
                    self.assertEqual(assistant.kind_of(turn), architect_chat.KIND)
                    self.assertIn(("chunk", {"text": "from the relay"}), self.stream("architect", turn))
                    relay.assert_called_once()
                    self.srv.backend.ask.assert_not_called()

    def test_an_unconfigured_relay_refuses_and_never_asks_the_model(self):
        # See #14124: fail closed; the assistant stays in the picker.
        self.srv.backend.ask.return_value = console_backend.Answer("from the model", owner=False)
        for value in (None, ""):
            with self.subTest(value=value), patch.dict(os.environ):
                os.environ.pop("TA_ARCHITECT_ROOT")
                if value is not None:
                    os.environ["TA_ARCHITECT_ROOT"] = value
                for text in ("marker question", "/reply", "/code marker question"):
                    status, body = self.call(TURN, {"text": text})
                    self.refused(status, body, "relay not configured")
                self.assertIn("architect", [a["id"] for a in self.call("/api/assistants")[1]["assistants"]])
                turn = self.turn("izzie", "hello")
                self.assertIn(("chunk", {"text": "from the model"}), self.stream("izzie", turn["turn_id"]))
                self.srv.backend.ask.reset_mock()
        self.assertEqual(self.listed("architect"), {})

    def test_a_stored_turn_without_its_kind_or_relay_never_asks_the_model(self):
        # See #14124: a turn stored before the fix, or a relay switched off before the stream.
        self.srv.backend.ask.return_value = console_backend.Answer("from the model", owner=False)
        assistant = self.srv.assistant("architect")
        for name, kind, root in (("turn_lost", None, "/test/architect"), ("turn_off", "architect-direct", "")):
            with self.subTest(name=name), patch.dict(os.environ, TA_ARCHITECT_ROOT=root), \
                    patch("architect_chat.subprocess.run") as run:
                tid = assistant.threads.create()["id"]
                assistant.threads.add_turn(tid, name, "marker question", [])
                assistant.new_turn("marker question", [], name, thread_id=tid, kind=kind)
                events = self.stream("architect", name)
                self.assertEqual([e[0] for e in events], ["failure", "done"])
                self.assertIn("Architect chat", events[0][1]["error"])
                run.assert_not_called()
                self.srv.backend.ask.assert_not_called()

    def test_a_request_form_answer_is_refused_and_changes_nothing(self):
        # See #14124: only an older, non-relay reply can have left an open request.
        text = """```ta-request
{"id": "pick", "question": "Which?", "fields": [{"name": "f", "label": "F", "kind": "text", "required": true}]}
```"""
        extra = owner_requests.finished(text)
        self.assertIn("request", extra)
        for aid, want in (("architect", 409), ("izzie", 200)):
            with self.subTest(aid=aid):
                threads = self.srv.assistant(aid).threads
                tid = threads.create()["id"]
                threads.add_turn(tid, "turn_old", "older turn", [])
                threads.finish_turn(tid, "turn_old", text, None, **extra)
                status, body = self.call(f"/api/assistants/{aid}/threads/{tid}/turns/turn_old/request/answer",
                                         {"id": "pick", "values": {"f": "marker question"}})
                self.assertEqual(status, want, body)
                if aid == "architect":
                    self.refused(status, body, "direct messages")
                    self.assertEqual(threads.request_of(tid, "turn_old")["status"], "open")
                    self.assertEqual(len(threads.get(tid)["turns"]), 1)

    def test_the_docs_page_cannot_ask_architect(self):
        # See #14124: /api/docs/ask calls the console without a chat turn.
        (self.doc / "plan.md").write_text("# Plan\n\nFirst.\n")
        self.srv.doc_roots = server.doc_routes.DocRoots([self.doc])
        self.srv.backend.ask.return_value = console_backend.Answer("from the model", owner=False)
        ask = {"root": "0", "path": "plan.md", "scope": "document", "prompt": "marker question"}
        status, body = self.call("/api/docs/ask", {**ask, "assistant": "architect"})
        self.refused(status, body, "direct messages")
        status, body = self.call("/api/docs/ask", {**ask, "assistant": "izzie"})
        self.assertEqual((status, body.get("after")), (200, "from the model"), body)
