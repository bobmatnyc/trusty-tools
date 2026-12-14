#!/usr/bin/env bash
#
# run_or_cargo.sh — installed-binary-first, cargo-run-fallback runner shared by
# the thin "exec cargo run -p <crate> --bin <bin>" gate wrappers (issue #8021
# rollup item: doc gates queuing behind agent Rust builds).
#
# Why: check_sld.sh, check-version-parity.sh and check_capabilities.sh each
#   `exec cargo run` unconditionally. `cargo run` takes the workspace build
#   lock shared with every other cargo invocation on the machine, agent builds
#   included — a docs-only PR that needs no compile can queue behind one and
#   time out (owner-verified: check_sld.sh's 180s attempt timed out; sibling
#   doc checks took 218-338s). When the wrapped binary is already installed
#   (`cargo install`), running it directly takes no lock at all.
#
# What: run_or_cargo <bin-name> <crate> <cargo-bin-name> -- <args...>
#   - <bin-name> is already on PATH and the first semver word of its `--version`
#     line (`<name> X.Y.Z` or `<name> X.Y.Z (<sha>)`, #13522) equals
#     crates/<crate>/Cargo.toml's version: exec it directly with
#     <args...>. Fastest path; takes no cargo lock. A version mismatch, or a
#     version either side cannot read, takes the cargo-run path below (#12219).
#     NOTE: a matching version still trusts whatever build put the binary on
#     PATH — for a self-referential drift check (check_capabilities.sh
#     comparing committed output against the CURRENT source), an installed
#     binary that predates this checkout's own changes can miss drift that a
#     fresh build of the checkout itself would catch. Callers checking a
#     crate's own generator output against its own uncommitted changes should
#     weigh that before relying on this fast path.
#   - Otherwise: `cargo run --locked` for <crate>'s <cargo-bin-name>, scoped to
#     a dedicated CARGO_TARGET_DIR (never the workspace's shared target/, so it
#     cannot contend with an agent's own build: TRUSTY_SCRIPTS_TARGET_DIR, else
#     <config_dir>/.trusty-tools/cargo-target/scripts from scripts/lib/install_paths.py,
#     #11821) and `--offline` when
#     `cargo metadata --offline` already resolves. A 180s timeout (GNU
#     `timeout`/`gtimeout` if present, else a portable bash watchdog) turns a
#     stuck build-lock wait into a named, non-zero-exit error instead of a
#     silent hang or a bare 124.
#   Reports which path it took in exactly one line on stderr.
#
# Usage (sourced):
#   . "$(dirname "${BASH_SOURCE[0]}")/lib/run_or_cargo.sh"
#   run_or_cargo sld-lint trusty-sld-lint sld-lint -- --root "$REPO_ROOT" "$@"
#
# Exit: never returns on success or on the installed-binary path (execs into
#   the target process). On the cargo-run fallback, exits with the wrapped
#   command's own exit code, 1 with a named error line on timeout, or 2 when
#   the install config dir cannot be resolved (nothing is built or created).
#
# Test: scripts/run_or_cargo_selftest.sh covers the PATH-versus-source choice
#   (stale, matching and unreadable versions, #12219). The cargo-run fallback
#   itself is exercised by running check_sld.sh / check-version-parity.sh /
#   check_capabilities.sh with sld-lint/publish-guard absent from PATH.

TRUSTY_RUN_OR_CARGO_TIMEOUT_SECS="${TRUSTY_RUN_OR_CARGO_TIMEOUT_SECS:-180}"
# #11821: this file's directory, for install_paths.py.
# #12021: one assignment in the self-location idiom, so tm's pm-guard resolves
# the install_paths.py path statically instead of failing closed.
_RUN_OR_CARGO_LIB="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# _run_or_cargo_bash_timeout <secs> <cmd...> — portable fallback for hosts with
# neither GNU `timeout` nor `gtimeout` (e.g. stock macOS system bash). Runs
# <cmd...> in the background, races a watchdog `sleep`, and SIGTERMs (then
# SIGKILLs) the child if the watchdog wins. Reports 124 on a timeout, exactly
# like GNU `timeout`, so the caller has one exit code to check regardless of
# which mechanism ran.
_run_or_cargo_bash_timeout() {
  local secs="$1"
  shift
  "$@" &
  local pid=$!
  (
    sleep "$secs"
    if kill -0 "$pid" 2>/dev/null; then
      kill -TERM "$pid" 2>/dev/null
      sleep 1
      kill -KILL "$pid" 2>/dev/null
    fi
  ) &
  local watchdog=$!
  local rc=0
  wait "$pid" 2>/dev/null || rc=$?
  kill "$watchdog" 2>/dev/null
  wait "$watchdog" 2>/dev/null
  if [ "$rc" -eq 143 ] || [ "$rc" -eq 137 ]; then
    return 124
  fi
  return "$rc"
}

# _run_or_cargo_source_version <crate> — prints the literal `[package]`
# version from crates/<crate>/Cargo.toml, or nothing when the manifest is
# missing or the version is not a literal (e.g. `version.workspace = true`).
# #12219: run_or_cargo compares an installed binary against it.
_run_or_cargo_source_version() {
  local manifest="$_RUN_OR_CARGO_LIB/../../crates/$1/Cargo.toml"
  [ -f "$manifest" ] || return 0
  awk -F'"' '/^\[/ { pkg = ($0 == "[package]") }
    pkg && /^version[[:space:]]*=[[:space:]]*"/ { print $2; exit }' "$manifest"
}

run_or_cargo() {
  local bin_name="$1" crate="$2" cargo_bin="$3"
  shift 3
  if [ "${1:-}" = "--" ]; then shift; fi

  local installed
  if installed="$(command -v "$bin_name" 2>/dev/null)"; then
    # #12219: exec the PATH binary only when its --version matches the crate's
    # Cargo.toml version; a stale or unreadable one falls back to cargo run.
    local have want
    have="$("$installed" --version 2>/dev/null | awk 'NR == 1 { for (i = 2; i <= NF; i++) if ($i ~ /^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.+-]*)?$/) { print $i; exit } }')" || have=""
    want="$(_run_or_cargo_source_version "$crate")"
    if [ -n "$want" ] && [ "$have" = "$want" ]; then
      echo "run_or_cargo: using installed '${installed}' ${have} (PATH) — no cargo build lock taken" >&2
      exec "$installed" "$@"
    fi
    echo "run_or_cargo: installed '${installed}' is version '${have:-unknown}', source ${crate} is '${want:-unknown}'; using the source" >&2
  fi

  local target_dir="${TRUSTY_SCRIPTS_TARGET_DIR:-}"
  if [ -z "$target_dir" ]; then
    # #11821: the config dir is configurable per install; ask the shared resolver, never guess $HOME.
    local config_dir
    config_dir="$(python3 -I "$_RUN_OR_CARGO_LIB/install_paths.py" | awk -F'\t' '$1 == "config_dir" && $2 ~ /^\// { print $2 }')" || config_dir=""
    if [ -z "$config_dir" ]; then
      echo "FAIL: run_or_cargo: cannot resolve the install config dir via scripts/lib/install_paths.py (needs python3); install ${bin_name} or set TRUSTY_SCRIPTS_TARGET_DIR" >&2
      exit 2
    fi
    target_dir="$config_dir/.trusty-tools/cargo-target/scripts"
  fi
  echo "run_or_cargo: '${bin_name}' not found on PATH; falling back to 'cargo run -p ${crate} --bin ${cargo_bin}' (CARGO_TARGET_DIR=${target_dir})" >&2

  local offline_flags=()
  if cargo metadata --offline --no-deps >/dev/null 2>&1; then
    offline_flags=(--offline)
  fi

  local tcmd=""
  if command -v timeout >/dev/null 2>&1; then
    tcmd="timeout"
  elif command -v gtimeout >/dev/null 2>&1; then
    tcmd="gtimeout"
  fi

  # The caller runs under `set -e` (this file is sourced, not exec'd), so a
  # bare failing command right here would trigger errexit and exit the shell
  # BEFORE the `rc=$?` assignment below ever ran — silently dropping both the
  # named timeout message and the missing-binary summary this function exists
  # to print. `&& rc=0 || rc=$?` keeps the failure inside a tested conditional,
  # which is what `set -e` treats as "already handled".
  local rc=0
  if [ -n "$tcmd" ]; then
    CARGO_TARGET_DIR="$target_dir" "$tcmd" "$TRUSTY_RUN_OR_CARGO_TIMEOUT_SECS" \
      cargo run --quiet --locked "${offline_flags[@]}" -p "$crate" --bin "$cargo_bin" -- "$@" \
      && rc=0 || rc=$?
  else
    CARGO_TARGET_DIR="$target_dir" _run_or_cargo_bash_timeout "$TRUSTY_RUN_OR_CARGO_TIMEOUT_SECS" \
      cargo run --quiet --locked "${offline_flags[@]}" -p "$crate" --bin "$cargo_bin" -- "$@" \
      && rc=0 || rc=$?
  fi

  if [ "$rc" -eq 124 ]; then
    echo "FAIL: doc gate timed out waiting for the build lock; install ${bin_name} or set TRUSTY_SCRIPTS_TARGET_DIR" >&2
    exit 1
  fi
  exit "$rc"
}
