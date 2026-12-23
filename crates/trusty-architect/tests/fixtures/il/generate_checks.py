"""Regenerates check_cases.json (`ilio.py check`) and apply_cases.json (`ilio.py apply` sequences) on blocks a golden step does not cover.

Usage: generate_checks.py <architect scripts dir>. Test: `tests/il_ilio.rs` (`check_matches_python_on_more_blocks`,
`apply_matches_python_on_more_blocks`).
Recorded from the Architect freeze 2b2096bf06 scripts (`git archive 2b2096bf06 scripts`), #12294.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE)) + "/"
FROZEN = ROOT + "support/frozen_py.py"
S = sys.argv[1]
work = tempfile.mkdtemp(prefix="il-x-")
proj = work + "/p"
shutil.copytree(HERE + "/base_datg", proj + "/.trusty-mpm/datg")
os.makedirs(work + "/ilio")
shutil.copy(HERE + "/ilio/r-library.json", work + "/ilio/")
env = dict(os.environ, FROZEN_EPOCH="1795200000", ILIO_PROJECT=proj, ILIO_DIR=work + "/ilio",
           DASHBOARD_ROOT=work + "/dash", ARCHITECT_INBOX_DIR=work + "/inbox")


def blk(body):
    return "```il\n" + body + "\n```\n"


base = "done: x\npct: 1\nnext: y"
cases = {
    "free_task": blk("task: free: nothing\ndone: x\npct: 0\nnext: y"),
    "goal_ignored": blk("goal: whatever\ntask: fx-T01\n" + base),
    "two_tasks_and_open": blk("task: fx-T01 fx-T02\ndone: x\npct: 1\nopen: fx-D02\nnext: y"),
    "stale_open": blk("task: fx-T01\ndone: x\npct: 1\nopen: fx-D77\nnext: y"),
    "lookalike_l": blk("task: fx-T0l\n" + base),
    "lookalike_o_comma": blk("task: fx-T01, fx-D0o\n" + base),
    "remind_form": blk("task: fx-T01\ndone: x\npct: 1\nremind: oops\nnext: y"),
    "remind_every": blk("task: fx-T01\ndone: x\npct: 1\nremind: fx-T01 at=2026-12-01 every=0d \"n\"\nnext: y"),
    "remind_ok": blk("task: fx-T01\ndone: x\npct: 1\nremind: fx-T01 at=2026-12-01 every=2w \"n\"\nnext: y"),
    "remind_long_note": blk("task: fx-T01\ndone: x\npct: 1\nremind: fx-T01 at=2026-12-01 \"" + "n" * 170 + "\"\nnext: y"),
    # #12294 (2b2096bf06): the loose remind form, rewritten to the strict one before the checks run.
    "remind_loose_block_task": blk("task: fx-T01@1118\ndone: x\npct: 1\nremind: 2026-12-10 check the build\nnext: y"),
    "remind_loose_task_every": blk("task: fx-T01\ndone: x\npct: 1\nremind: fx-T01 at=2026-12-10T09:30Z every=7d say \"hi\" there\nnext: y"),
    "remind_loose_stale_task": blk("task: fx-T01\ndone: x\npct: 1\nremind: fx-T77 2026-12-10 ping\nnext: y"),
    "remind_loose_bad_at": blk("task: fx-T01\ndone: x\npct: 1\nremind: 2026-12-10T09:30 ping\nnext: y"),
    "remind_loose_long_note": blk("task: fx-T01\ndone: x\npct: 1\nremind: 2026-12-10 " + "word " * 40 + "\nnext: y"),
    "arabic_pct": blk("task: fx-T01\ndone: x\npct: ٣\nnext: y"),
    "r_ref_ok": blk("task: fx-T01\ndone: R01-a\npct: 5\nnext: y"),
    "secret_password": blk("task: fx-T01\ndone: x\npct: 5\nnext: password = abcdefgh1"),
    "secret_pem": blk("task: fx-T01\ndone: x\npct: 5\nnext: -----BEGIN RSA PRIVATE KEY-----"),
    "bare_id": blk("task: T01\n" + base),
    "other_code_suffix": blk("task: pm-T01\n" + base),
    "stamp_ok": blk("task: fx-T01@1118\n" + base),
    "new_long_ok": blk("task: fx-T01\ndone: x\npct: 1\nnew: T \"" + "t" * 100 + "\" done_when=\"" + "d" * 200 + "\"\nnext: y"),
    "new_too_long": blk("task: fx-T01\ndone: x\npct: 1\nnew: T \"t\" done_when=\"" + "d" * 1200 + "\"\nnext: y"),
    "tabbed_fence": "```il \t\ntask: fx-T01\n" + base + "\n```\n",
    "two_blocks_last_wins": blk("task: fx-T77\n" + base) + "\n" + blk("task: fx-T01\n" + base),
    "colonless_line": blk("task: fx-T01\n" + base + "\nstray words"),
    # #12294: the PCT reject names the bad value (repr of its first 20 characters).
    "pct_over_names_value": blk("task: fx-T01\ndone: x\npct: 101\nnext: y"),
    "pct_words_cut_at_20": blk("task: fx-T01\ndone: x\npct: it's about half done now\nnext: y"),
    # #12294: a stored `remaining` still holds, so an unchanged pct with done: is accepted (fx-T01 is 40, 1h left).
    "pct_unchanged_stored_remaining": blk("task: fx-T01\ndone: x\npct: 40\nnext: y"),
    # #12294: a planning refusal is an `IL-REJECT <code> <field>` line in check too, one per bad line.
    "new_t_no_done_when": blk("task: fx-T01\ndone: x\npct: 1\nnew: T \"No acceptance here\"\nnext: y"),
    "two_bad_new_lines": blk("task: fx-T01\ndone: x\npct: 1\nnew: T \"First\"\nnew: Q \"Second\"\nnext: y"),
    "act_unknown_part": blk("task: fx-T01\ndone: x\npct: 1\nnext: y\nact: pushed | colour: blue"),
    "new_title_too_long": blk("task: fx-T01\ndone: x\npct: 1\nnew: T \"" + "t" * 130 + "\" done_when=\"d\"\nnext: y"),
    "new_subs_on_t": blk("task: fx-T01\ndone: x\npct: 1\nnew: T \"Sub task\" done_when=\"d\" subs=\"k: why\"\nnext: y"),
    # #12294: in a `new:` D detail a backslash-n is a newline and ~~~ a code fence; here the three sentences count only after it.
    "new_d_detail_escapes": blk("task: fx-T01\ndone: x\npct: 1\nnew: D \"Which output format?\" detail=\"First sentence of the context is here."
                                "\\nSecond sentence carries more of the detail.\\n~~~\\nsample output line\\n~~~\\nThird sentence closes the paragraph"
                                " for the rule.\" opts \"Plain :: keep it short\"*|\"Rich :: add colour\"\nnext: y"),
    "new_d_command_in_tilde_fence": blk("task: fx-T01\ndone: x\npct: 1\nnew: D \"Which output format?\" detail=\"First sentence of the context is"
                                        " here. Second sentence carries more of the detail. Run this:\\n~~~\\ntm status\\n~~~\\nThird sentence"
                                        " closes the paragraph for the rule.\" opts \"Plain :: keep it short\"*|\"Rich :: add colour\"\nnext: y"),
}
out = {}
for name, text in cases.items():
    r = subprocess.run(["python3", "-I", FROZEN, S, "ilio", "check"], input=text, capture_output=True, text=True, env=env)
    out[name] = [text, r.stdout, r.returncode]
json.dump(out, open(HERE + "/check_cases.json", "w"), ensure_ascii=False, indent=1)
for k, v in out.items():
    print(k, v[2], repr(v[1]))
shutil.rmtree(work)

# #12294: `ilio apply` sequences, each on a fresh copy of base_datg: [[block, stdout, exit code], ...] per case.
# Test: `apply_matches_python_on_more_blocks`.
applies = {
    "pct_unchanged_no_stored_remaining": [blk("task: fx-T04\ndone: started\npct: 10\nnext: y"),
                                          blk("task: fx-T04\ndone: more\npct: 10\nnext: y")],
    "pct_unchanged_after_stored_remaining": [blk("task: fx-T04\ndone: started\npct: 10\nremaining: 2h\nnext: y"),
                                             blk("task: fx-T04\ndone: more\npct: 10\nnext: y")],
    "pct_unchanged_stored_on_base": [blk("task: fx-T01\ndone: more\npct: 40\nnext: y")],
    "act_unknown_part": [blk("task: fx-T01\ndone: x\npct: 41\nnext: y\nact: pushed | colour: blue")],
    "two_bad_new_lines": [blk("task: fx-T01\ndone: x\npct: 42\nnew: T \"First\"\nnew: T \"Second\" subs=\"k: why\"\nnext: y")],
}
out = {}
for name, seq in applies.items():
    work = tempfile.mkdtemp(prefix="il-x-")
    proj = work + "/p"
    shutil.copytree(HERE + "/base_datg", proj + "/.trusty-mpm/datg")
    os.makedirs(work + "/ilio")
    shutil.copy(HERE + "/ilio/r-library.json", work + "/ilio/")
    env = dict(os.environ, FROZEN_EPOCH="1795200000", ILIO_PROJECT=proj, ILIO_DIR=work + "/ilio",
               DASHBOARD_ROOT=work + "/dash", ARCHITECT_INBOX_DIR=work + "/inbox", ILIO_WHO="tm-architect")
    rows = []
    for text in seq:
        r = subprocess.run(["python3", "-I", FROZEN, S, "ilio", "apply"], input=text, capture_output=True, text=True, env=env)
        rows.append([text, r.stdout, r.returncode])
    out[name] = rows
    shutil.rmtree(work)
json.dump(out, open(HERE + "/apply_cases.json", "w"), ensure_ascii=False, indent=1)
for k, v in out.items():
    print(k, [(x[2], x[1]) for x in v])
