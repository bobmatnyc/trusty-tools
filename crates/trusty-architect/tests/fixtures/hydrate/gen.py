"""Records the hydrate goldens for tests/hydrate_parity.rs (#12290 W3b-1).

Run: python3 -I gen.py <architect checkout> <freeze sha> > golden.json
Exports scripts/ at the freeze commit (freeze_source.py) and copies it into each synthetic world <W> as
<W>/scripts, so the frozen hydrate.py's REPO is <W>. A driver runs `hydrate.main(argv)` with `time.time`
frozen at NOW and `sys.executable` pointed at a dispatcher outside <W> that sends `datg.py`, `dashboard-db.py`
and `architect-mcp.py` to shell stand-ins inside <W> (datg.sh, dash.sh, mcp.sh: each prints a file of the
state dir or world and exits with a recorded code). A stub `tmux` on PATH answers `list-sessions` and
`display` from <W>/tmux. The port's replay sets DATG_CMD, DASHBOARD_DB_CMD and ARCHITECT_MCP_CMD to the same
stand-ins. Each case records the files it starts from and, per run, the argv, stdout, stderr and exit code;
hydrate writes nothing, which the replay also checks. Every session, project, id and text is made up.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
RAN = ["hydrate.py", "datg.py", "instructions_intake.py", "instructions_verify.py"]

NOW = 1792216800.0  # 2026-10-17T06:00:00Z
W_LEN = 72  # every world path has this length, so an error cut at 90 characters cuts the same text

DRIVER = """import sys, time
src, now, exe = sys.argv[1], float(sys.argv[2]), sys.argv[3]
time.time = lambda: now
sys.executable = exe
sys.path.insert(0, src)
import hydrate
sys.exit(hydrate.main(sys.argv[4:]))
"""

DISPATCH = """#!/bin/sh
case "$1" in
  */datg.py) shift; exec /bin/sh <W>/datg.sh "$@";;
  */dashboard-db.py) shift; exec /bin/sh <W>/dash.sh "$@";;
  */architect-mcp.py) shift; exec /bin/sh <W>/mcp.sh "$@";;
esac
exit 99
"""

DATG = """sd="$4"; verb="$5"
case "$verb" in
  fresh|acts) f="$sd/$verb";;
  *) echo "datg stub: no verb $verb" >&2; exit 9;;
esac
[ -f "$f.out" ] && cat "$f.out"
[ -f "$f.code" ] && exit "$(cat "$f.code")"
exit 0
"""

ONE = """[ -f <W>/{n}.out ] && cat <W>/{n}.out
[ -f <W>/{n}.code ] && exit "$(cat <W>/{n}.code)"
exit 0
"""

TMUX = """#!/bin/sh
case "$1" in
  list-sessions) [ -f <W>/tmux/sessions ] || { echo "no server running" >&2; exit 1; }; cat <W>/tmux/sessions;;
  display) t="$4"; t="${t#=}"; t="${t%:}"; [ -f "<W>/tmux/panes/$t" ] || exit 1; cat "<W>/tmux/panes/$t";;
  *) exit 2;;
esac
"""


def jl(*rows):
    return "".join(json.dumps(r, ensure_ascii=False) + "\n" for r in rows)


PA_STATE = {"code": "pa", "v": 2, "tasks": [
    {"id": "pa-T01", "title": "Build the widget", "status": "open", "pct": 40, "progress_at": "2026-10-17T05:30Z"},
    {"id": "pa-T02", "title": "Old task", "status": "done", "pct": 100, "progress_at": "2026-10-17T05:40Z"},
    {"id": "pa-T03", "title": "Before the window", "status": "open", "pct": 10, "progress_at": "2026-10-16T05:40Z"},
    {"id": "pa-T04", "title": "No pct", "status": "open", "progress_at": "2026-10-17T05:50:10Z"},
    {"id": "pa-T05", "title": "Second  move\tspaced", "status": "wip", "pct": 75, "progress_at": "2026-10-17T05:59:59.500Z"},
], "session": {"next": "Merge the widget PR after review and then start the follow-up for the gadget; " * 2,
               "task": "pa-T01", "waiting_on": [{"who": "owner", "what": "a ruling on the colour"},
                                                {"who": "ci", "what": "the build"}],
               "owed": ["x", "y", "z"], "written_at": "2026-10-17T05:58Z", "written_epoch": 1792215480}}
PA_LOG = jl(
    {"t": "2026-10-17T04:00Z", "ev": "open", "id": "pa-T00", "note": "too old"},
    {"t": "2026-10-17T05:01Z", "ev": "open", "id": "pa-T05"},
    {"t": "2026-10-17T05:02Z", "ev": "open", "id": "pa-T06", "note": "A brand new task with a long note that runs past fifty characters"},
    {"t": "2026-10-17T05:03Z", "ev": "done", "id": "pa-T02"},
    {"t": "2026-10-17T05:04Z", "ev": "update", "id": "pa-T01", "note": "pulse"},
    {"t": "2026-10-17T05:05Z", "ev": "update", "id": "pa-T01"},
    {"t": "2026-10-17T05:06Z", "ev": "open", "id": "pa-D01"},
    {"ts": "2026-10-17T05:07Z", "kind": "drift", "session": "tm-a"},
) + "not json\n" + jl({"t": "bad time", "ev": "open", "id": "pa-T09"})
PA_ACTS = jl(
    {"ts": "2026-10-17T04:58Z", "kind": "act", "who": "pm", "what": "before the window"},
    {"ts": "2026-10-17T05:00Z", "kind": "act", "who": "pm", "what": "at the floor"},
    {"ts": "2026-10-17T05:10Z", "kind": "act", "who": "pm", "what": "opened PR 7 for the widget"},
    {"ts": "2026-10-17T05:20:30Z", "kind": "act", "who": "pm", "what": "ran the tests: " + "ok " * 60},
    {"ts": "2026-10-17T05:30Z", "kind": "act", "who": "pm", "what": "café update ✓"},
)
PB_STATE = {"code": "pb", "tasks": [{"id": "pb-T01", "title": "Quiet", "status": "open"}], "session": {"written_epoch": 1792100000}}
PC_STATE = {"code": "pc", "tasks": [], "session": {"next": "", "written_epoch": 1792216000}}
ARCH_STATE = {"code": "ar", "tasks": [], "session": {}}
ARCH_ACTS = jl(*[{"ts": f"2026-10-17T05:{m:02d}Z", "kind": "act", "who": "architect",
                  "what": f"architect act {m}" + (" long" * 40 if m == 31 else ""),
                  **({"refs": "pa-T01, pb-T02, a reference list that is long"} if m % 9 == 0 else {}),
                  **({"owner_words": "go ahead"} if m == 23 else {})} for m in range(3, 60, 4)])
ARCH_ACTS_PLAIN = jl({"ts": "2026-10-17T05:30Z", "kind": "act", "who": "architect", "what": "only act"})
DASH = json.dumps([
    {"id": "D3", "data": {"status": "open", "title": "Pick  the\ncolour"}},
    {"id": "B1", "data": {"status": "interactive", "summary": "Blocked on the build"}},
    {"id": "D1", "data": {"status": "answered", "title": "Old decision"}},
    {"id": "Q4", "data": {"kind": "decision", "status": "open", "title": "Typed decision " + "x" * 120}},
    {"id": "T9", "data": {"kind": "task", "status": "open", "title": "Not D or B"}},
    {"id": "Dx_1", "data": {"status": "open", "title": "Bad id"}},
    {"id": "B2", "data": {"kind": "blocker", "status": "open"}},
    {"id": 7, "data": {"status": "open"}},
    {"id": "D9", "data": None},
])
MCP = ("0123456789ab 2026-10-17T05:00Z ext-agent note hello there\n"
       "fedcba987654 2026-10-17T05:01Z other ask a question\n"
       "nothexatall0 x y z\nshort line\n"
       + "".join(f"{i:012x} t s k\n" for i in range(1, 13)))

BASE = {
    "datg.sh": DATG, "dash.sh": ONE.format(n="dash"), "mcp.sh": ONE.format(n="mcp"), "bin/tmux": TMUX,
    "tmux/sessions": "tm-b\ntm-a\nother\ntm-c\ntm-d\ntm-architect\ntm-architect-poll\ntm-e\ntm-bad name\n",
    "tmux/panes/tm-a": "<W>/pa/sub\n", "tmux/panes/tm-c": "<W>/pa\n", "tmux/panes/tm-b": "<W>/pb\n",
    "tmux/panes/tm-d": "<W>/nowhere\n", "tmux/panes/tm-e": "<W>/pe\n",
    "pa/.trusty-mpm/datg/state.json": json.dumps(PA_STATE, indent=1) + "\n",
    "pa/.trusty-mpm/datg/log.jsonl": PA_LOG, "pa/.trusty-mpm/datg/acts.out": PA_ACTS,
    "pa/sub/readme.txt": "sub\n",
    "pb/.trusty-mpm/datg/tm-b/state.json": json.dumps(PB_STATE) + "\n",
    "pb/.trusty-mpm/datg/tm-b/fresh.out": "stale: written 2026-10-16T03:13Z\n", "pb/.trusty-mpm/datg/tm-b/fresh.code": "1\n",
    "pe/.trusty-mpm/datg/state.json": "{not json\n",
    "local/il/.trusty-mpm/datg/state.json": json.dumps(ARCH_STATE) + "\n",
    "local/il/.trusty-mpm/datg/acts.out": ARCH_ACTS,
    "dash.out": DASH, "mcp.out": MCP,
}
EMPTY = {"datg.sh": DATG, "dash.sh": ONE.format(n="dash"), "mcp.sh": ONE.format(n="mcp"), "bin/tmux": TMUX,
         "dash.out": "[]\n"}

TX = "tx/<WM>/"
TURNS = jl(
    {"type": "user", "timestamp": "2026-10-17T04:40:00.250Z", "uuid": "u1", "message": {"role": "user", "content": "Please build the widget and report back"}},
    {"type": "user", "timestamp": "2026-10-17T05:12:30.125Z", "uuid": "u2", "message": {"role": "user", "content": "Ship the gadget once the widget lands, thanks"}},
    {"type": "user", "timestamp": "2026-10-17T05:20:00.000Z", "uuid": "u3", "message": {"role": "user", "content": "<system-reminder>hook</system-reminder>"}},
    {"type": "user", "timestamp": "2026-10-17T05:30:00.000Z", "uuid": "u4", "message": {"role": "user", "content": "Resume from the Architect IL now"}},
    {"type": "user", "timestamp": "2026-10-17T05:40:00.000Z", "uuid": "u5", "message": {"role": "user", "content": "  Update ?? "}},
    {"type": "user", "timestamp": "2026-10-17T05:41:00.000Z", "uuid": "u6", "message": {"role": "user", "content": [{"type": "tool_result", "content": "x"}]}},
)

SINCE = ["--since", "2026-10-17T05:00Z"]
CASES = [
    ("fleet", {}, [SINCE, SINCE + ["--json"], ["--since", "1h", "--max-lines", "12"], ["--since", "1792213200"],
                   ["--since", "2026-10-17 05:00:00+00:00", "--max-lines=0"], ["--since=30m", "--json"]]),
    ("auto-transcript", {TX + "s1.jsonl": TURNS}, [[], ["--json"]]),
    ("auto-owner-act", {}, [[]]),
    ("auto-default", {"local/il/.trusty-mpm/datg/acts.out": ARCH_ACTS_PLAIN}, [[]]),
    ("empty", None, [[], ["--json"], ["--since", "2h"]]),
    ("bad-since", {}, [["--since", "yesterday"], ["--since", " 12345678 "], ["--since", "2026-13-01"]]),
    ("dash-not-json", {"dash.out": "oops\n"}, [SINCE]),
    ("dash-null", {"dash.out": "null\n"}, [SINCE]),
    ("mcp-fails", {"mcp.out": "", "mcp.code": "3\n"}, [SINCE]),
    ("architect-bad-shape", {"local/il/.trusty-mpm/datg/state.json": json.dumps({"tasks": {}}) + "\n"}, [SINCE, SINCE + ["--json"]]),
    ("architect-flat-il", {"local/il/state.json": json.dumps(ARCH_STATE) + "\n",
                           "local/il/acts.out": ARCH_ACTS_PLAIN,
                           "local/il/fresh.out": "stale\n", "local/il/fresh.code": "1\n"}, [SINCE]),
]

CLI = [["-h"], ["--bogus"], ["--since"], ["--max-lines", "x"], ["extra"]]


def padded(base):
    w = os.path.join(base, "w" * (W_LEN - len(base) - 1))
    os.makedirs(w)
    return w


def mangle(w):
    return w.replace("/", "-").replace(".", "-")


def walk(root):
    out = {}
    for d, dirs, files in os.walk(root):
        if d == root and "scripts" in dirs:
            dirs.remove("scripts")
        for f in files:
            p = os.path.join(d, f)
            with open(p, encoding="utf-8") as fh:
                out[os.path.relpath(p, root)] = fh.read()
    return out


def run(base, w, argv):
    env = {"PATH": f"{w}/bin:/usr/bin:/bin", "HOME": f"{w}/home", "INSTRUCTIONS_TRANSCRIPTS": f"{w}/tx"}
    p = subprocess.run([sys.executable, "-I", "-B", os.path.join(base, "driver.py"), os.path.join(w, "scripts"),
                        repr(NOW), os.path.join(base, "py.sh"), *argv], capture_output=True, text=True, env=env, cwd=w)
    scrub = lambda s: s.replace(mangle(w), "<WM>").replace(w, "<W>")  # noqa: E731
    return {"args": argv, "stdout": scrub(p.stdout), "stderr": scrub(p.stderr), "code": p.returncode}


def main():
    cases = []
    for name, extra, runs in CASES:
        base = os.path.realpath(tempfile.mkdtemp())
        w = padded(base)
        files = dict(EMPTY) if extra is None else dict(BASE, **extra)
        for rel, text in files.items():
            p = os.path.join(w, rel.replace("<WM>", mangle(w)))
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w", encoding="utf-8") as f:
                f.write(text.replace("<W>", w))
        os.chmod(os.path.join(w, "bin/tmux"), 0o755)
        shutil.copytree(SRC, os.path.join(w, "scripts"))
        with open(os.path.join(base, "driver.py"), "w") as f:
            f.write(DRIVER)
        with open(os.path.join(base, "py.sh"), "w") as f:
            f.write(DISPATCH.replace("<W>", w))
        os.chmod(os.path.join(base, "py.sh"), 0o755)
        start = {k.replace(mangle(w), "<WM>"): v.replace(w, "<W>") for k, v in walk(w).items()}
        out = [run(base, w, a) for a in runs]
        after = {k.replace(mangle(w), "<WM>"): v.replace(w, "<W>") for k, v in walk(w).items()}
        assert after == start, f"{name}: hydrate wrote a file"
        cases.append({"name": name, "files": start, "runs": out})
        shutil.rmtree(base)
    base = os.path.realpath(tempfile.mkdtemp())
    w = padded(base)
    shutil.copytree(SRC, os.path.join(w, "scripts"))
    with open(os.path.join(base, "driver.py"), "w") as f:
        f.write(DRIVER)
    cli = [run(base, w, a) for a in CLI]
    shutil.rmtree(base)
    source = freeze_source.source(CHECKOUT, FREEZE, RAN, SRC)
    json.dump({"source": source, "now": NOW, "w_len": W_LEN, "cases": cases, "cli": cli}, sys.stdout, indent=1,
              ensure_ascii=False)
    sys.stdout.write("\n")


main()
