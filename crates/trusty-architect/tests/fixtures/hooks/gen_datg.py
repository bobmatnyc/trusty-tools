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
]

SPILL = os.path.join(W, ".trusty-mpm", "datg-session-start.txt")
out = []
for name, rel, files, tmux, spill_dir, stdin in CASES:
    for e in os.listdir(W):
        if e != "scripts":
            p = os.path.join(W, e)
            shutil.rmtree(p) if os.path.isdir(p) else os.remove(p)
    with open(os.path.join(W, "ARCHITECT.md"), "w") as f:
        f.write("synthetic\n")
    if spill_dir:
        os.makedirs(os.path.join(W, ".trusty-mpm"))
    written = {}
    if rel is not None:
        d = os.path.join(W, rel)
        os.makedirs(d)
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
            spill = f.read().replace(W, "<W>").replace(f"; {OWNER} acks", "; <OWNER> acks")
    out.append({"name": name, "files": written, "tmux": tmux, "spill_dir": spill_dir, "stdin": stdin,
                "stdout": r.stdout.decode().replace(W, "<W>").replace(f"; {OWNER} acks", "; <OWNER> acks"), "code": r.returncode, "spill": spill})

ran = ["datg-hook.sh", "datg.py", "datg_store.py", "ids36.py", "il_remind.py", "msg_limits.py", "task_tag.py"]
src = {"repo": freeze_source.REPO}
src.update(freeze_source.source(CHECKOUT, SHA, ran, os.path.join(W, "scripts")))
json.dump({"source": src, "now": NOW, "w_len": W_LEN, "owner_len": len(OWNER), "cases": out}, sys.stdout, indent=1, ensure_ascii=False)
sys.stdout.write("\n")
