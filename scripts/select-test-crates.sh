#!/usr/bin/env bash
#
# select-test-crates.sh — map a changed-file set to the workspace crates
#   whose tests that change can affect (#7753).
#
# Why: the test ladder in CLAUDE.md (rung 3: the changed crate; rung 4: add
#   each direct dependent) is applied by judgment today, and judgment
#   over-tests. One change that was mostly a prose markdown asset in
#   trusty-agents-common ran all 13,000 trusty-mpm tests plus trusty-code;
#   several agents have hit memory-pressure SIGKILLs running full suites in
#   parallel as a result. If a code path does not change, and nothing it
#   depends on changed either, its tests cannot have a new answer — crate-level
#   selection proves that mechanically instead of by eyeballing a diff.
#
# What: prints, one per line, the name (from each crate's own Cargo.toml, not
#   its directory) of every workspace crate whose test run the given change
#   set can affect: each crate that OWNS a changed file, plus the transitive
#   reverse-dependency closure of those crates (every crate that depends on
#   an owning crate, directly or through another workspace crate), where
#   "depends on" includes normal, dev and build dependencies — a
#   dev-dependency change can break a dependent's tests without touching its
#   library surface (see trusty-code-gui's dependency on trusty-code through a
#   compiled-in-constant test, documented in ci-crate-relevance.sh).
#
#   Workspace membership and each crate's on-disk directory come from
#   `cargo metadata --no-deps --format-version 1` (manifest-only, no registry
#   index, no network). The dependency edges used for the reverse closure come
#   from `cargo metadata --format-version 1` (the full resolve graph), filtered
#   to edges between two workspace members — an external registry crate never
#   appears in the closure or the output.
#
#   This intentionally does NOT reuse ci-crate-relevance.sh's inline Python:
#   that script answers a different question (is changed-set X inside crate
#   C's FORWARD closure, built from `--no-deps` manifest `dependencies`
#   arrays) than this one (which crates sit in the REVERSE closure of the
#   directly-changed set, built from the full resolve graph so dev/build
#   edges are captured the same way cargo itself resolves them). Reusing its
#   generic shape — build a dir/name map, then BFS over an edge set derived
#   from `cargo metadata`, fail open on any error — rather than its code: the
#   two scripts read different metadata and walk the graph in opposite
#   directions, so sharing the Python would mean threading a direction flag
#   through code whose only other caller is a required, already-selftested CI
#   gate. Duplicating the SHAPE, not the graph-source or the direction, is the
#   defensible reuse here; see the report for the alternative considered.
#
# File-to-crate mapping (in this order; first match wins):
#   1. `crates/<dir>/**`            -> the crate whose manifest lives at the
#                                       most specific (longest) matching
#                                       `crates/...` directory prefix.
#      Plus (#12635), for a path of ANY class: a path SOURCE_READERS declares
#      as read by another crate's tests (equal to, or under, a declared path)
#      -> that crate too, direct only. A test that reads a sibling crate's
#      source by path has no Cargo edge for the closure to follow.
#   2. Root `Cargo.toml`, `Cargo.lock`, `rust-toolchain`,
#      `rust-toolchain.toml`, `.cargo/**`, `clippy.toml`, `rustfmt.toml`,
#      `deny.toml`                  -> ALL crates (every cargo invocation
#                                       reads these).
#   2a. (#14170) A `Cargo.lock` whose two sides differ ONLY in the `version` of
#      workspace members (their own entry, and the same version where a
#      dependency list spells it) -> those members, through the reverse
#      closure, not ALL. `lock_members` below holds the comparison. Any other
#      difference, a side that cannot be read or parsed, and any doubt
#                                    -> ALL. The two sides are the ends of
#                                       --range, HEAD and the index in
#                                       --staged, or --lock-range in --files;
#                                       --files alone names no two sides.
#   3. The affected-crate CI job's own inputs — `.github/workflows/ci.yml`,
#      this script, `scripts/ci-affected-test-plan.sh`, their selftests, and
#      the job's helpers `scripts/ci-create-local-main.sh`,
#      `scripts/ci-free-disk-space.sh`, `scripts/ci-apt-install.sh`
#                                    -> the CANARY set (trusty-common +
#                                       trusty-mpm), unioned with each Tauri
#                                       UI crate `ci-crate-relevance.sh`
#                                       answers `true` for over the same
#                                       change set. Direct only, no closure.
#   4. Any other `scripts/**` or `.github/**` path
#                                    -> each crate with a `*.rs` file (build.rs,
#                                       tests, include_str!, production code)
#                                       whose non-comment line names that path
#                                       literally, found by `git grep` at
#                                       selection time. Counts only when the
#                                       path EXISTS on disk or, in --range /
#                                       --staged mode, existed at the diff's
#                                       base (a deleted or renamed script), so
#                                       a fixture string like "scripts/go.sh"
#                                       selects nothing. `./`, `../`,
#                                       `{root}/` and `/abs/` prefixes all
#                                       name the path; `myscripts/` does not.
#                                       No reference -> NO crates.
#                                       Direct only: a build.rs failure shows
#                                       in the owning crate's own test run.
#      Plus (#12023): a path SCRIPT_READERS declares as read or run by a
#      crate's tests -> that crate, direct only. Covers a script a test
#      reaches through a computed path (`.join(name)`), which the literal scan
#      cannot see. Declared once, in SCRIPT_READERS; a script no test reads
#      still selects nothing.
#      Plus: a `scripts/<name>.sh` directly in `scripts/` (no subdirectory,
#      extension exactly `sh`) whose content contains the substring
#      `codesign` — on disk, or at the diff's base for a deleted, renamed or
#      edited script -> trusty-common. This mirrors the directory scan
#      `codesign_scripts` in crates/trusty-common/src/launchd_labels/tests.rs,
#      read by `codesign_scripts_name_identifiers_by_convention`; change the
#      two together.
#   Plus (#12648), for a path of ANY class: a file in trusty-common's
#      launchd label scan (`no_stray_launchd_label_literals_in_workspace_sources`)
#      — basename in LAUNCHD_SCAN_NAMES, no directory segment in
#      LAUNCHD_SCAN_SKIP_DIRS — whose on-disk content names a
#      LAUNCHD_SCAN_PREFIXES token -> trusty-common, direct only. A deleted
#      file, or one naming no label, cannot add a stray and selects nothing.
#      The selftest's drift guard fails when these lists and the test differ.
#   Plus (#12648 part 2), for a `.rs` path, from the diff's ADDED lines only
#      (a removed or unchanged line never triggers; `--files` mode has no diff,
#      so these rules stay silent there):
#      R1: a non-comment added line naming a LAUNCHD_SCAN_PREFIXES token, in a
#          `.rs` file the label scan walks (no LAUNCHD_SCAN_SKIP_DIRS segment,
#          not a `tests.rs` / `*_test(s).rs`)        -> trusty-common, direct.
#      R4: per file: the file's added lines name a credential-test mutation
#          (CRED_MUTATIONS) on any line and an upper-case credential name
#          (TOKEN, SECRET, PASSWORD, API_KEY, _KEY) on any line, in ANY `.rs`
#          file
#          -> trusty-mpm (`every_credential_test_is_serial_and_sandboxed`),
#          direct. Mirrors MUTATIONS / MARKERS in
#          crates/trusty-mpm/src/credential_test_scan_tests.rs.
#      R2, R3 (trusty-search source sweeps) and R5, R6 (manifest add/delete/
#      rename read by trusty-mpm's component labels test) add NO rule: the
#      selftest's anchor cases pin that they select nothing extra today.
#   5. `docs/**`, `website/**`, a root-level `*.md`
#                                    -> NO crates, except a path that
#                                       SOURCE_READERS declares (#14170).
#   5a. `assistants-app-native/**` (the Swift app, #14170)
#                                    -> NO crates, except a path that
#                                       SOURCE_READERS declares. No crate
#                                       source, build script, manifest or
#                                       `include_*!` names the directory; the
#                                       selftest's drift guard checks that.
#                                       The launchd rule above still applies.
#   5b. (#14240) The other tracked top-level paths: `classify_path` holds one
#      explicit rule per group, with its reason. Most name no crate there and
#      select what SOURCE_READERS declares.
#   6. anything else                -> HOLD (#14240): no crate on stdout, each
#                                       such path on stderr, exit 10, whatever
#                                       the other paths select. Also held, and
#                                       checked before rule 1: an absolute path,
#                                       or one with an empty, `.` or `..`
#                                       segment.
#      The way out: find what reads the path, add a rule to `classify_path` (and
#      a SOURCE_READERS line for a reader) with a selftest case, select again.
#      Rules match names, so this also works for a deleted file, a former
#      directory and the files of a removed crate. Such a rule may go once no
#      range under test contains the deletion.
#   Rules 2-4: owner ruling 2026-09-23 on #7777. A literal scan that cannot
#   run (git grep error) fails open to ALL, and so does a canary crate or the
#   codesign crate that is not a workspace member.
#
# FAIL OPEN. A `cargo metadata` failure, a missing `jq`, or an empty/
#   unresolvable change set prints every crate cargo metadata (or, failing
#   that, a filesystem fallback scan of `crates/*/Cargo.toml`) can find, warns
#   on stderr, and exits 0 — same doctrine as ci-crate-relevance.sh: a broken
#   detector must cost a full test run, never a silent skip.
#
# trusty-common's `default` feature set is empty (#4901) — `-p trusty-common`
#   alone is a `compile_error!`. Which specific feature a change needs is not
#   mechanically derivable from a changed path: Cargo.toml declares feature
#   NAMES, not the source directories they gate. `--cargo-args` mode carries a
#   small, hand-maintained override table (CARGO_ARGS_FEATURE_OVERRIDES below)
#   with one entry, trusty-common -> `--features unconditional-only`: the
#   universally-compiling subset from CLAUDE.md's own feature table, correct
#   regardless of which gated module actually changed. A caller who knows the
#   change touched a specific gated module (memory_core, an embedder variant)
#   should widen manually per CLAUDE.md.
#
# Usage:
#   scripts/select-test-crates.sh                    # origin/main...HEAD
#   scripts/select-test-crates.sh --staged            # index + untracked
#   scripts/select-test-crates.sh --files a.rs b.rs   # explicit path list
#   scripts/select-test-crates.sh --files -- --odd.rs # `--`-prefixed path
#   scripts/select-test-crates.sh --range <a>..<b>    # explicit two-dot range
#   scripts/select-test-crates.sh --lock-range <a>..<b> --files Cargo.lock
#                                  # the two Cargo.lock sides for rule 2a
#   scripts/select-test-crates.sh --cargo-args         # `-p a -p b ...`
#   scripts/select-test-crates.sh --check-tracked      # no crates: does every
#                                                      # tracked path have a rule?
#   scripts/select-test-crates.sh --classify-only --range <a>..<b>
#                                  # no crates: does every changed path have a
#                                  # rule? Reads no dependency graph. For a
#                                  # docs-only PR, which runs no tests.
#
# Output: one crate `name` per line (default), or a single `-p a -p b ...`
#   line (--cargo-args). No output at all is a valid, correct answer for a
#   change set that maps to no crate (docs-only).
#   stderr carries `select-test-crates: note: ...` lines: each path that selects
#   ALL (three per reason, then a count) with the reason, the member versions
#   rule 2a accepted, and each path rule 5a kept from selecting ALL. A
#   `WARNING:` line means a detection failure, never a rule (#14170).
#
#   --check-tracked and --classify-only print nothing on stdout.
#
# Exit: 10 when a changed path is unclassified (rule 6), and for nothing else:
#   a hold, never "no crates" and never "all crates". A failure that keeps the
#   paths from being classified at all fails open instead; only the changed
#   paths of a directory under crates/ without a Cargo.toml still hold then.
#   0 for every other well-formed invocation, including every detection
#   failure covered by FAIL OPEN above (a bad `--range`, missing value on
#   `--range`, unresolvable ref, a diff base that is not one commit, `a^!` on
#   a merge commit, missing `cargo`/`jq`, bash <4 — see below). `a^!` on a
#   single-parent commit diffs from `a^`; on a merge commit git prints a
#   combined diff, which omits a change one parent already carried, so it
#   fails open; `a^-` does not resolve to one commit and fails open.
#   Exit 3 when a fail-open path cannot name a single crate (bash <4 with no
#   crate found, no temp dir, an empty fallback scan): empty output would read
#   as "nothing to test" and turn the plan green.
#   Exit 3 also for every FAIL OPEN case under --check-tracked and
#   --classify-only: they have no crates to fall back to, and no answer is no
#   pass.
#   A malformed CLI invocation — an argument this parser does not recognize
#   at all — exits 2 with a usage message on stderr; that scope exclusion is
#   deliberate (#7777 review) so a real usage typo stays visible to a human
#   or CI caller instead of silently vanishing into a full-workspace run. A
#   `--files` path that itself starts with `--` is NOT such a typo — pass it
#   after a literal `--` sentinel (see Usage above) and it is treated as a
#   path, exit 0, same as any other file.
#
# Requires bash 4+ (associative arrays). macOS ships bash 3.2.57 as
#   `/bin/bash`; under it this script detects the version up front, warns on
#   stderr, and routes through the same FAIL OPEN behavior — it never falls
#   through to bash 3.2's silent `declare -A` failure and an empty result
#   indistinguishable from "nothing to test" (#7777 review).
#
# Test: scripts/select-test-crates_selftest.sh

set -uo pipefail

# The exit code of rule 6. ci-affected-test-plan.sh and lib/gate_plan.py read it.
HOLD_EXIT=10

MODE="range"
RANGE_SPEC="origin/main...HEAD"
CARGO_ARGS_MODE=0
CLASSIFY_ONLY=0
LOCK_RANGE=""
FILES=()

usage() {
  cat <<'EOF'
Usage: select-test-crates.sh [--staged | [--lock-range <a>..<b>] --files <path>... | --range <a>..<b> | --check-tracked] [--classify-only | --cargo-args]
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --staged)
      MODE="staged"
      shift
      ;;
    --check-tracked)
      MODE="tracked"
      CLASSIFY_ONLY=1
      shift
      ;;
    --classify-only)
      CLASSIFY_ONLY=1
      shift
      ;;
    --files)
      MODE="files"
      shift
      # #7777: a literal `--` ends options so a `--`-prefixed path is still a path
      while [ $# -gt 0 ] && [ "$1" != "--" ] && [ "${1#--}" = "$1" ]; do
        FILES+=("$1")
        shift
      done
      if [ $# -gt 0 ] && [ "$1" = "--" ]; then
        shift
        while [ $# -gt 0 ]; do
          FILES+=("$1")
          shift
        done
      fi
      ;;
    --range)
      MODE="range"
      # #7777: consume one or two tokens so a bare --range cannot loop, and reject a flag-looking value
      if [ $# -ge 2 ] && [ "${2#--}" = "$2" ]; then
        RANGE_SPEC="$2"
        shift 2
      else
        RANGE_SPEC=""
        shift
      fi
      ;;
    --lock-range)
      # Same value rule as --range; without a value rule 2a selects ALL.
      if [ $# -ge 2 ] && [ "${2#--}" = "$2" ]; then
        LOCK_RANGE="$2"
        shift
      fi
      shift
      ;;
    --cargo-args)
      CARGO_ARGS_MODE=1
      shift
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      echo "select-test-crates: unknown argument '$1'" >&2
      usage >&2
      exit 2
      ;;
  esac
done

# #14249: before the first cargo call, which rewrites Cargo.lock in a sparse worktree
bash "$(dirname "${BASH_SOURCE[0]}")/lib/require_full.sh" "." || exit 2

# #7777: guard bash <4 before the first declare -A, which fails silently and empties the result
if [ "${BASH_VERSINFO[0]:-0}" -lt 4 ] 2>/dev/null; then
  if [ "$CLASSIFY_ONLY" = "1" ]; then
    echo "select-test-crates: ERROR: need bash 4+ to classify the paths" >&2
    exit 3
  fi
  echo "select-test-crates: WARNING: running under bash ${BASH_VERSION:-<unknown>} (need bash 4+ for associative arrays) — printing ALL crates" >&2
  BASH32_NAMES=""
  if command -v cargo >/dev/null 2>&1 && command -v jq >/dev/null 2>&1; then
    BASH32_NAMES="$(cargo metadata --no-deps --format-version 1 --offline 2>/dev/null | jq -r '.packages[].name' 2>/dev/null)"
    [ -n "$BASH32_NAMES" ] || BASH32_NAMES="$(cargo metadata --no-deps --format-version 1 2>/dev/null | jq -r '.packages[].name' 2>/dev/null)"
  fi
  if [ -z "$BASH32_NAMES" ]; then
    BASH32_ROOT="$(git rev-parse --show-toplevel 2>/dev/null)"
    if [ -n "$BASH32_ROOT" ] && [ -d "${BASH32_ROOT}/crates" ]; then
      for f in "${BASH32_ROOT}"/crates/*/Cargo.toml; do
        [ -f "$f" ] || continue
        n="$(awk '
          /^\[package\]/ { inpkg = 1; next }
          /^\[/ { inpkg = 0 }
          inpkg && /^name[[:space:]]*=/ {
            line = $0
            sub(/^name[[:space:]]*=[[:space:]]*"/, "", line)
            sub(/".*/, "", line)
            print line
            exit
          }
        ' "$f")"
        [ -n "$n" ] && BASH32_NAMES="${BASH32_NAMES}${BASH32_NAMES:+$'\n'}${n}"
      done
    fi
  fi
  if [ -z "$BASH32_NAMES" ]; then
    echo "select-test-crates: ERROR: could not determine any crate names under bash <4 — no output produced" >&2
    exit 3
  fi
  if [ "$CARGO_ARGS_MODE" = "1" ]; then
    BASH32_ARGS=""
    while IFS= read -r n; do
      [ -n "$n" ] || continue
      BASH32_ARGS="${BASH32_ARGS:+$BASH32_ARGS }-p $n"
      [ "$n" = "trusty-common" ] && BASH32_ARGS="${BASH32_ARGS} --features unconditional-only"
    done < <(printf '%s\n' "$BASH32_NAMES" | sort -u)
    [ -n "$BASH32_ARGS" ] && printf '%s\n' "$BASH32_ARGS"
  else
    printf '%s\n' "$BASH32_NAMES" | sort -u
  fi
  exit 0
fi

TMPDIR_SELF="$(mktemp -d 2>/dev/null)" || {
  echo "select-test-crates: ERROR: cannot create a temp dir — no output produced" >&2
  exit 3
}
trap 'rm -rf "${TMPDIR_SELF}"' EXIT

CHANGED_FILE="${TMPDIR_SELF}/changed.txt"
MEMBERS_FILE="${TMPDIR_SELF}/members.json"
RESOLVE_FILE="${TMPDIR_SELF}/resolve.json"
DIRMAP_FILE="${TMPDIR_SELF}/dirmap.tsv"
EDGES_FILE="${TMPDIR_SELF}/edges.tsv"

declare -A NAME_OF_DIR=()
ALL_CRATES=()

# ---------------------------------------------------------------------------
# trusty-common's empty default feature set (#4901): a small, documented
# override rather than an attempted per-module mechanical guess. See header.
# ---------------------------------------------------------------------------
declare -A CARGO_ARGS_FEATURE_OVERRIDES=(
  [trusty-common]="--features unconditional-only"
)

# #7777 ruling (b): what a change to the affected-crate job's own inputs tests.
CANARY_CRATES="trusty-common trusty-mpm"
# The crate whose test scans every codesign script (rule 4, codesign_script).
CODESIGN_CRATE="trusty-common"
# #12648: the build/deploy-file half of trusty-common's launchd label scan
# (`collect_scannable_files` and `extract_labels` in
# crates/trusty-common/src/launchd_labels/tests.rs). One line each: the
# selftest drift guard reads them back.
LAUNCHD_SCAN_CRATE="trusty-common"
LAUNCHD_SCAN_SKIP_DIRS="target tests benches node_modules docs .git .claude test-data testdata vmtest-harness"
LAUNCHD_SCAN_NAMES="Makefile *.sh *.plist *.yml"
LAUNCHD_SCAN_PREFIXES="com.trusty. com.bobmatnyc."
# #12648 part 2, R4: the crate whose test scans every credential test, and the
# env-mutation words (whole identifiers) that scan keys on.
CRED_SCAN_CRATE="trusty-mpm"
CRED_MUTATIONS="set_var remove_var load_env_local_once EnvVarGuard with_env in_sandbox CredentialSandbox"
# #12023: the ONE declaration of which scripts a crate's tests read or run
# WITHOUT a `scripts/<name>` literal in Rust source (rule 4's scan cannot see
# a path built with `.join(name)`). One `<crate> <path>` pair per line.
# trusty-mpm's `the_repo_gate_scripts_allow_8879` runs the five gates below
# through the pm-guard, which reads each script and every script it sources
# or runs: every guarded gate -> lib/require_full.sh; check_line_cap ->
# lib/sloc_awk.sh; check_changelog_fragment ->
# lib/source_class.sh, assemble-changelog.sh, check-changelog-assembled.sh (->
# lib/crate_lookup.sh);
# check_sld -> lib/run_or_cargo.sh -> lib/install_paths.py; release-gate ->
# sandbox_daemon.sh (-> lib/bin_fresh.sh, lib/sandbox_install_paths.sh ->
# .py, lib/sandbox_exec.sh, lib/sandbox_sweep.sh), lib/install_paths.py. Add a line when a test starts
# reading another script; ci-affected-test-plan-selftest.sh fails when a gate
# that test names, or a lib file a gate sources, is missing here.
SCRIPT_READERS="
trusty-mpm scripts/check_line_cap.sh
trusty-mpm scripts/check_test_pointers.sh
trusty-mpm scripts/check_changelog_fragment.sh
trusty-mpm scripts/check_sld.sh
trusty-mpm scripts/release-gate.sh
trusty-mpm scripts/assemble-changelog.sh
trusty-mpm scripts/check-changelog-assembled.sh
trusty-mpm scripts/sandbox_daemon.sh
trusty-mpm scripts/lib/require_full.sh
trusty-mpm scripts/lib/sloc_awk.sh
trusty-mpm scripts/lib/source_class.sh
trusty-mpm scripts/lib/crate_lookup.sh
trusty-mpm scripts/lib/run_or_cargo.sh
trusty-mpm scripts/lib/install_paths.py
trusty-mpm scripts/lib/bin_fresh.sh
trusty-mpm scripts/lib/sandbox_install_paths.sh
trusty-mpm scripts/lib/sandbox_install_paths.py
trusty-mpm scripts/lib/sandbox_exec.sh
trusty-mpm scripts/lib/sandbox_sweep.sh
"
# #12635: the ONE declaration of which paths in ANOTHER crate a crate's tests
# read by path, with no Cargo edge to carry the change (#12624 broke
# trusty-console that way). One `<reader-crate> <path>` per line; a path
# selects <reader-crate> when a changed file equals it or sits under it, and
# it may be a bash glob. A changed path that matches selects the reader,
# direct only. Rule: a new test that reads another crate's file adds one line
# here; select-test-crates_selftest.sh fails until it does.
# Derived lines (no trailing `#`) are exactly the output of the scan between
# the BEGIN/END markers, run from the repo root; the selftest runs it and diffs:
# BEGIN source-readers-scan
# git grep -o -E '"/?(\.\./)+trusty-[a-z0-9-]+/[^"]*"|^[[:space:]]*\.join\("crates/trusty-[a-z0-9-]+/[^"]*"|sibling_source\("trusty-[a-z0-9-]+/[^"]*"|^(const [A-Z_]+: &str = |[[:space:]]+)"trusty-[a-z0-9-]+/(src/|tests/|Cargo\.toml)[^"]*"' \
#   -- 'crates/*.rs' ':!crates/trusty-common/src/launchd_labels/tests.rs' ':!crates/trusty-mpm/src/credential_test_scan_tests.rs' |
#   sed -E 's#^crates/([^/]+)/.*"/?(\.\./)*(crates/)?(trusty-[a-z0-9-]+/[^"]*)"$#\1 crates/\4#' |
#   awk 'index($2, "crates/" $1 "/") != 1' | sort -u
# END source-readers-scan
# The two excluded files walk every crate (a workspace sweep, not a named
# read); their literals are exemption lists. A line ending in `# <why>` is a
# read the scan cannot see, kept by hand.
SOURCE_READERS="
trusty-architect crates/trusty-mpm/src/assets/architect/scripts
trusty-assistants crates/trusty-search/tests/reindex_quantize_env_conflict_8737.rs
trusty-common crates/trusty-analyze/help.yaml
trusty-common crates/trusty-memory/help.yaml
trusty-common crates/trusty-mpm/help.yaml
trusty-common crates/trusty-search/help.yaml
trusty-console crates/trusty-agents-common/src/health.rs
trusty-console crates/trusty-analyze/src/service/rpc.rs
trusty-console crates/trusty-architect/tests/fixtures/serve
trusty-console crates/trusty-architect/tests/fixtures/serve/tree
trusty-console crates/trusty-assistants/Cargo.toml
trusty-console crates/trusty-assistants/src/ask/config.rs
trusty-console crates/trusty-assistants/src/ask/daemon/activity.rs
trusty-console crates/trusty-assistants/src/ask/daemon/mod.rs
trusty-console crates/trusty-assistants/src/ask/daemon/run.rs
trusty-console crates/trusty-assistants/src/ask/daemon/status.rs
trusty-console crates/trusty-assistants/src/ask/owner_turns.rs
trusty-console crates/trusty-assistants/src/ask/reply_drafts.rs
trusty-console crates/trusty-assistants/src/ask/reply_drafts/filter.rs
trusty-console crates/trusty-assistants/src/ask/save_markdown.rs
trusty-console crates/trusty-assistants/src/ask/spoken.rs
trusty-console crates/trusty-assistants/src/ask/threads.rs
trusty-console crates/trusty-assistants/src/ask/turn_log.rs
trusty-console crates/trusty-assistants/src/assistants/home.rs
trusty-console crates/trusty-assistants/src/assistants/instance.rs
trusty-console crates/trusty-assistants/src/cli.rs
trusty-console crates/trusty-assistants/src/handoff/architect.rs
trusty-console crates/trusty-assistants/src/handoff/ledger.rs
trusty-console crates/trusty-assistants/src/handoff/mod.rs
trusty-console crates/trusty-assistants/src/lifecycle/mod.rs
trusty-console crates/trusty-assistants/src/plan/check.rs
trusty-console crates/trusty-assistants/src/plan/cli.rs
trusty-console crates/trusty-assistants/src/plan/mod.rs
trusty-console crates/trusty-assistants/src/plan/rule.rs
trusty-console crates/trusty-assistants/src/plan/tick.rs
trusty-console crates/trusty-events/src
trusty-console crates/trusty-memory/src/transport/uds.rs
trusty-console crates/trusty-search/src/service/socket.rs
trusty-console crates/trusty-secrets/Cargo.toml
trusty-console crates/trusty-secrets/src
trusty-crate-contracts crates/trusty-analyze/tests/support/fake_search.rs
trusty-installer crates/trusty-architect/Cargo.toml
trusty-installer crates/trusty-browser/src/setup.rs
trusty-installer crates/trusty-summarizer/Cargo.toml
trusty-markdown crates/trusty-summarizer/tests/fixtures/stand_in_worker.sh
trusty-mcp crates/trusty-memory/src/transport/uds.rs
trusty-memory crates/trusty-mpm/src/core/claude_env_scrub.rs
trusty-mpm crates/trusty-architect/src/ledger/limits.rs
trusty-mpm crates/trusty-architect/tests/fixtures/a4
trusty-mpm crates/trusty-architect/tests/fixtures/ledger/pm-small
trusty-mpm crates/trusty-code/tests/fixtures/micro_pm_guard_payload.json
trusty-mpm crates/trusty-memory/src/engine/filter.rs
trusty-console crates/trusty-analyze/src # linux_lifecycle/tests.rs joins a bare crate name
trusty-console crates/trusty-memory/src # linux_lifecycle/tests.rs joins a bare crate name
trusty-console crates/trusty-mpm/src # linux_lifecycle/tests.rs joins a bare crate name
trusty-console crates/trusty-search/src # linux_lifecycle/tests.rs joins a bare crate name
trusty-console crates/trusty-assistants/src/handoff/architect_requests.rs # assistants_uds/tests.rs names it in a const inside a function (#14492)
trusty-installer crates/trusty-architect/src/bin # architect_release_12265.rs lists the bins through cargo metadata (#14170)
trusty-installer crates/trusty-browser/src/cli.rs # browser_setup_tests.rs reaches it with with_file_name (#14979)
trusty-mpm docs/reference/guard-policies.md # guard_policy_tests.rs compares it with the rendered table at run time (#14170)
trusty-mpm docs/specs/SPEC-PMINSTR-01-p1-p2-instruction-restructure.md # instruction_safety_core_tests.rs reads its table at run time (#14170)
trusty-architect docs/specs/DOC-82-portfolio-intent-ledger-dashboard.md # dashboard_hardening.rs reads its method row at run time (#14170)
trusty-secrets docs/specs/DOC-74-secrets-integration.md # granted_tests.rs reads it at run time (#14170)
trusty-mpm CLAUDE.md # project_rules_tests.rs reads the root file at run time (#14170)
trusty-assistants crates/trusty-console/ui-assistants/src/lib/scheduleBlock.js # prototype/chat/test_schedule_parity.py imports it
trusty-assistants assistants-app-native/NativeSession # prototype/mobile-gateway/test_session_parity.py imports it (#14170)
trusty-architect content/skills # replay_tool.rs reads the directory (#14240; so for the lines below)
trusty-common content # dev_checkout_detects_this_repository resolves the checkout's content
trusty-review content # tests/support/content.rs and runtime_content_support.rs copy it
trusty-architect python/trusty-architect/scripts # ledger_fresh.rs runs datg.py
trusty-mpm python/trusty-architect # the_bundle_provenance_matches_the_shipped_content hashes its files
trusty-installer workers/summarizer-convert # summarizer_release_tests.rs reads fixtures and rust-toolchain.toml
trusty-code testdata/claude_md_excludes_parity.json # sources_tests.rs include_str!
trusty-mpm testdata/claude_md_excludes_parity.json # claude_md_excludes_tests.rs include_str!
trusty-code .claude/skills # assets/parity_tests.rs loads the project skills
trusty-mpm issue-state.yaml # project_model_tests.rs and issue/board/tests.rs
trusty-mpm .trusty-mpm.toml # project_config_tests.rs and project_accounts_tests.rs
trusty-mpm vendor/hnsw_rs # its feature pass compiles trusty-memory through an optional edge, absent from the default graph
trusty-sld-lint .sld-lint-allowlist.tsv # lints_real_tree_clean_default_mode
"
# The crates ci.yml's detect-ui step asks ci-crate-relevance.sh about. Same
# list as that step's UI_CRATES and ci-affected-test-plan.sh's UI_CRATES.
RELEVANCE_CRATES="trusty-code-gui"
SELF_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# fallback_all_crates — last-resort crate-name scan needing neither cargo nor
# jq, for the case where `cargo metadata` itself is the thing that is broken.
# Reads `[package] name = "..."` out of every `crates/*/Cargo.toml` directly.
# Deliberately shallow (one path segment under `crates/`): it exists only to
# keep FAIL OPEN's promise alive when the mechanical path is unavailable, not
# to duplicate cargo's own workspace-member resolution.
fallback_all_crates() {
  local root f name
  root="$(git rev-parse --show-toplevel 2>/dev/null)" || return 1
  [ -d "${root}/crates" ] || return 1
  for f in "${root}"/crates/*/Cargo.toml; do
    [ -f "$f" ] || continue
    name="$(awk '
      /^\[package\]/ { inpkg = 1; next }
      /^\[/ { inpkg = 0 }
      inpkg && /^name[[:space:]]*=/ {
        line = $0
        sub(/^name[[:space:]]*=[[:space:]]*"/, "", line)
        sub(/".*/, "", line)
        print line
        exit
      }
    ' "$f")"
    [ -n "$name" ] && printf '%s\n' "$name"
  done
}

# emit_output <name>... — sort, dedupe, and print in the selected format.
emit_output() {
  local -a names=("$@")
  local -a sorted=()
  [ ${#names[@]} -eq 0 ] && return 0
  while IFS= read -r line; do
    [ -n "$line" ] && sorted+=("$line")
  done < <(printf '%s\n' "${names[@]}" | sort -u)
  [ ${#sorted[@]} -eq 0 ] && return 0
  if [ "$CARGO_ARGS_MODE" = "1" ]; then
    local -a args=()
    local n
    for n in "${sorted[@]}"; do
      args+=("-p" "$n")
      if [ -n "${CARGO_ARGS_FEATURE_OVERRIDES[$n]:-}" ]; then
        # shellcheck disable=SC2206 # override values are fixed, simple flag lists
        args+=(${CARGO_ARGS_FEATURE_OVERRIDES[$n]})
      fi
    done
    printf '%s\n' "${args[*]}"
  else
    printf '%s\n' "${sorted[@]}"
  fi
}

# fail_open <reason> — warn, print every crate we can still name, exit 0; exit
# 3 when it can name none.
#
# #7777: try cargo metadata first; the shallow scan misses nested members (trusty-agents-ui)
fail_open() {
  local reason="$1"
  if [ "$CLASSIFY_ONLY" = "1" ]; then
    echo "select-test-crates: ERROR: ${reason} — the paths are not classified" >&2
    exit 3
  fi
  echo "select-test-crates: WARNING: ${reason} — printing ALL crates" >&2
  local -a crates=()
  if [ ${#ALL_CRATES[@]} -gt 0 ]; then
    crates=("${ALL_CRATES[@]}")
  else
    local meta=""
    if command -v cargo >/dev/null 2>&1 && command -v jq >/dev/null 2>&1; then
      meta="$(cargo metadata --no-deps --format-version 1 --offline 2>/dev/null)"
      [ -n "$meta" ] || meta="$(cargo metadata --no-deps --format-version 1 2>/dev/null)"
    fi
    if [ -n "$meta" ]; then
      while IFS= read -r line; do
        [ -n "$line" ] && crates+=("$line")
      done < <(printf '%s' "$meta" | jq -r '.packages[].name' 2>/dev/null)
    fi
    if [ ${#crates[@]} -eq 0 ]; then
      echo "select-test-crates: WARNING: cargo metadata unavailable — falling back to a shallow crates/*/Cargo.toml scan, which MISSES any nested workspace member (e.g. trusty-agents-ui) — this list may be incomplete" >&2
      while IFS= read -r line; do
        [ -n "$line" ] && crates+=("$line")
      done < <(fallback_all_crates)
    fi
  fi
  if [ ${#crates[@]} -eq 0 ]; then
    echo "select-test-crates: ERROR: fail-open found no crate to print — no output produced" >&2
    exit 3
  fi
  emit_output "${crates[@]}"
  exit 0
}

UNCLASSIFIED=()
ODD_HINT=""
# hold — rule 6: name the UNCLASSIFIED paths and the next step, and exit.
hold() {
  printf 'select-test-crates: unclassified path: %s\n' "${UNCLASSIFIED[@]}" >&2
  echo "select-test-crates: HOLD: ${#UNCLASSIFIED[@]} unclassified path(s), no crate selected. Run no tests yet: find what reads each path${ODD_HINT}, add a rule to scripts/select-test-crates.sh and a case to scripts/select-test-crates_selftest.sh, then select again." >&2
  exit "$HOLD_EXIT"
}

# hold_without_manifest — #14240: the member glob `crates/*` makes cargo fail
# for the whole workspace while a directory under crates/ has no Cargo.toml,
# such as one that holds only a README. Then no path can be classified, but the
# changed paths in such a directory are known to belong to no crate: name them.
hold_without_manifest() {
  local root path dir
  root="$(git rev-parse --show-toplevel 2>/dev/null)" || return 0
  while IFS= read -r path; do
    case "$path" in crates/*/*) ;; *) continue ;; esac
    dir="${path#crates/}"
    dir="crates/${dir%%/*}"
    [ -d "${root}/${dir}" ] && [ ! -f "${root}/${dir}/Cargo.toml" ] || continue
    UNCLASSIFIED+=("$path")
  done <"${CHANGED_FILE}"
  [ ${#UNCLASSIFIED[@]} -gt 0 ] || return 0
  echo "select-test-crates: cargo cannot read the workspace while a directory under crates/ has no Cargo.toml: add its manifest, delete its files, or exclude it in the root Cargo.toml" >&2
  hold
}

# ---------------------------------------------------------------------------
# 1. Resolve the change set.
# ---------------------------------------------------------------------------
case "$MODE" in
  files)
    [ ${#FILES[@]} -gt 0 ] || fail_open "no --files paths given"
    printf '%s\n' "${FILES[@]}" >"${CHANGED_FILE}"
    ;;
  staged)
    if ! {
      git diff -z --staged --name-only --no-renames 2>/dev/null
      git ls-files -z --others --exclude-standard 2>/dev/null
    } | tr '\0' '\n' >"${CHANGED_FILE}"; then
      fail_open "git could not read the staged/untracked change set"
    fi
    ;;
  tracked)
    if ! git -C "$(git rev-parse --show-toplevel 2>/dev/null)" ls-files -z 2>/dev/null |
      tr '\0' '\n' >"${CHANGED_FILE}"; then
      fail_open "git could not list the tracked paths"
    fi
    ;;
  range)
    [ -n "$RANGE_SPEC" ] || fail_open "no range given"
    case "$RANGE_SPEC" in
      *^!)
        # #7777 review round 3: a merge's `^!` is a combined diff, which drops
        # a change one parent already carried
        merge_parents="$(git rev-list --parents -n 1 "${RANGE_SPEC%^!}" 2>/dev/null | wc -w)"
        [ "${merge_parents:-0}" -le 2 ] ||
          fail_open "'${RANGE_SPEC}' names a merge commit, whose ^! is a combined diff"
        ;;
    esac
    if ! git diff -z --name-only --no-renames "$RANGE_SPEC" 2>/dev/null |
      tr '\0' '\n' >"${CHANGED_FILE}"; then
      fail_open "git diff over range '${RANGE_SPEC}' failed"
    fi
    ;;
esac

# The diff's old side, for rule 4's existence check: a script deleted or
# renamed in the change set is absent on disk but still named by crates.
# `a...b` diffs from merge-base(a, b); `a^!` (single-parent only — a merge
# failed open above) from `a^`; `a..b` and a lone `a` diff from `a`.
# DIFF_HEAD is the new side, for rule 2a; a lone `a` has none (the work tree).
DIFF_BASE=""
DIFF_HEAD=""
case "$MODE" in
  staged) DIFF_BASE="HEAD" ;;
  range)
    case "$RANGE_SPEC" in
      *^!)
        DIFF_BASE="${RANGE_SPEC%^!}^"
        DIFF_HEAD="${RANGE_SPEC%^!}"
        ;;
      *...*)
        r_old="${RANGE_SPEC%%...*}"
        r_new="${RANGE_SPEC#*...}"
        DIFF_BASE="$(git merge-base "${r_old:-HEAD}" "${r_new:-HEAD}" 2>/dev/null)"
        DIFF_HEAD="${r_new:-HEAD}"
        ;;
      *..*)
        r_old="${RANGE_SPEC%%..*}"
        DIFF_BASE="${r_old:-HEAD}"
        r_new="${RANGE_SPEC#*..}"
        DIFF_HEAD="${r_new:-HEAD}"
        ;;
      *) DIFF_BASE="$RANGE_SPEC" ;;
    esac
    ;;
esac
# #7777 review round 2: a base that is not one commit (`a^-`, a failed
# merge-base, an unborn HEAD) would make every base lookup miss silently.
if [ "$MODE" != "files" ] && [ "$MODE" != "tracked" ]; then
  base_of="$RANGE_SPEC"
  [ "$MODE" = "staged" ] && base_of="the staged change set"
  DIFF_BASE="$(git rev-parse -q --verify "${DIFF_BASE}^{commit}" 2>/dev/null)" ||
    fail_open "cannot resolve the diff base of '${base_of}'"
fi

# A file of nothing but blank lines is the same "nothing to act on" case as a
# zero-byte file — strip blanks before judging emptiness.
sed -i.bak '/^[[:space:]]*$/d' "${CHANGED_FILE}" 2>/dev/null || true
rm -f "${CHANGED_FILE}.bak"
[ -s "${CHANGED_FILE}" ] || fail_open "empty change set"

# ---------------------------------------------------------------------------
# 2. Prerequisites.
# ---------------------------------------------------------------------------
command -v jq >/dev/null 2>&1 || fail_open "jq not on PATH"
command -v cargo >/dev/null 2>&1 || fail_open "cargo not on PATH"

if ! cargo metadata --no-deps --format-version 1 --offline >"${MEMBERS_FILE}" 2>/dev/null; then
  if ! cargo metadata --no-deps --format-version 1 >"${MEMBERS_FILE}" 2>/dev/null; then
    hold_without_manifest
    fail_open "cargo metadata --no-deps failed"
  fi
fi
[ -s "${MEMBERS_FILE}" ] || fail_open "cargo metadata --no-deps produced no output"

# ---------------------------------------------------------------------------
# 3. Workspace member dir/name map, from the manifest-only metadata.
# ---------------------------------------------------------------------------
WORKSPACE_ROOT="$(jq -r '.workspace_root // empty' "${MEMBERS_FILE}" 2>/dev/null)"
[ -n "$WORKSPACE_ROOT" ] || fail_open "cargo metadata --no-deps carried no workspace_root"

if ! jq -r --arg root "$WORKSPACE_ROOT" '
    .packages[]
    | (.manifest_path | rtrimstr("/Cargo.toml") | ltrimstr($root + "/")) as $dir
    | "\($dir)\t\(.name)"
  ' "${MEMBERS_FILE}" >"${DIRMAP_FILE}" 2>/dev/null; then
  fail_open "jq could not parse cargo metadata --no-deps output"
fi
[ -s "${DIRMAP_FILE}" ] || fail_open "workspace has no members"

declare -A IS_MEMBER=()
while IFS=$'\t' read -r dir name; do
  [ -n "$dir" ] && [ -n "$name" ] || continue
  NAME_OF_DIR["$dir"]="$name"
  ALL_CRATES+=("$name")
  IS_MEMBER["$name"]=1
done <"${DIRMAP_FILE}"

# ---------------------------------------------------------------------------
# 4. Classify each changed path: an owning crate name, ALL, LOCK (rule 2a),
#    NONE, NATIVE (rule 5a), UNKNOWN or ODD (rule 6), CANARY (rule 3) or
#    SCRIPTREF (rule 4).
# ---------------------------------------------------------------------------

# find_owner <path> — sets OWNER to the crate whose directory is the longest
# prefix of <path>, on a segment boundary; empty when no crate owns it.
find_owner() {
  local dir="$1"
  while :; do
    OWNER="${NAME_OF_DIR["$dir"]:-}"
    [ -z "$OWNER" ] && [ "${dir%/*}" != "$dir" ] || return 0
    dir="${dir%/*}"
  done
}

# note <text> — a rule's reason, on stderr.
note() { echo "select-test-crates: note: $1" >&2; }

# lock_members — rule 2a (#14170). Prints `<member> <old> <new>` for each member
# whose version differs between the two Cargo.lock sides, when nothing else
# does. Otherwise prints one line with the reason and returns non-zero.
# Packages compare in order and field by field, so what the rule does not know
# counts as a change. A registry package with a member's name is no member.
lock_members() {
  local old="" new=""
  case "$MODE" in
    range)
      old="${DIFF_BASE}:Cargo.lock"
      [ -n "$DIFF_HEAD" ] && new="${DIFF_HEAD}:Cargo.lock"
      ;;
    staged)
      old="${DIFF_BASE}:Cargo.lock"
      new=":Cargo.lock"
      ;;
    files)
      if [ -n "$LOCK_RANGE" ]; then
        old="${LOCK_RANGE%%..*}:Cargo.lock"
        new="${LOCK_RANGE#*..}:Cargo.lock"
      fi
      ;;
  esac
  if [ -z "$old" ] || [ -z "$new" ]; then
    echo "no two commits to compare"
    return 1
  fi
  # -I: a module in the checkout must not shadow the standard library.
  python3 -I - "$old" "$new" "${ALL_CRATES[@]}" 2>/dev/null <<'PY'
import json
import re
import subprocess
import sys


def refuse(reason):
    print(" ".join(str(reason).split()))
    sys.exit(1)


def load(blob, members):
    """The lock with each member version replaced by a mark, and those versions."""
    got = subprocess.run(["git", "cat-file", "blob", blob], stdout=subprocess.PIPE)
    if got.returncode != 0:
        refuse("cannot read Cargo.lock at " + (blob.partition(":")[0] or "the index"))
    lock = tomllib.loads(got.stdout.decode("utf-8"))
    own = {}
    for package in lock["package"]:
        if package["name"] in members and "source" not in package:
            if package["name"] in own:
                refuse(f"it lists the member {package['name']} twice")
            own[package["name"]] = package["version"]
            package["version"] = "<member>"
    if set(own) != members:
        refuse("its packages without a source are not the workspace members: "
               + ", ".join(sorted(members - set(own))))
    for package in lock["package"]:
        for n, text in enumerate(package.get("dependencies", [])):
            name, _, version = text.partition(" ")
            if version and own.get(name) == version:
                package["dependencies"][n] = name + " <member>"
    return lock, own


try:
    import tomllib  # Python 3.11

    members = set(sys.argv[3:])
    (old, before), (new, after) = (load(blob, members) for blob in sys.argv[1:3])
    old_list, new_list = ([json.dumps(p, sort_keys=True) for p in lock.pop("package")] for lock in (old, new))
    if json.dumps(old, sort_keys=True) != json.dumps(new, sort_keys=True):
        refuse("a field outside the package list changed, such as the lock format version")
    if old_list != new_list:
        odd = [p for p in new_list if p not in old_list] + [p for p in old_list if p not in new_list]
        refuse("package " + json.loads(odd[0])["name"] + " changed in more than a member version" if odd
               else "the package order changed")
    moved = [(name, before[name], after[name]) for name in sorted(members) if before[name] != after[name]]
    if not moved:
        refuse("it changed, but no member version differs")
    if any(not re.fullmatch(r"[0-9A-Za-z.+-]+", version) for _, *pair in moved for version in pair):
        refuse("a member version is malformed")
    for row in moved:
        print(*row)
except Exception as err:
    refuse(f"{type(err).__name__}: {err}")
PY
}

# classify_path <path> — sets CLASS (see above).
classify_path() {
  local path="$1"
  # #14170: an absolute path, or an empty, `.` or `..` segment, defeats the
  # prefix rules below: the path can name a file outside its apparent directory.
  case "/${path}/" in
    *//* | */./* | */../*)
      CLASS="ODD"
      return
      ;;
  esac
  find_owner "$path"
  CLASS="$OWNER"
  [ -z "$CLASS" ] || return 0
  case "$path" in
    Cargo.lock) CLASS="LOCK" ;;
    Cargo.toml | rust-toolchain | rust-toolchain.toml | clippy.toml | rustfmt.toml | deny.toml | .cargo/*)
      CLASS="ALL"
      ;;
    .github/workflows/ci.yml | scripts/select-test-crates.sh | scripts/select-test-crates_selftest.sh | scripts/ci-affected-test-plan.sh | scripts/ci-affected-test-plan-selftest.sh | \
      scripts/ci-create-local-main.sh | scripts/ci-free-disk-space.sh | scripts/ci-apt-install.sh)
      CLASS="CANARY"
      ;;
    scripts/* | .github/*) CLASS="SCRIPTREF" ;;
    docs/* | website/*)
      CLASS="NONE"
      ;;
    assistants-app-native/*) CLASS="NATIVE" ;;
    # Rule 5b (#14240). A new top-level path gets its own line, or a place on
    # one of these, after a `git grep` for what reads it.
    #
    # Every crate. nextest.toml: every CI test leg runs under it. mise.toml pins
    # the Rust version of a host. The last two are not decided: a test can meet
    # .gitignore through git, and the memory pin through its working directory.
    .config/nextest.toml | mise.toml | .gitignore | .trusty-tools/trusty-memory.yaml)
      CLASS="WIDE"
      ;;
    # Instruction content, read at run time through trusty-agents-common, so its
    # dependents count too.
    content/*) CLASS="trusty-agents-common" ;;
    # Compiled into trusty-memory ([patch.crates-io] in the root Cargo.toml),
    # and so into trusty-mpm's feature pass (SOURCE_READERS).
    vendor/hnsw_rs/*) CLASS="trusty-memory" ;;
    # Only the readers that SOURCE_READERS declares.
    .claude/skills/* | .sld-lint-allowlist.tsv | .trusty-mpm.toml | issue-state.yaml | \
      python/trusty-architect/* | testdata/claude_md_excludes_parity.json | workers/summarizer-convert/*)
      CLASS="NONE"
      ;;
    # No crate reads these: other programs, their tests and containers, the
    # configuration of repository scripts and git hooks, and legal text. The
    # launchd and added-line rules still apply to them.
    # #14830: testdata/rust-review/* are review fixtures for a recorded live run.
    # See #14961: .gitleaks.toml is read by gitleaks only (scripts/lib/gate_plan.py).
    # See #14840: assets/brand/* and assets/README.md are artwork.
    LICENSE | LICENSE-* | Makefile | install.sh | cliff.toml | .pre-commit-config.yaml | .secrets.baseline | \
      .dev-dep-edge-allowlist.tsv | .doc-number-allowlist.tsv | .generation-artifact-allowlist.tsv | \
      .line-cap-allowlist.tsv | .test-pointer-allowlist.tsv | .claude-mpm/* | assistants-app/* | \
      deploy/systemd/* | docker/* | python/trusty-browser/* | testdata/drift/* | \
      testdata/rust-review/* | tests/* | \
      .gitleaks.toml | assets/README.md | assets/brand/* | \
      vmtest-harness/* | workers/okf-extract/*)
      CLASS="NONE"
      ;;
    */*) CLASS="UNKNOWN" ;; # has a directory component, not a root-level file
    *.md) CLASS="NONE" ;;
    *) CLASS="UNKNOWN" ;;
  esac
}

# crates_referencing <path> — rule 4. Prints the owning crate of every `*.rs`
# file (tracked or untracked, not ignored) with a non-comment line naming
# <path> literally. A <path> absent on disk, and absent at DIFF_BASE, references
# nothing. Returns 2 when git grep itself fails, so the caller can fail open.
crates_referencing() {
  local path="$1" re hits rc line file content
  if [ ! -f "${WORKSPACE_ROOT}/${path}" ]; then
    # #7777: a deleted or renamed script still counts if the diff's base had it
    [ -n "$DIFF_BASE" ] &&
      git -C "$WORKSPACE_ROOT" cat-file -e "${DIFF_BASE}:${path}" 2>/dev/null ||
      return 0
  fi
  re="$(printf '%s' "$path" | sed 's/[][\.*^$+?(){}|]/\\&/g')"
  # Path boundaries: a non-name byte before (`/` included, so `./`, `../`,
  # `{root}/` and `/abs/` prefixes match), no longer name after —
  # "scripts/go.sh" must not match "myscripts/go.sh" or "scripts/go.sh.bak".
  hits="$(git -C "$WORKSPACE_ROOT" grep --untracked -n -I -E \
    -e "(^|[^A-Za-z0-9_.-])${re}([^A-Za-z0-9_.-]|\.[^A-Za-z0-9]|\.?\$)" \
    -- '*.rs' </dev/null 2>/dev/null)"
  rc=$?
  [ "$rc" -le 1 ] || return 2
  while IFS= read -r line; do
    [ -n "$line" ] || continue
    file="${line%%:*}"
    content="${line#*:}"
    content="${content#*:}"
    content="${content#"${content%%[![:space:]]*}"}"
    case "$content" in
      //* | /\** | \*/* | '* '* | '*') continue ;;
    esac
    find_owner "$file"
    [ -n "$OWNER" ] && printf '%s\n' "$OWNER"
  done <<<"$hits"
  return 0
}

# codesign_script <path> — true when <path> is one of the files trusty-common's
# `codesign_scripts` test helper scans: a `*.sh` directly in `scripts/` whose
# content contains "codesign", on disk or at DIFF_BASE. Keep in step with
# crates/trusty-common/src/launchd_labels/tests.rs `codesign_scripts`.
codesign_script() {
  local path="$1" name="${1#scripts/}" base_body
  [ "$name" != "$path" ] || return 1
  case "$name" in
    */* | .sh) return 1 ;; # a subdirectory, or a dotfile with no extension
    *.sh) : ;;
    *) return 1 ;;
  esac
  [ -f "${WORKSPACE_ROOT}/${path}" ] &&
    grep -qF codesign "${WORKSPACE_ROOT}/${path}" 2>/dev/null && return 0
  [ -n "$DIFF_BASE" ] || return 1
  # Captured, not piped into `grep -q`: an early grep exit SIGPIPEs cat-file
  # and pipefail would turn a match into a miss.
  base_body="$(git -C "$WORKSPACE_ROOT" cat-file blob "${DIFF_BASE}:${path}" 2>/dev/null)" || return 1
  [[ "$base_body" == *codesign* ]]
}

# launchd_scan_file <path> — #12648: true when <path> is a build/deploy file
# trusty-common's launchd label scan reads AND its on-disk content names a
# label prefix. Keep in step with LAUNCHD_SCAN_* above.
launchd_scan_file() {
  local path="$1" base="${1##*/}" dir seg name prefix hit=0
  local -a segs=() names=()
  # read -a, not an unquoted expansion: `*.sh` must not glob against the cwd.
  read -r -a names <<<"$LAUNCHD_SCAN_NAMES"
  for name in "${names[@]}"; do
    # shellcheck disable=SC2053  # unquoted on purpose: a name may be a glob
    [[ "$base" == $name ]] && hit=1 && break
  done
  [ "$hit" = "1" ] || return 1
  dir="${path%/*}"
  if [ "$dir" != "$path" ]; then
    IFS=/ read -r -a segs <<<"$dir"
    for seg in "${segs[@]}"; do
      [[ " ${LAUNCHD_SCAN_SKIP_DIRS} " == *" ${seg} "* ]] && return 1
    done
  fi
  [ -f "${WORKSPACE_ROOT}/${path}" ] || return 1
  for prefix in $LAUNCHD_SCAN_PREFIXES; do
    grep -qF "$prefix" "${WORKSPACE_ROOT}/${path}" 2>/dev/null && return 0
  done
  return 1
}

# declared_readers <path> — rule 4b (#12023): prints each crate SCRIPT_READERS
# declares as reading <path>. Matches by name, so a deleted or renamed script
# still selects its reader.
declared_readers() {
  local path="$1" crate declared
  while read -r crate declared; do
    [ -n "$crate" ] && [ "$declared" = "$path" ] && printf '%s\n' "$crate"
  done <<<"$SCRIPT_READERS"
  return 0
}

# source_readers <path> — rule 1b (#12635): prints each crate SOURCE_READERS
# declares as reading <path>: the declared path itself, or a file under it.
# Matches by name, so a deleted or renamed file still selects its reader.
source_readers() {
  local path="$1" crate declared
  while read -r crate declared _; do
    [ -n "$crate" ] || continue
    # shellcheck disable=SC2053  # unquoted on purpose: a declared path may be a glob
    if [[ "$path" == $declared || "$path" == $declared/* ]]; then
      printf '%s\n' "$crate"
    fi
  done <<<"$SOURCE_READERS"
  return 0
}

# relevant_ui_crates — rule 3's union: each RELEVANCE_CRATES member that
# ci-crate-relevance.sh answers `true` for over this change set. That script
# fails closed (`true`); a missing copy of it counts the same way.
relevant_ui_crates() {
  local relevance="${SELF_DIR}/ci-crate-relevance.sh" c verdict
  for c in $RELEVANCE_CRATES; do
    [ -n "${IS_MEMBER[$c]:-}" ] || continue
    verdict="true"
    if [ -f "$relevance" ]; then
      verdict="$(cd "$WORKSPACE_ROOT" && GITHUB_OUTPUT="" bash "$relevance" "$c" <"${CHANGED_FILE}" 2>/dev/null)"
    else
      echo "select-test-crates: WARNING: ${relevance} missing — counting ${c} relevant" >&2
    fi
    [ "$verdict" = "false" ] || printf '%s\n' "$c"
  done
}

# added_line_hits — #12648 part 2: reads the change set's ADDED lines and
# prints `R1 <path>` / `R4 <path>` for each `.rs` file an added-lines rule
# fires on. `--files` has no diff, so it prints nothing there. Prints nothing
# on a clean miss; a git failure returns 1 (the caller fails open).
added_line_hits() {
  local diff_text
  case "$MODE" in
    range) diff_text="$(git -c core.quotePath=false diff -U0 --no-renames "$RANGE_SPEC" -- '*.rs' 2>/dev/null)" || return 1 ;;
    staged)
      diff_text="$(git -c core.quotePath=false diff -U0 --staged --no-renames -- '*.rs' 2>/dev/null)" || return 1
      # An untracked file is all added lines.
      local f
      while IFS= read -r f; do
        [ -f "$f" ] || continue
        diff_text+=$'\n'"diff --git a/${f} b/${f}"$'\n'"+++ b/${f}"$'\n@@ -0,0 +1 @@\n'"$(sed 's/^/+/' "$f")"
      done < <(git ls-files --others --exclude-standard -- '*.rs' 2>/dev/null)
      ;;
    *) return 0 ;;
  esac
  [ -n "$diff_text" ] || return 0
  printf '%s\n' "$diff_text" | awk -v prefixes="$LAUNCHD_SCAN_PREFIXES" \
    -v skip=" ${LAUNCHD_SCAN_SKIP_DIRS} " -v muts="$CRED_MUTATIONS" '
    function label_scanned(p,   n, a, i, base) {
      n = split(p, a, "/"); base = a[n]
      if (base == "tests.rs" || base ~ /_tests?\.rs$/) return 0
      for (i = 1; i < n; i++) if (index(skip, " " a[i] " ")) return 0
      return 1
    }
    BEGIN {
      np = split(prefixes, pre, " ")
      split(muts, m, " ")
      mre = ""
      for (i in m) mre = mre (mre == "" ? "" : "|") m[i]
      mre = "(^|[^[:alnum:]_])(" mre ")([^[:alnum:]_]|$)"
      kre = "(TOKEN|SECRET|PASSWORD|API_KEY|_KEY)"
    }
    /^diff --git / { hdr = 1; file = ""; next }
    hdr && /^\+\+\+ / { file = ($0 == "+++ /dev/null") ? "" : substr($0, 7); next }
    /^@@/ { hdr = 0; next }
    hdr || file == "" || substr($0, 1, 1) != "+" { next }
    {
      line = substr($0, 2)
      if (!(("R1" SUBSEP file) in seen) && line !~ /^[ \t]*\/\// && label_scanned(file))
        for (i = 1; i <= np; i++) if (index(line, pre[i])) { seen["R1" SUBSEP file] = 1; print "R1 " file; break }
      if (line ~ mre) mut[file] = 1
      if (line ~ kre) mark[file] = 1
    }
    END { for (f in mut) if (f in mark) print "R4 " f }'
}

# #14240: classify every path before any rule acts, so no other path's answer,
# and no later fail-open, hides an unclassified one.
CHANGED=()
CLASSES=()
while IFS= read -r path; do
  [ -n "$path" ] || continue
  classify_path "$path"
  CHANGED+=("$path")
  CLASSES+=("$CLASS")
  case "$CLASS" in
    ODD) ODD_HINT=" (an absolute path, or one with an empty, . or .. segment, must be given in git's own form)" ;;
    UNKNOWN) : ;;
    *) continue ;;
  esac
  UNCLASSIFIED+=("$path")
done <"${CHANGED_FILE}"
[ ${#UNCLASSIFIED[@]} -eq 0 ] || hold
if [ "$CLASSIFY_ONLY" = "1" ]; then
  [ "$MODE" != "tracked" ] || note "all ${#CHANGED[@]} tracked paths have a rule"
  exit 0
fi

ADDED_HITS=""
ADDED_HITS="$(added_line_hits)" || fail_open "git could not read the added lines of the change set"

declare -A DIRECT_SET=()
# Rules 3 and 4 select crates directly, never through the reverse closure.
declare -A EXTRA_SET=()
ANY_ALL=0
# wide <path> <reason> — <path> selects every crate; say so, thrice per reason.
declare -A WIDE_COUNT=()
wide() {
  ANY_ALL=1
  WIDE_COUNT["$2"]=$((${WIDE_COUNT["$2"]:-0} + 1))
  [ "${WIDE_COUNT["$2"]}" -gt 3 ] || note "$1: $2 -> ALL crates"
}
CANARY_HIT=0
CODESIGN_HIT=0
LAUNCHD_HIT=0
CRED_HIT=0
case "$ADDED_HITS" in *R1\ *) LAUNCHD_HIT=1 ;; esac
case "$ADDED_HITS" in *R4\ *) CRED_HIT=1 ;; esac
for n in "${!CHANGED[@]}"; do
  path="${CHANGED[$n]}"
  cls="${CLASSES[$n]}"
  # #12648: trusty-common's launchd label scan reads build files of any class.
  launchd_scan_file "$path" && LAUNCHD_HIT=1
  while IFS= read -r c; do
    [ -n "$c" ] || continue
    [ -n "${IS_MEMBER[$c]:-}" ] || fail_open "source-reader crate '${c}' is not a workspace member"
    EXTRA_SET["$c"]=1
  done < <(source_readers "$path")
  case "$cls" in
    ALL) wide "$path" "every cargo command reads it" ;;
    WIDE) wide "$path" "it can change the tests of any crate" ;;
    LOCK)
      if lock_out="$(lock_members)" && [ -n "$lock_out" ]; then
        while read -r c old_v new_v; do
          DIRECT_SET["$c"]=1
          note "Cargo.lock: member versions only: ${c} ${old_v} -> ${new_v}; selects it and its dependents, not ALL"
        done <<<"$lock_out"
      else
        wide "$path" "${lock_out:-python3 could not compare it (needs 3.11)}"
      fi
      ;;
    NONE) : ;;
    NATIVE)
      readers="$(source_readers "$path" | sort -u | paste -s -d ' ' -)"
      note "${path} selects ${readers:-no crate}: only declared readers read the native app"
      ;;
    CANARY) CANARY_HIT=1 ;;
    SCRIPTREF)
      codesign_script "$path" && CODESIGN_HIT=1
      while IFS= read -r c; do
        [ -n "$c" ] || continue
        [ -n "${IS_MEMBER[$c]:-}" ] || fail_open "script-reader crate '${c}' is not a workspace member"
        EXTRA_SET["$c"]=1
      done < <(declared_readers "$path")
      if ! refs="$(crates_referencing "$path")"; then
        echo "select-test-crates: WARNING: git grep failed scanning crates for '${path}' — printing ALL crates" >&2
        ANY_ALL=1
        continue
      fi
      while IFS= read -r c; do
        [ -n "$c" ] && EXTRA_SET["$c"]=1
      done <<<"$refs"
      ;;
    *)
      # Rule 5b names a crate by name; an owner is always a member.
      [ -n "${IS_MEMBER[$cls]:-}" ] || fail_open "crate '${cls}', which reads '${path}', is not a workspace member"
      DIRECT_SET["$cls"]=1
      ;;
  esac
done

# ---------------------------------------------------------------------------
# 5. Workspace-wide input touched: skip the closure, every crate is affected.
# ---------------------------------------------------------------------------
for reason in "${!WIDE_COUNT[@]}"; do
  [ "${WIDE_COUNT["$reason"]}" -le 3 ] || note "and $((WIDE_COUNT["$reason"] - 3)) more: ${reason} -> ALL crates"
done
if [ "$ANY_ALL" = "1" ]; then
  emit_output "${ALL_CRATES[@]}"
  exit 0
fi

if [ "$CANARY_HIT" = "1" ]; then
  for c in $CANARY_CRATES; do
    # #7777: a missing canary means the canary set no longer tests anything
    [ -n "${IS_MEMBER[$c]:-}" ] || fail_open "canary crate '${c}' is not a workspace member"
    EXTRA_SET["$c"]=1
  done
  while IFS= read -r c; do
    [ -n "$c" ] && EXTRA_SET["$c"]=1
  done < <(relevant_ui_crates)
fi

if [ "$CODESIGN_HIT" = "1" ]; then
  [ -n "${IS_MEMBER[$CODESIGN_CRATE]:-}" ] ||
    fail_open "codesign crate '${CODESIGN_CRATE}' is not a workspace member"
  EXTRA_SET["$CODESIGN_CRATE"]=1
fi

if [ "$LAUNCHD_HIT" = "1" ]; then
  [ -n "${IS_MEMBER[$LAUNCHD_SCAN_CRATE]:-}" ] ||
    fail_open "launchd scan crate '${LAUNCHD_SCAN_CRATE}' is not a workspace member"
  EXTRA_SET["$LAUNCHD_SCAN_CRATE"]=1
fi

if [ "$CRED_HIT" = "1" ]; then
  [ -n "${IS_MEMBER[$CRED_SCAN_CRATE]:-}" ] ||
    fail_open "credential scan crate '${CRED_SCAN_CRATE}' is not a workspace member"
  EXTRA_SET["$CRED_SCAN_CRATE"]=1
fi

# Nothing owns a crate (docs, website, root md, an unreferenced script): print
# the direct picks, if any, and stop — there is no closure to walk.
if [ ${#DIRECT_SET[@]} -eq 0 ]; then
  [ ${#EXTRA_SET[@]} -eq 0 ] || emit_output "${!EXTRA_SET[@]}"
  exit 0
fi

# ---------------------------------------------------------------------------
# 6. Reverse-dependency closure, from the full resolve graph.
# ---------------------------------------------------------------------------
if ! cargo metadata --format-version 1 --offline >"${RESOLVE_FILE}" 2>/dev/null; then
  if ! cargo metadata --format-version 1 >"${RESOLVE_FILE}" 2>/dev/null; then
    fail_open "cargo metadata (resolve graph) failed"
  fi
fi
[ -s "${RESOLVE_FILE}" ] || fail_open "cargo metadata (resolve graph) produced no output"

# Reverse edges only, workspace members only, every dependency kind (normal,
# dev, build) included — a dev-dependency change can break a dependent's
# tests. Output: "<dependency-name>\t<dependent-name>" per edge.
if ! jq -r '
    (.workspace_members | map({(.): true}) | add // {}) as $wsids
    | (reduce (.packages[] | select($wsids[.id])) as $p ({}; . + {($p.id): $p.name})) as $id2name
    | (.resolve.nodes[] | select($wsids[.id])) as $node
    | ($node.deps // [])[] | select($wsids[.pkg])
    | "\($id2name[.pkg])\t\($id2name[$node.id])"
  ' "${RESOLVE_FILE}" >"${EDGES_FILE}" 2>/dev/null; then
  fail_open "jq could not parse cargo metadata (resolve graph) output"
fi

declare -A REV_ADJ=()
while IFS=$'\t' read -r dep dependent; do
  [ -n "$dep" ] && [ -n "$dependent" ] || continue
  REV_ADJ["$dep"]="${REV_ADJ[$dep]:-}${REV_ADJ[$dep]:+ }${dependent}"
done <"${EDGES_FILE}"

declare -A CLOSURE=()
QUEUE=()
for n in "${!DIRECT_SET[@]}"; do
  CLOSURE["$n"]=1
  QUEUE+=("$n")
done
while [ ${#QUEUE[@]} -gt 0 ]; do
  cur="${QUEUE[0]}"
  QUEUE=("${QUEUE[@]:1}")
  for nxt in ${REV_ADJ[$cur]:-}; do
    if [ -z "${CLOSURE[$nxt]:-}" ]; then
      CLOSURE["$nxt"]=1
      QUEUE+=("$nxt")
    fi
  done
done

emit_output "${!CLOSURE[@]}" "${!EXTRA_SET[@]}"
