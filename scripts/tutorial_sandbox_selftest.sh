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
#     redact-pass-env-any-name  a --pass-env GH_PAT value is redacted although
#                          its name is not secret-shaped
#     redact-before-truncate  a value echoed across the --max-output cut leaves
#                          no 8-character piece of itself behind
#     keep-no-env-dump     a --keep root holds no unredacted value
#     no-summary-on-fail   a failing run prints no `Checked on` line
#     expect-exit-parse    `<!-- tutorial-exit: N[,M] -->` above a ```bash fence
#                          (or above its `On macOS:` line) is read; an orphan or
#                          malformed one is refused; one inside a ```text body is not
#     plan-expect-exit     --plan prints each step's expected exit
#     expect-exit-match    a step declared 1 that exits 1 passes and the session
#                          carries on; transcript records expected and actual
#     expect-exit-redact   a secret a declared step exports is still redacted
#     expect-exit-state    a declared step's cd and exported variable carry to
#                          the next step, as an undeclared step's do
#     expect-exit-mismatch a step declared 1 that exits 0 fails, records both
#     expect-exit-undeclared  an undeclared step exiting 3 fails, expected_exit null
#     plan-skip            --plan lists a `<!-- tutorial-skip: <reason> -->` fence
#                          (also one above an `On macOS:` line) as skip, with its reason
#     skip-exit-both-refused  a fence with both tutorial-skip and tutorial-exit is
#                          refused (exit 2), in either order; so is a skip with no
#                          reason or above no ```bash fence
#     skip-not-run         a skipped fence's file, variable and `exit 7` never
#                          happen; the run passes, skipped steps uncounted
#     plan-setup           --plan labels a `<!-- tutorial-setup: <reason> -->` fence
#                          setup, with its reason; one that also carries
#                          tutorial-exit shows the declared exit
#     setup-skip-refused   a fence with both tutorial-setup and tutorial-skip is
#                          refused (exit 2), in either order
#     setup-runs           setup fences run and count; the transcript labels them
#                          kind "setup" with setup_reason; their file and variable
#                          carry to the next step; setup+exit 1 passes
#     step-timeout         a hung step is status "timeout", not a wrong exit
#     step-timeout-daemon-leftover  a step times out while a daemon in its own
#                          session holds the root: it is named in leftover_processes
#                          and the run exits 1
#     fence-indented-run   fences indented 2-3 spaces run, body de-indented
#     fence-*-refused      ```bash{1}, ```bash title=x and a 4-space ```bash
#                          fence are refused (exit 2), never skipped
#     zero-steps-refused   a tutorial with no step for the platform exits 2
#     bg-child-killed      a background child that ignores TERM is KILLed
#     keychain-denied      `security list-keychains` and find-generic-password
#                          cannot reach securityd; launchctl cannot run; the
#                          sandbox denies job-creation
#     root-not-ephemeral   tm's is_ephemeral_build_path rule, read from
#                          bin_resolve.rs, does not flag a tm under the root
#     root-under-users-shared  the mac-mode root is /Users/Shared/.tsb/t.XXXXXXXX
#                          and .tsb is a 0700 directory this user owns
#     sandbox-parent-private  a symlinked or foreign-owned parent is refused
#     long-home-runs       a /Users/<30-char name> home still runs: the root
#                          does not sit under the user's home on macOS
#     home-fits-socket-limit  the trusty-analyze socket path under the run's
#                          HOME is at most 95 bytes (104 less NUL and margin)
#     long-root-refused    a root too long for that socket exits 2 with one
#                          message naming the path and byte counts; no step runs
#     startup-cleanup      a session that fails to start leaves no root
#     lsof-fails-closed    a missing or hanging lsof fails the run
#     host-change-detected snapshot/diff flags an added and a changed path
#     set-env-*            --set-env TRUSTY_YES=1 reaches the step, is listed in
#                          the transcript and is not redacted
#     refuse-*             linux mode outside a container, an unset or short
#                          --pass-env, a --set-env that conflicts with --pass-env,
#                          names a secret, or is malformed, and a --set-env or
#                          --pass-env NAME the sandbox sets itself (one line, exit 2)
#     socket-budget-paths  the HOME that overflowed sun_path on Linux is refused;
#                          ~/.tsb/t.XXXXXXXX/h (Linux) and /Users/Shared/.tsb/t.XXXXXXXX/h
#                          (macOS, 94-byte socket path) fit
#   On a host other than macOS only the plan, host-change and socket-budget cases run.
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
# tjv <transcript> <python expression over t>: print the expression's value.
tjv() {
  python3 -c 'import json,sys; t=json.load(open(sys.argv[1])); print(eval(sys.argv[2]))' "$1" "$2"
}
rc() { cat "$WORK/$1.rc"; }
# The password-database home, physical path: a transcript records host paths as ~/..., never this.
REALHOME="$(python3 -c 'import os,pwd; print(os.path.realpath(pwd.getpwuid(os.getuid()).pw_dir))')"
# The parent of every mac-mode sandbox root (/Users/Shared/.tsb; ~/.tsb on Linux).
SBPARENT=/Users/Shared/.tsb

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

# ------------------------------------------------------------------ socket budget (any host)
# The old layout, which overflowed sun_path in a Linux container, is refused
# (shown for a placeholder /home/user); ~/.tsb/t.XXXXXXXX/h fits there, and
# /Users/Shared/.tsb/t.XXXXXXXX/h gives a 94-byte macOS socket path whatever
# the user's home.
python3 -c '
import sys; sys.path.insert(0, sys.argv[1]); import tutorial_steps as s
old = s.socket_budget_error("/home/user/.tutorial-sandbox/tutorial-sandbox.abcdefgh/home", "linux")
print(old)
assert old and "trusty-analyze.sock is 107 bytes, over the 99-byte budget" in old, old
mac_home = "/Users/Shared/.tsb/t.abcdefgh/h"
for home, plat in (("/home/user/.tsb/t.abcdefgh/h", "linux"), (mac_home, "mac")):
    assert s.socket_budget_error(home, plat) is None, (home, plat)
mac = s.longest_socket(mac_home, "mac")
assert len(mac) == 94, (mac, len(mac))
' "$REPO_ROOT/scripts/lib" >"$WORK/budget.out" 2>&1
if [ $? -eq 0 ]; then ok socket-budget-paths; else bad socket-budget-paths "$WORK/budget.out"; fi

# ------------------------------------------------------------------ sandbox parent (any host)
# The parent must be a real directory this user owns; it is left 0700.
# A symlink is refused, never followed; a root-owned temp dir stands in for a
# folder another user owns (skipped when the selftest runs as root).
ln -s "$WORK/watched" "$WORK/parent-link"
mkdir -m 0755 "$WORK/parent-own"
python3 -c '
import os, sys; sys.path.insert(0, sys.argv[1]); import tutorial_steps as s
from pathlib import Path
work = Path(sys.argv[2])
link = s.private_dir(work / "parent-link")
print(link)
assert link and "is not a directory" in link, link
assert s.private_dir(work / "parent-own") is None and (work / "parent-own").stat().st_mode & 0o777 == 0o700
assert s.private_dir(work / "parent-new") is None and (work / "parent-new").stat().st_mode & 0o777 == 0o700
real_lstat = os.lstat
def denied(p):
    raise PermissionError(13, "Permission denied", str(p))
os.lstat = denied
try:
    failed = s.private_dir(work / "parent-own")
finally:
    os.lstat = real_lstat
print(failed)
assert failed and failed.startswith("cannot use the sandbox parent") and "\n" not in failed, failed
if os.getuid() != 0:
    other = s.private_dir(Path(os.path.realpath("/tmp")))
    print(other)
    assert other and "is owned by uid 0, not this user" in other, other
' "$REPO_ROOT/scripts/lib" "$WORK" >"$WORK/parent.out" 2>&1
if [ $? -eq 0 ]; then ok sandbox-parent-private; else bad sandbox-parent-private "$WORK/parent.out"; fi

# ------------------------------------------------------------------ expected exit: markup (any host)
python3 -c '
import sys; sys.path.insert(0, sys.argv[1]); import tutorial_steps as s
fence = chr(96) * 3
doc = "## A\n\n<!-- tutorial-exit: 1 -->\n" + fence + "bash\nfalse\n" + fence + "\n\n" \
    + "On macOS:\n\n<!--tutorial-exit:0, 75-->\n\n" + fence + "bash\ntrue\n" + fence + "\n" \
    + fence + "text\n<!-- tutorial-exit: 9 -->\n" + fence + "\n" + fence + "bash\ntrue\n" + fence + "\n"
got = [(b.expect_exit, b.platform) for b in s.parse_blocks(doc)]
print(got)
assert got == [((1,), None), ((0, 75), "mac"), (None, None)], got
bad = {"orphan-prose": "<!-- tutorial-exit: 1 -->\nprose\n" + fence + "bash\ntrue\n" + fence + "\n",
       "orphan-text": "<!-- tutorial-exit: 1 -->\n" + fence + "text\nx\n" + fence + "\n",
       "orphan-end": "## A\n\n<!-- tutorial-exit: 1 -->\n",
       "malformed": "<!-- tutorial-exit: one -->\n" + fence + "bash\ntrue\n" + fence + "\n",
       "over-255": "<!-- tutorial-exit: 256 -->\n" + fence + "bash\ntrue\n" + fence + "\n"}
for name, text in bad.items():
    try:
        s.parse_blocks(text)
    except s.FenceError as exc:
        print(name, exc)
        continue
    raise AssertionError(name + ": not refused")
' "$REPO_ROOT/scripts/lib" >"$WORK/expect-parse.out" 2>&1
if [ $? -eq 0 ]; then ok expect-exit-parse; else bad expect-exit-parse "$WORK/expect-parse.out"; fi
python3 "$RUNNER" "$FIX/expect-exit.md" --platform mac --plan >"$WORK/plan-expect.out" 2>&1
if grep -q '^run step 1 line 13 \[all\] exit 1 1\. Exit 1 as Declared$' "$WORK/plan-expect.out" \
  && grep -q '^run step 2 line 25 \[mac\] exit 0,75 ' "$WORK/plan-expect.out" \
  && grep -q '^run step 3 line 32 \[all\] exit 0 ' "$WORK/plan-expect.out"; then
  ok plan-expect-exit
else
  bad plan-expect-exit "$WORK/plan-expect.out"
fi

# ------------------------------------------------------------------ tutorial-skip: markup (any host)
python3 "$RUNNER" "$FIX/skip.md" --platform linux --plan >"$WORK/plan-skip.out" 2>&1
if grep -q '^run step 1 line 12 \[all\] exit 0 1\. Run Before the Hand-Run Step$' "$WORK/plan-skip.out" \
  && grep -q '^skip step 2 line 19 \[all\] skipped (hand-run on macOS, transcript below) 2\. Hand-Run Step$' "$WORK/plan-skip.out" \
  && grep -q '^skip step 3 line 28 \[mac\] skipped (live session) ' "$WORK/plan-skip.out" \
  && grep -q '^run step 4 line 34 \[all\] exit 0 ' "$WORK/plan-skip.out" \
  && [ "$(wc -l <"$WORK/plan-skip.out" | tr -d ' ')" = 4 ]; then
  ok plan-skip
else
  bad plan-skip "$WORK/plan-skip.out"
fi
# One rule: a fence carrying both markers is refused, in either order. A
# tutorial-skip with no reason, or above no ```bash fence, is refused too.
python3 -c '
import sys; sys.path.insert(0, sys.argv[1]); import tutorial_steps as s
fence = chr(96) * 3
body = fence + "bash\ntrue\n" + fence + "\n"
both = "both tutorial-exit and tutorial-skip"
bad = {"skip-then-exit": ("<!-- tutorial-skip: by hand -->\n<!-- tutorial-exit: 1 -->\n" + body, both),
       "exit-then-skip": ("<!-- tutorial-exit: 1 -->\n\n<!-- tutorial-skip: by hand -->\n" + body, both),
       "no-reason": ("<!-- tutorial-skip: -->\n" + body, "non-empty reason"),
       "orphan-skip": ("<!-- tutorial-skip: by hand -->\nprose\n" + body, "tutorial-skip comment not")}
for name, (text, want) in bad.items():
    try:
        s.parse_blocks(text)
    except s.FenceError as exc:
        print(name, exc)
        assert want in str(exc), (name, str(exc))
        continue
    raise AssertionError(name + ": not refused")
' "$REPO_ROOT/scripts/lib" >"$WORK/skip-parse.out" 2>&1
SKIP_PARSE=$?
printf '%s\n' '<!-- tutorial-skip: by hand -->' '<!-- tutorial-exit: 1 -->' '```bash' 'true' '```' >"$WORK/both.md"
python3 "$RUNNER" "$WORK/both.md" --platform linux --plan >"$WORK/both.out" 2>&1
BOTH_RC=$?
if [ "$SKIP_PARSE" -eq 0 ] && [ "$BOTH_RC" -eq 2 ] \
  && grep -q 'refused: .*line 2: a fence carries both tutorial-exit and tutorial-skip' "$WORK/both.out"; then
  ok skip-exit-both-refused
else
  cat "$WORK/both.out" >>"$WORK/skip-parse.out"
  bad skip-exit-both-refused "$WORK/skip-parse.out"
fi

# ------------------------------------------------------------------ tutorial-setup: markup (any host)
python3 "$RUNNER" "$FIX/setup.md" --platform linux --plan >"$WORK/plan-setup.out" 2>&1
if grep -q '^skip step 1 line 13 \[all\] skipped (live session) 1\. Hand-Run Step$' "$WORK/plan-setup.out" \
  && grep -q '^setup step 2 line 18 \[all\] exit 0 (stand-in for step 1) 1\. Hand-Run Step$' "$WORK/plan-setup.out" \
  && grep -q '^setup step 3 line 25 \[all\] exit 1 (stand-in that exits 1) ' "$WORK/plan-setup.out" \
  && grep -q '^run step 4 line 31 \[all\] exit 0 2\. Uses the Setup$' "$WORK/plan-setup.out" \
  && [ "$(wc -l <"$WORK/plan-setup.out" | tr -d ' ')" = 4 ]; then
  ok plan-setup
else
  bad plan-setup "$WORK/plan-setup.out"
fi
# A setup step runs and a skipped step never does: one fence cannot be both.
setup_ok=1
: >"$WORK/setup-skip.all"
for order in setup-skip skip-setup; do
  if [ "$order" = setup-skip ]; then
    printf '%s\n' '<!-- tutorial-setup: stand-in -->' '<!-- tutorial-skip: by hand -->' '```bash' 'true' '```' >"$WORK/$order.md"
  else
    printf '%s\n' '<!-- tutorial-skip: by hand -->' '' '<!-- tutorial-setup: stand-in -->' '```bash' 'true' '```' >"$WORK/$order.md"
  fi
  python3 "$RUNNER" "$WORK/$order.md" --platform linux --plan >"$WORK/$order.out" 2>&1
  r=$?
  { echo "[$order] rc $r"; cat "$WORK/$order.out"; } >>"$WORK/setup-skip.all"
  if [ "$r" -ne 2 ] || ! grep -q 'refused: .*a fence carries both tutorial-setup and tutorial-skip' "$WORK/$order.out"; then
    setup_ok=0
  fi
done
if [ "$setup_ok" = 1 ]; then
  ok setup-skip-refused
else
  bad setup-skip-refused "$WORK/setup-skip.all"
fi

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
if ! grep -qF "$REALHOME" "$T" && tj "$T" 't["root"].startswith("/Users/Shared/.tsb/t.")'; then
  ok transcript-no-home-path
else
  bad "transcript-no-home-path: $REALHOME found, or root not under /Users/Shared/.tsb" "$T"
fi
ROOT="$(tjv "$T" 't["root"]')"
ROOT="${ROOT/#\~/$REALHOME}"
if [ -n "$ROOT" ] && [ ! -e "$ROOT" ]; then ok root-removed; else bad "root-removed: $ROOT"; fi
# tm's is_ephemeral_build_path (crates/trusty-common/src/bin_resolve.rs,
# called by crates/trusty-mpm/src/core/standalone/hooks/mod.rs) must not call a
# tm installed under the root temporary. SYSTEM_TEMP_ROOTS (component prefixes)
# and EPHEMERAL_PATH_SEGMENTS (substrings) are read from that source.
python3 - "$REPO_ROOT/crates/trusty-common/src/bin_resolve.rs" "$ROOT" >"$WORK/eph.out" 2>&1 <<'PY'
import re, sys
from pathlib import PurePosixPath as P
src, root = open(sys.argv[1]).read(), sys.argv[2]
def consts(name):
    body = re.search(r"const " + name + r": &\[&str\] = &\[(.*?)\];", src, re.S).group(1)
    return re.findall(r'"([^"]+)"', body)
temp, segs = consts("SYSTEM_TEMP_ROOTS"), consts("EPHEMERAL_PATH_SEGMENTS")
tm = P(root) / "h/.cargo/bin/tm"
hits = [t for t in temp if tm.is_relative_to(t)] + [s for s in segs if s in str(tm)]
hits += [c for c in tm.parts if c == "target" or c.startswith("target-")]
print(tm, "temp roots", temp, "segments", segs, "hits", hits)
sys.exit(1 if hits or not temp or not segs else 0)
PY
if [ $? -eq 0 ]; then ok root-not-ephemeral; else bad root-not-ephemeral "$WORK/eph.out"; fi
# The macOS root is /Users/Shared/.tsb/t.XXXXXXXX, never under the
# user's home, and its parent is a 0700 directory this user owns.
PARENT_OK="$(python3 -c 'import os,sys; st=os.lstat(sys.argv[1]); print(int(st.st_uid == os.getuid() and st.st_mode & 0o7777 == 0o700 and not os.path.islink(sys.argv[1])))' "$SBPARENT" 2>&1)"
case "$ROOT" in
  "$SBPARENT"/t.????????)
    if [ "$PARENT_OK" = 1 ]; then ok root-under-users-shared; else bad "root-under-users-shared: $SBPARENT is not a 0700 own-user directory ($PARENT_OK)"; fi ;;
  *) bad "root-under-users-shared: unexpected root path $ROOT" ;;
esac
if tj "$T" '"~/.trusty-mpm/config.toml" in t["host_check"]["watched"] and "~/.cargo/bin" in t["host_check"]["watched"] and t["host_check"]["changed_count"] == 0'; then # path-literal: allow (assertion string)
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
if [ "$(rc fail)" = 1 ] && [ ! -s "$WORK/fail.stdout" ] && grep -q '^NOT CHECKED: 1 of 3' "$WORK/fail.stderr"; then
  ok no-summary-on-fail
else
  bad no-summary-on-fail "$WORK/fail.stdout"
fi
if tj "$T" 't["steps"][1]["expected_exit"] is None and t["steps"][1]["status"] == "fail" and t["steps"][1]["exit_code"] == 3'; then
  ok expect-exit-undeclared
else
  bad expect-exit-undeclared "$T"
fi

# ------------------------------------------------------------------ expected exit: runs
runit expect "$FIX/expect-exit.md" --platform mac --out "$WORK/expect" --watch "$WORK/watched"
T="$WORK/expect/transcript.json"
if [ "$(rc expect)" = 0 ] && tj "$T" '(lambda s: s[0]["status"] == "pass" and s[0]["expected_exit"] == [1]
    and s[0]["exit_code"] == 1 and s[0]["output"] == "declared-ran\n" and s[1]["expected_exit"] == [0, 75]
    and s[1]["exit_code"] == 0 and s[2]["status"] == "pass")(t["steps"])'; then
  ok expect-exit-match
else
  bad expect-exit-match "$WORK/expect.stderr"
fi
if [ "$(rc expect)" = 0 ] \
  && tj "$T" 't["steps"][2]["output"] == "session-carried-on: declared-state in declared-dir\n"'; then
  ok expect-exit-state
else
  bad expect-exit-state "$T"
fi
if [ "$(rc expect)" = 0 ] && ! grep -q 'late-decl-secret-123' "$T" && grep -q 'REDACTED:LATE_DECL_SECRET' "$T"; then
  ok expect-exit-redact
else
  bad expect-exit-redact "$T"
fi
runit mismatch "$FIX/expect-exit-mismatch.md" --platform mac --out "$WORK/mismatch" --watch "$WORK/watched"
T="$WORK/mismatch/transcript.json"
if [ "$(rc mismatch)" = 1 ] \
  && grep -q "^FAIL: step 1 (line 13, '1. Declared 1, Exits 0') exited 0. expected exit 1, got 0$" "$WORK/mismatch.stderr" \
  && tj "$T" '(lambda s: s[0]["status"] == "fail" and s[0]["expected_exit"] == [1] and s[0]["exit_code"] == 0
    and s[0]["note"] == "expected exit 1, got 0" and s[1]["status"] == "not-run")(t["steps"])'; then
  ok expect-exit-mismatch
else
  bad expect-exit-mismatch "$WORK/mismatch.stderr"
fi
# tutorial-skip: the marked fences touch a file, export a variable and exit 7;
# none of that may happen, and the run passes with the skipped steps uncounted.
runit skip "$FIX/skip.md" --platform mac --out "$WORK/skip" --watch "$WORK/watched"
T="$WORK/skip/transcript.json"
if [ "$(rc skip)" = 0 ] && grep -Eq '^Checked on tm n/a, macOS ' "$WORK/skip.stdout" \
  && tj "$T" '(t["steps_expected"] == 2 and t["steps_passed"] == 2 and t["failed_step"] is None
    and (lambda s: [x["status"] for x in s] == ["pass", "skipped-marker", "skipped-marker", "pass"]
    and s[1]["skip_reason"] == "hand-run on macOS, transcript below" and s[2]["skip_reason"] == "live session"
    and s[1]["exit_code"] is None and s[1]["output"] == "" and s[3]["output"] == "skip-side-effect-absent\n")(t["steps"]))'; then
  ok skip-not-run
else
  bad skip-not-run "$WORK/skip.stderr"
fi
# tutorial-setup: the stand-ins run and count, are labelled setup, and their state carries.
runit setup "$FIX/setup.md" --platform mac --out "$WORK/setup" --watch "$WORK/watched"
T="$WORK/setup/transcript.json"
if [ "$(rc setup)" = 0 ] && grep -Eq '^Checked on tm n/a, macOS ' "$WORK/setup.stdout" \
  && tj "$T" '(t["steps_expected"] == 3 and t["steps_passed"] == 3
    and (lambda s: [x["status"] for x in s] == ["skipped-marker", "pass", "pass", "pass"]
    and [x["kind"] for x in s] == ["step", "setup", "setup", "step"]
    and s[1]["setup_reason"] == "stand-in for step 1" and s[3]["setup_reason"] is None
    and s[2]["expected_exit"] == [1] and s[2]["exit_code"] == 1
    and s[3]["output"] == "setup-state-carried\n")(t["steps"]))'; then
  ok setup-runs
else
  bad setup-runs "$WORK/setup.stderr"
fi
runit hang "$FIX/hang.md" --platform mac --out "$WORK/hang" --watch "$WORK/watched" --step-timeout 2
T="$WORK/hang/transcript.json"
if [ "$(rc hang)" = 1 ] && grep -q "^FAIL: step 1 (line 13, '1. Hang') timed out after 2s$" "$WORK/hang.stderr" \
  && tj "$T" 't["steps"][0]["status"] == "timeout" and t["steps"][0]["exit_code"] is None'; then
  ok step-timeout
else
  bad step-timeout "$WORK/hang.stderr"
fi
# #13267: a step times out while a detached daemon (own session, cwd under the
# root) runs; the process-group kill misses it, so teardown must name it.
DMARK="tsdaemon-selftest-$$-$RANDOM"
TS_SELFTEST_MARKER="$DMARK" runit dtime "$FIX/daemon-timeout.md" --platform mac \
  --out "$WORK/dtime" --watch "$WORK/watched" --pass-env TS_SELFTEST_MARKER --step-timeout 2
T="$WORK/dtime/transcript.json"
DPID="$(tjv "$T" 't["steps"][0]["output"].split()[-1]' 2>/dev/null || true)"
if [ "$(rc dtime)" = 1 ] && [ -n "$DPID" ] \
  && tj "$T" 't["steps"][1]["status"] == "timeout" and any(n.startswith("pid '"$DPID"' ") for n in t["leftover_processes"])'; then
  ok step-timeout-daemon-leftover
else
  bad "step-timeout-daemon-leftover: rc $(rc dtime), stub pid ${DPID:-unknown}" "$WORK/dtime.stderr"
fi
# Stop only the stub this case started, by pid, if teardown left it.
for pid in $(pgrep -f "$DMARK" || true); do kill -9 "$pid" 2>/dev/null; done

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
# The real tm state folder comes from the install resolver, against the real home.
MPM_DIR="$(HOME="$REALHOME" python3 -I "${REPO_ROOT}/scripts/lib/install_paths.py" \
  | awk -F'\t' '$1 == "config_dir" && $2 ~ /^\// { print $2 "/.trusty-mpm" }')" || MPM_DIR=""
if [ -z "$MPM_DIR" ]; then
  echo "tutorial_sandbox_selftest: cannot resolve the tm state folder via scripts/lib/install_paths.py" >&2
  exit 2
fi
PROBE="$MPM_DIR/tutorial-sandbox-selftest-probe"
if [ ! -d "$MPM_DIR" ]; then
  echo "  skip tm-state-denied: no tm state folder on this host"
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

# ------------------------------------------------------------------ socket-path budget
# macOS sun_path is 104 bytes with the NUL; the runner keeps an 8-byte
# margin, so the longest daemon socket under the sandbox HOME is at most 95.
runit sockpath "$FIX/socket-path.md" --platform mac --out "$WORK/sockpath" --watch "$WORK/watched"
SOCKLEN="$(tjv "$WORK/sockpath/transcript.json" 't["steps"][0]["output"].strip()' 2>/dev/null)"
if [ "$(rc sockpath)" = 0 ] && [ -n "$SOCKLEN" ] && [ "$SOCKLEN" -le 95 ]; then
  ok home-fits-socket-limit
else
  echo "trusty-analyze socket path: ${SOCKLEN:-unknown} bytes (budget 95)" >>"$WORK/sockpath.stderr"
  bad home-fits-socket-limit "$WORK/sockpath.stderr"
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

# ------------------------------------------------------------------ redaction: any name, before the cut, --keep
GH_PAT=pat-Qz7Wv3Lm2Rx8Kd4 FAKE_API_TOKEN=fake-token-abc123 runit rb "$FIX/redact-boundary.md" \
  --platform mac --out "$WORK/rb" --watch "$WORK/watched" --max-output 200 --keep \
  --pass-env GH_PAT --pass-env FAKE_API_TOKEN
T="$WORK/rb/transcript.json"
# no8 <file> <value>: true when no 8-character piece of value appears in file.
no8() {
  python3 -c 'import sys; t=open(sys.argv[1], errors="replace").read(); v=sys.argv[2]; sys.exit(1 if any(v[i:i+8] in t for i in range(len(v)-7)) else 0)' "$1" "$2"
}
if [ "$(rc rb)" = 0 ] && grep -q 'REDACTED:GH_PAT' "$T" && no8 "$T" pat-Qz7Wv3Lm2Rx8Kd4; then
  ok redact-pass-env-any-name
else
  bad redact-pass-env-any-name "$T"
fi
if [ "$(rc rb)" = 0 ] && tj "$T" 't["steps"][1]["output_truncated_bytes"] > 0' \
  && no8 "$T" fake-token-abc123 && no8 "$T" pat-Qz7Wv3Lm2Rx8Kd4; then
  ok redact-before-truncate
else
  bad redact-before-truncate "$T"
fi
KEPT="$(tjv "$T" 't["root"]')"
KEPT="${KEPT/#\~/$REALHOME}"
case "$KEPT" in
  "$SBPARENT"/t.*)
    if [ -d "$KEPT" ] && ! grep -rqa -e pat-Qz7Wv3Lm2Rx8Kd4 -e fake-token-abc123 "$KEPT"; then
      ok keep-no-env-dump
    else
      grep -rla -e pat-Qz7Wv3Lm2Rx8Kd4 -e fake-token-abc123 "$KEPT" >"$WORK/kept.hits" 2>&1
      bad keep-no-env-dump "$WORK/kept.hits"
    fi
    rm -rf -- "$KEPT" ;;
  *) bad "keep-no-env-dump: unexpected kept root $KEPT" ;;
esac

# ------------------------------------------------------------------ fences
runit indented "$FIX/indented.md" --platform mac --out "$WORK/indented" --watch "$WORK/watched"
T="$WORK/indented/transcript.json"
if [ "$(rc indented)" = 0 ] \
  && tj "$T" 't["steps"][0]["output"] == "heredoc-line\nindented-ok\n" and t["steps"][1]["output"] == "two-space-ok\n"'; then
  ok fence-indented-run
else
  bad fence-indented-run "$T"
fi
# fence_case <name> <opening fence line>: a one-fence tutorial must be refused.
fence_case() {
  printf '## 1. Step\n\n%s\necho fence-ran\n```\n' "$2" >"$WORK/$1.md"
  runit "$1" "$WORK/$1.md" --platform mac --out "$WORK/$1" --watch "$WORK/watched"
  if [ "$(rc "$1")" = 2 ] && grep -q 'refused: .*line 3' "$WORK/$1.stderr" && [ ! -s "$WORK/$1.stdout" ]; then
    ok "$1"
  else
    bad "$1" "$WORK/$1.stderr"
  fi
}
fence_case fence-brace-refused '```bash{1}'
fence_case fence-title-refused '```bash title=x'
fence_case fence-4space-refused '    ```bash'
runit none "$FIX/none.md" --platform mac --out "$WORK/none" --watch "$WORK/watched"
if [ "$(rc none)" = 2 ] && grep -q 'no ```bash step to run on --platform mac' "$WORK/none.stderr" \
  && [ ! -s "$WORK/none.stdout" ]; then
  ok zero-steps-refused
else
  bad zero-steps-refused "$WORK/none.stderr"
fi

# ------------------------------------------------------------------ process group
MARKER="tsbg-selftest-$$-$RANDOM"
TS_SELFTEST_MARKER="$MARKER" runit bg "$FIX/bg-child.md" --platform mac --out "$WORK/bg" \
  --watch "$WORK/watched" --pass-env TS_SELFTEST_MARKER
LEFT="$(pgrep -f "$MARKER" || true)"
if [ "$(rc bg)" = 0 ] && [ -z "$LEFT" ]; then
  ok bg-child-killed
else
  bad "bg-child-killed: rc $(rc bg), pids left: ${LEFT:-none}" "$WORK/bg.stderr"
  # Only reached on a regression: stop the children this run started, by pid.
  for pid in $LEFT; do kill -9 "$pid" 2>/dev/null; done
fi

# ------------------------------------------------------------------ Keychain and launchd
runit keychain "$FIX/keychain.md" --platform mac --out "$WORK/keychain" --watch "$WORK/watched"
T="$WORK/keychain/transcript.json"
if [ "$(rc keychain)" = 0 ] && tj "$T" '(lambda o: "keychain-list-reachable" not in o
    and "SecKeychainSearchCreateFromAttributes" in o and "find-generic-password-failed" in o
    and "launchctl-ran" not in o and "job-creation-denied" in o)(t["steps"][0]["output"])'; then
  ok keychain-denied
else
  bad keychain-denied "$T"
fi

# ------------------------------------------------------------------ startup failure and lsof
printf '#!/bin/sh\nexec sleep 5\n' >"$WORK/slow-lsof"
chmod +x "$WORK/slow-lsof"
# harness <case>: drive the runner in-process with one part replaced.
harness() {
  python3 - "$REPO_ROOT/scripts" "$FIX/pass.md" "$WORK" "$1" <<'PY'
import json, os, sys
sys.path.insert(0, sys.argv[1])
import tutorial_sandbox as ts
import tutorial_steps
fix, work, case = sys.argv[2], sys.argv[3], sys.argv[4]
made = []
real_make = ts.make_sandbox
def spy(*a, **k):
    sb = real_make(*a, **k)
    made.append(sb.root)
    return sb
ts.make_sandbox = spy
out = os.path.join(work, "h-" + case)
args = [fix, "--platform", "mac", "--out", out, "--watch", os.path.join(work, "watched")]
if case == "startup":
    def boom(sb):
        raise RuntimeError("selftest: the shell failed to start")
    ts.Session = boom
    try:
        rc = ts.main(args)
    except RuntimeError:
        rc = "raised"
    print("rc", rc, "roots", made)
    sys.exit(0 if made and not made[0].exists() else 1)
if case == "long-root":
    from pathlib import Path
    parent = Path(work) / ("long-root-" + "x" * 60)
    ts.sandbox_parent = lambda: parent
    rc = ts.main(args)
    left = sorted(os.listdir(parent)) if parent.is_dir() else []
    ran = os.path.exists(os.path.join(out, "transcript.json"))
    print("rc", rc, "left", left, "transcript", ran)
    sys.exit(0 if rc == 2 and not left and not ran else 1)
if case == "long-home":
    from pathlib import Path
    home = Path(work) / "Users" / ("u" * 30)  # a /Users/<30-char name> home, under $WORK
    home.mkdir(parents=True)
    ts.real_home = lambda: home
    rc = ts.main(args)
    print("rc", rc, "roots", made)
    sys.exit(0 if rc == 0 and made and made[0].parent == Path("/Users/Shared/.tsb")
             and not made[0].exists() else 1)
tutorial_steps.LSOF = "/nonexistent/lsof" if case == "lsof-missing" else os.path.join(work, "slow-lsof")
tutorial_steps.LSOF_TIMEOUT = 0.5
rc = ts.main(args)
notes = json.load(open(os.path.join(out, "transcript.json")))["leftover_processes"]
print("rc", rc, "notes", notes, "roots", made)
sys.exit(0 if rc == 1 and any("lsof" in n for n in notes) and not made[0].exists() else 1)
PY
}
if harness startup >"$WORK/h-startup.out" 2>&1; then ok startup-cleanup; else bad startup-cleanup "$WORK/h-startup.out"; fi
# A root whose HOME cannot hold the longest daemon socket is refused
# (exit 2, one message naming the path and the byte counts), no step runs.
LONG_RE='^tutorial_sandbox: refused: sandbox HOME is too long for a daemon socket: '
LONG_RE+="$WORK/long-root-x{60}/t\\.[^/]{8}/h/Library/Application Support/trusty-analyze/trusty-analyze\\.sock"
LONG_RE+=' is [0-9]+ bytes, over the 95-byte budget \(104-byte macOS sun_path, less the NUL and an 8-byte margin\)$'
if harness long-root >"$WORK/h-long.out" 2>&1 && grep -Eq "$LONG_RE" "$WORK/h-long.out" \
  && [ "$(grep -c 'refused:' "$WORK/h-long.out")" = 1 ]; then
  ok long-root-refused
else
  bad long-root-refused "$WORK/h-long.out"
fi
# On macOS the root is under /Users/Shared/.tsb, so a long user home still runs.
if harness long-home >"$WORK/h-home.out" 2>&1; then ok long-home-runs; else bad long-home-runs "$WORK/h-home.out"; fi
if harness lsof-missing >"$WORK/h-lm.out" 2>&1 && harness lsof-slow >"$WORK/h-ls.out" 2>&1; then
  ok lsof-fails-closed
else
  cat "$WORK/h-lm.out" "$WORK/h-ls.out" >"$WORK/h-lsof.out" 2>/dev/null
  bad lsof-fails-closed "$WORK/h-lsof.out"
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
TS_SELFTEST_SHORT=abc runit short "$FIX/pass.md" --platform mac --out "$WORK/short" --pass-env TS_SELFTEST_SHORT
if [ "$(rc short)" = 2 ] && grep -q 'TS_SELFTEST_SHORT: a value under 4 characters' "$WORK/short.stderr"; then
  ok refuse-short-pass-env
else
  bad refuse-short-pass-env "$WORK/short.stderr"
fi

# ------------------------------------------------------------------ --set-env: non-secret settings
runit setenv "$FIX/setenv.md" --platform mac --out "$WORK/setenv" --watch "$WORK/watched" \
  --set-env TRUSTY_YES=1
T="$WORK/setenv/transcript.json"
if [ "$(rc setenv)" = 0 ] && tj "$T" 't["steps"][0]["output"] == "1\n"'; then
  ok set-env-reaches-step
else
  bad set-env-reaches-step "$T"
fi
if [ "$(rc setenv)" = 0 ] && tj "$T" 't["settings"] == {"TRUSTY_YES": "1"} and "REDACTED" not in json.dumps(t)'; then
  ok set-env-not-redacted
else
  bad set-env-not-redacted "$T"
fi
FAKE_API_TOKEN=fake-token-abc123 runit seconf "$FIX/setenv.md" --platform mac --out "$WORK/seconf" \
  --pass-env FAKE_API_TOKEN --set-env FAKE_API_TOKEN=1
if [ "$(rc seconf)" = 2 ] && grep -q 'FAKE_API_TOKEN: also named by --pass-env' "$WORK/seconf.stderr" \
  && [ ! -e "$WORK/seconf/transcript.json" ]; then
  ok refuse-set-env-pass-env-conflict
else
  bad refuse-set-env-pass-env-conflict "$WORK/seconf.stderr"
fi
runit sesec "$FIX/setenv.md" --platform mac --out "$WORK/sesec" --set-env GH_TOKEN=1
if [ "$(rc sesec)" = 2 ] && grep -q 'GH_TOKEN: a secret-shaped name' "$WORK/sesec.stderr" \
  && [ ! -e "$WORK/sesec/transcript.json" ]; then
  ok refuse-set-env-secret-name
else
  bad refuse-set-env-secret-name "$WORK/sesec.stderr"
fi
bad_ok=1
for arg in NOEQUALS =1 1BAD=1 'BAD-NAME=1'; do
  runit semal "$FIX/setenv.md" --platform mac --out "$WORK/semal" --set-env "$arg"
  if [ "$(rc semal)" != 2 ] || ! grep -q 'expected NAME=VALUE' "$WORK/semal.stderr" \
    || [ -e "$WORK/semal/transcript.json" ]; then
    bad_ok=0
    cat "$WORK/semal.stderr" >&2
  fi
done
if [ "$bad_ok" = 1 ]; then
  ok refuse-set-env-malformed
else
  bad refuse-set-env-malformed "$WORK/semal.stderr"
fi
# A NAME the sandbox sets itself (HOME, TMUX_TMPDIR, TUTORIAL_TMUX_SOCKET, ...)
# cannot be overridden: an override moves HOME off the checked socket budget
# and hides tmux servers from teardown.
managed_ok=1
: >"$WORK/semanaged.all"
for arg in "--set-env HOME=$WORK/elsewhere" "--set-env TMUX_TMPDIR=$WORK/elsewhere" \
  "--pass-env TUTORIAL_TMUX_SOCKET"; do
  # shellcheck disable=SC2086  # $arg is two words on purpose
  TUTORIAL_TMUX_SOCKET=selftest-socket runit semanaged "$FIX/setenv.md" --platform mac \
    --out "$WORK/semanaged" --watch "$WORK/watched" $arg
  name="${arg#--* }"
  name="${name%%=*}"
  if [ "$(rc semanaged)" != 2 ] || [ "$(wc -l <"$WORK/semanaged.stderr" | tr -d ' ')" != 1 ] \
    || ! grep -q "^tutorial_sandbox: refused: --pass-env/--set-env $name: the sandbox sets" "$WORK/semanaged.stderr" \
    || [ -e "$WORK/semanaged/transcript.json" ]; then
    managed_ok=0
  fi
  { echo "[$arg] rc $(rc semanaged)"; cat "$WORK/semanaged.stderr"; } >>"$WORK/semanaged.all"
  rm -rf "$WORK/semanaged"
done
if [ "$managed_ok" = 1 ]; then
  ok refuse-sandbox-managed-name
else
  bad refuse-sandbox-managed-name "$WORK/semanaged.all"
fi

echo "tutorial_sandbox_selftest: ${CASES} cases, ${FAILURES} failures"
[ "$FAILURES" -eq 0 ]
