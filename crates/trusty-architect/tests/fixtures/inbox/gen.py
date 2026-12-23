"""Records the inbox goldens for tests/inbox_parity.rs (#12288).

Usage: python3 gen.py <architect checkout> <freeze sha> [<bundled repo> <bundled sha>] > golden.json
Exports `scripts/` at the freeze commit (`git archive`) and runs that copy:
pm_cursor.py / pm_intake.py in process (clock pinned per step) and
notify-supervisor.sh / install-notify-hook.sh as subprocesses on temp copies.
Message ids are written `@N` (the Nth entry of JsonlSource().messages()).
The golden's `source` records the repo (the checkout's directory name, never
a path), the full freeze sha, and every script that ran with its blob id.
#12320: with a bundled repo and sha, `pm_intake.py` and `pm_cursor.py` come
from that repo's `python/trusty-architect/scripts/` at that sha (the port's
source of truth, see #12320); their `source.scripts`
entries name that repo and sha instead of the freeze.
#13477: a `main` op runs `pm_intake.py ARGV` as a process (its own top-level
usage, which exits 1); no `main` op appends, since that process has no pinned clock.
#13300: with a render repo and sha as well (`... <render repo> <render sha>`),
`scripts/architect_panel.py` comes from that pin, `pm_cursor._line` is the
pin's, the injection block drops its own `[MCP] ` prefix (`_line` carries the
tag) and `_dashboard_sync` renders the session and `[pm]` title as the pin
does. The pm_cursor.py `source` entry names that pin under `render`.
Regenerated for #13300 with: gen.py <architect> 0fbbc81eed <trusty-tools>
9a363295a6 <architect> 3422ecff.
"""
import contextlib, io, json, os, shutil, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO, SHA = sys.argv[1], subprocess.check_output(["git", "-C", sys.argv[1], "rev-parse", sys.argv[2] + "^{commit}"], text=True).strip()
LABEL = os.path.basename(subprocess.check_output(["git", "-C", REPO, "rev-parse", "--show-toplevel"], text=True).strip())
EXPORT = os.path.realpath(tempfile.mkdtemp())
subprocess.run(f"git -C '{REPO}' archive {SHA} scripts | tar -x -C '{EXPORT}'", shell=True, check=True)
SCRIPTS = os.path.join(EXPORT, "scripts")
OVERLAY = {}  # "scripts/<name>" -> (repo label, sha, blob) for each script taken from the bundled copy
if len(sys.argv) > 4:
    B_REPO = sys.argv[3]
    B_SHA = subprocess.check_output(["git", "-C", B_REPO, "rev-parse", sys.argv[4] + "^{commit}"], text=True).strip()
    # The origin's repo name, not the checkout directory (a worktree's directory is a task name).
    B_URL = subprocess.check_output(["git", "-C", B_REPO, "remote", "get-url", "origin"], text=True).strip()
    B_LABEL = os.path.basename(B_URL.rstrip("/")).removesuffix(".git")
    for name in ("pm_intake.py", "pm_cursor.py"):
        rel = "python/trusty-architect/scripts/" + name
        with open(os.path.join(SCRIPTS, name), "wb") as f:
            f.write(subprocess.check_output(["git", "-C", B_REPO, "show", f"{B_SHA}:{rel}"]))
        blob = subprocess.check_output(["git", "-C", B_REPO, "rev-parse", f"{B_SHA}:{rel}"], text=True).strip()
        OVERLAY["scripts/" + name] = (B_LABEL, B_SHA, blob)
RENDER = None  # #13300: the pin the cursor render comes from, when given
if len(sys.argv) > 6:
    import ast
    R_REPO = sys.argv[5]
    R_SHA = subprocess.check_output(["git", "-C", R_REPO, "rev-parse", sys.argv[6] + "^{commit}"], text=True).strip()
    R_LABEL = os.path.basename(subprocess.check_output(["git", "-C", R_REPO, "rev-parse", "--show-toplevel"], text=True).strip())

    def r_show(rel):
        return subprocess.check_output(["git", "-C", R_REPO, "show", f"{R_SHA}:{rel}"], text=True)

    def r_blob(rel):
        return subprocess.check_output(["git", "-C", R_REPO, "rev-parse", f"{R_SHA}:{rel}"], text=True).strip()

    def fn_src(src, name):
        node = next(n for n in ast.parse(src).body if isinstance(n, ast.FunctionDef) and n.name == name)
        return ast.get_source_segment(src, node)

    with open(os.path.join(SCRIPTS, "architect_panel.py"), "w", encoding="utf-8") as f:
        f.write(r_show("scripts/architect_panel.py"))
    OVERLAY["scripts/architect_panel.py"] = (R_LABEL, R_SHA, r_blob("scripts/architect_panel.py"))
    cur_path = os.path.join(SCRIPTS, "pm_cursor.py")
    cur = open(cur_path, encoding="utf-8").read()
    # The pin's `_line`, the `[MCP]` tag `_line` now carries, and the pin's summary session and title renders.
    for old, new in [
        (fn_src(cur, "_line"), fn_src(r_show("scripts/pm_cursor.py"), "_line")),
        ("import pm_intake  # noqa: E402\n", "import pm_intake  # noqa: E402\nimport architect_panel as apn  # noqa: E402\n"),
        ('["[MCP] " + _line(m) for m in shown_mcp]', "[_line(m) for m in shown_mcp]"),
        ('"session": str(o.get("session") or os.environ.get("ARCHITECT_SESSION") or "tm-architect")',
         '"session": apn.render_session(o.get("session") or os.environ.get("ARCHITECT_SESSION") or "tm-architect")'),
        ("\"title\": f\"{summary['count']} PM messages unacked 30+ min: oldest {o['id']} {o.get('session')}\"",
         "\"title\": f\"[pm] {summary['count']} PM messages unacked 30+ min: oldest {o['id']} {apn.render_session(o.get('session'))}\""),
    ]:
        assert cur.count(old) == 1, f"render overlay anchor not found once: {old[:60]!r}"
        cur = cur.replace(old, new)
    with open(cur_path, "w", encoding="utf-8") as f:
        f.write(cur)
    RENDER = {"repo": R_LABEL, "sha": R_SHA, "blob": r_blob("scripts/pm_cursor.py")}
sys.path.insert(0, SCRIPTS)
TMP = os.path.realpath(tempfile.mkdtemp())
INBOX = os.path.join(TMP, "inbox")
os.environ["ARCHITECT_INBOX_DIR"] = INBOX
import pm_intake  # noqa: E402
import pm_cursor  # noqa: E402

NOW = 1796040000.0  # 2026-11-30T12:00:00Z
CLOCK = [NOW]
time.time = lambda: CLOCK[0]


def ids():
    return [m for m, _ in pm_cursor.JsonlSource().messages()]


def expand(a):
    if a == "@last":
        return ids()[-1]
    return ids()[int(a[1:])] if a.startswith("@") and a[1:].isdigit() else a


def name_ids(s):
    for n, i in enumerate(ids()):
        s = s.replace(i, f"@{n}")
    return s.replace(TMP, "ROOT")


def snap():
    out = {}
    for f in ("pm-acks.jsonl", "pm-escalation.json", "pm-wake-alert.json", "pm-messages.jsonl"):
        p = os.path.join(INBOX, f)
        out[f] = name_ids(open(p).read()) if os.path.exists(p) and f != "pm-messages.jsonl" else (None if not os.path.exists(p) else len(open(p).read().splitlines()))
    return out


def cli(argv):
    out, err = io.StringIO(), io.StringIO()
    code = 0
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        try:
            if argv[0] == "pm-notify":
                pm_intake.notify(argv[1:])
            elif argv[0] == "receipt":  # #12320: pm_intake.py's __main__ branch for `receipt <id>`
                rc, line = pm_intake.receipt(argv[1])
                print(line, file=sys.stderr if rc == 2 else sys.stdout)
                sys.exit(rc)
            else:
                pm_intake.cursor_cli(argv[0], argv[1:])
        except SystemExit as e:
            code = e.code if isinstance(e.code, int) else 1
            if not isinstance(e.code, int) and e.code is not None:
                err.write(str(e.code) + "\n")
    return {"stdout": name_ids(out.getvalue()), "stderr": name_ids(err.getvalue()), "code": code}


def main_cli(argv):
    """#13477: `python3 pm_intake.py ARGV` as a process, for its own top-level usage (`sys.exit(str)`, exit 1)."""
    p = subprocess.run([sys.executable, os.path.join(SCRIPTS, "pm_intake.py"), *argv], capture_output=True,
                       text=True, env=dict(os.environ, ARCHITECT_INBOX_DIR=INBOX), timeout=30)
    return {"stdout": name_ids(p.stdout), "stderr": name_ids(p.stderr), "code": p.returncode}


def iso(t):
    return pm_intake.iso(t)


OPS = [
    {"op": "cli", "argv": ["unread"], "now": NOW},
    {"op": "cli", "argv": ["unread", "--wake-only"], "now": NOW},
    {"op": "cli", "argv": ["ack", "@1", "--outcome", "seen"], "now": NOW},
    {"op": "cli", "argv": ["ack", "@2", "--outcome", "x"], "now": NOW},
    {"op": "cli", "argv": ["ack", "0000deadbeef", "@1", "zz", "--outcome", "x"], "now": NOW},
    {"op": "cli", "argv": ["ack", "@3", "@3", "@1", "--outcome", "dup é"], "now": NOW + 1},
    {"op": "cli", "argv": ["ack-through", "@4", "--outcome", "sweep"], "now": NOW + 2},
    {"op": "inject", "now": NOW, "sync": []},
    {"op": "add_message", "line": {"ts": iso(NOW + 60), "session": "tm-new-01", "kind": "blocker", "text": "fresh blocker"}},
    {"op": "inject", "now": NOW + 60 + 1800, "sync": ["A42"]},
    {"op": "inject", "now": NOW + 60 + 1900, "sync": []},
    {"op": "inject", "now": NOW + 60 + 3600, "sync": []},
    {"op": "record_wake", "result": "failed: pane gone", "now": NOW + 3700},
    {"op": "record_wake", "result": "failed again", "now": NOW + 3760},
    {"op": "record_wake", "result": "skipped: busy", "now": NOW + 3770},
    {"op": "inject", "now": NOW + 3780, "sync": []},
    {"op": "cli", "argv": ["push-due"], "now": NOW + 3790},
    {"op": "cli", "argv": ["push-due", "--mark"], "now": NOW + 3800},
    {"op": "cli", "argv": ["push-due"], "now": NOW + 3810},
    {"op": "add_message", "line": {"ts": iso(NOW + 3700), "session": "tm-new-02", "kind": "decision", "pr": 3, "text": "second"}},
    {"op": "inject", "now": NOW + 3700 + 1800, "sync": [None]},
    {"op": "inject", "now": NOW + 3700 + 1860, "sync": []},
    {"op": "inject", "now": NOW + 3700 + 2200, "sync": ["A42"]},
    {"op": "cli", "argv": ["ack", "@9", "@10", "--outcome", "handled"], "now": NOW + 6000},
    {"op": "inject", "now": NOW + 6010, "sync": ["A42"]},
    {"op": "record_wake", "result": "sent ok", "now": NOW + 6020},
    {"op": "add_reply", "id": "@2"},
    {"op": "cli", "argv": ["ack", "@2", "--outcome", "replied"], "now": NOW + 6030},
    {"op": "cli", "argv": ["ack", "@5", "--outcome", "nr", "--no-reply-needed"], "now": NOW + 6040},
    {"op": "cli", "argv": ["ack-through", "@6", "--outcome", "rest"], "now": NOW + 6050},
    {"op": "cli", "argv": ["unread"], "now": NOW + 6060},
    {"op": "inject", "now": NOW + 6070, "sync": []},
    {"op": "cli", "argv": ["ack", "--outcome", "x"], "now": NOW},
    {"op": "cli", "argv": ["ack", "@0"], "now": NOW},
    {"op": "cli", "argv": ["ack"], "now": NOW},
    {"op": "cli", "argv": ["ack-through", "--outcome", "x"], "now": NOW},
    {"op": "cli", "argv": ["ack-through", "@0", "@1", "--outcome", "x"], "now": NOW},
    {"op": "cli", "argv": ["unread", "--bogus"], "now": NOW},
    {"op": "cli", "argv": ["unread", "-h"], "now": NOW},
    {"op": "cli", "argv": ["ack", "-h"], "now": NOW},
    {"op": "cli", "argv": ["push-due", "extra"], "now": NOW},
    {"op": "cli", "argv": ["pm-notify", "--kind", "decision", "--session", "tm-x-01", "approve", "this?"], "now": NOW + 7000},
    {"op": "cli", "argv": ["pm-notify", "--kind", "head", "--session", "tm-x-01", "--pr", " 7 ", "--head", "abc1234", "--urgent", "ready"], "now": NOW + 7001},
    {"op": "cli", "argv": ["pm-notify", "--urgent", "prod", "--kind", "fyi", "--session", "s", "café", " x"], "now": NOW + 7002},
    {"op": "cli", "argv": ["pm-notify", "--kind=ack", "--ses", "s", "--urgent=", "--", "-5", "--x"], "now": NOW + 7003},
    {"op": "cli", "argv": ["pm-notify", "--kind", "ack", "--session", "s", "--urgent"], "now": NOW},
    {"op": "cli", "argv": ["pm-notify", "--session", "s", "t"], "now": NOW},
    {"op": "cli", "argv": ["pm-notify", "t"], "now": NOW},
    {"op": "cli", "argv": ["pm-notify", "--kind", "ack", "--session", "s", "--pr", "x", "t"], "now": NOW},
    {"op": "cli", "argv": ["pm-notify", "--kind", "ack", "--session", "s", "--bogus", "t"], "now": NOW},
    {"op": "cli", "argv": ["pm-notify", "--kind", "ack", "--session"], "now": NOW},
    {"op": "cli", "argv": ["pm-notify", "a", "--kind", "ack", "--session", "s", "b"], "now": NOW},
    {"op": "cli", "argv": ["pm-notify", "-h"], "now": NOW},
    {"op": "cli", "argv": ["unread", "--wake-only"], "now": NOW + 8000},
    # #12320: receipt (2 unknown, 0 acked, 3 unacked) and the exit-2 append failure.
    {"op": "cli", "argv": ["receipt", "0000deadbeef"], "now": NOW + 8100},
    {"op": "cli", "argv": ["receipt", "@1"], "now": NOW + 8100},
    {"op": "cli", "argv": ["pm-notify", "--kind", "decision", "--session", "tm-x-02", "pick one?"], "now": NOW + 8200},
    {"op": "cli", "argv": ["receipt", "@last"], "now": NOW + 8210},
    {"op": "cli", "argv": ["ack", "@last", "--outcome", "picked"], "now": NOW + 8220},
    {"op": "cli", "argv": ["receipt", "@last"], "now": NOW + 8230},
    {"op": "cli", "argv": ["pm-notify", "--kind", "blocker", "--session", "tm-x-02", "stuck"], "now": NOW + 8300, "inbox": "blocked"},
    # #13477: pm_intake.py's own command line, which the exec shim hands to the binary unchanged.
    {"op": "main", "argv": [], "now": NOW + 8400},
    {"op": "main", "argv": ["bogus"], "now": NOW + 8400},
    {"op": "main", "argv": ["-h"], "now": NOW + 8400},
    {"op": "main", "argv": ["receipt"], "now": NOW + 8400},
    {"op": "main", "argv": ["receipt", "@1", "@2"], "now": NOW + 8400},
    {"op": "main", "argv": ["notify"], "now": NOW + 8400},
    {"op": "main", "argv": ["receipt", "@last"], "now": NOW + 8400},
]


def run_ops():
    shutil.rmtree(INBOX, ignore_errors=True)
    os.makedirs(INBOX)
    for f in ("pm-messages.jsonl", "pm-acks.jsonl"):
        shutil.copy(os.path.join(HERE, f), os.path.join(INBOX, f))
    rows = []
    for op in OPS:
        row = {"op": op}
        CLOCK[0] = op.get("now", CLOCK[0])
        if op["op"] == "cli" and op.get("inbox") == "blocked":
            # #12320: the inbox's parent is a regular file, so creating the inbox fails.
            open(os.path.join(TMP, "blocked"), "w").close()
            os.environ["ARCHITECT_INBOX_DIR"] = os.path.join(TMP, "blocked", "inbox")
            try:
                row["got"] = cli([expand(a) for a in op["argv"]])
            finally:
                os.environ["ARCHITECT_INBOX_DIR"] = INBOX
        elif op["op"] == "cli":
            row["got"] = cli([expand(a) for a in op["argv"]])
        elif op["op"] == "main":
            row["got"] = main_cli([expand(a) for a in op["argv"]])
        elif op["op"] == "inject":
            calls, script = [], list(op["sync"])

            def fake(sid, summary):
                calls.append([sid, summary["count"], summary["oldest"]["id"] if summary["oldest"] else None])
                return script.pop(0) if script else None
            block = pm_cursor.inject_block(now=op["now"], sync_fn=fake)
            row["got"] = {"block": None if block is None else name_ids(block), "calls": json.loads(name_ids(json.dumps(calls)))}
        elif op["op"] == "record_wake":
            pm_cursor.record_wake_result(op["result"], now=op["now"])
        elif op["op"] == "add_message":
            op["raw"] = json.dumps(op["line"])
            with open(os.path.join(INBOX, "pm-messages.jsonl"), "a") as f:
                f.write(op["raw"] + "\n")
        elif op["op"] == "add_reply":
            with open(os.path.join(INBOX, "mcp-replies.jsonl"), "a") as f:
                f.write(json.dumps({"id": expand(op["id"]), "text": "r"}) + "\n")
        row["files"] = snap()
        rows.append(row)
    return rows


def summary_docs():
    out = []
    msgs = {m["id"]: m for m in pm_cursor.unread(wake_only=False)}
    pick = next(m for m in msgs.values() if m.get("session") == "tm-new-02") if any(m.get("session") == "tm-new-02" for m in msgs.values()) else None
    first = pm_cursor.unread()[0]
    import dashboard_ids
    real_iso = pm_intake.iso
    pm_intake.iso = lambda ts=None: "2026-11-30T12:34:56Z"
    for sid, count, oldest, free, reply in [(None, 1, first, 20, (0, '{"id": "A07"}')), (None, 1, first, 3, (0, "{}")),
                                            ("A42", 2, first, 20, (0, "")), ("A42", 0, None, 20, (0, "")), (None, 0, None, 20, (0, "")),
                                            ("A42", 1, first, 20, (1, "")), (None, 2, dict(first, session=None), 20, (0, "nope"))]:
        calls = []

        class R:
            returncode, stdout = reply

        def fake_db(*args):
            calls.append(list(args))
            return R
        pm_cursor._run_db = fake_db
        dashboard_ids.free_count = lambda prefix, root=None, n=free: n
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            got = pm_cursor._dashboard_sync(sid, {"count": count, "oldest": oldest})
        out.append({"sid": sid, "count": count, "oldest": None if oldest is None else name_ids(oldest["id"]), "oldest_session_none": bool(oldest) and oldest.get("session") is None,
                    "free": free, "reply": list(reply), "got": got, "calls": calls, "stderr": err.getvalue()})
    pm_intake.iso = real_iso
    return out


def hook_runs():
    fake = os.path.join(TMP, "fakebin")
    os.makedirs(fake, exist_ok=True)
    with open(os.path.join(fake, "tmux"), "w") as f:
        f.write('#!/bin/sh\ncase "$*" in *-t*) echo fleet-sess;; *pane_id*) echo %9;; *) echo client-sess;; esac\n')
    os.chmod(os.path.join(fake, "tmux"), 0o755)
    cases = [
        ("basic", {}, '{"session_id":"s1","cwd":"/work/proj-a","notification_type":"idle_prompt","message":"Claude is waiting"}'),
        ("project-dir", {"CLAUDE_PROJECT_DIR": "/x/my-app/"}, '{"cwd":"/x/my-app/services","message":"m"}'),
        ("pane", {"TMUX_PANE": "%3", "TMUX": "/tmp/t,1,0"}, '{"session_id":"s2","cwd":"/w/p","message":"perm?"}'),
        ("client", {"TMUX": "/tmp/t,1,0"}, '{"message":"m2"}'),
        ("pane-no-tmux", {"TMUX_PANE": "%3", "NO_TMUX": "1"}, '{"message":"m3","cwd":"/w/q"}'),
        ("cwd-empty", {}, '{"cwd":"","message":"m"}'), ("cwd-missing", {}, '{"message":"m"}'), ("cwd-slash", {}, '{"cwd":"/a/b/","message":"m"}'),
        ("cwd-number", {}, '{"cwd":5,"message":"m"}'), ("cwd-number-project", {"CLAUDE_PROJECT_DIR": "/p/named"}, '{"cwd":5,"message":"m"}'),
        ("message-number", {}, '{"message":5}'), ("message-false", {}, '{"message":false,"session_id":false,"notification_type":null}'),
        ("null", {}, "null"), ("array", {}, "[1]"), ("two", {}, '{"message":"a"}\n{"message":"b"}'), ("then-error", {}, '{"message":"a"} ['),
        ("empty", {}, ""), ("blank", {}, "   \n\n"), ("garbage", {}, "not json"), ("trailing-newlines", {}, '{"message":"t"}\n\n\n'),
        ("escapes", {}, '{"message":"tab\\there \\u0001 \\u007f caf\\u00e9 \\"q\\" \\\\ /"}'),
        ("nested", {}, '{"session_id":{"z":1,"a":[1,2,{"k":null}]},"message":"n","cwd":"/r/x"}'), ("float", {}, '{"session_id":1.5,"message":"f"}'),
        ("dup-keys", {}, '{"message":"one","message":"two","cwd":"/d/e"}'), ("nul", {}, '{"message":"a\x00b"}'),
        ("project-root", {"CLAUDE_PROJECT_DIR": "/"}, '{"message":"r"}'),
    ]
    out = []
    for name, env, payload in cases:
        inbox = os.path.join(TMP, "hook-" + name)
        e = {"PATH": ("" if env.get("NO_TMUX") else fake + ":") + "/usr/bin:/bin", "ARCHITECT_INBOX_DIR": inbox}
        e.update({k: v for k, v in env.items() if k != "NO_TMUX"})
        p = subprocess.run(["/bin/bash", os.path.join(SCRIPTS, "notify-supervisor.sh")], input=payload.encode(), env=e, capture_output=True, timeout=20)
        f = os.path.join(inbox, "events.jsonl")
        lines = open(f, encoding="utf-8").read() if os.path.exists(f) else None
        if lines:
            import re
            lines = re.sub(r'"ts":"[0-9TZ:-]+"', '"ts":"TS"', lines)
        out.append({"name": name, "env": env, "payload": payload, "code": p.returncode, "stdout": p.stdout.decode(), "stderr": p.stderr.decode(), "events": lines})
    return out


def install_runs():
    cmd = os.path.join(SCRIPTS, "notify-supervisor.sh")
    root = os.path.join(TMP, "projects")
    shutil.rmtree(root, ignore_errors=True)
    shutil.copytree(os.path.join(HERE, "projects"), root)
    for d in os.listdir(root):   # the fixtures keep `.claude/` as `claude/` (a synced tree drops `.claude/`)
        if os.path.isdir(os.path.join(root, d, "claude")):
            os.rename(os.path.join(root, d, "claude"), os.path.join(root, d, ".claude"))
    for dp, _, fs in os.walk(root):
        for fn in fs:
            p = os.path.join(dp, fn)
            s = open(p).read()
            if "NOTIFY_CMD" in s:
                open(p, "w").write(s.replace("NOTIFY_CMD", cmd))
    out = []
    for args in (["fresh"], ["fresh"], ["empty"], ["mixed"], ["mixed"], ["only-ours", "--remove"], ["only-ours-more", "--remove"],
                 ["no-hooks", "--remove"], ["no-hooks"], ["mixed", "--remove"], ["broken"], ["list"], ["noclaude"], [], [""], ["fresh", "--other"],
                 ["fresh", "--remove"], ["fresh", "--remove"]):
        argv = [os.path.join(root, args[0]) if args and args[0] else (args[0] if args else None)] + args[1:]
        argv = [a for a in argv if a is not None]
        p = subprocess.run(["/bin/bash", os.path.join(SCRIPTS, "install-notify-hook.sh"), *argv], capture_output=True, timeout=20, text=True)
        sett = os.path.join(root, args[0], ".claude", "settings.json") if args and args[0] else None
        body = open(sett).read().replace(cmd, "NOTIFY_CMD") if sett and os.path.exists(sett) else None
        out.append({"args": args, "code": p.returncode, "stdout": p.stdout.replace(root, "ROOT"), "stderr": p.stderr.replace(root, "ROOT").replace(os.path.join(SCRIPTS, ""), "").splitlines()[-1:] if p.returncode else [],
                    "settings": body})
    return out


def source(ran):
    """The provenance block: repo label, freeze sha, and each script run with its blob id at that sha."""
    def blob(rel):
        return subprocess.check_output(["git", "-C", REPO, "rev-parse", f"{SHA}:{rel}"], text=True).strip()
    def entry(rel):
        if rel in OVERLAY:
            label, sha, b = OVERLAY[rel]
            e = {"repo": label, "sha": sha, "blob": b}
            if rel == "scripts/pm_cursor.py" and RENDER:
                e["render"] = RENDER  # #13300: `_line` and the summary renders come from this pin
            return e
        return {"repo": LABEL, "sha": SHA, "blob": blob(rel)}
    return {"repo": LABEL, "sha": SHA, "scripts": {rel: entry(rel) for rel in sorted(ran)}}


rows = run_ops()
doc = {"now": NOW, "ops": rows, "summary": summary_docs(), "hook": hook_runs(), "install": install_runs()}
ran = {"scripts/notify-supervisor.sh", "scripts/install-notify-hook.sh"}
ran |= {"scripts/" + os.path.basename(m.__file__) for m in list(sys.modules.values())
        if getattr(m, "__file__", None) and os.path.realpath(m.__file__).startswith(SCRIPTS + os.sep)}
print(json.dumps({"source": source(ran), **doc}, indent=1, ensure_ascii=False))
shutil.rmtree(TMP)
shutil.rmtree(EXPORT)
