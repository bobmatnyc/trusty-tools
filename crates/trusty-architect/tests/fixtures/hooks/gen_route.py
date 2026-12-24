"""Records the routed-hook parity goldens for tests/hooks_route_parity.rs (#12599 PR 4, AC4).

Run: env -i HOME=<tmp> TZ=UTC PATH=/usr/bin:/bin /opt/homebrew/bin/python3 -I gen_route.py <architect checkout> <sha> \
     <trusty-tools checkout> <bundled commit> [--live-path <abs>] [--base-datg <dir>] > golden_route.json
(README.md names the values)
#12291: technical_level.py in the export is the bundled copy at <bundled commit> (bundled_source).
AC4: "Every current hook keeps its output, proved by a before-and-after comparison on recorded inputs." Exports
scripts/ at <sha> (freeze_source.py) into a synthetic Architect checkout <W> and, per case, runs every hook entry the
Architect's .claude/settings.json runs for the case's event, each as settings runs it (`/bin/sh <W>/scripts/<x>.sh
...`), on a freshly rebuilt world, with the case's payload on stdin. Two scripts name the live checkout by absolute
path; the export points them at <W> instead (the count is recorded, the path is not). The owner's name the scripts
hard-code is read from the frozen datg.py and replaced in the export by the synthetic OWNER, which local/architect.json
also names; it is never written here. A fake `tmux` on PATH answers the pane's session (absent with no $TMUX_PANE);
a sitecustomize on PYTHONPATH fixes time.time, time.gmtime and datetime.now, records (and does not start) the
detached `model_cases.py run-tick` job model_cases.tick spawns, and records (and does not run) ilio.apply_block, which
the Rust router hands to the same Python. Per case: the world's files, the environment, stdin, and per entry its
stdout and exit code, every file it wrote (#12599 PR 5: `writes`, text or null for a deleted file; `scripts/` is not
compared), the jobs it spawned (`spawned`) and the blocks it applied (`applied`); the datg entry adds its spill file.
Nothing outside the temp dirs is read or written; every id and text is made up (fx- ledger ids from
tests/fixtures/il/base_datg, D/B store ids, zz- users).
"""
import datetime as _dt
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, SHA = sys.argv[1], sys.argv[2]
# #12599 AC4: `--live-path <abs>` names the checkout root the wrappers hard-code, so <checkout> can be a scratch clone.
# It is only the text the export repoints; it is never opened, listed or written.
# `--base-datg <dir>` reads the ledger input from <dir> instead of ../il/base_datg (a frozen copy: that fixture
# changed in #13011 after golden_route.json was recorded).
LIVE_ROOT = os.path.realpath(CHECKOUT)
BASE = os.path.join(os.path.dirname(HERE), "il", "base_datg")
# #12291: argv 3 and 4 are always the bundled source; the `--` options follow them.
USAGE = ("usage: gen_route.py <architect checkout> <sha> <trusty-tools checkout> <bundled commit> "
         "[--live-path <abs>] [--base-datg <dir>]")
TOOLS_ARGS, OPTS = sys.argv[3:5], sys.argv[5:]
assert len(TOOLS_ARGS) == 2 and not any(a.startswith("--") for a in TOOLS_ARGS), USAGE
assert len(OPTS) % 2 == 0, USAGE
for flag, value in zip(OPTS[::2], OPTS[1::2]):
    if flag == "--live-path":
        assert os.path.isabs(value), "--live-path takes an absolute path"
        LIVE_ROOT = value
    elif flag == "--base-datg":
        BASE = value
    else:
        raise SystemExit(f"unknown option {flag}")
NOW = 1795000900.5
NOW_ISO = _dt.datetime.fromtimestamp(NOW, _dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
OWNER = "QQQ"

SRC = freeze_source.extract(CHECKOUT, SHA)
# #12291: technical_level.py comes from the bundled copy at <bundled commit> (argv 3 and 4).
BUNDLED = freeze_source.overlay_bundled(SRC, *TOOLS_ARGS)
with open(os.path.join(SRC, "datg.py"), encoding="utf-8") as f:
    REAL = re.search(r"act on them this turn; (\S+) acks with", f.read()).group(1)
LIVE = LIVE_ROOT.rstrip("/") + "/scripts/"
ROOT = os.path.realpath(tempfile.mkdtemp())
W_LEN = 120   # the 1400-character datg cut lands in text that names <W>; the Rust test rebuilds a path this long
W = os.path.join(ROOT, "w")
W = W + "x" * (W_LEN - len(W))
shutil.copytree(SRC, os.path.join(W, "scripts"))
# #12599 AC4: turn_record.py postdates <sha>; it is taken from the commit that added it (unchanged since). Its imports,
# task_tag.py and pending_hook_dedupe.py, are the same blobs at <sha> and at that commit.
TURN_COMMIT = "3b43ab7f1e0cfbc54e929a37c20f87e5d55f910b"
OVERLAY = {"turn_record.py": TURN_COMMIT}
for fn, commit in OVERLAY.items():
    with open(os.path.join(W, "scripts", fn), "wb") as f:
        f.write(freeze_source._git(CHECKOUT, "show", f"{commit}:scripts/{fn}"))
NAME = re.compile(r"\b" + re.escape(REAL) + r"\b")
REPOINTED = {}
for fn in sorted(os.listdir(os.path.join(W, "scripts"))):
    p = os.path.join(W, "scripts", fn)
    if not os.path.isfile(p):
        continue
    try:
        with open(p, encoding="utf-8") as f:
            text = f.read()
    except UnicodeDecodeError:
        continue
    new = NAME.sub(OWNER, text)
    if LIVE in new:
        REPOINTED[fn] = new.count(LIVE)
        new = new.replace(LIVE, W + "/scripts/")
    if new != text:
        with open(p, "w", encoding="utf-8") as f:
            f.write(new)
for wrapper in ("pending-answers-hook.sh", "dash-footer-stop.sh"):
    assert REPOINTED.get(wrapper) == 1, (wrapper, REPOINTED.get(wrapper))

PROJ = re.sub(r"[/.]", "-", W)   # the transcript folder name of a session whose cwd is <W>
SITE = tempfile.mkdtemp()
SPAWNED = os.path.join(SITE, "spawned.jsonl")
APPLIED = os.path.join(SITE, "applied.jsonl")
with open(os.path.join(SITE, "sitecustomize.py"), "w") as f:
    f.write(f"""import datetime as _dt, importlib.machinery as _im, json as _json, subprocess as _sp, sys, time
NOW = {NOW!r}
_gm = time.gmtime
time.time = lambda: NOW
time.gmtime = lambda s=None: _gm(NOW if s is None else s)
class FixedDT(_dt.datetime):
    @classmethod
    def now(cls, tz=None):
        return cls.fromtimestamp(NOW, tz)
_dt.datetime = FixedDT
_Popen = _sp.Popen
def _record(path, rec):
    with open(path, "a", encoding="utf-8") as f:
        f.write(_json.dumps(rec) + "\\n")
class _Spawn:
    pid = 0
def Popen(args, *a, **kw):   # model_cases._spawn: recorded, never started
    if isinstance(args, list) and len(args) == 3 and str(args[1]).endswith("/model_cases.py") and args[2] == "run-tick":
        _record({SPAWNED!r}, ["python3"] + [str(x) for x in args[1:]])
        return _Spawn()
    return _Popen(args, *a, **kw)
_sp.Popen = Popen
class _IlioHook:   # ilio.apply_block: recorded, never run (the router hands the text to the same Python)
    def find_spec(self, name, path=None, target=None):
        if name != "ilio":
            return None
        spec = _im.PathFinder.find_spec(name, path)
        if spec is None:
            return None
        run = spec.loader.exec_module
        def exec_module(m):
            run(m)
            def apply_block(text, proj=None):
                _record({APPLIED!r}, text)
                return "recorded"
            m.apply_block = apply_block
        spec.loader.exec_module = exec_module
        return spec
sys.meta_path.insert(0, _IlioHook())
""")
sys.path.insert(0, os.path.join(W, "scripts"))
import dashboard_store as ds  # noqa: E402


def fake_tmux(answer):
    d = tempfile.mkdtemp()
    with open(os.path.join(d, "tmux"), "w") as f:
        f.write(f'#!/bin/sh\n[ "$1" = display-message ] || exit 1\necho {answer}\n')
    os.chmod(os.path.join(d, "tmux"), 0o755)
    return d


def ledger(full):
    """base_datg's state.json; unless `full`, cut to one goal and one item (the digest stays under the 1400 cap).
    `full == "due"`: the whole ledger with fx-T02's reminder due before NOW, so an owner `ack` has one to ack."""
    with open(os.path.join(BASE, "state.json"), encoding="utf-8") as f:
        text = f.read()
    if full == "due":
        st = json.loads(NAME.sub(OWNER, text))
        for t in st["tasks"]:
            if t["id"] == "fx-T02":
                t["reminders"][0]["at"] = "2026-11-18T11:00Z"
        return json.dumps(st, ensure_ascii=False)
    if full:   # base_datg names the owner in one ledger note (#12659); the golden carries OWNER
        return NAME.sub(OWNER, text)
    st = json.loads(text)
    st["goals"], st["items"], st["tasks"] = st["goals"][:1], st["items"][:1], []
    st["session"] = {"written_at": "2026-11-18T11:20Z", "written_epoch": 1795000840}
    return json.dumps(st, ensure_ascii=False)


def j(*recs):
    return "".join(json.dumps(r) + "\n" for r in recs)


def u(content):
    return {"type": "user", "message": {"role": "user", "content": content}}


def stamped(*recs):
    """A Stop transcript as Claude Code writes one (#12599 AC4): every record a uuid, every assistant message an id
    and a usage, so turn_record.py records a turn."""
    out = []
    for i, r in enumerate(recs, 1):
        r = json.loads(json.dumps(r))
        r["uuid"] = f"{r['type'][0]}{i}"
        if r["type"] == "assistant":
            r["message"]["id"] = f"msg-{i}"
            r["message"]["usage"] = {"input_tokens": 3, "output_tokens": 20 + i, "cache_read_input_tokens": 100,
                                     "cache_creation_input_tokens": 5}
        out.append(r)
    return j(*out)


def a(text):
    return {"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}}


FOOTER = "Dashboard: [local](http://127.0.0.1:7890/) — 0 decisions, 0 blockers"
SPACE = "spaces/AAAA-test"
REGISTRY = json.dumps({"version": 1, "enabled": True, "users": [{
    "name": "zz-test", "status": "active", "channels": [{"kind": "gchat", "id": SPACE, "label": "ZZ test space"}],
    "sessions": ["tm-dummy-01"], "classes": ["research"], "palaces": ["zz-palace"],
    "limits": {"requests_per_hour": 10, "max_open": 3}}]})
CURRENT = json.dumps({"request_id": "r1", "user": "zz-test", "channel": "gchat", "space": SPACE,
                      "received": "2026-11-18T11:15:00Z", "expires": "2099-01-01T00:00:00Z"})
PENDING = json.dumps({"request_id": "r7", "user": "zz-test", "channel": "gchat", "space": SPACE, "received": "x",
                      "text": "Please check the build status"})
LIVE_USERS = {"local/users/registry.json": REGISTRY, "local/users/current.json": CURRENT}


def world(users=None, transcript=None, full=False):
    """Wipes <W> (scripts/ kept) and writes the case's world; returns its files, <W> written as such."""
    for e in os.listdir(W):
        if e != "scripts":
            p = os.path.join(W, e)
            shutil.rmtree(p) if os.path.isdir(p) else os.remove(p)
    files = {"ARCHITECT.md": "synthetic\n", "local/architect.json": json.dumps({"owner_name": OWNER}),
             "local/il/.trusty-mpm/datg/state.json": ledger(full), "inbox/pm-messages.jsonl": "",
             f"transcripts/{PROJ}/s-1.jsonl": j(u("how is the build today?"))}
    files.update(users or {})
    if transcript is not None:
        files["t.jsonl"] = transcript
    for rel, text in files.items():
        p = os.path.join(W, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w", encoding="utf-8") as f:
            f.write(text)
    os.makedirs(os.path.join(W, ".trusty-mpm"))
    store = ds.Store(os.path.join(W, "local", "owner-queue"), actor="gen", clock=lambda: NOW_ISO)
    store.set("meta", "settings", {"user_state": "away", "user_state_at": "2026-11-18T08:00:00Z",
                                   "user_state_by": "owner", "technical_level": "engineer"})
    store.set("items", "D01", {"kind": "decision", "status": "answered", "title": "Pick a name",
                               "answer": "Use the short name", "answer_note": "", "answered_at": "2026-11-18T11:00:00Z",
                               "answered_by": "owner"})
    out = {}
    for d, subs, names in os.walk(W):
        subs[:] = sorted(x for x in subs if not (d == W and x == "scripts"))
        for n in sorted(names):
            p = os.path.join(d, n)
            with open(p, encoding="utf-8") as f:
                out[os.path.relpath(p, W).replace(PROJ, "<PROJ>")] = f.read().replace(W, "<W>")
    return out


SH = "/bin/sh"
PENDING_HOOK = [SH, "<W>/scripts/pending-answers-hook.sh"]
# The Architect's settings.json entries per event, keyed by the embedded rule id that replaces each.
ENTRIES = {
    "PreToolUse": [("secondary-guard-pre-tool", [SH, "<W>/scripts/secondary-guard.sh", "pre-tool", "--role",
                                                 "architect"], {})],
    "PostToolUse": [("pending-answers-post-tool", PENDING_HOOK, {})],
    "UserPromptSubmit": [("pending-answers-prompt", PENDING_HOOK, {}),
                         ("secondary-guard-prompt", [SH, "<W>/scripts/secondary-guard.sh", "prompt"], {})],
    "SessionStart": [("datg-session-start", [SH, "<W>/scripts/datg-hook.sh", "tm-architect", "<W>/local/il"],
                      {"DATG_HOOK_CAP": "1400"}),
                     ("ilio-start", [SH, "<W>/scripts/ilio-start.sh"], {})],
    "Stop": [("dash-footer-stop", [SH, "<W>/scripts/dash-footer-stop.sh"], {}),
             ("ilio-stop", [SH, "<W>/scripts/ilio-stop.sh"], {}),
             # #12599 AC4: the turn record entry the Architect added on 2026-12-06, as its settings.json runs it.
             ("turn-record-stop", [SH, "-c", "cd <W> || exit 0; python3 scripts/turn_record.py 2>/dev/null; exit 0"],
              {})],
}


def payload(event, **kw):
    return json.dumps(dict({"session_id": "s1", "transcript_path": "<W>/t.jsonl", "cwd": "<W>",
                            "hook_event_name": event}, **kw))


def tool(name, **inp):
    return payload("PreToolUse", tool_name=name, tool_input=inp)


POLL = "[poll 11:20Z] queue quiet"
VALID_BLOCK = "Queue checked.\n```il\ntask: fx-T01\ndone: read the queue; nothing new\npct: 15\nnext: wait for the next poll\n```\n"
CASES = [
    # (name, event, stdin, tmux answer or None for no $TMUX/$TMUX_PANE, users files or "full" for the whole ledger,
    #  transcript)
    ("pre-no-context", "PreToolUse", tool("Bash", command="ls"), "tm-architect", None, None),
    ("pre-live-allow", "PreToolUse", tool("TodoWrite", todos=[]), "tm-architect", LIVE_USERS, None),
    ("pre-live-deny", "PreToolUse", tool("WebFetch", url="https://example.invalid/"), "tm-architect", LIVE_USERS,
     None),
    ("post-tool", "PostToolUse", payload("PostToolUse", tool_name="Bash", tool_input={"command": "ls"}),
     "tm-architect", None, None),
    ("post-tool-subagent", "PostToolUse", payload("PostToolUse", tool_name="Bash", agent_id="a1"), "tm-architect",
     None, None),
    ("prompt-owner", "UserPromptSubmit", payload("UserPromptSubmit", prompt="how is the build today?"),
     "tm-architect", None, None),
    ("prompt-secondary-pending", "UserPromptSubmit", payload("UserPromptSubmit", prompt=POLL), "tm-architect",
     {"local/users/registry.json": REGISTRY, "local/users/pending.json": PENDING}, None),
    ("start-architect", "SessionStart", payload("SessionStart", source="startup"), "tm-architect", None, None),
    # The whole base_datg ledger: the datg context is cut at 1400 characters and spilled.
    ("start-architect-cut", "SessionStart", payload("SessionStart", source="startup"), "tm-architect", "full", None),
    ("start-subagent", "SessionStart", payload("SessionStart", source="startup", agent_id="a1"), "tm-architect", None,
     None),
    ("start-other-session", "SessionStart", payload("SessionStart", source="startup"), "tm-other", None, None),
    ("start-no-tmux", "SessionStart", payload("SessionStart", source="startup"), None, None, None),
    ("stop-owner-no-footer", "Stop", payload("Stop"), "tm-architect", None,
     stamped(u("how is the build today?"), a("It is green."))),
    ("stop-owner-footer", "Stop", payload("Stop"), "tm-architect", None,
     stamped(u("how is the build today?"), a("It is green.\n" + FOOTER))),
    ("stop-poll-no-block", "Stop", payload("Stop"), "tm-architect", None, stamped(u(POLL), a("Nothing to do."))),
    ("stop-hook-active", "Stop", payload("Stop", stop_hook_active=True), "tm-architect", None,
     stamped(u(POLL), a("Nothing to do."))),
    # #12599 PR 5: an owner ack of a due reminder writes remind_done to the ledger.
    ("prompt-owner-ack", "UserPromptSubmit", payload("UserPromptSubmit", prompt="ack fx-T02#1"), "tm-architect",
     "due", None),
    # #12599 PR 5: a poll turn ending in a valid il block: a metrics row and the ledger apply.
    ("stop-poll-valid-block", "Stop", payload("Stop"), "tm-architect", "full",
     stamped(u(POLL), a(VALID_BLOCK))),
    # #12599 PR 5 fail-open arms: the cases above with one write target broken (FAULTS).
    ("stop-fault-ilio-file", "Stop", payload("Stop"), "tm-architect", "full", stamped(u(POLL), a("Nothing to do."))),
    ("stop-fault-rejects-dir", "Stop", payload("Stop"), "tm-architect", "full", stamped(u(POLL), a("Nothing to do."))),
    ("post-fault-no-inbox", "PostToolUse", payload("PostToolUse", tool_name="Bash", tool_input={"command": "ls"}),
     "tm-architect", None, None),
    ("post-fault-store-lock-dir", "PostToolUse",
     payload("PostToolUse", tool_name="Bash", tool_input={"command": "ls"}), "tm-architect", None, None),
    ("post-fault-escalation-tmp-dir", "PostToolUse",
     payload("PostToolUse", tool_name="Bash", tool_input={"command": "ls"}), "tm-architect", None, None),
    ("post-fault-tick-file", "PostToolUse", payload("PostToolUse", tool_name="Bash", tool_input={"command": "ls"}),
     "tm-architect", None, None),
    ("prompt-fault-ledger-lock-dir", "UserPromptSubmit", payload("UserPromptSubmit", prompt="ack fx-T02#1"),
     "tm-architect", "due", None),
]
# Per case, the write targets broken after the world is built: ["file", rel] puts a file `x` where a directory
# goes, ["dir", rel] a directory where a file goes, ["rm", rel] removes it (Rust: `fault` in hooks_support).
FAULTS = {
    "stop-fault-ilio-file": [["file", "local/ilio"]],
    "stop-fault-rejects-dir": [["dir", "local/ilio/stop-rejects.json"]],
    "post-fault-no-inbox": [["rm", "inbox"]],
    "post-fault-store-lock-dir": [["dir", "local/owner-queue/.lock"]],
    "post-fault-escalation-tmp-dir": [["dir", "inbox/pm-escalation.json.tmp"]],
    "post-fault-tick-file": [["file", "local/model-compare"]],
    "prompt-fault-ledger-lock-dir": [["dir", "local/il/.trusty-mpm/datg/.lock"]],
}


def fault(faults):
    for op, rel in faults:
        p = os.path.join(W, rel)
        if os.path.isdir(p):
            shutil.rmtree(p)
        elif os.path.exists(p):
            os.remove(p)
        if op == "file":
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w", encoding="utf-8") as f:
                f.write("x")
        elif op == "dir":
            os.makedirs(p)
SPILL = os.path.join(W, ".trusty-mpm", "datg-session-start.txt")


ENV = {"SECONDARY_GUARD_NOW": NOW_ISO, "INSTRUCTIONS_TRANSCRIPTS": "<W>/transcripts"}
TMUX_ENV = {"TMUX": "/tmp/fx-tmux,1,0", "TMUX_PANE": "%1"}


def run(entry, extra, stdin, tmux):
    path = os.path.dirname(sys.executable) + ":/usr/bin:/bin"   # the python3 the wrappers run is this one
    env = {"HOME": os.path.join(ROOT, "home"), "TZ": "UTC", "PYTHONPATH": SITE}
    env.update({k: v.replace("<W>", W) for k, v in ENV.items()})
    if tmux is not None:
        path = fake_tmux(tmux) + ":" + path
        env.update(TMUX_ENV)
    env["PATH"] = path
    env.update(extra)
    cmd = [c.replace("<W>", W) for c in entry]
    r = subprocess.run(cmd, input=stdin.replace("<W>", W).encode(), capture_output=True, cwd=W, env=env, timeout=60)
    return r


def scrub(text):
    assert REAL not in text, "the real owner name reached an output"
    assert "/Users/" not in text.replace(W, ""), "a home path reached an output"
    return text.replace(W, "<W>")


def tree():
    """{rel: text} of every file under <W> but scripts/ (the export is not the hook's write)."""
    out = {}
    for d, subs, names in os.walk(W):
        subs[:] = sorted(x for x in subs if not (d == W and x == "scripts"))
        for n in sorted(names):
            p = os.path.join(d, n)
            with open(p, encoding="utf-8") as f:
                out[os.path.relpath(p, W).replace(PROJ, "<PROJ>")] = f.read()
    return out


def writes(before, after):
    """Every file the entry added or changed (its text, <W> written as such) or deleted (null)."""
    out = {}
    for rel in sorted(set(before) | set(after)):
        if before.get(rel) != after.get(rel):
            out[rel] = None if rel not in after else scrub(after[rel])
    return out


def recorded(path):
    if not os.path.exists(path):
        return []
    with open(path, encoding="utf-8") as f:
        return [json.loads(line.replace(W, "<W>")) for line in f]


out = []
for name, event, stdin, tmux, users, transcript in CASES:
    entries = []
    files = None
    full = users if users in ("full", "due") else False
    for rule, cmd, extra in ENTRIES[event]:
        files = world(None if full else users, transcript, full)
        fault(FAULTS.get(name, []))
        before = tree()
        for log in (SPAWNED, APPLIED):
            if os.path.exists(log):
                os.remove(log)
        r = run(cmd, extra, stdin, tmux)
        rec = {"id": rule, "stdout": scrub(r.stdout.decode()), "code": r.returncode,
               "writes": writes(before, tree()), "spawned": recorded(SPAWNED), "applied": recorded(APPLIED)}
        if rule == "datg-session-start":
            rec["spill"] = None
            if os.path.isfile(SPILL):
                with open(SPILL, encoding="utf-8") as f:
                    rec["spill"] = scrub(f.read())
        entries.append(rec)
    out.append({"name": name, "event": event, "tmux": tmux, "stdin": stdin, "files": files,
                "faults": FAULTS.get(name, []), "entries": entries})

ran = ["datg-hook.sh", "ilio-start.sh", "ilio-stop.sh", "dash-footer-stop.sh", "pending-answers-hook.sh",
       "secondary-guard.sh", "secondary-guard.py", "datg.py", "ilio-start.py", "ilio-stop.py", "dash-footer-stop.py",
       "pending_hook_dedupe.py", "task_tag.py"]
src = freeze_source.source(CHECKOUT, SHA, ran, os.path.join(W, "scripts"))
# #12599 AC4: the overlaid scripts, by the commit each came from.
src["overlay"] = {fn: {"commit": c, "blob": freeze_source._git(CHECKOUT, "rev-parse", f"{c}:scripts/{fn}").decode().strip()}
                  for fn, c in OVERLAY.items()}
for n in freeze_source.OVERLAID:   # #12291: recorded under bundled_source
    src["scripts"].pop(n, None)
json.dump({"source": src, "bundled_source": BUNDLED, "now": NOW, "w_len": W_LEN, "now_iso": NOW_ISO, "owner": OWNER, "repointed": REPOINTED,
           "env": ENV, "tmux_env": TMUX_ENV,
           "cases": out}, sys.stdout, indent=1, ensure_ascii=False)
sys.stdout.write("\n")
