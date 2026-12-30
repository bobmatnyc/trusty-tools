#!/bin/sh
# install.sh — trusty-tools bootstrap installer
#
# Usage:
#   curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh
#   curl -sSf <url> | sh -s -- -y        # non-interactive
#   TRUSTY_VERSION=0.2.0 sh install.sh   # pin version
#   TRUSTY_VERSION=0.3.0-rc.1 sh install.sh  # a prerelease, only when named
#
# Why: Give users a rustup-style one-liner to install the `trusty-installer`
#      control-plane binary and bootstrap the rest of the trusty-tools platform,
#      without requiring a Rust toolchain or manual download/verify/extract steps.
#      The `tctl` transitional alias binary is also installed (ADR-0013 / SPEC-INSTALLER-01).
# What: Detects platform, resolves the latest (or pinned) trusty-installer
#      release, downloads + checksum-verifies the tarball, installs
#      `trusty-installer` (and the `tctl` alias), adds the install dir to PATH
#      when a new shell would miss it (zsh: without a prompt, #11280), then
#      runs `trusty-installer install` to finish bootstrap. Under `curl | sh`
#      prompts read /dev/tty; with no terminal at all it needs -y (#11430).
# Test: `sh -n install.sh` for POSIX syntax; `shellcheck --shell=sh install.sh`
#      for lint; tests/test-install-path.sh for PATH handling (host-only, temp
#      HOME); manual run on macOS arm64 + Linux x86_64; run with
#      TRUSTY_VERSION pinned and TRUSTY_YES=1 to exercise non-interactive paths.
#
# Environment variables:
#   TRUSTY_VERSION         Pin trusty-installer version (e.g. "0.2.0"). The
#                          only way to install a prerelease ("0.3.0-rc.1");
#                          unset, the newest stable X.Y.Z release is used.
#                          Exported, normalised, to `trusty-installer install`,
#                          which then keeps that installer (#14016).
#   TRUSTY_INSTALL_DIR     Install dir (default: ${CARGO_HOME:-$HOME/.cargo}/bin)
#   TRUSTY_YES             Set to 1 to skip all prompts (same as -y)
#   TRUSTY_NO_MODIFY_PATH  Set to 1 to skip PATH modification (no shell-file
#                          edit, and no zsh is started to probe PATH)
#   TRUSTY_FORCE           Set to 1 to re-download even if already installed
#   GITHUB_TOKEN / GH_TOKEN  Optional. Sent as an Authorization header when
#                          resolving the latest release, raising the GitHub
#                          API rate limit from 60/hr (unauthenticated, easily
#                          exhausted behind a shared/NAT'd IP) to 5000/hr.
#                          Never required — the tokenless path still works.
#   CI                     Non-empty (as CI runners set it) without -y or
#                          TRUSTY_YES=1: stop before installing anything, even
#                          when a terminal opens (#11430). `docker run -t`
#                          without -i, and other runners that give a pty
#                          nobody types at, must pass -y.
#
# Exit status: 0 on success; 1 when install.sh itself aborts; a failed
# `trusty-installer install` bootstrap's own status (1-3) unchanged; 4 when
# everything installed and verified but the install dir could not be added
# to PATH (#11280).
#
# Security note: This script is served over HTTPS, which is the primary
# integrity guarantee. The installer script itself is not signed — if you
# require a higher assurance level, download and review the script manually
# before running it. All downloaded binaries are SHA-256 verified.

set -e

# ---------------------------------------------------------------------------
# Constants — keep all magic strings here, not scattered through the script.
# ---------------------------------------------------------------------------
REPO="bobmatnyc/trusty-tools"
CRATE="trusty-installer"
BIN="trusty-installer"

REPO_URL="https://github.com/${REPO}"
API_RELEASES_URL="https://api.github.com/repos/${REPO}/releases"
# #11723: the monorepo publishes many crates, so the newest trusty-installer
# tag can sit past the first 30 releases. Page 100 at a time, bounded.
RELEASES_PER_PAGE=100
RELEASES_MAX_PAGES=10
RELEASE_DL_BASE="${REPO_URL}/releases/download"
TAG_PREFIX="${CRATE}-v"
# The published one-liner's URL, named in the no-terminal error (#11430).
INSTALL_SH_URL="https://raw.githubusercontent.com/${REPO}/main/install.sh"
# Default install dir — the canonical cargo bin dir, matching every other
# write path (#5777 / #4964: two destinations meant PATH order decided which
# copy ran). Honours CARGO_HOME like cargo itself; no Rust toolchain needed —
# this is pure path arithmetic, and the downloader writes the binary here.
DEFAULT_INSTALL_DIR="${CARGO_HOME:-${HOME}/.cargo}/bin"
# #11280: the zsh PATH probe (`_zsh_sees_dir`) starts zsh with this PATH,
# sshd's default, so the answer is what a fresh shell gets from its startup
# files, not what the installer inherited. Tests lower the timeout after
# sourcing; neither is a user-facing setting.
PATH_PROBE_BASE_PATH="/usr/bin:/bin:/usr/sbin:/sbin"
PATH_PROBE_TIMEOUT_SECS=10
# #12587: CLAUDE.md has no FDA text; point at the release-workflow FDA section.
FDA_DOCS_URL="${REPO_URL}/blob/main/docs/reference/release-workflow.md#one-time-fda-grant-after-first-signed-install"

# Linux arm64 (aarch64) release target triple.
#
# RESOLVED (#2038 / #2037, confirmed blocking by PR #4822): the release
# workflow now publishes `aarch64-unknown-linux-gnu` as a required leg, built
# natively on `ubuntu-24.04-arm`. The value below matches what
# `.github/workflows/release.yml` actually publishes; keep the two in sync.
#
# NOTE (#2533 follow-up to PR #4822): the release workflow ALSO publishes an
# `aarch64-linux-al2023` asset now, but this script deliberately does NOT
# select it. That asset exists only for the ONNX-Runtime crates
# (trusty-search, trusty-analyze), whose native Linux assets carry a glibc
# 2.39 floor. This script installs `trusty-installer`, which is not one of
# them: its arm64 asset is the cargo-zigbuild glibc-2.17 build, so it already
# runs on Amazon Linux 2023 arm64 (glibc 2.34) and on every other glibc Linux
# in service. The glibc-aware AL2023 routing that DOES matter lives in
# trusty-installer itself — `crates/trusty-installer/src/download/glibc.rs`,
# `select_asset_suffix` — which is where the new suffix was taught.
LINUX_ARM64_TARGET="aarch64-unknown-linux-gnu"

# ---------------------------------------------------------------------------
# Output helpers — normal output to stdout, diagnostics to stderr.
# ---------------------------------------------------------------------------

# Why: Centralize error formatting so every abort path looks the same.
# What: Print a prefixed message to stderr.
# Test: Call err "x" and confirm it appears on fd 2 with the "error:" prefix.
err() {
    printf 'error: %s\n' "$*" >&2
}

# Why: Fatal failures should print and stop the script consistently.
# What: Emit an error message then exit non-zero.
# Test: Call die "x" and confirm exit code is 1 and message on stderr.
die() {
    err "$@"
    exit 1
}

# Why: Distinguish informational progress from warnings/errors.
# What: Print an info line to stdout.
# Test: Call say "hi" and confirm it appears on stdout.
say() {
    printf '%s\n' "$*"
}

# Why: Surface non-fatal advisories without aborting.
# What: Print a warning line to stderr.
# Test: Call warn "x" and confirm a "warning:" prefix on stderr.
warn() {
    printf 'warning: %s\n' "$*" >&2
}

# Why: Guard every external-tool dependency with a clear error.
# What: Return success if a command exists on PATH.
# Test: need_cmd curl on a system with curl returns 0; bogus name returns 1.
need_cmd() {
    command -v "$1" >/dev/null 2>&1
}

# ---------------------------------------------------------------------------
# Platform detection
# ---------------------------------------------------------------------------

# Why: The release ships only specific target triples; map the host to one or
#      fail with an actionable message rather than downloading a wrong asset.
# What: Echo the supported Rust target triple for this host, or die.
# Test: On macOS arm64 echoes aarch64-apple-darwin; on Linux x86_64 echoes
#      x86_64-unknown-linux-gnu; on Linux aarch64 echoes ${LINUX_ARM64_TARGET};
#      macOS Intel dies with guidance.
# #14081: every build-from-source hint passes --locked, as the documented install paths do.
detect_target() {
    _os="$(uname -s)"
    _arch="$(uname -m)"

    case "${_os}" in
        Darwin)
            case "${_arch}" in
                arm64 | aarch64)
                    printf 'aarch64-apple-darwin'
                    ;;
                x86_64)
                    # On Apple Silicon running under Rosetta 2, uname -m reports x86_64.
                    # Detect this case and guide the user to a native arm64 terminal.
                    if sysctl -n sysctl.proc_translated 2>/dev/null | grep -q '^1$'; then
                        die "Detected Rosetta 2 translation layer. Open a native arm64 terminal (e.g. launch Terminal from Finder without Rosetta) and re-run the installer."
                    fi
                    die "macOS Intel (x86_64) is not yet supported. Build from source: cargo install ${CRATE} --locked"
                    ;;
                *)
                    die "unsupported macOS architecture '${_arch}'. Build from source: cargo install ${CRATE} --locked"
                    ;;
            esac
            ;;
        Linux)
            case "${_arch}" in
                x86_64 | amd64)
                    printf 'x86_64-unknown-linux-gnu'
                    ;;
                aarch64 | arm64)
                    printf '%s' "${LINUX_ARM64_TARGET}"
                    ;;
                *)
                    die "unsupported Linux architecture '${_arch}'. Build from source: cargo install ${CRATE} --locked"
                    ;;
            esac
            ;;
        *)
            die "unsupported operating system '${_os}'. Build from source: cargo install ${CRATE} --locked"
            ;;
    esac
}

# Why: Checksum verification uses a different binary per OS; pick the right one.
# What: Echo "sha256sum" (Linux) or "shasum" (macOS), or die if neither exists.
# Test: On Linux echoes sha256sum; on macOS with shasum installed echoes shasum.
detect_sha_tool() {
    if need_cmd sha256sum; then
        printf 'sha256sum'
    elif need_cmd shasum; then
        printf 'shasum'
    else
        die "no SHA-256 tool found (need 'sha256sum' or 'shasum')"
    fi
}

# ---------------------------------------------------------------------------
# Version resolution
# ---------------------------------------------------------------------------

# Why: GitHub's unauthenticated REST API rate limit is 60 req/hr per source
#      IP — trivially exhausted behind a shared NAT/VPN/CI runner — and it
#      returns HTTP 403 (not 429) when exhausted. An authenticated request
#      gets 5000/hr. Centralize the header construction so both the query
#      helper below and any future API call use the same precedence.
# What: Echo an "Authorization: Bearer <token>" header value if GITHUB_TOKEN
#      or GH_TOKEN (in that order) is set and non-empty; echo nothing otherwise.
# Test: With GITHUB_TOKEN=x echoes "Authorization: Bearer x"; with only
#      GH_TOKEN=y echoes "Authorization: Bearer y"; with neither set, echoes
#      nothing (empty string) and the caller sends no auth header.
auth_header() {
    if [ -n "${GITHUB_TOKEN:-}" ]; then
        printf 'Authorization: Bearer %s' "${GITHUB_TOKEN}"
    elif [ -n "${GH_TOKEN:-}" ]; then
        printf 'Authorization: Bearer %s' "${GH_TOKEN}"
    fi
}

# Why: A previous version piped `curl | grep | grep | head | sed` directly
#      into the command substitution. In POSIX sh a pipeline's exit status is
#      the LAST command's (no pipefail), so a curl failure (e.g. HTTP 403 from
#      rate-limiting) was silently swallowed by the downstream sed succeeding
#      on empty input — the script then reported the misleading "no release
#      found" instead of the true "GitHub API rate limit hit" cause (#2285).
#      Fetching to a file and inspecting curl's own HTTP status directly (via
#      `-w '%{http_code}'`) fixes that, and retrying transient 403/5xx a few
#      times absorbs momentary rate-limit blips.
# What: GET the URL in $1 (default ${API_RELEASES_URL}), with an auth header
#      if available, write the body to a temp file, retry up to 3 times with backoff on 403/429/5xx,
#      then die with an accurate message on a non-2xx final status or echo the
#      body file path on success. Caller is responsible for removing the file.
# Test: query_releases_api against a live endpoint returns a body file with
#      "tag_name" entries; simulated via a local file server returning 403,
#      confirms it retries then reports the rate-limit message (not "no
#      release found").
query_releases_api() {
    _url="${1:-${API_RELEASES_URL}}"
    _hdr="$(auth_header)"
    _body_file="$(mktemp 2>/dev/null || mktemp -t trusty-releases)" \
        || die "failed to create temp file for release query"

    _attempt=1
    _max_attempts=3
    _http_code="000"
    while [ "${_attempt}" -le "${_max_attempts}" ]; do
        if [ -n "${_hdr}" ]; then
            _http_code="$(curl -sS -L -o "${_body_file}" -w '%{http_code}' -H "${_hdr}" "${_url}" 2>/dev/null)" || _http_code="000"
        else
            _http_code="$(curl -sS -L -o "${_body_file}" -w '%{http_code}' "${_url}" 2>/dev/null)" || _http_code="000"
        fi

        case "${_http_code}" in
            2??)
                break
                ;;
            403 | 429 | 5??)
                if [ "${_attempt}" -lt "${_max_attempts}" ]; then
                    warn "GitHub API returned HTTP ${_http_code} (attempt ${_attempt}/${_max_attempts}); retrying..."
                    sleep "${_attempt}"
                fi
                ;;
            *)
                break
                ;;
        esac
        _attempt=$((_attempt + 1))
    done

    case "${_http_code}" in
        2??)
            printf '%s\n' "${_body_file}"
            return 0
            ;;
        403)
            rm -f "${_body_file}"
            die "GitHub API rate limit hit (HTTP 403) while resolving ${CRATE} release at ${_url}. Set GITHUB_TOKEN (or GH_TOKEN) to raise the unauthenticated 60/hr limit to 5000/hr, then retry."
            ;;
        000)
            rm -f "${_body_file}"
            die "failed to reach GitHub API at ${_url} (network error)"
            ;;
        *)
            rm -f "${_body_file}"
            die "GitHub API returned HTTP ${_http_code} querying ${_url}"
            ;;
    esac
}

# Why: Allow pinning a version, otherwise discover the newest published
#      trusty-installer release so the one-liner always installs latest.
# What: Echo a bare version (e.g. "0.2.0"). Honors TRUSTY_VERSION if set,
#      which may name a prerelease (X.Y.Z-rc.1). Unset, echoes the newest
#      stable trusty-installer-vX.Y.Z tag; prerelease tags are skipped.
# Test: tests/test-install-resolve-version.sh (cases 6-10: pin, newest tag a
#      prerelease, named prerelease, malformed pin).
resolve_version() {
    if [ -n "${TRUSTY_VERSION:-}" ]; then
        # Tolerate a leading tag prefix or 'v' if the user pasted a full tag.
        _v="${TRUSTY_VERSION#"${TAG_PREFIX}"}"
        _v="${_v#v}"
        # #13995: a named prerelease (X.Y.Z-rc.1) is allowed; its assets use
        # the same name scheme. Anything else is rejected; grep matches per
        # line, so a value holding a newline is refused first.
        _nl='
'
        case "${_v}" in
            *"${_nl}"*) die "TRUSTY_VERSION must be a single line (got: '${_v}')" ;;
        esac
        printf '%s' "${_v}" | grep -qE '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$' \
            || die "TRUSTY_VERSION '${TRUSTY_VERSION}' is not a valid X.Y.Z or X.Y.Z-prerelease version (got: '${_v}')"
        printf '%s' "${_v}"
        return 0
    fi

    say "Resolving latest ${CRATE} release..." >&2

    # Page through the releases list (status already validated by
    # query_releases_api; a non-2xx dies there with an accurate message) until
    # a trusty-installer-v* tag appears or a page has no tags (#11723). No jq
    # required — grep/sed only. An empty or tagless first page is a hard error.
    _ver=""
    _page=1
    while [ "${_page}" -le "${RELEASES_MAX_PAGES}" ]; do
        _body_file="$(query_releases_api "${API_RELEASES_URL}?per_page=${RELEASES_PER_PAGE}&page=${_page}")" \
            || exit 1
        _tags="$(grep '"tag_name"' "${_body_file}" || true)"
        rm -f "${_body_file}"
        if [ -z "${_tags}" ]; then
            break
        fi
        # #13995: only a strict X.Y.Z tag qualifies, so a prerelease tag
        # (X.Y.Z-rc.1) is skipped and an older stable release is chosen.
        _ver="$(
            printf '%s\n' "${_tags}" \
                | grep -E "\"${TAG_PREFIX}[0-9]+\.[0-9]+\.[0-9]+\"" \
                | head -1 \
                | sed "s/.*\"${TAG_PREFIX}\\([^\"]*\\)\".*/\\1/"
        )"
        if [ -n "${_ver}" ]; then
            break
        fi
        _page=$((_page + 1))
    done

    if [ -z "${_ver}" ]; then
        die "no stable ${TAG_PREFIX}X.Y.Z release found at ${API_RELEASES_URL} (searched ${_page} page(s) of ${RELEASES_PER_PAGE}; set TRUSTY_VERSION=X.Y.Z, or X.Y.Z-rc.N for a prerelease, to pin)"
    fi

    # Sanity-check it looks like a strict X.Y.Z version (digits and dots only).
    # Use anchored grep -E rather than a case glob to reject suffixes like '-rc1'.
    printf '%s' "${_ver}" | grep -qE '^[0-9]+\.[0-9]+\.[0-9]+$' \
        || die "unexpected version string from API; got: '${_ver}' (expected X.Y.Z)"

    printf '%s' "${_ver}"
}

# ---------------------------------------------------------------------------
# Prompt handling
# ---------------------------------------------------------------------------

# Why (#11430): under `curl … | sh` stdin is the pipe carrying this script,
#      but the user still sits at a terminal that /dev/tty reaches.
#      `[ -r /dev/tty ]` is not enough: the node is world-readable even in a
#      process with no controlling terminal, where opening it fails (ENXIO).
# What: returns 0 iff /dev/tty opens, i.e. a controlling terminal exists.
# Test: `test_curl_pipe_with_terminal_bootstraps_from_tty`,
#      `test_curl_pipe_without_terminal_stops_before_bootstrap` in
#      tests/test-install-path.sh.
_have_tty() {
    ( : </dev/tty ) 2>/dev/null
}

# Why: Honor non-interactive mode (CI, piped curl) while still letting an
#      interactive user confirm side-effecting steps.
# What: Return 0 (yes) without asking when ASSUME_YES=1; otherwise prompt on
#      stdin when it is a terminal, else on /dev/tty when one opens (#11430,
#      `curl | sh`). With no terminal at all and no -y/TRUSTY_YES it warns
#      and returns 1 (no) to stay safe.
# Test: With ASSUME_YES=1 returns 0 immediately; interactively, "y" returns 0
#      and anything else returns 1; `test_curl_pipe_confirm_reads_tty` (piped
#      stdin, terminal answers "y") and `test_bash_no_tty_still_skips` in
#      tests/test-install-path.sh.
confirm() {
    _prompt="$1"
    # #11430: a failed read (e.g. the /dev/tty redirect) must never leave an
    # inherited or earlier `_reply` to be taken as "yes".
    _reply=""
    if [ "${ASSUME_YES}" = "1" ]; then
        return 0
    fi
    if [ -t 0 ]; then
        printf '%s [y/N] ' "${_prompt}"
        read -r _reply
    elif _have_tty; then
        # #11430: stdin is the `curl | sh` pipe; ask on the user's terminal.
        printf '%s [y/N] ' "${_prompt}" >/dev/tty
        read -r _reply </dev/tty
    else
        # No terminal anywhere (CI, container) and no -y: do not block.
        warn "non-interactive shell and no -y/TRUSTY_YES; skipping: ${_prompt}"
        return 1
    fi
    case "${_reply}" in
        y | Y | yes | YES)
            return 0
            ;;
        *)
            return 1
            ;;
    esac
}

# Why (#11430): with no terminal at all (CI, a container) and no -y,
#      `tctl install` refuses with exit 3 (#2112). Finding that out after the
#      download and the PATH edit left a half-done install and a misleading
#      "components failed to bootstrap" banner.
#      A CI runner can hand the script a pty nobody types at (`docker run -t`
#      without -i), where the prompt would wait forever.
# What: returns 0 when ASSUME_YES=1, or when CI is empty and stdin is a
#      terminal or /dev/tty opens. Otherwise (no terminal, or CI set) prints
#      one error naming `| sh -s -- -y` and TRUSTY_YES=1 and exits 1. main
#      calls it before any download or file change.
# Test: `test_curl_pipe_without_terminal_stops_before_bootstrap`,
#      `test_ci_with_terminal_stops_before_bootstrap` in
#      tests/test-install-path.sh.
require_consent_terminal() {
    if [ "${ASSUME_YES}" = "1" ]; then
        return 0
    fi
    # #11430 (owner decision): CI set counts as no terminal, even with a pty.
    if [ -z "${CI:-}" ] && { [ -t 0 ] || _have_tty; }; then
        return 0
    fi
    die "no terminal to confirm the install (or CI is set) and no -y given; nothing was installed. Re-run with: curl -sSf ${INSTALL_SH_URL} | sh -s -- -y  (or set TRUSTY_YES=1)"
}

# ---------------------------------------------------------------------------
# PATH handling
# ---------------------------------------------------------------------------

# Why (#3874; broadened per #3897 code-critic WARN, then CORRECTED per
#      #3897 code-critic BLOCK — a first broadening was a free-substring
#      match on "PATH=.*<dir>" with no anchoring, which produced FALSE
#      positives that made `_append_path_export` silently skip writing the
#      real export line — reproduced two ways: (a) a commented-out line
#      naming the dir, e.g. `# export PATH="<dir>:$PATH"  (disabled)` —
#      grep doesn't skip `#` lines by default; (b) `PATH=` is a substring of
#      `MANPATH=`/`FPATH=`/`PYTHONPATH=`/`CLASSPATH=`, and with no
#      right-hand boundary check, `.../.local/bin` also matched inside
#      `.../.local/binaries`. Both left `.zshenv` with ZERO real
#      `export PATH=` lines while the script exited reporting success —
#      strictly worse than the cosmetic over-broadening it replaced, since
#      that one still worked): a repeat install run must not accumulate
#      duplicate `export PATH=...` lines in the same RC file, and a user's
#      pre-existing hand-written entry in a different quoting style (e.g.
#      `export PATH="$HOME/.local/bin:$PATH"`) must be recognised too — but
#      ONLY when it is an actual, live `PATH=` assignment naming this exact
#      directory as a `:`/quote/whitespace/end-of-line-delimited path
#      segment.
# What: returns 0 (already present) iff, after dropping full-line comments
#      (lines whose first non-whitespace character is `#`), `_pfile`
#      contains a line where: (i) `PATH=` is not itself the tail of a longer
#      identifier (required not to be preceded by a word character, so
#      `MANPATH=`/`FPATH=`/etc. can never match); (ii) `_pdir` is either
#      immediately glued to `PATH=` (the unquoted `PATH=<dir>:$PATH` form)
#      OR immediately preceded by one of `:`, `'`, `"` (so it can never
#      match as a bare substring tacked onto an unrelated word, e.g.
#      `PATH=FOO<dir>`); AND (iii) `_pdir` is immediately followed by one of
#      `:`, `'`, `"`, whitespace, or end-of-line (so `.local/bin` can never
#      match inside `.local/binaries`). Returns 1 otherwise (including a
#      missing file, or a match found only in a commented-out line).
# What it does NOT guarantee: this is not a shell parser — an assignment
#      split across a `\`-continued line, or one hidden behind further
#      indirection (`eval`, a sourced variable), will not be detected. That
#      is an accepted, narrow gap; false-negative here just means a second
#      (harmless, still-idempotent-on-ITS-OWN-writes) export line gets
#      appended, never a silently-skipped real fix — the failure mode this
#      function exists to avoid is a false POSITIVE, not a false negative.
#      One residual false-positive gap remains for the same reason (line-based
#      text matching, not a shell interpreter): a `PATH=` line sitting inside
#      a never-invoked function body reads as "present" too — an unusual,
#      self-inflicted dotfile pattern, not worth chasing with more regex.
# Test: appending twice via `_append_path_export` leaves exactly one line;
#      a pre-existing differently-quoted entry is detected (no second entry
#      appended); a commented-out entry is NOT detected (the real line still
#      gets written); a sibling `MANPATH=`/`FPATH=` line naming the same dir
#      is NOT detected (the real `PATH=` line still gets written).
_path_export_present_in() {
    _pdir="$1"
    _pfile="$2"
    [ -f "${_pfile}" ] || return 1
    _pdir_esc=$(printf '%s' "${_pdir}" | sed 's/[.]/\\&/g')
    grep -v '^[[:space:]]*#' "${_pfile}" 2>/dev/null \
        | grep -Eq "(^|[^A-Za-z0-9_])PATH=(.*[:='\"])?${_pdir_esc}(:|'|\"|[[:space:]]|\$)"
}

# Why (#3874): shared by every RC file `maybe_update_path` writes so the
#      idempotency check + append format stay in one place. #11280: a failed
#      write used to abort the whole installer under `set -e` with a raw shell
#      error; callers now need to tell "wrote it" from "already there" from
#      "could not write" so they never print a success line for a failed write.
# What: appends the marker comment + export line to `_afile` unless
#      `_path_export_present_in` already finds it there. Returns 0 when it
#      appended the line, 2 when the line was already present (no write), and
#      1 when the write failed (missing directory, read-only file or dir).
# Test: `test_repeat_install_is_idempotent` (twice appends once);
#      `test_unwritable_zshenv_reports_failure` and
#      `test_readonly_home_reports_failure` (status 1, no success line), in
#      tests/test-install-path.sh.
_append_path_export() {
    _adir="$1"
    _afile="$2"
    if _path_export_present_in "${_adir}" "${_afile}"; then
        return 2
    fi
    # #11280: `2>/dev/null` comes first so a failed `>>` stays silent here;
    # the caller reports it with the file name.
    {
        printf '\n# Added by trusty-tools install.sh\n'
        # shellcheck disable=SC2016
        # Single-quote _adir so it is written verbatim; $PATH expands at
        # shell startup, not now. The allowlist guard in maybe_update_path
        # already rejects single-quote characters from _adir.
        printf "export PATH='%s':\$PATH\n" "${_adir}"
    } 2>/dev/null >>"${_afile}" || return 1
    return 0
}

# Why (#11280): the installer's own $PATH is inherited from the user's
#      current interactive shell, which may carry the dir from `~/.zshrc` or a
#      one-off `export`. A non-interactive zsh (`zsh -c`, `ssh host cmd`) never
#      reads `~/.zshrc`, so "on the installer's PATH" does not mean "on PATH
#      for every zsh". Only a real zsh start can answer that.
# What: starts `zsh -c` with a clean environment (`env -i`, HOME plus the
#      sshd-style PATH_PROBE_BASE_PATH, no ZDOTDIR — a fresh Terminal or sshd
#      zsh has none unless /etc/zshenv or ~/.zshenv sets it) and stdin from
#      /dev/null, and checks the PATH it ends up with. That zsh reads
#      /etc/zshenv and the user's .zshenv only — never .zprofile, .zshrc or
#      .zlogin, since it is neither login nor interactive. A watchdog sends
#      TERM after PATH_PROBE_TIMEOUT_SECS seconds and KILL one second later, so
#      a hanging .zshenv cannot hang the installer. The zsh binary is $SHELL
#      when that is an executable zsh, else `zsh` on PATH.
#      Returns 0 when the new zsh has `_zdir` on PATH, 1 when it does not, and
#      2 when the probe could not run (no zsh, temp-file failure, non-zero exit,
#      timeout, or no PATH line in the output).
# Test: `test_zshrc_only_dir_still_gets_zshenv_line`,
#      `test_dir_already_in_zshenv_is_noop`, `test_probe_does_not_run_zshrc`,
#      `test_hanging_zshenv_probe_times_out`, `test_no_zsh_falls_back_to_adding`,
#      `test_probe_leaves_no_stray_sleep` in tests/test-install-path.sh.
_zsh_sees_dir() {
    _zdir="$1"
    _zsh_bin=""
    if [ "$(basename "${SHELL:-}")" = "zsh" ] && [ -x "${SHELL}" ]; then
        _zsh_bin="${SHELL}"
    elif need_cmd zsh; then
        _zsh_bin="$(command -v zsh)"
    fi
    [ -n "${_zsh_bin}" ] || return 2

    _probe_out="$(mktemp 2>/dev/null || mktemp -t trusty-path-probe)" || return 2
    _probe_status=0
    # The subshell's stderr goes to /dev/null so a shell's "Terminated" job
    # notice for a timed-out probe never reaches the user's terminal.
    (
        # shellcheck disable=SC2016
        env -i HOME="${HOME}" PATH="${PATH_PROBE_BASE_PATH}" \
            "${_zsh_bin}" -c 'print -r -- "__TRUSTY_PROBE_PATH__=${PATH}"' \
            </dev/null >"${_probe_out}" 2>/dev/null &
        _probe_pid=$!
        # #11280: the watchdog sleeps in the background and waits on it, with
        # a TERM trap that kills that sleep, so stopping the watchdog after a
        # successful probe leaves no orphaned `sleep` behind. A trapped
        # signal interrupts `wait` at once.
        (
            _sleep_pid=""
            trap '[ -z "${_sleep_pid}" ] || kill "${_sleep_pid}" 2>/dev/null; exit 0' TERM
            sleep "${PATH_PROBE_TIMEOUT_SECS}" &
            _sleep_pid=$!
            wait "${_sleep_pid}" || true
            kill -TERM "${_probe_pid}" 2>/dev/null || exit 0
            sleep 1 &
            _sleep_pid=$!
            wait "${_sleep_pid}" || true
            kill -KILL "${_probe_pid}" 2>/dev/null
        ) </dev/null >/dev/null 2>&1 &
        _watch_pid=$!
        _wst=0
        wait "${_probe_pid}" || _wst=$?
        kill "${_watch_pid}" 2>/dev/null || true
        exit "${_wst}"
    ) 2>/dev/null || _probe_status=$?

    _probe_path=""
    if [ "${_probe_status}" -eq 0 ]; then
        _probe_path="$(sed -n 's/^__TRUSTY_PROBE_PATH__=//p' "${_probe_out}" 2>/dev/null | tail -n 1)"
    fi
    rm -f "${_probe_out}"
    [ "${_probe_status}" -eq 0 ] || return 2
    [ -n "${_probe_path}" ] || return 2

    case ":${_probe_path}:" in
        *":${_zdir}:"*) return 0 ;;
    esac
    return 1
}

# Why (#11280): tell the user how to get the new PATH in the terminal that
#      ran the installer, which no startup-file edit can reach.
# What: prints "open a new terminal, or run: source <file>".
# Test: `test_zsh_missing_dir_is_added_without_prompt` asserts the source line.
_say_current_terminal_hint() {
    say "To use it in this terminal, open a new terminal or run:"
    say "    source ${1}"
}

# Why (#11280): under `curl … | sh` stdin is the pipe, so `confirm` answered
#      "no" and a zsh user never got PATH set up. The owner ruling is to add
#      the dir when a new zsh does not have it; TRUSTY_NO_MODIFY_PATH=1 is the
#      opt-out. Only `.zshenv` is written, for the reasons recorded in
#      `maybe_update_path` (#3874, #3897). The file is the .zshenv a fresh zsh
#      reads: Terminal.app and sshd start zsh with no ZDOTDIR, so that is
#      $HOME/.zshenv. A ZDOTDIR the installer inherits was most likely
#      exported BY ~/.zshenv, and zsh never reads $ZDOTDIR/.zshenv then, so an
#      inherited ZDOTDIR is ignored (PM ruling on #11280's AC 3).
# What: probes a new non-interactive zsh with `_zsh_sees_dir`. Present: no
#      edit. Missing, or probe failed: appends the export line to
#      $HOME/.zshenv — without a prompt when stdin is not a terminal or
#      ASSUME_YES=1, after `confirm` otherwise — then probes again and prints
#      "Added …" only when the write succeeded and the new zsh sees the dir (or
#      the probe cannot run). When the re-probe still misses (ZDOTDIR set
#      before ~/.zshenv is read, e.g. by launchd or /etc/zshenv, or a
#      .zshenv that returns before the line) it prints a warning naming those
#      cases instead. A failed probe falls toward writing: the append is
#      idempotent, so the worst case is one redundant line, while falling
#      toward "present" would leave PATH unset, which is #11280.
#      Returns 1 when the write failed or the written line does not take
#      effect, 0 otherwise.
# Test: `test_zsh_missing_dir_is_added_without_prompt`,
#      `test_zsh_added_dir_resolves_in_every_mode`,
#      `test_zshrc_only_dir_still_gets_zshenv_line`,
#      `test_dir_already_in_zshenv_is_noop`,
#      `test_exported_zdotdir_still_writes_home_zshenv`,
#      `test_zshenv_line_not_taking_effect_warns`,
#      `test_unwritable_zshenv_reports_failure` in tests/test-install-path.sh.
_update_zsh_path() {
    _dir="$1"
    # #11280: never ${ZDOTDIR}; see the Why above.
    _rc="${HOME}/.zshenv"

    _probe=0
    _zsh_sees_dir "${_dir}" || _probe=$?
    if [ "${_probe}" -eq 0 ]; then
        case ":${PATH}:" in
            *":${_dir}:"*) ;;
            *)
                say ""
                say "${_dir} is already on PATH for new zsh shells."
                _say_current_terminal_hint "${_rc}"
                ;;
        esac
        return 0
    fi

    say ""
    if [ "${_probe}" -eq 2 ]; then
        say "Could not start zsh to check PATH; adding ${_dir} to ${_rc} (re-runs never duplicate it)."
    fi
    # #11280: only a terminal on stdin gets a prompt; `curl | sh` proceeds.
    if [ "${ASSUME_YES:-0}" != "1" ] && [ -t 0 ]; then
        if ! confirm "Add ${_dir} to your PATH in ${_rc}?"; then
            say "Skipped PATH modification. Add this to ${_rc} manually:"
            say "    export PATH=\"${_dir}:\$PATH\""
            return 0
        fi
    elif [ "${_probe}" -eq 1 ]; then
        say "Adding ${_dir} to PATH in ${_rc} (set TRUSTY_NO_MODIFY_PATH=1 to skip)."
    fi

    _write=0
    _append_path_export "${_dir}" "${_rc}" || _write=$?
    if [ "${_write}" -eq 1 ]; then
        err "could not write ${_rc}; PATH was NOT updated. Add this line to it yourself:"
        err "    export PATH=\"${_dir}:\$PATH\""
        return 1
    fi

    _verify=0
    _zsh_sees_dir "${_dir}" || _verify=$?
    if [ "${_verify}" -eq 1 ]; then
        warn "${_rc} names ${_dir}, but a new zsh still does not have it on PATH."
        warn "Likely causes: ZDOTDIR is set before ${_rc} is read (launchd, /etc/zshenv), so zsh reads \$ZDOTDIR/.zshenv instead;"
        warn "or ${_rc} returns or resets PATH before the added line."
        warn "Add this line to the .zshenv your zsh reads:  export PATH=\"${_dir}:\$PATH\""
        return 1
    fi
    if [ "${_write}" -eq 2 ]; then
        say "${_rc} already adds ${_dir} to PATH."
    elif [ "${_verify}" -eq 2 ]; then
        say "Added ${_dir} to PATH in ${_rc} (zsh could not be started to confirm it)."
    else
        say "Added ${_dir} to PATH in ${_rc}."
    fi
    _say_current_terminal_hint "${_rc}"
    return 0
}

# Why: Installing into the install dir is useless if it is not on PATH; wire
#      it up for the user's login shell. #11280: for zsh the dir is added
#      without a prompt when stdin is not a terminal (`curl … | sh`), judged by
#      what a new zsh sees; bash and other shells keep the prompt-or-skip
#      behaviour.
# What: Returns early (no probe, no edit) for an unsafe dir or
#      TRUSTY_NO_MODIFY_PATH=1. zsh: delegates to `_update_zsh_path`. bash and
#      other shells: if the dir is not on the installer's $PATH, appends an
#      export line to each RC file after `confirm` (#11430: under `curl | sh`
#      it asks on /dev/tty; with no terminal and no -y/TRUSTY_YES it skips),
#      idempotently. Returns 1 when a write failed
#      (an `error:` line is printed and no "Added" line), 0 otherwise.
# Test: `test_zsh_writes_only_zshenv`, `test_bash_writes_both_files`,
#      `test_bash_already_on_path_is_noop`, `test_bash_no_tty_still_skips`,
#      `test_no_modify_path_opt_out_is_noop`, `test_unsafe_install_dir_is_noop`,
#      `test_unwritable_bashrc_reports_failure` in tests/test-install-path.sh.
maybe_update_path() {
    _dir="$1"

    # Validate: only allow safe path characters to prevent shell RC injection.
    case "${_dir}" in
        *[!A-Za-z0-9/_.~-]*)
            warn "TRUSTY_INSTALL_DIR contains unsafe characters; skipping PATH modification"
            return 0
            ;;
    esac

    # #11280: checked before the zsh probe, so the opt-out starts no shell.
    if [ "${TRUSTY_NO_MODIFY_PATH:-}" = "1" ]; then
        return 0
    fi

    # Detect the RC file(s) from the login shell; default to ~/.profile.
    #
    # Why (#3874, revised per #3897 code-critic WARN): writing only to
    # .zshrc misses non-interactive/non-login invocations (e.g. a plain
    # `ssh host 'cmd'`), which zsh never sources .zshrc (or .zprofile) for.
    # The FIRST fix here wrote all three of .zshenv/.zprofile/.zshrc, but a
    # normal login+interactive session (the default for a new Terminal.app
    # window) sources ALL THREE in one shell — .zshenv, then .zprofile (it's
    # a login shell), then .zshrc (it's interactive) — so the install dir
    # landed in PATH three times from a single fresh install. `.zshenv` is
    # sourced UNCONDITIONALLY by every zsh invocation type (interactive,
    # login, non-interactive, script), so it alone is sufficient to fix
    # #3874's actual gap; writing the other two only added duplication risk
    # without covering any invocation .zshenv doesn't already cover. Kept
    # zsh on the same idempotent single-directory append machinery as
    # bash/profile below, just pointed at one file. #11280: that file is
    # $HOME/.zshenv (an inherited ZDOTDIR is ignored), and "already on PATH"
    # is a zsh probe, not
    # the installer's inherited $PATH (see `_update_zsh_path`).
    _shell_name="$(basename "${SHELL:-/bin/sh}")"
    case "${_shell_name}" in
        zsh)
            _update_zsh_path "${_dir}"
            return $?
            ;;
        bash)
            _rc_files="${HOME}/.bashrc ${HOME}/.bash_profile"
            _rc_display="${HOME}/.bashrc and ${HOME}/.bash_profile"
            ;;
        *)
            _rc_files="${HOME}/.profile"
            _rc_display="${HOME}/.profile"
            ;;
    esac

    case ":${PATH}:" in
        *":${_dir}:"*)
            # Already on PATH — nothing to do.
            return 0
            ;;
    esac

    say ""
    if confirm "Add ${_dir} to your PATH in ${_rc_display}?"; then
        _failed=""
        for _rc in ${_rc_files}; do
            _write=0
            _append_path_export "${_dir}" "${_rc}" || _write=$?
            if [ "${_write}" -eq 1 ]; then
                _failed="${_failed} ${_rc}"
            fi
        done
        # #11280: a failed write is an error, never an "Added" line.
        if [ -n "${_failed}" ]; then
            err "could not write${_failed}; PATH was NOT updated there. Add this line yourself:"
            err "    export PATH=\"${_dir}:\$PATH\""
            return 1
        fi
        say "Added ${_dir} to PATH in ${_rc_display}. Open a new terminal, or run:"
        say "    export PATH=\"${_dir}:\$PATH\""
    else
        say "Skipped PATH modification. Add this to your shell config manually:"
        say "    export PATH=\"${_dir}:\$PATH\""
    fi
}

# ---------------------------------------------------------------------------
# Download + verify + install
# ---------------------------------------------------------------------------

# Why: Verify integrity before trusting a downloaded binary; never install an
#      asset whose checksum does not match the published .sha256.
# What: Download .sha256 + tarball into the temp dir, verify with the detected
#      sha tool, then extract the `trusty-installer` primary binary AND the `tctl`
#      transitional alias (if present in the archive) into the install dir with
#      exec permissions.
# Test: Point at a known release; on match both binaries land in the install dir;
#      corrupt the tarball and confirm verification aborts non-zero.
download_and_install() {
    _version="$1"
    _target="$2"
    _install_dir="$3"
    _sha_tool="$4"

    _archive="${CRATE}-${_version}-${_target}.tar.gz"
    _sha_file="${_archive}.sha256"
    _extract_dir="${CRATE}-${_version}-${_target}"
    _url="${RELEASE_DL_BASE}/${TAG_PREFIX}${_version}/${_archive}"
    _sha_url="${_url}.sha256"

    # Always HTTPS; -sSfL fails loudly on HTTP errors and follows redirects.
    say "Downloading checksum ${_sha_file}..."
    curl -sSfL "${_sha_url}" -o "${TMP_DIR}/${_sha_file}" \
        || die "failed to download checksum from ${_sha_url}"

    say "Downloading ${_archive}..."
    curl -sSfL "${_url}" -o "${TMP_DIR}/${_archive}" \
        || die "failed to download archive from ${_url}"

    say "Verifying checksum..."
    # The published .sha256 is standard shasum format: "{hash}  {filename}".
    # Run the checker from inside the temp dir so the embedded bare filename
    # resolves correctly, using -c for an authoritative pass/fail.
    (
        cd "${TMP_DIR}" || exit 1
        if [ "${_sha_tool}" = "sha256sum" ]; then
            sha256sum -c "${_sha_file}"
        else
            shasum -a 256 -c "${_sha_file}"
        fi
    ) >/dev/null || die "checksum verification failed for ${_archive}; aborting install"
    say "Checksum OK."

    say "Extracting..."
    tar -xzf "${TMP_DIR}/${_archive}" -C "${TMP_DIR}" \
        || die "failed to extract ${_archive}"

    # Install each binary from the archive. The primary binary (trusty-installer)
    # must be present; the transitional alias (tctl) is installed if found in the
    # archive but is not required — older releases may not include it.
    mkdir -p "${_install_dir}" || die "failed to create install dir ${_install_dir}"
    for _bin_name in "${BIN}" tctl; do
        _src_bin="${TMP_DIR}/${_extract_dir}/${_bin_name}"
        if [ ! -f "${_src_bin}" ]; then
            if [ "${_bin_name}" = "${BIN}" ]; then
                die "expected binary not found in archive: ${_extract_dir}/${_bin_name}"
            else
                # tctl alias is optional; skip silently if not present.
                continue
            fi
        fi
        _tmp_bin="${_install_dir}/.${_bin_name}.tmp.$$"
        if ! install -m 0755 "${_src_bin}" "${_tmp_bin}" 2>/dev/null; then
            cp "${_src_bin}" "${_tmp_bin}" \
                || die "failed to copy binary to ${_install_dir}"
            chmod 0755 "${_tmp_bin}" \
                || die "failed to set permissions on temp install binary"
        fi
        mv "${_tmp_bin}" "${_install_dir}/${_bin_name}" || {
            rm -f "${_tmp_bin}"
            die "failed to move binary into place at ${_install_dir}/${_bin_name}"
        }
        say "Installed ${_bin_name} to ${_install_dir}/${_bin_name}"
    done
}

# ---------------------------------------------------------------------------
# Post-install bootstrap + notices
# ---------------------------------------------------------------------------

# Why: trusty-installer bootstraps the rest of the platform; running it completes setup.
#      Use the freshly-installed binary by absolute path so we do not depend
#      on the (possibly not-yet-updated) PATH. `trusty-installer install` itself
#      installs each platform component and exits non-zero (2) if any member
#      failed (see crates/trusty-installer/src/commands/install.rs) — that exit
#      code must propagate instead of being swallowed (#1992 finding 4 / #2038).
#      #11430: `tctl install` asks for consent only when its stdin is a
#      terminal (#2112), and under `curl | sh` stdin is the script pipe.
# What: Invoke `trusty-installer install -y` when ASSUME_YES=1; otherwise
#      `trusty-installer install`, with stdin from /dev/tty when stdin is not a
#      terminal but /dev/tty opens, so the user answers its prompt. Captures
#      its exit status, then (macOS only) prints one conditional sentence:
#      Full Disk Access matters only for trusty-search index roots on external
#      or network volumes (#12587). Returns the captured bootstrap exit
#      status as this function's own exit status (via `return`) so the caller
#      can act on it.
# Test: `test_curl_pipe_with_terminal_bootstraps_from_tty`,
#      `test_yes_bootstraps_with_yes_flag` in tests/test-install-path.sh;
#      tests/test-install-fda-note.sh pins the FDA sentence; a non-zero exit from the bootstrap
#      command is captured and returned rather than swallowed.
post_install() {
    _bin_path="$1"
    _bootstrap_status=0

    say ""
    say "Bootstrapping the platform with '${BIN} install'..."
    if [ "${ASSUME_YES}" = "1" ]; then
        "${_bin_path}" install -y || _bootstrap_status=$?
    elif [ ! -t 0 ] && _have_tty; then
        # #11430: give `tctl install` the user's terminal, not the script pipe.
        "${_bin_path}" install </dev/tty || _bootstrap_status=$?
    else
        "${_bin_path}" install || _bootstrap_status=$?
    fi

    if [ "${_bootstrap_status}" -ne 0 ]; then
        warn "'${BIN} install' exited ${_bootstrap_status}; one or more components may not be installed. Review output above."
    fi

    # #12587: one conditional sentence; FDA steps live in the linked doc.
    if [ "$(uname -s)" = "Darwin" ]; then
        say ""
        say "macOS: trusty-search needs Full Disk Access only for index roots on external or network volumes; see ${FDA_DOCS_URL}"
    fi

    return "${_bootstrap_status}"
}

# Why: Leave the user with one next command regardless of platform/path.
#      `${BIN} install` (#2560) already ran its own ensure + `stack health`
#      verify tail, and (#12443) `tm install` plus `tm fleet init --no-launch`,
#      and exited non-zero here if any of it failed (see `post_install`'s
#      exit-code propagation). The installer does every deterministic setup
#      step; the Architect does configuration that needs judgment (#12443,
#      ADR 0078).
# What: Print the final next-steps box: `tm architect` as the single next
#      command, and one line saying the Architect configures the rest.
# Test: Run end-to-end and confirm the box is the last thing printed; the
#      README's install steps quote these lines word for word (#12443).
print_next_steps() {
    say ""
    say "==================================================================="
    say "Installation complete and verified (ensure + stack health passed)."
    say ""
    say "Next step:"
    say "  tm architect"
    say "The Architect configures the rest."
    say ""
    say "Docs: ${REPO_URL}"
    say "==================================================================="
}

# Why: A partial/failed bootstrap must not tell the user everything is fine
#      (#1992 finding 4) — the summary and exit code must reflect reality.
# What: Print an honest failure/partial-failure box referencing the captured
#      bootstrap exit status and pointing at the retry command.
# Test: Called with a non-zero status; confirm the box says "incomplete" (not
#       "complete") and includes the retry command.
print_failure_summary() {
    _status="$1"
    _bin_path="$2"
    say ""
    say "==================================================================="
    say "Installation incomplete: '${BIN} install' exited with status ${_status}."
    say "The ${BIN}/tctl binaries installed, but one or more platform"
    say "components (daemons/MCP servers) failed to bootstrap — see the"
    say "component table and errors printed above for which ones."
    say ""
    say "Retry the bootstrap once the underlying issue is resolved:"
    say "  ${_bin_path} install"
    say ""
    say "Docs: ${REPO_URL}"
    say "==================================================================="
}

# Exit status when the bootstrap succeeded but the PATH update failed.
# `trusty-installer install` itself exits 0-3, and install.sh passes a failed
# bootstrap's status through unchanged, so 4 is reserved for this case alone.
EXIT_PATH_NOT_UPDATED=4

# Why (#11280): a failed PATH write printed one `error:` line that scrolled
#      away, and the run still ended "Installation complete and verified" with
#      exit 0, so a new terminal said "command not found" and CI saw success.
# What: prints the final summary and returns the installer's exit status.
#      Bootstrap failed: `print_failure_summary`, returns the bootstrap status
#      (the existing contract), plus the PATH note when that failed too.
#      Bootstrap ok, PATH failed: a box saying the components are verified but
#      PATH was NOT updated, with the exact export line, and returns
#      EXIT_PATH_NOT_UPDATED (4). Both ok: `print_next_steps`, returns 0.
# Test: `test_finish_install_reports_path_failure`,
#      `test_finish_install_success_and_bootstrap_failure` in
#      tests/test-install-path.sh.
finish_install() {
    _fi_bootstrap="$1"
    _fi_bin_path="$2"
    _fi_path_failed="$3"
    _fi_dir="$4"

    if [ "${_fi_bootstrap}" -ne 0 ]; then
        print_failure_summary "${_fi_bootstrap}" "${_fi_bin_path}"
        if [ "${_fi_path_failed}" = "1" ]; then
            _say_path_not_updated "${_fi_dir}"
        fi
        return "${_fi_bootstrap}"
    fi
    if [ "${_fi_path_failed}" = "1" ]; then
        say ""
        say "==================================================================="
        say "Installation incomplete: the platform components are installed and"
        say "verified, but ${_fi_dir} was NOT added to your PATH (see the error"
        say "above), so '${BIN}' and the other commands will not be found in a"
        say "new terminal."
        _say_path_not_updated "${_fi_dir}"
        say ""
        say "Docs: ${REPO_URL}"
        say "==================================================================="
        return "${EXIT_PATH_NOT_UPDATED}"
    fi
    print_next_steps
    return 0
}

# Why (#11280): the one line a user needs when PATH was not updated.
# What: prints the export line to add and where to add it.
# Test: `test_finish_install_reports_path_failure` asserts the export line.
_say_path_not_updated() {
    say ""
    say "PATH was NOT updated. Add this line to your shell startup file"
    say "(zsh: ~/.zshenv; bash: ~/.bashrc and ~/.bash_profile), then open a"
    say "new terminal:"
    say "    export PATH=\"${1}:\$PATH\""
}

# ---------------------------------------------------------------------------
# Cleanup
# ---------------------------------------------------------------------------

# Why: Never leave temp downloads behind, even on failure.
# What: Remove the temp working dir if it was created.
# Test: Trigger any exit and confirm TMP_DIR no longer exists.
cleanup() {
    if [ -n "${TMP_DIR:-}" ] && [ -d "${TMP_DIR}" ]; then
        rm -rf "${TMP_DIR}"
    fi
}

# ---------------------------------------------------------------------------
# main
# ---------------------------------------------------------------------------

# Why: Wrap logic in a function so locals work and the script can be piped
#      safely (curl | sh) — the body runs only after the whole file downloads.
# What: Parse flags, detect platform, resolve version, download/verify/install
#      (skipping when already current), fix PATH, then bootstrap and summarize.
# Test: Run end-to-end on a supported platform; run with -y and TRUSTY_VERSION;
#      re-run to exercise the idempotent skip path.
main() {
    trap 'cleanup' EXIT

    # Default assume-yes from env; the -y flag below can also set it.
    ASSUME_YES="${TRUSTY_YES:-0}"
    FORCE_INSTALL="${TRUSTY_FORCE:-0}"

    # Parse flags (supports both `sh install.sh -y` and `| sh -s -- -y`).
    while [ "$#" -gt 0 ]; do
        case "$1" in
            -y | --yes)
                ASSUME_YES="1"
                ;;
            --force)
                FORCE_INSTALL="1"
                ;;
            -h | --help)
                say "Usage: install.sh [-y]"
                say ""
                say "Environment:"
                say "  TRUSTY_VERSION           Pin a specific ${BIN} version"
                say "  TRUSTY_INSTALL_DIR       Install dir (default: ${DEFAULT_INSTALL_DIR})"
                say "  TRUSTY_YES=1             Skip all prompts (same as -y)"
                say "  TRUSTY_NO_MODIFY_PATH=1  Do not modify shell PATH"
                say "  GITHUB_TOKEN / GH_TOKEN  Auth header for release lookup (60/hr -> 5000/hr)"
                exit 0
                ;;
            *)
                die "unknown argument '$1' (use -y for non-interactive)"
                ;;
        esac
        shift
    done

    # #11430: no terminal (or CI set) and no -y means no one can confirm;
    # stop now, before the download, the PATH edit or any other change.
    require_consent_terminal

    # Required tools.
    need_cmd curl || die "'curl' is required but not found on PATH"
    need_cmd tar || die "'tar' is required but not found on PATH"

    _target="$(detect_target)"
    _sha_tool="$(detect_sha_tool)"
    _install_dir="${TRUSTY_INSTALL_DIR:-${DEFAULT_INSTALL_DIR}}"

    _version="$(resolve_version)"
    # #14016: hand the pin, normalised, to `trusty-installer install`, so the
    # installer placed here is kept as its own member, not refused or replaced.
    if [ -n "${TRUSTY_VERSION:-}" ]; then
        TRUSTY_VERSION="${_version}"
        export TRUSTY_VERSION
    fi
    say "Target:      ${_target}"
    say "Version:     ${_version}"
    say "Install dir: ${_install_dir}"

    # Idempotency: if trusty-installer is on PATH and already the target version,
    # skip download. We still run `trusty-installer install` below (it is itself
    # idempotent).
    _existing="$(command -v "${BIN}" 2>/dev/null || true)"
    _need_install="1"
    if [ "${FORCE_INSTALL}" != "1" ] && [ -n "${_existing}" ]; then
        _existing_ver="$("${_existing}" --version 2>/dev/null | awk 'NR==1{print $2}' || true)"
        if [ "${_existing_ver}" = "${_version}" ]; then
            # Security note: this skips checksum re-verification of the existing binary.
            # Run with --force / TRUSTY_FORCE=1 to always re-download and re-verify.
            say "${BIN} ${_version} is already installed, skipping download."
            warn "Skipping integrity check for existing ${BIN} ${_version}. Use --force to re-verify."
            _need_install="0"
        fi
    fi

    # #11280: a failed PATH update is recorded, the bootstrap still runs (the
    # binaries are installed), and finish_install reports it at the end.
    _path_failed=0
    if [ "${_need_install}" = "1" ]; then
        # Create temp working dir now that we know we will download.
        TMP_DIR="$(mktemp -d 2>/dev/null || mktemp -d -t trusty-install)" \
            || die "failed to create temp directory"

        download_and_install "${_version}" "${_target}" "${_install_dir}" "${_sha_tool}"
        maybe_update_path "${_install_dir}" || _path_failed=1
        _bin_path="${_install_dir}/${BIN}"
    else
        _bin_path="${_existing}"
        # #11280: a re-run that skips the download still fixes PATH when the
        # existing binary is the one in the install dir (e.g. on PATH only
        # through ~/.zshrc, which `zsh -c` never reads).
        if [ "$(dirname "${_existing}")" = "${_install_dir}" ]; then
            maybe_update_path "${_install_dir}" || _path_failed=1
        fi
    fi

    _bootstrap_status=0
    post_install "${_bin_path}" || _bootstrap_status=$?

    _final_status=0
    finish_install "${_bootstrap_status}" "${_bin_path}" "${_path_failed}" "${_install_dir}" \
        || _final_status=$?
    exit "${_final_status}"
}

# Why: lets tests (tests/test-install-path.sh) source this file to exercise
#      individual functions (e.g. maybe_update_path) without triggering the
#      full network install flow. Unset (the curl|sh default) behaves exactly
#      as before — main always runs.
# What: skips the `main "$@"` call iff TRUSTY_INSTALL_SOURCE_ONLY=1.
if [ "${TRUSTY_INSTALL_SOURCE_ONLY:-0}" != "1" ]; then
    main "$@"
fi
