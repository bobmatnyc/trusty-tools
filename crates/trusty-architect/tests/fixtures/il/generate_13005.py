"""Records reject_parity_13005.json: `ilio.py check` / `ilio.py apply` reject output, exit code and metrics rows (#13005).

Usage: generate_13005.py <architect checkout> [freeze]   (freeze defaults to 2b2096bf06)
Why: #13005 lists the ways the Rust `ilio` reject path differed from `ilio.py` at the Architect freeze: every grammar
reject plus the planning lines, the dry run reported as IL-REJECT lines, reject metrics rows, labelled repeated fields,
the datg option rules and the LONG class of a length refusal. Each case here is what the freeze printed and wrote.
What: each case is a list of steps run in order on one fresh copy of base_datg (or of a patched state); a step is
[verb, block, epoch, stdout, exit code, metrics.jsonl after the step or null]. `gap` names the #13005 item it pins.
Test: `tests/il_ilio.rs` (`check_prints_every_grammar_reject_and_the_planning_lines`,
`dry_run_refusals_report_through_the_reject_path`, `rejects_are_logged_to_metrics`, `a_repeated_field_is_labelled`,
`a_block_option_with_a_semicolon_or_alone_is_refused`, `a_length_refusal_is_classed_long`,
`a_dashboard_refusal_writes_nothing`).
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
TESTS = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, os.path.join(TESTS, "fixtures"))
import freeze_source  # noqa: E402

CHECKOUT = sys.argv[1]
FREEZE = sys.argv[2] if len(sys.argv) > 2 else "2b2096bf06"
SRC = freeze_source.extract(CHECKOUT, FREEZE)
FROZEN = os.path.join(TESTS, "support", "frozen_py.py")
EPOCH = 1795200000
# The scripts the subprocesses load (they run outside this process, so `source` cannot see them).
RAN = ["ilio.py", "datg.py", "datg_store.py", "msg_limits.py", "owner_item_check.py", "il_remind.py", "ids36.py",
       # dashboard_validate runs dashboard-db.py, which loads these.
       "dashboard-db.py", "architect_config.py", "brief_ids.py", "dashboard_derive.py", "dashboard_ids.py",
       "dashboard_jsonl.py", "dashboard_qual.py", "dashboard_schema.py", "dashboard_store.py", "level_lint.py",
       "owner_answers.py", "rc_urls.py", "technical_level.py"]


def blk(body):
    return "```il\n" + body + "\n```\n"


PAD_GOAL = '{"id":"fx-G0z","rank":9,"title":"Padding goal","finish":"' + "f" * 66000 + '","status":"parked","maps":""}'


def big_state():
    """base_datg with a parked goal whose `finish` puts state.json just over the 64 KiB bar, so any growth is refused."""
    st = json.load(open(os.path.join(HERE, "base_datg", "state.json"), encoding="utf-8"))
    st["goals"].append({"id": "fx-G0z", "rank": 9, "title": "Padding goal", "finish": "f" * 66000, "status": "parked",
                        "maps": ""})
    text = json.dumps(st, separators=(",", ":"), ensure_ascii=False) + "\n"
    # The Rust test rebuilds it by inserting PAD_GOAL before the `]` that closes "goals"; prove that is the same text.
    base = open(os.path.join(HERE, "base_datg", "state.json"), encoding="utf-8").read()
    at = base.index("]", base.index('"goals":['))
    assert base[:at] + "," + PAD_GOAL + base[at:] == text
    return text


# #13005 fix round: twelve 200-character refs make the session record about 3 KB, over the port's old 2048 B
# cap and under the freeze's 8192 B (datg SESSION_MAX, D9v).
SPEC_REF = '{"key":"spec","value":"local/briefs/spec.md"}'
PAD_REFS = "".join(',{"key":"p%02d","value":"%s"}' % (i, "v" * 200) for i in range(12))


def session_3k_state():
    """base_datg with the session's refs list padded after its one `spec` ref (the Rust test inserts PAD_REFS there)."""
    base = open(os.path.join(HERE, "base_datg", "state.json"), encoding="utf-8").read()
    at = base.index(SPEC_REF) + len(SPEC_REF)
    text = base[:at] + PAD_REFS + base[at:]
    st = json.loads(text)
    assert 2048 < len(json.dumps(st["session"], separators=(",", ":"), ensure_ascii=False).encode()) < 8192
    return text


DETAIL_CMD = ("First sentence of the context is here. Second sentence carries more of the detail. Then run: cargo test -p "
              "widget now. Third sentence closes the paragraph for the rule.")
# A valid block that grows the state by more than the prune of the base ledger frees.
GROW = blk("task: fx-T01\ndone: " + "d" * 380 + "\npct: 41\nremaining: " + "r" * 70 + "\nnew: T \"Big task\" done_when=\""
           + "w" * 290 + "\"\nnext: " + "n" * 380)
DETAIL_OK = ("The owner picks how the status page looks. Both ways keep the same data on the page. The choice only changes "
             "how dense the view reads for a person.")


def new_d(stars, tags=("", "")):
    """A valid `new: D` block whose two options carry the given `*` marks and label suffixes."""
    return blk("task: fx-T01\ndone: x\npct: 1\nnew: D \"Which layout?\" detail=\"" + DETAIL_OK + "\" opts \"Plain" + tags[0]
               + " :: keep the page short and calm\"" + stars[0] + "|\"Rich" + tags[1] + " :: add colour and more density\""
               + stars[1] + "\nnext: y")


NEW_D2 = new_d(("*", "*"))
NEW_D0 = new_d(("", ""))
NEW_D_TWO_LABELLED = new_d(("", ""), (" (Recommended)", " (Recommended)"))
NEW_D_ONE_LABELLED = new_d(("", ""), ("", " (Recommended)"))
CASES = {
    # 1: every grammar reject, then the planning lines (`check_all`).
    "grammar_rejects_then_planning": (1, None, [("check", blk("task: fx-T01\ndone: x\npct: 101\nnew: T \"First\"\nnext: password = abcdefgh1"))]),
    "missing_order_then_planning": (1, None, [("check", blk("task: fx-T01\npct: 5\ndone: x\nnew: T \"First\""))]),
    "two_stale_ids_one_line": (1, None, [("check", blk("task: fx-T01\ndone: x\npct: 5\nopen: fx-D77 fx-T0o\nnext: y"))]),
    "apply_prints_every_reject": (1, None, [("apply", blk("task: fx-T01\ndone: x\npct: 101\nnew: T \"First\"\nnext: password = abcdefgh1"))]),
    # 2: the dry run (datg's own checks, then the commit on a copy) reports through IL-REJECT, rc 1.
    "new_d_bare_command_in_detail": (2, None, [("check", blk("task: fx-T01\ndone: x\npct: 1\nnew: D \"Which way?\" detail=\"" + DETAIL_CMD
                                                             + "\" opts \"Plain :: keep it short\"*|\"Rich :: add colour\"\nnext: y"))]),
    "new_a_command_in_title_apply": (2, None, [("apply", blk("task: fx-T01\ndone: asked again\npct: 25\nnew: A \"Run: cargo test -p widget first\" opts yes*|no\nnext: wait"))]),
    "state_over_the_size_bar": (2, "big", [("check", GROW), ("apply", GROW)]),
    # 2 (dashboard validation): the store's create rule refuses a D whose options carry two `recommended`, or none.
    "new_d_two_recommended": (2, None, [("check", NEW_D2), ("apply", NEW_D2)]),
    "new_d_no_recommended": (2, None, [("check", NEW_D0), ("apply", NEW_D0)]),
    # No `*`: the store flags the one option labelled "(Recommended)", and refuses two such labels. The accepted case has
    # a check step only: its apply creates a dashboard item, which the port leaves to Python.
    "new_d_two_labelled_recommended": (2, None, [("check", NEW_D_TWO_LABELLED), ("apply", NEW_D_TWO_LABELLED)]),
    "new_d_one_labelled_recommended": (2, None, [("check", NEW_D_ONE_LABELLED)]),
    # 2 (fix round): a session record of about 3 KB is under the freeze's 8192 B cap: check and apply accept it.
    "session_record_3k_accepted": (8, "session3k", [("check", blk("task: fx-T01\ndone: x\npct: 41\nnext: y")),
                                                    ("apply", blk("task: fx-T01\ndone: x\npct: 41\nnext: y"))]),
    # 3: one metrics row per reject line, for check and apply; an accepted check adds none.
    "metrics_rows_for_check_and_apply": (3, None, [("check", blk("task: fx-T01\ndone: x\npct: 5\npct: abc\nnext: password = abcdefgh1")),
                                                   ("apply", blk("task: fx-T01\ndone: x\npct: 1\nnew: T \"First\"\nnext: y")),
                                                   ("check", blk("task: fx-T01\ndone: x\npct: 41\nnext: y"))]),
    # 4: a field that repeats is labelled <field>[<i>].
    "repeated_pct": (4, None, [("check", blk("task: fx-T01\ndone: x\npct: 5\npct: abc\nnext: y"))]),
    "repeated_task_and_done": (4, None, [("check", blk("task: fx-T01\ntask: fx-T77\ndone: x\ndone: see R01-z\npct: 5\nnext: y"))]),
    # 6: datg `_check_opts` through a block line.
    "new_a_one_option": (6, None, [("check", blk("task: fx-T01\ndone: x\npct: 1\nnew: A \"Approve the push\" opts yes\nnext: y"))]),
    "new_a_semicolon_label": (6, None, [("check", blk("task: fx-T01\ndone: x\npct: 1\nnew: A \"Approve the push\" opts yes;no\nnext: y"))]),
    # 7: a datg length refusal (`_lim ... (got N)`) is LONG <field>: <got> > <cap>.
    "remaining_over_cap": (7, None, [("check", blk("task: fx-T01\ndone: x\npct: 5\nremaining: " + "r" * 86 + "\nnext: y"))]),
    "act_goal_over_cap": (7, None, [("check", blk("task: fx-T01\ndone: x\npct: 5\nnext: y\nact: pushed | goal: fx-G01234567890123456789012"))]),
    "new_done_when_over_cap": (7, None, [("check", blk("task: fx-T01\ndone: x\npct: 5\nnew: T \"Long when\" done_when=\"" + "d" * 307 + "\"\nnext: y"))]),
}


def main():
    out = {}
    for name, (gap, state, steps) in CASES.items():
        work = tempfile.mkdtemp(prefix="il-13005-")
        datg = os.path.join(work, "p", ".trusty-mpm", "datg")
        shutil.copytree(os.path.join(HERE, "base_datg"), datg)
        if state in ("big", "session3k"):
            with open(os.path.join(datg, "state.json"), "w", encoding="utf-8") as f:
                f.write(big_state() if state == "big" else session_3k_state())
        idir = os.path.join(work, "ilio")
        os.makedirs(idir)
        shutil.copy(os.path.join(HERE, "ilio", "r-library.json"), idir)
        rows = []
        for n, (verb, text) in enumerate(steps):
            epoch = EPOCH + 60 * n
            env = dict(os.environ, FROZEN_EPOCH=str(epoch), ILIO_PROJECT=os.path.join(work, "p"), ILIO_DIR=idir,
                       DASHBOARD_ROOT=os.path.join(work, "dash"), ARCHITECT_INBOX_DIR=os.path.join(work, "inbox"),
                       ILIO_WHO="tm-architect", DATG_NOTIFY_CMD="/usr/bin/true")
            for k in ("DATG_SESSION", "DATG_STATE_DIR", "TMUX_PANE", "ILIO_SESSION"):
                env.pop(k, None)
            r = subprocess.run(["python3", "-I", FROZEN, SRC, "ilio", verb], input=text, capture_output=True, text=True,
                               env=env)
            m = os.path.join(idir, "metrics.jsonl")
            metrics = open(m, encoding="utf-8").read() if os.path.exists(m) else None
            rows.append([verb, text, epoch, r.stdout, r.returncode, metrics])
        out[name] = {"gap": gap, "state": state, "steps": rows}
        shutil.rmtree(work)
    src = freeze_source.source(CHECKOUT, FREEZE, RAN, SRC)
    doc = {"source": src, "cases": out}
    with open(os.path.join(HERE, "reject_parity_13005.json"), "w", encoding="utf-8") as f:
        json.dump(doc, f, ensure_ascii=False, indent=1)
        f.write("\n")
    for k, v in out.items():
        print(k, [(s[0], s[4], s[3]) for s in v["steps"]])


main()
