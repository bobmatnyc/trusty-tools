#!/usr/bin/env bash
#
# install-ta-mac-app.sh — install a built, signed Mac app at one fixed path,
# or bring the previous one back.
#
# Why: `assistants-app-native/NativeSession/build-app.sh` leaves its result in
#   the checkout. Without one install step the app in /Applications, and the
#   Dock tile that points to it, stay on an old build.
# What: checks the build, copies the installed app to a rollback folder, puts a
#   verified copy of the build beside the target, and exchanges the two
#   `Contents` folders with one rename call. The bundle folder itself stays, so
#   a Dock tile keeps pointing to it. The target is a complete app at every
#   moment; a signal or a crash leaves the old or the new one.
#   - Commit: build-app.sh writes `TrustySourceCommit` into Info.plist, only
#     from a checkout without changes. The signature seals that file.
#   - Rollback copies are folders without the `.app` ending, so macOS does not
#     offer them as apps. `--rollback` uses the newest one and then deletes it,
#     so a second `--rollback` goes one app further back.
#   - It never quits the app, never runs enroll.swift, never prints an
#     enrollment file and never touches the Dock.
#   - #14907: the app was "Trusty Native.app". With no app at the target, an
#     install renames the old bundle in the same folder to the target first
#     (never replacing a path), so its Dock tile and rollback copies carry over.
#     It renames only a valid app with the build's bundle id.
#   - An app at the target with another bundle id is never replaced, also not
#     by --rollback: "~/Applications/Trusty Assistants.app" is a different app.
# Test: scripts/install_ta_mac_app_selftest.sh
#
# Usage:
#   scripts/install-ta-mac-app.sh [--source APP] [options]
#   scripts/install-ta-mac-app.sh --rollback [options]
#
#   --source APP           the build (default: build-app.sh's result here)
#   --target APP           default "/Applications/Trusty Assistants.app"; another
#                          target also needs --rollback-dir
#   --rename-from APP      the app's old path in the target's folder; default
#                          "/Applications/Trusty Native.app" for the default target
#   --rollback-dir DIR     default <config dir>/.trusty-tools/ta-mac-app-rollback
#   --branch-build COMMIT  allow a build that is not on origin/main or not
#                          green; COMMIT is the full hash the build records
#   --first-install        allow an install where no app is installed yet
#   --rollback             bring the last replaced app back
#   --dry-run              do all checks, change nothing
#
# Exit: 0 installed, unchanged or dry run passed; 1 refused or failed; 2 usage;
#       3 installed, but the clean-up failed; 129/130/143 ended by a signal.
#       From the first copy on, the last line of every end names the app in
#       place, read from the target: new, restored, old, damaged or none.
# Portability: macOS, bash 3.2.

# #7812: re-exec under bash when started from zsh.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
readonly DEFAULT_TARGET="/Applications/Trusty Assistants.app"
readonly OLD_DEFAULT_TARGET="/Applications/Trusty Native.app" # #14907: the name before
readonly KEEP=3

source_app="$SCRIPT_DIR/../assistants-app-native/Trusty Assistants.app"
target="$DEFAULT_TARGET"
rollback_dir=""
rename_from=""
branch_commit=""
first_install=0
rollback=0
dry_run=0

say() { printf '%s\n' "$*"; }
die() {
  printf 'REFUSED: %s\n' "$1" >&2
  exit 1
}
usage() {
  printf 'error: %s\n' "$1" >&2
  printf 'Read the header of %s for the options.\n' "$0" >&2
  exit 2
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --source | --target | --rollback-dir | --branch-build | --rename-from)
      [ "$#" -ge 2 ] && [ -n "$2" ] || usage "$1 needs a value"
      case "$1" in
        --source) source_app="$2" ;;
        --target) target="$2" ;;
        --rollback-dir) rollback_dir="$2" ;;
        --branch-build) branch_commit="$2" ;;
        --rename-from) rename_from="$2" ;;
      esac
      shift 2 ;;
    --first-install) first_install=1; shift ;;
    --rollback) rollback=1; shift ;;
    --dry-run) dry_run=1; shift ;;
    *) usage "unknown argument: $1" ;;
  esac
done

if [ -n "$branch_commit" ] && ! [[ "$branch_commit" =~ ^[0-9a-f]{40}$ ]]; then
  usage "--branch-build needs the full commit, 40 lower-case hex digits"
fi
if [ "$rollback" = 1 ] && { [ -n "$branch_commit" ] || [ "$first_install" = 1 ]; }; then
  usage "--rollback takes neither --branch-build nor --first-install"
fi
if [ -z "$rollback_dir" ]; then
  [ "$target" = "$DEFAULT_TARGET" ] || usage "--target needs its own --rollback-dir"
fi
if [ -z "$rename_from" ] && [ "$target" = "$DEFAULT_TARGET" ]; then rename_from="$OLD_DEFAULT_TARGET"; fi
[ "$(uname -s)" = "Darwin" ] || usage "this script is for macOS"
for tool in codesign ditto plutil python3 shasum; do
  command -v "$tool" > /dev/null || usage "$tool is not on PATH"
done
# #11821: the config dir is set per install, so ask the resolver; no fallback.
if [ -z "$rollback_dir" ]; then
  config_dir="$(python3 -I "$SCRIPT_DIR/lib/install_paths.py" \
    | awk -F'\t' '$1 == "config_dir" && $2 ~ /^\// { print $2 }')" || config_dir=""
  [ -n "$config_dir" ] || die "the config dir cannot be resolved by scripts/lib/install_paths.py."
  rollback_dir="$config_dir/.trusty-tools/ta-mac-app-rollback"
fi

# One verb per process, so a failure has one meaning.
# `lock` takes the lock on descriptor 9, which this shell keeps open.
fs_step() {
  python3 -I - "$@" <<'PYTHON'
import ctypes
import errno
import fcntl
import os
import sys

verb, *paths = sys.argv[1:]
if verb == "lock":
    try:
        fcntl.flock(9, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError as err:
        sys.exit(f"lock: {err.strerror}")
    sys.exit(0)
# Darwin renamex_np: RENAME_SWAP exchanges two paths, RENAME_EXCL never replaces.
flag = {"swap": 2, "create": 4}[verb]
libc = ctypes.CDLL(None, use_errno=True)
if libc.renamex_np(os.fsencode(paths[0]), os.fsencode(paths[1]), flag) != 0:
    err = ctypes.get_errno()
    hint = ""
    if err == errno.EPERM:
        hint = " (allow this terminal in System Settings > Privacy & Security > App Management)"
    sys.exit(f"{verb}: {os.strerror(err)}{hint}")
PYTHON
}

# Why: the new app must use the keys of the installed one. #14939: enroll.swift
#   wrote its fields in any order, so the same keys differed byte for byte.
# What: reads <file> in both bundles as a JSON object and compares publicKey,
#   user and uid by value. Non-zero, with the reason on stderr, when a value
#   differs, a field is missing or a file is not a JSON object. Prints no value.
# Test: scripts/install_ta_mac_app_selftest.sh, cases other-enrollment to
#   enrollment-unparsable.
same_keys() { # <file name> <new app> <installed app>
  python3 -I - "$1" "$2/Contents/Resources/$1" "$3/Contents/Resources/$1" <<'PYTHON'
import json
import sys

name, new_path, old_path = sys.argv[1:]
apps = {}
for side, path in (("new", new_path), ("installed", old_path)):
    try:
        with open(path, encoding="utf-8") as f:
            apps[side] = json.load(f)
    except (OSError, ValueError):
        apps[side] = None
    if not isinstance(apps[side], dict):
        sys.exit(f"{name} of the {side} app is not a JSON object.")
for field in ("publicKey", "user", "uid"):
    for side in ("new", "installed"):
        if field not in apps[side]:
            sys.exit(f"{name} of the {side} app has no {field}.")
    if apps["new"][field] != apps["installed"][field]:
        sys.exit(f"{name} differs from the installed one in {field}, so this app would use other keys.")
PYTHON
}

plist_value() { # <bundle> <key>: the value, or nothing
  local value
  value="$(plutil -extract "$2" raw -o - "$1/Contents/Info.plist" 2> /dev/null)" || value=""
  printf '%s' "$value"
}

# Fill SEEN_* from a bundle. Non-zero, with SEEN_WHY, when it is not a complete
# app with a valid signature of an Apple-issued team.
inspect() {
  local bundle="$1" details program
  SEEN_WHY="" SEEN_HASH="" SEEN_TEAM="" SEEN_IDENTIFIER="" SEEN_COMMIT="" SEEN_SUM=""
  if ! details="$(codesign --verify --strict --deep "$bundle" 2>&1)"; then
    SEEN_WHY="its signature does not verify: $details"
    return 1
  fi
  if ! details="$(codesign -dvvv "$bundle" 2>&1)"; then
    SEEN_WHY="its signature cannot be read"
    return 1
  fi
  SEEN_HASH="$(sed -n 's/^CDHash=//p' <<< "$details")"
  SEEN_TEAM="$(sed -n 's/^TeamIdentifier=//p' <<< "$details")"
  if ! [[ "$SEEN_HASH" =~ ^[0-9a-f]{40}$ ]]; then
    SEEN_WHY="its signature has no code hash"
    return 1
  fi
  if ! [[ "$SEEN_TEAM" =~ ^[A-Z0-9]{10}$ ]] \
    || ! codesign --verify --strict \
      "-R=anchor apple generic and certificate leaf[subject.OU] = \"$SEEN_TEAM\"" "$bundle" 2> /dev/null; then
    SEEN_WHY="it is not signed by an Apple-issued signing team"
    return 1
  fi
  SEEN_IDENTIFIER="$(plist_value "$bundle" CFBundleIdentifier)"
  SEEN_COMMIT="$(plist_value "$bundle" TrustySourceCommit)"
  program="$(plist_value "$bundle" CFBundleExecutable)"
  if [ -z "$SEEN_IDENTIFIER" ] || [ -z "$program" ] || [ ! -f "$bundle/Contents/MacOS/$program" ]; then
    SEEN_WHY="its Info.plist names no bundle id or no program"
    return 1
  fi
  SEEN_SUM="$(shasum -a 256 "$bundle/Contents/MacOS/$program" | cut -d ' ' -f 1)"
  if ! [[ "$SEEN_SUM" =~ ^[0-9a-f]{64}$ ]]; then
    SEEN_WHY="the sum of its program cannot be read"
    return 1
  fi
}

# Refuse while any process runs from the target. A list without this script's
# own process was not really read, so it refuses too.
refuse_running() {
  local listing pid path hit="" unread="the process list cannot be read, so the app may be running." seen=0
  listing="$(ps -axww -o pid=,command=)" || die "$unread"
  while read -r pid path; do
    if [ "$pid" = "$$" ]; then seen=1; fi
    case "$path" in *"$installed/Contents/"*) hit="$hit $pid" ;; esac
  done <<< "$listing" || die "$unread"
  [ "$seen" = 1 ] || die "$unread"
  # The app may have been opened through another spelling of the same path.
  seen=0
  listing="$(ps -axww -o pid=,comm=)" || die "$unread"
  while read -r pid path; do
    if [ "$pid" = "$$" ]; then seen=1; fi
    case "$path" in
      "$installed"/*) ;; # already counted
      */Contents/MacOS/*) if [ "$path" -ef "$installed/$OLD_PROGRAM" ]; then hit="$hit $pid"; fi ;;
    esac
  done <<< "$listing" || die "$unread"
  [ "$seen" = 1 ] || die "$unread"
  [ -z "$hit" ] || die "the app is running (process$hit).
It was not replaced, and the build is kept at: $source_app
Quit the app yourself, then run the same command again."
}

# The commit must be on main at GitHub, and each check there must have passed.
require_green_main() {
  local commit="$1" remote slug status checks kind sender name state conclusion gate=0 rows=0 total="unknown"
  command -v gh > /dev/null || die "gh is not on PATH, so the state of commit $commit cannot be checked."
  remote="$(git -C "$SCRIPT_DIR" remote get-url origin)" || die "this checkout has no remote named origin."
  slug="$(sed -nE 's#^.*github\.com[:/]([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)$#\1#p' <<< "$remote")"
  slug="${slug%.git}"
  [ -n "$slug" ] || die "the remote origin is not a GitHub repository."
  # main compared with the commit: "ahead" or "identical" means main contains it.
  status="$(gh api "repos/$slug/compare/$commit...main?per_page=1" --jq .status)" \
    || die "GitHub did not answer whether commit $commit is on origin/main."
  case "$status" in
    ahead | identical) ;;
    *) die "commit $commit of the build is not on origin/main (compare: $status).
For a tested branch build, add: --branch-build $commit" ;;
  esac
  checks="$(gh api --paginate "repos/$slug/commits/$commit/check-runs?per_page=100" \
    --jq '(["total", .total_count] | @tsv), (.check_runs[]
      | ["row", (.app.slug // "none"), (.name // "none"), (.status // "none"), (.conclusion // "none")] | @tsv)')" \
    || die "GitHub did not list the checks of commit $commit."
  while IFS=$'\t' read -r kind sender name state conclusion; do
    # Each page repeats the total in its second field.
    if [ "$kind" = "total" ]; then total="$sender"; fi
    [ "$kind" = "row" ] || continue
    rows=$((rows + 1))
    [ "$sender" = "github-actions" ] || continue
    # A message sender, not a check; the job it reports has its own row.
    case "$name" in "Notify on red main"*) continue ;; esac
    case "$state/$conclusion" in
      completed/success) if [ "$name" = "CI gate" ]; then gate=1; fi ;;
      completed/skipped | completed/neutral) ;;
      *) die "CI of commit $commit is not green: \"$name\" is $state/$conclusion." ;;
    esac
  done <<< "$checks"
  [ "$rows" = "$total" ] || die "GitHub sent $rows of ${total:-unknown} checks of commit $commit. Run again later."
  [ "$gate" = 1 ] || die "CI of commit $commit is not green: no successful \"CI gate\"."
}

# Copy a verified bundle's Contents and prove the copy is the same signed app.
copy_verified() { # <from> <to> <code hash>
  mkdir -p "$2" || die "the folder $2 cannot be made."
  ditto "$1/Contents" "$2/Contents" || die "the copy to $2 failed."
  inspect "$2" || die "the copy at $2 is damaged: $SEEN_WHY"
  [ "$SEEN_HASH" = "$3" ] || die "the copy at $2 is not the app that was checked."
}

list_copies() { # rollback copies, oldest first
  local copy
  for copy in "$rollback_dir"/[0-9][0-9][0-9][0-9][0-9][0-9]-*; do
    if [ -d "$copy" ]; then printf '%s\n' "$copy"; fi
  done
}

name_of() { if [ -n "$1" ]; then printf '%s' "$1"; else printf 'not recorded'; fi; }

# ---- paths and lock -------------------------------------------------------

case "$target" in *.app) ;; *) usage "--target must end in .app" ;; esac
parent="$(cd "$(dirname "$target")" 2> /dev/null && pwd -P)" || die "the folder of $target does not exist."
target="$parent/$(basename "$target")"
[ ! -L "$target" ] || die "$target is a link, not an app."
# The app now in place: the target, or its old path until the rename (#14907).
installed="$target"
if [ -n "$rename_from" ] && [ "$rollback" = 0 ] && [ ! -e "$target" ] && [ -e "$rename_from" ]; then
  [ ! -L "$rename_from" ] && [ -d "$rename_from/Contents" ] || die "$rename_from is not an app, so it is not renamed."
  [ "$(cd "$(dirname "$rename_from")" 2> /dev/null && pwd -P)" = "$parent" ] \
    || die "$rename_from is not in the folder of $target, so it is not renamed."
  installed="$parent/$(basename "$rename_from")"
fi
stage="$parent/.ta-mac-app-stage"
# The lock is on the folder itself, so it leaves no file and ends with this run.
exec 9< "$parent"
fs_step lock || die "another install into $parent is running."
# Left over from a run that was killed; the lock proves that it has ended.
# Neither path is ever the only copy of an app that was installed.
incoming="$rollback_dir/.incoming"
clear_leftovers() { rm -rf -- "${stage:?}" "${incoming:?}"; }
if [ "$dry_run" = 0 ]; then
  clear_leftovers || die "the leftovers of an earlier run cannot be deleted: $stage, $incoming"
fi

# ---- the installed app ----------------------------------------------------

old_present=0 old_valid=0 OLD_PROGRAM="Contents/MacOS/none"
OLD_HASH="" OLD_TEAM="" OLD_IDENTIFIER="" OLD_COMMIT="" OLD_SUM=""
if [ -e "$installed" ]; then
  old_present=1
  [ -d "$installed/Contents" ] || die "$installed exists but is not an app."
  OLD_PROGRAM="Contents/MacOS/$(plist_value "$installed" CFBundleExecutable)"
  if inspect "$installed"; then
    old_valid=1
    OLD_HASH="$SEEN_HASH" OLD_TEAM="$SEEN_TEAM" OLD_IDENTIFIER="$SEEN_IDENTIFIER"
    OLD_COMMIT="$SEEN_COMMIT" OLD_SUM="$SEEN_SUM"
  elif [ "$installed" != "$target" ]; then
    die "the app at $installed is damaged, so it is not renamed: $SEEN_WHY"
  elif [ "$rollback" = 0 ]; then
    die "the installed app is damaged: $SEEN_WHY
It would be a useless rollback copy. Bring the last good one back with --rollback."
  fi
fi

# ---- the app to install ---------------------------------------------------

if [ "$rollback" = 1 ]; then
  source_app=""
  while IFS= read -r copy; do
    # A run that ended early leaves a copy of the app that is still installed.
    case "$copy" in *-"${OLD_HASH:-none}") ;; *) source_app="$copy" ;; esac
  done <<< "$(list_copies)"
  [ -n "$source_app" ] || die "there is no older app in $rollback_dir."
  what="the rollback copy $source_app"
else
  what="the build $source_app"
  [ -d "$source_app/Contents" ] || die "there is no app at $source_app."
  [ ! "$source_app" -ef "$target" ] || die "the build and the target are the same app."
  source_app="$(cd "$source_app" && pwd -P)"
fi
inspect "$source_app" || die "$what cannot be used: $SEEN_WHY"
NEW_HASH="$SEEN_HASH" NEW_TEAM="$SEEN_TEAM" NEW_IDENTIFIER="$SEEN_IDENTIFIER"
NEW_COMMIT="$SEEN_COMMIT" NEW_SUM="$SEEN_SUM"
# #14907: another app at the path, even a damaged one, is never replaced.
if [ "$old_present" = 1 ]; then
  found_identifier="$(plist_value "$installed" CFBundleIdentifier)"
  if [ -n "$found_identifier" ] && [ "$found_identifier" != "$NEW_IDENTIFIER" ]; then
    die "the bundle id differs: installed $found_identifier, new $NEW_IDENTIFIER.
$installed is another app, so it is not replaced."
  fi
fi

if [ "$rollback" = 0 ]; then
  if [ "$old_present" = 0 ] && [ "$first_install" = 0 ]; then
    die "no app is installed at $target, so nothing can be compared.
If this is the first install on this Mac, add: --first-install"
  fi
  if [ "$old_present" = 1 ] && [ "$first_install" = 1 ]; then
    die "an app is already installed at $target. Run again without --first-install."
  fi
  [[ "$NEW_COMMIT" =~ ^[0-9a-f]{40}$ ]] || die "the build records no commit.
Build it again with build-app.sh from a checkout without uncommitted changes."
  if [ -n "$branch_commit" ] && [ "$branch_commit" != "$NEW_COMMIT" ]; then
    die "the build records commit $NEW_COMMIT, not $branch_commit."
  fi
fi

for file in enrollment.json mac-unlock.json; do
  [ -f "$source_app/Contents/Resources/$file" ] || die "$what has no $file."
done
if [ "$old_valid" = 1 ]; then
  [ "$NEW_IDENTIFIER" = "$OLD_IDENTIFIER" ] \
    || die "the bundle id differs: installed $OLD_IDENTIFIER, new $NEW_IDENTIFIER."
  [ "$NEW_TEAM" = "$OLD_TEAM" ] || die "the signing team differs: installed $OLD_TEAM, new $NEW_TEAM."
  for file in enrollment.json mac-unlock.json; do
    # #14939: by value, not by bytes; the key order of the file carries no meaning.
    reason="$(same_keys "$file" "$source_app" "$installed" 2>&1)" || die "$reason"
  done
fi

if [ "$rollback" = 0 ]; then
  if [ -n "$branch_commit" ]; then
    say "NOTE: branch build. Neither origin/main nor CI was checked for commit $NEW_COMMIT."
  else
    require_green_main "$NEW_COMMIT"
  fi
fi

# ---- report ---------------------------------------------------------------

if [ "$old_valid" = 1 ]; then
  say "Old commit:  $(name_of "$OLD_COMMIT")"
  say "Old program: sha256 $OLD_SUM"
elif [ "$old_present" = 1 ]; then
  say "Old app:     damaged, so it is neither compared nor kept."
else
  say "Old app:     none. Bundle id, signing team and enrollment were NOT compared."
fi
say "New commit:  $(name_of "$NEW_COMMIT")"
say "New program: sha256 $NEW_SUM"
say "Target:      $target"
if [ "$installed" != "$target" ]; then say "Rename:      $installed, first, to the target"; fi

if [ "$NEW_HASH" = "$OLD_HASH" ]; then
  say "UNCHANGED: this app is already installed."
  exit 0
fi

backup=""
if [ "$rollback" = 0 ] && [ "$old_valid" = 1 ]; then
  newest="$(list_copies | tail -n 1)"
  newest="${newest##*/}"
  number="${newest%%-*}"
  backup="$rollback_dir/$(printf '%06d' "$((10#${number:-0} + 1))")-$OLD_HASH"
  say "Rollback:    $backup"
elif [ "$rollback" = 1 ]; then
  say "Rollback:    from $source_app (deleted after it is installed)"
fi
say "Note: a newer app can need a newer chat server, console or gateway. This script updates none of them."

refuse_running
[ -w "$parent" ] || die "$parent is not writable for this user."
if [ "$dry_run" = 1 ]; then
  say "DRY RUN: all checks passed, nothing was changed."
  exit 0
fi

# ---- change ---------------------------------------------------------------

# Say what is at the target now, read from the target itself.
say_in_place() {
  local new_name="new"
  if [ "$rollback" = 1 ]; then new_name="restored"; fi
  if [ ! -e "$target" ]; then
    say "IN PLACE: none, no app is installed at $target"
  elif ! inspect "$target"; then
    say "IN PLACE: damaged, the app at $target is not usable: $SEEN_WHY"
  elif [ "$SEEN_HASH" = "$NEW_HASH" ]; then
    say "IN PLACE: the $new_name app, commit $(name_of "$SEEN_COMMIT")"
  elif [ "$SEEN_HASH" = "$OLD_HASH" ]; then
    say "IN PLACE: the old app, commit $(name_of "$SEEN_COMMIT")"
  else
    say "IN PLACE: another app, commit $(name_of "$SEEN_COMMIT")"
  fi
}

# Delete rollback copies that are no longer needed. Goes on after an error.
prune_copies() {
  local copy extra failed=0
  if [ "$rollback" = 1 ]; then
    rm -rf -- "${source_app:?}"
    return
  fi
  # An older copy of the same app would push a different one out of the last 3.
  while IFS= read -r copy; do
    case "$copy" in
      "" | "$backup") ;;
      *-"${OLD_HASH:-none}") rm -rf -- "${copy:?}" || failed=1 ;;
    esac
  done <<< "$(list_copies)"
  extra=$(($(list_copies | wc -l) - KEEP))
  while IFS= read -r copy; do
    if [ "$extra" -gt 0 ] && [ -n "$copy" ]; then rm -rf -- "${copy:?}" || failed=1; fi
    extra=$((extra - 1))
  done <<< "$(list_copies)"
  return "$failed"
}

finished=0 clean=1
cleanup() {
  local rc=$?
  trap - EXIT
  trap '' HUP INT TERM # the last line must be printed
  clear_leftovers || clean=0
  # bash 3.2 reports 0 here after an unbound variable.
  if [ "$rc" = 0 ] && [ "$finished" = 0 ]; then rc=1; fi
  if [ "$rc" = 0 ] && [ "$clean" = 0 ]; then rc=3; fi
  if [ "$rc" = 0 ]; then
    say "INSTALLED: $target"
    say_in_place
    exit 0
  fi
  if [ "$rc" = 3 ]; then
    say "Installed, clean-up failed. Delete the folders named above yourself." >&2
  elif [ "$clean" = 0 ]; then
    say "The clean-up failed too." >&2
  fi
  say_in_place >&2
  exit "$rc"
}
trap cleanup EXIT
trap 'echo "Interrupted." >&2; exit 129' HUP
trap 'echo "Interrupted." >&2; exit 130' INT
trap 'echo "Interrupted." >&2; exit 143' TERM

if [ "$installed" != "$target" ]; then
  refuse_running
  # RENAME_EXCL: never over a path that appeared since the check.
  fs_step create "$installed" "$target" || die "$installed could not be renamed to $target."
  say "Renamed:     $installed to $target"
  installed="$target"
fi

if [ -n "$backup" ]; then
  copy_verified "$target" "$incoming" "$OLD_HASH"
  mv "$incoming" "$backup" || die "the rollback copy could not be stored."
fi

copy_verified "$source_app" "$stage" "$NEW_HASH"
sync
refuse_running
if [ "$old_present" = 1 ]; then
  fs_step swap "$stage/Contents" "$target/Contents" || die "the exchange failed."
else
  fs_step create "$stage" "$target" || die "the app could not be put in place."
fi

if ! inspect "$target" || [ "$SEEN_HASH" != "$NEW_HASH" ]; then
  if [ "$old_present" = 0 ]; then
    # This run made the target, so nothing of the owner's is deleted.
    rm -rf -- "${target:?}" || die "the app did not verify after the install, and it could not be removed."
    die "the app did not verify after the install, so it was removed."
  fi
  fs_step swap "$stage/Contents" "$target/Contents" \
    || die "the app did not verify after the install, and the exchange back failed."
  die "the app did not verify after the install, so the exchange was undone."
fi

prune_copies || clean=0
finished=1
