#!/usr/bin/env bash
#
# check_test_pointers.sh — lint `Test:` doc-comment pointers against real
# test names (issue #2458).
#
# Why: the Why/What/Test doc pattern (CLAUDE.md) requires every public item
#   to carry a `/// Test:` (or `//! Test:` at module level) pointer naming the
#   test(s) that exercise it. Those pointers rot silently — a test gets
#   renamed or deleted and the doc comment is never updated, because nothing
#   mechanically checks the cross-reference. Three dangling pointers were
#   caught by human reviewers in a single 48h window (PR #2499: cli.rs cited
#   a `cli_url_unset_is_none` test that was never named that; PR #2513: two
#   pointers in poll/mod.rs cited a test name variant that didn't match the
#   real one). This script turns that into a mechanical CI gate, mirroring
#   scripts/check_line_cap.sh's ratcheted-allowlist shape.
#
# What: scans every tracked AND untracked-but-not-ignored `.rs` file
#   (`git ls-files --cached --others --exclude-standard -- '*.rs'`, minus
#   EXCLUDE_PREFIXES below) for `Test:` doc-comment annotations (a `///`/`//!`
#   line whose stripped content starts with the literal `Test:`, plus any
#   immediately-following `///`/`//!` continuation lines up to the next blank
#   comment line, a new `Why:`/`What:` tag, or the end of the doc block).
#   Within that text, ONLY the LEADING run of backtick-quoted spans
#   (`` `name` ``, separated by whitespace/`,`/`;`/`&`/"and"/"plus", or a
#   `(parenthetical)` remark immediately attached to a citation, e.g. "`name`
#   (macOS-only);") is scanned — extraction stops dead at the first token
#   that is none of those (see SCAN_AWK's doc comment for why: real
#   annotations routinely continue past the test-name list into prose that
#   ALSO backtick-quotes unrelated symbols). A span written in Rust's
#   path-GROUPING form, `` `prefix::{a, b, c}` ``, is first expanded into
#   `prefix::a`, `prefix::b`, `prefix::c` and each part is classified below on
#   its own (issue #6678). Each surviving span is then classified:
#     - module-path-qualified names (`foo::bar::baz_test`) are matched on
#       their FINAL segment (`baz_test`);
#     - a citation whose final segment is a lowercase snake_case identifier
#       (`^[a-z][a-z0-9_]*$`) containing at least one `_` is an EXACT
#       candidate;
#     - a citation whose final segment is otherwise the same shape but
#       contains one or more `*` glob wildcards (`disclaimed_stderr_*`) is a
#       GLOB candidate — resolved by pattern match against the crate's name
#       cache (see RESOLVE_AWK) rather than dropped. A glob
#       that matches nothing is exactly as dangling as an exact citation
#       that matches nothing, and is reported the same way.
#     - anything else (bare module/type references (`` `tests` ``,
#       `` `ActivityInfo` `` — no underscore, or CamelCase)) is not a
#       candidate at all and is silently skipped, same as before — this is
#       the deliberate leniency for field/type mentions inside the citation
#       list, not the bug this script was rewritten to close. #6678 measured
#       that class at 1,780 spans workspace-wide, and it is overwhelmingly
#       shell command lines (`` `cargo test -p trusty-common` ``), file paths
#       (`` `tests/cli_e2e.rs` ``) and expression examples
#       (`` `ToolResult::err("x").is_error()` ``) — text that never claimed
#       to be a test name. That is why the fail-closed bias above is drawn at
#       path-GROUPING syntax rather than at "unparseable" in general.
#   An UNTERMINATED backtick or parenthetical inside the leading run (a
#   stray `` ` `` or `(` with no matching close) is not "prose" — it is
#   malformed annotation syntax the parser cannot interpret, and is reported
#   as a hard parse-error violation (never allowlist-suppressible) rather
#   than silently truncating the scan. So is a brace citation this parser
#   cannot decompose (#6678): `{`/`}` is path-grouping syntax, so a span
#   carrying it is a citation LIST, and the leniency below never reaches it.
#   The parser reads exactly `prefix::{member[, member]*}` with no nesting,
#   each member a Rust identifier or a glob over one; anything else — a
#   nested set, a set with no `::` prefix, a member that wrapped
#   mid-identifier across two doc lines — is a parse error naming the
#   offending citation.
#   Each surviving EXACT/GLOB candidate is checked with `git grep` (cached
#   per crate — see build_crate_caches) for a `fn <name>(` (or
#   `fn <name><...>(` for a generic fn) OR a `mod <name>;` / `mod <name> {`
#   definition anywhere under the citing file's own crate (the nearest
#   ancestor directory containing a Cargo.toml; falls back to the whole tree
#   if none is found) — citing a whole test MODULE (e.g.
#   `` `ctrl::tests::pm_task_tests` ``) is an established convention in this
#   codebase, just as valid as citing a single `fn`. No match = a dangling
#   pointer, reported as `file:line: cites <name> (crate <dir>)`. The name
#   cache reads the same tracked-plus-untracked file set as the citing corpus
#   (`git grep --untracked`, #7804), so a new test module needs no `git add`.
#
#   PROSE POINTERS (#7710): an annotation whose leading run holds no backtick
#   span at all ("Test: covered by `foo_test` below.") has every identifier-path
#   backtick span in its prose classified the same way, and each candidate is
#   resolved against EVERY identifier on a non-comment line of the crate — not
#   only fn/mod names, because prose also names fields and helpers. A prose
#   citation naming nothing that exists anywhere in the crate's code is
#   reported as a dangling prose pointer.
#
#   SHELL POINTERS (#7439): every tracked-or-untracked `.sh` file is scanned the
#   same way, for a `#` comment line whose stripped content starts with `Test:`.
#   A shell annotation cites a FILE (a self-test script, a fixture, a workflow),
#   never a `fn` name, so those citations are resolved as PATHS — see
#   SHELL_SCAN_AWK for the exact token rules. A citation naming a file that
#   exists nowhere in the repo is reported as a dangling shell pointer.
#
# PRECISION LIMITS (documented per issue #2458, "pragmatic grep is
#   acceptable"; blind spots closed by issue #3581):
#   - citations must be backtick-quoted (this codebase's universal doc
#     convention for code identifiers); a bare-word citation with no
#     backticks is never linted.
#   - only the LEADING run is linted: a citation list, each entry optionally
#     followed by its own `(parenthetical)` aside, joined by `,`/`;`/`&`/
#     "and"/"plus". A second real test name mentioned after ordinary prose
#     (rather than as part of that joined list) is a false NEGATIVE —
#     missed, not flagged. This trades missed rot for not blocking merges on
#     misparsed prose, the same leans-lenient tradeoff check_line_cap.sh's
#     SLOC counter documents. Genuinely malformed syntax (unterminated
#     backtick/paren) is NOT treated as "prose" — see above, it hard-fails.
#   - glob citations (`foo_*`) are resolved against the crate's name cache
#     (does at least one `fn`/`mod` match the pattern?), not silently
#     dropped — issue #3581's primary finding was that dropping them let two
#     dangling glob-shaped pointers pass as "0 dangling pointers".
#   - the existence check is `fn <name>(` anywhere in the crate — it does
#     NOT verify the function is under `#[test]` / `#[cfg(test)]`. A
#     dangling pointer that happens to collide with a same-named production
#     function will be missed (false negative).
#   - "same crate" is filesystem-nearest-Cargo.toml, not `cargo metadata`
#     dependency resolution — a citation naming a test in a *different*
#     crate than the one containing the doc comment will be flagged even if
#     the test genuinely exists elsewhere. This is intentional: Test:
#     pointers are meant to name in-crate tests; cross-crate citations
#     should name the crate in prose (outside the leading backtick run, so
#     it is never scanned) rather than as a bare backtick span.
#   - the `::`-qualified path PREFIX of a citation (e.g. the
#     `piped_native_tests` in `super::super::piped_native_tests::foo`) is
#     NEVER verified — only the final segment is checked against the
#     crate's name set. A test that keeps its bare name but moves to a
#     different (or renamed) module is invisible no matter how wrong the
#     stated path is; this is exactly how PR #3562's `piped_native_tests`
#     citation (the real module is `native_tests`) passed clean. issue
#     #3581 tried adding a `mod <prefix>`-exists check for this (candidate
#     path segments were extracted and independently verified) and reverted
#     it after CI found 145 false positives: this codebase has a
#     widespread, DELIBERATE convention of citing
#     `` `some_domain_tests::specific_fn` `` where `some_domain_tests` is a
#     human-readable LABEL for "the tests covering this file" — e.g.
#     `crates/trusty-common/src/inference/credentials/dotenv.rs:44` reads
#     "Test: `dotenv_tests` (sibling file)." while the actual declaration
#     is a plain `mod tests;` — NOT a literal module path, plus at least
#     one citation of an external-crate path
#     (`` `serde_json::from_str` `` in
#     `crates/trusty-git-analytics/src/classify/tiers/llm_tests.rs:282`)
#     that was never a local-module claim at all. The identical `foo_tests`
#     shape is a genuine module-path assertion in the rare case (PR #3562)
#     and a descriptive label in the dominant one (this codebase), with no
#     cheap lexical signal telling them apart — see issue #3595 for the
#     full writeup and why this is likely out of reach for a pragmatic-grep
#     gate rather than a bug to patch.
#
# ALLOWLIST (ratchet, can only shrink — mirrors .line-cap-allowlist.tsv):
#   `.test-pointer-allowlist.tsv`, one `<path><TAB><name>` row per
#   grandfathered dangling pointer — keyed on (path, cited-name), NOT line
#   number. Line numbers drift on every unrelated edit above a grandfathered
#   row, which would otherwise turn "someone touched an unrelated function
#   above this doc comment" into a spurious gate failure (this happened
#   twice in the PR that introduced this gate). A name cited more than once
#   in the same file collapses to a single row. A listed (path, name) that
#   is STILL dangling anywhere in that file is suppressed (OK); a listed
#   (path, name) with NO matching dangling citation left in that file
#   (fixed, renamed, or the doc comment corrected/removed) is a FAIL —
#   remove its entry (`--update` does this automatically). Ordinary
#   `--update` never ADDS a row; `--seed` is the one-time bootstrap that
#   grandfathers every currently-dangling pointer in one shot (refuses to
#   run if the allowlist already has rows, to avoid clobbering hand-curated
#   entries) — used once, in the PR that introduced this gate, to
#   grandfather the large body of pre-existing drift a first-ever run
#   surfaces across a codebase this size. Prefer fixing the doc comment over
#   adding a new row by hand.
#
# Usage:
#   check_test_pointers.sh              # check mode (default); exit 0 = clean
#   check_test_pointers.sh --update      # prune allowlist entries that are no
#                                         # longer dangling (ratchet down only)
#   check_test_pointers.sh --seed        # bootstrap: grandfather every
#                                         # currently-dangling pointer (refuses
#                                         # if the allowlist already has rows)
#   check_test_pointers.sh --self-test   # run the fixture-based self-test
#                                         # suite (see run_self_test below)
#
# Portability: bash 3.2 (macOS) and bash 5 (Linux CI); POSIX tools + git only.

# #7812: `zsh <this script>` has no BASH_SOURCE and 1-based arrays, so re-run
# under bash before any bash-only line. Plain POSIX, so zsh and sh parse it.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi

set -euo pipefail

SCRIPT_PATH="${BASH_SOURCE[0]}"
SCRIPT_DIR="$(cd "$(dirname "$SCRIPT_PATH")" && pwd)"

# ---------------------------------------------------------------------------
# SCAN_AWK — doc-comment "Test:" extraction AND citation parsing, in ONE awk
# process for the whole corpus (#4687).
#
# Why: extraction ran as one awk per FILE and citation parsing as one awk per
#   ANNOTATION, with the shell looping between them. At ~3,650 `.rs` files and
#   ~27,800 citations that is ~29,000 forks before a single citation is
#   resolved, and the job was cancelled at its CI timeout on two innocent PRs
#   (#4687). Both stages read the same annotation text and emit the same rows
#   whether they run in one process or thirty thousand, so they run in one.
#
# What: reads the `<path><TAB><crate-root>` map named by MAP — one row per file
#   to scan, in the caller's enumeration order, with unreadable and
#   EXCLUDE_PREFIXES paths already dropped — then for every file in it:
#     - collects each `Test:` annotation — a `///`/`//!` line whose stripped
#       content starts with the literal `Test:`, plus any immediately-following
#       `///`/`//!` continuation lines up to the next blank comment line, a new
#       `Why:`/`What:` tag, or the end of the doc block;
#     - parses its citations (see the leading-run rules below) and writes one
#       `<path><TAB><line><TAB><KIND><TAB><name>` row per DISTINCT citation to
#       CHECKED, KIND being NAME (exact lowercase snake_case final segment) or
#       GLOB (the same shape carrying `*` wildcards, resolved by pattern match
#       in RESOLVE_AWK rather than dropped — issue #3581);
#     - writes `<path><TAB><line><TAB><message>` to ERRF for an annotation it
#       cannot interpret at all (unterminated backtick or parenthetical). The
#       caller must treat that as a hard failure, not a skip — it is the
#       failure mode issue #3581 exists to close.
#   Finally it writes every crate root owning at least one citation to CRATESF,
#   so the caller builds a name cache for exactly those crates and no others.
#
# Citation extraction only walks the LEADING run of the list immediately after
# "Test:": backtick-quoted spans, each optionally followed by its own
# `(parenthetical)` aside (e.g. "`name` (macOS-only);"), joined by
# whitespace/`,`/`;`/`&`/"and"/"plus" — and stops at the first token that
# isn't one of those. Real-world annotations routinely continue past the
# test-name list into prose that ALSO backtick-quotes unrelated symbols —
# field names, module names, or the item's own name — e.g. "Test: Used as
# the `pkg_mgr` field of `PlatformInfo` in `tests::hint_*`." (no real test
# cited at all) or "Test: `commit_shas_gated_on_merged_at` exercises
# `merged_at` / `merge_commit_sha`." (only the first span is a test name; the
# rest are fields being exercised). Scanning every backtick in the whole
# blob made those false positives; the leading-run restriction accepts a
# false NEGATIVE instead (a second real test name buried after prose is
# missed) which is the safe direction for a blocking gate, matching
# check_line_cap.sh's stated leniency philosophy.
#
# The `(parenthetical)` allowance exists because a citation is routinely
# annotated inline right where it appears — "`a_test` (macOS-only);
# `b_test` (any OS)." — issue #3581's second blind spot: the old parser
# treated the `(` as "unrecognized prose" and stopped the whole scan there,
# silently dropping every citation after it. A parenthetical attached
# directly to a citation is part of the citation list, not free prose; free
# prose starting with any other token still stops the scan exactly as
# before (see "trailing prose after real name" in the self-test fixture).
# ---------------------------------------------------------------------------
SCAN_AWK='
function is_doc(line) { return (line ~ /^[ \t]*(\/\/\/|\/\/!)/) }
function strip(line,    s) {
  s = line
  sub(/^[ \t]*(\/\/\/|\/\/!)[ \t]?/, "", s)
  return s
}

# One citation span, already unwrapped from its backticks and already expanded
# out of any brace set. Matched on its FINAL `::`-separated segment;
# de-duplicated within the annotation it came from, exactly as the shell loop
# this replaced de-duplicated on KIND:name.
function classify_one(f, ln, nm, prose,    parts, k, final, kind, key) {
  k = split(nm, parts, "::")
  final = parts[k]
  if (final == "") return
  if (final ~ /^[a-z][a-z0-9_]*$/ && final ~ /_/) kind = "NAME"
  else if (final ~ /^[a-z][a-z0-9_*]*$/ && index(final, "*") > 0 && final ~ /_/) kind = "GLOB"
  else return
  # Anything else is not a candidate shape at all (bare module/type ref,
  # CamelCase, no underscore) — deliberately skipped, not an error.
  # #7710: a prose citation resolves against the crate identifier set, not the
  # fn/mod set, so it carries its own kind (PNAME / PGLOB).
  if (prose) { kind = "P" kind; needed_ids[cur_crate] = 1 }
  key = kind ":" final
  if (key in seen) return
  seen[key] = 1
  print (f "\t" ln "\t" kind "\t" final) > CHECKED
  needed[cur_crate] = 1
}

# #6678: a citation carrying `{`/`}` is Rust path-grouping syntax, so it IS a
# citation list the parser must decompose — never prose to skip. `prefix::{a,
# b}` expands to `prefix::a` and `prefix::b`, each handed to classify_one
# exactly as if it had been written out longhand; a brace citation this
# function cannot decompose goes to ERRF instead of being dropped.
function emit(f, ln, nm,    ob, cb, prefix, inner, k, mem, i, m) {
  ob = index(nm, "{")
  cb = index(nm, "}")
  if (ob == 0 && cb == 0) { classify_one(f, ln, nm); return }
  if (nm !~ /^[^{}]+::\{[^{}]*\}$/) {
    print (f "\t" ln "\tunrecognised citation shape `" nm "` — the only brace form this parser reads is `prefix::{a, b}` (no nesting)") > ERRF
    return
  }
  prefix = substr(nm, 1, ob - 3)
  inner = substr(nm, ob + 1, cb - ob - 1)
  k = split(inner, mem, ",")
  if (k == 0) {
    print (f "\t" ln "\tempty brace set in citation `" nm "`") > ERRF
    return
  }
  for (i = 1; i <= k; i++) {
    m = mem[i]
    sub(/^[ \t]+/, "", m)
    sub(/[ \t]+$/, "", m)
    # Every element of a brace set is a citation by construction, so the
    # leading-run prose leniency does not reach inside one: a member must be a
    # Rust identifier or a glob over one. A member carrying anything else — a
    # doc comment that wrapped mid-identifier is the shape seen in the wild —
    # is malformed syntax, not a citation to drop.
    if (m == "" || (m !~ /^[A-Za-z_][A-Za-z0-9_]*$/ && m !~ /^[a-z][a-z0-9_*]*$/)) {
      print (f "\t" ln "\tunrecognised brace-set member `" m "` in citation `" nm "`") > ERRF
      return
    }
    classify_one(f, ln, prefix "::" m)
  }
}

# #7710: an annotation whose leading run holds NO backtick span is a pointer
# written as prose — "Test: covered by `foo_bar_test` in the sibling file." The
# leading-run parser stops at the first prose word, so such a pointer used to
# produce zero citations and pass with nothing checked. Every backtick span in
# that prose shaped like an identifier path (identifier, `::` and `*` characters
# only) goes through classify_one as a PROSE citation. Prose also names fields,
# locals and std calls, so a prose citation resolves when its final segment is
# ANY identifier in the non-comment code of the crate (RESOLVE_AWK), not only a
# fn/mod. An unterminated backtick in prose ends the fallback without an error:
# the hard parse error covers the leading run, and the leading run is empty.
function prose_fallback(f, ln, s,    rest, a, b, span) {
  rest = s
  while ((a = index(rest, "`")) > 0) {
    rest = substr(rest, a + 1)
    b = index(rest, "`")
    if (b == 0) return
    span = substr(rest, 1, b - 1)
    rest = substr(rest, b + 1)
    # #8006: `*` is legal in the FIRST segment too. The gate used to spell the
    # first segment `[A-Za-z0-9_]*` — no `*` — so a prose pointer naming a bare
    # glob ("covered by `rebuild_deployment_failures_*`") matched nothing,
    # emitted no citation row, and left the total unmoved and the pointer
    # unchecked. A `::`-qualified glob (`tests::foo_*`) already got through.
    if (span ~ /^[A-Za-z_][A-Za-z0-9_*]*(::[A-Za-z_*][A-Za-z0-9_*]*)*$/) classify_one(f, ln, span, 1)
  }
}

function parse_block(f, ln, blob,    s, n, i, c, j, rest, depth, cc, jj, errflag, nspan) {
  if (ln == "") return
  split("", seen)
  s = blob
  sub(/^Test:[ \t]*/, "", s)
  n = length(s)
  i = 1
  errflag = 0
  nspan = 0
  while (i <= n) {
    c = substr(s, i, 1)
    if (c == "`") {
      j = index(substr(s, i + 1), "`")
      if (j == 0) {
        print (f "\t" ln "\tunterminated backtick citation") > ERRF
        errflag = 1
        break
      }
      emit(f, ln, substr(s, i + 1, j - 1))
      nspan++
      i = i + 1 + j
    } else if (c == " " || c == "\t" || c == "," || c == ";" || c == "&") {
      i++
    } else if (c == "(") {
      # Balanced, backtick-aware skip: a parenthetical aside routinely
      # embeds its own backtick-quoted code span whose content may itself
      # contain parens, e.g. "(sanity check ... a fresh `read()`)." or
      # "(called with `.with_count(2)`)." A naive index-of-first-")" search
      # stops at the INNER ")" (inside the backtick span), misreads the
      # leftover backtick as the start of a new, unterminated citation, and
      # false-positives a parse error on perfectly well-formed prose. Track
      # paren depth, but treat backtick spans as opaque (skip them whole —
      # their internal parens never affect depth).
      depth = 1
      i++
      while (i <= n && depth > 0) {
        cc = substr(s, i, 1)
        if (cc == "`") {
          jj = index(substr(s, i + 1), "`")
          if (jj == 0) {
            print (f "\t" ln "\tunterminated backtick inside parenthetical") > ERRF
            errflag = 1
            i = n + 1
            depth = 0
            break
          }
          i = i + 1 + jj
        } else if (cc == "(") {
          depth++
          i++
        } else if (cc == ")") {
          depth--
          i++
        } else {
          i++
        }
      }
      if (errflag) break
      if (depth > 0) {
        print (f "\t" ln "\tunterminated parenthetical after citation") > ERRF
        errflag = 1
        break
      }
    } else {
      rest = substr(s, i)
      if (rest ~ /^and([ \t]|$)/)       { i += 3 }
      else if (rest ~ /^plus([ \t]|$)/) { i += 4 }
      else { break }
    }
  }
  if (!errflag && nspan == 0) prose_fallback(f, ln, substr(s, i))
}

function scan_file(f,    line, nr, content, handled) {
  collecting = 0; buf = ""; bufstart = ""
  nr = 0
  while ((getline line < f) > 0) {
    nr++
    handled = 0
    if (collecting) {
      if (is_doc(line)) {
        content = strip(line)
        if (content ~ /^Test:/) {
          parse_block(f, bufstart, buf)
          buf = content; bufstart = nr
          handled = 1
        } else if (content ~ /^(Why|What):/ || content == "") {
          parse_block(f, bufstart, buf)
          collecting = 0; buf = ""; bufstart = ""
          handled = 1
        } else {
          buf = buf " " content
          handled = 1
        }
      } else {
        parse_block(f, bufstart, buf)
        collecting = 0; buf = ""; bufstart = ""
      }
    }
    if (!handled && !collecting) {
      if (is_doc(line)) {
        content = strip(line)
        if (content ~ /^Test:/) {
          collecting = 1
          buf = content
          bufstart = nr
        }
      }
    }
  }
  close(f)
  if (collecting) parse_block(f, bufstart, buf)
  collecting = 0; buf = ""; bufstart = ""
}

BEGIN {
  while ((getline ml < MAP) > 0) {
    t = index(ml, "\t")
    if (t == 0) continue
    cur_crate = substr(ml, t + 1)
    scan_file(substr(ml, 1, t - 1))
  }
  close(MAP)
  for (c in needed) print c > CRATESF
  for (c in needed_ids) print c > IDCRATESF
}
'

# ---------------------------------------------------------------------------
# crate_root_for: set CRATE_ROOT to the nearest ancestor directory (relative to
# the repo root, cwd) containing a Cargo.toml for a given repo-relative file
# path. Falls back to "." (workspace root) if none is found above it.
#
# #4687: assigns a global rather than printing. The caller needs this once per
# file (~3,650 times), and reading a printed answer costs a `$(...)` command
# substitution — a forked subshell each time — which is the very cost #4882
# removed from the body of this function.
# ---------------------------------------------------------------------------
CRATE_ROOT=""

crate_root_for() {
  # #4882: bash-builtin parameter expansion instead of external `dirname` —
  # called once per file plus once per ancestor directory walked (thousands
  # of forks workspace-wide; ~24s of a ~350s run measured locally). Mimics
  # dirname's behavior for the repo-relative, slash-separated paths
  # `git ls-files` emits (no trailing slashes, no leading "/").
  local f="$1" dir
  case "$f" in
    */*) dir="${f%/*}" ;;
    *) dir="." ;;
  esac
  [ -z "$dir" ] && dir="/"
  while [ "$dir" != "." ] && [ "$dir" != "/" ]; do
    if [ -f "$dir/Cargo.toml" ]; then
      CRATE_ROOT="$dir"
      return 0
    fi
    case "$dir" in
      */*) dir="${dir%/*}" ;;
      *) dir="." ;;
    esac
    [ -z "$dir" ] && dir="/"
  done
  CRATE_ROOT="."
}

# ---------------------------------------------------------------------------
# Per-crate `fn` name cache. Spawning a `git grep` per CITATION does not
# scale (thousands of citations workspace-wide); instead, the first time a
# given crate root is queried in a scan() run, we grep it ONCE for every
# `fn <ident>` occurrence and cache the resulting name set to a temp file.
# Every subsequent lookup for that crate is then a local `grep -x` against
# the cached set — O(crates) subprocess spawns instead of O(citations).
# ---------------------------------------------------------------------------
CRATE_FN_CACHE_DIR=""

CRATE_CACHE_FILE=""

crate_cache_file() {
  # #4882: `tr` forked a process on every call; bash's own `//` pattern
  # substitution does the same character-class replacement without a fork.
  local crate="$1" key
  key="${crate//[^A-Za-z0-9]/_}"
  CRATE_CACHE_FILE="$CRATE_FN_CACHE_DIR/${key}.fns"
}

# ---------------------------------------------------------------------------
# build_crate_caches: for each crate root listed in file $1, grep it ONCE for
# every `fn <ident>` / `mod <ident>` declaration and write the sorted name set
# to a cache file, appending a `<crate-root><TAB><cache-path>` row to file $2.
#
# Only the crate roots SCAN_AWK reported as owning a citation appear in $1, so
# a crate nobody cites is never grepped — the same laziness the previous
# per-citation `ensure_crate_cache` gave, at one git grep per crate instead of
# a `$(...)` subshell per citation.
# ---------------------------------------------------------------------------
build_crate_caches() {
  local crates_in="$1" cachemap_out="$2" crate
  : > "$cachemap_out"
  while IFS= read -r crate; do
    [ -n "$crate" ] || continue
    crate_cache_file "$crate"
    if [ ! -f "$CRATE_CACHE_FILE" ]; then
      # #7804: `--untracked` reads the same file set the citing corpus does
      # (tracked plus untracked-but-not-ignored). Tracked-only meant a new,
      # not-yet-added test module's own `fn`s were missing here, so every
      # pointer naming them read as dangling until `git add`.
      git grep --untracked -ohE '(fn|mod)[[:space:]]+[a-zA-Z_][a-zA-Z0-9_]*[[:space:]]*[(<{;]' -- "${crate}/*.rs" 2>/dev/null \
        | sed -E -e 's/^(fn|mod)[[:space:]]+//' -e 's/[[:space:]]*[(<{;]$//' \
        | sort -u > "$CRATE_CACHE_FILE" || : > "$CRATE_CACHE_FILE"
    fi
    printf '%s\t%s\n' "$crate" "$CRATE_CACHE_FILE" >> "$cachemap_out"
  done < "$crates_in"
}

# build_crate_id_caches: #7710. For each crate root in file $1 (the crates owning
# at least one PROSE citation), write the sorted set of every identifier-shaped
# word on a non-comment line of the crate's .rs files, and append a
# `<crate-root><TAB><cache-path>` row to file $2. Doc and `//` comment lines are
# dropped first, so the citing annotation cannot resolve itself. Same file set
# as the fn/mod cache (#7804).
build_crate_id_caches() {
  local crates_in="$1" cachemap_out="$2" crate ids
  : > "$cachemap_out"
  while IFS= read -r crate; do
    [ -n "$crate" ] || continue
    crate_cache_file "$crate"
    ids="${CRATE_CACHE_FILE%.fns}.ids"
    if [ ! -f "$ids" ]; then
      git grep --untracked -h -e '' -- "${crate}/*.rs" 2>/dev/null \
        | grep -v '^[[:space:]]*//' \
        | grep -oE '[A-Za-z_][A-Za-z0-9_]*' \
        | sort -u > "$ids" || : > "$ids"
    fi
    printf '%s\t%s\n' "$crate" "$ids" >> "$cachemap_out"
  done < "$crates_in"
}

# ---------------------------------------------------------------------------
# RESOLVE_AWK — decide, for every citation SCAN_AWK recorded, whether the cited
# name is defined in the citing file's own crate; print the ones that are not.
#
# Why: this was a shell loop doing a `$(ensure_crate_cache ...)` command
#   substitution plus a `grep` fork PER CITATION — ~56,000 forks for ~27,800
#   citations, the single largest remaining cost after #4882 (#4687). The
#   answers are pure lookups against a name set that is already materialised on
#   disk, so one awk process answers all of them.
#
# What: reads the `<path><TAB><crate-root>` map named by MAP and the
#   `<crate-root><TAB><cache-path>` map named by CACHEMAP, then for each
#   `<path><TAB><line><TAB><KIND><TAB><name>` row on stdin/ARGV loads that
#   crate cache once (lazily, on first citation for the crate) and prints
#   `<path><TAB><line><TAB><name><TAB><crate-root>` when the name is absent.
#
#   A NAME citation resolves when `fn <name>` (as a whole identifier, followed
#   by `(` or `<` for a generic fn) OR `mod <name>` (followed by `;` or `{`) is
#   declared anywhere among tracked .rs files under that crate root — a whole
#   cache LINE equal to the name, which is what `grep -qxF` used to ask.
#   Module citations are an established convention in this codebase (e.g.
#   "Test: `ctrl::tests::pm_task_tests` covers ..." citing a whole test module,
#   not a single test fn), so a citation naming a real `mod` block is just as
#   valid a pointer as one naming a real `fn`.
#
#   A GLOB citation resolves when at least one cached name matches the pattern
#   with `*` read as any run of characters — the anchored `^...$` ERE
#   `grep -qE` used to ask. issue #3581: a glob citation with zero matches is
#   exactly as dangling as an exact citation with zero matches, so it must be
#   resolved, not silently dropped the way the pre-fix parser dropped it.
# ---------------------------------------------------------------------------
RESOLVE_AWK='
# A cache key is the crate root, or the crate root plus SUBSEP "ids" for the
# #7710 identifier set; both live in the same arrays.
function load(key, file,    nm) {
  if (key in loaded) return
  loaded[key] = 1
  ncount[key] = 0
  if (file == "") return
  while ((getline nm < file) > 0) {
    if (nm == "") continue
    names[key, nm] = 1
    nlist[key, ++ncount[key]] = nm
  }
  close(file)
}

function glob_hit(key, pat,    re, i) {
  re = globre[pat]
  if (re == "") {
    re = pat
    gsub(/\*/, ".*", re)
    re = "^" re "$"
    globre[pat] = re
  }
  for (i = 1; i <= ncount[key]; i++) if (nlist[key, i] ~ re) return 1
  return 0
}

BEGIN {
  FS = "\t"
  while ((getline ml < MAP) > 0) {
    t = index(ml, "\t")
    if (t == 0) continue
    crate_of[substr(ml, 1, t - 1)] = substr(ml, t + 1)
  }
  close(MAP)
  while ((getline ml < CACHEMAP) > 0) {
    t = index(ml, "\t")
    if (t == 0) continue
    cachefile[substr(ml, 1, t - 1)] = substr(ml, t + 1)
  }
  close(CACHEMAP)
  while ((getline ml < IDCACHEMAP) > 0) {
    t = index(ml, "\t")
    if (t == 0) continue
    idfile[substr(ml, 1, t - 1)] = substr(ml, t + 1)
  }
  close(IDCACHEMAP)
}

$1 != "" {
  c = crate_of[$1]
  if ($3 == "PNAME" || $3 == "PGLOB") {
    key = c SUBSEP "ids"
    load(key, idfile[c])
    tag = "\tprose"
  } else {
    key = c
    load(key, cachefile[c])
    tag = ""
  }
  if ($3 == "GLOB" || $3 == "PGLOB") ok = glob_hit(key, $4)
  else ok = ((key SUBSEP $4) in names)
  if (!ok) print ($1 "\t" $2 "\t" $4 "\t" c tag)
}
'

# ---------------------------------------------------------------------------
# EXCLUDE_PREFIXES: repo-relative path prefixes skipped entirely by the
# scan. These are directories whose own Cargo.toml declares a standalone
# (non-member) `[workspace]` table — i.e. they explicitly opt OUT of the
# trusty-tools workspace and its conventions:
#   - crates/trusty-search/tests/benchmark_corpus/synthetic: a synthetic,
#     LLM-authored fixture crate (see its own README: "Not part of the
#     workspace") used purely as non-circular search-benchmark corpus text.
#     It imitates the Why/What/Test doc style closely enough to read as
#     realistic chunking input, so it "cites" fake test names by design —
#     linting it would be grading fiction, not real doc drift.
# ---------------------------------------------------------------------------
is_excluded_path() {
  case "$1" in
    crates/trusty-search/tests/benchmark_corpus/synthetic/*) return 0 ;;
    *) return 1 ;;
  esac
}

# ---------------------------------------------------------------------------
# SHELL_SCAN_AWK — the shell half of the lint (#7439).
#
# Why: `scripts/*.sh` carries the same `# Test:` header pointer the Rust
#   convention requires, and nothing checked it.
#   `scripts/check-pr-changelog-assembled.sh` cited a
#   `check-pr-changelog-assembled-selftest.sh` that never existed, so the
#   self-test it named never ran and the pipefail bug fixed in #7359 shipped
#   unnoticed. A pointer nothing verifies is a pointer that rots.
#
# What: for every `#` comment line whose stripped content starts with the
#   literal `Test:` — plus its continuation lines, terminated by a blank
#   comment line, a horizontal rule, a new `Why:`/`What:`/`Usage:`-style tag,
#   or the end of the comment block — every whitespace-separated token ending
#   in a source suffix (`.sh .rs .py .mjs .yml .yaml .toml .tsv .swift`) is a
#   citation, after surrounding backticks/quotes/brackets and trailing
#   punctuation are trimmed. A citation RESOLVES when it names a real file:
#   repo-relative (a leading `./` stripped), relative to the citing script own
#   directory, or by BASENAME anywhere in the corpus. Anything left is a
#   dangling shell pointer.
#
#   Two token shapes are skipped rather than resolved, because neither is a
#   claim about a file this repo ships:
#     - an ABSOLUTE path. `--gate /path/to/gate.sh` in
#       check_rustdoc_links_selftest.sh usage block is a placeholder for the
#       caller own scratch copy.
#     - a token starting with `-`. Either a CLI flag, or this repo
#       suffix-elision shorthand for a list of sibling fixtures
#       (`sloc-cfg-test-string-braces.rs, -glob-comment.rs, ...` in
#       scripts/lib/sloc_awk.sh).
#   The basename fallback is the same leans-lenient bias the Rust half
#   documents: a cited file that MOVED between directories still resolves,
#   while a cited file that exists nowhere — the rot this gate exists to catch
#   — is still reported. Trimming uses `index()` over a character set rather
#   than a bracket-expression regex, because escaping `]` and `[` inside an ERE
#   bracket expression is not portable across the awks this repo runs on.
#
#   HEREDOC BODIES ARE SKIPPED. A `# Test:` line inside a `<<EOF` body is
#   fixture text a script WRITES, not an annotation about the script itself —
#   this very file's `--self-test` emits fixture scripts whose pointers are
#   dangling on purpose. Linting them would grade fiction, exactly as
#   EXCLUDE_PREFIXES says of the synthetic search corpus. The opener is read
#   from a non-comment line (`<<`, `<<-`, quoted or bare, `<<<` herestrings
#   removed first) and everything up to the delimiter line is skipped.
#   Annotations are NOT restricted to the file header. Roughly a sixth of the
#   129 shell citations measured when this landed sit above a function mid-file
#   (assemble-changelog.sh, check_semver.sh and preflight-publish.sh each carry
#   several), so a header-only scan would drop real coverage.
#
# Test: `check_test_pointers.sh --self-test` builds fixture shell scripts
#   covering a resolvable citation, a basename-only citation, a dangling one,
#   and each skipped shape.
# ---------------------------------------------------------------------------
SHELL_SCAN_AWK='
function resolves(dir, t,    k, seg) {
  if (t in have) return 1
  if ((dir "/" t) in have) return 1
  k = split(t, seg, "/")
  if (seg[k] in base) return 1
  return 0
}

function flush(path, dir, ln, text,    n, toks, i, t) {
  if (text == "") return
  n = split(text, toks, /[ \t]+/)
  for (i = 1; i <= n; i++) {
    t = toks[i]
    while (t != "" && index("`(\"[<", substr(t, 1, 1)) > 0) t = substr(t, 2)
    while (t != "" && index("`)\"]>,;:.", substr(t, length(t), 1)) > 0) {
      t = substr(t, 1, length(t) - 1)
    }
    if (t !~ /\.(sh|rs|py|mjs|ya?ml|toml|tsv|swift)$/) continue
    if (substr(t, 1, 1) == "/") continue
    if (substr(t, 1, 1) == "-") continue
    sub(/^\.\//, "", t)
    if ((path SUBSEP ln SUBSEP t) in seen) continue
    seen[path SUBSEP ln SUBSEP t] = 1
    print (path "\t" ln "\t" t) > CHECKEDF
    if (!resolves(dir, t)) print (path "\t" ln "\t" t "\t" dir "\tshell") > VIOLF
  }
}

function heredoc_delim(line,    s, d) {
  s = line
  gsub(/<<</, " ", s)
  if (!match(s, /<<-?[ \t]*[^ \t;|&<>()]+/)) return ""
  d = substr(s, RSTART, RLENGTH)
  sub(/^<<-?[ \t]*/, "", d)
  while (d != "" && (substr(d, 1, 1) == SQ || substr(d, 1, 1) == "\"")) d = substr(d, 2)
  while (d != "" && (substr(d, length(d), 1) == SQ || substr(d, length(d), 1) == "\"")) {
    d = substr(d, 1, length(d) - 1)
  }
  if (d !~ /^[A-Za-z_][A-Za-z0-9_]*$/) return ""
  return d
}

function scan_one(path,    dir, ln, line, s, text, start, hd) {
  dir = path
  if (dir ~ /\//) sub(/\/[^\/]*$/, "", dir)
  else dir = "."
  ln = 0
  text = ""
  start = 0
  hd = ""
  while ((getline line < path) > 0) {
    ln++
    if (hd != "") {
      s = line
      sub(/^[ \t]*/, "", s)
      sub(/[ \t]*$/, "", s)
      if (s == hd) hd = ""
      continue
    }
    if (line !~ /^[ \t]*#/) {
      flush(path, dir, start, text)
      text = ""
      hd = heredoc_delim(line)
      continue
    }
    s = line
    sub(/^[ \t]*#[ \t]?/, "", s)
    if (s ~ /^Test:/) { flush(path, dir, start, text); start = ln; text = s; continue }
    if (text == "") continue
    if (s ~ /^[ \t]*$/ || s ~ /^[-=]+[ \t]*$/) { flush(path, dir, start, text); text = ""; continue }
    if (s ~ /^(Why|What|Test|Usage|Exit|Portability|Scope|Note|Env|Input|Inputs|Output|Outputs|Arguments|Options|Modes):/) {
      flush(path, dir, start, text)
      text = ""
      continue
    }
    text = text " " s
  }
  close(path)
  flush(path, dir, start, text)
}

BEGIN {
  while ((getline p < ALL) > 0) {
    if (p == "") continue
    have[p] = 1
    n = split(p, seg, "/")
    base[seg[n]] = 1
  }
  close(ALL)
  while ((getline f < SHLIST) > 0) if (f != "") scan_one(f)
  close(SHLIST)
  close(VIOLF)
  close(CHECKEDF)
}
'

# ---------------------------------------------------------------------------
# scan_shell: run SHELL_SCAN_AWK over the repo rooted at cwd. Appends
# violation rows ("<path>\t<line>\t<cited>\t<dir>\tshell") to $1 and one row
# per RESOLVED-or-not citation to $2, so the caller can floor-check the shell
# corpus the way #4618 floors the Rust one. Both files must already exist:
# awk's `>` creates a file only on its first write, so a clean tree would
# otherwise leave them absent.
# ---------------------------------------------------------------------------
scan_shell() {
  local viol_out="$1" checked_out="$2" allfiles shlist
  allfiles="$(mktemp "${TMPDIR:-/tmp}/tpall.XXXXXX")"
  shlist="$(mktemp "${TMPDIR:-/tmp}/tpshlist.XXXXXX")"

  # #4618, same reasoning as the .rs enumeration below: a failing `git ls-files`
  # must be observable, never an empty stream that reads as "0 dangling".
  if ! git ls-files --cached --others --exclude-standard > "$allfiles" ||
    ! git ls-files --cached --others --exclude-standard -- '*.sh' > "$shlist"; then
    echo "FAIL: TOOL ERROR — 'git ls-files' exited non-zero enumerating the shell corpus;" >&2
    echo "      nothing was scanned. This is NOT a pass (issue #4618)." >&2
    rm -f "$allfiles" "$shlist"
    exit 1
  fi

  # SQ carries the single-quote character into awk: SHELL_SCAN_AWK is itself a
  # single-quoted shell string, so it cannot contain one literally.
  awk -v ALL="$allfiles" -v SHLIST="$shlist" -v VIOLF="$viol_out" \
    -v CHECKEDF="$checked_out" -v SQ="'" "$SHELL_SCAN_AWK" < /dev/null
  rm -f "$allfiles" "$shlist"
}

# ---------------------------------------------------------------------------
# scan: run the full lint over the git repo rooted at cwd. Writes violation
# lines ("<path>\t<line>\t<name>\t<crate>", line kept only for the FAIL
# message's file:line pointer) to the file named by $1, stale-allowlist-entry
# lines ("<path>\t<name>") to $2, and hard parse-error lines
# ("<path>\t<line>\t<message>") to $3. All three files are truncated first.
# Returns nothing (caller inspects the files).
#
# Parse errors (unterminated backtick/parenthetical — see SCAN_AWK)
# are NEVER allowlist-suppressible: they represent syntax the parser could
# not interpret at all, not a dangling-but-understood citation, so ratcheting
# them into `.test-pointer-allowlist.tsv` would defeat issue #3581's whole
# point (a lint that can be made to pass by feeding it more nonsense). The
# only fix is correcting the doc comment.
#
# The dangling-citation allowlist is keyed on (path, cited-name) — NOT line
# number. A citation repeated at several lines in the same file collapses to
# one allowlist row (harmless: they're all-or-nothing the same pointer).
# This is deliberately more coarse than line-exact matching: line numbers
# drift on every unrelated edit above a grandfathered row (this PR itself
# needed two manual re-syncs for that reason), which turns "someone edited
# an unrelated function above this doc comment" into a spurious gate
# failure. (path, name) is stable across that churn while still catching
# real regressions — a NEW dangling citation of a name that already has an
# allowlisted citation elsewhere in the same file is still just as
# legitimate to suppress (same rot, same fix), and a genuinely different
# name at any line is a different key so is never accidentally covered by an
# unrelated row.
# ---------------------------------------------------------------------------
scan() {
  local viol_out="$1" stale_out="$2" err_out="$3" checked_out="$4"
  local shell_checked_out="$5"
  : > "$viol_out"
  : > "$stale_out"
  : > "$err_out"
  : > "$checked_out"
  : > "$shell_checked_out"

  CRATE_FN_CACHE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/tpfncache.XXXXXX")"

  local allowlist=".test-pointer-allowlist.tsv"
  local raw rslist cratemap crates cachemap idcrates idcachemap
  raw="$(mktemp "${TMPDIR:-/tmp}/tpraw.XXXXXX")"
  : > "$raw"

  # #4618: materialise the enumeration so a failing `git ls-files` is observable
  # instead of arriving as an empty stream that reads as "0 dangling pointers".
  #
  # #5798: `--others --exclude-standard` puts UNTRACKED, non-ignored `.rs` files
  # in the corpus alongside the tracked ones. Tracked-only meant a developer who
  # ran this before `git add` got a pass that said nothing about the file they
  # were about to commit, and CI then failed on exactly that file (PR #5790:
  # 24930 citations locally at 04:45, 24942 after the same files were tracked).
  # `--cached` and `--others` are disjoint sets, so no file is listed twice, and
  # `--exclude-standard` keeps `target/` and everything else gitignored out.
  rslist="$(mktemp "${TMPDIR:-/tmp}/tprslist.XXXXXX")"
  if ! git ls-files --cached --others --exclude-standard -- '*.rs' > "$rslist"; then
    echo "FAIL: TOOL ERROR — 'git ls-files --cached --others *.rs' exited non-zero;" >&2
    echo "      nothing was scanned. This is NOT a pass (issue #4618)." >&2
    rm -f "$raw" "$rslist"
    exit 1
  fi

  # #4687: one pure-bash pass turns the enumeration into the
  # `<path><TAB><crate-root>` map SCAN_AWK consumes. `-f` (git listed a path
  # that is already gone) and EXCLUDE_PREFIXES were per-file shell tests
  # before, and stay per-file shell tests — applying them here keeps awk's
  # input to exactly the files that get scanned. `crate_root_for` assigns
  # CRATE_ROOT rather than printing, so this loop forks nothing at all.
  cratemap="$(mktemp "${TMPDIR:-/tmp}/tpmap.XXXXXX")"
  : > "$cratemap"
  local f
  while IFS= read -r f; do
    [ -n "$f" ] || continue
    [ -f "$f" ] || continue
    is_excluded_path "$f" && continue
    crate_root_for "$f"
    printf '%s\t%s\n' "$f" "$CRATE_ROOT"
  done < "$rslist" > "$cratemap"
  rm -f "$rslist"

  # #4687: the extract-per-file / parse-per-annotation / resolve-per-citation
  # shell nest below used to fork roughly 84,000 processes and ran for ~180s
  # locally against a job GitHub had already cancelled twice at its timeout.
  # It is now three passes with a bounded fork count: one awk over the whole
  # corpus, one `git grep` per CITED crate, one awk over the citation rows.
  crates="$(mktemp "${TMPDIR:-/tmp}/tpcrates.XXXXXX")"
  idcrates="$(mktemp "${TMPDIR:-/tmp}/tpidcrates.XXXXXX")"
  : > "$crates"
  : > "$idcrates"
  awk -v MAP="$cratemap" -v CHECKED="$checked_out" -v ERRF="$err_out" \
      -v CRATESF="$crates" -v IDCRATESF="$idcrates" "$SCAN_AWK" < /dev/null

  cachemap="$(mktemp "${TMPDIR:-/tmp}/tpcachemap.XXXXXX")"
  idcachemap="$(mktemp "${TMPDIR:-/tmp}/tpidcachemap.XXXXXX")"
  build_crate_caches "$crates" "$cachemap"
  build_crate_id_caches "$idcrates" "$idcachemap"

  awk -v MAP="$cratemap" -v CACHEMAP="$cachemap" -v IDCACHEMAP="$idcachemap" \
      "$RESOLVE_AWK" "$checked_out" > "$raw"
  rm -f "$cratemap" "$crates" "$cachemap" "$idcrates" "$idcachemap"

  # #7439: the shell half joins the SAME raw stream, so the (path, name)
  # allowlist below suppresses a grandfathered shell pointer exactly as it
  # suppresses a Rust one, and the check-mode reporter reads one file.
  local shraw
  shraw="$(mktemp "${TMPDIR:-/tmp}/tpshraw.XXXXXX")"
  : > "$shraw"
  scan_shell "$shraw" "$shell_checked_out"
  cat "$shraw" >> "$raw"
  rm -f "$shraw"

  if [ -f "$allowlist" ]; then
    # Build the (path, name) allowlist key set once.
    local allow_keys
    allow_keys="$(mktemp "${TMPDIR:-/tmp}/tpkeys.XXXXXX")"
    awk -F'\t' '$0 !~ /^#/ && NF>=2 {print $1"\t"$2}' "$allowlist" | sort -u > "$allow_keys"

    # Violations = raw dangling citations whose (path, name) key is NOT
    # allowlisted.
    #
    # #4687: an awk join, not a `grep -F -q -x` fork per row on each side
    # (~1,700 forks). The key set is loaded in BEGIN rather than as a first
    # ARGV file, because `NR == FNR` silently mis-classifies the SECOND file
    # when the first one is empty — and either file legitimately can be.
    awk -F'\t' -v ALLOW="$allow_keys" '
      BEGIN { while ((getline k < ALLOW) > 0) if (k != "") allow[k] = 1; close(ALLOW) }
      $1 != "" && !(($1 "\t" $3) in allow) { print }
    ' "$raw" > "$viol_out"

    # Stale = allowlist keys with NO matching raw dangling citation anywhere
    # in that file anymore (fixed, renamed away, or the doc line was
    # dropped) — must be pruned via --update.
    awk -F'\t' -v RAW="$raw" '
      BEGIN {
        while ((getline r < RAW) > 0) {
          if (split(r, a, "\t") < 3) continue
          dangling[a[1] "\t" a[3]] = 1
        }
        close(RAW)
      }
      $1 != "" && !(($1 "\t" $2) in dangling) { print ($1 "\t" $2) }
    ' "$allow_keys" > "$stale_out"
    rm -f "$allow_keys"
  else
    cat "$raw" > "$viol_out"
  fi

  rm -f "$raw"
  rm -rf "$CRATE_FN_CACHE_DIR"
  CRATE_FN_CACHE_DIR=""
}

# ---------------------------------------------------------------------------
# prune_stale_from_allowlist: rewrite allowlist file $1 in place, dropping
# every (path, name) row also present in stale-entries file $2 (as produced
# by scan()'s stale_out). Comment lines and malformed rows pass through
# unchanged. Factored out of the `--update` entry-point branch so run_self_test
# can exercise the exact same pruning logic directly against a fixture
# allowlist, without recursively invoking this script (which would resolve
# REPO_ROOT via SCRIPT_DIR back to the real repo, not the fixture — see
# SCRIPT_DIR's definition above).
# ---------------------------------------------------------------------------
prune_stale_from_allowlist() {
  local allowlist="$1" stale_file="$2" new
  new="$(mktemp "${TMPDIR:-/tmp}/tpnew.XXXXXX")"
  awk -F'\t' -v stalefile="$stale_file" '
    BEGIN {
      while ((getline line < stalefile) > 0) { stale[line] = 1 }
    }
    /^#/ { print; next }
    NF < 2 { print; next }
    { key = $1"\t"$2; if (!(key in stale)) print }
  ' "$allowlist" > "$new"
  mv "$new" "$allowlist"
}

# ---------------------------------------------------------------------------
# run_self_test: builds a throwaway git repo with a fixture crate and
# asserts the checker correctly passes a valid pointer and fails a dangling
# one. Mirrors the level of self-verification check_line_cap.sh has (none,
# beyond being exercised by its introducing PR) by giving this script at
# least one mechanical regression guard, since the extraction logic here is
# materially more complex (multi-line blocks, backtick parsing).
# ---------------------------------------------------------------------------
run_self_test() {
  local tmp ok=1
  tmp="$(mktemp -d "${TMPDIR:-/tmp}/tp-selftest.XXXXXX")"
  trap 'rm -rf "$tmp"' RETURN

  mkdir -p "$tmp/crates/fixture/src"
  cat > "$tmp/Cargo.toml" <<'EOF'
[workspace]
members = ["crates/fixture"]
resolver = "2"
EOF
  cat > "$tmp/crates/fixture/Cargo.toml" <<'EOF'
[package]
name = "fixture"
version = "0.1.0"
edition = "2021"
EOF
  cat > "$tmp/crates/fixture/src/lib.rs" <<'EOF'
/// Why: fixture for check_test_pointers.sh self-test.
/// What: does nothing.
/// Test: `real_test_exists`, `dangling_test_missing`.
pub fn widget() {}

/// Test: covered by prose with no identifiers, and a glob `widget_*` and a
/// module ref `some::module`.
pub fn untested_by_design() {}

/// Test: Used as the `field_name` field of `Widget` in `tests::hint_*`.
pub fn field_style_reference() {}

/// Why: gives the prose annotations above real identifiers to resolve to
/// (#7710 resolves a prose span against any identifier, not only fn/mod).
pub struct Widget {
    pub field_name: u32,
}

/// Why: see `Widget`.
pub fn widget_count() -> u32 {
    0
}

/// Test: Covered via the `field_style_reference` tool's graceful-error test
/// today; a populated-index test is future work.
pub fn self_referential_prose() {}

/// Test: `real_test_exists` exercises `unrelated_field` / `other_symbol`.
pub fn trailing_prose_after_real_name() {}

/// Test: `tests::module_style_tests` covers this end-to-end (module
/// citation, not a single fn — an established convention).
pub fn module_cited_by_whole_test_module() {}

/// Test: `tests::nonexistent_module_tests` is claimed to cover this but the
/// module was never written.
pub fn dangling_module_citation() {}

/// Test: `glob_matches_real_test_*` resolves to at least one real test below
/// (issue #3581 fix: a glob-shaped citation is resolved by pattern match
/// against the crate's name cache, not silently dropped as a non-candidate).
pub fn glob_resolves_to_real_test() {}

/// Test: `glob_dangling_nothing_matches_*` is claimed but nothing in this
/// crate matches the pattern — must be flagged (issue #3581 blind spot 1:
/// pre-fix, `final !~ /^[a-z][a-z0-9_]*$/` rejected any citation containing
/// `*`, so a glob citation produced zero candidates and was never checked at
/// all, dangling or not).
pub fn glob_dangling_citation() {}

/// Test: `real_test_exists` (smoke coverage); `dangling_after_paren_test`
/// (regression coverage).
///
/// Isolates blind spot 2 with NO glob involved: two plain exact citations,
/// the first (real, passing) immediately followed by a `(parenthetical)`
/// aside, then a second (dangling) citation after `;`. Pre-fix, the `(`
/// broke the leading-run scan right after the first citation, so the
/// dangling second citation was never even reached — this annotation
/// reported 0 violations despite citing a nonexistent test. Post-fix it
/// must report exactly one violation (dangling_after_paren_test), while
/// real_test_exists still correctly passes.
pub fn parenthetical_then_second_citation_dangling() {}

/// Test: `disclaimed_combo_spawn_*` (macOS-only);
/// `disclaimed_combo_native_missing_test` (any OS).
///
/// Mirrors the real-world annotation shape from issue #3581 (PR #3562's
/// stderr_piped.rs / stdout_piped.rs): a glob citation immediately followed
/// by a `(parenthetical)` aside, then a second citation after `;`. Neither
/// name matches a real test. Pre-fix, the `(` broke the leading-run scan
/// before the second citation was ever reached, AND the glob was dropped by
/// the character-class filter — so this annotation produced ZERO
/// candidates and reported "0 dangling pointers" despite both citations
/// being dangling. Post-fix it must report exactly two.
pub fn parenthetical_then_second_citation_both_dangling() {}

/// Test: `unterminated_backtick_citation is malformed doc syntax (no
/// closing backtick) that the parser cannot interpret — issue #3581
/// requires this to fail loudly, not silently pass as zero candidates.
pub fn malformed_unterminated_backtick() {}

/// Test: `real_test_exists` (also exercised indirectly via `helper_call()`).
///
/// Regression for the parenthetical-skip fix itself: the aside embeds its
/// OWN backtick-quoted code span containing parens (`helper_call()`). A
/// naive first-`)`-wins search stops at the INNER `)` (inside the backtick
/// span), misreads the leftover backtick as the start of a new,
/// unterminated citation, and would wrongly report a parse error on this
/// perfectly well-formed annotation. Must resolve cleanly to exactly the
/// one real citation, zero parse errors.
pub fn nested_parens_inside_parenthetical_is_not_a_parse_error() {}

/// Test: `tests::{brace_member_real_a, brace_member_real_b}`.
///
/// issue #6678: a brace set expands into one candidate per member, each
/// resolved exactly as if it had been written out longhand. Pre-fix the span's
/// final segment was the whole group, which failed the identifier shape and was
/// dropped as "not a candidate", so neither member was ever checked. Both names
/// are cited ONLY here, so their presence in the resolved-citation file is
/// proof the expansion happened.
pub fn brace_set_resolves() {}

/// Test: `tests::{brace_member_real_a, brace_member_missing_test}`.
///
/// issue #6678: one real member, one dangling. Exactly the dangling one must be
/// reported, at this annotation's line.
pub fn brace_set_one_member_dangling() {}

/// Test: `outer_tests::{a_real_test, inner::{a_nested_test}}`.
///
/// issue #6678: a nested brace set is a shape this parser cannot decompose, and
/// an unrecognised shape fails closed as a parse error rather than being
/// dropped.
pub fn brace_set_nested_is_unrecognised() {}

/// Test: `tests::{brace_member_real_a, brace_member_wrapped_
/// mid_identifier}`.
///
/// issue #6678: the annotation wrapped mid-identifier, so the member joins
/// across the two doc lines with a space in it and names no test. Every element
/// of a brace set is a citation, so this is malformed syntax rather than prose
/// to skip — the exact shape found in the wild at
/// crates/trusty-review/src/report/analyze_endpoints.rs:20.
pub fn brace_set_member_wrapped_mid_identifier() {}

/// Test: covered by `prose_cited_real_test` in the tests module below.
///
/// issue #7710: a pointer written as prose, with no backtick span in its
/// leading run. It must be resolved, and this one resolves.
pub fn prose_pointer_resolves() {}

/// Test: see `prose_cited_missing_test` for the coverage.
///
/// issue #7710: the same prose shape naming a test that exists nowhere in the
/// crate. Pre-fix it produced zero citations and passed unchecked.
pub fn prose_pointer_dangling() {}

#[cfg(test)]
mod tests {
    #[test]
    fn real_test_exists() {
        assert!(true);
    }

    #[test]
    fn prose_cited_real_test() {
        assert!(true);
    }

    #[test]
    fn hint_shows_path() {
        assert!(true);
    }

    #[test]
    fn brace_member_real_a() {
        assert!(true);
    }

    #[test]
    fn brace_member_real_b() {
        assert!(true);
    }

    #[test]
    fn glob_matches_real_test_case_a() {
        assert!(true);
    }

    mod module_style_tests {
        #[test]
        fn covers_it() {
            assert!(true);
        }
    }
}
EOF
  ( cd "$tmp" && git init -q && git add -A && git -c user.email=t@t -c user.name=t commit -q -m fixture )

  # #5798: written AFTER the commit and never `git add`ed, so it is untracked.
  # `git ls-files '*.rs'` cannot see it, which is how a local run passed clean
  # on PR #5790 while CI failed on this exact class of file. It must be scanned,
  # and its dangling citation must be reported.
  cat > "$tmp/crates/fixture/src/untracked_new.rs" <<'EOF'
/// Why: fixture for the #5798 untracked-file case.
/// What: nothing.
/// Test: `untracked_file_dangling_test`.
pub fn added_but_not_yet_staged() {}
EOF

  # #7804: an untracked TEST MODULE that defines and cites its own test. Its fn
  # must reach the name cache before `git add`, or the pointer reads as dangling.
  cat > "$tmp/crates/fixture/src/untracked_module_tests.rs" <<'EOF'
/// Why: fixture for the #7804 untracked-definition case.
/// What: nothing.
/// Test: `untracked_module_real_test`.
pub fn defined_beside_an_untracked_test() {}

#[test]
fn untracked_module_real_test() {}
EOF

  # --- #7439 shell-pointer fixtures --------------------------------------
  # fixture_gate.sh cites, in one annotation: a resolvable repo-relative path,
  # the same path with a leading `./`, a BASENAME-only citation of a file that
  # lives in another directory, an ABSOLUTE placeholder, and a `-`-elided
  # sibling fixture. Only the first three are claims about a repo file, so the
  # annotation must produce zero violations. Its `Why:` block then cites a
  # nonexistent script, which must NOT be reported — proof the annotation
  # terminates at the next tag instead of swallowing the rest of the header.
  mkdir -p "$tmp/scripts" "$tmp/fixtures"
  cat > "$tmp/scripts/fixture_gate.sh" <<'EOF'
#!/usr/bin/env bash
#
# Test: scripts/fixture_gate_selftest.sh drives it; ./scripts/fixture_gate.sh
#   is the gate itself; fixture_helper.sh lives elsewhere and is found by
#   basename; `bash scripts/fixture_gate_selftest.sh --gate /path/to/copy.sh`
#   names a scratch copy, and -elided-sibling.rs is a suffix elision.
#
# Why: shell_never_cited_after_tag.sh appears AFTER the Test: block ends, so it
#   is not a citation at all.
echo gate
EOF
  cat > "$tmp/scripts/fixture_gate_selftest.sh" <<'EOF'
#!/usr/bin/env bash
# Test: this IS the test.
echo selftest
EOF
  cat > "$tmp/fixtures/fixture_helper.sh" <<'EOF'
#!/usr/bin/env bash
echo helper
EOF
  # The dangling case: the exact #7439 shape — a gate naming a self-test that
  # was never written. Nothing in the fixture repo has this basename.
  cat > "$tmp/scripts/fixture_dangling.sh" <<'EOF'
#!/usr/bin/env bash
#
# Test: scripts/fixture_missing_selftest.sh builds synthetic repos and asserts
#   both outcomes.
echo dangling
EOF

  # A heredoc body is fixture text the script WRITES, never an annotation about
  # the script itself — this file's own fixtures above are exactly that shape,
  # and linting them made the gate report its own self-test data as dangling.
  cat > "$tmp/scripts/fixture_emitter.sh" <<'SHFIX'
#!/usr/bin/env bash
#
# Test: scripts/fixture_gate_selftest.sh also covers the emitter.
cat > /dev/null <<'EOF'
# Test: scripts/heredoc_body_never_linted.sh is fixture text, not a pointer.
EOF
echo emitted
SHFIX

  local viol stale err checked shchecked
  viol="$(mktemp "${TMPDIR:-/tmp}/tpself.viol.XXXXXX")"
  stale="$(mktemp "${TMPDIR:-/tmp}/tpself.stale.XXXXXX")"
  err="$(mktemp "${TMPDIR:-/tmp}/tpself.err.XXXXXX")"
  checked="$(mktemp "${TMPDIR:-/tmp}/tpself.checked.XXXXXX")"
  shchecked="$(mktemp "${TMPDIR:-/tmp}/tpself.shchecked.XXXXXX")"
  ( cd "$tmp" && scan "$viol" "$stale" "$err" "$checked" "$shchecked" )

  # #4618: the fixture cites real names, so a scan that resolved ZERO citations
  # means the scanner stopped working — the same vacuous-pass shape this
  # self-test exists to catch in the gate itself.
  if [ ! -s "$checked" ]; then
    echo "self-test FAIL: scan() resolved 0 citations over the fixture crate — the scan is vacuous (issue #4618)." >&2
    ok=0
  fi

  # Expect exactly six violations: dangling_test_missing (fn citation),
  # nonexistent_module_tests (mod citation), glob_dangling_nothing_matches_*
  # (dangling glob, issue #3581 blind spot 1, isolated from any parenthetical),
  # dangling_after_paren_test (blind spot 2 isolated from any glob — a plain
  # exact citation after a parenthetical aside), and the two dangling
  # citations from the combined glob+parenthetical annotation that mirrors
  # the real PR #3562 shape (disclaimed_combo_spawn_* and
  # disclaimed_combo_native_missing_test). Nothing else — not
  # real_test_exists, not glob_matches_real_test_* (glob resolves to
  # glob_matches_real_test_case_a), not the glob/module-ref/prose-only
  # annotation, not the trailing-prose patterns (field mentions,
  # self-referential tool names, or symbols named after the real leading
  # test name) that a naive whole-blob backtick scan would misfire on, and
  # critically NOT module_style_tests — a real `mod module_style_tests { ... }`
  # citation must resolve, not just `fn` citations (this is exactly the case
  # that shipped broken: module citations only ever passed via the
  # allowlist, never verified for real).
  # ...plus untracked_file_dangling_test, cited by an UNTRACKED file (#5798),
  # and brace_member_missing_test, the dangling member of a brace set (#6678),
  # and prose_cited_missing_test, a dangling prose pointer (#7710) — nine in
  # total. untracked_module_real_test (#7804) and prose_cited_real_test (#7710)
  # must resolve.
  # ...plus fixture_missing_selftest.sh, the dangling SHELL pointer (#7439) —
  # ten in total.
  if [ "$(wc -l < "$viol" | tr -d ' ')" != "10" ]; then
    echo "self-test FAIL: expected exactly 10 violations, got:" >&2
    cat "$viol" >&2
    ok=0
  elif ! grep -q "fixture_missing_selftest.sh" "$viol"; then
    echo "self-test FAIL: the dangling SHELL Test: pointer was not reported — shell scripts are unlinted again (issue #7439), got:" >&2
    cat "$viol" >&2
    ok=0
  elif grep -qE 'fixture_gate_selftest\.sh|fixture_helper\.sh|copy\.sh|elided-sibling\.rs|shell_never_cited_after_tag\.sh' "$viol"; then
    echo "self-test FAIL: a resolvable, absolute, elided, or post-annotation shell token was flagged dangling (issue #7439), got:" >&2
    cat "$viol" >&2
    ok=0
  elif grep -q "heredoc_body_never_linted.sh" "$viol" || grep -q "heredoc_body_never_linted.sh" "$shchecked"; then
    echo "self-test FAIL: a Test: line inside a heredoc BODY was linted — that is fixture text a script writes, not its own annotation (issue #7439), got:" >&2
    cat "$viol" >&2
    ok=0
  elif [ "$(wc -l < "$shchecked" | tr -d ' ')" != "5" ]; then
    echo "self-test FAIL: expected exactly 5 resolved shell citations (repo-relative, ./-prefixed, basename-only, the emitter's own pointer, and the dangling one), got:" >&2
    cat "$shchecked" >&2
    ok=0
  elif ! grep -q "prose_cited_missing_test" "$viol"; then
    echo "self-test FAIL: the dangling prose pointer was not reported — prose Test: pointers are skipped again (issue #7710), got:" >&2
    cat "$viol" >&2
    ok=0
  elif grep -q "untracked_module_real_test" "$viol" || ! grep -q "untracked_module_real_test" "$checked"; then
    echo "self-test FAIL: a pointer to a test defined in an UNTRACKED module was not resolved — the name cache is tracked-only again (issue #7804), got:" >&2
    cat "$viol" >&2
    ok=0
  elif grep -q "prose_cited_real_test" "$viol" || ! grep -q "prose_cited_real_test" "$checked"; then
    echo "self-test FAIL: a resolvable prose pointer was flagged or never checked (issue #7710), got:" >&2
    cat "$viol" >&2
    ok=0
  elif ! grep -q "brace_member_missing_test" "$viol"; then
    echo "self-test FAIL: the dangling member of a brace-set citation was not reported — the brace set was dropped as 'not a candidate' again (issue #6678), got:" >&2
    cat "$viol" >&2
    ok=0
  elif grep -qE 'brace_member_real_a|brace_member_real_b' "$viol"; then
    echo "self-test FAIL: a resolvable brace-set member was flagged dangling (issue #6678), got:" >&2
    cat "$viol" >&2
    ok=0
  elif ! grep -q "brace_member_real_a" "$checked" || ! grep -q "brace_member_real_b" "$checked"; then
    echo "self-test FAIL: brace-set members are missing from the resolved-citation file — the expansion did not run, so the citation count under-reports (issue #6678):" >&2
    ok=0
  elif ! grep -q "untracked_file_dangling_test" "$viol"; then
    echo "self-test FAIL: the untracked file's dangling citation was not reported — the corpus is tracked-only again (issue #5798), got:" >&2
    cat "$viol" >&2
    ok=0
  elif ! grep -q "dangling_test_missing" "$viol"; then
    echo "self-test FAIL: expected violation to cite dangling_test_missing, got:" >&2
    cat "$viol" >&2
    ok=0
  elif ! grep -q "nonexistent_module_tests" "$viol"; then
    echo "self-test FAIL: expected violation to cite nonexistent_module_tests, got:" >&2
    cat "$viol" >&2
    ok=0
  elif ! grep -qF "glob_dangling_nothing_matches_*" "$viol"; then
    echo "self-test FAIL: expected a dangling GLOB violation citing glob_dangling_nothing_matches_* (blind spot 1: glob citations must be resolved, not dropped), got:" >&2
    cat "$viol" >&2
    ok=0
  elif ! grep -q "dangling_after_paren_test" "$viol"; then
    echo "self-test FAIL: expected a dangling NAME violation citing dangling_after_paren_test — a plain exact citation after a parenthetical aside, isolated from any glob (blind spot 2), got:" >&2
    cat "$viol" >&2
    ok=0
  elif ! grep -qF "disclaimed_combo_spawn_*" "$viol"; then
    echo "self-test FAIL: expected a dangling GLOB violation citing disclaimed_combo_spawn_* from the combined glob+parenthetical annotation (blind spots 1+2 together, mirrors PR #3562), got:" >&2
    cat "$viol" >&2
    ok=0
  elif ! grep -q "disclaimed_combo_native_missing_test" "$viol"; then
    echo "self-test FAIL: expected a dangling NAME violation citing disclaimed_combo_native_missing_test — the second citation after a parenthetical aside (blind spot 2: pre-fix the '(' broke the scan before this citation was ever reached), got:" >&2
    cat "$viol" >&2
    ok=0
  elif ! grep -qF "$(printf 'PGLOB\twidget_*')" "$checked"; then
    echo "self-test FAIL: the prose BARE glob \`widget_*\` produced no citation row — a prose pointer naming an unqualified glob is dropped again, so it neither moves the citation total nor gets checked (issue #8006), got:" >&2
    cat "$checked" >&2
    ok=0
  elif grep -qF 'widget_*' "$viol"; then
    echo "self-test FAIL: the prose bare glob \`widget_*\` resolves to widget_count and must not be flagged dangling (issue #8006), got:" >&2
    cat "$viol" >&2
    ok=0
  elif grep -qE 'real_test_exists|field_name|Widget|hint_|self_referential|unrelated_field|other_symbol|module_style_tests|glob_matches_real_test_\*' "$viol"; then
    echo "self-test FAIL: a trailing-prose symbol, the valid module_style_tests citation, or the resolvable glob_matches_real_test_* was incorrectly flagged as dangling:" >&2
    cat "$viol" >&2
    ok=0
  elif [ "$(wc -l < "$err" | tr -d ' ')" != "3" ] \
    || ! grep -q "unterminated backtick" "$err" \
    || ! grep -q "unrecognised citation shape" "$err" \
    || ! grep -q "unrecognised brace-set member" "$err"; then
    echo "self-test FAIL: expected exactly 3 parse-error rows — the unterminated backtick in malformed_unterminated_backtick's annotation (issue #3581: must fail loudly, not silently pass), the nested brace set, and the brace-set member that wrapped mid-identifier (issue #6678: an unrecognised shape fails closed) — and NOT the well-formed nested-parens-inside-parenthetical annotation (\`helper_call()\` inside a \`(...)\` aside), got:" >&2
    cat "$err" >&2
    ok=0
  fi
  # #8006: the baseline for the citation-total delta asserted at the end of
  # this function. Captured before the file is removed.
  local base_citations
  base_citations="$(wc -l < "$checked" | tr -d ' ')"
  rm -f "$viol" "$stale" "$err" "$checked" "$shchecked"

  # --- allowlist ratchet: both properties, keyed on (path, name) only -----
  # 1. A still-genuinely-dangling citation that IS allowlisted must be
  #    suppressed from violations, while an unrelated, non-allowlisted
  #    citation in the SAME file (nonexistent_module_tests) must still be
  #    flagged — proving suppression is scoped to the exact (path, name)
  #    key, not a blanket per-file pass.
  # 2. An allowlisted (path, name) row whose name is no longer among the
  #    file's dangling citations (phantom_fixed_pointer — never cited at
  #    all, standing in for "the doc comment was corrected") must be
  #    reported stale, and `--update` must prune exactly that row while
  #    leaving the still-valid dangling_test_missing row untouched.
  local allowlist_path="$tmp/.test-pointer-allowlist.tsv"
  {
    printf 'crates/fixture/src/lib.rs\tdangling_test_missing\n'
    printf 'crates/fixture/src/lib.rs\tphantom_fixed_pointer\n'
  } > "$allowlist_path"

  local viol2 stale2 err2 checked2 shchecked2
  viol2="$(mktemp "${TMPDIR:-/tmp}/tpself.viol2.XXXXXX")"
  stale2="$(mktemp "${TMPDIR:-/tmp}/tpself.stale2.XXXXXX")"
  err2="$(mktemp "${TMPDIR:-/tmp}/tpself.err2.XXXXXX")"
  checked2="$(mktemp "${TMPDIR:-/tmp}/tpself.checked2.XXXXXX")"
  shchecked2="$(mktemp "${TMPDIR:-/tmp}/tpself.shchecked2.XXXXXX")"
  ( cd "$tmp" && scan "$viol2" "$stale2" "$err2" "$checked2" "$shchecked2" )

  if grep -q "dangling_test_missing" "$viol2"; then
    echo "self-test FAIL: dangling_test_missing is allowlisted but was still reported as a violation:" >&2
    cat "$viol2" >&2
    ok=0
  elif ! grep -q "nonexistent_module_tests" "$viol2"; then
    echo "self-test FAIL: nonexistent_module_tests is NOT allowlisted but was suppressed (allowlist not scoped to (path,name)):" >&2
    cat "$viol2" >&2
    ok=0
  elif [ "$(wc -l < "$stale2" | tr -d ' ')" != "1" ] || ! grep -q "phantom_fixed_pointer" "$stale2"; then
    echo "self-test FAIL: expected exactly 1 stale entry (phantom_fixed_pointer), got:" >&2
    cat "$stale2" >&2
    ok=0
  fi

  if [ "$ok" -eq 1 ]; then
    # Feed scan()'s own stale2 output straight into the real pruning
    # function — an end-to-end exercise of the exact code path --update
    # runs, not a hand-rolled duplicate of its expected input.
    prune_stale_from_allowlist "$allowlist_path" "$stale2"
    if grep -q "phantom_fixed_pointer" "$allowlist_path"; then
      echo "self-test FAIL: --update did not prune the stale phantom_fixed_pointer row:" >&2
      cat "$allowlist_path" >&2
      ok=0
    elif ! grep -q "dangling_test_missing" "$allowlist_path"; then
      echo "self-test FAIL: --update incorrectly pruned the still-valid dangling_test_missing row:" >&2
      cat "$allowlist_path" >&2
      ok=0
    fi
  fi
  rm -f "$viol2" "$stale2" "$err2" "$checked2" "$shchecked2"

  # --- #8006: the citation total must MOVE when a pointer is added --------
  # The symptom this closes is a total that reads identical across two runs
  # bracketing new `Test:` pointers, which is indistinguishable from "the new
  # files never entered the scan". Nothing asserted the count was a function of
  # the corpus at all, so the #7710 span filter could silently drop a whole
  # citation shape and the number stayed put. Append ONE resolvable pointer to
  # a fixture file, rescan, and require exactly one more resolved citation.
  if [ "$ok" -eq 1 ]; then
    local viol3 stale3 err3 checked3 shchecked3 after_citations
    printf '\n/// Test: `real_test_exists` covers this too.\npub fn count_delta_probe() {}\n' \
      >> "$tmp/crates/fixture/src/lib.rs"
    viol3="$(mktemp "${TMPDIR:-/tmp}/tpself.viol3.XXXXXX")"
    stale3="$(mktemp "${TMPDIR:-/tmp}/tpself.stale3.XXXXXX")"
    err3="$(mktemp "${TMPDIR:-/tmp}/tpself.err3.XXXXXX")"
    checked3="$(mktemp "${TMPDIR:-/tmp}/tpself.checked3.XXXXXX")"
    shchecked3="$(mktemp "${TMPDIR:-/tmp}/tpself.shchecked3.XXXXXX")"
    ( cd "$tmp" && scan "$viol3" "$stale3" "$err3" "$checked3" "$shchecked3" )
    after_citations="$(wc -l < "$checked3" | tr -d ' ')"
    if [ "$after_citations" != "$((base_citations + 1))" ]; then
      echo "self-test FAIL: adding one resolvable Test: pointer moved the citation total from ${base_citations} to ${after_citations}; expected $((base_citations + 1)) (issue #8006)." >&2
      ok=0
    fi
    rm -f "$viol3" "$stale3" "$err3" "$checked3" "$shchecked3"
  fi

  if [ "$ok" -eq 1 ]; then
    echo "check_test_pointers self-test: OK (valid pointer passes, dangling pointer caught, module citations resolve, prose-only/module-ref citations ignored, glob citations resolved by pattern match, brace sets expand per member, an unrecognised brace shape fails closed, parenthetical asides no longer break multi-citation scanning, unterminated backticks fail loudly, prose pointers resolved, untracked test modules define names, shell Test: pointers resolved as file paths, allowlist ratchet suppresses/prunes correctly by (path,name), prose BARE globs are counted and resolved, and the citation total rises by one when a pointer is added)."
    return 0
  fi
  return 1
}

# ===========================================================================
# Entry point
# ===========================================================================
MODE="check"
for arg in "$@"; do
  case "$arg" in
    --update) MODE="update" ;;
    --seed) MODE="seed" ;;
    --self-test) MODE="self-test" ;;
    -h|--help)
      grep '^#' "$SCRIPT_PATH" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "check_test_pointers: unknown argument: $arg" >&2
      echo "usage: check_test_pointers.sh [--update | --seed | --self-test]" >&2
      exit 2
      ;;
  esac
done

if [ "$MODE" = "self-test" ]; then
  run_self_test
  exit $?
fi

REPO_ROOT="$(git -C "$SCRIPT_DIR" rev-parse --show-toplevel)"
bash "$(dirname "${BASH_SOURCE[0]}")/lib/require_full.sh" "$REPO_ROOT" || exit 2 # #14249
cd "$REPO_ROOT"
ALLOWLIST="$REPO_ROOT/.test-pointer-allowlist.tsv"

VIOL="$(mktemp "${TMPDIR:-/tmp}/tpviol.XXXXXX")"
STALE="$(mktemp "${TMPDIR:-/tmp}/tpstale.XXXXXX")"
ERR="$(mktemp "${TMPDIR:-/tmp}/tperr.XXXXXX")"
CHECKED="$(mktemp "${TMPDIR:-/tmp}/tpchecked.XXXXXX")"
SHCHECKED="$(mktemp "${TMPDIR:-/tmp}/tpshchecked.XXXXXX")"
trap 'rm -f "$VIOL" "$STALE" "$ERR" "$CHECKED" "$SHCHECKED"' EXIT

scan "$VIOL" "$STALE" "$ERR" "$CHECKED" "$SHCHECKED"

# #4618: the scan floor. "0 dangling pointers" is the expected steady state, so
# it cannot distinguish a healthy scan from one that resolved no citations at
# all — and this gate's true positives are additionally masked by 920
# grandfathered allowlist rows. CITATIONS_CHECKED is the number that can tell
# them apart. The floor sits far below the current reality and far above zero.
#
# #5529: 200 was 0.74% of the real corpus (~26,874 per the issue; measured
# locally and across five 2026-08-12 CI runs at 24,281-24,325) — a scan that
# resolved barely 200 citations before reporting "0 dangling pointers" would
# have been a catastrophic collapse, not a clean tree, and this floor let it
# through. 5000 sits at ~20% of the measured baseline: comfortably above what
# a collapse to a handful of the workspace's 21 crates would resolve (the
# per-crate average is ~1,150), and comfortably below what legitimate corpus
# shrinkage (crate removal, doc-comment consolidation) could plausibly cost
# in one PR. Matches this repo's house convention for a #4618-style floor —
# see MIN_RS_FILES in check_line_cap.sh, set to ~14% of its tracked-file count.
MIN_CITATIONS=5000
CITATIONS_CHECKED="$(awk 'END{print NR}' "$CHECKED")"
if [ "${CITATIONS_CHECKED:-0}" -lt "$MIN_CITATIONS" ]; then
  echo "FAIL: SCAN FLOOR — only ${CITATIONS_CHECKED} Test: citation(s) were resolved, below the" >&2
  echo "      declared minimum of ${MIN_CITATIONS} (MIN_CITATIONS in scripts/check_test_pointers.sh)." >&2
  echo "      A gate that resolves nothing reports '0 dangling pointers' and cannot" >&2
  echo "      fail; that is a broken scan, not a clean tree (issue #4618)." >&2
  exit 1
fi

# #7439: the shell half gets its own floor, for the same #4618 reason. A shell
# corpus that silently collapses to nothing reports "0 dangling pointers" and
# cannot fail. 60 is ~46% of the 129 shell citations this gate reports on a
# clean tree — above what a collapse to a single directory would resolve, below
# what ordinary consolidation could plausibly cost in one PR.
MIN_SHELL_CITATIONS=60
SHELL_CITATIONS_CHECKED="$(awk 'END{print NR}' "$SHCHECKED")"
if [ "${SHELL_CITATIONS_CHECKED:-0}" -lt "$MIN_SHELL_CITATIONS" ]; then
  echo "FAIL: SCAN FLOOR — only ${SHELL_CITATIONS_CHECKED} shell Test: citation(s) were resolved," >&2
  echo "      below the declared minimum of ${MIN_SHELL_CITATIONS} (MIN_SHELL_CITATIONS in" >&2
  echo "      scripts/check_test_pointers.sh). A gate that resolves nothing cannot fail;" >&2
  echo "      that is a broken scan, not a clean tree (issues #4618, #7439)." >&2
  exit 1
fi

# Parse errors (unterminated backtick/parenthetical — see SCAN_AWK)
# are a hard, unconditional, non-allowlistable failure in EVERY mode,
# including --seed and --update: issue #3581 exists because "the parser
# couldn't interpret this so it quietly produced nothing" was allowed to
# read as success. Fail loudly here before any mode-specific logic runs.
if [ -s "$ERR" ]; then
  while IFS=$'\t' read -r p l m; do
    [ -n "$p" ] || continue
    echo "FAIL: ${p}:${l}: Test: annotation could not be parsed — ${m}. Fix the doc comment; this is never allowlist-suppressible." >&2
  done < "$ERR"
  echo "test-pointers: $(wc -l < "$ERR" | tr -d ' ') unparseable Test: annotation(s) — FAILED." >&2
  exit 1
fi

if [ "$MODE" = "seed" ]; then
  # Bulk-grandfather every CURRENT dangling pointer (mirrors
  # check_line_cap.sh --seed: the one-time bootstrap for an existing
  # codebase that has never been mechanically checked before). Never used
  # for ordinary maintenance — new dangling pointers introduced after the
  # gate lands must be fixed, not seeded. Refuses to run if the allowlist
  # already has grandfathered rows, to avoid accidentally re-seeding over
  # hand-curated entries; use --update to prune, or edit the TSV directly.
  existing_rows=0
  if [ -f "$ALLOWLIST" ]; then
    existing_rows="$(awk -F'\t' '$0 !~ /^#/ && NF>=2' "$ALLOWLIST" | wc -l | tr -d ' ')"
  fi
  if [ "${existing_rows:-0}" -gt 0 ]; then
    echo "check_test_pointers --seed: refusing — $ALLOWLIST already has ${existing_rows} row(s). Remove it first (or edit by hand) if you really intend to re-seed." >&2
    exit 1
  fi
  {
    echo "# .test-pointer-allowlist.tsv — grandfathered dangling Test: doc-comment"
    echo "# pointers (issue #2458)."
    echo "# Format: <relative/path><TAB><cited-test-name>  (one row per grandfathered"
    echo "# dangling pointer). Keyed on (path, name) — NOT line number: a repeated"
    echo "# citation of the same name at several lines in one file collapses to a"
    echo "# single row, and unrelated edits that shift line numbers above a row never"
    echo "# spuriously fail the gate (see scan()'s doc comment in the script)."
    echo "# A row is grandfathered ONLY when fixing it genuinely requires writing a"
    echo "# new test first — prefer fixing the doc comment (correct the name, or drop"
    echo "# the reference) over adding an entry here."
    echo "# Ratchet: entries may only be REMOVED once the pointer is fixed (or the"
    echo "# named test is written); the gate FAILS on any entry that is no longer"
    echo "# dangling, forcing prompt removal. Prune with: scripts/check_test_pointers.sh --update"
    echo "#"
    echo "# Seeded $(date -u +%Y-%m-%d) by --seed: first-ever run of this gate found"
    echo "# this many pre-existing dangling pointers across a workspace where the"
    echo "# Test: convention was never mechanically checked before. New pointers"
    echo "# introduced from this point on are NOT grandfathered — fix them for real."
    awk -F'\t' '{print $1"\t"$3}' "$VIOL" | sort -u
  } > "$ALLOWLIST"
  seeded="$(awk -F'\t' '{print $1"\t"$3}' "$VIOL" | sort -u | wc -l | tr -d ' ')"
  echo "check_test_pointers --seed: wrote $ALLOWLIST with ${seeded} grandfathered row(s)."
  exit 0
fi

if [ "$MODE" = "update" ]; then
  if [ ! -f "$ALLOWLIST" ] || [ ! -s "$STALE" ]; then
    echo "check_test_pointers --update: no stale allowlist entries to prune."
    exit 0
  fi
  prune_stale_from_allowlist "$ALLOWLIST" "$STALE"
  pruned="$(wc -l < "$STALE" | tr -d ' ')"
  echo "check_test_pointers --update: pruned ${pruned} stale entr$([ "$pruned" = "1" ] && echo y || echo ies) from $ALLOWLIST."
  exit 0
fi

# ----- check mode -----
violations=0
if [ -s "$VIOL" ]; then
  while IFS=$'\t' read -r p l n c k; do
    [ -n "$p" ] || continue
    if [ "$k" = "prose" ]; then
      # #7710: a prose citation resolves against any identifier, so say so.
      echo "FAIL: ${p}:${l}: Test: prose pointer cites \`${n}\` — no identifier \`${n}\` appears in the non-comment code of crate \`${c}\`." >&2
    elif [ "$k" = "shell" ]; then
      # #7439: a shell pointer cites a FILE, so say which lookups were tried.
      echo "FAIL: ${p}:${l}: Test: pointer cites \`${n}\` — no such file (looked repo-relative, under \`${c}/\`, and by basename)." >&2
    else
      echo "FAIL: ${p}:${l}: Test: pointer cites \`${n}\` — no \`fn ${n}(\` or \`mod ${n}\` found in crate \`${c}\`." >&2
    fi
    violations=$((violations + 1))
  done < "$VIOL"
fi

stale=0
if [ -s "$STALE" ]; then
  while IFS=$'\t' read -r p n; do
    [ -n "$p" ] || continue
    echo "FAIL: ${p}: \`${n}\` is allowlisted in .test-pointer-allowlist.tsv but is no longer dangling anywhere in this file — remove its entry (run --update)." >&2
    stale=$((stale + 1))
  done < "$STALE"
fi

total=$((violations + stale))
if [ "$total" -gt 0 ]; then
  echo "test-pointers: ${violations} dangling pointer(s), ${stale} stale allowlist entr$([ "$stale" = "1" ] && echo y || echo ies) — FAILED." >&2
  exit 1
fi

echo "test-pointers: resolved ${CITATIONS_CHECKED} Rust (floor ${MIN_CITATIONS}) and ${SHELL_CITATIONS_CHECKED} shell (floor ${MIN_SHELL_CITATIONS}) Test: citation(s) — 0 dangling pointers — OK."
exit 0
