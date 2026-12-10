#!/usr/bin/env bash
# start-fleet-poll.sh — run fleet-poll.py in its own tmux session.
# Why: the deterministic poller must outlive Architect restarts and keep
# watching while the Architect's session is busy or waiting on the user.
# #11844: the session command is poll-supervise.sh, which runs fleet-poll.py
# as its child and restarts it when the poller hangs or exits.
# Idempotent: does nothing if the session already exists (one poller only).
# Extra arguments pass through to the poller, e.g. --interval 30.
# Test: tests/test_start_fleet_poll.py
set -u
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# The poller's own session; ARCHITECT_* config passes through to the poller.
S="${ARCHITECT_POLL_SESSION:-${ARCHITECT_SESSION:-tm-architect}-poll}"
E=()
for v in TMUX_SOCKET ARCHITECT_SESSION ARCHITECT_POLL_SESSION ARCHITECT_INBOX_DIR \
         ARCHITECT_QUIET_SESSIONS_FILE ARCHITECT_PROJECT_DIR CLAUDE_CONFIG_DIR \
         LOAD_FACTOR SELF_CTX_DIR CONTEXT_BAR_TOKENS CONTEXT_WINDOW_TOKENS \
         DASHBOARD_ROOT DASHBOARD_FORMAT TM_BIN; do
  if [ -n "${!v:-}" ]; then E+=(-e "$v=${!v}"); fi
done
# TMUX_SOCKET selects the server, as in every script here; the poller inherits it.
T=(tmux ${TMUX_SOCKET:+-S "$TMUX_SOCKET"})
if "${T[@]}" has-session -t "=$S" 2>/dev/null; then echo "running: $S"; exit 0; fi
if ! "${T[@]}" new-session -d -s "$S" -c "$ROOT" ${E[@]+"${E[@]}"} \
  "bash '$ROOT/scripts/poll-supervise.sh' $*"; then
  echo "failed to start: $S" >&2; exit 1
fi
echo "started: $S"
