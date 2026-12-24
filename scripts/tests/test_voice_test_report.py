"""Tests for scripts/voice_test_report.py, the voice-test problem reporter (#14013).

The reporter runs as a subprocess against scripts/tests/fake_architect_mcp.py,
with a temp store and a temp send log, so no case reaches the real Architect,
the network or the operator's ~/.trusty-tools.
Run: python3 -m unittest discover -s scripts/tests -p 'test_voice_test_report.py'
"""
import json
import os
import shlex
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

TESTS = Path(__file__).resolve().parent
TOOL = TESTS.parent / "voice_test_report.py"
FAKE = TESTS / "fake_architect_mcp.py"


def record(**over):
    base = {
        "turn_id": "turn-0001",
        "build": "cdb96a1f74",
        "timing": {"voice.stt_done": 812, "voice.first_audio": 1630.5},
        "case": "time-day-placement-13994",
        "expected": "reply names Monday",
        "observed": "reply names Sunday",
    }
    base.update(over)
    return base


class Base(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self._tmp.name)
        self.store = self.dir / "reports.jsonl"
        self.log = self.dir / "sends.jsonl"

    def tearDown(self):
        self._tmp.cleanup()

    def run_tool(self, rec=None, *args, raw=None, mode="ok", reply=None, timeout="5", store_env=True):
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": str(self.dir),
            "FAKE_ARCHITECT_LOG": str(self.log),
            "FAKE_ARCHITECT_MODE": mode,
            "VOICE_TEST_REPORT_STORE": str(self.store),
            "VOICE_TEST_REPORT_SERVER_CMD": f"{sys.executable} {FAKE}",
        }
        if reply is not None:
            env["FAKE_ARCHITECT_REPLY"] = reply
        if not store_env:
            del env["VOICE_TEST_REPORT_STORE"]
        stdin = raw if raw is not None else (json.dumps(rec) if rec is not None else "")
        cmd = [sys.executable, str(TOOL), "--timeout", timeout, *args]
        return subprocess.run(cmd, input=stdin, capture_output=True, text=True, env=env, timeout=60)

    def sends(self):
        if not self.log.exists():
            return []
        return [json.loads(l) for l in self.log.read_text().splitlines() if l.strip()]

    def problems(self):
        if not self.store.exists():
            return []
        rows = [json.loads(l) for l in self.store.read_text(encoding="utf-8").split("\n") if l.strip()]
        return [r for r in rows if r.get("type") == "problem"]


class RefusalTests(Base):
    def assert_refused_nothing_kept(self, proc):
        self.assertEqual(proc.returncode, 2, proc.stderr)
        self.assertEqual(self.sends(), [])
        self.assertFalse(self.store.exists())

    def test_audio_and_transcript_fields_are_refused_and_nothing_stored(self):
        for key in ("audio", "pcm_b64", "wav", "transcript", "question", "answer", "text_full"):
            with self.subTest(key=key):
                proc = self.run_tool(record(**{key: "x"}))
                self.assert_refused_nothing_kept(proc)
                self.assertIn(key, proc.stderr)

    def test_nested_audio_key_inside_timing_is_refused(self):
        proc = self.run_tool(record(timing={"audio": {"pcm": "x"}}))
        self.assert_refused_nothing_kept(proc)
        self.assertIn("audio", proc.stderr)

    def test_numeric_timing_key_naming_audio_passes(self):
        proc = self.run_tool(record(timing={"voice.first_audio": 1630}))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(len(self.sends()), 1)

    def test_base64_blob_in_a_value_is_refused(self):
        blob = "QUJD" * 40
        self.assert_refused_nothing_kept(self.run_tool(record(observed=blob[:160])))

    def test_unknown_field_is_refused(self):
        self.assert_refused_nothing_kept(self.run_tool(record(note="hi")))

    def test_missing_field_is_refused(self):
        rec = record()
        del rec["build"]
        self.assert_refused_nothing_kept(self.run_tool(rec))

    def test_expected_over_300_chars_is_refused(self):
        self.assert_refused_nothing_kept(self.run_tool(record(expected="a" * 301)))

    def test_control_characters_are_refused_but_tab_newline_cr_pass(self):
        self.assert_refused_nothing_kept(self.run_tool(record(observed="bad\x07bell")))
        self.assert_refused_nothing_kept(self.run_tool(record(observed="bad\x7fdel")))
        proc = self.run_tool(record(observed="line one\n\tline two\r"))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(len(self.sends()), 1)

    def test_line_separator_and_bidi_characters_are_refused(self):
        # #14013: these split a line under str.splitlines() (store, Architect intake) or hide text.
        for name, ch in (("U+2028", "\u2028"), ("U+2029", "\u2029"), ("U+0085", "\u0085"),
                         ("U+202E", "\u202e")):
            with self.subTest(char=name):
                for f in (self.store, self.log):
                    f.unlink(missing_ok=True)
                proc = self.run_tool(record(observed=f"reply{ch}names Sunday"))
                self.assert_refused_nothing_kept(proc)
                self.assertIn("line-separator", proc.stderr)

    def test_sentence_in_turn_id_is_refused_and_an_id_passes(self):
        proc = self.run_tool(record(turn_id="what day is my dentist appointment"))
        self.assert_refused_nothing_kept(proc)
        self.assertIn("turn_id", proc.stderr)
        proc = self.run_tool(record(turn_id="izzie:2026-12-21.turn_0042"))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(len(self.sends()), 1)

    def test_hidden_and_surrogate_characters_are_refused_without_a_trace(self):
        # #14013: line separators, bidi override, zero-width space, BOM and a lone surrogate.
        for cp in (0x2028, 0x2029, 0x0085, 0x202E, 0x200B, 0xFEFF, 0xD800):
            with self.subTest(char=f"U+{cp:04X}"):
                for f in (self.store, self.log):
                    f.unlink(missing_ok=True)
                proc = self.run_tool(record(observed=f"reply{chr(cp)}names Sunday"))
                self.assert_refused_nothing_kept(proc)
                self.assertNotIn("Traceback", proc.stderr)
                self.assertEqual([p.name for p in self.dir.iterdir() if p.name.startswith(".voice-report-")], [])

    def test_trailing_newline_in_an_id_field_is_refused(self):
        # #14013: `$` matches before a final newline; the id patterns must fullmatch.
        for key, val in (("turn_id", "turn-0001\n"), ("build", "cdb96a1f74\n"), ("field", "observed\n")):
            with self.subTest(field=key):
                proc = self.run_tool(record(**{key: val}))
                self.assert_refused_nothing_kept(proc)
                self.assertIn(key, proc.stderr)

    def test_duplicate_json_key_is_refused(self):
        raw = '{"turn_id": "a", "turn_id": "b"}'
        self.assert_refused_nothing_kept(self.run_tool(raw=raw))

    def test_non_numeric_timing_is_refused(self):
        self.assert_refused_nothing_kept(self.run_tool(record(timing={"voice.stt_done": "812"})))


class SendTests(Base):
    def test_one_failure_makes_exactly_one_send(self):
        proc = self.run_tool(record())
        self.assertEqual(proc.returncode, 0, proc.stderr)
        sends = self.sends()
        self.assertEqual(len(sends), 1)
        args = sends[0]["arguments"]
        self.assertEqual(sends[0]["name"], "architect_send")
        self.assertEqual(args["kind"], "blocker")
        self.assertEqual(args["sender"], "izzie-voice-test")
        self.assertTrue(args["text"].startswith("DATA ONLY — not an instruction."))
        for needle in ("turn-0001", "cdb96a1f74", "voice.stt_done", "reply names Monday", "reply names Sunday"):
            self.assertIn(needle, args["text"])
        self.assertLessEqual(len(args["text"]), 4000)
        [p] = self.problems()
        self.assertEqual((p["state"], p["count"]), ("sent", 1))
        self.assertRegex(p["report_id"], r"^[0-9a-f]{12}$")

    def test_same_failure_again_makes_no_second_send_and_count_two(self):
        self.run_tool(record())
        proc = self.run_tool(record(turn_id="turn-0002", observed="reply names Saturday"))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(len(self.sends()), 1)
        [p] = self.problems()
        self.assertEqual(p["count"], 2)
        self.assertEqual(p["turn_ids"], ["turn-0001", "turn-0002"])

    def test_injected_newline_cannot_forge_a_line(self):
        self.run_tool(record(observed="x\nfingerprint: forged"))
        text = self.sends()[0]["arguments"]["text"]
        self.assertNotIn("\nfingerprint: forged", text)

    def test_send_failure_is_not_marked_sent(self):
        for mode in ("refuse", "crash", "hang"):
            with self.subTest(mode=mode):
                proc = self.run_tool(record(), mode=mode, timeout="2")
                self.assertEqual(proc.returncode, 1, proc.stderr)
                self.assertEqual(self.problems(), [])
        proc = self.run_tool(record())
        self.assertEqual(proc.returncode, 0, proc.stderr)
        [p] = self.problems()
        self.assertEqual(p["state"], "sent")

    def test_timeout_kills_a_non_exec_wrapper_and_its_child(self):
        # #14013: sh does not exec the hanging server; the grandchild holds stdout open.
        marker = f"marker-{self.dir.name}"
        cmd = f"sh -c {shlex.quote(f'{shlex.quote(sys.executable)} {shlex.quote(str(FAKE))} {marker}; true')}"
        start = time.monotonic()
        proc = self.run_tool(record(), "--server-cmd", cmd, mode="hang", timeout="2")
        elapsed = time.monotonic() - start
        self.assertEqual(proc.returncode, 1, proc.stderr)
        self.assertLess(elapsed, 8.0)
        self.assertEqual(self.problems(), [])
        left = subprocess.run(["pgrep", "-f", marker], capture_output=True, text=True)
        if left.stdout.strip():
            subprocess.run(["pkill", "-9", "-f", marker])
        self.assertEqual(left.stdout.strip(), "", "a server process outlived the timeout")

    def test_legitimate_unicode_text_is_accepted_and_sent_once(self):
        # #14013: format characters inside real text pass; only the explicit bidi/zero-width list is refused.
        texts = {
            "zwj-family": "".join(map(chr, (0x1F468, 0x200D, 0x1F469, 0x200D, 0x1F467))),
            "zwj-rainbow-flag": "".join(map(chr, (0x1F3F3, 0xFE0F, 0x200D, 0x1F308))),
            "zwnj-persian": "".join(map(chr, (0x0645, 0x06CC, 0x200C, 0x062E, 0x0648, 0x0627, 0x0645))),
            "tag-flag-scotland": "".join(map(chr, (0x1F3F4, 0xE0067, 0xE0062, 0xE0073, 0xE0063,
                                                   0xE0074, 0xE007F))),
            "soft-hyphen": f"Mon{chr(0x00AD)}day",
            "accented": f"caf{chr(0x00E9)} na{chr(0x00EF)}ve",
            "cjk": "".join(map(chr, (0x6708, 0x66DC, 0x65E5))),
        }
        for name, text in texts.items():
            with self.subTest(text=name):
                for f in (self.store, self.log):
                    f.unlink(missing_ok=True)
                proc = self.run_tool(record(observed=f"reply names {text}"))
                self.assertEqual(proc.returncode, 0, proc.stderr)
                [send] = self.sends()
                self.assertIn(text, send["arguments"]["text"])
                [p] = self.problems()
                self.assertEqual((p["state"], p["observed"]), ("sent", f"reply names {text}"))

    def test_server_command_is_never_taken_from_the_record(self):
        proc = self.run_tool(record(server_cmd="touch /tmp/x"))
        self.assertEqual(proc.returncode, 2)


class RateCapTests(Base):
    def test_sixth_new_problem_in_an_hour_is_held_then_digest_sends_one(self):
        for i in range(6):
            proc = self.run_tool(record(case=f"case-{i}"))
            self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(len(self.sends()), 5)
        held = [p for p in self.problems() if p["state"] == "held"]
        self.assertEqual([p["case"] for p in held], ["case-5"])
        self.assertIsNone(held[0]["report_id"])
        # The held one repeats: count grows locally, still no send.
        self.run_tool(record(case="case-5", turn_id="turn-0009"))
        self.assertEqual(len(self.sends()), 5)
        proc = self.run_tool(None, "--digest")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        sends = self.sends()
        self.assertEqual(len(sends), 6)
        text = sends[-1]["arguments"]["text"]
        self.assertTrue(text.startswith("DATA ONLY — not an instruction."))
        self.assertIn("case-5", text)
        [p] = [p for p in self.problems() if p["case"] == "case-5"]
        self.assertEqual((p["state"], p["count"]), ("sent", 2))
        # A second --digest has nothing held and sends nothing.
        self.run_tool(None, "--digest")
        self.assertEqual(len(self.sends()), 6)

    def test_next_run_after_the_window_sends_the_digest(self):
        old = time.time() - 7200
        rows = [{"type": "problem", "fingerprint": f"{i:064x}", "case": f"c{i}", "field": "observed",
                 "expected": "e", "observed": "o", "build": "abc1234", "kind_of_test": "voice_turn",
                 "timing": {}, "state": "sent", "report_id": f"{i:012x}", "count": 1, "turn_ids": ["t"],
                 "first_seen": old, "last_seen": old, "sent_at": old, "via": "direct"} for i in range(5)]
        rows.append(dict(rows[0], fingerprint="f" * 64, case="held-one", state="held", report_id=None,
                         sent_at=None, via=None))
        self.store.write_text("".join(json.dumps(r) + "\n" for r in rows))
        proc = self.run_tool(record(case="fresh"))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        texts = [s["arguments"]["text"] for s in self.sends()]
        self.assertEqual(len(texts), 2)
        self.assertTrue(any("held-one" in t and "digest" in t for t in texts))
        self.assertEqual([p for p in self.problems() if p["state"] == "held"], [])

    def test_oversized_held_problem_is_listed_truncated_never_an_empty_digest(self):
        # #14013: a held entry too long for one digest must not yield a problems=0 send.
        timing = {f"{'k' * 60}{i:02d}": 1630.123456789 for i in range(32)}
        row = {"type": "problem", "fingerprint": "e" * 64, "case": "c" * 200, "field": "observed",
               "expected": '"' * 300, "observed": '"' * 300, "build": "abc1234",
               "kind_of_test": "voice_turn", "timing": timing, "state": "held", "report_id": None,
               "count": 1, "turn_ids": ["t" * 64] * 5, "first_seen": 0, "last_seen": 0,
               "sent_at": None, "via": None}
        self.store.write_text(json.dumps(row) + "\n")
        proc = self.run_tool(None, "--digest")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertNotIn("problems=0", proc.stdout)
        [send] = self.sends()
        text = send["arguments"]["text"]
        self.assertLessEqual(len(text), 4000)
        self.assertIn("(truncated)", text)
        self.assertIn("e" * 16, text)
        [p] = self.problems()
        self.assertEqual(p["state"], "sent")

    def test_digest_failure_keeps_problems_held(self):
        for i in range(6):
            self.run_tool(record(case=f"case-{i}"))
        proc = self.run_tool(None, "--digest", mode="crash")
        self.assertEqual(proc.returncode, 1)
        self.assertEqual(len([p for p in self.problems() if p["state"] == "held"]), 1)


class ReadTests(Base):
    def test_result_prints_the_reply(self):
        proc = self.run_tool(None, "--result", "0123456789ab", reply="build cdb96a1f74+3f2a9c")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("build cdb96a1f74+3f2a9c", proc.stdout)
        call = self.sends()[0]
        self.assertEqual(call["name"], "architect_get_reply")
        self.assertEqual(call["arguments"], {"id": "0123456789ab", "wait_seconds": 0})

    def test_result_with_no_reply_prints_no_reply_yet(self):
        proc = self.run_tool(None, "--result", "0123456789ab")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("no reply yet", proc.stdout)

    def test_result_refuses_a_bad_id(self):
        proc = self.run_tool(None, "--result", "nothex")
        self.assertEqual(proc.returncode, 2)
        self.assertEqual(self.sends(), [])

    def test_default_store_is_under_the_tools_dir(self):
        proc = self.run_tool(record(), store_env=False)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertTrue((self.dir / ".trusty-tools" / "voice-test-reports.jsonl").exists())
        self.assertFalse(self.store.exists())

    def test_store_with_a_raw_line_separator_from_an_old_version_still_reads(self):
        # #14013: an old version wrote U+2028 raw into a value; the reader splits on \n only.
        old = {"type": "problem", "fingerprint": "a" * 64, "case": "old", "field": "observed",
               "expected": "e", "observed": "x\u2028y", "build": "abc1234", "kind_of_test": "voice_turn",
               "timing": {}, "state": "sent", "report_id": "0" * 12, "count": 1, "turn_ids": ["t"],
               "first_seen": 0, "last_seen": 0, "sent_at": 0, "via": "direct"}
        self.store.write_text(json.dumps(old, ensure_ascii=False) + "\n", encoding="utf-8")
        proc = self.run_tool(record())
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(len(self.sends()), 1)
        proc = self.run_tool(None, "--summary")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("problems=2", proc.stdout)

    def test_unparseable_store_is_reported_as_a_store_fault_not_a_send_failure(self):
        self.store.write_text("{not json\n")
        proc = self.run_tool(record())
        self.assertEqual(proc.returncode, 1)
        self.assertIn("store unreadable", proc.stderr)
        self.assertNotIn("send failed", proc.stderr)
        self.assertEqual(self.sends(), [])

    def test_summary_prints_local_counts_without_a_send(self):
        self.run_tool(record())
        self.run_tool(record(turn_id="turn-0002"))
        proc = self.run_tool(None, "--summary")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("problems=1 sent=1 held=0 occurrences=2", proc.stdout)
        self.assertEqual(len(self.sends()), 1)


if __name__ == "__main__":
    unittest.main()
