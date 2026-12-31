#!/usr/bin/env bash
#
# deploy-ta-chat.sh — deploy one commit of the chat prototype
# (crates/trusty-assistants/prototype/chat/) and every repo tree it serves to
# the running ta-chat (#12453, #13227).
#
# Why: the LaunchAgent com.bobmatnyc.ta-chat runs server.py from a copied
#   snapshot under the app support dir, with the deployed commit in a
#   SOURCE_SHA file there. Copying it by hand drifts from any one commit and
#   can delete the server's state; one command copies one exact commit.
# What: requires --git-rev, a full 40-hex commit sha in --repo (default: this
#   checkout). <dest> must end in the chat path; the part before it is the
#   src-root. It extracts that commit's chat folder with `git archive` into a
#   mktemp dir, so the working tree, clean or dirty, is never read, and reads
#   the served trees from the commit's own design_assets.py
#   (`python3 -I design_assets.py --served-trees`, #13227): a header line
#   `served-trees v1`, then one tree per line. No header (a commit before
#   #13227), no tree, or a src-root inside a git work tree is refused before
#   anything is copied. It extracts those
#   trees from the same commit and, for the chat folder and each tree T,
#     rsync -a --delete <tmp>/T/ <src-root>/T/
#   with these excluded, so they are not copied and --delete never removes
#   them in <dest>:
#     test_*.py      the test files, not run by the server
#     __pycache__/   bytecode Python writes beside each module
#     /.run/         the server's runtime dir: ledger.jsonl, server.pid,
#                    server.log, attachments/ (server.py, the old layout)
#     /SOURCE_SHA    written by this script after the copy
#     *.bak-*        the owner's backups of earlier hand-copied deploys
#   Only after every tree is copied does it write the sha and a newline to
#   <dest>/SOURCE_SHA (through a temp file and mv), so the sha names the whole
#   src-root, and, unless --no-restart, restarts gui/<uid>/com.bobmatnyc.ta-chat
#   gracefully (#14797): `launchctl kill TERM`, a wait of up to
#   STOP_WAIT_SECS (default 20, env TA_CHAT_STOP_WAIT_SECS) for the old pid
#   to leave `launchctl print`, then a plain `launchctl kickstart` and a
#   check for a new pid. An old pid still there after the wait prints
#   HUNG pid=<pid> and exits 1 with no further signal; a new pid from
#   KeepAlive during the wait counts as restarted; a job not running gets
#   the kickstart only. --dry-run prints the rsync plan
#   (--dry-run --itemize-changes) and the steps it would take, and changes
#   nothing in <dest>. <dest> must already hold a server.py, so a wrong
#   --dest cannot be emptied by --delete. The temp dir is removed on exit.
# Test: scripts/deploy-ta-chat_selftest.sh.
#
# Usage: scripts/deploy-ta-chat.sh --git-rev SHA [--repo DIR] [--dest DIR]
#            [--no-restart] [--dry-run]
#   --git-rev SHA   the commit to deploy: 40 lowercase hex characters
#   --repo DIR      the git repository holding SHA (default: this checkout)
#   --dest DIR      the deployed chat folder, <src-root>/<chat path> (default:
#                   the LaunchAgent's, under
#                   $HOME/Library/Application Support/trusty-assistants/src-root)
#   --no-restart    copy and write SOURCE_SHA; do not kickstart the agent
#   --dry-run       print the plan; copy, write and restart nothing
# Exit: 0 deployed (or planned); 1 a refusal or a failed step; 2 bad usage.
# Portability: bash 3.2 (macOS); rsync 2.6.9-compatible (openrsync).

# #7812: re-exec under bash when started from zsh (the harness shell).
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

CHAT_PATH="crates/trusty-assistants/prototype/chat"
LABEL="com.bobmatnyc.ta-chat"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

die() { echo "deploy-ta-chat: $1" >&2; exit "${2:-1}"; }
usage() { sed -n '/^# Usage:/,/^# Exit:/p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2; }

SHA=""
REPO="$SCRIPT_DIR/.."
DEST="$HOME/Library/Application Support/trusty-assistants/src-root/$CHAT_PATH"
RESTART=1
DRY=0
while [ $# -gt 0 ]; do
  case "$1" in
    --git-rev) [ $# -ge 2 ] || die "--git-rev needs a value" 2; SHA="$2"; shift 2 ;;
    --repo) [ $# -ge 2 ] || die "--repo needs a value" 2; REPO="$2"; shift 2 ;;
    --dest) [ $# -ge 2 ] || die "--dest needs a value" 2; DEST="$2"; shift 2 ;;
    --no-restart) RESTART=0; shift ;;
    --dry-run) DRY=1; shift ;;
    -h|--help) usage ;;
    *) echo "deploy-ta-chat: unknown argument: $1" >&2; usage ;;
  esac
done

[ -n "$SHA" ] || die "--git-rev is required" 2
printf '%s' "$SHA" | grep -Eq '^[0-9a-f]{40}$' \
  || die "--git-rev must be a full 40-character lowercase hex commit sha, got: $SHA" 2
git -C "$REPO" rev-parse --git-dir >/dev/null 2>&1 || die "not a git repository: $REPO"
git -C "$REPO" cat-file -e "$SHA^{commit}" 2>/dev/null || die "commit $SHA is not in $REPO (fetch it first)"
git -C "$REPO" cat-file -e "$SHA:$CHAT_PATH/server.py" 2>/dev/null \
  || die "commit $SHA has no $CHAT_PATH/server.py"
[ -d "$DEST" ] || die "destination is not a directory: $DEST"
[ -f "$DEST/server.py" ] || die "destination holds no server.py, refusing to sync into it: $DEST"
# #13227: server.py reads the served trees at <chat>/../../../.., so the src-root is <dest> less the chat path.
DEST="${DEST%/}"
ROOT="${DEST%/"$CHAT_PATH"}"
[ "$ROOT" != "$DEST" ] && [ -n "$ROOT" ] || die "destination does not end in /$CHAT_PATH, so it has no src-root: $DEST"
# #13227: a src-root inside a checkout would lose its gitignored files (node_modules) to --delete.
if git -C "$ROOT" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  die "src-root is inside a git work tree, refusing to sync into it: $ROOT"
fi
command -v python3 >/dev/null 2>&1 || die "python3 is needed to read the served trees"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/deploy-ta-chat.XXXXXX")"
# shellcheck disable=SC2329  # invoked through the trap below
cleanup() { rm -rf "$TMP"; }
trap cleanup EXIT

# The commit's own tree, never the working tree: the archive reads the object store.
git -C "$REPO" archive --format=tar "$SHA" "$CHAT_PATH" | tar -x -C "$TMP"
SRC="$TMP/$CHAT_PATH"
[ -f "$SRC/server.py" ] || die "archive of $SHA did not yield $CHAT_PATH/server.py"

# #13227: the served-tree list is the commit's own allow-list, never a copy kept here.
TREES_OUT="$(python3 -I "$SRC/design_assets.py" --served-trees)" \
  || die "commit $SHA: design_assets.py --served-trees failed; it lists an asset outside its trees"
# #13227: a pre-#13227 design_assets.py prints nothing and exits 0; refuse it, and an empty list.
[ "$(printf '%s\n' "$TREES_OUT" | sed -n 1p)" = "served-trees v1" ] \
  || die "commit $SHA: design_assets.py --served-trees printed no 'served-trees v1' header; it predates #13227"
TREES_OUT="$(printf '%s\n' "$TREES_OUT" | sed 1d)"
[ -n "$(printf '%s' "$TREES_OUT" | tr -d '[:space:]')" ] || die "commit $SHA: design_assets.py names no served tree"
TREES=("$CHAT_PATH")
while IFS= read -r tree; do
  [ -n "$tree" ] || continue
  case "$tree" in /*|*..*|*//*|./*) die "commit $SHA: refusing served tree path: $tree" ;; esac
  for seen in "${TREES[@]}"; do
    case "$tree/" in "$seen/"*) die "commit $SHA: served tree $tree overlaps $seen" ;; esac
    case "$seen/" in "$tree/"*) die "commit $SHA: served tree $tree overlaps $seen" ;; esac
  done
  [ "$(git -C "$REPO" cat-file -t "$SHA:$tree" 2>/dev/null)" = tree ] \
    || die "commit $SHA has no served tree $tree"
  git -C "$REPO" archive --format=tar "$SHA" "$tree" | tar -x -C "$TMP"
  TREES+=("$tree")
done <<< "$TREES_OUT"

RSYNC=(rsync -a --delete
  --exclude 'test_*.py' --exclude '__pycache__/' --exclude '/.run/'
  --exclude '/SOURCE_SHA' --exclude '*.bak-*')
# See #14797: graceful stop and start (TERM, bounded wait, plain kickstart).
JOB="gui/$(id -u)/$LABEL"
STOP=(launchctl kill TERM "$JOB")
KICK=(launchctl kickstart "$JOB")
STOP_WAIT_SECS="${TA_CHAT_STOP_WAIT_SECS:-20}"
START_WAIT_SECS=10
case "$STOP_WAIT_SECS" in ''|*[!0-9]*) die "TA_CHAT_STOP_WAIT_SECS must be whole seconds, got: $STOP_WAIT_SECS" 2 ;; esac

# read_pid: sets PID to the job's pid from `launchctl print`, empty when not
# running. #14797: only exit 113 (launchd's "Could not find service") means
# not running; any other failure exits 1 before a signal or kickstart.
read_pid() {
  local out rc=0
  out="$(launchctl print "$JOB" 2>&1)" || rc=$?
  case "$rc" in
    0) PID="$(printf '%s\n' "$out" | awk '$1 == "pid" && $2 == "=" { print $3; exit }')" ;;
    113) PID="" ;;
    *) die "launchctl print $JOB failed (exit $rc): $(printf '%s\n' "$out" | tail -n 1); stopping" ;;
  esac
}

# restart: stop the running pid with TERM, wait, start; exits 1 on a hung pid.
restart() {
  local old new waited=0
  read_pid; old="$PID"
  if [ -n "$old" ]; then
    "${STOP[@]}" || die "copied, but ${STOP[*]} failed"
    while read_pid; new="$PID"; [ "$new" = "$old" ]; do
      if [ "$waited" -ge "$STOP_WAIT_SECS" ]; then
        echo "HUNG pid=$old"
        die "pid $old still running ${STOP_WAIT_SECS}s after TERM; not restarted"
      fi
      sleep 1
      waited=$((waited + 1))
    done
    if [ -n "$new" ]; then
      echo "restarted $LABEL by KeepAlive: pid $old -> $new"
      return 0
    fi
  fi
  "${KICK[@]}" || die "copied, but ${KICK[*]} failed"
  waited=0
  while read_pid; new="$PID"; [ -z "$new" ] || [ "$new" = "$old" ]; do
    [ "$waited" -lt "$START_WAIT_SECS" ] || die "${KICK[*]} gave no new pid within ${START_WAIT_SECS}s"
    sleep 1
    waited=$((waited + 1))
  done
  echo "restarted $LABEL: pid ${old:-none} -> $new"
}

if [ "$DRY" -eq 1 ]; then
  echo "dry run: $SHA -> $ROOT"
  mkdir -p "$TMP/.none"
  for tree in "${TREES[@]}"; do
    echo "tree $tree:"
    # A tree new to <src-root> is planned against an empty dir: every file would be created.
    to="$ROOT/$tree"; [ -d "$to" ] || to="$TMP/.none"
    "${RSYNC[@]}" --dry-run --itemize-changes "$TMP/$tree/" "$to/"
  done
  echo "would write $SHA to $DEST/SOURCE_SHA"
  if [ "$RESTART" -eq 1 ]; then
    echo "would run: ${STOP[*]} (if the job is running)"
    echo "would wait up to ${STOP_WAIT_SECS}s for the old pid to exit; still there: print HUNG pid=<pid>, exit 1"
    echo "would run: ${KICK[*]} (unless KeepAlive already started a new pid), then check for a new pid"
  else
    echo "would not restart (--no-restart)"
  fi
  exit 0
fi

for tree in "${TREES[@]}"; do
  mkdir -p "$ROOT/$tree"
  "${RSYNC[@]}" "$TMP/$tree/" "$ROOT/$tree/" || die "rsync to $ROOT/$tree failed; SOURCE_SHA not written"
done
printf '%s\n' "$SHA" > "$DEST/.SOURCE_SHA.tmp"
mv -f "$DEST/.SOURCE_SHA.tmp" "$DEST/SOURCE_SHA"
echo "deployed $SHA to $ROOT: ${TREES[*]}"
if [ "$RESTART" -eq 1 ]; then
  restart
else
  echo "not restarted (--no-restart)"
fi
