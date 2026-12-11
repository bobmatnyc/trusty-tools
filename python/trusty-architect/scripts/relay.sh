#!/usr/bin/env bash
# relay.sh — the Architect's verified two-step send, in one call.
#
# Why: the Architect core gates every send on the input-box classifier, and a
# relay typed over a draft or submitted into someone else's text cannot be
# taken back. This script refuses whenever it is in doubt. The mechanical
# parts of a relay (marker, send time, task id, busy wait, long text) run here,
# not in the model (#13061, under #13060).
# What: refuses (exit 1, NO-MARKER) unless <text> starts with an Architect
# relay marker `[<Name> Architect HH:MMZ]`; refuses (exit 1,
# CONTROL-CHAR) any C0 control byte except LF and TAB; classifies the box with
# scripts/input-state.py and refuses (exit 1, SKIP) unless it is `empty` or
# `suggestion`; types the text literally with no Enter; classifies again and
# refuses (exit 1, NOT-OURS, no Enter) unless the box is `typed` and starts
# with the same marker; only then sends Enter as a separate call, and prints
# `sent` only once the text has left the box (exit 1, FAILED, else). Text it
# typed and could not confirm stays in the box for the next pass to see.
# #10780: before the box is touched, refuses (exit 3, NO-OWNER-CITE) a
# `User ruling (<name>):` or `User instruction (<name>):` label that is not
# the owner's quoted words plus `(owner turn: <cite>)` verified against the
# owner-turn record (scripts/relay_provenance.py, which logs every check).
# #12897: then, before the box is touched, checks for a `Task: <id>` token
# with an Intent Ledger id (scripts/task_tag.py relay-check; `T93` is not one).
# The mode is `[pm] task_ref_mode` in tm's config.toml, default refuse
# (#13308; 2.0.0 shipped warn). Warn:
# one stderr line, and the relay goes on. Refuse: exit 1, NO-TASK, nothing
# typed. If the check itself fails, warn goes on and refuse (or a mode that
# cannot be read) types nothing (TASK-CHECK). --no-task (a framework cue) and
# --owner (the owner's own words) skip the check; the text never does.
# #13061: the stamp is opt-in. --stamp prepends `[<Name> Architect HH:MMZ]`
# (<Name> is owner_name from scripts/architect_config.py owner-name; none:
# `[Architect HH:MMZ]`), the time taken from `date -u` again just before
# typing. --task ID stamps and appends ` Task: <ID>`. A text that already
# starts with a valid marker is never stamped twice; a `supervisor` marker is
# NO-MARKER in every mode (#9997). The checks above read the final text.
# A `busy` box (a turn runs) is polled every 15 s for up to --wait-max SECS
# (default 105, so a call ends inside a 120 s command timeout); --no-wait
# makes one attempt. Every other SKIP state refuses at once. A final text over
# 600 characters is written to <root>/local/briefs/<UTC date>-<slug>.md
# (<root> is the parent of scripts/; RELAY_BRIEF_DIR overrides the directory)
# and the marker plus that absolute path (plus ` Task: <ID>` with --task) is
# typed instead. --check runs every check, reads the box once and prints
# `CHECK box=<state> would send: <text>`; it types, waits and writes nothing.
# #13061 (from the Architect's copy): --queue-ok types into a
# `busy` box at once (text typed mid-turn queues until the turn ends).
# --kind raw sends text that is not a relay: no marker is required or
# confirmed and no task check runs. Every other --kind (and none) is checked
# as task-assign. --urgent skips the task check; URGENT in the text does not.
# A body (after any marker) that starts with `[<owner> via Codex` (the voice
# relay tag; <owner> is owner_name, never a fixed name) skips it too. After Enter, best effort and
# never failing the relay: one JSON line {ts, session, kind: relay, text (first
# 400 characters), task (the last Task id, or null)} is appended to
# <inbox>/relays.jsonl (ARCHITECT_INBOX_DIR, else <root>/inbox) for the
# dashboard Live view, and the first 5 distinct ledger task ids in the text get a
# steering entry through scripts/task_steer.py (one item list per relay).
# Usage: scripts/relay.sh [--no-task] [--owner] [--urgent] [--kind KIND]
#          [--queue-ok] [--stamp] [--task ID] [--no-wait] [--wait-max SECS]
#          [--check] <session|=session:> <text>
#   <session> is the tmux session name, bare or as '=<session>:'; every call
#   uses the exact target '=<session>:'. Works from any directory. Honours
#   TMUX_SOCKET.
#   Exit 0: sent (or, with --check, would send). Exit 1: refused or FAILED,
#   not delivered. Exit 2: usage error. Exit 3: an owner label without a verified
#   owner citation; nothing typed. Exit 4: BUSY, the box stayed busy for the
#   whole wait (or the one --no-wait attempt); nothing typed.
# Test: tests/test_relay.py (a stub tmux on PATH); tests/test_relay_send.py
#   (`test_task_stamps_and_appends_the_task_id`,
#   `test_the_default_wait_gives_up_inside_a_120s_timeout_with_its_own_code`,
#   `test_a_body_over_the_limit_is_sent_as_a_brief_path`,
#   `test_check_reports_the_stamped_text_and_types_nothing`);
#   tests/test_relay_architect_parity.py.
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
USAGE="usage: relay.sh [--no-task] [--owner] [--urgent] [--kind KIND] [--queue-ok] [--stamp] [--task ID] [--no-wait] [--wait-max SECS] [--check] <session|=session:> <text>"
# #13061: one constant each for the length limit, the poll and the default wait.
RELAY_MAX=600
POLL_S=15
WAIT_MAX_S=105
EXIT_BUSY=4
# #12897: the flags come first and are never read as the session name.
flags=()
stamp=0; task=""; nowait=0; check=0; queueok=0; kind=""
while [ $# -gt 0 ]; do
  case "$1" in
    --no-task|--owner|--urgent) flags+=("$1"); shift ;;
    --queue-ok) queueok=1; shift ;;
    --kind)
      case "${2:-}" in ''|*[!A-Za-z0-9_-]*) echo "$USAGE" >&2; exit 2 ;; esac
      kind="$2"; shift 2 ;;
    --stamp) stamp=1; shift ;;
    --task)
      case "${2:-}" in ''|*[[:space:]]*) echo "$USAGE" >&2; exit 2 ;; esac
      task="$2"; stamp=1; shift 2 ;;
    --no-wait) nowait=1; shift ;;
    --wait-max)
      case "${2:-}" in ''|*[!0-9]*) echo "$USAGE" >&2; exit 2 ;; esac
      WAIT_MAX_S=$2; shift 2 ;;
    --check) check=1; shift ;;
    --*) echo "$USAGE" >&2; exit 2 ;;
    *) break ;;
  esac
done
s="${1:-}"
text="${2:-}"
# #13061: '=name:' and a bare name name the same session.
case "$s" in =?*:) s="${s#=}"; s="${s%:}" ;; esac
if [ -z "$s" ] || [ -z "$text" ]; then
  echo "$USAGE" >&2
  exit 2
fi
[ -z "$task" ] || text="$text Task: $task"
# #9997: refuse CR, ESC and every other C0 control byte except LF and TAB
# before typing; the message names the rule, never the text.
if [ -n "$(printf '%s' "$text" | LC_ALL=C tr -d '\011\012\040-\377')" ]; then
  echo "$s CONTROL-CHAR: the text may hold no C0 control character except LF and TAB"
  exit 1
fi
t="=$s:"
T=(tmux ${TMUX_SOCKET:+-S "$TMUX_SOCKET"})
# #9997: the marker is `Architect` only; no other role is a relay of ours.
MARKER_RE='^\[([A-Za-z][A-Za-z -]* )?Architect [0-9]{2}:[0-9][0-9x]Z\]'
LEGACY_RE='^\[[^]]*supervisor[^]]*\]'
mark="$(printf '%s\n' "$text" | head -n 1 | grep -oE "$MARKER_RE")" || mark=""
stamped=0
# Sets mark to the marker for now: `[<Name> Architect HH:MMZ]`, or `[Architect HH:MMZ]` with
# no name. #13061: a mark that is not a whole marker (a failed `date`) refuses; never typed.
stamp_now() {
  mark="$(printf '[%sArchitect %s]' "${owner:+$owner }" "$(date -u +%H:%MZ)")"
  if ! [[ $mark =~ ${MARKER_RE}$ ]]; then
    echo "$s STAMP date failed; nothing typed"
    exit 1
  fi
}
# #13061: stamp only on request, only a markerless text, never over a legacy marker;
# the owner-name lookup runs only here, so an unstamped relay makes no extra python3 call.
if [ -z "$mark" ] && [ "$stamp" = 1 ] && ! printf '%s\n' "$text" | head -n 1 | grep -qE "$LEGACY_RE"; then
  if ! owner="$(python3 "$HERE/architect_config.py" owner-name)"; then
    echo "$s STAMP input=error: architect_config.py owner-name failed; nothing typed"
    exit 1
  fi
  if [ -n "$owner" ] && ! [[ $owner =~ ^[A-Za-z][A-Za-z\ -]*$ ]]; then
    echo "$s STAMP owner_name is not a marker name ([A-Za-z -]); nothing typed"
    exit 1
  fi
  stamp_now
  text="$mark $text"
  stamped=1
fi
if [ -z "$mark" ] && [ "$kind" != raw ]; then
  echo "$s NO-MARKER: the text must start with [<Name> Architect HH:MMZ] (--kind raw sends unmarked text)"
  exit 1
fi
# #10780: an owner label needs the owner's cited words; refuse before typing.
prov="$(python3 "$HERE/relay_provenance.py" check "$s" "$text")"
case $? in
  0) ;;
  3) echo "$s ${prov}"; exit 3 ;;
  *) echo "$s PROVENANCE input=error; nothing typed"; exit 1 ;;
esac
# #12897: the task reference, before the box is touched. The check's own
# stderr (a WARN line, a removed setting) reaches the caller as it is.
# #13061: --kind raw is not a relay and is never checked; every other kind is.
# The Architect's C3 ruling: the owner's voice tag leading the body is exempt.
voice=0
body="${text#"$mark"}"; body="${body#"${body%%[! ]*}"}"
case "$body" in
  "["*" via Codex"*)
    # A failed owner-name read leaves owner empty, and the check runs.
    [ -n "${owner+x}" ] || owner="$(python3 "$HERE/architect_config.py" owner-name 2>/dev/null)" || owner=""
    [ -n "$owner" ] && case "$body" in "[$owner via Codex"*) voice=1 ;; esac ;;
esac
if [ "$kind" = raw ] || [ "$voice" = 1 ]; then
  trc=0
else
  python3 "$HERE/task_tag.py" relay-check --kind task-assign --session "$s" \
    ${flags[@]+"${flags[@]}"} -- "$text" >/dev/null
  trc=$?
fi
case $trc in
  0) ;;
  3) echo "$s NO-TASK: the text names no Task: <id> ledger task; nothing typed"; exit 1 ;;
  *)
    # #12897: the mode read's own stderr (a config fault, a removed setting)
    # reaches the caller; the WARN line names the mode in force, never the file.
    tmode="$(python3 "$HERE/task_tag.py" mode)" || tmode=""
    if [ "$tmode" != warn ]; then
      echo "$s TASK-CHECK input=error; nothing typed"
      exit 1
    fi
    echo "WARN: $s task check input=error; sending (the mode in force is warn)" >&2 ;;
esac

# #13061: the brief file for a text over RELAY_MAX: <dir>/<UTC date>-<slug>.md,
# the slug from the first words after the marker, -2, -3 ... when the name is taken.
brief_dir="${RELAY_BRIEF_DIR:-$ROOT/local/briefs}"
case "$brief_dir" in /*) ;; *) brief_dir="$PWD/$brief_dir" ;; esac
brief_base() {
  local slug
  slug="$(printf '%s\n' "${text#"$mark"}" | head -n 1 | tr '[:upper:]' '[:lower:]' | tr -cs 'a-z0-9' '-' \
    | sed 's/^-*//' | cut -d- -f1-6 | cut -c1-40 | sed 's/-*$//')"
  printf '%s' "$brief_dir/$(date -u +%Y-%m-%d)-${slug:-relay}"
}
# #13061: picks the name and creates the file in one step, right before typing:
# noclobber opens with O_EXCL, so a name another relay took is never overwritten;
# that name moves on to the next -N. Sets brief; returns 1 on any other failure.
write_brief() {
  local base n=1 p
  mkdir -p "$brief_dir" || return 1
  base="$(brief_base)" || return 1
  p="$base.md"
  while ! (set -C; printf '%s\n' "$text" > "$p") 2>/dev/null; do
    [ -e "$p" ] && [ "$n" -lt 100 ] || return 1
    n=$((n + 1)); p="$base-$n.md"
  done
  brief="$p"
}
long=0
[ "${#text}" -le "$RELAY_MAX" ] || long=1

# Prints "<state>|<box text>" from input-state.py's "<pane> <state> | <text>".
box_state() {
  local out
  out="$(python3 "$HERE/input-state.py" "$t" 2>/dev/null)" || return 1
  out="$(printf '%s\n' "$out" | head -n 1)"
  local rest="${out#* }"
  local state="${rest%% *}"
  local boxtext=""
  case "$rest" in *"| "*) boxtext="${rest#*| }" ;; esac
  [ -n "$state" ] || return 1
  printf '%s|%s' "$state" "$boxtext"
}

# #13061: a busy box is polled every POLL_S seconds up to WAIT_MAX_S; any other
# non-sendable state refuses at once.
waited=0
while :; do
  if ! before="$(box_state)"; then
    echo "$s SKIP input=error"
    exit 1
  fi
  case "${before%%|*}" in
    empty|suggestion) break ;;
    busy)
      [ "$queueok" = 0 ] || break   # #13061: typed now, delivered when the turn ends
      if [ "$check" = 1 ] || [ "$nowait" = 1 ] || [ $((waited + POLL_S)) -gt "$WAIT_MAX_S" ]; then
        echo "$s BUSY input=busy after ${waited}s (a turn is running); nothing typed"
        exit "$EXIT_BUSY"
      fi
      sleep "$POLL_S"; waited=$((waited + POLL_S)) ;;
    *) echo "$s SKIP input=${before%%|*}"; exit 1 ;;
  esac
done

# rest: what is typed after the marker.
rest="${text#"$mark"}"
if [ "$check" = 1 ]; then
  if [ "$long" = 1 ]; then
    brief="$(brief_base).md"
    echo "$s CHECK would write $brief (${#text} characters, limit $RELAY_MAX)"
    rest="${mark:+ }$brief${task:+ Task: $task}"
  fi
  echo "$s CHECK box=${before%%|*} would send: $mark$rest"
  exit 0
fi
# #13061: the stamp carries the time of typing, not of the call.
if [ "$stamped" = 1 ]; then
  text="${text#"$mark"}"; stamp_now; text="$mark$text"
fi
if [ "$long" = 1 ]; then
  if ! write_brief; then
    echo "$s BRIEF-WRITE-FAILED $brief_dir; nothing typed"
    exit 1
  fi
  rest="${mark:+ }$brief${task:+ Task: $task}"
fi
send="$mark$rest"

# #14264: in copy mode (scrolled up) send-keys runs the text as commands, each opening a tmux prompt, so every
# send leaves the mode in the same tmux call. tmux drops an argument's last ";" (it ends the command); "\;" types it.
keys="$send"; case "$keys" in *\;) keys="${keys%;}\\;" ;; esac
if ! "${T[@]}" copy-mode -q -t "=$s:" \; send-keys -t "=$s:" -l "$keys"; then
  echo "$s FAILED send-keys; nothing submitted"
  exit 1
fi
sleep 1

if ! after="$(box_state)"; then
  echo "$s NOT-OURS input=error"
  exit 1
fi
boxtext="${after#*|}"
if [ "${after%%|*}" != typed ]; then
  echo "$s NOT-OURS input=${after%%|*}"
  exit 1
fi
case "$boxtext" in
  "$mark"*) ;;
  *) echo "$s NOT-OURS ${boxtext:0:70}"; exit 1 ;;
esac

if ! "${T[@]}" copy-mode -q -t "=$s:" \; send-keys -t "=$s:" Enter; then
  echo "$s FAILED Enter; the text is typed, not submitted"
  exit 1
fi
# #14264: send-keys exits 0 even into a dead pane, so "sent" needs the text gone from the box.
for _ in 1 2 3; do
  sleep 1
  left="$(box_state)" || left="error|"
  case "$left" in "$after"*) ;; *) break ;; esac
done
case "$left" in
  "$after"*) echo "$s FAILED Enter; the text is still in the box, not delivered"; exit 1 ;;
  missing\|*|error\|*) echo "$s FAILED input=${left%%|*} after Enter; delivery not confirmed, capture the pane before sending again"; exit 1 ;;
esac
echo "$s sent $(date -u +%H:%M:%SZ)"
# #13061: the Architect's relays.jsonl line (dashboard Live view) and task_steer
# entry for the first 5 distinct ledger task ids, from one item list per relay.
# Both read the full text; best effort, never fail the relay.
python3 -c 'import json, os, re, sys, time
sys.path.insert(0, sys.argv[1])
import task_tag
s, x = sys.argv[2], sys.argv[3]
ids = [m["id"] for m in task_tag.find_tasks(x)]
rec = {"ts": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "session": s, "kind": "relay",
       "text": x[:400], "task": ids[-1] if ids else None}
try:
    os.makedirs(task_tag.inbox(), exist_ok=True)
    with open(os.path.join(task_tag.inbox(), "relays.jsonl"), "a", encoding="utf-8") as f:
        f.write(json.dumps(rec) + "\n")
except OSError:
    pass
refs = list(dict.fromkeys(re.findall(r"\b[a-z][a-z0-9]{1,7}-T[0-9a-z]{2,3}\b", x)))[:5]
if refs:
    import task_steer
    try:
        items = task_steer.list_items()
    except Exception:
        items = None
    for r in refs if items is not None else []:
        task_steer.append(r, "relayed to %s: %s" % (s, x[:120]), "tm-architect", items=items)' \
  "$HERE" "$s" "$text" >/dev/null 2>&1 || true
