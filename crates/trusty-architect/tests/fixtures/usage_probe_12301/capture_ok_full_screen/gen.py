"""Records the Python golden for the usage-probe parity case `capture_ok_full_screen` (#12301).

Usage: python3 -I gen.py <architect checkout> [out.json]    (out.json defaults to golden.json beside gen.py)
Exports `scripts/` at the pinned Architect commit with `git archive` (the checkout is only read), runs the
Python on the recorded `input` below, and writes `input` and the Python result as `python`. No network, no
credential and no real tmux is used. The ledger, claude.json, statusline cache and inbox sit in a temp dir.
Every value is synthetic. Python source: usage.py:120-153 parse_usage_capture.
"""
import io
import json
import os
import subprocess
import sys
import tarfile
import tempfile

PIN = "3422ecff70b657b4796d5970f8b4a751b064106e"  # Architect scripts commit (#12301 usage-probe slice); never "HEAD"
NAME = "capture_ok_full_screen"
KIND = "capture"
PY_SOURCE = "usage.py:120-153 parse_usage_capture"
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

# Recorded input: the `/usage` capture text and when it was captured.
CASE = json.loads(r"""{
 "text": "Current session\n  9% used\n  Resets 4:50pm (America/New_York)\nCurrent week (all models)\n  84% used\n  Resets Oct 9 at 3am (America/New_York)\nCurrent week (Fable)\n  40% used\n  Resets Oct 9 at 3am (America/New_York)\n",
 "captured": "2026-10-07T16:20:00Z"
}""")

import importlib.util
from datetime import datetime, timezone

SCRATCH = tempfile.mkdtemp()
for k, v in (("USAGE_LEDGER", "ledger.jsonl"), ("USAGE_CLAUDE_JSON", "claude.json"),
             ("USAGE_STATUSLINE_CACHE", "cache.json"), ("SUPERVISOR_INBOX_DIR", "inbox")):
    os.environ[k] = os.path.join(SCRATCH, v)
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("usage", os.path.join(SRC, "usage.py"))
usage = importlib.util.module_from_spec(spec)
spec.loader.exec_module(usage)

captured = datetime.fromisoformat(CASE["captured"].replace("Z", "+00:00")).astimezone(timezone.utc)
try:
    python = {"ok": usage.parse_usage_capture(CASE["text"], captured)}
except Exception as e:
    python = {"raises": type(e).__name__}
golden = {"case": NAME, "kind": KIND, "python_source": PY_SOURCE, "source": source(["usage.py"]),
          "input": CASE, "python": python}
with open(OUT, "w", encoding="utf-8", newline="\n") as f:
    json.dump(golden, f, indent=1, ensure_ascii=False, sort_keys=True)
    f.write("\n")
