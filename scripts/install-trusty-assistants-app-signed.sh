#!/usr/bin/env bash
# scripts/install-trusty-assistants-app-signed.sh
#
# Why: `scripts/install-trusty-assistants-signed.sh` installs the `ta` binary
# with `cargo install`, which cannot produce a `.app` bundle. The Trusty
# Assistants desktop window (crates/trusty-assistants-app, #12453) needs a
# bundle signed with a Developer ID certificate, so macOS TCC sees one stable
# identity across rebuilds (same reason as #2951).
#
# What: builds the bundle from a pinned commit and installs it to
# ~/Applications/Trusty Assistants.app.
#   1. Fetches exactly --git-rev (a full 40-hex SHA) from the GitHub repo into
#      a new temp directory (`git fetch --depth 1`), never from this checkout.
#   2. Runs `cargo tauri build --bundles app -- --locked` there with a new
#      CARGO_TARGET_DIR inside that temp directory, never an inherited one
#      (same rule as #11733). Tauri signs with the identity in
#      tauri.conf.json, the name-free `Developer ID Application`, which
#      codesign matches as a substring of the one such certificate in the
#      keychain; APPLE_SIGNING_IDENTITY overrides it (use the certificate's
#      SHA-1 hash when the keychain holds more than one).
#   3. Checks the built bundle: `codesign --verify --deep --strict`, the
#      identifier, an `Authority=Developer ID Application:` line from
#      `codesign -dvv`, and a Team ID. Any other signature (ad-hoc, Apple
#      Development) is refused unless APPLE_SIGNING_IDENTITY is `-`.
#   4. Installs without `cp`: `ditto` copies the bundle to a staging name in
#      ~/Applications, codesign verifies the copy, and `mv` renames it over the
#      old bundle. Why this is safe for the signature: ditto writes new files
#      (new inodes) and keeps the bundle's signature, sealed resources and
#      extended attributes; the rename then swaps whole directories. No signed
#      executable is ever overwritten in place, which is what leaves the
#      kernel's code-signing cache stale after a `cp` (release-workflow.md,
#      "macOS Code-Signing Critical Alert"). This is the same write-then-rename
#      pattern `cargo install` uses.
#   5. --launch-agent: renders crates/trusty-assistants-app/launchd/
#      com.bobmatnyc.ta-app.plist.in from the same commit into
#      ~/Library/LaunchAgents, creates ~/Library/Logs/trusty-assistants-app,
#      then boots the job out (when loaded) and bootstraps it. Without the
#      flag no launchd state is touched.
#   Restart a loaded job on a new build: `launchctl kickstart -k
#   gui/$(id -u)/com.bobmatnyc.ta-app` (docs/reference/ta-app.md).
#
# Test: scripts/install_trusty_assistants_app_signed_selftest.sh (stub git,
# cargo, codesign, ditto, launchctl, plutil, uname).
#
# Usage:
#   scripts/install-trusty-assistants-app-signed.sh --git-rev <sha> [--launch-agent] [--dry-run]
#
#   TRUSTY_INSTALL_GIT_URL=file://...  build from a local repo instead of
#                                      GitHub; only file:// is accepted
#   APPLE_SIGNING_IDENTITY=...         signing identity override (Tauri's own)
#
# Exit: 0 installed; 1 build, signature check or install failed; 2 usage error.

# #7812: re-exec under bash when started from zsh.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

readonly CRATE_DIR="crates/trusty-assistants-app"
readonly APP_NAME="Trusty Assistants.app"
# Codesign identifier (tauri.conf.json `identifier`); the launchd label is
# LABEL, from trusty_common::launchd_labels::TA_APP (#12453).
readonly APP_IDENTIFIER="com.trusty.trusty-assistants.gui"
readonly LABEL="com.bobmatnyc.ta-app"
readonly REPO_URL="${TRUSTY_INSTALL_GIT_URL:-https://github.com/bobmatnyc/trusty-tools}"

info()  { printf '[install-ta-app] %s\n' "$*" >&2; }
error() { printf '[install-ta-app] ERROR: %s\n' "$*" >&2; }

usage_error() {
    error "$*"
    error "usage: $0 --git-rev <40-hex sha> [--launch-agent] [--dry-run]"
    exit 2
}

GIT_REV=""
LAUNCH_AGENT=0
DRY_RUN=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        --git-rev) [ "$#" -ge 2 ] || usage_error "--git-rev needs a commit"; GIT_REV="$2"; shift 2 ;;
        --launch-agent) LAUNCH_AGENT=1; shift ;;
        --dry-run) DRY_RUN=1; shift ;;
        *) usage_error "unknown argument: $1" ;;
    esac
done

[ -n "$GIT_REV" ] || usage_error "--git-rev is required"
[[ "$GIT_REV" =~ ^[0-9a-f]{40}$ ]] || usage_error "--git-rev must be a full 40-hex commit SHA: $GIT_REV"
if [ -n "${TRUSTY_INSTALL_GIT_URL:-}" ]; then
    case "$TRUSTY_INSTALL_GIT_URL" in
        file://*) info "source: $TRUSTY_INSTALL_GIT_URL" ;;
        *) usage_error "TRUSTY_INSTALL_GIT_URL accepts only a file:// URL: $TRUSTY_INSTALL_GIT_URL" ;;
    esac
fi
[ "$(uname -s)" = "Darwin" ] || usage_error "a macOS .app bundle installs on macOS only"

readonly APP_DIR="$HOME/Applications"
readonly DEST="$APP_DIR/$APP_NAME"
readonly STAGE="$APP_DIR/.$APP_NAME.installing.$$"
readonly OLD="$APP_DIR/.$APP_NAME.old.$$"
readonly AGENTS_DIR="$HOME/Library/LaunchAgents"
readonly PLIST="$AGENTS_DIR/$LABEL.plist"
readonly LOG_DIR="$HOME/Library/Logs/trusty-assistants-app"

if [ "$DRY_RUN" = 1 ]; then
    cat >&2 <<EOF
[install-ta-app] dry run; nothing is fetched, built or installed.
+ git fetch --depth 1 $REPO_URL $GIT_REV            (into a new temp dir)
+ CARGO_TARGET_DIR=<temp>/target cargo tauri build --bundles app -- --locked   (in $CRATE_DIR)
+ codesign --verify --deep --strict <temp>/target/release/bundle/macos/$APP_NAME
+ ditto <built bundle> "$STAGE"; mv "$STAGE" "$DEST"
EOF
    if [ "$LAUNCH_AGENT" = 1 ]; then
        info "+ write $PLIST; launchctl bootstrap gui/$(id -u) $PLIST"
    fi
    exit 0
fi

for tool in git cargo ditto codesign; do
    command -v "$tool" >/dev/null 2>&1 || { error "$tool not found on PATH"; exit 1; }
done
if ! cargo tauri --version >/dev/null 2>&1; then
    error "cargo tauri is unavailable; install it with: cargo install tauri-cli --version '^2' --locked"
    exit 1
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/ta-app-install.XXXXXX")"
cleanup() {
    rm -rf "$WORK"
    [ ! -e "$STAGE" ] || rm -rf "$STAGE"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# check_bundle PATH — fails unless PATH is a strictly valid bundle signed as
# APP_IDENTIFIER by a Developer ID Application certificate (or ad-hoc when
# APPLE_SIGNING_IDENTITY=-). Same authority test as
# install-trusty-assistants-signed.sh `slack_signed`.
check_bundle() {
    local app="$1" details
    if ! codesign --verify --deep --strict "$app"; then
        error "codesign --verify --deep --strict failed: $app"
        return 1
    fi
    details="$(codesign -dvv "$app" 2>&1)" || { error "codesign -dvv failed: $app"; return 1; }
    if ! grep -qx "Identifier=$APP_IDENTIFIER" <<<"$details"; then
        error "bundle identifier is not $APP_IDENTIFIER: $app"
        return 1
    fi
    if [ "${APPLE_SIGNING_IDENTITY:-}" != "-" ]; then
        # #12453: -dvv prints the Authority chain; -dv does not.
        if ! grep -q '^Authority=Developer ID Application:' <<<"$details" \
            || ! grep -Eq '^TeamIdentifier=[A-Z0-9]{10}$' <<<"$details"; then
            error "bundle is not signed by a Developer ID Application certificate: $app"
            error "set APPLE_SIGNING_IDENTITY=- only for a deliberate ad-hoc build"
            return 1
        fi
    fi
    grep -E '^(Identifier|Authority|TeamIdentifier)=' <<<"$details" >&2
}

info "fetching $GIT_REV"
git init -q "$WORK/src"
git -C "$WORK/src" fetch -q --depth 1 "$REPO_URL" "$GIT_REV"
git -C "$WORK/src" -c advice.detachedHead=false checkout -q FETCH_HEAD
if [ "$(git -C "$WORK/src" rev-parse HEAD)" != "$GIT_REV" ]; then
    error "fetched HEAD is not $GIT_REV"
    exit 1
fi

info "building the bundle (fresh target dir)"
(cd "$WORK/src/$CRATE_DIR" && CARGO_TARGET_DIR="$WORK/target" cargo tauri build --bundles app -- --locked)
BUILT="$WORK/target/release/bundle/macos/$APP_NAME"
[ -d "$BUILT" ] || { error "the build produced no bundle at $BUILT"; exit 1; }
check_bundle "$BUILT"

info "installing $DEST"
mkdir -p "$APP_DIR"
ditto "$BUILT" "$STAGE"
check_bundle "$STAGE"
if [ -e "$DEST" ]; then
    mv "$DEST" "$OLD"
fi
if ! mv "$STAGE" "$DEST"; then
    error "could not move the new bundle into place; restoring the old one"
    [ ! -e "$OLD" ] || mv "$OLD" "$DEST"
    exit 1
fi
rm -rf "$OLD"
check_bundle "$DEST"

if [ "$LAUNCH_AGENT" = 1 ]; then
    uid="$(id -u)"
    mkdir -p "$AGENTS_DIR" "$LOG_DIR"
    template="$(cat "$WORK/src/$CRATE_DIR/launchd/$LABEL.plist.in")"
    printf '%s\n' "${template//__HOME__/$HOME}" > "$WORK/$LABEL.plist"
    plutil -lint "$WORK/$LABEL.plist" >/dev/null
    mv "$WORK/$LABEL.plist" "$PLIST"
    if launchctl print "gui/$uid/$LABEL" >/dev/null 2>&1; then
        launchctl bootout "gui/$uid/$LABEL" || true
        for _ in 1 2 3 4 5 6 7 8 9 10; do
            launchctl print "gui/$uid/$LABEL" >/dev/null 2>&1 || break
            sleep 1
        done
    fi
    launchctl bootstrap "gui/$uid" "$PLIST"
    info "LaunchAgent $LABEL bootstrapped from $PLIST; logs in $LOG_DIR"
else
    info "no launchd change. Restart a loaded window: launchctl kickstart -k gui/\$(id -u)/$LABEL"
fi
printf 'INSTALLED %s at %s\n' "$DEST" "$GIT_REV"
