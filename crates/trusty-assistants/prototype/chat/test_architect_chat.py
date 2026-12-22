"""Dedicated relay tests with fake MCP, no real tmux or delivery."""
import os
from pathlib import Path
import secrets
import threading
from unittest.mock import Mock, patch

import architect_chat
import console_backend
import owner_route
import thread_names
import server
from test_threads import ChatCase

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

    def test_code_uses_scoped_ask_for_every_assistant(self):
        backend = self.srv.backend
        backend.ask.return_value = console_backend.Answer("Check your owner session.", owner=False)
        with patch.object(architect_chat, "relay") as relay:
            for name in backend.list_ids.return_value:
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
            self.assertEqual(backend.ask.call_count, 12)

    def test_mention_is_still_advisory(self):
        with patch.object(architect_chat, "relay", return_value=("ok", None)) as relay:
            for text in ("Discuss /code", "/codebase overview"):
                turn = self.turn("architect", text)
                self.stream("architect", turn["turn_id"])
            self.assertEqual(relay.call_count, 2)
            self.srv.backend.ask.assert_not_called()
