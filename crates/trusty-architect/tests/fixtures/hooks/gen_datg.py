"""Records the datg SessionStart goldens for tests/hooks_datg_parity.rs (#12599 PR 3).

Run: env -i HOME=<tmp> TZ=UTC PATH=/usr/bin:/bin /opt/homebrew/bin/python3 -I gen_datg.py <architect checkout> <sha> > golden_datg.json
Exports scripts/ at <sha> (freeze_source.py) into a synthetic Architect checkout <W> whose path is padded to
W_LEN characters (the 1400-character cut lands inside text that names <W>, so the Rust test rebuilds a path of
the same length). Each case wipes <W> (scripts/ kept), writes a synthetic ledger under <W>/local/il and runs the
hook entry exactly as the Architect's settings run it:
`DATG_HOOK_CAP=1400 /bin/sh <W>/scripts/datg-hook.sh tm-architect <W>/local/il`, the payload on stdin.
A fake `tmux` on PATH answers the pane's session (or is absent with no $TMUX_PANE). time.time and datetime.now
read a fixed clock through a sitecustomize on PYTHONPATH. Nothing outside the temp dirs is read or written; every
id and text is made up (fx- ids from tests/fixtures/il/base_datg); the owner's name is written as <OWNER>.
"""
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
W_LEN = 120
BASE = os.path.join(os.path.dirname(HERE), "il", "base_datg")

SRC = freeze_source.extract(CHECKOUT, SHA)
# The owner's name in the reminders line is read from the frozen script, never written here; goldens carry <OWNER>
# and `owner_len` (the Rust test writes a synthetic name of that length, so the cut lands where it did).
with open(os.path.join(SRC, "datg.py"), encoding="utf-8") as f:
    OWNER = re.search(r"act on them this turn; (\S+) acks with", f.read()).group(1)
ROOT = os.path.realpath(tempfile.mkdtemp())
W = os.path.join(ROOT, "w")
W = W + "x" * (W_LEN - len(W))
os.makedirs(W)
shutil.copytree(SRC, os.path.join(W, "scripts"))

SITE = tempfile.mkdtemp()
with open(os.path.join(SITE, "sitecustomize.py"), "w") as f:
    f.write(f"""import datetime as _dt, time
NOW = {NOW!r}
_gm = time.gmtime
time.time = lambda: NOW
time.gmtime = lambda s=None: _gm(NOW if s is None else s)
class FixedDT(_dt.datetime):
    @classmethod
    def now(cls, tz=None):
        return cls.fromtimestamp(NOW, tz)
_dt.datetime = FixedDT
""")


def fake_tmux(answer):
    d = tempfile.mkdtemp()
    with open(os.path.join(d, "tmux"), "w") as f:
        f.write(f"#!/bin/sh\necho {answer}\n")
    os.chmod(os.path.join(d, "tmux"), 0o755)
    return d


def base(extra=None, state=None):
    """The base_datg ledger files, `state` replacing state.json, `extra` patching its JSON."""
    files = {}
    for name in sorted(os.listdir(BASE)):
        with open(os.path.join(BASE, name), encoding="utf-8") as f:
            files[name] = f.read()
    if state is not None:
        files["state.json"] = state
    elif extra:
        st = json.loads(files["state.json"])
        extra(st)
        files["state.json"] = json.dumps(st, ensure_ascii=False)
    return files


def small(st):
    st["goals"] = st["goals"][:1]
    st["items"] = st["items"][:1]
    st["tasks"] = []
    st["session"] = {"written_at": "2026-11-18T11:20Z", "written_epoch": 1795000840}


def tiny(st):
    small(st)
    st["items"] = []


def reminders(st):
    small(st)
    st["tasks"] = [{"id": "fx-T01", "goal": "fx-G01", "title": "Ship it", "status": "open", "reminders": [
        {"n": 1, "at": "2026-11-18T11:00Z", "every": None, "note": "check the build é", "state": "fired"},
        {"n": 2, "at": "2026-11-18T11:10Z", "every": None, "note": "ping the owner", "state": "pending"},
        {"n": 3, "at": "2026-12-30T11:10Z", "every": None, "note": "future", "state": "pending"}]}]


def big(st):
    """Over the 32 KiB SIZE_WARN bar: done tasks with long titles (the digest lists none of them)."""
    st["tasks"] += [{"id": f"fx-T{i:02x}", "goal": "fx-G01", "title": f"finished work item {i} " + "w" * 100,
                     "status": "done"} for i in range(16, 16 + 300)]


PARKED = json.dumps({"v": 1, "tasks": [{"id": "fx-T90", "goal": "fx-G01", "title": "set aside one", "status": "parked"},
                                       {"id": "fx-T91", "goal": "fx-G01", "title": "set aside two", "status": "parked"}]})


def many_reminders(st):
    """Seven due reminders: a 150-character note of words, a whitespace-heavy one, and `+2 more`."""
    small(st)
    long = " ".join(f"word{i}" for i in range(30))[:150]
    notes = [long, "spaced \t out\n\n  note   with   runs", "third", "fourth", "fifth", "sixth", "seventh"]
    st["tasks"] = [{"id": "fx-T01", "goal": "fx-G01", "title": "Ship it", "status": "open", "reminders": [
        {"n": n + 1, "at": f"2026-11-18T10:{n:02d}Z", "every": None, "note": note, "state": "fired"}
        for n, note in enumerate(notes)]}]


def no_goal_status(st):
    small(st)
    del st["goals"][0]["status"]


def no_item_status(st):
    small(st)
    del st["items"][0]["status"]


SS = json.dumps({"hook_event_name": "SessionStart", "source": "startup", "session_id": "s1"})
LEGACY = "local/il/.trusty-mpm/datg"
CASES = [
    # (name, ledger dir rel to W, files, tmux answer or None for no $TMUX_PANE, spill dir present, stdin)
    ("tiny-uncut", LEGACY, {"state.json": base(tiny)["state.json"]}, "tm-architect", True, SS),
    ("short", LEGACY, base(small), "tm-architect", True, SS),
    ("long-cut-spill", LEGACY, base(), "tm-architect", True, SS),
    ("reminders-due", LEGACY, base(reminders), "tm-architect", True, SS),
    ("per-pm-dir", LEGACY + "/tm-architect", base(small), "tm-architect", True, SS),
    ("long-no-spill-dir", LEGACY, base(), "tm-architect", False, SS),
    ("no-state", None, {}, "tm-architect", True, SS),
    ("malformed-state", LEGACY, base(state="{not json"), "tm-architect", True, SS),
    ("subagent", LEGACY, base(small), "tm-architect", True,
     json.dumps({"hook_event_name": "SessionStart", "source": "startup", "agent_id": "a1"})),
    ("other-session", LEGACY, base(small), "tm-other", True, SS),
    ("no-tmux-pane", LEGACY, base(small), None, True, SS),
    # #12599 fix round (critic): the 46b4 digest head, the 120-character reminder notes, the cut edges.
    ("size-over-32k", LEGACY, base(big), "tm-architect", True, SS),
    ("parked", LEGACY, dict(base(small), **{"parked.json": PARKED}), "tm-architect", True, SS),
    ("parked-malformed", LEGACY, dict(base(small), **{"parked.json": '{"tasks": [{"id": ""}]}'}), "tm-architect",
     True, SS),
    ("reminders-many", LEGACY, base(many_reminders), "tm-architect", True, SS),
    ("state-empty-object", LEGACY, base(state="{}"), "tm-architect", True, SS),
    ("goal-without-status", LEGACY, base(no_goal_status), "tm-architect", True, SS),
    ("item-without-status", LEGACY, base(no_item_status), "tm-architect", True, SS),
    ("spill-is-dir", LEGACY, base(), "tm-architect", "dir", SS),
]
LATE = [
    lambda: ("exactly-1400", LEGACY, sized(1400), "tm-architect", True, SS),
    lambda: ("exactly-1401", LEGACY, sized(1401), "tm-architect", True, SS),
    lambda: ("cut-astral-last", LEGACY, straddle(9), "tm-architect", True, SS),
    lambda: ("cut-cjk-last", LEGACY, straddle(8), "tm-architect", True, SS),
]

SPILL = os.path.join(W, ".trusty-mpm", "datg-session-start.txt")


def run(rel, files, tmux, spill_dir, stdin):
    """One hook call in a wiped <W>: (files written, CompletedProcess, spill text or None), real paths."""
    for e in os.listdir(W):
        if e != "scripts":
            p = os.path.join(W, e)
            shutil.rmtree(p) if os.path.isdir(p) else os.remove(p)
    with open(os.path.join(W, "ARCHITECT.md"), "w") as f:
        f.write("synthetic\n")
    if spill_dir:
        os.makedirs(os.path.join(W, ".trusty-mpm"))
    if spill_dir == "dir":   # the spill path is a non-empty directory: the write fails
        os.makedirs(os.path.join(SPILL, "keep"))
    written = {}
    if rel is not None:
        d = os.path.join(W, rel)
        os.makedirs(d, exist_ok=True)
        for fn, text in files.items():
            with open(os.path.join(d, fn), "w", encoding="utf-8") as f:
                f.write(text)
            written[f"{rel}/{fn}"] = text
    path = os.path.dirname(sys.executable) + ":/usr/bin:/bin"   # the python3 the hook runs is this one
    env = {"HOME": ROOT, "TZ": "UTC", "PYTHONPATH": SITE, "DATG_HOOK_CAP": "1400"}
    if tmux is not None:
        path = fake_tmux(tmux) + ":" + path
        env["TMUX_PANE"] = "%1"
    env["PATH"] = path
    cmd = ["/bin/sh", os.path.join(W, "scripts", "datg-hook.sh"), "tm-architect", os.path.join(W, "local", "il")]
    r = subprocess.run(cmd, input=stdin.encode(), capture_output=True, cwd=W, env=env, timeout=60)
    spill = None
    if os.path.isfile(SPILL):
        with open(SPILL, encoding="utf-8") as f:
            spill = f.read()
    return written, r, spill


def context(files):
    """The full additionalContext the hook builds for `files` in the legacy directory."""
    _, r, spill = run(LEGACY, files, "tm-architect", True, SS)
    return spill if spill is not None else json.loads(r.stdout)["hookSpecificOutput"]["additionalContext"]


def padded(next_text):
    """small(), with session.next set (the digest prints it in SESSION)."""
    def f(st):
        small(st)
        st["session"]["next"] = next_text
    return {"state.json": base(f)["state.json"]}


def sized(target):
    """A ledger whose context is exactly `target` characters (session.next padded; the length is linear in it)."""
    files = padded("n" + "n")
    files = padded("n" * (2 + target - len(context(files))))
    assert len(context(files)) == target, target
    return files


MIX = ("\u00e9\u65e5" + chr(0x1F600)) * 6   # e-acute (2 UTF-8 bytes), CJK (3), an astral emoji (4; a surrogate pair in JSON)


def straddle(offset):
    """A ledger whose MIX run starts `offset` characters before the cut, so MIX[offset - 1] is the last kept character."""
    files = padded("nn" + MIX)
    files = padded("n" * (2 + 1400 - offset - context(files).index(MIX)) + MIX)
    assert context(files).index(MIX) == 1400 - offset
    return files


out = []
for name, rel, files, tmux, spill_dir, stdin in CASES + [c() for c in LATE]:
    written, r, spill = run(rel, files, tmux, spill_dir, stdin)
    fill = lambda t: t.replace(W, "<W>").replace(f"; {OWNER} acks", "; <OWNER> acks")
    out.append({"name": name, "files": written, "tmux": tmux, "spill_dir": spill_dir, "stdin": stdin,
                "stdout": fill(r.stdout.decode()), "code": r.returncode, "spill": None if spill is None else fill(spill)})

ran = ["datg-hook.sh", "datg.py", "datg_store.py", "ids36.py", "il_remind.py", "msg_limits.py", "task_tag.py"]
src = {"repo": freeze_source.REPO}
src.update(freeze_source.source(CHECKOUT, SHA, ran, os.path.join(W, "scripts")))
json.dump({"source": src, "now": NOW, "w_len": W_LEN, "owner_len": len(OWNER), "cases": out}, sys.stdout, indent=1, ensure_ascii=False)
sys.stdout.write("\n")
