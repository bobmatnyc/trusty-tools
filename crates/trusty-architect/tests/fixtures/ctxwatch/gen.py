"""Records the ctx-watch goldens for tests/ctxwatch_parity.rs (#12294).

Run: python3 -I gen.py <trusty-tools checkout> <bundled commit> > golden.json
#12433: exports python/trusty-architect/scripts at the bundled commit (freeze_source.extract_bundled), the
copy tm ships and the source of truth, and runs its ctx-watch.py (with its self-ctx.py import) as a
subprocess on synthetic worlds: a session registry, transcripts,
an IL state.json, a schedule, ctx-cycle.jsonl and an optional debounce state, all under one temp dir
written as <W>. Every run passes --now. Liveness is real kill(pid, 0): pid 1 is alive (EPERM counts as
alive) and pid 99999999 is above every pid_max, so it is dead on macOS and Linux; nothing is signalled.
Each case records the world it starts from (files, mtimes, directories), the environment, and per run the
argv, stdout, stderr, exit code and the debounce state and proxy log after it. Every session, project and
id below is made up.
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

TOOLS, BUNDLED = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract_bundled(TOOLS, BUNDLED)
EXPORT = SRC[: -len(freeze_source.BUNDLED_DIR) - 1]   # the temp dir extract_bundled made
RAN = ["ctx-watch.py", "self-ctx.py"]
SOURCE = freeze_source.bundled_source(TOOLS, BUNDLED, RAN)

LIVE, DEAD = 1, 99999999
NOW_ISO = "2026-10-17T06:00:00Z"
NOW = 1792216800  # NOW_ISO as epoch seconds
NAME = "tm-x"
DOT = "·"


def iso(t):
    import datetime
    return datetime.datetime.fromtimestamp(t, datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


assert iso(NOW) == NOW_ISO


def jl(rows):
    return "".join(json.dumps(r) + "\n" for r in rows)


def reg(name, sid="sid1", pid=LIVE, updated=1, extra=None):
    d = {"pid": pid, "sessionId": sid, "tmux": f"{name}:@1.%1", "updatedAt": updated}
    d.update(extra or {})
    return json.dumps(d)


def transcript(ctx, age, text=None, pre_ctx=83_000, now=NOW):
    lines = [{"type": "assistant", "timestamp": iso(now - age - 3000), "message": {"usage": {"input_tokens": pre_ctx}}}]
    if text:
        lines.append({"type": "assistant", "timestamp": iso(now - age - 5),
                      "message": {"content": [{"type": "text", "text": text}], "usage": {"input_tokens": 1}}})
    lines.append({"type": "assistant", "timestamp": iso(now - age),
                  "message": {"usage": {"input_tokens": ctx - 20_000, "cache_read_input_tokens": 15_000,
                                        "cache_creation_input_tokens": 5_000}}})
    return jl(lines)


def il_at_boundary(age, stale=80, cu_age_after=5, **extra):
    b = NOW - age - 20
    d = {"boundary_at": iso(b), "ctx_use": {"at": iso(b + cu_age_after), "active": 100 - stale,
                                            "stale": stale, "ctx": 160_000, "keep": "x"}}
    d.update(extra)
    return d


def world(ctx=200_000, age=30, il=None, text=None, signals=None, name=NAME, pre_ctx=83_000, sched=None,
          entry=None, files=None):
    """One session: registry, transcript, IL state and schedule; `files` adds or overrides paths."""
    e = {"name": name, "project": "<W>/proj"}
    if signals:
        e["signals"] = signals
    e.update(entry or {})
    out = {
        "sessions/1.json": reg(name),
        "projects/-p/sid1.jsonl": transcript(ctx, age, text, pre_ctx),
        "proj/.trusty-mpm/datg/state.json": json.dumps({"session": il or {}}),
        "local/il-schedule.json": json.dumps(sched if sched is not None else {"sessions": [e]}),
    }
    out.update(files or {})
    return {k: v for k, v in out.items() if v is not None}


def case(name, files, runs, mtimes=None, dirs=None, env=None):
    return {"name": name, "files": files, "mtimes": mtimes or {}, "dirs": dirs or [], "env": env or {},
            "runs": [r if isinstance(r, list) else ["--now", r] for r in runs]}


ENV = {"IL_SCHEDULE": "<W>/local/il-schedule.json", "SESSIONS_DIR": "<W>/sessions",
       "TRANSCRIPT_BASE": "<W>/projects", "SUPERVISOR_INBOX_DIR": "<W>/inbox",
       "CTX_PROXY_LOG": "<W>/usage/ctx-proxy.jsonl", "CTX_CYCLE_JSONL": "<W>/usage/ctx-cycle.jsonl"}
N = ["--now", NOW_ISO]
S1 = ["S1"]
CASES = [
    case("s1-fires-at-floor", world(150_000, 30, il_at_boundary(30, stale=70), signals=S1), [N]),
    case("s1-below-floor", world(149_999, 30, il_at_boundary(30, stale=70), signals=S1), [N]),
    case("s1-stale-below-limit", world(150_000, 30, il_at_boundary(30, stale=69), signals=S1), [N]),
    case("s1-high", world(260_000, 30, il_at_boundary(30, stale=95), signals=S1), [N]),
    case("s1-self-report-older-than-boundary", world(200_000, 30, dict(il_at_boundary(30), ctx_use={
        "at": iso(NOW - 650), "stale": 80}), signals=S1), [N]),
    case("s1-mid-task-not-at-boundary", world(200_000, 30, {"boundary_at": iso(NOW - 930), "ctx_use": {
        "at": iso(NOW - 930), "stale": 80}}, signals=S1), [N]),
    case("s1-transcript-ctx-use-line", world(200_000, 30, {"boundary_at": iso(NOW - 60)},
         text=f"done. CTX-USE: active ~20% {DOT} stale ~80% {DOT} keep: PR 12 review", signals=S1), [N]),
    case("s1-minute-boundary-and-offset-now", world(200_000, 30, {"boundary_at": "2026-10-17T05:59Z", "ctx_use": {
        "at": "2026-10-17T07:59:20+02:00", "stale": 75}}, signals=S1), [["--now", "2026-10-17T08:00:00+02:00"]]),
    case("s1-consumed-by-a-live-clear", world(200_000, 30, il_at_boundary(30), files={
        "usage/ctx-cycle.jsonl": "not json\n" + jl([
            {"session": NAME, "exit": 1, "live": True, "ts": iso(NOW - 10)},
            {"session": NAME, "exit": 0, "live": False, "ts": iso(NOW - 10)},
            {"session": NAME, "exit": 0, "live": True, "ts": iso(NOW - 10)}])}), [N]),
    case("s1-clear-before-boundary-not-consumed", world(200_000, 30, il_at_boundary(30), signals=S1, files={
        "usage/ctx-cycle.jsonl": jl([{"session": NAME, "exit": 0, "live": True, "ts": iso(NOW - 3600)}])}), [N]),
    # #12433: the bundled defaults, bar 250k and approach 220k.
    case("s2-bar-at-boundary-clears", world(250_000, 30, il_at_boundary(30, stale=10), signals=["S2"]), [N]),
    case("s2-260k-clears-under-the-default-bar", world(260_000, 30, il_at_boundary(30, stale=10), signals=["S2"]),
         [N]),
    case("s2-approach-asks-boundary", world(220_000, 30, il_at_boundary(30, stale=10), signals=["S2"]), [N]),
    case("s2-below-approach", world(219_999, 30, il_at_boundary(30, stale=10), signals=["S2"]), [N]),
    # #12433: an installation's schedule thresholds win over the defaults.
    case("s2-schedule-thresholds-win", world(315_000, 30, il_at_boundary(30, stale=10), sched={
        "thresholds": {"bar_ctx": 350_000, "approach_ctx": 315_000},
        "sessions": [{"name": NAME, "project": "<W>/proj", "signals": ["S2"]}]}), [N]),
    case("s2-debounce-15-min", world(360_000, 30, il_at_boundary(30), signals=["S2"]),
         [N, ["--now", iso(NOW + 300)], ["--now", iso(NOW + 901)]]),
    case("s3-idle-599", world(160_000, 599, {"boundary_at": iso(NOW - 619)}, signals=["S3"]), [N]),
    case("s3-idle-600", world(160_000, 600, {"boundary_at": iso(NOW - 620)}, signals=["S3"]), [N]),
    case("s3-idle-3000", world(160_000, 3000, {"boundary_at": iso(NOW - 3020)}, signals=["S3"]), [N]),
    case("s3-idle-3001", world(160_000, 3001, {"boundary_at": iso(NOW - 3021)}, signals=["S3"]), [N]),
    case("s3-not-with-agents", world(160_000, 1000, {"boundary_at": iso(NOW - 1020), "agents": [
        {"id": "a", "goal": "g", "what": "w"}]}, signals=["S3"]), [N]),
    case("s3-not-below-floor", world(149_000, 1000, {"boundary_at": iso(NOW - 1020)}, signals=["S3"]), [N]),
    case("s4-once-per-session-id", world(160_000, 3601, {}, signals=["S4"]), [N, N]),
    case("s4-not-with-open-task", world(160_000, 3601, {"task": "t-1 busy"}, signals=["S4"]), [N]),
    case("s4-idle-3600-not-past", world(160_000, 3600, {}, signals=["S4"]), [N]),
    case("s5-guard", world(400_000, 30, {}, signals=["S5"]), [N]),
    case("s5-below-guard", world(399_999, 30, {}, signals=["S5"]), [N]),
    case("s5-reports-with-agents", world(420_000, 30, {"agents": [{"id": "a"}]}, signals=["S5"]), [N]),
    case("all-signals-json-list", world(420_000, 30, il_at_boundary(30, stale=90)), [N + ["--json"]]),
    case("json-list-empty", world(100_000, 30, {}), [N + ["--json"]]),
    case("proxy-row-never-a-trigger", world(120_000, 30, il_at_boundary(30, stale=95)), [N]),
    case("proxy-stale-share", world(300_000, 30, {"boundary_at": iso(NOW - 3000)}, pre_ctx=170_000), [N]),
    case("no-state-writes-nothing", world(420_000, 30, {}), [N + ["--no-state"]]),
    case("session-filter", world(420_000, 30, {}, sched={"sessions": [
        {"name": NAME, "project": "<W>/proj"}, {"name": "tm-y", "project": "<W>/proj"}]}, files={
        "sessions/2.json": reg("tm-y", sid="sid2", updated=2),
        "projects/-q/sid2.jsonl": transcript(410_000, 30)}), [N + ["--session", "tm-y"]]),
    case("architect-bar", world(410_000, 30, {}, sched={"thresholds": {"architect_bar_ctx": 450_000}, "sessions": [
        {"name": "tm-architect", "project": "<W>/proj"}, {"name": NAME, "project": "<W>/proj"}]}, files={
        "sessions/2.json": reg("tm-architect", sid="sid2", updated=2),
        "projects/-q/sid2.jsonl": transcript(410_000, 30)}), [N]),
    case("entry-thresholds-override", world(200_000, 30, {}, signals=["S5"], entry={
        "thresholds": {"guard_ctx": 190_000}}), [N]),
    case("registry-dead-pid-and-other-session", world(420_000, 30, {}, signals=["S5"], files={
        "sessions/0.json": reg(NAME, sid="sid-dead", pid=DEAD, updated=9),
        "sessions/3.json": reg("tm-xy", sid="sid-other", updated=9),
        "sessions/4.json": "{not json",
        "sessions/5.json": json.dumps({"tmux": f"{NAME}:@2.%2", "sessionId": "sid-nopid", "updatedAt": 9}),
        "sessions/readme.txt": "ignored"}), [N]),
    case("registry-newest-live-wins", world(420_000, 30, {}, signals=["S5"], files={
        "sessions/2.json": reg(NAME, sid="sid2", updated=5),
        "projects/-q/sid2.jsonl": transcript(401_000, 30)}), [N]),
    case("registry-missing", world(420_000, 30, {}), [N], env={"SESSIONS_DIR": "<W>/no-such-dir"}),
    case("transcript-newest-by-mtime", world(420_000, 30, {}, signals=["S5"], files={
        "projects/-q/sid1.jsonl": transcript(405_000, 30),
        "projects/.hidden/sid1.jsonl": transcript(499_000, 30)}),
         [N], mtimes={"projects/-p/sid1.jsonl": NOW - 100, "projects/-q/sid1.jsonl": NOW - 50,
                      "projects/.hidden/sid1.jsonl": NOW}),
    case("transcript-without-usage", world(420_000, 30, {}, files={
        "projects/-p/sid1.jsonl": jl([{"type": "user", "message": {"content": "hi"}},
                                      {"type": "assistant", "message": {"usage": {}}}]) + "{partial"}), [N]),
    case("caught-errors-go-on", world(420_000, 30, {}, sched={"sessions": [
        {"name": "tm-noproj"}, {"project": "<W>/proj"}, {"name": "tm-dir", "project": "<W>/proj"},
        {"name": NAME, "project": "<W>/proj", "signals": ["S5"]}]}, files={
        "sessions/6.json": reg("tm-noproj", sid="sid6", updated=6),
        "projects/-p/sid6.jsonl": transcript(200_000, 30),
        "sessions/7.json": reg("tm-dir", sid="sid7", updated=7)}), [N], dirs=["projects/-p/sid7.jsonl"]),
    case("il-state-unreadable", world(420_000, 30, None, signals=["S5"], files={
        "proj/.trusty-mpm/datg/state.json": "{broken"}), [N]),
    case("il-per-session-state-dir", world(420_000, 30, {}, signals=["S5"], files={
        "proj/.trusty-mpm/datg/tm-x/state.json": json.dumps({"session": {"agents": ["a"]}})}), [N]),
    case("state-path-from-entry", world(420_000, 30, {}, signals=["S5"], entry={"state_path": "<W>/elsewhere.json"},
                                        files={"elsewhere.json": json.dumps({"session": {"agents": ["a"]}})}), [N]),
    case("state-kept-in-order", world(360_000, 30, {}, signals=["S2", "S4"], files={
        "inbox/ctx-watch-state.json": json.dumps({"other": 1, "s4": {"old": 1792000000}, "s2_last": {"tm-q": 5.5}})}),
         [N]),
    case("state-malformed-reads-empty", world(360_000, 30, {}, signals=["S2"], files={
        "inbox/ctx-watch-state.json": "{oops"}), [N]),
    case("non-ascii-session-name", world(420_000, 30, {}, name="tm-ü日", signals=["S2", "S4", "S5"]), [N]),
    case("schedule-missing", world(420_000, 30, {}, files={"local/il-schedule.json": None}), [N]),
    case("schedule-bad-threshold-stops", world(420_000, 30, {}, sched={
        "thresholds": {"guard_ctx": "x"}, "sessions": [{"name": NAME, "project": "<W>/proj"}]}), [N]),
    case("bad-now", world(), [["--now", "yesterday"]]),
]
CLI = [["-h"], ["--bogus"], ["--now"], ["--json", "extra"]]


def sub(v, w):
    if isinstance(v, str):
        return v.replace("<W>", w)
    if isinstance(v, list):
        return [sub(x, w) for x in v]
    return v


def read(p):
    try:
        with open(p, encoding="utf-8") as f:
            return f.read()
    except FileNotFoundError:
        return None


def run(c):
    w = os.path.realpath(tempfile.mkdtemp())
    try:
        for d in c["dirs"]:
            os.makedirs(os.path.join(w, d))
        for rel, text in c["files"].items():
            p = os.path.join(w, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w", encoding="utf-8") as f:
                f.write(sub(text, w))
        for rel, t in c["mtimes"].items():
            os.utime(os.path.join(w, rel), (t, t))
        env = {"PATH": "/usr/bin:/bin", "HOME": w, **{k: sub(v, w) for k, v in {**ENV, **c["env"]}.items()}}
        out = []
        for args in c["runs"]:
            p = subprocess.run([sys.executable, "-I", os.path.join(SRC, "ctx-watch.py"), *args], capture_output=True,
                               text=True, env=env, cwd=w, timeout=60)
            scrub = lambda s: s.replace(w, "<W>").replace(SRC, "<SRC>")
            out.append({"args": args, "stdout": scrub(p.stdout), "stderr": scrub(p.stderr), "code": p.returncode,
                        "state": read(os.path.join(w, "inbox", "ctx-watch-state.json")),
                        "state_tmp": os.path.exists(os.path.join(w, "inbox", "ctx-watch-state.json.tmp")),
                        "proxy": read(os.path.join(w, "usage", "ctx-proxy.jsonl"))})
        return {**c, "runs": out}
    finally:
        shutil.rmtree(w)


def run_cli(args):
    w = os.path.realpath(tempfile.mkdtemp())
    try:
        p = subprocess.run([sys.executable, "-I", os.path.join(SRC, "ctx-watch.py"), *args], capture_output=True,
                           text=True, env={"PATH": "/usr/bin:/bin", "HOME": w}, cwd=w, timeout=30)
        return {"args": args, "stdout": p.stdout, "stderr": p.stderr, "code": p.returncode}
    finally:
        shutil.rmtree(w)


rows = [run(c) for c in CASES]
cli = [run_cli(a) for a in CLI]
print(json.dumps({"bundled_source": SOURCE, "now": NOW_ISO, "live_pid": LIVE, "dead_pid": DEAD, "env": ENV,
                  "cases": rows, "cli": cli}, indent=1, ensure_ascii=False))
shutil.rmtree(EXPORT)
