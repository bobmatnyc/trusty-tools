#!/usr/bin/env bash
#
# sandbox_assistants_chat_selftest.sh — self-test for
# scripts/sandbox_assistants_chat.sh (#12453).
#
# Why: the launcher is the one sanctioned way to start the chat prototype for
#   a live check (#9121); its env, bind, cancel route and teardown must hold
#   without a built binary, so CI can run this.
# What: runs the launcher from a caller environment (built with `env -i`)
#   carrying fake secrets, with `--backend mock` and the repo's server.py.
#   Cases:
#     dry-run    console and mock print the pinned env names; nothing created;
#                console shows mock llm echo by default and passes
#                `--mock-llm echo-wait` to the console launcher; each
#                --doc-root reaches the server argv resolved, none without it
#                (#13102)
#     refusals   a bad port, an invalid instance and a
#                --dir under a dot-env-local file, an unknown --mock-llm and a
#                missing or non-directory --doc-root exit 1; an unknown argument, an unknown backend, console
#                without binaries and --mock-llm with --backend mock exit 2
#     python     a --python that is relative, missing, not executable,
#                unparseable, fails its probe, hangs past the 5 s probe
#                bound, or is 3.9 or 3.10 exits 1
#                naming MIN_PYTHON; a 3.11 stub is admitted; the header
#                states MIN_PYTHON (#14121)
#     url        the printed URL is 127.0.0.1 and GET / answers 200
#     threads    GET /api/threads answers 200
#     cancel     a turn cancelled before its stream is saved `interrupted`,
#                and its stream then answers 410
#     no-leak    no fake secret in the server's environment or the output
#     teardown   TERM to the launcher stops the server and removes the
#                mktemp dir it made
#   The console backend (real trusty-console and `ta`) is a live check, not
#   a CI case: see the launcher's header.
#
# Usage: ./scripts/sandbox_assistants_chat_selftest.sh
# Exit:  0 when every case behaves; 1 naming each case that does not.
# Portability: bash 3.2 (macOS) and bash 5 (Linux); curl and python3.

# #7812: re-exec under bash when started from zsh (the harness shell).
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LAUNCHER="$SCRIPT_DIR/sandbox_assistants_chat.sh"
PY="$(command -v python3)"
FAKE="12453-selftest-fake-token-value"

PASSED=0
FAILED=0
pass() { echo "ok   $1"; PASSED=$((PASSED + 1)); }
fail() { echo "FAIL $1: $2"; FAILED=$((FAILED + 1)); }
expect_eq() {
  if [ "$2" = "$3" ]; then pass "$1"; else fail "$1" "saw [$2], want [$3]"; fi
}

TMP_ROOT="$(cd "$(mktemp -d /tmp/ta-chst.XXXXXX)" && pwd -P)"
LAUNCHER_PID=""
# shellcheck disable=SC2329  # invoked through the trap below
cleanup() {
  if [ -n "$LAUNCHER_PID" ]; then kill -TERM "$LAUNCHER_PID" 2>/dev/null || true; wait "$LAUNCHER_PID" 2>/dev/null || true; fi
  rm -rf "$TMP_ROOT"
}
trap cleanup EXIT

# The launcher from a cleared environment carrying fake secrets. `exec`, so a
# backgrounded call's $! is the launcher itself, not a subshell.
launcher_env() {
  exec env -i PATH="$PATH" TELEGRAM_BOT_TOKEN="$FAKE" ANTHROPIC_API_KEY="$FAKE" \
    SLACK_BOT_TOKEN="$FAKE" bash "$LAUNCHER" "$@"
}

# run NAME ARGS...: launcher output to $TMP_ROOT/NAME.out; sets RC.
run() {
  local name="$1"
  shift
  (launcher_env "$@") > "$TMP_ROOT/$name.out" 2>&1 && RC=0 || RC=$?
}

# json FILE EXPR: a python expression over the JSON body `j`.
json() {
  python3 -I -c 'import json, sys; j = json.load(open(sys.argv[1])); print(eval(sys.argv[2]))' "$1" "$2" 2>&1 || true
}

# ── dry run ──────────────────────────────────────────────────────────────
DRY="$TMP_ROOT/dry"
mkdir -p "$DRY"
run dry-mock --backend mock --python "$PY" --dir "$DRY" --dry-run
expect_eq "dry-run mock exit" "$RC" 0
expect_eq "dry-run env names" "$(sed -n 's/.*: server env -i (names): //p' "$TMP_ROOT/dry-mock.out")" "HOME PATH TRUSTY_SANDBOX"
run dry-console --python "$PY" --console-bin "$PY" --ta-bin "$PY" --dir "$DRY" --dry-run
expect_eq "dry-run console exit" "$RC" 0
expect_eq "dry-run mock llm default" "$(sed -n 's/.*: mock llm: //p' "$TMP_ROOT/dry-console.out")" echo
run dry-wait --python "$PY" --console-bin "$PY" --ta-bin "$PY" --dir "$DRY" --mock-llm echo-wait --dry-run
expect_eq "dry-run echo-wait exit" "$RC" 0
expect_eq "dry-run mock llm echo-wait" "$(sed -n 's/.*: mock llm: //p' "$TMP_ROOT/dry-wait.out")" echo-wait
expect_eq "dry-run echo-wait passed on" "$(grep -c -- '--mock-llm echo-wait$' "$TMP_ROOT/dry-wait.out")" 1
expect_eq "dry-run created nothing" "$(ls -A "$DRY")" ""
# #13102: --doc-root reaches the server argv, each one resolved; none without it.
DOCS="$TMP_ROOT/docs"
mkdir -p "$DOCS/b"
run dry-docs --backend mock --python "$PY" --dir "$DRY" --doc-root "$DOCS" --doc-root "$DOCS/b/../b" --dry-run
expect_eq "dry-run doc-root exit" "$RC" 0
expect_eq "dry-run doc-root argv" "$(grep -c -- ": server argv: .* --doc-root $DOCS --doc-root $DOCS/b --assistants-dir " "$TMP_ROOT/dry-docs.out")" 1
expect_eq "dry-run no doc-root" "$(grep -c -- '--doc-root' "$TMP_ROOT/dry-mock.out" || true)" 0

# ── refusals ─────────────────────────────────────────────────────────────
expect_refusal() {
  local name="$1" want="$2"
  shift 2
  run "refuse-$name" "$@"
  expect_eq "refusal $name" "$RC" "$want"
}
mkdir -p "$TMP_ROOT/envlocal/inner"
printf 'X=1\n' > "$TMP_ROOT/envlocal/.env.local"
expect_refusal bad-port 1 --backend mock --python "$PY" --dir "$DRY" --port 70000
expect_refusal bad-instance 1 --backend mock --python "$PY" --dir "$DRY" --instance OKG
expect_refusal env-local 1 --backend mock --python "$PY" --dir "$TMP_ROOT/envlocal/inner"
expect_refusal bad-backend 2 --backend nope --python "$PY"
expect_refusal console-no-bins 2 --python "$PY" --dir "$DRY"
expect_refusal bad-arg 2 --nope
expect_refusal bad-mock-llm 1 --python "$PY" --console-bin "$PY" --ta-bin "$PY" --dir "$DRY" --mock-llm openrouter --dry-run
expect_refusal two-word-mock-llm 1 --python "$PY" --console-bin "$PY" --ta-bin "$PY" --dir "$DRY" --mock-llm "echo echo-wait" --dry-run
expect_refusal mock-backend-mock-llm 2 --backend mock --python "$PY" --dir "$DRY" --mock-llm echo
expect_refusal missing-doc-root 1 --backend mock --python "$PY" --dir "$DRY" --doc-root "$TMP_ROOT/no-such" --dry-run
expect_refusal file-doc-root 1 --backend mock --python "$PY" --dir "$DRY" --doc-root "$TMP_ROOT/envlocal/.env.local" --dry-run

# ── python version (#14121) ──────────────────────────────────────────────
# Stub interpreters in the mktemp dir print a fixed version and ignore argv.
MIN_PY="$(sed -n 's/^MIN_PYTHON="\([0-9.]*\)"$/\1/p' "$LAUNCHER")"
NEED="needs Python $MIN_PY or later"
STUBS="$TMP_ROOT/py"
mkdir -p "$STUBS"
stub() { printf '#!/bin/sh\n%s\n' "$2" > "$STUBS/$1"; chmod +x "$STUBS/$1"; }
stub py39 'echo 3.9'
stub py310 'echo 3.10'
stub py311 'echo 3.11'
stub garbage 'echo not-a-version'
stub fails 'exit 1'
printf '#!/bin/sh\necho 3.12\n' > "$STUBS/noexec"
# expect_python_refusal NAME PYTHON: exit 1 and a message naming MIN_PY.
expect_python_refusal() {
  run "py-$1" --backend mock --python "$2" --dir "$DRY" --dry-run
  if [ "$RC" -eq 1 ] && grep -q -- "$NEED" "$TMP_ROOT/py-$1.out"; then pass "python $1 refused"
  else fail "python $1 refused" "exit $RC: $(tail -n 1 "$TMP_ROOT/py-$1.out")"; fi
}
expect_eq "header states MIN_PYTHON" "$(grep -c "^#   --python PATH .* $MIN_PY or later" "$LAUNCHER")" 1
expect_python_refusal relative python3
expect_python_refusal missing "$STUBS/no-such-python"
expect_python_refusal not-executable "$STUBS/noexec"
expect_python_refusal unparseable "$STUBS/garbage"
expect_python_refusal probe-fails "$STUBS/fails"
expect_python_refusal old-3.9 "$STUBS/py39"
expect_python_refusal old-3.10 "$STUBS/py310"
# A probe that hangs is refused within the launcher's 5 s bound (15 s slack).
stub hangs 'exec sleep 60'
T0=$SECONDS
expect_python_refusal probe-hangs "$STUBS/hangs"
expect_eq "python probe-hangs bounded" "$(( SECONDS - T0 < 15 ))" 1
run py-min --backend mock --python "$STUBS/py311" --dir "$DRY" --dry-run
expect_eq "python $MIN_PY admitted" "$RC" 0

# ── live, mock backend ───────────────────────────────────────────────────
OUT="$TMP_ROOT/live.out"
launcher_env --backend mock --python "$PY" > "$OUT" 2>&1 &
LAUNCHER_PID=$!
for _ in $(seq 1 150); do
  grep -q ': url: ' "$OUT" && break
  kill -0 "$LAUNCHER_PID" 2>/dev/null || break
  sleep 0.2
done
URL="$(sed -n 's/.*: url: //p' "$OUT")"
SANDBOX="$(sed -n 's/.*: sandbox dir: //p' "$OUT")"
case "$URL" in http://127.0.0.1:[0-9]*/) pass "url is loopback" ;; *) fail "url is loopback" "saw [$URL]"; sed 's/^/    /' "$OUT" ;; esac
CHAT_PID="$(cat "$SANDBOX/chat.pid" 2>/dev/null || true)"
expect_eq "GET /" "$(curl -s -o /dev/null -w '%{http_code}' "$URL" || echo 000)" 200
expect_eq "GET /api/threads" "$(curl -s -o "$TMP_ROOT/threads.json" -w '%{http_code}' "${URL}api/threads" || echo 000)" 200
# #13159: a POST with no Origin needs the owner token; the launcher sets no
# token file, so the POSTs send the page's own Origin, as the browser does.
ORIGIN="${URL%/}"
curl -s -o "$TMP_ROOT/turn.json" -H "Origin: $ORIGIN" -H 'Content-Type: application/json' -d '{"text":"cancel me"}' \
  "${URL}api/assistants/mock-a/chat/turn" || true
TURN="$(json "$TMP_ROOT/turn.json" 'j["turn_id"]')"
TID="$(json "$TMP_ROOT/turn.json" 'j["thread"]["id"]')"
curl -s -o "$TMP_ROOT/cancel.json" -H "Origin: $ORIGIN" -H 'Content-Type: application/json' -d '{}' \
  "${URL}api/assistants/mock-a/chat/cancel/$TURN" || true
expect_eq "cancel answers interrupted" "$(json "$TMP_ROOT/cancel.json" 'j["state"]')" interrupted
curl -s -o "$TMP_ROOT/thread.json" "${URL}api/assistants/mock-a/threads/$TID" || true
expect_eq "saved state interrupted" \
  "$(json "$TMP_ROOT/thread.json" '[t["state"] for t in j["turns"] if t["turn_id"] == "'"$TURN"'"]')" "['interrupted']"
expect_eq "stream after cancel" "$(curl -s -o /dev/null -w '%{http_code}' "${URL}api/assistants/mock-a/chat/stream/$TURN" || echo 000)" 410
ENVS="$(ps eww -o command= -p "$CHAT_PID" 2>/dev/null || cat "/proc/$CHAT_PID/environ" 2>/dev/null || true)"
if [ -n "$CHAT_PID" ] && ! printf '%s' "$ENVS$(cat "$OUT")" | grep -q "$FAKE"; then pass "no-leak"; else fail "no-leak" "a fake secret reached the server or the output"; fi

kill -TERM "$LAUNCHER_PID"
wait "$LAUNCHER_PID" && RC=0 || RC=$?
LAUNCHER_PID=""
expect_eq "launcher exit on TERM" "$RC" 143
if [ -n "$CHAT_PID" ] && ! kill -0 "$CHAT_PID" 2>/dev/null; then pass "server stopped"; else fail "server stopped" "pid [$CHAT_PID] alive"; fi
if [ -n "$SANDBOX" ] && [ ! -e "$SANDBOX" ]; then pass "mktemp dir removed"; else fail "mktemp dir removed" "[$SANDBOX] exists"; fi

echo "sandbox_assistants_chat_selftest: $PASSED passed, $FAILED failed"
[ "$FAILED" -eq 0 ]
