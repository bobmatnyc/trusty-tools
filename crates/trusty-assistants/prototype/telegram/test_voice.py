"""Optional offline smoke for the Telegram voice-note path only."""

import os
import unittest
import voice


class VoiceNote(unittest.TestCase):
    @unittest.skipUnless(
        os.getenv("TA_TEST_TELEGRAM_AUDIO") == "1", "requires cached model and macOS"
    )
    def test_note_round_trip(self):
        data = voice.speak("What meetings do I have on Thursday morning?")
        self.assertTrue(data.startswith(b"OggS"))
        self.assertEqual(
            "what meetings do i have on thursday morning",
            voice.transcribe(data).lower().strip("?. "),
        )

    def test_empty_note(self):
        with self.assertRaises(ValueError):
            voice.transcribe(b"")
