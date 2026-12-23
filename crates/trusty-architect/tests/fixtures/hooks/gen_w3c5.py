"""Records the W3c-5 live-source goldens for tests/hooks_live_sources.rs (#12291 W3c-5).

Run: env -i HOME=<tmp> TZ=UTC PATH=/usr/bin:/bin python3 -I gen_w3c5.py <architect checkout> <sha> <trusty-tools checkout>
<bundled commit> > golden_w3c5.json
Exports scripts/ at <sha> (freeze_source.py), technical_level.py replaced by the bundled copy (#12291), into a temp dir; that dir's parent is a synthetic Architect checkout
(written as <W>). Each case wipes it (scripts/ kept), writes a synthetic world (owner-queue store, inbox, alias table,
Intent Ledger, transcripts under <W>/transcripts), then runs pending_hook_dedupe.build_output(d, now) in process with
the REAL sibling modules, one step per hook call. Fakes, only where the Python would reach past the checkout:
model_cases (the port keeps it in Python; its tick spawns a detached job) and pm_cursor._dashboard_sync (a
dashboard-db.py subprocess; the fake answers None, a failed sync, as the Rust no-op does). time.time, time.gmtime and
datetime.now read a fixed clock. Writes the scripts make land in the temp world, never a live file. Every id and text
is made up (aq- ids); no owner name is written: the reminders line reads <OWNER>.
"""
import contextlib
import datetime as _dt
import io
import json
import os
import re
import shutil
import sys
import time
import types

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, SHA = sys.argv[1], sys.argv[2]
NOW = 1790000000.5
CLOCK = [NOW]
_gmtime = time.gmtime
time.time = lambda: CLOCK[0]
time.gmtime = lambda s=None: _gmtime(CLOCK[0] if s is None else s)


class FixedDT(_dt.datetime):
    @classmethod
    def now(cls, tz=None):
        return cls.fromtimestamp(CLOCK[0], tz)


_dt.datetime = FixedDT
os.environ["TZ"] = "UTC"
time.tzset()
for k in list(os.environ):
    if k.startswith(("DASHBOARD_", "DATG_", "ARCHITECT_", "SUPERVISOR_", "INSTRUCTIONS_", "ILIO_")) or k in (
            "TMUX_PANE", "ALIASES_FILE"):
        os.environ.pop(k, None)

SRC = freeze_source.extract(CHECKOUT, SHA)
# #12291: technical_level.py comes from the bundled copy at <bundled commit> (argv 3 and 4).
BUNDLED = freeze_source.overlay_bundled(SRC, sys.argv[3], sys.argv[4])
W = os.path.realpath(os.path.dirname(SRC))
SRC = os.path.join(W, "scripts")
sys.path.insert(0, SRC)
sys.modules["model_cases"] = types.SimpleNamespace(tick=lambda now=None: None)
import pending_hook_dedupe as PHD  # noqa: E402
import pm_cursor  # noqa: E402
import dashboard_store as ds  # noqa: E402

pm_cursor._dashboard_sync = lambda item_id, summary: None
PROJ = re.sub(r"[/.]", "-", W)


def iso(t):
    return _dt.datetime.fromtimestamp(t, _dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def ago(secs):
    return iso(NOW - secs)


def write(rel, text):
    p = os.path.join(W, rel)
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "w", encoding="utf-8") as f:
        f.write(text)


def jl(rows):
    return "".join(json.dumps(r) + "\n" for r in rows)


# ---- the synthetic world -------------------------------------------------------------------------------------

SETTINGS = {"user_state": "sleeping", "user_state_at": "2026-09-01T08:00:00Z", "user_state_by": "owner",
            "technical_level": "engineer"}
ITEMS = {
    "D01": {"kind": "decision", "status": "answered", "title": "Pick a name", "answer": "Use the short name",
            "answer_note": "", "answered_at": ago(2600), "answered_by": "owner"},
    "D02": {"kind": "decision", "status": "open", "title": "Waiting", "detail": "about aq-T03"},
}
MSGS = [{"ts": ago(600), "session": "pm-gizmo", "kind": "note", "urgent": True, "text": "build   is red\non main"},
        {"ts": ago(500), "session": "pm-other", "kind": "note", "urgent": True, "text": "second wake"}]
ALIASES = {"projects": [{"name": "widget", "aliases": ["the gizmo"], "source": "synthetic", "confirmed": True,
                         "sessions": ["pm-gizmo"], "repo_path": None, "github_repo": None, "palace": None,
                         "index_id": None}], "people": [], "hosts": []}


def reminder(n, at, state, note, every=None):
    return {"n": n, "at": at, "every": every, "note": note, "state": state,
            "fired_at": at if state == "fired" else None, "fires": 1 if state == "fired" else 0}


def task(tid, title, status, created, **kw):
    return dict({"id": tid, "goal": "aq-G01", "title": title, "status": status, "pct": 10, "est": "",
                 "remaining": "", "progress_note": "", "created": created}, **kw)


def ledger(tasks):
    return {"code": "aq", "v": 3, "next": {"G": 2, "D": 1, "A": 1, "T": 9}, "config": {},
            "goals": [{"id": "aq-G01", "rank": 1, "title": "Port the hooks", "finish": "", "status": "active",
                       "maps": ""}], "items": [], "tasks": tasks, "session": {}}


QUIET_TASKS = [task("aq-T01", "Port the reader", "done", "2026-09-01T10:00Z",
                    reminders=[reminder(1, "2026-09-20T10:00Z", "fired", "check the build"),
                               reminder(2, "2026-09-21T09:00Z", "pending", "ping the reviewer"),
                               reminder(3, "2030-01-01T09:00Z", "pending", "far future")]),
               task("aq-T02", "Port the writer", "done", "2026-09-01T10:00Z",
                    reminders=[reminder(1, "2026-09-19T08:00Z", "fired", "x" * 70, every="7d")])]
STALL_TASKS = QUIET_TASKS + [
    task("aq-T03", "Port the stalled one", "open", "2026-09-10T10:00Z", priority="P1"),
    task("aq-T04", "Wait on the owner", "open", "2026-09-10T10:00Z", priority="P2",
         waiting_on=[{"who": "owner", "what": "a ruling", "since": "2026-09-10T10:00Z"}])]
TURN = {"type": "user", "message": {"role": "user", "content": "please make the dashboard show the queue depth"},
        "timestamp": "2026-09-21T12:00:00Z", "uuid": "u-1"}


def world(store=True, settings=SETTINGS, items=ITEMS, inbox=MSGS, aliases=ALIASES, il=STALL_TASKS,
          turns=(TURN,), extra=None):
    for name in os.listdir(W):
        if name != "scripts":
            p = os.path.join(W, name)
            shutil.rmtree(p) if os.path.isdir(p) else os.remove(p)
    if store:
        s = ds.Store(os.path.join(W, "local", "owner-queue"), actor="gen")
        if settings is not None:
            s.set("meta", "settings", settings)
        for k, v in (items or {}).items():
            s.set("items", k, v)
    if inbox is not None:
        write("inbox/pm-messages.jsonl", jl(inbox))
    if aliases is not None:
        write("local/aliases.json", aliases if isinstance(aliases, str) else json.dumps(aliases))
    if il is not None:
        write("local/il/.trusty-mpm/datg/state.json", il if isinstance(il, str) else json.dumps(ledger(il)))
    if turns is not None:
        write(f"transcripts/{PROJ}/s-1.jsonl", jl(turns))
    for rel, text in (extra or {}).items():
        write(rel, text)


def files():
    out = {}
    for d, subs, names in os.walk(W):
        subs[:] = sorted(x for x in subs if not (d == W and x == "scripts"))
        for n in sorted(names):
            p = os.path.join(d, n)
            rel = os.path.relpath(p, W)
            with open(p, encoding="utf-8") as f:
                out[rel.replace(PROJ, "<PROJ>")] = f.read().replace(W, "<W>")
    return out


BASE_ENV = {"INSTRUCTIONS_TRANSCRIPTS": "<W>/transcripts"}


def run_case(name, steps, env=None, **kw):
    world(**kw)
    env = dict(BASE_ENV, **(env or {}))
    rec = {"name": name, "env": env, "files": files(), "steps": []}
    for k, v in env.items():
        os.environ[k] = v.replace("<W>", W)
    for d, at in steps:
        CLOCK[0] = at
        err = io.StringIO()
        st = {"d": d, "now": at}
        try:
            with contextlib.redirect_stderr(err):
                out = PHD.build_output(d, at)
            st["stdout"] = json.dumps(out, ensure_ascii=False) if out else ""  # the test re-escapes non-ASCII
        except Exception as e:  # noqa: BLE001
            st["raises"] = type(e).__name__
            st["stdout"] = ""
        st["stderr"] = err.getvalue()
        rec["steps"].append(st)
    for k in env:
        os.environ.pop(k, None)
    CLOCK[0] = NOW
    return rec


def ups(prompt, sid="s1"):
    return {"hook_event_name": "UserPromptSubmit", "session_id": sid, "prompt": prompt}


PTU = {"hook_event_name": "PostToolUse", "session_id": "s1"}
QUESTION = "how is the gizmo going today, is the build green yet?"


def cases():
    return [
        run_case("ptu-full", [(PTU, NOW)]),
        run_case("ups-owner-full", [(ups(QUESTION), NOW)]),
        # Time-independent world for the binary smoke: no stalled task, an owner turn (signal 0 min ago).
        run_case("smoke", [(ups(QUESTION), NOW)], il=QUIET_TASKS),
        run_case("ups-poll", [(ups("[poll 10:00Z] wake"), NOW)]),
        run_case("ack-one", [(ups("ack aq-T01#1"), NOW)]),
        run_case("ack-unknown", [(ups("ack aq-T01#1, aq-T09#4"), NOW)]),
        run_case("ack-all", [(ups("ack all"), NOW)]),
        run_case("signal-sequence", [(ups(QUESTION), NOW), (PTU, NOW + 30), (PTU, NOW + 1200)]),
        run_case("throttle-sequence", [(PTU, NOW), (PTU, NOW + 60), (ups("[poll 1] wake"), NOW + 120)]),
        run_case("push-due", [(PTU, NOW)], extra={
            "inbox/pm-escalation.json": json.dumps({"since": NOW - 7200, "summary_id": None, "summary_key": None,
                                                     "push_due": {}, "retry_at": 0})},
            inbox=[dict(MSGS[0], ts=ago(4000))]),
        run_case("mobile", [(ups(QUESTION), NOW)], settings=dict(SETTINGS, user_state="mobile")),
        run_case("no-store", [(PTU, NOW)], store=False, inbox=[], aliases=None, il=None, turns=None),
        run_case("il-dir-env", [(ups("hello there, anything new on the reader port today?"), NOW)],
                 env={"ARCHITECT_IL_DIR": "<W>/il2"},
                 extra={"il2/.trusty-mpm/datg/state.json": json.dumps(ledger(QUIET_TASKS))}, il="{not json"),
        # Error arms: one failing source each.
        run_case("e-items-corrupt", [(PTU, NOW)], extra={"local/owner-queue/items/D03.json": "{not json"}),
        run_case("e-settings-corrupt", [(PTU, NOW)], settings=None,
                 extra={"local/owner-queue/meta/settings.json": "{not json"}),
        run_case("e-aliases-corrupt", [(ups(QUESTION), NOW)], aliases="{not json"),
        run_case("e-intake-no-folder", [(PTU, NOW)], turns=None),
        run_case("e-ledger-corrupt", [(PTU, NOW)], il="{not json"),
        run_case("e-inbox-dir", [(PTU, NOW)], inbox=None, extra={"inbox/pm-messages.jsonl/x": "x"}),
    ]


def main():
    cs = cases()
    text = open(os.path.join(SRC, "pending_hook_dedupe.py"), encoding="utf-8").read()
    owner = text.split("the footer carries them until ", 1)[1].split(" acks with", 1)[0]
    rel = lambda o: json.loads(json.dumps(o, ensure_ascii=False).replace(W, "<W>").replace(PROJ, "<PROJ>")
                               .replace(f"until {owner} acks", "until <OWNER> acks"))
    src = freeze_source.source(CHECKOUT, SHA, [], SRC)
    for n in freeze_source.OVERLAID:   # #12291: recorded under bundled_source
        src["scripts"].pop(n, None)
    json.dump({"source": src, "bundled_source": BUNDLED, "now": NOW, "cases": rel(cs)}, sys.stdout, indent=1,
              ensure_ascii=False)
    sys.stdout.write("\n")
    shutil.rmtree(W, ignore_errors=True)


main()
