"""task_tag.py grammar, the relay check, relay.sh's refusal path and pm_intake's tag stripping (ar-Tf5, D09).

Run: python3 -m pytest tests/test_task_tag.py
"""
import json
import os
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
# #11101: the shipped layout keeps the modules in ../scripts, the tests in tests/.
SCRIPTS = os.path.join(os.path.dirname(HERE), "scripts")
sys.path.insert(0, SCRIPTS)
import pm_intake  # noqa: E402
import task_tag  # noqa: E402

# #12897: relay.sh calls relay-check before typing; its tests live in tests/test_relay.py (the stub tmux).
GOOD = "Task: ar-T0b@1110 | done: wired the hook | est: 2h | remaining: tests | pct: 40"


class ParseCase(unittest.TestCase):
    def test_strict_tag_on_last_line_parses_all_fields(self):
        kind, tag = task_tag.parse_pulse("Shipped the hook.\n" + GOOD + "\n\n")
        self.assertEqual(kind, "ok")
        self.assertEqual((tag["id"], tag["stamp"], tag["done"], tag["est"], tag["remaining"], tag["pct"]),
                         ("ar-T0b", "1110", "wired the hook", "2h", "tests", 40))

    def test_ids_of_any_session_prefix_and_dashboard_ids(self):
        for line, want in (("Task: ms-T12@0102 | pct: 5", "ms-T12"), ("Task: T93 | done: x", "T93"), ("Task: df-T0a@1109", "df-T0a")):
            self.assertEqual(task_tag.parse_pulse(line)[1]["id"], want)

    def test_pct_percent_sign_and_clamp(self):
        self.assertEqual(task_tag.parse_pulse("Task: T93 | pct: 40%")[1]["pct"], 40)
        self.assertEqual(task_tag.parse_pulse("Task: T93 | pct: 140")[1]["pct"], 100)

    def test_malformed_variants_are_rejected_not_dropped(self):
        for text in ("Task: ar-T0b | done: x",                      # IL id without @MMDD
                     "Task: ar-T0b@1110 done: x",                   # dropped pipe
                     "Task: ar-T0b@1110 | pct: 40 | done: x",       # wrong key order
                     'Task: ar-T0b@1110 | done: "x" | pct: abc',    # bad pct
                     "Task: new:fire-drill | done: x",              # hand-backs never create tasks
                     "Task: ar-T0b@1110 | done: x\nand then more"): # not the last line
            self.assertEqual(task_tag.parse_pulse(text)[0], "reject", text)

    def test_text_without_a_tag_is_none(self):
        self.assertEqual(task_tag.parse_pulse("Done. Shipped it.")[0], "none")
        self.assertEqual(task_tag.parse_pulse("")[0], "none")

    def test_loose_token_in_prompts(self):
        self.assertTrue(task_tag.has_task("Goal: ar-G01\nTask: ar-T0b@1110\ndo x"))
        self.assertTrue(task_tag.has_task("Task: T93"))
        for t in ("Task: <id>", "subtask: T93", "Task: new:abc", "Task: ar-T0b@11", "no tag"):
            self.assertFalse(task_tag.has_task(t), t)


class RelayCase(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.env = {**os.environ, "ARCHITECT_INBOX_DIR": self.tmp.name}
        self.env.pop("TASK_TAG_MODE", None)
        p = mock.patch.dict(os.environ, {"ARCHITECT_INBOX_DIR": self.tmp.name})
        p.start()
        self.addCleanup(p.stop)
        os.environ.pop("TASK_TAG_MODE", None)

    def test_explicit_warn_delivers_and_logs_a_miss(self):
        """#13308: only `task_ref_mode = "warn"` delivers an untagged relay, with the WARN line."""
        env = self.config('[pm]\ntask_ref_mode = "warn"\n')
        # #13308: conftest pins task_tag.config_file, so point it at this file, not just the env.
        with mock.patch.object(task_tag, "config_file", lambda: self.cfg_path):
            code, msg = task_tag.relay_check("do the thing", kind="task-assign", session="tm-x")
        self.assertEqual((code, msg[:4]), (0, "WARN"))
        rec = json.loads(open(os.path.join(self.tmp.name, "task-compliance.jsonl")).readline())
        self.assertEqual((rec["kind"], rec["who"]), ("relay", "tm-x"))

    def test_refuse_is_default_on_an_empty_or_absent_config(self):
        """#13308: with no [pm] task_ref_mode key, an untagged relay is refused (relay-check exits 3)."""
        cli = [sys.executable, os.path.join(SCRIPTS, "task_tag.py")]
        absent = os.path.join(self.tmp.name, "absent")
        os.makedirs(os.path.join(absent, ".trusty-mpm"), exist_ok=True)
        for body in ("", "[pm]\nx = 1\n", None):   # config() rewrites one file, so each env is built in turn
            env = dict(self.env, TRUSTY_MPM_CONFIG_DIR=absent) if body is None else self.config(body)
            out = subprocess.run(cli + ["mode"], env=env, capture_output=True, text=True)
            self.assertEqual((out.stdout, out.stderr), ("refuse\n", ""), body)
            check = cli + ["relay-check", "--kind", "task-assign", "--", "do it"]
            self.assertEqual(subprocess.run(check, env=env, capture_output=True).returncode, 3)
        self.assertEqual(task_tag.DEFAULT_MODE, "refuse")

    def test_refuse_mode_refuses_only_untagged_task_assign(self):
        r = lambda text, **kw: task_tag.relay_check(text, mode_override="refuse", **kw)[0]
        self.assertEqual(r("do it", kind="task-assign"), 1)
        # #12897: only a ledger id passes; a dashboard id, a goal id and any text exemption no longer do.
        self.assertEqual(r("do it Task: zz-T0x@0101", kind="task-assign"), 0)
        self.assertEqual(r("Task: zz-T0x do it", kind="task-assign"), 0)
        self.assertEqual(r("do it Task: T93", kind="task-assign"), 1)
        self.assertEqual(r("do it Task: zz-G00", kind="task-assign"), 1)
        self.assertEqual(r("URGENT prod down", kind="task-assign"), 1)
        self.assertEqual(r("[the owner via Codex 22:50Z] do it", kind="task-assign"), 1)
        self.assertEqual(r("do it", kind="task-assign", no_task=True), 0)
        self.assertEqual(r("do it", kind="task-assign", urgent=True), 0)
        self.assertEqual(r("do it", kind="task-assign", owner=True), 0)
        self.assertEqual(r("ack", kind=""), 0)                       # rulings, acks, pointers: not checked

    def config(self, body):
        """#12897: tm's config.toml under a temp config dir; returns the env that points at it."""
        cfg = os.path.join(self.tmp.name, "cfg")
        os.makedirs(os.path.join(cfg, ".trusty-mpm"), exist_ok=True)
        self.cfg_path = os.path.join(cfg, ".trusty-mpm", "config.toml")
        with open(self.cfg_path, "w", encoding="utf-8") as f:
            f.write(body)
        return dict(self.env, TRUSTY_MPM_CONFIG_DIR=cfg)

    def test_mode_in_reads_the_pm_key_only(self):
        for text, want in (("", (None, None)), ('[pm]\ntask_ref_mode = "refuse"\n', ("refuse", None)),
                           ("[ pm ]  # tm\n  task_ref_mode='warn' # n\n", ("warn", None)),
                           ('task_ref_mode = "refuse"\n[pm]\nx = 1\n', (None, None)),
                           ('[pm]\n[pm.sub]\ntask_ref_mode = "refuse"\n', (None, None)),
                           ('[[pm]]\ntask_ref_mode = "refuse"\n', (None, None))):
            self.assertEqual(task_tag.mode_in(text), want, text)
        for v in ('"strict"', "refuse", '"refuse', '"refuse" x', '"Refuse"', "1"):
            self.assertEqual(task_tag.mode_in(f"[pm]\ntask_ref_mode = {v}\n"),
                             (None, f'[pm] task_ref_mode is {v}, not "warn" or "refuse"'), v)

    def test_mode_in_follows_values_that_span_lines(self):
        """#12968: lines inside a multi-line array or string are value text, never headers."""
        refuse = ("refuse", None)
        for text, want in (('[pm]\nl = [\n  [1, 2],\n]\ntask_ref_mode = "refuse"\n', refuse),
                           ("[pm]\nd = \'\'\'\n[x]\n\'\'\'\ntask_ref_mode = \"refuse\"\n", refuse),
                           ('[pm]\nd = """\ntask_ref_mode = "refuse"\n"""\n', (None, None))):
            self.assertEqual(task_tag.mode_in(text), want, text)
        self.assertIsNotNone(task_tag.mode_in("[pm]\nl = [\n1,\n")[1])

    # #12897: one config.toml, one mode on every surface: (file, mode, fault named). The same rows run in
    # trusty-mpm core::task_ref (daemon and PM hook) and trusty-architect tests/tasks_w3d2_tag.rs.
    # #13308: a row the default decides (no key, or a fault) is refuse; an explicit warn is checked below.
    MODE_CASES = (
        ('[pm]\ntask_ref_mode = "refuse"\n', "refuse", False),
        ('pm.task_ref_mode = "refuse"\n', "refuse", False),
        ('pm = { task_ref_mode = "refuse" }\n', "refuse", False),
        ('[pm]\ntask_ref_mode = "refuse"\n[other]\nbroken = \n', "refuse", False),
        ('[pm]\ntask_ref_mode = "refuse"\n[pm]\nx = 1\n', "refuse", True),
        (None, "refuse", False),
        ("[pm]\nx = 1\n", "refuse", False),
        ('[pm]\ntask_ref_mode = "Refuse"\n', "refuse", True),
        ('[tool]\npm.task_ref_mode = "refuse"\n', "refuse", False),
        ('[pm\ntask_ref_mode = "refuse"\n', "refuse", True),
        ('[pm]\ntask_ref_mode = "refuse"\ntask_ref_mode = "warn"\n', "refuse", True),
        # #12968: values that span lines, a BOM, an unclosed value (same rows as the Rust tables).
        ('[pm]\nl = [\n  [1, 2],\n  "a]",\n]\ntask_ref_mode = "refuse"\n', "refuse", False),
        ('[tool]\ndoc = """\n[pm]\nx = 1\n"""\n[pm]\ntask_ref_mode = "refuse"\n', "refuse", False),
        ('\ufeff[pm]\ntask_ref_mode = "refuse"\n', "refuse", False),
        ('[pm]\ndoc = """\ntask_ref_mode = "refuse"\n', "refuse", True),
    )

    def test_mode_read_agrees_with_the_daemon_on_every_form(self):
        cli = [sys.executable, os.path.join(SCRIPTS, "task_tag.py"), "mode"]
        for body, want, fault in self.MODE_CASES:
            if body is None:
                cfg = os.path.join(self.tmp.name, "absent")
                os.makedirs(os.path.join(cfg, ".trusty-mpm"), exist_ok=True)
                env = dict(self.env, TRUSTY_MPM_CONFIG_DIR=cfg)
            else:
                env = self.config(body)
            out = subprocess.run(cli, env=env, capture_output=True, text=True)
            self.assertEqual((out.stdout, bool(out.stderr)), (want + "\n", fault), (body, out.stderr))

    def test_datg_task_mode_reads_only_the_tm_setting(self):
        """#12897: a datg state's config.task_mode no longer overrides [pm] task_ref_mode."""
        import datg_task
        env = self.config('[pm]\ntask_ref_mode = "warn"\n')
        # #13308: conftest pins task_tag.config_file, so point it at this file, not just the env.
        with mock.patch.object(task_tag, "config_file", lambda: self.cfg_path):
            self.assertEqual(datg_task.task_mode({"config": {"task_mode": "refuse"}}), "warn")

    def test_mode_comes_from_the_config_and_names_removed_settings(self):
        cli = [sys.executable, os.path.join(SCRIPTS, "task_tag.py")]
        run = lambda env, *a: subprocess.run(cli + list(a), env=env, capture_output=True, text=True)
        refuse = self.config('[pm]\ntask_ref_mode = "refuse"\n')
        self.assertEqual(run(refuse, "mode").stdout, "refuse\n")
        out = run(dict(refuse, TASK_TAG_MODE="warn"), "mode")
        self.assertEqual(out.stdout, "refuse\n")
        self.assertIn("task_tag: TASK_TAG_MODE is removed and ignored", out.stderr)
        bad = self.config('[pm]\ntask_ref_mode = "strict"\n')
        out = run(bad, "mode")
        # #13308: a fault takes the default, and the default is refuse; no fault downgrades to warn.
        self.assertEqual(out.stdout, "refuse\n")
        self.assertEqual(out.stderr, 'task_tag: [pm] task_ref_mode is "strict", not "warn" or "refuse"; '
                                     "using the default (refuse)\n")
        broken = dict(self.env, TRUSTY_MPM_CONFIG_DIR="relative/dir")
        out = run(broken, "mode")
        self.assertEqual(out.stdout, "refuse\n")
        self.assertIn("could not be read", out.stderr)
        warn = self.config('[pm]\ntask_ref_mode = "warn"\n')
        self.assertEqual((run(warn, "mode").stdout, run(warn, "mode").stderr), ("warn\n", ""))

    def test_pulse_tag_text_does_not_trip_the_ruling_test(self):
        msg = {"kind": "progress", "text": "working\nTask: ar-T0b@1110 | done: chose which path | remaining: approve? no"}
        self.assertEqual(pm_intake.classify(msg)[0], "hold")
        self.assertEqual(pm_intake.classify({"kind": "progress", "text": "which path?"})[0], "wake")

    def test_task_line_with_an_ask_is_kept_and_wakes(self):
        text = "Task: ar-T0b@1110 can you approve deploying to prod?"
        self.assertIn("approve", task_tag.strip_tags(text))
        self.assertEqual(pm_intake.classify({"kind": "progress", "text": text})[0], "wake")
        tagged_ask = "status\nTask: T93 which branch should I merge?"
        self.assertEqual(pm_intake.classify({"kind": "progress", "text": tagged_ask})[0], "wake")

    def test_only_pure_tag_lines_are_stripped(self):
        self.assertEqual(task_tag.strip_tags("work\n" + GOOD), "work")
        self.assertEqual(task_tag.strip_tags("Task: T93"), "")

    def test_refusal_exits_3_and_other_failures_do_not(self):
        cli = [sys.executable, os.path.join(SCRIPTS, "task_tag.py"), "relay-check"]
        env = self.config('[pm]\ntask_ref_mode = "refuse"\n')   # #12897: the one setting
        self.assertEqual(subprocess.run(cli + ["--kind", "task-assign", "--", "do it"], env=env, capture_output=True).returncode, 3)
        self.assertEqual(subprocess.run(cli + ["--kind", "task-assign", "--owner", "do it"], env=env, capture_output=True).returncode, 0)
        self.assertEqual(subprocess.run(cli + ["--bogus", "x"], env=env, capture_output=True).returncode, 2)
        # #13308: removed TASK_TAG_MODE is named and ignored, so the config's explicit warn sends.
        old = dict(self.config('[pm]\ntask_ref_mode = "warn"\n'), TASK_TAG_MODE="refuse")
        self.assertEqual(subprocess.run(cli + ["--kind", "task-assign", "do it"], env=old, capture_output=True).returncode, 0)

    # #13308: mode() (datg's Task and WIP checks) reads only the tm setting; the removed sources never lower refuse.
    def mode_with(self, body, **env):
        cfg = os.path.join(self.config(body)["TRUSTY_MPM_CONFIG_DIR"], ".trusty-mpm", "config.toml")
        with mock.patch.dict(os.environ, env), mock.patch.object(task_tag, "config_file", lambda: cfg):
            return task_tag.mode()

    def legacy_file(self, word):
        os.makedirs(os.path.join(self.tmp.name, "local"), exist_ok=True)
        with open(os.path.join(self.tmp.name, "local", "task-mode"), "w", encoding="utf-8") as f:
            f.write(word + "\n")

    def test_mode_ignores_a_legacy_warn_env_when_the_key_is_missing(self):
        self.assertEqual(self.mode_with("", TASK_TAG_MODE="warn"), "refuse")
        self.assertEqual(self.mode_with('[pm]\ntask_ref_mode = "warn"\n', TASK_TAG_MODE="refuse"), "warn")

    def test_mode_ignores_a_legacy_warn_file_when_the_key_is_missing(self):
        self.legacy_file("warn")
        with mock.patch.object(task_tag, "ROOT", self.tmp.name):
            self.assertEqual(self.mode_with(""), "refuse")

    def test_mode_ignores_a_legacy_warn_when_the_config_has_a_fault(self):
        self.legacy_file("warn")
        bad = '[pm]\ntask_ref_mode = "strict"\n'
        self.assertEqual(self.mode_with(bad, TASK_TAG_MODE="warn"), "refuse")
        with mock.patch.object(task_tag, "ROOT", self.tmp.name):
            self.assertEqual(self.mode_with(bad), "refuse")


class LegacyGrammarCase(unittest.TestCase):
    """#12289: the Architect's own copy's grammar: VOICE_RE, base-34 dashboard ids."""

    def test_voice_re_matches_the_voice_tag_of_any_marker_name(self):
        for text in ("[Ada via Codex 22:50Z] go", "[A] [Jean-Luc via Codex voice] go"):
            self.assertTrue(task_tag.VOICE_RE.search(text), text)
        for text in ("via Codex", "[via Codex]", "[1 via Codex]"):
            self.assertFalse(task_tag.VOICE_RE.search(text), text)

    def test_dashboard_ids_are_base_34(self):
        self.assertEqual([t["id"] for t in task_tag.find_tasks("Task: Tgh and Task: Tz9k")], ["Tgh", "Tz9k"])
        self.assertEqual(task_tag.parse_pulse("Task: Tgh | pct: 5")[1]["id"], "Tgh")
        self.assertEqual(task_tag.strip_tags("Task: Tmn"), "")
        for text in ("Task: Tl0", "Task: To1", "Task: TGH"):   # no l, no o, lowercase only
            self.assertFalse(task_tag.has_task(text), text)


if __name__ == "__main__":
    unittest.main()
