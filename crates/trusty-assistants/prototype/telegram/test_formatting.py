import unittest
from unittest.mock import Mock
from channel import Channel


class FollowUpText(unittest.TestCase):
    def test_form_without_intro(self):
        from reply_text import visible_reply

        form = '```ta-request\n{"id":"x","question":"Which station?","fields":[{"kind":"text","label":"private field"}]}\n```'
        self.assertEqual("Which station?", visible_reply(form))
        for text in (
            "Which station?\n" + form,
            "Which station?\n```ta-request\nprivate field",
        ):
            self.assertEqual("Which station?", visible_reply(text))
        self.assertNotIn("private field", visible_reply(form.replace("text", "bool")))

    def test_long_unbroken_text(self):
        from reply_text import parts

        text = "🚂" * 8100
        self.assertEqual(text, "".join(parts(text)))
        self.assertTrue(all(len(chunk) <= 3800 for chunk in parts(text)))

    def test_prose_about_actions_is_not_an_approval(self):
        from reply_text import visible_reply

        for text in (
            "There is no pending action today.",
            "Pending action items are listed below.",
        ):
            self.assertEqual(visible_reply(text), text)

    def test_suffix_and_repeated_fences(self):
        from reply_text import visible_reply

        block = "```ta-request\nprivate\n```"
        reply = f"Before\n{block}\nAfter\n{block}\nFinal\nthread-name: hidden"
        self.assertEqual("Before\n\nAfter\n\nFinal", visible_reply(reply))

    def test_plain_text_delivery(self):
        channel = Mock(owner=42)
        channel.state.return_value = (None, 0, False)
        text = "**literal** `raw` & <tag>"
        Channel.send(channel, text)
        sent = channel.bot.call.call_args.kwargs
        self.assertEqual(sent["text"], text)
        self.assertNotIn("entities", sent)
        self.assertNotIn("parse_mode", sent)
