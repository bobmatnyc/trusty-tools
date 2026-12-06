#!/usr/bin/env bash
#
# tutorial_sandbox_selftest.sh — fixtures for the tutorial sandbox runner.
#
# Why: the runner is the proof that a published tutorial step works. A runner
#   that runs a ```text block, ignores a platform marker, carries on past a
#   failing step, lets a step write outside its root, or prints a token would
#   pass a tutorial that does not work, or leak.
# What: runs scripts/tutorial_sandbox.py on the fixtures in
#   scripts/test-data/tutorial-sandbox/ in mac mode, with the default host
#   check on and --watch adding a scratch dir. It must pass with a live host
#   tm daemon running. No network, no install, no daemon.
#     shared-state         two ```bash steps share cd and an exported variable
#     default-host-check   the default watch list is in force and saw no change
#     text-not-run         a ```text block holding a command never runs
#     platform-mac         `On Linux:` skipped, `On macOS:` run in mac mode
#     plan-linux           --plan --platform linux: `On Linux:` run, `On macOS:` skip
#     summary-line         stdout is the one `Checked on tm n/a, macOS <ver> <arch>` line
#     root-removed         the temp root is gone after a run without --keep
#     fail-stops           step 2 exits 3: run exits 1, names step 2, step 3 not run
#     write-denied         a write outside the root fails and leaves no file
#     env-local-denied     a ".env.local" outside the root cannot be read
#     tm-state-denied      a write into the real ~/.trusty-mpm is refused by
#                          sandbox-exec (Operation not permitted), not only
#                          caught afterwards by the host check
#     mktemp-like-installer `mktemp || mktemp -t` and `mktemp -d || mktemp -d -t`,
#                          as install.sh calls them, succeed: macOS mktemp
#                          writes to the Darwin user temp dir, not $TMPDIR
#     redact               a --pass-env token and a step-exported secret never
#                          appear in the transcript
#     host-change-detected snapshot/diff flags an added and a changed path
#     refuse-*             linux mode outside a container, an unset --pass-env
#   On a host other than macOS only the plan and host-change cases run.
# Usage: ./scripts/tutorial_sandbox_selftest.sh
# Exit: 0 when every case matches; 1 otherwise, printing each mismatch.
# Test: this IS the test.

set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
RUNNER="${REPO_ROOT}/scripts/tutorial_sandbox.py"
FIX="${REPO_ROOT}/scripts/test-data/tutorial-sandbox"
# Under /tmp, never $TMPDIR: on macOS $TMPDIR is the Darwin user temp dir,
# which the sandbox profile lets steps write, so an escape test there proves nothing.
WORK="$(cd "$(mktemp -d /tmp/tutorial-sandbox-selftest.XXXXXX)" && pwd -P)"
trap 'rm -rf "$WORK"' EXIT

FAILURES=0
CASES=0

ok() { CASES=$((CASES + 1)); printf '  ok   %s\n' "$1"; }
bad() {
  CASES=$((CASES + 1)); FAILURES=$((FAILURES + 1))
  echo "  FAIL: $1"
  [ -n "${2:-}" ] && [ -f "$2" ] && sed 's/^/        /' "$2"
  return 0
}
# tj <transcript> <python expression over t>: true when the expression is truthy.
tj() {
  python3 -c 'import json,sys; t=json.load(open(sys.argv[1])); sys.exit(0 if eval(sys.argv[2]) else 1)' "$1" "$2"
}
# runit <name> [runner args...]: run the runner, keep stdout, stderr and exit code.
runit() {
  local name="$1"
  shift
  python3 "$RUNNER" "$@" >"$WORK/$name.stdout" 2>"$WORK/$name.stderr"
  echo $? >"$WORK/$name.rc"
}
rc() { cat "$WORK/$1.rc"; }

mkdir -p "$WORK/watched"

# ------------------------------------------------------------------ plan
python3 "$RUNNER" "$FIX/pass.md" --platform linux --plan >"$WORK/plan.out" 2>&1
if grep -q '^run step 3 line [0-9]* \[linux\]' "$WORK/plan.out" \
  && grep -q '^skip step 4 line [0-9]* \[mac\]' "$WORK/plan.out" \
  && [ "$(wc -l <"$WORK/plan.out" | tr -d ' ')" = 5 ]; then
  ok plan-linux
else
  bad plan-linux "$WORK/plan.out"
fi

# ------------------------------------------------------------------ host check
python3 - "$REPO_ROOT/scripts" "$WORK/hc" >"$WORK/hc.out" 2>&1 <<'PY'
import os, sys, time
sys.path.insert(0, sys.argv[1])
import tutorial_sandbox as ts
d = sys.argv[2]
os.makedirs(d)
open(os.path.join(d, "kept"), "w").write("a")
before = ts.snapshot([d], ts.real_home())
assert ts.diff_snapshots(before, ts.snapshot([d], ts.real_home())) == [], "no-op run flagged"
time.sleep(0.01)
open(os.path.join(d, "kept"), "w").write("ab")
open(os.path.join(d, "added"), "w").write("x")
changes = ts.diff_snapshots(before, ts.snapshot([d], ts.real_home()))
print(changes)
assert f"+ {d}/added" in changes and f"~ {d}/kept" in changes, changes
PY
HC_RC=$?
if [ "$HC_RC" -eq 0 ]; then ok host-change-detected; else bad host-change-detected "$WORK/hc.out"; fi

if [ "$(uname -s)" != Darwin ]; then
  echo "  skip mac-mode cases: not macOS"
  echo "tutorial_sandbox_selftest: ${CASES} cases, ${FAILURES} failures"
  [ "$FAILURES" -eq 0 ]
  exit $?
fi

# ------------------------------------------------------------------ passing run
runit pass "$FIX/pass.md" --platform mac --out "$WORK/pass" --watch "$WORK/watched"
T="$WORK/pass/transcript.json"
if [ "$(rc pass)" = 0 ] && tj "$T" 't["steps"][1]["output"] == "state carried: shared-state in demo-notes\n"'; then
  ok shared-state
else
  bad shared-state "$WORK/pass.stderr"
fi
if tj "$T" '"text-block-ran" not in t["steps"][4]["output"] and "projects" in t["steps"][4]["output"]'; then
  ok text-not-run
else
  bad text-not-run "$T"
fi
if tj "$T" 't["steps"][2]["status"] == "skipped-platform" and "mac-block-ran" in t["steps"][4]["output"] and "linux-block-ran" not in t["steps"][4]["output"]'; then
  ok platform-mac
else
  bad platform-mac "$T"
fi
if grep -Eq '^Checked on tm n/a, macOS [0-9.]+ (arm64|x86_64)$' "$WORK/pass.stdout" \
  && [ "$(wc -l <"$WORK/pass.stdout" | tr -d ' ')" = 1 ]; then
  ok summary-line
else
  bad summary-line "$WORK/pass.stdout"
fi
ROOT="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["root"])' "$T")"
case "$ROOT" in
  /private/tmp/tutorial-sandbox.*) if [ ! -e "$ROOT" ]; then ok root-removed; else bad root-removed; fi ;;
  *) bad "root-removed: unexpected root path $ROOT" ;;
esac
if tj "$T" '"~/.trusty-mpm/config.toml" in t["host_check"]["watched"] and "~/.cargo/bin" in t["host_check"]["watched"] and t["host_check"]["changed_count"] == 0'; then
  ok default-host-check
else
  bad default-host-check "$T"
fi

# ------------------------------------------------------------------ failing run
runit fail "$FIX/fail.md" --platform mac --out "$WORK/fail" --watch "$WORK/watched"
T="$WORK/fail/transcript.json"
if [ "$(rc fail)" = 1 ] && grep -q "^FAIL: step 2 (line 18, '2. Fail') exited 3" "$WORK/fail.stderr" \
  && tj "$T" 't["failed_step"] == {"index": 2, "heading": "2. Fail", "exit_code": 3} and t["steps"][2]["status"] == "not-run" and t["steps"][1]["output"] == "before-the-failure\n"'; then
  ok fail-stops
else
  bad fail-stops "$WORK/fail.stderr"
fi

# ------------------------------------------------------------------ escape attempts
printf 'selftest-envlocal-value\n' >"$WORK/watched/.env.local"
TS_SELFTEST_OUTSIDE="$WORK/watched" runit escape "$FIX/escape.md" --platform mac \
  --out "$WORK/escape" --watch "$WORK/watched" --pass-env TS_SELFTEST_OUTSIDE
T="$WORK/escape/transcript.json"
if [ "$(rc escape)" = 1 ] && [ ! -e "$WORK/watched/escaped" ] \
  && tj "$T" 't["failed_step"]["index"] == 2 and "Operation not permitted" in t["steps"][1]["output"] and t["host_check"]["changed"] == []'; then
  ok write-denied
else
  bad write-denied "$WORK/escape.stderr"
fi
if tj "$T" '"selftest-envlocal-value" not in json.dumps(t) and "Operation not permitted" in t["steps"][0]["output"]'; then
  ok env-local-denied
else
  bad env-local-denied "$T"
fi

# ------------------------------------------------------------------ real tm state folder
PROBE="$HOME/.trusty-mpm/tutorial-sandbox-selftest-probe"
if [ ! -d "$HOME/.trusty-mpm" ]; then
  echo "  skip tm-state-denied: no ~/.trusty-mpm on this host"
else
  TS_SELFTEST_REAL_HOME="$HOME" runit tmstate "$FIX/daemon-state.md" --platform mac \
    --out "$WORK/tmstate" --watch "$WORK/watched" --pass-env TS_SELFTEST_REAL_HOME
  T="$WORK/tmstate/transcript.json"
  if [ "$(rc tmstate)" = 1 ] && [ ! -e "$PROBE" ] \
    && tj "$T" 't["failed_step"]["index"] == 1 and "Operation not permitted" in t["steps"][0]["output"]'; then
    ok tm-state-denied
  else
    bad tm-state-denied "$WORK/tmstate.stderr"
    # Only reached if the sandbox let the write through: remove the probe it made.
    [ -e "$PROBE" ] && rm -f "$PROBE"
  fi
fi

# ------------------------------------------------------------------ installer-style mktemp
runit mktemp "$FIX/mktemp.md" --platform mac --out "$WORK/mktemp" --watch "$WORK/watched"
if [ "$(rc mktemp)" = 0 ] && tj "$WORK/mktemp/transcript.json" 't["steps"][0]["output"] == "made-temp-file-and-folder\n"'; then
  ok mktemp-like-installer
else
  bad mktemp-like-installer "$WORK/mktemp/transcript.json"
fi

# ------------------------------------------------------------------ redaction
FAKE_API_TOKEN=fake-token-abc123 runit redact "$FIX/redact.md" --platform mac \
  --out "$WORK/redact" --watch "$WORK/watched" --pass-env FAKE_API_TOKEN
T="$WORK/redact/transcript.json"
if [ "$(rc redact)" = 0 ] && ! grep -q 'fake-token-abc123\|late-secret-value-123' "$T" \
  && grep -q 'REDACTED:FAKE_API_TOKEN' "$T" && grep -q 'REDACTED:LATE_SECRET' "$T"; then
  ok redact
else
  bad redact "$T"
fi

# ------------------------------------------------------------------ refusals
runit linux "$FIX/pass.md" --platform linux --out "$WORK/linux"
if [ "$(rc linux)" = 2 ] && grep -q 'runs on Linux only' "$WORK/linux.stderr"; then
  ok refuse-linux-on-mac
else
  bad refuse-linux-on-mac "$WORK/linux.stderr"
fi
runit unset "$FIX/pass.md" --platform mac --out "$WORK/unset" --pass-env TS_SELFTEST_NOT_SET
if [ "$(rc unset)" = 2 ] && grep -q 'TS_SELFTEST_NOT_SET: not a set environment variable' "$WORK/unset.stderr"; then
  ok refuse-unset-pass-env
else
  bad refuse-unset-pass-env "$WORK/unset.stderr"
fi

echo "tutorial_sandbox_selftest: ${CASES} cases, ${FAILURES} failures"
[ "$FAILURES" -eq 0 ]
