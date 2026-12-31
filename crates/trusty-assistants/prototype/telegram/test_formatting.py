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

    def test_a_shortcut_offer_is_never_shown_as_a_question(self):
        from reply_text import visible_reply

        # #14459: a shortcut runs from the app only; the channel names neither it nor its text.
        block = '```ta-request\n{"id":"x","question":"Start it?","shortcut":{"name":"Tea timer","text":"green"}}\n```'
        self.assertIn("couldn’t display that question", visible_reply(block))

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


class FenceRules(unittest.TestCase):
    """#14098: Codex review of reply_text.py's fence patterns."""

    def test_an_inline_mention_of_ta_request_opens_no_form(self):
        from reply_text import visible_reply

        text = "Use a ```ta-request``` block when you need a form.\nThat is all."
        self.assertEqual(visible_reply(text), text)

    def test_a_line_start_inline_mention_of_ta_request_opens_no_form(self):
        from reply_text import visible_reply

        text = "```ta-request``` is the block for forms.\nHere is more prose."
        self.assertEqual(visible_reply(text), text)

    def test_a_four_backtick_close_keeps_the_prose_after_it(self):
        from reply_text import visible_reply

        reply = "Before\n````ta-request\nprivate\n```\nstill private\n````\nAfter the form"
        self.assertEqual(visible_reply(reply), "Before\n\nAfter the form")

    def test_powers_stay_literal_end_to_end(self):
        reply = "Powers: 2**3 = 8 and 2**4 = 16."
        channel = Mock(owner=42)
        channel.state.return_value = (None, 0, False)
        channel.bot.call.return_value = {"message_id": 7}
        channel.chat.ask.return_value = ("thr_1", reply)
        channel.send = lambda text, *a, **k: Channel.send(channel, text, *a, **k)
        Channel.converse(channel, "math", None, spoken=True)
        sent = [c.kwargs for c in channel.bot.call.call_args_list if c.args[0] == "sendMessage"]
        self.assertEqual([s["text"] for s in sent], [reply])
        self.assertTrue(all("entities" not in s and "parse_mode" not in s for s in sent))
