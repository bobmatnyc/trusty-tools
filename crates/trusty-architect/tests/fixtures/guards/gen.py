"""Records the `datg_guards.py` golden for tests/guards_parity.rs (#12298).

Run: python3 -I gen.py <Architect checkout> <freeze commit> > golden.json
Exports the Architect's scripts/ at the freeze commit once (freeze_source.extract). Per case, writes the
case's SYNTHETIC files (a ledger state.json and log.jsonl, CLAUDE.md files and their imports, a home
directory) under a temp dir with `{tmp}` in a file's text replaced by it, and creates its directories.
One CHILD (`python3 -I -X utf8 -B`) then runs every case against the frozen `datg_guards`, with the
environment set per case (HOME, and DATG_SESSION when given) and `datetime.now` fixed to the case's
`now_us` in `datg_guards` and `datg_store` (so `guard_lines` and the `guards.jsonl` stamp are
deterministic). Per case it keeps `raw_guard_mode(project)`; then, when state.json parses to an object:
`policy_flags`, `supersession_flags`, `delivery_flags(st, read_log(project, 262144), now)`, `guard_lines`,
`card_check(st, prompt, goal)`, `dispatch_card(project, st, prompt)` and the `guards.jsonl` text it left,
`evidence_gaps(closed)`, then `delivery_gaps(closed)` and `closed` after it, each as {ok: value} or
{error: the exception's last traceback line}. An id in a gap pair, the input `closed` and
`closed` after `delivery_gaps` are kept as `json.dumps` text, so their key order survives a reader that sorts.
The temp dir is written as `{tmp}` in every recorded text, and the recording fails if it is left.
Every text is made up.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHILD = r'''
import copy, json, os, sys
from datetime import datetime, timedelta, timezone
src, spec_path, out_path = sys.argv[1:4]
sys.path.insert(0, src)
import datg_store
import datg_guards as g

NOW = [None]


class Fixed(datetime):
    @classmethod
    def now(cls, tz=None):
        return NOW[0]


g.datetime = Fixed
datg_store.datetime = Fixed


def err(e):
    mod, name = type(e).__module__, type(e).__qualname__
    return (name if mod in ("builtins", "__main__") else f"{mod}.{name}") + f": {e}"


def call(f):
    try:
        return {"ok": f()}
    except Exception as e:
        return {"error": err(e)}


def pairs(gaps):
    return [[json.dumps(t, ensure_ascii=False), m] for t, m in gaps]


out = []
for case in json.load(open(spec_path, encoding="utf-8")):
    project = os.path.join(case["tmp"], "proj")
    os.environ.clear()
    os.environ.update(case["env"])
    now = datetime(1970, 1, 1, tzinfo=timezone.utc) + timedelta(microseconds=case["now_us"])
    NOW[0] = now
    rec = {"raw_guard_mode": g.raw_guard_mode(project)}
    try:
        with open(datg_store.paths(project)[1], encoding="utf-8") as f:
            st = json.load(f)
    except (OSError, ValueError):
        st = None
    rec["st_is_object"] = isinstance(st, dict)
    if isinstance(st, dict):
        prompt, goal, closed = case["prompt"], case["goal"], copy.deepcopy(case["closed"])
        rec["policy_flags"] = call(lambda: g.policy_flags(project, st, now))
        rec["supersession_flags"] = call(lambda: g.supersession_flags(st))
        records = datg_store.read_log(project, 262144)
        rec["delivery_flags"] = call(lambda: g.delivery_flags(st, records, now))
        rec["guard_lines"] = g.guard_lines(project, st)
        rec["card_check"] = call(lambda: g.card_check(st, prompt, goal))
        rec["dispatch_card"] = call(lambda: list(g.dispatch_card(project, st, prompt)))
        gpath = os.path.join(datg_store.paths(project)[0], "guards.jsonl")
        rec["guards_jsonl"] = open(gpath, encoding="utf-8").read() if os.path.isfile(gpath) else None
        rec["evidence_gaps"] = call(lambda: pairs(g.evidence_gaps(closed)))
        rec["delivery_gaps"] = call(lambda: pairs(g.delivery_gaps(closed)))
        rec["closed_after"] = json.dumps(closed, ensure_ascii=False)
    out.append(rec)
loaded = sorted(os.path.relpath(m.__file__, src) for m in list(sys.modules.values())
                if (getattr(m, "__file__", None) or "").startswith(src + os.sep))
with open(out_path, "w", encoding="utf-8") as f:
    json.dump({"loaded": loaded, "cases": out}, f, ensure_ascii=False)
'''

CHECKOUT, FREEZE = sys.argv[1:3]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
NOW_US = 1_780_000_000_000_000   # 2026-05-28T20:26:40Z
NOW_S = NOW_US // 1_000_000
DATG = "proj/.trusty-mpm/datg"
STATE, LOG = DATG + "/state.json", DATG + "/log.jsonl"
FUTURE, PAST = "2999-01-01T00:00Z", "2001-01-01T00:00:00Z"


def goal(gid, rank, status="active"):
    return {"id": gid, "status": status, "rank": rank, "title": "goal " + gid}


def task(tid, gid="xx-G01", status="open", title="ship the widget", **extra):
    return {"id": tid, "goal": gid, "status": status, "title": title, **extra}


def ruling(rid, quote, cite="dashboard D7", by="owner", status="answered", until=None, **extra):
    src = {"by": by, "cite": cite, "quote": quote}
    if until is not None:
        src["until"] = until
    return {"id": rid, "kind": "D", "status": status, "source": src, **extra}


def state(goals=None, tasks=(), items=(), session=None, config=None, code="xx", **extra):
    st = {"v": 1, "code": code, "next": {}, "goals": [goal("xx-G01", 1), goal("xx-G02", 2)] if goals is None
          else goals, "items": list(items), "tasks": list(tasks),
          "session": {"written_epoch": NOW_S - 60} if session is None else session}
    if config is not None:
        st["config"] = config
    st.update(extra)
    return {STATE: json.dumps(st, ensure_ascii=False)}


def log(*recs):
    return {LOG: "".join((r if isinstance(r, str) else json.dumps(r)) + "\n" for r in recs)}


def done(tid, note, mins_ago):
    """One `done` event `mins_ago` minutes before NOW, stamped to the minute as datg.py writes it."""
    ts = time.strftime("%Y-%m-%dT%H:%MZ", time.gmtime(NOW_S - mins_ago * 60))
    return {"t": ts, "ev": "done", "id": tid, "note": note}


def files(*parts):
    out = {}
    for p in parts:
        out.update(p)
    return out


RULES = [ruling("xx-D01", "keep 2 helpers and 3 reviewers", cite="dashboard D7")]
CARD_TASKS = [task("xx-T1f"), task("xx-T1n"), task("xx-T2a", status="done"), task("xx-T2b", gid="xx-G02")]
POLICY = ("# Project rules\n"
          "Run 4 helpers at once.\n"
          "Run 2 helpers at once.\n"
          "Use three reviewers and   five   reviewers.\n"
          "At 10:30 helpers meet; v2 helpers; 50% helpers; 3.5 helpers; two more agents; 3 more helpers.\n"
          "Ｒun 1 helper.\n"
          "```\n@{tmp}/proj/fenced.md\n6 helpers in a fence still count\n```\n"
          "See `@code-span.md` and @sub/a.md, also @./local.md. and @~/Home.md\n"
          "Then @{tmp}/outside.md and @missing.md and @sub\n")
# #12298: the space before `@CLAUDE.md` (d.md) and `@f.md` (e.md), and the capital H in `Home.md`, keep the
# recorded JSON text clear of the public-leaks EMAIL and OPERATOR_PATH patterns (an escaped newline before
# `@`, a lowercase file name under the `home` directory); the import branches they exercise are unchanged.
CHAIN = {"proj/sub/a.md": "@b.md\n1 helper\n", "proj/sub/b.md": "@c.md\n",
         "proj/sub/c.md": "@../d.md\n", "proj/d.md": "@e.md\n @CLAUDE.md\n",
         "proj/e.md": "Five hops: 7 helpers.\n @f.md\n", "proj/f.md": "Six hops: 9 helpers.\n",
         "proj/local.md": "8 reviewers here\n", "proj/code-span.md": "11 helpers\n",
         "proj/fenced.md": "12 helpers\n", "home/Home.md": "Home: 0 helpers\n",
         "outside.md": "Outside: 6 reviewers\n", "proj/.claude/CLAUDE.md": "Twelve Helpers listed\n",
         "proj/CLAUDE.local.md": "local: 2 reviewer\n"}
CLOSED_EVIDENCE = [
    ["task", {"id": "xx-T01", "outcome": "merged https://example.test/pr/4"}],
    ["task", {"id": "xx-T02", "outcome": "fixed in #123."}],
    ["task", {"id": "xx-T03", "outcome": "see#12 and ##45"}],
    ["task", {"id": "xx-T04", "outcome": "issue #12345678 and #12a"}],
    ["task", {"id": "xx-T05", "outcome": "landed abc1234"}],
    ["task", {"id": "xx-T06", "outcome": "landed abcdefa and 1234567 and ABC12345x"}],
    ["task", {"id": "xx-T07", "outcome": "edited src/main.rs"}],
    ["task", {"id": "xx-T08", "outcome": "edited a/b.c and 1.2/3.4 and w/o.y"}],
    ["task", {"id": "xx-T09", "outcome": "Run #42 passed"}],
    ["task", {"id": "xx-T10", "outcome": "id 5 and run 3 and job12 "}],
    ["task", {"id": "xx-T11", "outcome": "job 12345 ok"}],
    ["task", {"id": "xx-T12", "outcome": "msg=99999 sent"}],
    ["task", {"id": "xx-T13", "outcome": "done, it works"}],
    ["task", {"id": "xx-T14", "outcome": ""}],
    ["task", {"id": "xx-T15"}],
    ["goal", {"id": "xx-G01", "outcome": "nothing"}],
    ["task", {"id": 7, "outcome": "a very long outcome with no reference at all " * 3}],
    ["task", {"id": "xx-T16", "outcome": "docs/guide.markdown1 and x/y.toolongext9"}],
    ["task", {"id": "xx-T17", "outcome": "it's \"quoted\" ünïcode"}],
]
CLOSED_DELIVERY = [
    ["task", {"id": "xx-T20", "outcome": "msg id: abc123def", "delivery": "sent"}],
    ["task", {"id": "xx-T21", "outcome": "api id 123456", "delivery": "acknowledged"}],
    ["task", {"id": "xx-T22", "outcome": "pane capture: logs/p.txt", "delivery": " Delivered "}],
    ["task", {"id": "xx-T23", "outcome": "x", "delivery": "bogus"}],
    ["task", {"id": "xx-T24", "outcome": "exit code 0", "needs": "delivered"}],
    ["task", {"id": "xx-T25", "outcome": "reply ref #77", "needs": "teleported"}],
    ["task", {"id": "xx-T26", "outcome": "nothing", "delivery": 5, "needs": None}],
    ["task", {"id": "xx-T27", "outcome": 7, "needs": "sent"}],
    ["task", {"id": "xx-T28", "outcome": "ack: 4f", "delivery": "acknowledged", "needs": "acknowledged"}],
    ["task", {"outcome": "inbox read = mail/1", "delivery": "delivered"}],
    ["task", {"id": "xx-T29", "outcome": "plain"}],
    ["goal", {"id": "xx-G01", "delivery": "sent"}],
    ["task", {"id": "xx-T30", "outcome": "message 12345", "delivery": "sent", "needs": "sent"}],
    ["task", {"id": "xx-T31", "outcome": "send: tok-abcdef", "needs": "sent"}],
    ["task", {"id": "xx-T32", "outcome": "mailbox: box/inbox and reply id = 12", "needs": "acknowledged"}],
]
REPAIR_LOG = log(done("xx-T40", "fix the gate", 30), done("xx-T41", "flaky test rerun", 20),
                 "{not json", "[1, 2]", '{"ev": "done", "id": "xx-T49"', "",
                 done("xx-G01", "repair goal", 10), {"ts": "2026-05-28T20:00:00Z", "kind": "notice", "id": "x"},
                 done("xx-T42", "Clippy warnings", 5), done("xx-T43", "Ship feature", 60 * 25),
                 done("xx-T44\n", "lint", 3))

# name, files, dirs, env, prompt, goal, closed, now_us
CASES = [
    ("card-hex-id-passes", state(tasks=CARD_TASKS), [], {}, "Goal: xx-G01 go. Task: xx-T1f", "xx-G01", [],
     NOW_US),
    ("card-base34-id-with-n-refused-shadow", state(tasks=CARD_TASKS), [], {"DATG_SESSION": "pm-a"},
     "Goal: xx-G01\nTask: xx-T1n", "xx-G01", [], NOW_US),
    ("card-base34-id-with-n-refused-enforce", state(tasks=CARD_TASKS, config={"guard_mode": "enforce"}), [], {},
     "Goal: xx-G01\nTask: xx-T1n", "xx-G01", [], NOW_US),
    ("card-done-task-shadow", state(tasks=CARD_TASKS), [], {}, "Goal: xx-G01 Task:xx-T2a", "xx-G01", [], NOW_US),
    ("card-other-goal-enforce", state(tasks=CARD_TASKS, config={"guard_mode": "enforce"}), [], {},
     "Goal:  xx-G01 Task:\txx-T2b", "xx-G01", [], NOW_US),
    ("card-unknown-task", state(tasks=CARD_TASKS), [], {}, "Goal: xx-G01 Task: xx-T3c", "xx-G01", [], NOW_US),
    ("card-stamp-passes", state(tasks=CARD_TASKS), [], {}, "Task: xx-T1f@1207 Goal: xx-G01", "xx-G01", [],
     NOW_US),
    ("card-word-after-id", state(tasks=CARD_TASKS), [], {}, "Goal: xx-G01 Task: xx-T1fx", "xx-G01", [], NOW_US),
    ("card-uppercase-hex", state(tasks=CARD_TASKS), [], {}, "Goal: xx-G01 Task: xx-T1F", "xx-G01", [], NOW_US),
    ("card-no-goal-allows", state(tasks=CARD_TASKS), [], {}, "Task: xx-T1n only", "xx-G01", [], NOW_US),
    ("card-base34-goal-not-seen", state(tasks=CARD_TASKS), [], {}, "Goal: xx-G0n Task: xx-T9z", "xx-G0n", [],
     NOW_US),
    ("card-guards-file-unwritable", state(tasks=CARD_TASKS), [DATG + "/guards.jsonl"], {},
     "Goal: xx-G01 Task: xx-T1n", "xx-G01", [], NOW_US),
    ("card-config-not-object", state(tasks=CARD_TASKS, config="enforce"), [], {}, "Goal: xx-G01 Task: xx-T1n",
     "xx-G01", [], NOW_US),
    ("card-code-missing", {STATE: json.dumps({"goals": [], "tasks": []})}, [], {}, "Goal: xx-G01", "xx-G01", [],
     NOW_US),
    ("card-non-object-task", state(tasks=["xx-T1f", task("xx-T1f")]), [], {}, "Goal: xx-G01 Task: xx-T1f",
     "xx-G01", [], NOW_US),
    ("card-unicode-session", state(tasks=CARD_TASKS), [], {"DATG_SESSION": "pm-ü"},
     "Goal: xx-G01 Task: xx-T1n", "xx-G01", [], NOW_US),
    ("policy-conflicts-and-imports", files(state(items=RULES), {"proj/CLAUDE.md": POLICY}, CHAIN), ["proj/sub"],
     {}, "", "xx-G01", [], NOW_US),
    ("policy-no-current-ruling", files(state(items=[
        ruling("xx-D01", "keep 2 helpers", until=PAST), ruling("xx-D02", "keep 2 helpers", by="architect"),
        ruling("xx-D03", "keep 2 helpers", status="open"),
        ruling("xx-D04", "keep 2 helpers", superseded_by="xx-D05"), ruling("xx-D05", "no numbers here"),
        ruling("xx-D06", "two more helpers"), {"id": "xx-D07", "status": "answered", "source": "owner"}]),
        {"proj/CLAUDE.md": "Run 4 helpers.\n"}), [], {}, "", "xx-G01", [], NOW_US),
    ("policy-until-future-and-unparsed", files(state(items=[
        ruling("xx-D01", "max 2 helpers", until=FUTURE), ruling("xx-D02", "use 1 reviewer", until="soon"),
        ruling("xx-D03", ["3 testers"], cite=None)]),
        {"proj/CLAUDE.md": "Run 4 helpers, 2 reviewers and 5 testers.\n"}), [], {}, "", "xx-G01", [], NOW_US),
    ("policy-capped-at-eight", files(state(items=RULES), {"proj/CLAUDE.md": "".join(
        f"line {n}: run {n + 3} helpers\n" for n in range(10))}), [], {}, "", "xx-G01", [], NOW_US),
    ("policy-ruling-without-id", files(state(items=[{"status": "answered", "source": {
        "by": "owner", "quote": "2 helpers"}}]), {"proj/CLAUDE.md": "Run 4 helpers.\n"}), [], {}, "", "xx-G01",
     [], NOW_US),
    ("policy-roots-are-directories", files(state(items=RULES), {"proj/CLAUDE.local.md": "5 helpers\r\n"}),
     ["proj/CLAUDE.md", "proj/.claude/CLAUDE.md"], {}, "", "xx-G01", [], NOW_US),
    ("policy-items-not-list", {STATE: json.dumps({"code": "xx", "items": {"a": 1}, "goals": [], "tasks": []})},
     [], {}, "", "xx-G01", [], NOW_US),
    ("supersession-flags", state(items=[
        ruling("xx-D01", "a", superseded_by="xx-D02"), ruling("xx-D02", "b"),
        ruling("xx-D03", "c", superseded_by="xx-D09"), ruling("xx-D04", "d", superseded_by="xx-D05"),
        ruling("xx-D05", "e", by="architect"), ruling("xx-D06", "f", superseded_by=7),
        ruling("xx-D08", "g", superseded_by=None), {"id": 7, "source": {"by": "owner"}},
        {"superseded_by": "xx-D02"}]), [], {}, "", "xx-G01", [], NOW_US),
    ("supersession-unhashable-link", state(items=[ruling("xx-D01", "a", superseded_by=["xx-D02"]),
                                                  ruling("xx-D02", "b")]), [], {}, "", "xx-G01", [], NOW_US),
    ("supersession-successor-source-text", state(items=[ruling("xx-D01", "a", superseded_by="xx-D02"),
                                                        {"id": "xx-D02", "source": "owner said"}]),
     [], {}, "", "xx-G01", [], NOW_US),
    ("idle-ready-at-threshold", state(tasks=[task("xx-T01"), task("xx-T02", gid="xx-G02"),
                                             task("xx-T03", gid="xx-G09")], session={"written_epoch": NOW_S - 900}),
     [], {}, "", "xx-G01", [], NOW_US),
    ("idle-ready-below-threshold", state(tasks=[task("xx-T01")], session={"written_epoch": NOW_S - 900}), [], {},
     "", "xx-G01", [], NOW_US + 999_999 - 1_000_000),
    ("idle-ready-held-or-staffed", state(tasks=[task("xx-T01")], session={"written_epoch": NOW_S - 4000,
                                                                          "hold": "waiting on owner"}),
     [], {}, "", "xx-G01", [], NOW_US),
    ("idle-written-not-int", state(tasks=[task("xx-T01")], session={"written_epoch": "1700000000"}), [], {}, "",
     "xx-G01", [], NOW_US),
    ("idle-goal-ranks-sorted", state(goals=[goal("xx-G02", 2), goal("xx-G01", 1), goal("xx-G03", 3, "parked")],
                                     tasks=[task("xx-T0" + str(n), gid="xx-G0" + str(1 + n % 2)) for n in range(8)],
                                     session={"written_epoch": NOW_S - 7261}), [], {}, "", "xx-G01", [], NOW_US),
    ("repair-displacing-delivery", state(tasks=[
        task("xx-T01", status="running", title="repair: the hook"), task("xx-T02", status="running",
                                                                        title="Re-run flaky tests"),
        task("xx-T03", title="ship the export"), task("xx-T04", title="fix the CI"),
        task("xx-T05", gid="xx-G02", title="ship more")]), [], {}, "", "xx-G01", [], NOW_US),
    ("repair-prefix-word-counts", state(tasks=[
        task("xx-T01", status="running", title="repaired? no: checking"), task("xx-T03", title="ship it")]),
     [], {}, "", "xx-G01", [], NOW_US),
    ("repair-loop-and-malformed-log", files(state(), REPAIR_LOG), [], {}, "", "xx-G01", [], NOW_US),
    ("repair-loop-broken-by-delivery", files(state(), log(done("xx-T40", "fix the gate", 30),
                                                          done("xx-T41", "retries", 20), done("xx-T42", "tooling", 5),
                                                          done("xx-T43", "ship the export", 4))),
     [], {}, "", "xx-G01", [], NOW_US),
    ("repair-loop-log-unreadable", state(), [LOG], {}, "", "xx-G01", [], NOW_US),
    ("goal-rank-missing", state(goals=[{"id": "xx-G01", "status": "active"}]), [], {}, "", "xx-G01", [], NOW_US),
    ("goal-rank-mixed-types", state(goals=[goal("xx-G01", 1), goal("xx-G02", "2")]), [], {}, "", "xx-G01", [],
     NOW_US),
    ("session-not-object", state(session="pm"), [], {}, "", "xx-G01", [], NOW_US),
    ("evidence-gaps", state(), [], {}, "", "xx-G01", CLOSED_EVIDENCE, NOW_US),
    ("evidence-null-outcome", state(), [], {}, "", "xx-G01", [["task", {"id": "xx-T01", "outcome": None}]],
     NOW_US),
    ("delivery-gaps", state(), [], {}, "", "xx-G01", CLOSED_DELIVERY, NOW_US),
    ("state-malformed-names-enforce", {STATE: '{"code": "xx", "config": {"guard_mode" :  "enforce"'}, [], {},
     "", "xx-G01", [], NOW_US),
    ("state-malformed-shadow", {STATE: '{"code": "xx", "config": {"guard_mode": "shadow"'}, [], {}, "",
     "xx-G01", [], NOW_US),
    ("state-unreadable", {}, [STATE], {}, "", "xx-G01", [], NOW_US),
    ("state-missing", {}, [DATG], {}, "", "xx-G01", [], NOW_US),
    ("state-not-object", {STATE: "[1, 2]"}, [], {}, "", "xx-G01", [], NOW_US),
    ("state-config-list", {STATE: json.dumps({"config": ["enforce"], "guard_mode": "enforce"})}, [], {}, "",
     "xx-G01", [], NOW_US),
]


def lay_out(tmp, case_files, dirs):
    for rel, text in case_files.items():
        path = os.path.join(tmp, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "wb") as f:
            f.write(text.replace("{tmp}", tmp).encode("utf-8"))
    for d in dirs:
        os.makedirs(os.path.join(tmp, d), exist_ok=True)


def main():
    names = [c[0] for c in CASES]
    assert len(names) == len(set(names))
    root = tempfile.mkdtemp()
    specs = []
    for n, (name, case_files, dirs, env, prompt, gl, closed, now_us) in enumerate(CASES):
        tmp = os.path.join(root, f"c{n:02d}")
        os.makedirs(os.path.join(tmp, "home"))
        lay_out(tmp, case_files, dirs)
        full_env = {"HOME": tmp + "/home", **{k: v.replace("{tmp}", tmp) for k, v in env.items()}}
        specs.append({"tmp": tmp, "env": full_env, "prompt": prompt, "goal": gl, "closed": closed,
                      "now_us": now_us})
    spec, saved = os.path.join(root, "spec.json"), os.path.join(root, "out.json")
    with open(spec, "w", encoding="utf-8") as f:
        json.dump(specs, f, ensure_ascii=False)
    p = subprocess.run([sys.executable, "-I", "-X", "utf8", "-B", "-c", CHILD, SRC, spec, saved],
                       env={"PATH": "/usr/bin:/bin", "LC_ALL": "en_US.UTF-8", "LANG": "en_US.UTF-8"},
                       cwd=root, capture_output=True, timeout=60)
    assert p.returncode == 0 and p.stderr == b"", p.stderr.decode("utf-8", "replace")
    with open(saved, encoding="utf-8") as f:
        child = json.load(f)
    results = child["cases"]
    cases = []
    for (name, case_files, dirs, env, prompt, gl, closed, now_us), spec_rec, got in zip(CASES, specs, results):
        tmp = spec_rec["tmp"]
        text = json.dumps(got, ensure_ascii=False)
        for t in (os.path.realpath(tmp), tmp):
            text = text.replace(t, "{tmp}")
        got = json.loads(text)
        out = {"name": name, "files": case_files, "dirs": dirs, "env": {"HOME": "{tmp}/home", **env},
               "prompt": prompt, "goal": gl, "closed": json.dumps(closed, ensure_ascii=False), "now_us": now_us,
               **got}
        assert root not in json.dumps(out, ensure_ascii=False), name
        cases.append(out)
    source = freeze_source.source(CHECKOUT, FREEZE, child["loaded"], SRC)
    json.dump({"source": source, "recorded_with": {"python": sys.version.split()[0]}, "cases": cases},
              sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")
    shutil.rmtree(root)
    shutil.rmtree(os.path.dirname(SRC))


main()
