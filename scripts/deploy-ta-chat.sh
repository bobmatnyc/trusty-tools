#!/usr/bin/env bash
#
# deploy-ta-chat.sh — deploy one commit of the chat prototype
# (crates/trusty-assistants/prototype/chat/) to the running ta-chat (#12453).
#
# Why: the LaunchAgent com.bobmatnyc.ta-chat runs server.py from a copied
#   snapshot under the app support dir, with the deployed commit in a
#   SOURCE_SHA file there. Copying it by hand drifts from any one commit and
#   can delete the server's state; one command copies one exact commit.
# What: requires --git-rev, a full 40-hex commit sha in --repo (default: this
#   checkout). It extracts that commit's chat folder with `git archive` into a
#   mktemp dir, so the working tree, clean or dirty, is never read. Then
#     rsync -a --delete <tmp>/chat/ <dest>/
#   with these excluded, so they are not copied and --delete never removes
#   them in <dest>:
#     test_*.py      the test files, not run by the server
#     __pycache__/   bytecode Python writes beside each module
#     /.run/         the server's runtime dir: ledger.jsonl, server.pid,
#                    server.log, attachments/ (server.py, the old layout)
#     /SOURCE_SHA    written by this script after the copy
#     *.bak-*        the owner's backups of earlier hand-copied deploys
#   It then writes the sha and a newline to <dest>/SOURCE_SHA (through a temp
#   file and mv) and runs
#     launchctl kickstart -k gui/<uid>/com.bobmatnyc.ta-chat
#   unless --no-restart. --dry-run prints the rsync plan
#   (--dry-run --itemize-changes) and the steps it would take, and changes
#   nothing in <dest>. <dest> must already hold a server.py, so a wrong
#   --dest cannot be emptied by --delete. The temp dir is removed on exit.
# Test: scripts/deploy-ta-chat_selftest.sh.
#
# Usage: scripts/deploy-ta-chat.sh --git-rev SHA [--repo DIR] [--dest DIR]
#            [--no-restart] [--dry-run]
#   --git-rev SHA   the commit to deploy: 40 lowercase hex characters
#   --repo DIR      the git repository holding SHA (default: this checkout)
#   --dest DIR      the deployed chat folder (default: the LaunchAgent's, under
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

TMP="$(mktemp -d "${TMPDIR:-/tmp}/deploy-ta-chat.XXXXXX")"
# shellcheck disable=SC2329  # invoked through the trap below
cleanup() { rm -rf "$TMP"; }
trap cleanup EXIT

# The commit's own tree, never the working tree: the archive reads the object store.
git -C "$REPO" archive --format=tar "$SHA" "$CHAT_PATH" | tar -x -C "$TMP"
SRC="$TMP/$CHAT_PATH"
[ -f "$SRC/server.py" ] || die "archive of $SHA did not yield $CHAT_PATH/server.py"

RSYNC=(rsync -a --delete
  --exclude 'test_*.py' --exclude '__pycache__/' --exclude '/.run/'
  --exclude '/SOURCE_SHA' --exclude '*.bak-*')
KICK=(launchctl kickstart -k "gui/$(id -u)/$LABEL")

if [ "$DRY" -eq 1 ]; then
  echo "dry run: $SHA -> $DEST"
  "${RSYNC[@]}" --dry-run --itemize-changes "$SRC/" "$DEST/"
  echo "would write $SHA to $DEST/SOURCE_SHA"
  if [ "$RESTART" -eq 1 ]; then echo "would run: ${KICK[*]}"; else echo "would not restart (--no-restart)"; fi
  exit 0
fi

"${RSYNC[@]}" "$SRC/" "$DEST/" || die "rsync to $DEST failed; SOURCE_SHA not written"
printf '%s\n' "$SHA" > "$DEST/.SOURCE_SHA.tmp"
mv -f "$DEST/.SOURCE_SHA.tmp" "$DEST/SOURCE_SHA"
echo "deployed $SHA to $DEST"
if [ "$RESTART" -eq 1 ]; then
  "${KICK[@]}" || die "copied, but ${KICK[*]} failed"
  echo "restarted $LABEL"
else
  echo "not restarted (--no-restart)"
fi
