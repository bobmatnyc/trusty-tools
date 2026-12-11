#!/usr/bin/env bash
# scripts/install-trusty-assistants-signed.sh
#
# Why: Every `cargo install` of trusty-assistants produces an ad-hoc /
# linker-signed `ta` with a new cdhash. macOS TCC keys grants by cdhash, so
# any TCC category `ta` has triggered is revoked on every rebuild. Signing
# with a stable Developer ID identity and a fixed `--identifier` keeps the
# designated requirement stable across rebuilds (#4277, same class as #873
# and #2721).
#
# What: installs the `ta` binary ONLY, then signs it through
# `tctl sign trusty-assistants`, the single source of truth for codesign
# flags and identifiers (#2558). This script holds no codesign logic.
#
#   Plan runner (#13141): an install into the cargo home then runs the new
#   `<root>/bin/ta plan install-agent --load` (with `<root>/bin` first on
#   PATH), which writes the plan runner's LaunchAgent with the live ask
#   agents' TA_ASSISTANTS_DIR and loads it once. When `cargo install`
#   replaced the `ta` binary it adds `--restart`, so a loaded job is booted
#   out and bootstrapped onto the new binary. Its failure exits 1. A
#   scratch `--root` skips this step; `--dry-run` prints the command.
#
#   The `tagent` guard (#11650 slice 3d): the crate still builds a one-release
#   `tagent` alias, but this script never installs it. A launchd Slack bot
#   runs the `tagent` that is already in the install root, and that file
#   belongs to the older `trusty-agents` package.
#     - cargo always runs with `--bin ta`; `--bin <name>` and `tagent` are
#       refused as arguments.
#     - Signing runs on a staging directory that holds only `ta` (moved there
#       and back by rename). The `trusty-assistants` signing set lists `ta`
#       and `tagent`, so signing `<root>/bin` in place would re-sign the
#       bot's binary. A `tctl` on PATH whose
#       `sign` does not accept `trusty-assistants` (installed before #11632)
#       is skipped; this checkout's trusty-installer is built and signs.
#     - The script fingerprints `<root>/bin/tagent` (absent, or inode, size,
#       mtime and sha256) before it starts, and exits 1 if the fingerprint
#       differs afterwards.
#
#   Source, per ADR-0043 (no `--path` install into `$CARGO_HOME/bin`):
#     (default)       `cargo install trusty-assistants --version <v>` from
#                     crates.io; <v> is this checkout's crate version unless
#                     `--version` names one.
#     --git-rev SHA   `cargo install --git <repo> --rev SHA trusty-assistants`,
#                     a pinned, persistent source (how the live `tagent` was
#                     installed). Use a commit on merged main.
#     --from-source   `cargo install --path <checkout>/crates/trusty-assistants`.
#                     Refused unless `--root` names a directory other than
#                     the cargo home, so a path install only ever lands in a
#                     scratch root.
#
#   The cargo install (#11733) runs with git-CLI fetch, so a host whose `git`
#   authenticates but whose ssh-agent holds no identity can still fetch, and
#   with a new `--target-dir` removed afterwards, never an inherited
#   CARGO_TARGET_DIR, so no earlier rev's build-script output (its commit
#   stamp) is reused.
#
#   Signing (#11683): a cargo failure exits non-zero. Only `tctl sign`'s
#   no-certificate exit (3) is a warning; the run then ends with the line
#   `NOT SIGNED` (last line on stdout and on stderr) and exits 0. Any other
#   non-zero sign exit (a codesign error, a locked keychain, a signature that
#   reads back ad-hoc or with the wrong Team ID) prints an ERROR line and
#   exits 1. A signer that cannot be built (no usable tctl on PATH and this
#   checkout's `tctl` fails to build) exits 1. The no-cert soft-pass is
#   pending an owner decision; flipping `NO_CERT_SOFT_PASS` to 0 below
#   makes it fail too.
#
#   slack-mcp mode (#12453): `--slack-mcp-root DIR --git-rev SHA` installs
#   `slack-mcp` (crate trusty-channels, feature unrouted-slack-mcp) into DIR
#   and signs it with identifier com.trusty.slack-mcp. `tctl sign` has no set
#   for it, so this mode runs codesign itself with the flags `tctl sign` uses
#   for `ta`: `--force --options runtime --timestamp --identifier`, then
#   `--verify --deep --strict` against the code requirement below and a
#   Developer ID readback. The identity is TRUSTY_SIGN_IDENTITY, else the
#   first "Developer ID Application" line of `security find-identity -v -p
#   codesigning`; it must name a Team ID.
#     - Repeatable: when DIR/.crates.toml records slack-mcp at that rev and
#       the binary satisfies the code requirement `identifier
#       "com.trusty.slack-mcp" and anchor apple generic and certificate
#       leaf[subject.OU] = "<TEAMID>"` (Team ID from the identity), the run
#       builds and signs nothing and prints `UNCHANGED`. Recorded at the rev
#       but failing that check: exit 1, nothing signed; remove the binary and
#       re-run to reinstall. There is no sign-only path.
#     - DIR is required and may not be the cargo home: slack-mcp has no route
#       check (#8454), so it stays off PATH. Only `--git-rev` is accepted.
#     - No identity, or a failed sign or readback, exits 1 (no soft-pass).
#     - It touches nothing outside DIR (no assistant config).
#
# Test: scripts/install_trusty_assistants_signed_selftest.sh (stub cargo,
# tctl, codesign and security; tagent untouched, refusals, staging, dry run,
# slack-mcp install, no-op and refusals).
# `shellcheck scripts/install-trusty-assistants-signed.sh` for lint.
#
# Usage:
#   scripts/install-trusty-assistants-signed.sh [--root DIR]
#       [--git-rev SHA | --from-source | --version V] [--dry-run]
#   scripts/install-trusty-assistants-signed.sh --slack-mcp-root DIR
#       --git-rev SHA [--dry-run]
#
#   # Real install from a merged commit (into $CARGO_HOME/bin):
#   scripts/install-trusty-assistants-signed.sh --git-rev <sha>
#
#   # Scratch install of this checkout into a temp root:
#   scripts/install-trusty-assistants-signed.sh --from-source --root "$(mktemp -d)"
#
#   # Print every command without running any:
#   scripts/install-trusty-assistants-signed.sh --git-rev <sha> --dry-run
#
#   # slack-mcp at a merged commit into its own root (re-run: UNCHANGED):
#   scripts/install-trusty-assistants-signed.sh --slack-mcp-root <dir> --git-rev <sha>
#
#   TRUSTY_SIGN_IDENTITY=...   override the identity `tctl sign` selects
#   TRUSTY_CODESIGN_DRY_RUN=1  same as --dry-run
#   TRUSTY_INSTALL_GIT_URL=... repo `--git-rev` installs from (default the
#                              GitHub repo). Only a file:// URL is accepted
#                              (any other exits 2); the run prints
#                              `source: <url>`. Proves an unmerged commit in a
#                              scratch root.
#
# Exit: 0 installed (signed or not) or unchanged; 1 install failed, signer
# could not be built, slack-mcp not signed, `tagent` changed, or the plan
# runner agent was not installed or loaded; 2 usage error or refused argument.

# #7812: re-exec under bash when started from zsh.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

# CRATE, BIN_NAME and FEATURES change in slack-mcp mode (`select_mode`).
CRATE="trusty-assistants"
BIN_NAME="ta"
FEATURES=""
readonly GUARDED_BIN="tagent"
readonly TA_IDENTIFIER="com.trusty.ta"
readonly REPO_URL="${TRUSTY_INSTALL_GIT_URL:-https://github.com/bobmatnyc/trusty-tools}"
# #12453: slack-mcp mode.
readonly SLACK_CRATE="trusty-channels"
readonly SLACK_BIN="slack-mcp"
readonly SLACK_FEATURE="unrouted-slack-mcp"
readonly SLACK_IDENTIFIER="com.trusty.slack-mcp"

TRUSTY_SIGN_IDENTITY="${TRUSTY_SIGN_IDENTITY:-}"
export TRUSTY_SIGN_IDENTITY
DRY_RUN="${TRUSTY_CODESIGN_DRY_RUN:-0}"

# Log helpers write to stderr (#2322).
info()    { printf '[install-assistants-signed] %s\n' "$*" >&2; }
warn()    { printf '[install-assistants-signed] WARNING: %s\n' "$*" >&2; }
error()   { printf '[install-assistants-signed] ERROR: %s\n' "$*" >&2; }
section() { printf '\n==> %s\n' "$*" >&2; }

usage_error() {
    error "$*"
    error "usage: $0 [--root DIR] [--git-rev SHA | --from-source | --version V] [--dry-run]"
    error "       $0 --slack-mcp-root DIR --git-rev SHA [--dry-run]"
    exit 2
}

# #12453 M1: what gets signed may come only from a local (file://) override.
check_git_url() {
    [ -n "${TRUSTY_INSTALL_GIT_URL:-}" ] || return 0
    case "$TRUSTY_INSTALL_GIT_URL" in
        file://*) printf 'source: %s\n' "$TRUSTY_INSTALL_GIT_URL" >&2 ;;
        *) usage_error "TRUSTY_INSTALL_GIT_URL accepts only a file:// URL: $TRUSTY_INSTALL_GIT_URL" ;;
    esac
}

refuse_tagent() {
    error "refused: this script installs only \`$BIN_NAME\`. \`$GUARDED_BIN\` is never installed:"
    error "the launchd Slack bot runs the existing \`$GUARDED_BIN\`, which belongs to trusty-agents."
    exit 2
}

repo_root() {
    local script_dir
    script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
    dirname "$script_dir"
}

# The `version = "..."` of this checkout's crate manifest.
checkout_version() {
    sed -n 's/^version = "\(.*\)"$/\1/p' "$(repo_root)/crates/$CRATE/Cargo.toml" | head -n 1
}

# Physical path of an existing directory; empty when it does not exist.
physical() {
    (cd "$1" 2>/dev/null && pwd -P) || true
}

# fingerprint PATH: `absent`, or inode, size, mtime and sha256 of the file.
# #11650: fails closed. errexit does not reach inside `$(...)`, so every step is
# checked by hand; a missing field would make before == after and hide a change.
fingerprint() {
    local path="$1" meta sum
    if [ ! -e "$path" ] && [ ! -L "$path" ]; then
        echo "absent"
        return 0
    fi
    case "$(uname -s)" in
        Darwin|*BSD) meta="$(stat -f '%i %z %m' "$path")" || meta="" ;;
        *) meta="$(stat -c '%i %s %Y' "$path")" || meta="" ;;
    esac
    sum="$(shasum -a 256 "$path")" || sum=""
    sum="${sum%% *}"
    if [ -z "$meta" ] || [ -z "$sum" ]; then
        error "cannot fingerprint $path (stat or sha256 failed); refusing to continue"
        return 1
    fi
    echo "$meta $sum"
}

# A `tctl`/`trusty-installer` on PATH whose `sign` accepts this crate's set;
# fails when none does. A tctl older than #11632 knows only `trusty-agents`.
# #11683: `tctl sign` exits 3 (`EXIT_NO_CERTIFICATE`) when no Developer ID
# certificate is available; only that exit soft-passes. Set to 0 to make it a
# hard failure like every other sign exit (pending an owner decision).
readonly TCTL_SIGN_NO_CERT_RC=3
readonly NO_CERT_SOFT_PASS=1
# #11683: set by the no-cert soft-pass; `main` then ends with `NOT SIGNED`.
NOT_SIGNED=0
# #13141: 1 once `cargo install` replaced (or created) $BIN_DIR/$BIN_NAME.
BIN_REPLACED=0

resolve_tctl() {
    local candidate help values
    for candidate in tctl trusty-installer; do
        command -v "$candidate" >/dev/null 2>&1 || continue
        # #11683: read CRATE only from clap's `[possible values: ...]` list for
        # <TARGET> (`-h` prints it; `--help` prints a long form without it).
        help="$("$candidate" sign -h 2>&1 || true)"
        values="$(printf '%s\n' "$help" | sed -n 's/^.*<TARGET>.*\[possible values: \([^]]*\)\].*$/\1/p')"
        case ", $values, " in
            *", $CRATE, "*) echo "$candidate"; return 0 ;;
        esac
        warn "$candidate on PATH does not accept 'sign $CRATE' (installed before #11632)"
    done
    return 1
}

ROOT=""
SOURCE="registry"
GIT_REV=""
VERSION=""
MODE="ta"
SLACK_ROOT=""
ROOT_SET=0

parse_args() {
    local picked=0
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --dry-run) DRY_RUN=1; shift ;;
            --root) [ "$#" -ge 2 ] || usage_error "--root needs a directory"; ROOT="$2"; ROOT_SET=1; shift 2 ;;
            --slack-mcp-root)
                [ "$#" -ge 2 ] || usage_error "--slack-mcp-root needs a directory"
                MODE="slack-mcp"; SLACK_ROOT="$2"; shift 2 ;;
            --git-rev)
                [ "$#" -ge 2 ] || usage_error "--git-rev needs a commit"
                SOURCE="git"; GIT_REV="$2"; picked=$((picked + 1)); shift 2 ;;
            --from-source) SOURCE="path"; picked=$((picked + 1)); shift ;;
            --version)
                [ "$#" -ge 2 ] || usage_error "--version needs a version"
                SOURCE="registry"; VERSION="$2"; picked=$((picked + 1)); shift 2 ;;
            --bin|--bins|--bin=*|"$GUARDED_BIN") refuse_tagent ;;
            -h|--help)
                awk 'NR==1{next} /^#/{sub(/^# ?/,""); print; next} {exit}' "${BASH_SOURCE[0]}" >&2
                exit 0 ;;
            *) usage_error "unknown argument: $1" ;;
        esac
    done
    [ "$picked" -le 1 ] || usage_error "pick one source: --git-rev, --from-source or --version"
    case "$GIT_REV" in *[!0-9a-f]*) usage_error "--git-rev takes a hex commit sha: $GIT_REV" ;; esac
    if [ "$MODE" = "slack-mcp" ]; then select_slack_mode; fi
}

# #12453: slack-mcp mode takes only `--git-rev` (7+ hex digits) and its own root.
select_slack_mode() {
    [ "$ROOT_SET" = "0" ] || usage_error "--slack-mcp-root names the root; drop --root"
    [ "$SOURCE" = "git" ] || usage_error "--slack-mcp-root needs --git-rev (a merged commit)"
    [ "${#GIT_REV}" -ge 7 ] || usage_error "--git-rev needs at least 7 hex digits: $GIT_REV"
    CRATE="$SLACK_CRATE"
    BIN_NAME="$SLACK_BIN"
    FEATURES="$SLACK_FEATURE"
    ROOT="$SLACK_ROOT"
}

CARGO_HOME_DIR="${CARGO_HOME:-$HOME/.cargo}"

resolve_root() {
    local made_for_dry_run=0
    if [ -z "$ROOT" ]; then
        ROOT="$CARGO_HOME_DIR"
    fi
    case "$ROOT" in /*) ;; *) usage_error "--root must be an absolute path: $ROOT" ;; esac
    if [ ! -d "$ROOT" ]; then
        if [ "$DRY_RUN" = "1" ]; then made_for_dry_run=1; else mkdir -p "$ROOT"; fi
    fi
    if [ "$made_for_dry_run" = "0" ]; then
        ROOT="$(physical "$ROOT")"
    fi
    BIN_DIR="$ROOT/bin"

    if [ "$SOURCE" = "path" ]; then
        local cargo_home
        cargo_home="$(physical "$CARGO_HOME_DIR")"
        [ -n "$cargo_home" ] || cargo_home="$CARGO_HOME_DIR"
        if [ "$ROOT" = "$cargo_home" ]; then
            error "refused: --from-source is a path install, and ADR-0043 keeps path installs"
            error "out of $cargo_home/bin. Use --git-rev <merged sha>, or --root <scratch dir>."
            exit 2
        fi
    fi
}

# install_argv TARGET_DIR: the cargo install command, into INSTALL.
install_argv() {
    # #11733: git-CLI fetch for this command only; a fresh target dir, not the
    # caller's CARGO_TARGET_DIR, so a previous rev's build.rs output is not reused.
    INSTALL=(env -u CARGO_TARGET_DIR CARGO_NET_GIT_FETCH_WITH_CLI=true cargo install)
    case "$SOURCE" in
        registry) INSTALL+=("$CRATE" --version "${VERSION:-$(checkout_version)}") ;;
        git) INSTALL+=(--git "$REPO_URL" --rev "$GIT_REV" "$CRATE") ;;
        path) INSTALL+=(--path "$(repo_root)/crates/$CRATE") ;;
    esac
    if [ -n "$FEATURES" ]; then INSTALL+=(--features "$FEATURES"); fi
    INSTALL+=(--bin "$BIN_NAME" --locked --root "$ROOT" --target-dir "$1")
}

TARGET_DIR=""
# Remove the install's scratch target dir; safe to call twice or when unset.
# shellcheck disable=SC2329  # invoked through the trap in main
cleanup_target() {
    if [ -n "$TARGET_DIR" ]; then rm -rf "$TARGET_DIR"; fi
    TARGET_DIR=""
}

# #11733: one EXIT handler for every scratch resource, so INT/TERM during
# `cargo install` cannot strand a build dir in $TMPDIR.
# shellcheck disable=SC2329  # invoked through the trap in main
cleanup_all() {
    cleanup_target
    restore_staged
}

run_cargo_install() {
    section "Step 1: install \`$BIN_NAME\` only (source: $SOURCE)"
    local tmp="${TMPDIR:-/tmp}" target rc=0
    tmp="${tmp%/}"
    if [ "$DRY_RUN" = "1" ]; then
        install_argv "<$tmp/ta-install-target.XXXXXX>"
        info "[DRY RUN] ${INSTALL[*]}"
        return 0
    fi
    target="$(mktemp -d "$tmp/ta-install-target.XXXXXX")"
    TARGET_DIR="$target"
    install_argv "$target"
    # #13141: whether cargo replaced the binary decides the plan job restart.
    local before after
    before="$(fingerprint "$BIN_DIR/$BIN_NAME")" || exit 1
    info "${INSTALL[*]}"
    "${INSTALL[@]}" || rc=$?
    cleanup_target
    [ "$rc" -eq 0 ] || exit "$rc"
    [ -f "$BIN_DIR/$BIN_NAME" ] || { error "$BIN_DIR/$BIN_NAME missing after cargo install"; exit 1; }
    after="$(fingerprint "$BIN_DIR/$BIN_NAME")" || exit 1
    if [ "$after" != "$before" ]; then BIN_REPLACED=1; fi
    info "installed $BIN_DIR/$BIN_NAME"
}

STAGE=""
# Put `ta` back if the run stops while it sits in the staging directory.
# shellcheck disable=SC2329  # invoked through the trap in main
restore_staged() {
    if [ -n "$STAGE" ] && [ -f "$STAGE/$BIN_NAME" ]; then
        mv "$STAGE/$BIN_NAME" "$BIN_DIR/$BIN_NAME"
    fi
    if [ -n "$STAGE" ]; then rmdir "$STAGE" 2>/dev/null || true; fi
    STAGE=""
}

run_sign_ta() {
    section "Step 2: codesign \`$BIN_NAME\` alone via 'tctl sign $CRATE'"
    if [ "$DRY_RUN" = "1" ]; then
        info "[DRY RUN] mv $BIN_DIR/$BIN_NAME <$ROOT/.ta-sign.XXXXXX>/$BIN_NAME"
        info "[DRY RUN] tctl sign $CRATE --dir <$ROOT/.ta-sign.XXXXXX> (identifier=$TA_IDENTIFIER)"
        info "[DRY RUN] mv <$ROOT/.ta-sign.XXXXXX>/$BIN_NAME $BIN_DIR/$BIN_NAME"
        return 0
    fi

    # Pick (and, for the fallback, build) the signer before `ta` leaves $BIN_DIR.
    local tctl_bin="" rc=0
    if ! tctl_bin="$(resolve_tctl)"; then
        tctl_bin=""
        warn "no usable tctl on PATH; building this checkout's trusty-installer"
        # #11683: a signer that cannot be built is a broken install, not the
        # missing-certificate case fail-soft covers.
        if ! (cd "$(repo_root)" && cargo build --quiet -p trusty-installer --bin tctl); then
            error "could not build this checkout's tctl in $(repo_root); $BIN_NAME was not signed"
            exit 1
        fi
    fi

    # Same filesystem as $BIN_DIR, so both moves are renames, never copies.
    STAGE="$(mktemp -d "$ROOT/.ta-sign.XXXXXX")"
    mv "$BIN_DIR/$BIN_NAME" "$STAGE/$BIN_NAME"
    info "staging dir holds only $BIN_NAME: $STAGE"
    if [ -n "$tctl_bin" ]; then
        info "signing with $tctl_bin on PATH"
        "$tctl_bin" sign "$CRATE" --dir "$STAGE" || rc=$?
    else
        info "signing with 'cargo run -p trusty-installer' from $(repo_root)"
        (cd "$(repo_root)" && cargo run --quiet -p trusty-installer --bin tctl -- sign "$CRATE" --dir "$STAGE") || rc=$?
    fi
    restore_staged

    # #11683: the one soft-pass — no Developer ID certificate.
    if [ "$rc" -eq "$TCTL_SIGN_NO_CERT_RC" ] && [ "$NO_CERT_SOFT_PASS" = "1" ]; then
        warn "signing $BIN_NAME failed (exit $rc: no Developer ID certificate); it stays"
        warn "ad-hoc signed and macOS will re-prompt for TCC-gated access after each rebuild."
        warn "Expected on a machine without a Developer ID Application cert:"
        warn "docs/reference/release-workflow.md."
        NOT_SIGNED=1
        return 0
    fi
    if [ "$rc" -ne 0 ]; then
        error "signing $BIN_NAME failed (exit $rc); see the tctl output above."
        exit 1
    fi
    info "$BIN_NAME signed (identifier=$TA_IDENTIFIER)"
}

# #13141: the plan runner's LaunchAgent goes in, and is loaded, with every real
# install, so `ta plan` schedules run without a hand-loaded job. The installed
# `ta` writes the plist with the live ask agents' TA_ASSISTANTS_DIR and data
# dir, and `--load` bootstraps it once (bootout + bootstrap on a changed
# plist). A scratch --root is skipped: its `ta` must not replace the live job.
load_plan_agent() {
    section "Step 3: install and load the plan runner agent ('$BIN_NAME plan install-agent --load')"
    local cargo_home
    cargo_home="$(physical "$CARGO_HOME_DIR")"
    if [ "$ROOT" != "${cargo_home:-$CARGO_HOME_DIR}" ]; then
        info "skipped: --root $ROOT is not the cargo home; a scratch $BIN_NAME must not replace the live plan job"
        return 0
    fi
    if [ "$DRY_RUN" = "1" ]; then
        info "[DRY RUN] PATH=$BIN_DIR:\$PATH $BIN_DIR/$BIN_NAME plan install-agent --load"
        return 0
    fi
    # #13141: a replaced binary restarts the job (bootout, wait, bootstrap)
    # even when the plist is unchanged; an unchanged one is left running.
    local load="--load"
    if [ "$BIN_REPLACED" = "1" ]; then load="--load --restart"; fi
    # shellcheck disable=SC2086  # $load is fixed flag words, split on purpose
    if ! PATH="$BIN_DIR:$PATH" "$BIN_DIR/$BIN_NAME" plan install-agent $load; then
        error "the plan runner agent was not installed or loaded; see the output above."
        error "Re-run '$BIN_DIR/$BIN_NAME plan install-agent $load' once the cause is fixed."
        exit 1
    fi
}

main() {
    parse_args "$@"
    check_git_url
    if [ "$MODE" = "slack-mcp" ]; then main_slack_mcp; return; fi
    printf '=== trusty-assistants signed install: %s only (#4277, #11650) ===\n' "$BIN_NAME" >&2
    if [ "$DRY_RUN" = "1" ]; then warn "DRY RUN: nothing is installed, moved or signed."; fi

    if [ "$(uname -s)" != "Darwin" ]; then
        error "This script is macOS-only (codesign / TCC are Apple-specific)."
        exit 1
    fi

    resolve_root
    local guarded="$BIN_DIR/$GUARDED_BIN" before after
    before="$(fingerprint "$guarded")" || exit 1
    info "$GUARDED_BIN guard: $guarded is $before"

    # INT/TERM exit through the EXIT trap (bash runs it after the foreground child).
    trap cleanup_all EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    run_cargo_install
    run_sign_ta
    trap - EXIT INT TERM

    after="$(fingerprint "$guarded")" || exit 1
    if [ "$after" != "$before" ]; then
        error "$guarded changed during the install: before [$before], after [$after]"
        exit 1
    fi
    info "$GUARDED_BIN guard: $guarded unchanged ($after)"
    load_plan_agent
    info "Restart any running $BIN_NAME process to pick up the new binary."
    # #11683 (Architect ruling on AC3): an unsigned run's last line, on stdout
    # and on stderr, where the other final status lines go.
    if [ "$NOT_SIGNED" = "1" ]; then
        printf 'NOT SIGNED\n'
        printf 'NOT SIGNED\n' >&2
    fi
}

# --- slack-mcp mode (#12453) ---------------------------------------------

# The full commit DIR/.crates.toml records for slack-mcp from REPO_URL; empty
# when there is no such record. Plain string matching: the URL holds regex
# metacharacters.
slack_recorded_rev() {
    local tracker="$ROOT/.crates.toml" line full
    [ -f "$tracker" ] || return 0
    while IFS= read -r line; do
        case "$line" in
            "\"$SLACK_CRATE "*" (git+$REPO_URL?rev="*"#"*")\" = "*"\"$SLACK_BIN\""*) ;;
            *) continue ;;
        esac
        full="${line##*#}"
        full="${full%%)*}"
        echo "$full"
        return 0
    done < "$tracker"
}

# Team ID in an identity's trailing `(TEAMID)`; empty when it has none.
identity_team() {
    case "$1" in *"("*")") local t="${1##*(}"; echo "${t%)}" ;; esac
}

# The expected Team ID: the signing identity's. Exits 1 when it names none.
slack_team() {
    local team
    team="$(identity_team "$(slack_identity)")"
    if [ -z "$team" ]; then
        error "no signing identity with a Team ID, so $BIN_DIR/$SLACK_BIN cannot be signed or checked;"
        error "set TRUSTY_SIGN_IDENTITY to 'Developer ID Application: <name> (<TEAMID>)'"
        exit 1
    fi
    # #12453: the team is interpolated into the codesign -R requirement.
    case "$team" in *[!A-Za-z0-9]*) error "signing identity Team ID is not alphanumeric"; exit 1 ;; esac
    echo "$team"
}

# slack_signed PATH TEAM: PATH satisfies a code requirement naming
# SLACK_IDENTIFIER and Team ID TEAM, and reads back Developer ID. Read-only.
# #12453 M2: the requirement, not the recorded rev, decides UNCHANGED.
slack_signed() {
    local path="$1" team="$2" req display
    [ -f "$path" ] && [ -n "$team" ] || return 1
    req="identifier \"$SLACK_IDENTIFIER\" and anchor apple generic and certificate leaf[subject.OU] = \"$team\""
    codesign --verify --deep --strict "-R=$req" "$path" >/dev/null 2>&1 || return 1
    # -dvv: `-dv` prints no Authority lines (the readback `tctl sign` runs).
    display="$(codesign -dvv "$path" 2>&1)" || return 1
    printf '%s\n' "$display" | grep -q '^Authority=Developer ID Application' || return 1
}

# The signing identity: TRUSTY_SIGN_IDENTITY, else the first Developer ID
# Application name `security find-identity` lists (the probe `tctl sign` runs).
slack_identity() {
    if [ -n "$TRUSTY_SIGN_IDENTITY" ]; then echo "$TRUSTY_SIGN_IDENTITY"; return 0; fi
    local line
    while IFS= read -r line; do
        case "$line" in
            *'"Developer ID Application'*'"'*)
                line="${line#*\"}"
                echo "${line%\"*}"
                return 0 ;;
        esac
    done < <(security find-identity -v -p codesigning 2>/dev/null || true)
}

run_sign_slack_mcp() {
    local path="$BIN_DIR/$SLACK_BIN" identity
    section "Step 2: codesign \`$SLACK_BIN\` (identifier $SLACK_IDENTIFIER)"
    if [ "$DRY_RUN" = "1" ]; then
        info "[DRY RUN] codesign --force --options runtime --timestamp --identifier $SLACK_IDENTIFIER --sign <identity> $path"
        info "[DRY RUN] codesign --verify --deep --strict -R='identifier \"$SLACK_IDENTIFIER\" and anchor apple generic and certificate leaf[subject.OU] = \"<team>\"' $path"
        info "[DRY RUN] codesign -dvv $path (Developer ID readback)"
        return 0
    fi
    identity="$(slack_identity)"
    if [ -z "$identity" ]; then
        error "no Developer ID Application identity (set TRUSTY_SIGN_IDENTITY); $path is NOT signed"
        exit 1
    fi
    local team
    team="$(slack_team)" || exit 1
    info "signing $path"
    if ! codesign --force --options runtime --timestamp \
            --identifier "$SLACK_IDENTIFIER" --sign "$identity" "$path"; then
        error "codesign failed for $path"
        exit 1
    fi
    if ! slack_signed "$path" "$team"; then
        error "$path does not satisfy the $SLACK_IDENTIFIER / Team ID $team requirement; check codesign -dvv $path"
        exit 1
    fi
    info "$SLACK_BIN signed (identifier=$SLACK_IDENTIFIER, Team ID $team)"
}

# #12453 M2: DIR/.crates.toml records slack-mcp at the wanted rev and PATH
# exists. UNCHANGED only when PATH satisfies the requirement; otherwise exit 1
# with nothing signed. There is no sign-only path.
slack_rev_match() {
    local path="$1" recorded="$2" team
    team="$(slack_team)" || exit 1
    if slack_signed "$path" "$team"; then
        info "$path is $SLACK_CRATE at $recorded, signed as $SLACK_IDENTIFIER by $team"
        printf 'UNCHANGED %s %s\n' "$path" "$recorded"
        return 0
    fi
    error "$path is recorded at $recorded but is not signed as $SLACK_IDENTIFIER by $team; nothing signed"
    error "remove the binary ($path) and re-run this command to reinstall"
    exit 1
}

main_slack_mcp() {
    printf '=== slack-mcp signed install into its own root (#12453) ===\n' >&2
    if [ "$DRY_RUN" = "1" ]; then warn "DRY RUN: nothing is installed or signed."; fi
    if [ "$(uname -s)" != "Darwin" ]; then
        error "This script is macOS-only (codesign / TCC are Apple-specific)."
        exit 1
    fi
    resolve_root
    local cargo_home
    cargo_home="$(physical "$CARGO_HOME_DIR")"
    if [ "$ROOT" = "${cargo_home:-$CARGO_HOME_DIR}" ]; then
        error "refused: slack-mcp has no route check (#8454); keep it off PATH."
        error "Name its own root with --slack-mcp-root, not $ROOT."
        exit 2
    fi

    local path="$BIN_DIR/$SLACK_BIN" recorded
    recorded="$(slack_recorded_rev)"
    case "$recorded" in
        "$GIT_REV"*)
            if [ -f "$path" ]; then slack_rev_match "$path" "$recorded"; return 0; fi ;;
    esac
    info "installed rev: ${recorded:-none}; wanted: $GIT_REV"

    trap cleanup_all EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    run_cargo_install
    run_sign_slack_mcp
    trap - EXIT INT TERM
    if [ "$DRY_RUN" = "1" ]; then return 0; fi
    recorded="$(slack_recorded_rev)"
    case "$recorded" in
        "$GIT_REV"*) ;;
        *) error "$ROOT/.crates.toml does not record $SLACK_BIN at $GIT_REV (got: ${recorded:-none})"; exit 1 ;;
    esac
    printf 'INSTALLED %s %s\n' "$path" "$recorded"
}

main "$@"
