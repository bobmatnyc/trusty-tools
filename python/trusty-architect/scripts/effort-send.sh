#!/usr/bin/env bash
# effort-send.sh <session> <level> — gated `/effort <level>` into one PM pane.
#
# Why: the effort governor (effort-governor.py) only decides; this script sends,
# and only at an idle prompt, because a command typed during a turn is queued.
# What: target `=<session>:`. Gate (one command, no `;`): input-state.py says
# empty or suggestion AND the last 15 lines show no running turn ("esc to
# interrupt" or a "(... tokens)" working line). Types `/effort <level>` with
# send-keys -l, re-checks the box holds exactly that text, then Enter as a
# separate call, checks the text left the box, then
# `effort-governor.py --commit`. Any gate failure prints
# `<session> SKIP <reason>` and exits 1 so the next poll retries.
# Test: scripts/test_effort_governor.py (effort_send_*) against a fake tmux.
set -u
s="${1:?session}"; level="${2:?level}"
case "$level" in medium|low|auto) ;; *) echo "$s SKIP bad level $level"; exit 1 ;; esac
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
t="=$s:"
tm() { tmux ${TMUX_SOCKET:+-S "$TMUX_SOCKET"} "$@"; }
box() { python3 "$HERE/input-state.py" "$t" | cut -d' ' -f2-; }
skip() { echo "$s SKIP $1"; exit 1; }

state=$(box | cut -d' ' -f1)
case "$state" in empty|suggestion) ;; *) skip "input box is $state" ;; esac
tm capture-pane -t "=$s:" -p -J | tail -n 15 | grep -Eq 'esc to interrupt|\([^)]*tokens\)' && skip "turn running"
cmd="/effort $level"
# #14264: copy mode runs typed text as commands and opens prompts; leave it in the same tmux call.
keys() { tm copy-mode -q -t "=$s:" \; send-keys -t "=$s:" "$@"; }
keys -l "$cmd" || skip "send failed"
sleep "${EFFORT_ECHO_SLEEP:-1}"
b=$(box)
case "$b" in "typed | $cmd"|"typed | $cmd  "*) ;; *) skip "echo mismatch: $b" ;; esac
keys Enter || skip "Enter failed; not delivered"
for _ in 1 2 3; do
  sleep "${EFFORT_ECHO_SLEEP:-1}"
  case "$(box)" in "typed | $cmd"*|missing*|"") left=1 ;; *) left=0; break ;; esac
done
[ "$left" = 0 ] || skip "text not taken after Enter; not delivered"
python3 "$HERE/effort-governor.py" --commit "$s" "$level" || skip "commit failed"
echo "$s SENT $cmd"
