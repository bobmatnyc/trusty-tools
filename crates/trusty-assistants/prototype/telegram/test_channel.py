import threading
import sys
from pathlib import Path
from unittest.mock import patch

from channel import Channel
from transport import Chat
from setup_bot import key

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "chat"))
from test_requests import RequestCase


class Bot:
    def __init__(self, num=12):
        self.username = "ta_mock_b_bot" if num == 88 else "ta_mock_a_bot"
        self.num = num
        self.messages = []
        self.voices = []

    def call(self, method, **params):
        if method == "getMe":
            return dict(id=self.num, username=self.username, is_bot=True)
        if method in ("sendMessageDraft", "sendChatAction"):
            return True
        if method == "sendMessage":
            self.messages.append(params)
            return {"message_id": len(self.messages)}
        assert method == "answerCallbackQuery"

    def speak(self, owner, text):
        self.voices.append((owner, text))

    def audio(self, note):
        return b"fixture"


def message(n, **kw):
    return {
        "update_id": n,
        "message": {"chat": {"id": 42, "type": "private"}, "from": {"id": 42}, **kw},
    }


def click(bot, i, n, index=0):
    data = bot.messages[i - 1]["reply_markup"]["inline_keyboard"][0][index][
        "callback_data"
    ]
    return {
        "update_id": n,
        "callback_query": {
            "id": str(n),
            "from": {"id": 42},
            "data": data,
            "message": {"chat": {"id": 42, "type": "private"}, "message_id": i},
        },
    }


class Telegram(RequestCase):
    def setUp(self):
        super().setUp()
        self.db = self.run_dir.parent / "bot.db"
        self.bot = Bot()
        self.chat = Chat(self.aid, self.srv.server_address[1], "https://example.org/")
        self.now = 123
        self.c = self.channel()

    def channel(self):
        c = Channel(self.db, self.bot, self.chat, "ta_mock_a_bot", 42, lambda: self.now)
        self.addCleanup(c.db.close)
        return c

    def test_bot_and_assistant_are_unique(self):
        self.assertNotEqual(key("izzie"), key("home-assistant"))
        with self.assertRaises(ValueError):
            Channel(self.db, self.bot, Chat("mock-b"), "ta_mock_a_bot", 42)
        with self.assertRaises(ValueError):
            Channel(self.db, Bot(20), self.chat, "ta_mock_a_bot", 42)
        with self.assertRaises(ValueError):
            Channel(self.db, self.bot, self.chat, "wrong_bot", 42)

    def test_private_chat_and_resume(self):
        self.say("fixture reply")
        self.c.handle(message(1, text="not me", **{"from": {"id": 44}}))
        self.c.handle(message(2, text="group", chat={"type": "group", "id": 42}))
        self.assertEqual([], self.bot.messages)
        self.c.handle(message(3, text="hello"))
        self.assertEqual("fixture reply", self.bot.messages[0]["text"])
        tid = self.c.state()[0]
        c = self.channel()
        c.handle(message(3, text="duplicate"))
        c.handle(message(4, text="next"))
        self.assertEqual(2, len(self.thread(tid)["turns"]))
        c.handle(message(5, text="/new"))
        c.handle(message(6, text="different"))
        self.assertNotEqual(tid, c.state()[0])

    def test_failing_typing_and_draft_still_deliver_and_store_the_reply(self):
        # #14098: both status calls raise; both were tried, and the exact reply still lands.
        reply = "Exact final reply: 2**3 = 8"
        self.say(reply)
        real = self.bot.call
        tried, drafted = [], threading.Event()

        def call(method, **params):
            if method in ("sendMessageDraft", "sendChatAction"):
                tried.append(method)
                if method == "sendMessageDraft":
                    drafted.set()
                raise RuntimeError("Telegram unavailable")
            return real(method, **params)

        self.bot.call = call
        tool = {"state": "running", "name": "web_search"}
        ask = self.chat.ask

        def stepped(text, tid=None, *, progress=None):
            if progress:  # code with no preview passes none
                progress("inference", {"state": "running"})  # a draft has text to send
                progress("tool", tool)
            drafted.wait(2)  # a real turn outlasts the worker's first two ticks
            return ask(text, tid, progress=progress)

        with patch("activity.MIN_INTERVAL", 0.01), patch.object(self.chat, "ask", stepped):
            self.c.handle(message(1, text="hello"))
        self.assertEqual(sorted(set(tried)), ["sendChatAction", "sendMessageDraft"])
        self.assertEqual([m["text"] for m in self.bot.messages], [reply])
        tid = self.c.state()[0]
        self.assertIsNotNone(tid)
        turns = self.thread(tid)["turns"]
        self.assertEqual(1, len(turns))
        self.assertEqual("hello", turns[0]["text"])

    def test_voice_review(self):
        self.say("Thursday")
        with (
            patch("channel.importlib.util.find_spec"),
            patch("voice.transcribe", return_value="When is the meeting?"),
        ):
            self.c.handle(message(1, voice={"duration": 1}))
            self.assertIsNone(self.c.state()[0])
            self.c.handle(click(self.bot, 1, 2, 1))
            self.c.handle(click(self.bot, 1, 3))
            self.assertFalse(self.bot.voices)
            self.c.handle(message(4, voice={"duration": 1}))
            self.c.handle(click(self.bot, 2, 5))
            self.assertEqual([(42, "Thursday")], self.bot.voices)

    def test_pending_action_never_becomes_an_approval(self):
        self.say("Pending action pa-example (reply yes to approve):\nprivate details")
        self.c.handle(message(1, text="example"))
        out = self.bot.messages[0]
        self.assertNotIn("private details", out["text"])
        self.assertNotIn("callback_data", str(out))

    def test_stale_or_wrong_message_callback(self):
        self.say("Not sent")
        with (
            patch("channel.importlib.util.find_spec"),
            patch("voice.transcribe", return_value="sample"),
        ):
            self.c.handle(message(1, voice={"duration": 1}))
        forged = click(self.bot, 1, 2)
        forged["callback_query"]["message"]["message_id"] = 1234
        self.c.handle(forged)
        self.now += 901
        self.c.handle(click(self.bot, 1, 3))
        self.assertIsNone(self.c.state()[0])
        self.assertEqual([], self.bot.voices)

    def test_separate_bots_route_same_user(self):
        bot = Bot(88)
        other = Channel(
            self.db, bot, Chat("mock-b", self.chat.port), "ta_mock_b_bot", 42
        )
        self.addCleanup(other.db.close)
        self.c.handle(message(1, text="personal"))
        other.handle(message(1, text="work"))
        self.assertNotEqual(self.c.state()[0], other.state()[0])
        self.assertEqual("personal", self.thread(self.c.state()[0])["turns"][0]["text"])
        self.assertEqual(
            "work", other.chat.thread(other.state()[0])["turns"][0]["text"]
        )

    def test_open_in_ta_is_read_only(self):
        import json
        import subprocess
        import tempfile
        from test_threads_client import HARNESS, PAGE

        script = (
            HARNESS.split("  out.before =")[0]
            .replace(
                "new Function(code)();",
                'location.hash = "#thread/uat/" + THREAD.id; new Function(code)();',
            )
            .replace(
                "  return { ok: true,",
                "  if (url.endsWith(THREAD.id)) body = {...THREAD, turns: []};\n  return { ok: true,",
            )
        )
        script += "  await tick(); console.log(JSON.stringify(calls));})();"
        with tempfile.TemporaryDirectory() as folder:
            file = Path(folder) / "links.js"
            file.write_text(script)
            calls = json.loads(
                subprocess.check_output(["node", str(file), str(PAGE)], timeout=10)
            )
        self.assertTrue(all(c["method"] == "GET" for c in calls))
        self.assertIn(
            "/api/assistants/uat/threads/thr_" + "1" * 16, [c["url"] for c in calls]
        )

    def test_setup_routes_only_to_named_vault_entry(self):
        import setup_bot
        from unittest.mock import Mock

        sample = "123456:" + "x" * 35
        with (
            patch("sys.stdin.isatty", return_value=True),
            patch("getpass.getpass", return_value=sample),
            patch("subprocess.run", return_value=Mock(returncode=0)) as proc,
            patch("builtins.print") as printed,
        ):
            setup_bot.main("izzie", "ta_izzie_bot")
            self.assertEqual(
                ["tm", "secrets", "set", "TA_TELEGRAM_IZZIE_TOKEN", "--value", "-"],
                proc.call_args.args[0],
            )
            self.assertEqual(sample.encode(), proc.call_args.kwargs["input"])
            self.assertNotIn(sample, str(printed.call_args_list))

    def test_pairing_consumes_only_private_start(self):
        import run
        from unittest.mock import mock_open

        batch = [
            message(1, text="/start wrong", date=555),
            message(2, text="/start challenge", date=555),
        ]
        with (
            patch("sys.stdout.isatty", return_value=True),
            patch("time.time", return_value=555),
            patch("secrets.token_urlsafe", return_value="challenge"),
            patch("run.updates", return_value=batch),
            patch("builtins.open", mock_open(read_data="42\n")),
            patch("builtins.print"),
        ):
            self.assertEqual(run.pair(self.bot, "ta_mock_a_bot"), (42, 3))

    def test_reply_targets_original_thread_after_switch(self):
        self.say("First")
        self.c.handle(message(1, text="first"))
        first = self.c.state()[0]
        self.c.handle(message(2, text="/new"))
        self.c.handle(message(3, text="second"))
        self.assertNotEqual(first, self.c.state()[0])
        self.c.handle(message(4, text="follow up", reply_to_message={"message_id": 1}))
        self.assertEqual(first, self.c.state()[0])
        self.assertEqual("follow up", self.thread(first)["turns"][-1]["text"])

    def test_followup_as_normal_text(self):
        self.say(
            "Which station are you leaving from?\n\n```ta-request\n"
            '{"id":"station","question":"Departure?", "fields":'
            '[{"name":"station","label":"Departure","kind":"text","required":true}]}\n'
            "```\n\nthread-name: Travel"
        )
        self.c.handle(message(1, text="Next train?"))
        first = self.c.state()[0]
        self.assertEqual(
            "Which station are you leaving from?", self.bot.messages[0]["text"]
        )
        self.assertNotIn("callback_data", str(self.bot.messages))
        self.say("Here are the departures.")
        self.c.handle(message(2, text="Tarrytown"))
        self.assertEqual(first, self.c.state()[0])
        self.assertEqual("Tarrytown", self.thread(first)["turns"][-1]["text"])
        self.assertEqual("Here are the departures.", self.bot.messages[-1]["text"])

    def test_long_answer_and_reply(self):
        paragraphs = ["word " * 550 + "end", "second " * 425 + "end", "third"]
        self.say("\n\n".join(paragraphs))
        self.c.handle(message(1, text="details"))
        self.assertEqual(
            "\n\n".join(paragraphs), "\n\n".join(m["text"] for m in self.bot.messages)
        )
        self.assertEqual(2, len(self.bot.messages))
        self.assertTrue(all(m["protect_content"] for m in self.bot.messages))
        self.assertEqual(
            2, self.c.db.execute("SELECT count(*) FROM replies").fetchone()[0]
        )

    def test_never_split_private_action(self):
        with patch.object(
            self.chat,
            "ask",
            return_value=(
                "test",
                "x" * 4000
                + "\nPending action wa-example (reply yes to approve):\nhidden",
            ),
        ):
            self.c.handle(message(1, text="details"))
        self.assertEqual(1, len(self.bot.messages))
        self.assertNotIn("hidden", self.bot.messages[0]["text"])
        self.assertIn("pending action", self.bot.messages[0]["text"])

    def test_no_parallel_decisions(self):
        self.assertFalse(hasattr(self.c, "check"))
        self.assertFalse(hasattr(self.chat, "waiting"))
        with self.assertRaises(ValueError):
            self.c.send("review", {"item": ["thread", "turn", {}]})
        self.assertEqual([], self.bot.messages)
        self.c.db.execute(
            "INSERT INTO cards VALUES(12,'old',1,?,900,0)", ('{"item":[]}',)
        )
        with patch.object(self.chat, "ask") as ask:
            self.c.callback({"id": "1", "data": "old:yes"}, {"message_id": 1})
            ask.assert_not_called()

    def test_failed_submission_preserved_without_replay(self):
        import run

        self.c.send("Review", {"text": "sample", "thread": None})
        with (
            patch.object(self.chat, "ask", side_effect=RuntimeError),
            patch.object(self.bot, "call") as call,
        ):
            run.dispatch(self.c, click(self.bot, 1, 2))
            self.assertIn("couldn't confirm", call.call_args.kwargs["text"])
        self.assertEqual((-1,), self.c.db.execute("SELECT due FROM cards").fetchone())
        with patch.object(self.chat, "ask") as ask:
            self.c.handle(click(self.bot, 1, 3))
            ask.assert_not_called()
        self.now += 901
        self.c.prune()
        self.assertIsNone(self.c.db.execute("SELECT token FROM cards").fetchone())

    def test_replies_bounded(self):
        for i in range(502):
            self.c.send("ok", tid="t")
        self.assertEqual(
            (500, 3),
            self.c.db.execute("SELECT count(*),min(message) FROM replies").fetchone(),
        )

    def test_reject_shared_bot(self):
        from setup_bot import verify_bot

        for actual, expected in [
            ("t_sess_bot", "t_sess_bot"),
            ("t_sess_bot", "ta_izzie_bot"),
            ("ta_other_bot", "ta_izzie_bot"),
        ]:
            with self.assertRaises(ValueError):
                verify_bot(dict(is_bot=True, id=12, username=actual), expected, "izzie")

    def test_conflict_fatal(self):
        from client import Client
        from unittest.mock import Mock
        import io
        import run

        bot = Client.__new__(Client)
        bot.proc = Mock(stdin=io.StringIO(), stdout=io.StringIO('{"conflict":true}\n'))
        with self.assertRaisesRegex(SystemExit, "already in use"):
            run.updates(bot, 0)

    def test_failure_before_done_keeps_card_and_thread(self):
        import run
        import io

        with patch("transport.http.client.HTTPConnection") as conn:
            start = io.BytesIO(b'{"thread":{"id":"other"},"turn_id":"trial"}')
            stream = io.BytesIO(
                b'event: chunk\ndata: {"text":"partial"}\n\nevent: failure\ndata: {"error":"reply not saved"}\n\nevent: done\ndata: {}\n\n'
            )
            start.status = stream.status = 200
            conn.return_value.getresponse.side_effect = [start, stream]
            self.c.send("Review", {"text": "sample", "thread": None})
            with patch.object(self.bot, "call") as call:
                run.dispatch(self.c, click(self.bot, 1, 2))
                self.assertEqual(1, call.call_count)
                self.assertIn("couldn't confirm", call.call_args.kwargs["text"])
            self.assertIsNone(self.c.state()[0])
            self.assertEqual(
                (-1,), self.c.db.execute("SELECT due FROM cards").fetchone()
            )
            self.assertEqual(2, conn.return_value.request.call_count)
            for request in conn.return_value.request.call_args_list:
                self.assertNotIn(
                    "x-ta-owner-token", [k.lower() for k in request.args[3]]
                )

    def test_failure_with_no_chunks(self):
        import io

        with patch("transport.http.client.HTTPConnection") as conn:
            stream = io.BytesIO(
                b"event: failure\ndata: {}\n\nevent: done\ndata: {}\n\n"
            )
            stream.status = 200
            conn.return_value.getresponse.return_value = stream
            with self.assertRaises(RuntimeError):
                self.chat.request("/stream", stream=True)

    def test_target_dir(self):
        from client import Client

        with (
            patch.dict("os.environ", {"CARGO_TARGET_DIR": "/tmp/tg-build"}),
            patch("client.subprocess.Popen") as proc,
        ):
            Client("fixture")
            self.assertEqual(
                Path("/tmp/tg-build/release/ta-telegram-transport").resolve(),
                proc.call_args.args[0][0],
            )

    def test_no_architect(self):
        from setup_bot import verify_name

        with self.assertRaises(ValueError):
            verify_name("architect", "ta_architect_bot")
