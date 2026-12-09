#!/usr/bin/env bash
#
# sandbox_assistants_ask_selftest.sh — self-test for
# scripts/sandbox_assistants_ask.sh (#11650 slice 3d).
#
# Why: the launcher's job is what it does NOT pass to `ta` and its daemon, and
#   proving the daemon is gone. A launcher that forwarded one credential, or
#   reported idle while a daemon still served, would look like a working one.
# What: runs the launcher with a stub `--bin` (a shell script that records its
#   env, argv and cwd and writes the daemon log lines `ta` writes; no real ta
#   starts) from a caller environment holding fake secrets. Cases:
#     allowlist  only the pinned and forwarded names reach the stub; the fake
#                GITHUB_TOKEN, OPENROUTER_API_KEY and SLACK_BOT_TOKEN never do
#     usage-log  an exported TA_ASK_USAGE_LOG reaches the stub; unexported,
#                the allowlist case proves it does not
#     argv-cwd   exactly `ask <instance> <question>`, run from <dir>/home
#     role       `--role cto` seeds instructions.md from the cto template;
#                no `--role` and no instructions.md refuses
#     idle       a daemon that logged its exit passes with exit 0
#     not-idle   a live `ask-daemon <instance>` the log names, holding its
#                socket, makes the launcher exit 1 and TERM that pid
#     refusals   a --dir resolving to the real home, an ancestor `.env.local`,
#                and an instance id with a `/` each refuse
#     mcp-stubs  `--mcp-stubs` with TCODE_MOCK_LLM=record sets the record log
#                and writes servers.toml naming three allowlisted stubs, no
#                Slack; the copied stub answers tools/list (#12655)
#     warm       `--warm` runs two asks on one launcher-started daemon, prints
#                its ready line, TERMs its pid and ends idle (#12655)
#     dry-run    prints env and argv and starts nothing
#
# Usage: ./scripts/sandbox_assistants_ask_selftest.sh
# Exit:  0 when every case behaves; 1 naming each case that does not.
# Portability: bash 3.2 (macOS) and bash 5 (Linux CI).

# #7812: re-exec under bash when started from zsh.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
LAUNCHER="$SCRIPT_DIR/sandbox_assistants_ask.sh"
WORK="$(mktemp -d /tmp/tasb.XXXXXX)"
WORK="$(cd "$WORK" && pwd -P)"
DAEMON=""
USAGE_LOG=""
cleanup() {
  if [ -n "$DAEMON" ]; then kill "$DAEMON" 2>/dev/null || true; fi
  rm -rf "$WORK"
}
trap cleanup EXIT

FAILED=""
fail() {
  echo "FAIL: $1" >&2
  FAILED="$FAILED $1"
}

STUB="$WORK/ta"
cat > "$STUB" <<'STUB'
#!/usr/bin/env bash
# A stand-in for `ta`: `ask` records what it was given and writes the
# lifecycle lines of a daemon; `ask-daemon` just stays alive.
data="$TRUSTY_DATA_DIR_OVERRIDE/trusty-agents"
if [ "$1" = "ask-daemon" ]; then
  if [ -f "$HOME/../linger" ]; then
    /bin/sleep 60
    exit 0
  fi
  # #12655 --warm: a daemon that prints ready, logs like `ta`, exits on TERM.
  log="$data/trusty-agents-$2.log"
  sock="$data/trusty-agents-$2.sock"
  : > "$sock"
  trap 'printf "ask daemon \`%s\`: pid %s exited (signalled)\n" "$2" "$$" >> "$log"; /bin/rm -f "$sock"; exit 0' TERM
  printf 'ask daemon `%s`: ready at 1 ms, pid %s\n' "$2" "$$" >> "$log"
  printf 'ask daemon `%s`: serving %s as pid %s\n' "$2" "$sock" "$$" >> "$log"
  echo ready
  while :; do /bin/sleep 1 & wait $!; done
fi
/bin/mkdir -p "$data"
echo ask >> "$HOME/../asks"
if [ -e "$data/trusty-agents-$2.sock" ] && [ ! -f "$HOME/../linger" ]; then
  echo "echoed: $3"
  exit 0
fi
/usr/bin/env > "$HOME/../stub.env"
printf '%s\n' "$@" > "$HOME/../stub.argv"
/bin/pwd -P > "$HOME/../stub.cwd"
log="$data/trusty-agents-$2.log"
if [ "${STUB_MODE:-}" = "linger" ] || [ -f "$HOME/../linger" ]; then
  "$0" ask-daemon "$2" &
  printf 'ask daemon `%s`: serving %s as pid %s\n' "$2" "$data/trusty-agents-$2.sock" "$!" >> "$log"
  : > "$data/trusty-agents-$2.sock"
  printf '%s\n' "$!" > "$HOME/../daemon.pid"
else
  printf 'ask daemon `%s`: serving %s as pid %s\n' "$2" "$data/trusty-agents-$2.sock" "$$" >> "$log"
  printf 'ask daemon `%s`: pid %s exited (answered: 1)\n' "$2" "$$" >> "$log"
fi
echo "echoed: $3"
STUB
chmod +x "$STUB"

# run NAME ARGS...: launcher with polluted caller env; sets $RC, output in
# $WORK/NAME.out. A non-empty $USAGE_LOG exports TA_ASK_USAGE_LOG to it.
run() {
  local name="$1"
  shift
  RC=0
  # The optional forwarded names are unset so the allowlist is exact.
  env -u LANG -u LC_ALL -u RUST_LOG -u TMPDIR -u TA_ASK_USAGE_LOG \
    -u TCODE_OPENROUTER_BASE_URL -u OPENROUTER_API_KEY \
    ${USAGE_LOG:+"TA_ASK_USAGE_LOG=$USAGE_LOG"} \
    GITHUB_TOKEN=ghp_fake SLACK_BOT_TOKEN=xoxb-fake \
    ${OR_KEY:+"OPENROUTER_API_KEY=$OR_KEY"} ${OR_URL:+"TCODE_OPENROUTER_BASE_URL=$OR_URL"} \
    TCODE_MOCK_LLM="${MOCK:-echo}" SANDBOX_IDLE_WAIT_SECS=2 \
    "$LAUNCHER" --bin "$STUB" "$@" > "$WORK/$name.out" 2>&1 || RC=$?
}

# --- allowlist, argv-cwd, role, idle -------------------------------------
dir="$WORK/s1"
mkdir -p "$dir"
run s1 --dir "$dir" --role cto cto-assistant "what is on fire"
[ "$RC" -eq 0 ] || fail "idle: exit $RC: $(cat "$WORK/s1.out")"
grep -q 'echoed: what is on fire' "$WORK/s1.out" || fail "idle: answer not printed"
grep -q 'idle: no daemon serves cto-assistant' "$WORK/s1.out" || fail "idle: no idle line"
want="HOME PATH TCODE_MOCK_LLM TRUSTY_DATA_DIR_OVERRIDE TRUSTY_MEMORY_SOCKET TRUSTY_SANDBOX "
# bash adds PWD, SHLVL and _ to its own environment before `env` runs.
names="$(sed 's/=.*//' "$dir/stub.env" | grep -vxE 'PWD|SHLVL|_|OLDPWD' | sort | tr '\n' ' ')"
[ "$names" = "$want" ] || fail "allowlist: stub saw [$names], want [$want]"
grep -qE 'ghp_fake|sk-or-fake|xoxb-fake' "$dir/stub.env" "$WORK/s1.out" && fail "allowlist: a fake secret leaked"
[ "$(tr '\n' ' ' < "$dir/stub.argv")" = "ask cto-assistant what is on fire " ] \
  || fail "argv-cwd: argv [$(tr '\n' ' ' < "$dir/stub.argv")]"
[ "$(cat "$dir/stub.cwd")" = "$dir/home" ] || fail "argv-cwd: cwd [$(cat "$dir/stub.cwd")]"
cmp -s "$dir/home/trusty-agents/cto-assistant/instructions.md" \
  "$SCRIPT_DIR/../crates/trusty-assistants/src/assistants/templates/cto.md" \
  || fail "role: instructions.md is not the cto template"

dir="$WORK/s2"
mkdir -p "$dir"
run s2 --dir "$dir" personal "hi"
[ "$RC" -eq 1 ] || fail "role: no --role and no instructions exit $RC, want 1"
[ ! -e "$dir/stub.argv" ] || fail "role: ta ran without instructions"

# --- openrouter by name, default --bin ----------------------------------
dir="$WORK/s8"
mkdir -p "$dir"
OR_KEY=sk-or-fake OR_URL=http://or.invalid/v1
run s8 --dir "$dir" --role personal personal hi
[ "$RC" -eq 0 ] || fail "openrouter: exit $RC: $(cat "$WORK/s8.out")"
grep -qx 'OPENROUTER_API_KEY=sk-or-fake' "$dir/stub.env" || fail "openrouter: key not forwarded"
grep -qx 'TCODE_OPENROUTER_BASE_URL=http://or.invalid/v1' "$dir/stub.env" || fail "openrouter: base url not forwarded"
run s8d --dir "$dir" --dry-run personal hi
OR_KEY="" OR_URL=""
grep -q 'sk-or-fake' "$WORK/s8d.out" && fail "openrouter: dry-run printed the key"
grep -q 'or.invalid' "$WORK/s8d.out" && fail "openrouter: dry-run printed the base url"
grep -q 'OPENROUTER_API_KEY=<set; value not printed>' "$WORK/s8d.out" || fail "openrouter: dry-run names no key"
RC=0
env -u CARGO_TARGET_DIR "$LAUNCHER" --dir "$dir" --dry-run personal hi > "$WORK/nobin.out" 2>&1 || RC=$?
{ [ "$RC" -eq 1 ] && grep -q 'pass --bin' "$WORK/nobin.out"; } || fail "bin: no lease binary exit $RC, want 1 naming --bin"
mkdir -p "$WORK/slot/debug"
cp "$STUB" "$WORK/slot/debug/ta"
RC=0
env CARGO_TARGET_DIR="$WORK/slot" "$LAUNCHER" --allow-stale --dir "$dir" --dry-run personal hi > "$WORK/leasebin.out" 2>&1 || RC=$?
{ [ "$RC" -eq 0 ] && grep -q "argv: $WORK/slot/debug/ta ask" "$WORK/leasebin.out"; } || fail "bin: lease default exit $RC: $(cat "$WORK/leasebin.out")"

# --- not-idle -----------------------------------------------------------
dir="$WORK/s3"
mkdir -p "$dir"
touch "$dir/linger"
run s3 --dir "$dir" --role personal personal "hi"
DAEMON="$(cat "$dir/daemon.pid" 2>/dev/null || true)"
[ "$RC" -eq 1 ] || fail "not-idle: exit $RC, want 1"
grep -q 'did not exit idle' "$WORK/s3.out" || fail "not-idle: no failure line"
grep -q "sent TERM to pid $DAEMON" "$WORK/s3.out" || fail "not-idle: no TERM to the owned pid"
sleep 0.5
if [ -n "$DAEMON" ] && kill -0 "$DAEMON" 2>/dev/null; then fail "not-idle: pid $DAEMON still alive"; fi

# --- refusals -----------------------------------------------------------
REAL_HOME="$(cd ~ && pwd -P)"
run home --dir "$REAL_HOME" --dry-run personal hi
if [ "$RC" -ne 1 ] || ! grep -q 'real home' "$WORK/home.out"; then fail "refusals: real home not refused"; fi
mkdir -p "$WORK/envl/inner"
: > "$WORK/envl/.env.local"
run envl --dir "$WORK/envl/inner" --role personal personal hi
if [ "$RC" -ne 1 ] || ! grep -q '.env.local' "$WORK/envl.out"; then fail "refusals: ancestor .env.local not refused"; fi
[ ! -e "$WORK/envl/inner/stub.argv" ] || fail "refusals: ta ran under an ancestor .env.local"
run slash --dir "$WORK/s1" --dry-run "a/b" hi
[ "$RC" -eq 1 ] || fail "refusals: instance id with / exit $RC, want 1"

# --- usage-log (#12453) ------------------------------------------------
dir="$WORK/s5"
mkdir -p "$dir"
USAGE_LOG="$dir/usage.jsonl"
run s5 --dir "$dir" --role personal personal hi
USAGE_LOG=""
[ "$RC" -eq 0 ] || fail "usage-log: exit $RC: $(cat "$WORK/s5.out")"
grep -qx "TA_ASK_USAGE_LOG=$dir/usage.jsonl" "$dir/stub.env" \
  || fail "usage-log: exported TA_ASK_USAGE_LOG did not reach the stub"
grep -q 'OPENROUTER_API_KEY' "$dir/stub.env" && fail "usage-log: OPENROUTER_API_KEY leaked"

# --- record + mcp-stubs (#12655) ----------------------------------------
dir="$WORK/s6"
mkdir -p "$dir"
MOCK=record
run s6 --dir "$dir" --role personal --mcp-stubs personal hi
MOCK=""
[ "$RC" -eq 0 ] || fail "mcp-stubs: exit $RC: $(cat "$WORK/s6.out")"
grep -qx "TCODE_MOCK_LLM_RECORD_LOG=$dir/mock-requests.log" "$dir/stub.env" \
  || fail "record: the launcher did not set TCODE_MOCK_LLM_RECORD_LOG"
toml="$dir/home/.trusty-tools/mcp/servers.toml"
for name in trusty-memory trusty-mpm trusty-search; do
  grep -qx "name = \"$name\"" "$toml" 2>/dev/null || fail "mcp-stubs: $name not in $toml"
done
grep -q 'slack' "$toml" 2>/dev/null && fail "mcp-stubs: a slack server was seeded"
reply="$(printf '%s\n' '{"jsonrpc":"2.0","id":7,"method":"tools/list"}' \
  | "$dir/mcp-stubs/stub.sh" trusty-search search 0 "$dir/mcp-stubs/spawns.log")"
case "$reply" in
  *'"id":7,'*'"name":"search"'*) ;;
  *) fail "mcp-stubs: stub tools/list reply [$reply]" ;;
esac
grep -qx 'trusty-search spawned' "$dir/mcp-stubs/spawns.log" || fail "mcp-stubs: stub start not logged"

# --- warm (#12655) -------------------------------------------------------
dir="$WORK/s7"
mkdir -p "$dir"
run s7 --dir "$dir" --role personal --warm personal hi
[ "$RC" -eq 0 ] || fail "warm: exit $RC: $(cat "$WORK/s7.out")"
[ "$(wc -l < "$dir/asks" 2>/dev/null | tr -d ' ')" = 2 ] || fail "warm: want 2 asks on one daemon"
grep -q 'ask 2 start_ms=[0-9]' "$WORK/s7.out" || fail "warm: no ask 2 start stamp"
grep -q ': ready at 1 ms, pid' "$WORK/s7.out" || fail "warm: ready line not printed"
wpid="$(sed -n 's/.*--warm: sent TERM to daemon pid \([0-9]*\)$/\1/p' "$WORK/s7.out")"
[ -n "$wpid" ] || fail "warm: no TERM to the daemon pid"
grep -q 'idle: no daemon serves personal' "$WORK/s7.out" || fail "warm: daemon not idle after TERM"

# --- dry-run ------------------------------------------------------------
dir="$WORK/s4"
mkdir -p "$dir"
run s4 --dir "$dir" --role personal --dry-run personal hi
[ "$RC" -eq 0 ] || fail "dry-run: exit $RC"
grep -q 'dry run; nothing started' "$WORK/s4.out" || fail "dry-run: no dry-run line"
[ ! -e "$dir/home" ] && [ ! -e "$dir/stub.argv" ] || fail "dry-run: created files or ran ta"

if [ -n "$FAILED" ]; then
  echo "sandbox_assistants_ask_selftest: FAILED:$FAILED" >&2
  exit 1
fi
echo "sandbox_assistants_ask_selftest: all cases passed"
