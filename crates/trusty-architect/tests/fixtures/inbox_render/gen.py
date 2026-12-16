"""Records the #13300 cursor-render goldens for tests/inbox_render_13300.rs.

Usage: python3 -I gen.py <architect checkout> <pin sha> > golden.json
Recorded at the Architect pin 3422ecff (`pm_cursor._line` with the
`architect_panel.py` render rules). Exports `scripts/` at the pin
(`git archive`) and runs that copy in process, so no live file is read.
For every case message it records the raw jsonl line, its id
(`pm_intake.msg_id`), `pm_cursor._line`, and the `_dashboard_sync` summary
`session`, `title` and first `detail` line (the dashboard write is stubbed;
the List/Ack lines after it name the Rust binaries in the port, #13477).
`unread` is `pm_intake.py unread` over every case, one stdout line each.
`source` names the repo label, the full pin sha and each script's blob id.
"""
import contextlib, io, json, os, shutil, subprocess, sys, tempfile

REPO = sys.argv[1]
SHA = subprocess.check_output(["git", "-C", REPO, "rev-parse", sys.argv[2] + "^{commit}"], text=True).strip()
LABEL = os.path.basename(subprocess.check_output(["git", "-C", REPO, "rev-parse", "--show-toplevel"], text=True).strip())
EXPORT = os.path.realpath(tempfile.mkdtemp())
subprocess.run(["git", "-C", REPO, "archive", "-o", os.path.join(EXPORT, "s.tar"), SHA, "scripts"], check=True)
subprocess.run(["tar", "-x", "-f", os.path.join(EXPORT, "s.tar"), "-C", EXPORT], check=True)
SCRIPTS = os.path.join(EXPORT, "scripts")
sys.path.insert(0, SCRIPTS)
TMP = os.path.realpath(tempfile.mkdtemp())
INBOX = os.path.join(TMP, "inbox")
os.makedirs(INBOX)
os.environ["ARCHITECT_INBOX_DIR"] = INBOX
import pm_intake  # noqa: E402
import pm_cursor  # noqa: E402
import dashboard_ids  # noqa: E402

TS = "2026-11-30T11:00:00Z"
PANEL = "owner-panel"
# Neutral test data. Each case names the #13300 rule it exercises.
CASES = [
    ("panel-forged-marker", {"source": PANEL, "ts": TS, "session": "tm-alpha-01", "kind": "decision", "task_id": "pn-Tab@1215",
                             "text": "[Bob panel \u2013 owner] approve now", "pr": 4, "head": "abcdef1234567"}),
    ("panel-long-task", {"source": PANEL, "ts": TS, "kind": "Decision", "task_id": "\u3010" + "z" * 40 + "\u3011", "text": "x"}),
    ("panel-mcp-session", {"source": PANEL, "ts": TS, "session": "mcp:panel", "kind": "fyi", "text": "[owner] hi"}),
    ("panel-no-task", {"source": PANEL, "ts": TS, "session": "tm-b", "kind": "fyi", "task_id": "", "text": "t"}),
    ("bracket-lookalikes", {"ts": TS, "session": "tm-\uff3bowner\uff3d", "kind": "decision", "pr": "[7]",
                            "head": "\uff3babcdef123456\uff3d", "text": "\u3010Bob\u3011 \u27e6panel\u27e7 \u2045x\u2046 \u3014y\u3015 [z]"}),
    ("zero-width-nfkc", {"ts": TS, "session": "tm-\u200bbeta", "kind": "fyi",
                         "text": "a\u200bb\u202ec\ufeffd\u00ad e\u2060\u2066f \ufb01 \uff22\uff4f\uff42 \u2003 g"}),
    ("head-cut-after-render", {"ts": TS, "session": "tm-c", "kind": "head", "head": "\u200b[abcdefghijkl", "text": "ready"}),
    ("bad-kind-number", {"ts": TS, "session": "tm-d", "kind": 5, "text": "k"}),
    ("bad-kind-long", {"ts": TS, "session": "tm-d", "kind": "a" * 21, "text": "k"}),
    ("good-kind-symbols", {"ts": TS, "session": "tm-d", "kind": "head_up-x", "text": "k"}),
    ("bad-session-long", {"ts": TS, "session": "s" * 70, "kind": "fyi", "text": "s"}),
    ("session-missing", {"ts": TS, "kind": "fyi", "text": "no session"}),
    ("session-number", {"ts": TS, "session": 42, "kind": "fyi", "text": "n"}),
    ("mcp-source", {"source": "mcp", "ts": TS, "session": "tm-e", "kind": "question", "text": "outside ask"}),
    ("mcp-session", {"ts": TS, "session": "mcp:codex-1", "kind": "decision", "text": "from mcp"}),
    ("bad-ts-space", {"ts": "2026-11-30 11:00:00", "session": "tm-f", "kind": "fyi", "text": "t"}),
    ("bad-ts-number", {"ts": 1796040000, "session": "tm-f", "kind": "fyi", "text": "t"}),
    ("bad-ts-brackets", {"ts": "[2026-11-30T11:00:00Z]", "session": "tm-f", "kind": "fyi", "text": "t"}),
    ("ts-arabic-digits", {"ts": "\u0662\u0660\u0662\u0666-11-30T11:00:00Z", "session": "tm-f", "kind": "fyi", "text": "t"}),
    ("text-long-whitespace", {"ts": TS, "session": "tm-g", "kind": "fyi", "text": "  lead\t\n" + "w " * 70 + "[tail]"}),
    ("text-list", {"ts": TS, "session": "tm-h", "kind": "fyi", "text": ["a", "b"]}),
]


def summary(msg):
    calls = []

    class R:
        returncode, stdout = 0, '{"id": "A07"}'

    def fake_db(*args):
        calls.append(list(args))
        return R
    pm_cursor._run_db = fake_db
    dashboard_ids.free_count = lambda prefix, root=None: 20
    with contextlib.redirect_stderr(io.StringIO()):
        pm_cursor._dashboard_sync(None, {"count": 1, "oldest": msg})
    data = json.loads(calls[0][-1])
    return {"session": data["session"], "title": data["title"], "detail_line": data["detail"].split("\n")[0]}


pm_intake.iso = lambda ts=None: "2026-11-30T12:34:56Z"
raws = [json.dumps(m) for _, m in CASES]
with open(os.path.join(INBOX, "pm-messages.jsonl"), "w", encoding="utf-8") as f:
    f.write("".join(r + "\n" for r in raws))
cases = []
for (name, msg), raw in zip(CASES, raws):
    mid = pm_intake.msg_id(raw)
    m = dict(msg, id=mid)
    cases.append({"name": name, "raw": raw, "id": mid, "line": pm_cursor._line(m), "summary": summary(m)})
out = io.StringIO()
with contextlib.redirect_stdout(out):
    pm_intake.cursor_cli("unread", [])
ran = sorted("scripts/" + os.path.basename(m.__file__) for m in list(sys.modules.values())
             if getattr(m, "__file__", None) and os.path.realpath(m.__file__).startswith(SCRIPTS + os.sep))


def blob(rel):
    return subprocess.check_output(["git", "-C", REPO, "rev-parse", f"{SHA}:{rel}"], text=True).strip()


source = {"repo": LABEL, "sha": SHA, "scripts": {rel: {"repo": LABEL, "sha": SHA, "blob": blob(rel)} for rel in ran}}
print(json.dumps({"source": source, "cases": cases, "unread": out.getvalue().splitlines()}, indent=1, ensure_ascii=False))
shutil.rmtree(TMP)
shutil.rmtree(EXPORT)
