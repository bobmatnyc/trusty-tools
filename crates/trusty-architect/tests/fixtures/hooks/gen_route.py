"""Records the routed-hook parity goldens for tests/hooks_route_parity.rs (#12599 PR 4, AC4).

Run: env -i HOME=<tmp> TZ=UTC PATH=/usr/bin:/bin /opt/homebrew/bin/python3 -I gen_route.py <architect checkout> <sha> > golden_route.json
AC4: "Every current hook keeps its output, proved by a before-and-after comparison on recorded inputs." Exports
scripts/ at <sha> (freeze_source.py) into a synthetic Architect checkout <W> and, per case, runs every hook entry the
Architect's .claude/settings.json runs for the case's event, each as settings runs it (`/bin/sh <W>/scripts/<x>.sh
...`), on a freshly rebuilt world, with the case's payload on stdin. Two scripts name the live checkout by absolute
path; the export points them at <W> instead (the count is recorded, the path is not). The owner's name the scripts
hard-code is read from the frozen datg.py and replaced in the export by the synthetic OWNER, which local/architect.json
also names; it is never written here. A fake `tmux` on PATH answers the pane's session (absent with no $TMUX_PANE);
a sitecustomize on PYTHONPATH fixes time.time, time.gmtime and datetime.now, and stubs model_cases (its tick spawns a
detached job; the Rust port leaves it in Python). Per case: the world's files, the environment, stdin, and per entry
its stdout and exit code; the datg entry adds its spill file. Nothing outside the temp dirs is read or written; every
id and text is made up (fx- ledger ids from tests/fixtures/il/base_datg, D/B store ids, zz- users).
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
NOW = 1795000900.5
NOW_ISO = _dt.datetime.fromtimestamp(NOW, _dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
OWNER = "QQQ"
BASE = os.path.join(os.path.dirname(HERE), "il", "base_datg")

SRC = freeze_source.extract(CHECKOUT, SHA)
with open(os.path.join(SRC, "datg.py"), encoding="utf-8") as f:
    REAL = re.search(r"act on them this turn; (\S+) acks with", f.read()).group(1)
LIVE = os.path.realpath(CHECKOUT) + "/scripts/"
ROOT = os.path.realpath(tempfile.mkdtemp())
W_LEN = 120   # the 1400-character datg cut lands in text that names <W>; the Rust test rebuilds a path this long
W = os.path.join(ROOT, "w")
W = W + "x" * (W_LEN - len(W))
shutil.copytree(SRC, os.path.join(W, "scripts"))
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
with open(os.path.join(SITE, "sitecustomize.py"), "w") as f:
    f.write(f"""import datetime as _dt, sys, time, types
NOW = {NOW!r}
_gm = time.gmtime
time.time = lambda: NOW
time.gmtime = lambda s=None: _gm(NOW if s is None else s)
class FixedDT(_dt.datetime):
    @classmethod
    def now(cls, tz=None):
        return cls.fromtimestamp(NOW, tz)
_dt.datetime = FixedDT
sys.modules["model_cases"] = types.SimpleNamespace(tick=lambda now=None: None)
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
    """base_datg's state.json; unless `full`, cut to one goal and one item (the digest stays under the 1400 cap)."""
    with open(os.path.join(BASE, "state.json"), encoding="utf-8") as f:
        text = f.read()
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
             ("ilio-stop", [SH, "<W>/scripts/ilio-stop.sh"], {})],
}


def payload(event, **kw):
    return json.dumps(dict({"session_id": "s1", "transcript_path": "<W>/t.jsonl", "cwd": "<W>",
                            "hook_event_name": event}, **kw))


def tool(name, **inp):
    return payload("PreToolUse", tool_name=name, tool_input=inp)


POLL = "[poll 11:20Z] queue quiet"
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
     j(u("how is the build today?"), a("It is green."))),
    ("stop-owner-footer", "Stop", payload("Stop"), "tm-architect", None,
     j(u("how is the build today?"), a("It is green.\n" + FOOTER))),
    ("stop-poll-no-block", "Stop", payload("Stop"), "tm-architect", None, j(u(POLL), a("Nothing to do."))),
    ("stop-hook-active", "Stop", payload("Stop", stop_hook_active=True), "tm-architect", None,
     j(u(POLL), a("Nothing to do."))),
]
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


out = []
for name, event, stdin, tmux, users, transcript in CASES:
    entries = []
    files = None
    full = users == "full"
    for rule, cmd, extra in ENTRIES[event]:
        files = world(None if full else users, transcript, full)
        r = run(cmd, extra, stdin, tmux)
        rec = {"id": rule, "stdout": scrub(r.stdout.decode()), "code": r.returncode}
        if rule == "datg-session-start":
            rec["spill"] = None
            if os.path.isfile(SPILL):
                with open(SPILL, encoding="utf-8") as f:
                    rec["spill"] = scrub(f.read())
        entries.append(rec)
    out.append({"name": name, "event": event, "tmux": tmux, "stdin": stdin, "files": files, "entries": entries})

ran = ["datg-hook.sh", "ilio-start.sh", "ilio-stop.sh", "dash-footer-stop.sh", "pending-answers-hook.sh",
       "secondary-guard.sh", "secondary-guard.py", "datg.py", "ilio-start.py", "ilio-stop.py", "dash-footer-stop.py",
       "pending_hook_dedupe.py"]
src = freeze_source.source(CHECKOUT, SHA, ran, os.path.join(W, "scripts"))
json.dump({"source": src, "now": NOW, "w_len": W_LEN, "now_iso": NOW_ISO, "owner": OWNER, "repointed": REPOINTED,
           "env": ENV, "tmux_env": TMUX_ENV,
           "cases": out}, sys.stdout, indent=1, ensure_ascii=False)
sys.stdout.write("\n")
