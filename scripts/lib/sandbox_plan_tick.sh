#!/usr/bin/env bash
#
# sandbox_plan_tick.sh — the `--plan-tick` mode of
# scripts/sandbox_assistants_ask.sh (#12836). Sourced by it, never run alone.
#
# Why: a due plan reaches its assistant only through `ta plan tick`, its plan
#   store, the on-demand daemon and the thread file. Unit tests fake some of
#   them; this mode shows the whole path on a real `ta` binary, offline.
# What: adds one-time plans with `ta plan add`, runs `ta plan tick --json`, and
#   reads three witnesses: the plan store, the thread files, and `ta plan list`.
#   Five cases, each printed PASS or FAILED with its store and thread lines:
#     1 normal-delivery  one turn, key plan_<id>@<slot>, settled done, complete
#     2 repeated-run     a second tick for case 1's slot posts nothing
#     3 late-start       a plan 2 h overdue (grace is 24 h) runs once
#     4a daemon-unreachable, 4b model-failure  settled failed with an error,
#                        never done; two more ticks report and post nothing
#     5 unknown-outcome  the post times out while the thread holds the turn;
#                        the next tick makes no second turn
#   Case 1 waits for the real minute of its plan. `ta plan add` refuses a past
#   time, so the other cases move their own `created` record's due time back.
#   Faults, none of which needs a crate change:
#     4a  a directory stands at the daemon's socket path
#     4b  TCODE_MOCK_LLM=record with no record log: that mock fails every
#         request
#     5   TCODE_MOCK_LLM=echo-wait, and SIGSTOP to the daemon while its turn is
#         open, until `ta` gives up (150 s); then SIGCONT. The launcher starts
#         this daemon itself, as --warm does: one started by the tick is
#         orphaned when the tick exits, and the kernel sends a stopped orphan
#         SIGHUP, which would kill it.
#   Not driven: a post that times out after its turn is already `done`. No
#   signal can separate the daemon's thread write from its reply.
# Test: scripts/sandbox_assistants_ask_selftest.sh, the plan-tick cases.
# shellcheck disable=SC2154  # the launcher sets SANDBOX, SBX_HOME, BIN, LOG, ...

PT_FAILED=""
PT_PASSED=0
PT_WHY=""
PT_PID=""
PT_STOPPED=""
PT_WAIT_SECS="${SANDBOX_PLAN_TICK_WAIT_SECS:-200}"

pt_say() { echo "sandbox_assistants_ask: plan-tick: $*"; }

# pt_env MODEL: PT_ENV is the launcher's env -i words with the mock replaced
# and the provider key and base URL dropped, whatever the caller exported.
pt_env() {
  local w
  PT_ENV=()
  for w in "${ENV_WORDS[@]}"; do
    case "$w" in
      TCODE_MOCK_LLM=*|TCODE_MOCK_LLM_RECORD_LOG=*|OPENROUTER_API_KEY=*|TCODE_OPENROUTER_BASE_URL=*|TA_ASK_USAGE_LOG=*) ;;
      *) PT_ENV+=("$w") ;;
    esac
  done
  case "$1" in
    echo) PT_ENV+=("TCODE_MOCK_LLM=record" "TCODE_MOCK_LLM_RECORD_LOG=$PT_MODEL_LOG") ;;
    failing) PT_ENV+=("TCODE_MOCK_LLM=record") ;;
    waiting) PT_ENV+=("TCODE_MOCK_LLM=echo-wait") ;;
  esac
}

# pt_ta ARGS...: one `ta` under PT_ENV, from the sandbox HOME.
pt_ta() { (cd "$SBX_HOME" && exec env -i "${PT_ENV[@]}" "$BIN" "$@" </dev/null); }

# pt_add TITLE WHEN: add a one-time UTC plan at WHEN; sets PT_ID.
pt_add() {
  PT_ID=""
  pt_env echo
  pt_ta plan add --assistant "$INSTANCE" --instruction "plan-tick $1" \
    --once "$2" --tz UTC --json > "$PT_OUT/$1-add.out" 2> "$PT_OUT/$1-add.err" || true
  PT_ID="$(sed -n 's/.*"id":"\([A-Za-z0-9_-]*\)".*/\1/p' "$PT_OUT/$1-add.out")"
  [ -n "$PT_ID" ] || { cat "$PT_OUT/$1-add.err" >&2; die "--plan-tick: \`ta plan add\` made no plan; see $PT_OUT/$1-add.err"; }
}

pt_utc() { perl -MPOSIX=strftime -e 'print strftime("%Y-%m-%dT%H:%M", gmtime($ARGV[0]))' "$1"; }

# pt_overdue TITLE SECS: add a plan for tomorrow, then make it at least SECS
# overdue, on a whole minute (the store's `once` time has no seconds).
pt_overdue() {
  local now
  now="$(date +%s)"
  pt_add "$1" "$(pt_utc $((now + 86400)))"
  PT_DUE=$(((now - $2) / 60 * 60))
  perl -MJSON::PP -MPOSIX=strftime -e '
    my ($file, $id, $due) = @ARGV;
    my $js = JSON::PP->new->canonical;
    open my $in, "<", $file or die "$file: $!"; my @lines = <$in>; close $in;
    for (@lines) {
      my $r = $js->decode($_);
      next unless $r->{kind} eq "created" && $r->{id} eq $id;
      $r->{at} = strftime("%Y-%m-%dT%H:%M:%SZ", gmtime($due - 60));
      $r->{next_run} = strftime("%Y-%m-%dT%H:%M:%SZ", gmtime($due));
      $r->{rule}{at} = strftime("%Y-%m-%dT%H:%M", gmtime($due));
      $_ = $js->encode($r) . "\n";
    }
    open my $out, ">", $file or die "$file: $!"; print $out @lines; close $out or die $!;
  ' "$PT_STORE" "$PT_ID" "$PT_DUE" || die "--plan-tick: could not backdate plan $PT_ID in $PT_STORE"
}

# pt_start NAME MODEL: start one `ta plan tick --json` as our own child.
pt_start() {
  PT_NAME="$1"
  pt_env "$2"
  (cd "$SBX_HOME" && exec env -i "${PT_ENV[@]}" "$BIN" plan tick --json </dev/null) \
    > "$PT_OUT/$1.out" 2> "$PT_OUT/$1.err" &
  PT_PID=$!
}

# pt_finish: reap the tick (TERM to its own pid past the bound), then wait for
# the daemon it started to exit idle.
pt_finish() {
  local waited=0 rc=0
  while [ "$waited" -lt $((PT_WAIT_SECS * 10)) ] && is_alive "$PT_PID"; do
    sleep 0.1
    waited=$((waited + 1))
  done
  if is_alive "$PT_PID"; then
    kill -TERM "$PT_PID" 2>/dev/null || true
    pt_why "the tick $PT_NAME ran past ${PT_WAIT_SECS}s and was sent TERM"
  fi
  wait "$PT_PID" || rc=$?
  PT_PID=""
  [ "$rc" -eq 0 ] || pt_why "the tick $PT_NAME exited $rc"
  pt_resume
}

pt_idle() {
  local waited=0
  while [ "$waited" -lt $((IDLE_WAIT_SECS * 10)) ] && ! idle; do
    sleep 0.1
    waited=$((waited + 1))
  done
  idle || pt_why "a daemon did not exit idle within ${IDLE_WAIT_SECS}s after $PT_NAME"
}

pt_tick() { pt_start "$@"; pt_finish; pt_idle; }

# SIGCONT the daemon pt_unknown stopped. A stopped process keeps its pid.
pt_resume() {
  [ -n "$PT_STOPPED" ] || return 0
  kill -CONT "$PT_STOPPED" 2>/dev/null || true
  PT_STOPPED=""
}

# EXIT trap: nothing this mode started outlives it. Own pids only.
# shellcheck disable=SC2329  # invoked through the trap in run_plan_tick
pt_cleanup() {
  local pid
  if [ -n "$PT_PID" ] && is_alive "$PT_PID"; then kill -TERM "$PT_PID" 2>/dev/null || true; fi
  pt_resume
  for pid in $(served_pids); do
    if is_alive "$pid" && owned_daemon "$pid"; then
      kill -TERM "$pid" 2>/dev/null || true
      pt_say "sent TERM to daemon pid $pid" >&2
    fi
  done
}

pt_why() { PT_WHY="$PT_WHY    why: $*"$'\n'; }

# pt_want WHAT GOT WANT
pt_want() { [ "$2" = "$3" ] || pt_why "$1 is [$2], want [$3]"; }

# pt_facts: PT_FACTS holds name=value lines about plan PT_ID from the store,
# the threads whose key starts plan_<PT_ID>@, and `ta plan list`.
pt_facts() {
  pt_env echo
  pt_ta plan list --json > "$PT_OUT/list.out" 2> "$PT_OUT/list.err" || pt_why "ta plan list failed; see $PT_OUT/list.err"
  PT_FACTS="$(perl -MJSON::PP -MFile::Glob=bsd_glob -e '
    my ($store, $threads, $list, $id) = @ARGV;
    my $js = JSON::PP->new->canonical;
    my $slurp = sub { open my $f, "<", $_[0] or return ""; local $/; my $t = <$f>; defined $t ? $t : "" };
    my (@fired, @settled);
    for (split /\n/, $slurp->($store)) {
      my $r = eval { $js->decode($_) } or next;
      next unless $r->{id} eq $id;
      push @fired, $r if $r->{kind} eq "fired";
      push @settled, $r if $r->{kind} eq "settled";
    }
    my @th = grep { $_ && index($_->{key} // "", "plan_$id\@") == 0 }
      map { my $f = $_; eval { $js->decode($slurp->($f)) } } bsd_glob("$threads/*.json");
    my @turns = map { @{ $_->{turns} } } @th;
    my $doc = eval { $js->decode($slurp->($list)) } || {};
    my ($plan) = grep { $_->{id} eq $id } @{ $doc->{plans} || [] };
    my $j = sub { join ",", map { my $v = $_ // "-"; $v =~ s/\s+/ /g; $v } @_ };
    print "claims=", scalar(@fired), "\n", "claim_keys=", $j->(map { $_->{key} } @fired), "\n",
      "results=", $j->(map { $_->{state} } @settled), "\n",
      "result_error=", $j->(map { $_->{error} } @settled), "\n",
      "threads=", scalar(@th), "\n", "thread_keys=", $j->(map { $_->{key} } @th), "\n",
      "turns=", scalar(@turns), "\n", "turn_states=", $j->(map { $_->{state} } @turns), "\n",
      "turn_detail=", $js->encode([map { { state => $_->{state}, at => $_->{at}, reply => $_->{reply}, error => $_->{error} } } @turns]), "\n",
      "plan_state=", $j->($plan->{state}), "\n", "last_state=", $j->($plan->{last_state}), "\n",
      "last_error=", $j->($plan->{last_error}), "\n", "misses=", $j->($plan->{misses}), "\n";
  ' "$PT_STORE" "$PT_THREADS" "$PT_OUT/list.out" "$PT_ID")"
}

pt_fact() { printf '%s\n' "$PT_FACTS" | sed -n "s/^$1=//p"; }

# pt_reported NAME: the run states tick NAME printed for plan PT_ID.
pt_reported() {
  perl -MJSON::PP -e '
    local $/; open my $f, "<", $ARGV[0] or exit; my $d = eval { decode_json(<$f>) };
    if (!$d) { print "unreadable"; exit }
    print join ",", map { $_->{state} } grep { $_->{id} eq $ARGV[1] } @{ $d->{runs} };
  ' "$PT_OUT/$1.out" "$PT_ID"
}

# pt_mark: everything a second delivery would change, for one comparison: the
# store, every thread file (a re-run turn changes its `at`) and the model log.
pt_mark() {
  local f
  for f in "$PT_STORE" "$PT_THREADS"/*.json "$PT_MODEL_LOG"; do
    [ ! -f "$f" ] || cksum "$f"
  done
}

# pt_quiet NAME MODEL: one more tick must report no run and change nothing.
pt_quiet() {
  local before
  before="$(pt_mark)"
  pt_tick "$1" "$2"
  pt_want "the runs tick $1 reported for the plan" "$(pt_reported "$1")" ""
  [ "$(pt_mark)" = "$before" ] || pt_why "tick $1 changed the store, a thread or the model log"
}

# pt_delivered TICK: exactly one turn under the slot's key, done and complete.
pt_delivered() {
  pt_facts
  pt_want "the state tick $1 reported" "$(pt_reported "$1")" "done"
  pt_want "claims" "$(pt_fact claims)" 1
  pt_want "threads" "$(pt_fact threads)" 1
  pt_want "turns" "$(pt_fact turns)" 1
  pt_want "the thread key" "$(pt_fact thread_keys)" "plan_$PT_ID@$PT_DUE"
  pt_want "the turn state" "$(pt_fact turn_states)" "done"
  pt_want "the recorded result" "$(pt_fact results)" "done"
  pt_want "the plan's last_state" "$(pt_fact last_state)" "done"
  pt_want "the plan state" "$(pt_fact plan_state)" complete
}

# pt_failed_once TICK: one failed result with an error, never done.
pt_failed_once() {
  pt_facts
  pt_want "the state tick $1 reported" "$(pt_reported "$1")" failed
  pt_want "claims" "$(pt_fact claims)" 1
  pt_want "the recorded result" "$(pt_fact results)" failed
  pt_want "the plan's last_state" "$(pt_fact last_state)" failed
  case "$(pt_fact result_error)" in ''|-) pt_why "the failed result carries no error" ;; esac
}

# pt_report CASE: print the verdict, its reasons, and the evidence lines.
pt_report() {
  if [ -z "$PT_WHY" ]; then
    PT_PASSED=$((PT_PASSED + 1))
    pt_say "case $1: PASS"
  else
    PT_FAILED="$PT_FAILED [$1]"
    pt_say "case $1: FAILED"
    printf '%s' "$PT_WHY"
  fi
  pt_facts
  grep -F "\"$PT_ID\"" "$PT_STORE" | sed 's/^/    store: /' || true
  echo "    thread: count=$(pt_fact threads) key=$(pt_fact thread_keys) turns=$(pt_fact turn_detail)"
  echo "    plan: state=$(pt_fact plan_state) last_state=$(pt_fact last_state) misses=$(pt_fact misses) last_error=$(pt_fact last_error)"
  PT_WHY=""
}

# Case 5: stop the daemon while the turn it runs is open, so the post times out.
pt_unknown() {
  local waited=0
  pt_overdue unknown 60
  # start_daemon passes ENV_WORDS; this run never reaches the ask that uses them.
  pt_env waiting
  ENV_WORDS=("${PT_ENV[@]}")
  start_daemon
  pt_start unknown-tick1 waiting
  while [ "$waited" -lt 300 ] && is_alive "$PT_PID" \
    && ! grep -qsF "plan_$PT_ID@" "$PT_THREADS"/*.json; do
    sleep 0.1
    waited=$((waited + 1))
  done
  if is_alive "$DAEMON_PID" && owned_daemon "$DAEMON_PID" && kill -STOP "$DAEMON_PID"; then
    PT_STOPPED="$DAEMON_PID"
    pt_say "case 5: stopped daemon pid $DAEMON_PID mid-turn; waiting for ta to give up (up to ${PT_WAIT_SECS}s)"
  else
    pt_why "fault not driven: the daemon could not be stopped"
  fi
  pt_facts
  pt_want "the turn held when the daemon stopped" "$(pt_fact turn_states)" open
  pt_finish
  # Resumed, the daemon sees the hang-up and settles the turn it was running.
  waited=0
  while [ "$waited" -lt 50 ] && [ "$(pt_fact turn_states)" = open ]; do
    sleep 0.1
    waited=$((waited + 1))
    pt_facts
  done
  stop_daemon
  pt_idle
  pt_failed_once unknown-tick1
  case "$(pt_fact result_error)" in "no reply within "*) ;; *) pt_why "the post did not time out" ;; esac
  pt_quiet unknown-tick2 echo
  pt_facts
  pt_want "threads after the next tick" "$(pt_fact threads)" 1
  pt_want "turns after the next tick" "$(pt_fact turns)" 1
  pt_want "the thread key" "$(pt_fact thread_keys)" "plan_$PT_ID@$PT_DUE"
}

# run_plan_tick: every case, then one summary line; 1 when any case failed.
run_plan_tick() {
  local now
  PT_STORE="$INSTANCE_HOME/stores/plans.jsonl"
  PT_THREADS="$INSTANCE_HOME/stores/threads"
  PT_OUT="$SANDBOX/plan-tick"
  PT_MODEL_LOG="$SANDBOX/mock-requests.log"
  [ ! -e "$PT_STORE" ] || die "--plan-tick needs a new instance: $PT_STORE exists"
  mkdir -p "$PT_OUT"
  trap pt_cleanup EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM

  if [ "${SANDBOX_PLAN_TICK_BACKDATE:-0}" = 1 ]; then
    pt_overdue normal 1
  else
    now="$(date +%s)"
    PT_DUE=$(((now + 5) / 60 * 60 + 60))
    pt_add normal "$(pt_utc "$PT_DUE")"
    pt_say "case 1: waiting $((PT_DUE - now))s for the plan's minute"
    while [ "$(date +%s)" -le "$PT_DUE" ]; do sleep 1; done
  fi
  pt_tick normal-tick1 echo
  pt_delivered normal-tick1
  pt_report "1 normal-delivery"
  pt_quiet normal-tick2 echo
  pt_facts
  pt_want "claims" "$(pt_fact claims)" 1
  pt_want "turns" "$(pt_fact turns)" 1
  pt_report "2 repeated-run"

  pt_overdue late 7200
  pt_tick late-tick1 echo
  pt_delivered late-tick1
  pt_quiet late-tick2 echo
  pt_report "3 late-start"

  pt_overdue unreachable 60
  mkdir -p "$DATA"
  mkdir "$SOCKET" || pt_why "fault not driven: $SOCKET could not be blocked"
  pt_start unreachable-tick1 echo
  pt_finish
  rmdir "$SOCKET" || pt_why "could not unblock $SOCKET"
  pt_idle
  pt_failed_once unreachable-tick1
  # The daemon is reachable again, so a wrong re-post would land and show.
  pt_quiet unreachable-tick2 echo
  pt_quiet unreachable-tick3 echo
  pt_report "4a failed-delivery daemon-unreachable"

  pt_overdue model 60
  pt_tick model-tick1 failing
  pt_failed_once model-tick1
  pt_want "the turn state" "$(pt_fact turn_states)" failed
  pt_quiet model-tick2 echo
  pt_quiet model-tick3 echo
  pt_report "4b failed-delivery model-failure"

  pt_unknown
  pt_report "5 unknown-outcome"

  if [ -n "$PT_FAILED" ]; then
    pt_say "$PT_PASSED passed, FAILED:$PT_FAILED (ticks kept in $PT_OUT)"
    return 1
  fi
  pt_say "all $PT_PASSED checks passed (ticks kept in $PT_OUT)"
}
