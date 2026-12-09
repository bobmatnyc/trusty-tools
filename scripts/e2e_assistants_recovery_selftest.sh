#!/usr/bin/env bash
#
# e2e_assistants_recovery_selftest.sh — self-test for
# scripts/e2e_assistants_recovery.sh (#12453).
#
# Why: the end-to-end script needs two built binaries to run, so CI and a
#   quick local check cannot run it. Its argument parsing and its refusals
#   (above all: never against the real home, never under a dot-env-local)
#   need no binary, and a regression there would let a live run touch real
#   state.
# What: runs the script with stub `--ta-bin` / `--console-bin` files (shell
#   scripts that only record that they ran) and checks each exit code and
#   message. Cases:
#     usage        no arguments, an unknown argument, a missing --console-bin
#                  each exit 2
#     binaries     a relative path and a non-executable file each refuse
#     bind         0.0.0.0, [::1] and a non-numeric port each refuse
#     real-home    a --dir that is the real home, and one whose home/ links
#                  to it, each refuse
#     dir          a missing --dir, a non-empty --dir and a path with a space
#                  each refuse
#     env-local    a dot-env-local file in an ancestor of --dir refuses
#     wait         a non-numeric E2E_WAIT_SECS refuses
#     no-leftover  a refusal after the script made its own /tmp/ta-e2e.*
#                  directory (the port already answers) removes it again
#     dry-run      valid arguments print the plan, exit 0, leave --dir empty
#                  and run neither stub
#     miss-*       the turn check (scripts/lib/e2e_assistants_checks.sh, the
#                  one the script calls after every turn) exits non-zero with
#                  a "FAIL: ... turn log is [got], expected [want]" line for
#                  a wrong turn, a missing turn, a swapped order and an absent
#                  log, and exits 0 for a matching log (the control)
#     commit-*     the evidence commit is --commit, else the revision in
#                  `ta --version` (-dirty kept), flagged MISMATCH when the
#                  checkout HEAD differs; HEAD only when the version has no
#                  revision; then the whole version line; "unknown" only
#                  with no source at all
#     bounded-*    a command past its limit is stopped (rc 124); a command
#                  that finishes keeps its own status and output
#     usage-commit --commit without a value exits 2; with a value it is accepted
#     live-ok      a full --local-model run against fake binaries passes; each
#                  config.toml names the model; every launched process has
#                  OLLAMA_HOST and no TCODE_MOCK_LLM
#     live-wrongN  a wrong answer to recall question N fails the run, no PASS
#
# Usage: ./scripts/e2e_assistants_recovery_selftest.sh
# Exit:  0 when every case behaves; 1 naming each case that does not.
# Refs #12453
# Portability: bash 3.2 (macOS) and bash 5 (Linux CI).

# #7812: re-exec under bash when started from zsh.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
TARGET="$SCRIPT_DIR/e2e_assistants_recovery.sh"
WORK="$(mktemp -d /tmp/tae2e.XXXXXX)"
WORK="$(cd "$WORK" && pwd -P)"
trap 'rm -rf "$WORK"' EXIT

FAILED=""
fail() {
  echo "FAIL: $1" >&2
  FAILED="$FAILED $1"
}

for name in ta console; do
  printf '#!/bin/sh\n: > "%s/%s.ran"\n' "$WORK" "$name" > "$WORK/$name"
  chmod +x "$WORK/$name"
done
TA="$WORK/ta"
CONSOLE="$WORK/console"
printf 'not executable\n' > "$WORK/plain"
# Port 1: nothing listens there, so the "already answers" probe passes.
BIND="127.0.0.1:1"

real_home() {
  case "$(uname -s)" in
    Darwin) dscl . -read "/Users/$(id -un)" NFSHomeDirectory 2>/dev/null | sed -n 's/^NFSHomeDirectory: //p' ;;
    *) getent passwd "$(id -u)" 2>/dev/null | cut -d: -f6 ;;
  esac
}

# expect NAME RC PATTERN ARGS...: the script exits RC and prints PATTERN.
expect() {
  local name="$1" want="$2" pattern="$3" rc=0
  shift 3
  "$TARGET" "$@" > "$WORK/$name.out" 2>&1 || rc=$?
  if [ "$rc" -ne "$want" ]; then
    fail "$name: exit $rc, expected $want: $(head -c 300 "$WORK/$name.out")"
  elif ! grep -q -- "$pattern" "$WORK/$name.out"; then
    fail "$name: output lacks '$pattern': $(head -c 300 "$WORK/$name.out")"
  else
    echo "ok: $name"
  fi
}

empty_dir() {
  mkdir -p "$WORK/$1"
  echo "$WORK/$1"
}

expect usage-none 2 "usage:"
expect usage-unknown 2 "unknown argument: --bogus" --ta-bin "$TA" --console-bin "$CONSOLE" --bogus
expect usage-missing 2 "are required" --ta-bin "$TA"

expect usage-commit 2 "usage:" --ta-bin "$TA" --console-bin "$CONSOLE" --commit

expect bin-relative 1 "not absolute" --ta-bin ta --console-bin "$CONSOLE" --bind "$BIND"
expect bin-not-exec 1 "not an executable" --ta-bin "$TA" --console-bin "$WORK/plain" --bind "$BIND"

expect bind-any 1 "must be 127.0.0.1" --ta-bin "$TA" --console-bin "$CONSOLE" --bind 0.0.0.0:17893
expect bind-v6 1 "must be 127.0.0.1" --ta-bin "$TA" --console-bin "$CONSOLE" --bind '[::1]:17893'
expect bind-port 1 "not a number" --ta-bin "$TA" --console-bin "$CONSOLE" --bind 127.0.0.1:http

REAL_HOME="$(real_home)"
if [ -n "$REAL_HOME" ] && [ -d "$REAL_HOME" ]; then
  expect real-home 1 "resolves to the real home" --ta-bin "$TA" --console-bin "$CONSOLE" --bind "$BIND" --dir "$REAL_HOME"
  LINKED="$(empty_dir linked)"
  ln -s "$REAL_HOME" "$LINKED/home"
  expect real-home-link 1 "<dir>/home resolves to the real home" --ta-bin "$TA" --console-bin "$CONSOLE" --bind "$BIND" --dir "$LINKED"
else
  fail "real-home: the password database names no home; the case cannot run"
fi

expect dir-missing 1 "not an existing directory" --ta-bin "$TA" --console-bin "$CONSOLE" --bind "$BIND" --dir "$WORK/absent"
FULL="$(empty_dir full)"
printf '{}\n' > "$FULL/leftover.jsonl"
expect dir-not-empty 1 "must be empty" --ta-bin "$TA" --console-bin "$CONSOLE" --bind "$BIND" --dir "$FULL"
SPACED="$(empty_dir 'has space')"
expect dir-space 1 "quote, backslash, space" --ta-bin "$TA" --console-bin "$CONSOLE" --bind "$BIND" --dir "$SPACED"

ENVF=".env"
mkdir -p "$WORK/envparent/sb"
printf 'X=1\n' > "$WORK/envparent/${ENVF}.local"
expect env-local 1 "would be loaded" --ta-bin "$TA" --console-bin "$CONSOLE" --bind "$BIND" --dir "$WORK/envparent/sb"

E2E_WAIT_SECS=abc expect wait-secs 1 "E2E_WAIT_SECS" --ta-bin "$TA" --console-bin "$CONSOLE" --bind "$BIND"

# no-leftover: a refusal after the script made its own /tmp/ta-e2e.* directory
# (here: the port already answers) must remove that directory again.
command -v python3 >/dev/null 2>&1 || fail "no-leftover: python3 is not on PATH; the case cannot run"
mkdir -p "$WORK/www"
BUSY_PORT="$(python3 -I -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1])')"
(cd "$WORK/www" && exec python3 -I -m http.server "$BUSY_PORT" --bind 127.0.0.1 > /dev/null 2>&1) &
SERVER_PID=$!
trap 'kill "$SERVER_PID" 2>/dev/null || true; rm -rf "$WORK"' EXIT
tries=0
until curl -q -s --noproxy '*' -o /dev/null "http://127.0.0.1:$BUSY_PORT/" || [ "$tries" -ge 50 ]; do
  sleep 0.1
  tries=$((tries + 1))
done
find /tmp -maxdepth 1 -name "ta-e2e.*" 2>/dev/null | sort > "$WORK/leftover.before" || true
expect no-leftover 1 "something already answers" --ta-bin "$TA" --console-bin "$CONSOLE" --bind "127.0.0.1:$BUSY_PORT"
find /tmp -maxdepth 1 -name "ta-e2e.*" 2>/dev/null | sort > "$WORK/leftover.after" || true
NEW_DIRS="$(comm -13 "$WORK/leftover.before" "$WORK/leftover.after" | tr '\n' ' ')"
[ -z "$NEW_DIRS" ] || fail "no-leftover: the refusal left $NEW_DIRS"

DRY="$(empty_dir dry)"
expect dry-run 0 "dry run; nothing created or started" --ta-bin "$TA" --console-bin "$CONSOLE" --bind "$BIND" --dir "$DRY" --dry-run
[ -z "$(ls -A "$DRY")" ] || fail "dry-run: --dir is no longer empty"
[ ! -e "$WORK/ta.ran" ] && [ ! -e "$WORK/console.ran" ] || fail "dry-run: a stub binary ran"
expect dry-run-commit 0 "dry run; nothing created or started" --ta-bin "$TA" --console-bin "$CONSOLE" --bind "$BIND" --dir "$DRY" --commit abc1234 --dry-run

# miss-*: the turn check must exit non-zero on any miss. Each case runs the
# real check function in a child bash, so its `exit 1` ends only the child.
CHECKS="$SCRIPT_DIR/lib/e2e_assistants_checks.sh"
turn_line() { printf '{"question":"%s","answer":"echo"}\n' "$1"; }
{ turn_line q1; turn_line q2; } > "$WORK/turns.jsonl"
# miss NAME RC PATTERN FILE EXPECTED...
miss() {
  local name="$1" want="$2" pattern="$3" file="$4" rc=0
  shift 4
  ME=selftest bash -c '. "$1"; shift; expect_turns "$@"' _ "$CHECKS" a "$file" "$@" > "$WORK/$name.out" 2>&1 || rc=$?
  if [ "$rc" -ne "$want" ]; then
    fail "$name: exit $rc, expected $want: $(head -c 300 "$WORK/$name.out")"
  elif [ -n "$pattern" ] && ! grep -q -- "$pattern" "$WORK/$name.out"; then
    fail "$name: output lacks '$pattern': $(head -c 300 "$WORK/$name.out")"
  else
    echo "ok: $name"
  fi
}
miss miss-control 0 "" "$WORK/turns.jsonl" q1 q2
miss miss-wrong 1 "FAIL: a turn log is \[q1 q2\], expected \[q1 q3\]" "$WORK/turns.jsonl" q1 q3
miss miss-missing 1 "FAIL: a turn log is \[q1 q2\], expected \[q1 q2 q3\]" "$WORK/turns.jsonl" q1 q2 q3
miss miss-order 1 "FAIL: a turn log is \[q1 q2\], expected \[q2 q1\]" "$WORK/turns.jsonl" q2 q1
miss miss-no-log 1 "FAIL: a turn log is \[\], expected \[q1\]" "$WORK/absent.jsonl" q1

# commit-*: the evidence commit, source by source.
commit_of() { bash -c '. "$1"; shift; resolve_commit "$@"' _ "$CHECKS" "$@"; }
VERSION_LINE="trusty-assistants v0.1.0 (4e94dce51, 2026-12-03T02:39:26+07:00)"
[ "$(commit_of abc123 "$WORK" "$VERSION_LINE")" = "abc123" ] || fail "commit-explicit: --commit did not win"
if git -C "$SCRIPT_DIR" rev-parse HEAD > "$WORK/head.sha" 2>/dev/null; then
  HEAD_SHA="$(cat "$WORK/head.sha")"
  [ "$(commit_of "" "$SCRIPT_DIR" "trusty-assistants v0.1.0")" = "$HEAD_SHA" ] || fail "commit-git: HEAD not used when the version has no revision"
  got="$(commit_of "" "$SCRIPT_DIR" "trusty-assistants v0.1.0 (1111111, 2026-12-03T02:39:26+07:00)")"
  case "$got" in
    "1111111 [MISMATCH:"*"$HEAD_SHA"*) ;;
    *) fail "commit-mismatch: got [$got], expected the binary revision, a MISMATCH flag and HEAD $HEAD_SHA" ;;
  esac
  got="$(commit_of "" "$SCRIPT_DIR" "trusty-assistants v0.1.0 (${HEAD_SHA%"${HEAD_SHA#???????}"}, 2026-12-03T02:39:26+07:00)")"
  [ "$got" = "${HEAD_SHA%"${HEAD_SHA#???????}"}" ] || fail "commit-match: got [$got], expected the bare binary revision"
  got="$(commit_of "" "$SCRIPT_DIR" "trusty-assistants v0.1.0 (1111111-dirty, 2026-12-03T02:39:26+07:00)")"
  case "$got" in
    "1111111-dirty [MISMATCH:"*) ;;
    *) fail "commit-dirty: got [$got], expected 1111111-dirty kept and flagged" ;;
  esac
fi
[ "$(commit_of "" "$WORK" "trusty-assistants v0.1.0 (4e94dce51-dirty, 2026-12-03T02:39:26+07:00)")" = "4e94dce51-dirty" ] || fail "commit-dirty-nogit: -dirty lost"
[ "$(commit_of "" "$WORK" "$VERSION_LINE")" = "4e94dce51" ] || fail "commit-version: not the ta --version revision"
[ "$(commit_of "" "$WORK" "trusty-assistants v0.1.0")" = "trusty-assistants v0.1.0" ] || fail "commit-version-whole: not the version line"
[ "$(commit_of "" "$WORK" "")" = "unknown" ] || fail "commit-none: not unknown with no source"
echo "ok: commit-*"

# bounded-*: a command past its limit is stopped and reported as 124; one that
# finishes returns its own status.
printf '#!/bin/sh\nexec sleep 30\n' > "$WORK/slow"
chmod +x "$WORK/slow"
bounded() { bash -c '. "$1"; shift; bounded_run "$@"; echo "rc=$?"' _ "$CHECKS" "$@"; }
start="$(date +%s)"
got="$(bounded 5 "$WORK/b.out" "$WORK/b.err" "$WORK/slow")"
elapsed=$(( $(date +%s) - start ))
[ "$got" = "rc=124" ] || fail "bounded-timeout: got [$got], expected rc=124"
[ "$elapsed" -lt 10 ] || fail "bounded-timeout: took ${elapsed}s, the 0.5s limit was not enforced"
got="$(bounded 50 "$WORK/b.out" "$WORK/b.err" sh -c 'echo hi; exit 3')"
[ "$got" = "rc=3" ] && [ "$(cat "$WORK/b.out")" = "hi" ] || fail "bounded-status: got [$got]"
echo "ok: bounded-*"

# The optional live mode must stay on the intended host and preserve the
# sandbox. Dry runs never contact a provider.
args=(--ta-bin "$TA" --console-bin "$CONSOLE" --bind "$BIND" --dir "$DRY" --dry-run)
expect bad-model 1 "expected local/MODEL" "${args[@]}" --local-model provider/model
OLLAMA_HOST=http://example.invalid:8080 expect bad-host 1 "expected loopback" "${args[@]}" --local-model local/test
OLLAMA_HOST=http://127.0.0.1:65536 expect bad-port 1 "port out of range" "${args[@]}" --local-model local/test
OLLAMA_HOST=http://127.0.0.1:8000 expect local-plan 0 "local model=local/test" "${args[@]}" --local-model local/test
[ ! -e "$WORK/ta.ran" ] && [ ! -e "$WORK/console.ran" ] || fail "local-plan: stub ran"

helper="$SCRIPT_DIR/assistants_recovery_local.py"
printf '%s\n' '{"answer":"amber"}' > "$WORK/http.json"
printf '%s\n' '{"id":1,"result":{}}' '{"id":2,"result":{"isError":false,"content":[{"type":"text","text":"violet"}]}}' > "$WORK/mcp.json"
python3 -I "$helper" http "$WORK/http.json" amber || fail "HTTP recall"
python3 -I "$helper" mcp "$WORK/mcp.json" violet || fail "MCP recall"
if python3 -I "$helper" http "$WORK/http.json" violet; then fail "HTTP accepted wrong fact"; fi
if python3 -I "$helper" mcp "$WORK/mcp.json" amber; then fail "MCP accepted wrong fact"; fi
# Use only synthetic inputs to exercise the subprocess environment boundary.
TCODE_MOCK_LLM=echo TRUSTY_LOCAL_API_KEY=fixture python3 -I "$helper" launch PATH=/usr/bin:/bin /bin/sh -c \
  '[ -z "${TCODE_MOCK_LLM+x}" ] && [ "$TRUSTY_LOCAL_API_KEY" = fixture ]' || fail "provider environment"

# A worker that holds its lease but never becomes ready must fail the run,
# release the FIFO, and exit. This needs no Unix socket or provider.
cat > "$WORK/unready-ta" <<'STUB'
#!/bin/sh
case "$1" in
  --version) echo fixture ;;
  ask-daemon)
    echo "$$" > "$TRUSTY_DATA_DIR_OVERRIDE/worker.pid"
    cat >/dev/null
    echo released > "$TRUSTY_DATA_DIR_OVERRIDE/worker.exit"
    ;;
  *) exit 2 ;;
esac
STUB
chmod +x "$WORK/unready-ta"
MID="$(empty_dir mid-run)"
E2E_WAIT_SECS=1 expect unready-worker 1 "made no socket" --ta-bin "$WORK/unready-ta" \
  --console-bin "$WORK/unready-ta" --dir "$MID" --bind "$BIND"
[ -f "$MID/data/worker.exit" ] || fail "unready worker never observed lease release"
[ ! -e "$MID/daemon.stdin" ] || fail "unready worker left its FIFO"
if [ -s "$MID/data/worker.pid" ] && kill -0 "$(cat "$MID/data/worker.pid")" 2>/dev/null; then
  fail "unready worker is still running"
fi

# #12453: run the whole script live in --local-model mode against a fake `ta`
# and console (loopback only; no model, no network, no real daemon). The fake
# model recalls a code only from its own instance's turn log and only when
# config.toml names a local model; FAKE_WRONG makes it lie for one question.
cat > "$WORK/fake.py" <<'FAKE'
import json, os, re, socket, sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
role, record, wrong, args = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4:]
data = os.path.join(os.environ.get("TRUSTY_DATA_DIR_OVERRIDE", "/nonexistent"), "trusty-agents")
def dump(obj): return json.dumps(obj, separators=(",", ":"))
def log(inst, line):
    with open(os.path.join(data, "trusty-agents-%s.log" % inst), "a") as f: f.write("fake-ta: %s\n" % line)
def turn(inst, q):
    home = os.path.join(os.environ["HOME"], "trusty-agents", inst)
    os.makedirs(os.path.join(home, "stores"), exist_ok=True)
    path = os.path.join(home, "stores", "ask-turns.jsonl")
    cold = not os.path.exists(os.path.join(data, "trusty-agents-%s.sock" % inst))
    if cold: log(inst, "serving %s as pid %d" % (inst, os.getpid()))
    seen = [json.loads(l)["question"] for l in open(path)] if os.path.exists(path) else []
    try: cfg = open(os.path.join(home, "config.toml")).read()
    except OSError: cfg = ""
    color = re.search(r"(amber|violet) code", q)
    if 'model = "local/' not in cfg: a = q
    elif q == wrong: a = "0000000000000000"
    elif q.startswith("Remember") or not color: a = "OK"
    else:
        codes = [m.group(1) for h in seen for m in [re.search(r"Remember the %s code (\w+)\." % color.group(1), h)] if m]
        a = codes[-1] if codes else "UNKNOWN"
    with open(path, "a") as f: f.write(dump({"question": q, "answer": a}) + "\n")
    if cold: log(inst, "pid %d exited (idle)" % os.getpid())
    return a
if role == "ta" and args and args[0] in ("ask-daemon", "mcp-serve", "ask"):
    with open(record, "a") as f:
        f.write("%s OLLAMA_HOST=%s TCODE_MOCK_LLM=%s\n" % (args[0], os.environ.get("OLLAMA_HOST", "-"), os.environ.get("TCODE_MOCK_LLM", "-")))
if args == ["--version"]: print("fake-%s v0.0.0" % role)
elif role == "ta" and args[0] == "ask-daemon":
    sock_path = os.path.join(data, "trusty-agents-%s.sock" % args[1])
    s = socket.socket(socket.AF_UNIX); s.bind(sock_path)
    log(args[1], "serving %s as pid %d" % (args[1], os.getpid()))
    print("ready", flush=True)
    sys.stdin.read()
    os.unlink(sock_path); log(args[1], "pid %d exited (idle)" % os.getpid())
elif role == "ta" and args[0] == "ask": print(turn(args[1], args[2]))
elif role == "ta" and args[0] == "mcp-serve":
    for line in sys.stdin:
        req = json.loads(line)
        if req.get("id") == 1: print(dump({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": "2024-11-05", "capabilities": {}}}))
        if req.get("id") == 2:
            p = req["params"]["arguments"]
            print(dump({"jsonrpc": "2.0", "id": 2, "result": {"content": [{"type": "text", "text": turn(p["instance"], p["question"])}], "isError": False}}))
elif role == "console" and args[:2] == ["serve", "--http"]:
    class H(BaseHTTPRequestHandler):
        def log_message(self, *a): pass
        def reply(self, body):
            raw = body.encode(); self.send_response(200); self.send_header("Content-Length", str(len(raw))); self.end_headers(); self.wfile.write(raw)
        def do_GET(self): self.reply("[]")
        def do_POST(self):
            inst = self.path.split("/")[4]
            q = json.loads(self.rfile.read(int(self.headers["Content-Length"])))["question"]
            self.reply(dump({"answer": turn(inst, q)}))
    host, port = args[2].rsplit(":", 1)
    ThreadingHTTPServer((host, int(port)), H).serve_forever()
else: sys.exit(2)
FAKE
PY="$(command -v python3)"
LIVE_PORT="$(python3 -I -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1])')"
# fake_bins TAG WRONG: write $WORK/TAG-ta and $WORK/TAG-console.
fake_bins() {
  for role in ta console; do
    printf "#!/bin/sh\nexec '%s' -I '%s' %s '%s' '%s' \"\$@\"\n" "$PY" "$WORK/fake.py" "$role" "$WORK/$1-env.log" "$2" > "$WORK/$1-$role"
    chmod +x "$WORK/$1-$role"
  done
}
# live TAG RC PATTERN: one bounded --local-model run with TAG's fakes; the
# caller's TCODE_MOCK_LLM must not reach the launched processes.
live() {
  local dir
  dir="$(empty_dir "$1-dir")"
  TCODE_MOCK_LLM=echo OLLAMA_HOST=http://127.0.0.1:9 E2E_WAIT_SECS=10 expect "$1" "$2" "$3" \
    --ta-bin "$WORK/$1-ta" --console-bin "$WORK/$1-console" --dir "$dir" \
    --bind "127.0.0.1:$LIVE_PORT" --local-model local/fake-model
}
fake_bins live-ok ""
live live-ok 0 "inference=local model=local/fake-model"
grep -q ": PASS$" "$WORK/live-ok.out" || fail "live-ok: no PASS line"
LIVE_OK_HOME="$WORK/live-ok-dir/home"  # the faked run's HOME (<dir>/home)
for id in recall-a recall-b; do
  grep -qx 'model = "local/fake-model"' "$LIVE_OK_HOME/trusty-agents/$id/config.toml" 2>/dev/null \
    || fail "live-ok: $id config.toml does not name local/fake-model"
done
for sub in ask-daemon mcp-serve ask; do
  grep -q "^$sub " "$WORK/live-ok-env.log" 2>/dev/null || fail "live-ok: $sub was never launched"
done
if grep -v "OLLAMA_HOST=http://127.0.0.1:9 TCODE_MOCK_LLM=-$" "$WORK/live-ok-env.log"; then
  fail "live-ok: a launched process lacks OLLAMA_HOST or has TCODE_MOCK_LLM"
fi
# One negative run per recall check: a wrong answer to that question alone
# must fail the run, so dropping any recall argument turns this red.
n=0
for q in "Reply with just the amber code." "Reply with just the violet code." \
  "Give the amber code or reply UNKNOWN if you never received it. Reply with only the value." \
  "After the restart give only the violet code." "After the restart give only the amber code."; do
  n=$((n + 1))
  fake_bins "live-wrong$n" "$q"
  live "live-wrong$n" 1 "recall mismatch"
  if grep -q ": PASS" "$WORK/live-wrong$n.out"; then fail "live-wrong$n: printed PASS"; fi
done
if pgrep -f "$WORK/fake.py" > /dev/null; then fail "live: a fake process outlived its run"; fi

if [ -n "$FAILED" ]; then
  echo "e2e_assistants_recovery_selftest: FAILED:$FAILED" >&2
  exit 1
fi
echo "e2e_assistants_recovery_selftest: all cases passed"
