import unittest
from unittest.mock import Mock

from channel import Channel, telegram_text


class ReplyFormatting(unittest.TestCase):
    def test_entities(self):
        result = telegram_text("🚂 **Train** — `A&B`\n- **Next**")
        self.assertEqual(result["text"], "🚂 Train — A&B\n- Next")
        self.assertEqual(
            result["entities"],
            [
                dict(type="bold", offset=3, length=5),
                dict(type="code", offset=11, length=3),
                dict(type="bold", offset=17, length=4),
            ],
        )

    def test_opaque(self):
        for text in (
            "<b>plain</b>",
            "**unfinished",
            "```\n**x**\n```",
            r"\**literal**",
        ):
            self.assertEqual(telegram_text(text), {"text": text})
        self.assertEqual(telegram_text("`**literal**`")["text"], "**literal**")

    def test_reply_only(self):
        channel = Mock()
        channel.chat.ask.return_value = ("thread", "**Connected**")
        Channel.converse(channel, "hello", None)
        channel.send.assert_called_once_with(
            "**Connected**", tid="thread", formatted=True
        )

    def test_transport(self):
        channel = Mock(owner=42)
        channel.state.return_value = (None, 0, False)
        Channel.send(channel, "**yes**", formatted=True)
        sent = channel.bot.call.call_args.kwargs
        self.assertEqual(sent["text"], "yes")
        self.assertEqual(sent["entities"], [dict(type="bold", offset=0, length=3)])
        self.assertTrue(sent["protect_content"])
        self.assertNotIn("parse_mode", sent)
        Channel.send(channel, "**unchanged**")
        self.assertEqual(channel.bot.call.call_args.kwargs["text"], "**unchanged**")
