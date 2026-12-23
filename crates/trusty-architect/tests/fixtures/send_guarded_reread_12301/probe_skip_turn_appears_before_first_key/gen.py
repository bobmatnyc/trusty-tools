"""Records the Python golden for the send_guarded re-read case `probe_skip_turn_appears_before_first_key` (#12301).

Usage: python3 -I gen.py <architect checkout> [out.json]    (out.json defaults to golden.json beside gen.py)
Exports `scripts/` at the pinned Architect commit with `git archive` (the checkout is only read), runs the
Python on the recorded `input` below, and writes `input` and the Python result as `python`. No network, no
credential and no real tmux is used. The ledger, claude.json, statusline cache and inbox sit in a temp dir.
Every value is synthetic. Same pattern and fake as tests/fixtures/usage_probe_12301 (PR #13582), plus one
stateful mode: `appear_turn` draws `  esc to interrupt` above the box on every `-J` capture after the first,
so usage-probe.sh's own check passes and rc_send_cmd's `tail -n 15` re-read finds the turn.
Python source: rc-lib.sh:61-63 (rc_send_cmd re-read, return 2), usage-probe.sh:21 (exit 1).
"""
import io
import json
import os
import subprocess
import sys
import tarfile
import tempfile

PIN = "3422ecff70b657b4796d5970f8b4a751b064106e"  # Architect scripts commit (#12301 usage-probe slice); never "HEAD"
NAME = "probe_skip_turn_appears_before_first_key"
KIND = "probe"
PY_SOURCE = "rc-lib.sh:61-63 (rc_send_cmd re-read: turn running, return 2), usage-probe.sh:21 (exit 1)"
CHECKOUT = sys.argv[1]
OUT = sys.argv[2] if len(sys.argv) > 2 else os.path.join(os.path.dirname(os.path.abspath(__file__)), "golden.json")


def git(*args):
    return subprocess.run(["git", "-C", CHECKOUT, *args], check=True, capture_output=True).stdout


def extract():
    dest = tempfile.mkdtemp()
    with tarfile.open(fileobj=io.BytesIO(git("archive", PIN, "scripts"))) as tar:
        tar.extractall(dest, filter="data")
    return os.path.join(dest, "scripts")


def source(names):
    rev = lambda spec: git("rev-parse", spec).decode().strip()
    commit = rev(PIN + "^{commit}")
    assert commit == PIN, commit
    return {"repo": "architect", "commit": commit, "scripts_tree": rev(commit + ":scripts"),
            "scripts": {n: rev(f"{commit}:scripts/{n}") for n in sorted(names)}}


SRC = extract()

# Recorded input. `fake_tmux` is a POSIX sh stand-in for tmux whose state lives in files under __DIR__.
CASE = json.loads(r"""{
 "mode": "appear_turn",
 "input": "",
 "argv": [
  "tm-x",
  "%1",
  "a@example.com"
 ],
 "env": {
  "RC_ECHO_TRIES": "2",
  "RC_ECHO_SLEEP": "0",
  "USAGE_WAIT_TRIES": "2",
  "USAGE_WAIT_SLEEP": "0"
 },
 "ledger": null,
 "now": "2026-10-07T16:20:00Z"
}""")
FAKE_TMUX = r'''#!/bin/sh
D='__DIR__'
for a in "$@"; do printf '%s\037' "$a"; done >> "$D/log"
printf '\n' >> "$D/log"
[ "$1" = "-u" ] && shift
[ "$1" = "-S" ] && shift 2
verb=$1
shift
mode=$(cat "$D/mode")
R='────────────────────────────────────────'
[ "$mode" = dashes ] && R='--------------------'
case "$verb" in
capture-pane)
  [ "$mode" = missing ] && { echo "can't find pane: $2" >&2; exit 1; }
  [ "$mode" = hang ] && { echo "$$ $PPID" > "$D/pids"; exec sleep 30; }
  [ "$mode" = hang_shown ] && [ -e "$D/shown" ] && { echo "$$ $PPID" > "$D/pids"; exec sleep 30; }
  blk() {
    case "$mode" in
    full) printf '%s\n' '  Current session' '  100% used' '  Resets 4:50pm (America/New_York)' \
      '  Current week (all models)' '  100% used' '  Resets Oct 9 at 3am (America/New_York)' ;;
    garbled) printf '%s\n' '  Current session' '  ?? used' '  Resets soonish' ;;
    *) printf '%s\n' '  Current session' '  9% used' '  Resets 4:50pm (America/New_York)' \
      '  Current week (all models)' '  84% used' '  Resets Oct 9 at 3am (America/New_York)' ;;
    esac
  }
  case "$mode $*" in
  "appear_draft "*" -e"*) [ -e "$D/read1" ] && printf 'half a thought' > "$D/input"; : > "$D/read1" ;;
  "appear_turn "*" -J"*) [ -e "$D/cap1" ] && : > "$D/turn"; : > "$D/cap1" ;;
  esac
  case "$mode" in stale|stale_fresh) blk ;; esac
  if [ -e "$D/shown" ] && [ "$mode" != noresets ] && [ "$mode" != stale ]; then blk; fi
  [ "$mode" = busy_above ] && printf '  esc to interrupt\n'
  [ -e "$D/turn" ] && printf '  esc to interrupt\n'
  printf '%s\n' "$R"
  if [ -e "$D/suggestion" ]; then
    case " $* " in
    *" -e "*) printf '\342\235\257 \033[2mtry this\033[0m\n' ;;
    *) printf '\342\235\257 try this\n' ;;
    esac
  else
    printf '\342\235\257 %s\n' "$(cat "$D/input")"
  fi
  printf '%s\n' "$R"
  [ "$mode" = busy ] && printf 'esc to interrupt\n'
  ;;
send-keys)
  shift 2
  if [ "$1" = "-l" ]; then
    shift
    [ "$1" = "--" ] && shift
    rm -f "$D/suggestion"
    case "$mode" in
    deaf) ;;
    stutter) printf '%s%s' "$1" "$1" >> "$D/input" ;;
    *) printf '%s' "$1" >> "$D/input" ;;
    esac
  else
    case "$1" in
    Enter) [ "$(cat "$D/input")" = "/usage" ] && { : > "$D/input"; : > "$D/shown"; } ;;
    Escape) : > "$D/esc" ;;
    C-u) : > "$D/input" ;;
    esac
  fi
  ;;
esac
exit 0
'''
BOOT = '''import runpy, sys
from datetime import datetime
script = sys.argv[1]
sys.argv = sys.argv[1:]
if script.endswith("/usage.py"):
    import importlib.util
    spec = importlib.util.spec_from_file_location("usage", script)
    u = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(u)
    u.now_utc = lambda: datetime.fromisoformat(%r.replace("Z", "+00:00"))
    sys.exit(u.main())
runpy.run_path(script, run_name="__main__")
''' % CASE["now"]


def exe(path, body):
    with open(path, "w", encoding="utf-8") as f:
        f.write(body)
    os.chmod(path, 0o755)


def run_probe():
    """usage-probe.sh as the poller starts it, in an emptied environment: PATH holds the fake tmux, a no-op
    sleep, a fixed date and a python3 that fixes usage.py's clock; HOME and every usage path sit in `d`."""
    d = tempfile.mkdtemp()
    stub, st = os.path.join(d, "bin"), os.path.join(d, "tmux")
    os.makedirs(stub)
    os.makedirs(st)
    exe(os.path.join(stub, "tmux"), FAKE_TMUX.replace("__DIR__", st))
    exe(os.path.join(stub, "sleep"), "#!/bin/sh\nexit 0\n")
    exe(os.path.join(stub, "date"), "#!/bin/sh\necho %s\n" % CASE["now"])
    with open(os.path.join(d, "boot.py"), "w", encoding="utf-8") as f:
        f.write(BOOT)
    exe(os.path.join(stub, "python3"), '#!/bin/sh\nexec "%s" -B -I "%s" "$@"\n' % (sys.executable, os.path.join(d, "boot.py")))
    for fname, text in (("mode", CASE["mode"]), ("input", CASE["input"])):
        with open(os.path.join(st, fname), "w", encoding="utf-8") as f:
            f.write(text)
    if CASE["mode"] == "suggestion":
        open(os.path.join(st, "suggestion"), "w").close()
    ledger = os.path.join(d, "ledger.jsonl")
    if CASE["ledger"] is not None:
        with open(ledger, "w", encoding="utf-8", newline="") as f:
            f.write(CASE["ledger"])
    env = {"PATH": stub + ":/usr/bin:/bin", "HOME": d, "USAGE_LEDGER": ledger,
           "USAGE_CLAUDE_JSON": os.path.join(d, "claude.json"), "SUPERVISOR_INBOX_DIR": os.path.join(d, "inbox"),
           "USAGE_STATUSLINE_CACHE": os.path.join(d, "cache.json")}
    env.update({k: v.replace("<scratch>", d) for k, v in CASE["env"].items()})
    r = subprocess.run([os.path.join(SRC, "usage-probe.sh"), *CASE["argv"]], env=env, cwd=d,
                       capture_output=True, text=True, timeout=60)
    clean = lambda s: s.replace(d, "<scratch>").replace(SRC, "<scripts>")
    log = os.path.join(st, "log")
    calls = []
    if os.path.exists(log):
        with open(log, encoding="utf-8") as f:
            calls = [[clean(a) for a in line.rstrip("\n").split("\x1f")[:-1]] for line in f]
    led = None
    if os.path.exists(ledger):
        with open(ledger, encoding="utf-8", newline="") as f:
            led = f.read()
    return {"code": r.returncode, "stdout": clean(r.stdout), "stderr": clean(r.stderr), "calls": calls, "ledger": led}


python = run_probe()
golden = {"case": NAME, "kind": KIND, "python_source": PY_SOURCE,
          "source": source(["usage-probe.sh", "rc-lib.sh", "input-state.py", "usage.py"]),
          "input": dict(CASE, fake_tmux=FAKE_TMUX), "python": python}
with open(OUT, "w", encoding="utf-8", newline="\n") as f:
    json.dump(golden, f, indent=1, ensure_ascii=False)
    f.write("\n")
