#!/usr/bin/env bash
#
# select-test-crates_selftest.sh — regression fixtures for
#   scripts/select-test-crates.sh (#7753).
#
# Why: a selector whose only failure mode is "answer everything" is never
#   noticed as broken; the cases that matter are the ones that narrow the
#   output, and the ones that prove a broken `cargo metadata` still fails open
#   rather than printing nothing.
#
# What: builds a throwaway Cargo workspace with a known dependency shape —
#   isolated (no edges in or out), leaf <- mid <- top (two-hop transitive
#   chain), top -(dev)-> devonly, and base <- consumer1 <- consumer2 (a
#   two-hop REVERSE chain, the shape the selector exists to compute) — and
#   asserts the crate set `select-test-crates.sh --files ...` prints for each
#   case. A fixture rather than this repo's live graph, so an unrelated PR
#   that adds a dependency edge cannot turn these cases red. A second fixture
#   covers the scripts/** and .github/** rules (#7777 ruling). A short LIVE
#   section follows, checking this repo's own trusty-common override and its
#   real scripts/** literal edges.
#
# Usage: bash scripts/select-test-crates_selftest.sh
# Exit: 0 when every case matches; 1 otherwise, printing both sides of each
#   mismatch.

set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SCRIPT="${REPO_ROOT}/scripts/select-test-crates.sh"

FAILURES=0
CASES=0

fail() {
  FAILURES=$((FAILURES + 1))
  echo "  FAIL: $*"
}

# assert_eq <label> <expected> <actual>
assert_eq() {
  CASES=$((CASES + 1))
  if [ "$2" = "$3" ]; then
    printf '  ok   %-62s -> %s\n' "$1" "$(printf '%s' "$3" | tr '\n' ',')"
  else
    fail "$1: expected '$2', got '$3'"
  fi
}

WORK="$(mktemp -d)" || exit 1
trap 'rm -rf "${WORK}"' EXIT
# Edited copies of the selector run from ${WORK}, and each needs the rule (#14249).
mkdir "${WORK}/lib" && cp "${REPO_ROOT}/scripts/lib/require_full.sh" "${WORK}/lib/" || exit 1

FIXTURE="${WORK}/fixture"
STUB_DIR="${WORK}/stub"
mkdir -p "${STUB_DIR}"

# ---------------------------------------------------------------------------
# Fixture workspace
#
#   isolated                      no edges in or out — the true "leaf" case
#   leaf <── mid <── top           normal deps, one transitive hop
#   top ──(dev)──> devonly         dev-dependencies count as edges (#7753,
#                                  same rationale as ci-crate-relevance.sh)
#   base <── consumer1 <── consumer2   two-hop REVERSE chain: changing base
#                                  must select consumer2 even though it only
#                                  depends on consumer1, never on base
# ---------------------------------------------------------------------------
new_crate() {
  local dir="$1" name="$2"
  mkdir -p "${FIXTURE}/${dir}/src"
  : >"${FIXTURE}/${dir}/src/lib.rs"
  {
    echo '[package]'
    echo "name = \"${name}\""
    echo 'version = "0.1.0"'
    echo 'edition = "2021"'
  } >"${FIXTURE}/${dir}/Cargo.toml"
}

mkdir -p "${FIXTURE}"
{
  echo '[workspace]'
  echo 'resolver = "2"'
  echo 'members = ["crates/*"]'
} >"${FIXTURE}/Cargo.toml"

new_crate crates/isolated isolated
new_crate crates/leaf leaf
new_crate crates/mid mid
new_crate crates/top top
new_crate crates/devonly devonly
new_crate crates/base base
new_crate crates/consumer1 consumer1
new_crate crates/consumer2 consumer2

{
  echo ''
  echo '[dependencies]'
  echo 'leaf = { path = "../leaf" }'
} >>"${FIXTURE}/crates/mid/Cargo.toml"

{
  echo ''
  echo '[dependencies]'
  echo 'mid = { path = "../mid" }'
  echo ''
  echo '[dev-dependencies]'
  echo 'devonly = { path = "../devonly" }'
} >>"${FIXTURE}/crates/top/Cargo.toml"

{
  echo ''
  echo '[dependencies]'
  echo 'base = { path = "../base" }'
} >>"${FIXTURE}/crates/consumer1/Cargo.toml"

{
  echo ''
  echo '[dependencies]'
  echo 'consumer1 = { path = "../consumer1" }'
} >>"${FIXTURE}/crates/consumer2/Cargo.toml"

# A git repo so fallback_all_crates' `git rev-parse --show-toplevel` resolves
# inside the fixture (same as a real checkout whose cargo binary is broken),
# and so --staged mode has an index to diff against. No commit yet — the
# baseline commit happens after the --files-mode cases below, so any
# Cargo.lock those `cargo metadata` calls write lands in that commit rather
# than showing up as a stray untracked file for the --staged case.
(cd "${FIXTURE}" && git init -q . >/dev/null 2>&1)
(cd "${FIXTURE}" && git config user.email selftest@example.invalid >/dev/null 2>&1)
(cd "${FIXTURE}" && git config user.name selftest >/dev/null 2>&1)

ALL_EIGHT="base
consumer1
consumer2
devonly
isolated
leaf
mid
top"

# run <path>... — select-test-crates.sh --files <path>..., from the fixture.
run() {
  (cd "${FIXTURE}" && bash "${SCRIPT}" --files "$@" 2>/dev/null)
}

echo "fixture: leaf-crate change (no dependents) prints only itself"
assert_eq "isolated changes" \
  "isolated" "$(run crates/isolated/src/lib.rs)"

echo "fixture: forward closure — a dependency's change selects its dependents"
assert_eq "leaf changes -> leaf, mid, top (transitive)" \
  "leaf
mid
top" "$(run crates/leaf/src/lib.rs)"
assert_eq "mid changes -> mid, top (direct)" \
  "mid
top" "$(run crates/mid/src/lib.rs)"
assert_eq "devonly changes -> devonly, top (dev-dependency edge)" \
  "devonly
top" "$(run crates/devonly/src/lib.rs)"

echo "fixture: a base crate's change selects its full reverse closure"
assert_eq "base changes -> base, consumer1, consumer2 (two-hop reverse)" \
  "base
consumer1
consumer2" "$(run crates/base/src/lib.rs)"

echo "fixture: non-crate inputs"
assert_eq "docs-only change prints nothing" \
  "" "$(run docs/some-page.md)"
assert_eq "root-level *.md prints nothing" \
  "" "$(run README.md)"
assert_eq "Cargo.lock prints all crates" \
  "${ALL_EIGHT}" "$(run Cargo.lock)"
assert_eq "deny.toml prints all crates" \
  "${ALL_EIGHT}" "$(run deny.toml)"
# #7777 ruling (c): was "scripts/** prints all crates".
assert_eq "an unreferenced scripts/** path prints nothing" \
  "" "$(run scripts/some-gate.sh)"

# #14240: a path no rule knows holds the selection. hold_case <label> <paths
# to be named, space-separated> <selector args>... runs in HOLD_DIR.
echo "fixture: an unclassified path holds the selection (#14240)"
HOLD_EXIT=10
HOLD_DIR="${FIXTURE}"
HOLD_ERR="${WORK}/hold.stderr"
HOLD_SCRIPT="${SCRIPT}"
hold_case() {
  local label="$1" named="$2" out rc
  shift 2
  out="$(cd "${HOLD_DIR}" && bash "${HOLD_SCRIPT}" "$@" 2>"${HOLD_ERR}")"
  rc=$?
  assert_eq "${label} -> hold, no crate" "exit ${HOLD_EXIT}, stdout ''" "exit ${rc}, stdout '${out}'"
  assert_eq "${label}: every path is named, and no other" "${named}" \
    "$(sed -n 's/^select-test-crates: unclassified path: //p' "${HOLD_ERR}" | sort | paste -s -d ' ' -)"
  assert_eq "${label}: stderr gives the next step" "1" \
    "$(grep -c 'HOLD: .*scripts/select-test-crates\.sh.*scripts/select-test-crates_selftest\.sh' "${HOLD_ERR}")"
}
hold_case "an unknown path" "some/unclassified/path.rs" --files some/unclassified/path.rs
hold_case "four unknown paths" "a/b new.txt q/r z/y" --files a/b z/y new.txt q/r
hold_case "an unknown path after a crate's file" "odd/x" --files crates/leaf/src/lib.rs odd/x
hold_case "an unknown path before a crate's file" "odd/x" --files odd/x crates/leaf/src/lib.rs
hold_case "an unknown path beside a docs file" "odd/x" --files docs/a.md odd/x
hold_case "an unknown path beside a path that selects ALL" "odd/x" --files Cargo.toml odd/x Cargo.lock
hold_case "an unknown path beside the canary, which fails open here" "odd/x" \
  --files .github/workflows/ci.yml odd/x
hold_case "an unknown path with --cargo-args" "odd/x" --cargo-args --files odd/x crates/leaf/src/lib.rs
hold_case "a directory under crates/ that is no member" "crates/nobody/src/lib.rs" \
  --files crates/nobody/src/lib.rs

echo "fixture: a broken cargo prints all crates and exits 0"
cat >"${STUB_DIR}/cargo" <<'EOF'
#!/usr/bin/env bash
exit 7
EOF
chmod +x "${STUB_DIR}/cargo"
broken_out="$(cd "${FIXTURE}" && PATH="${STUB_DIR}:${PATH}" bash "${SCRIPT}" --files crates/isolated/src/lib.rs 2>/dev/null)"
broken_exit=$?
assert_eq "broken cargo metadata -> all crates" "${ALL_EIGHT}" "${broken_out}"
assert_eq "broken cargo metadata -> exit 0" "0" "${broken_exit}"
assert_eq "broken cargo metadata: no path can be classified -> all crates" "${ALL_EIGHT}" \
  "$(cd "${FIXTURE}" && PATH="${STUB_DIR}:${PATH}" bash "${SCRIPT}" --files odd/x 2>/dev/null)"

# --classify-only: what a docs-only PR pays. It holds an unclassified path,
# prints no crate, and never needs the dependency graph.
echo "fixture: --classify-only checks the paths and selects nothing (#14240)"
hold_case "--classify-only: a README in a directory that is no member" "crates/nobody/README.md" \
  --classify-only --files docs/a.md crates/nobody/README.md crates/leaf/README.md
classify() { # <PATH prefix> <selector args>... — exit code and stdout
  local out path="$1"
  shift
  out="$(cd "${FIXTURE}" && PATH="${path}${PATH}" bash "${SCRIPT}" --classify-only "$@" 2>/dev/null)"
  echo "exit $?, stdout '${out}'"
}
NO_GRAPH="${WORK}/no-graph"
mkdir -p "${NO_GRAPH}"
printf '#!/usr/bin/env bash\ncase " $* " in *" --no-deps "*) exec "%s" "$@" ;; esac\ntouch "%s"\nexit 7\n' \
  "$(command -v cargo)" "${WORK}/graph-read" >"${NO_GRAPH}/cargo"
chmod +x "${NO_GRAPH}/cargo"
assert_eq "--classify-only: known paths -> no crate, exit 0" "exit 0, stdout ''" \
  "$(classify "${NO_GRAPH}:" --files docs/a.md crates/leaf/README.md crates/mid/changelog.d/1.md)"
assert_eq "--classify-only: the dependency graph is not read" "no" \
  "$([ -e "${WORK}/graph-read" ] && echo yes || echo no)"
# No answer is no pass, and there is no crate list to fall back to.
assert_eq "--classify-only: a broken cargo -> exit 3, no crate" "exit 3, stdout ''" \
  "$(classify "${STUB_DIR}:" --files docs/a.md)"
assert_eq "--classify-only: an empty range -> exit 3, no crate" "exit 3, stdout ''" "$(classify "" --range "")"

echo "fixture: --cargo-args mode"
assert_eq "isolated --cargo-args -> -p isolated" \
  "-p isolated" "$(cd "${FIXTURE}" && bash "${SCRIPT}" --files crates/isolated/src/lib.rs --cargo-args 2>/dev/null)"

# #7777 review round 3: before the first commit HEAD is unborn, so --staged
# has no diff base and fails open. The exclude list hides every root input and
# crate so the untracked set is one docs file, which alone would select nothing.
echo "fixture: --staged before the first commit fails open"
printf '/*\n!/docs/\n' >"${FIXTURE}/.git/info/exclude"
mkdir -p "${FIXTURE}/docs" && echo probe >"${FIXTURE}/docs/staged-probe.md"
assert_eq "--staged with an unborn HEAD (docs-only untracked set) -> all crates" \
  "${ALL_EIGHT}" "$(cd "${FIXTURE}" && bash "${SCRIPT}" --staged 2>/dev/null)"
rm -rf "${FIXTURE}/docs"
: >"${FIXTURE}/.git/info/exclude"

echo "fixture: --staged mode sees an untracked file"
(cd "${FIXTURE}" && git add -A >/dev/null 2>&1 && git commit -qm base >/dev/null 2>&1)
(cd "${FIXTURE}" && mkdir -p crates/top/src && echo 'pub fn y() {}' >crates/top/src/extra.rs)
staged_out="$(cd "${FIXTURE}" && bash "${SCRIPT}" --staged 2>/dev/null)"
assert_eq "untracked crates/top/src/extra.rs -> top (--staged sees untracked too)" \
  "top" "${staged_out}"
mkdir -p "${FIXTURE}/odd" && echo x >"${FIXTURE}/odd/untracked"
hold_case "--staged: an untracked unknown path beside a crate's file" "odd/untracked" --staged
rm -rf "${FIXTURE}/odd"
rm -f "${FIXTURE}/crates/top/src/extra.rs"

echo "fixture: empty change set fails open"
empty_out="$(cd "${FIXTURE}" && bash "${SCRIPT}" --files 2>/dev/null)"
assert_eq "--files with no paths -> all crates" "${ALL_EIGHT}" "${empty_out}"

# ---------------------------------------------------------------------------
# --range mode (#7777 review, finding 4): the original selftest never drove
# `--range` at all, which is exactly where the missing-value infinite loop
# lived (finding 1) — a coverage gap, not a broken assertion mechanism.
# BASE_SHA is the "base" commit made for the --staged case above; a second
# commit here gives --range a real two-commit diff to resolve.
# ---------------------------------------------------------------------------
echo "fixture: --range mode"

BASE_SHA="$(cd "${FIXTURE}" && git rev-parse HEAD)"
(cd "${FIXTURE}" && echo 'pub fn changed() {}' >>crates/mid/src/lib.rs)
(cd "${FIXTURE}" && git add crates/mid/src/lib.rs >/dev/null 2>&1 && git commit -qm "range fixture: touch mid" >/dev/null 2>&1)
RANGE_SHA="$(cd "${FIXTURE}" && git rev-parse HEAD)"

assert_eq "--range <base>..<head> touching mid -> mid, top (same closure as --files)" \
  "mid
top" "$(cd "${FIXTURE}" && bash "${SCRIPT}" --range "${BASE_SHA}..${RANGE_SHA}" 2>/dev/null)"

# Bounded-time: at 7e4efe7f3 (pre-fix, #7777 review round 1) a bare trailing
# `--range` (no value) spins forever at ~100% CPU instead of failing open
# (finding 1) — `timeout` turns that hang into a bounded, assertable
# failure instead of stalling this whole selftest run.
range_missing_out="$(cd "${FIXTURE}" && timeout 8 bash "${SCRIPT}" --range 2>/dev/null)"
range_missing_exit=$?
assert_eq "--range with no value terminates promptly (not a 124 timeout)" \
  "0" "${range_missing_exit}"
assert_eq "--range with no value fails open -> all crates, never nothing" \
  "${ALL_EIGHT}" "${range_missing_out}"

# #7777 review round 2: ci.yml passes `--range ""` when merge-base fails.
assert_eq "--range \"\" (explicit empty string) fails open -> all crates" \
  "${ALL_EIGHT}" "$(cd "${FIXTURE}" && bash "${SCRIPT}" --range "" 2>/dev/null)"

assert_eq "--range with an unresolvable ref fails open -> all crates" \
  "${ALL_EIGHT}" "$(cd "${FIXTURE}" && bash "${SCRIPT}" --range 'no-such-ref..also-fake' 2>/dev/null)"

# #7777 review round 2, MEDIUM: `--range` must not swallow the next
# recognized flag as its value — `--range --cargo-args` used to silently
# take "--cargo-args" as RANGE_SPEC, the resulting git diff failed, and the
# script fell open in the WRONG output format (plain names, not `-p a -p b`)
# instead of respecting the caller's `--cargo-args` request.
assert_eq "--range --cargo-args does not swallow --cargo-args as the range value" \
  "-p base -p consumer1 -p consumer2 -p devonly -p isolated -p leaf -p mid -p top" \
  "$(cd "${FIXTURE}" && bash "${SCRIPT}" --range --cargo-args 2>/dev/null)"

# ---------------------------------------------------------------------------
# #14240: both sides of a delete and of a rename are classified, and a rule
# for a path that is gone releases the hold.
# ---------------------------------------------------------------------------
echo "fixture: deleted and renamed unclassified paths (#14240)"
hr() { (cd "${FIXTURE}" && "$@") >/dev/null 2>&1; }
hr mkdir -p old
hr bash -c 'echo 1 >old/a; echo 2 >old/b; echo // >crates/leaf/src/extra.rs; git add -A; git commit -qm old'
HR_BASE="$(cd "${FIXTURE}" && git rev-parse HEAD)"
hr git rm -q old/a
hr git commit -qm delete
hold_case "a deleted unknown path" "old/a" --range "${HR_BASE}..HEAD"
hr git reset -q --hard "${HR_BASE}"
hr git mv old/a crates/leaf/src/a
hr git commit -qm out
hold_case "a rename out of an unknown directory" "old/a" --range "${HR_BASE}..HEAD"
hr git reset -q --hard "${HR_BASE}"
hr git mv crates/leaf/src/extra.rs old/extra.rs
hr git commit -qm in
hold_case "a rename into an unknown directory" "old/extra.rs" --range "${HR_BASE}..HEAD"
hr git reset -q --hard "${HR_BASE}"
hr git mv old new
hr git commit -qm both
hold_case "a renamed unknown directory" "new/a new/b old/a old/b" --range "${HR_BASE}..HEAD"
# The way out for a path that is gone: rules match names, not files.
sed 's#^    docs/\* | website/\*)$#    docs/* | website/* | old/* | new/*)#' "${SCRIPT}" >"${WORK}/with-rule.sh"
assert_eq "a rule for the former directory releases the hold" "exit 0, stdout ''" \
  "$(out="$(cd "${FIXTURE}" && bash "${WORK}/with-rule.sh" --range "${HR_BASE}..HEAD" 2>/dev/null)"; echo "exit $?, stdout '${out}'")"
hr git reset -q --hard "${HR_BASE}"
# A crate removed, its changelog left behind, then the leftover removed too.
# The leftover directory matches the member glob `crates/*`, so cargo cannot
# read the workspace at all; the path must be named all the same.
hr bash -c 'echo log >crates/isolated/CHANGELOG.md; git add -A; git commit -qm log'
hr git rm -q crates/isolated/Cargo.toml crates/isolated/src/lib.rs
hr git commit -qm "remove the crate"
LEFT_BASE="$(cd "${FIXTURE}" && git rev-parse HEAD)"
hr bash -c 'echo more >>crates/isolated/CHANGELOG.md; git commit -qam edit'
hold_case "a leftover changelog of a removed crate" "crates/isolated/CHANGELOG.md" \
  --classify-only --range "${LEFT_BASE}..HEAD"
hold_case "a leftover changelog, full selection" "crates/isolated/CHANGELOG.md" --range "${LEFT_BASE}..HEAD"
hold_case "a leftover changelog, tracked paths" "crates/isolated/CHANGELOG.md" --check-tracked
assert_eq "a leftover elsewhere does not hold other paths: cargo is broken -> no answer" "exit 3, stdout ''" \
  "$(classify "" --files crates/leaf/README.md)"
hr bash -c 'echo "exclude = [\"crates/isolated\"]" >>Cargo.toml'
hold_case "a leftover changelog, its directory excluded" "crates/isolated/CHANGELOG.md" \
  --classify-only --range "${LEFT_BASE}..HEAD"
sed 's#^    docs/\* | website/\*)$#    docs/* | website/* | crates/isolated/*)#' "${SCRIPT}" >"${WORK}/with-rule.sh"
left_rule() { out="$(cd "${FIXTURE}" && bash "${WORK}/with-rule.sh" --classify-only --range "${LEFT_BASE}..HEAD" 2>/dev/null)"; echo "exit $?, stdout '${out}'"; }
assert_eq "excluded, a rule for the removed crate releases its leftover" "exit 0, stdout ''" "$(left_rule)"
hr git checkout -q -- Cargo.toml
hr git rm -q crates/isolated/CHANGELOG.md
hr git commit -qm "remove the leftover"
hold_case "a deleted leftover of a removed crate" "crates/isolated/CHANGELOG.md" \
  --classify-only --range "${LEFT_BASE}..HEAD"
assert_eq "deleted, a rule for the removed crate releases its leftover" "exit 0, stdout ''" "$(left_rule)"
hr git reset -q --hard "${RANGE_SHA}"

# ---------------------------------------------------------------------------
# nested workspace member reached through an early fail-open (#7777 review
# round 2, HIGH finding 1): `fail_open()` used to skip straight to
# `fallback_all_crates()`'s shallow, one-level `crates/*/Cargo.toml` scan
# whenever ALL_CRATES was not already populated — true for most fail-open
# triggers, including `--files` with no paths, since that fires in step 1,
# before `cargo metadata` has ever run. That shallow scan cannot see a
# member nested inside another crate's directory (this repo's own
# `trusty-agents-ui`, `trusty-audit-ui` — see the root Cargo.toml's
# `members` list). A separate, minimal workspace pins the shape without
# touching the shared 8-crate FIXTURE above.
# ---------------------------------------------------------------------------
echo "fixture: a nested workspace member survives an early fail-open"

NESTED="${WORK}/nested"
mkdir -p "${NESTED}/crates/alpha/src" "${NESTED}/crates/alpha/ui/src-tauri/src"
: >"${NESTED}/crates/alpha/src/lib.rs"
: >"${NESTED}/crates/alpha/ui/src-tauri/src/lib.rs"
{
  echo '[package]'
  echo 'name = "alpha"'
  echo 'version = "0.1.0"'
  echo 'edition = "2021"'
} >"${NESTED}/crates/alpha/Cargo.toml"
{
  echo '[package]'
  echo 'name = "alpha-ui"'
  echo 'version = "0.1.0"'
  echo 'edition = "2021"'
} >"${NESTED}/crates/alpha/ui/src-tauri/Cargo.toml"
{
  echo '[workspace]'
  echo 'resolver = "2"'
  echo 'members = ["crates/*", "crates/alpha/ui/src-tauri"]'
} >"${NESTED}/Cargo.toml"

nested_out="$(cd "${NESTED}" && bash "${SCRIPT}" --files 2>/dev/null)"
assert_eq "fail-open before cargo metadata has run still finds a nested member" \
  "alpha
alpha-ui" "${nested_out}"

# ---------------------------------------------------------------------------
# scripts/** and .github/** (#7777 owner ruling 2026-09-23). Its own
# workspace, named after the real crates the ruling cites, so the canary set
# and the UI-crate relevance list resolve without an override:
#
#   trusty-mpm        src names "scripts/check_changelog_fragment.sh" in code
#                     and "scripts/unrelated.sh" only in comments
#   trusty-search     build.rs names "scripts/check-ui-bundle-freshness.sh"
#   trusty-console    build.rs names "../../scripts/check-ui-bundle-freshness.sh"
#   search-consumer   depends on trusty-search — rule 4 must NOT select it
#   bystander         test fixture strings "scripts/go.sh", "scripts/ingest.sh"
#                     — neither file exists; src/paths.rs names dot.sh, fmt.sh,
#                     up.sh and abs.sh through `./`, `{r}/`, `../` and `/abs/`
#                     prefixes, mine.sh only as "myscripts/mine.sh", and
#                     include_str!s h.sh (deleted / renamed in a --range copy)
#   trusty-code-gui    the one Tauri UI crate ci-crate-relevance.sh is asked about
#   scripts/sign.sh   contains `codesign`; scripts/sub/sign.sh and
#                     scripts/sign.txt do too but sit outside the scan's scope
# ---------------------------------------------------------------------------
echo "fixture: scripts/** and .github/** selection rules (#7777 ruling)"

SR="${WORK}/scriptref"
sr_crate() {
  local name="$1"
  mkdir -p "${SR}/crates/${name}/src"
  : >"${SR}/crates/${name}/src/lib.rs"
  printf '[package]\nname = "%s"\nversion = "0.1.0"\nedition = "2021"\n' "$name" >"${SR}/crates/${name}/Cargo.toml"
}
mkdir -p "${SR}/scripts" "${SR}/.github/workflows"
printf '[workspace]\nresolver = "2"\nmembers = ["crates/*"]\n' >"${SR}/Cargo.toml"
for c in trusty-common trusty-mpm trusty-search trusty-console search-consumer bystander trusty-code-gui; do
  sr_crate "$c"
done
printf '\n[dependencies]\ntrusty-search = { path = "../trusty-search" }\n' >>"${SR}/crates/search-consumer/Cargo.toml"
cat >"${SR}/crates/trusty-mpm/src/lib.rs" <<'EOF'
// Runs scripts/unrelated.sh? No: this comment must not count.
/// Nor does this doc line naming "scripts/unrelated.sh".
pub fn gate(root: &std::path::Path) -> std::path::PathBuf {
    root.join("scripts/check_changelog_fragment.sh")
}
EOF
cat >"${SR}/crates/trusty-search/build.rs" <<'EOF'
fn main() {
    let _ = std::path::Path::new(".").join("scripts/check-ui-bundle-freshness.sh");
}
EOF
cat >"${SR}/crates/trusty-console/build.rs" <<'EOF'
fn main() {
    let _ = std::path::Path::new("../../scripts/check-ui-bundle-freshness.sh");
}
EOF
mkdir -p "${SR}/crates/bystander/tests"
cat >"${SR}/crates/bystander/tests/fixtures.rs" <<'EOF'
#[test]
fn fixture_strings() {
    assert_ne!("scripts/go.sh", "scripts/ingest.sh");
}
EOF
cat >"${SR}/crates/bystander/src/paths.rs" <<'EOF'
pub const HOOK: &str = include_str!("../../../scripts/h.sh");
pub fn paths(r: &str) -> [String; 5] {
    [
        "./scripts/dot.sh".to_string(),
        format!("{r}/scripts/fmt.sh"),
        "../scripts/up.sh".to_string(),
        "/abs/scripts/abs.sh".to_string(),
        "myscripts/mine.sh".to_string(),
    ]
}
EOF
for f in scripts/check_changelog_fragment.sh scripts/check-ui-bundle-freshness.sh scripts/unrelated.sh \
  scripts/dot.sh scripts/fmt.sh scripts/up.sh scripts/abs.sh scripts/mine.sh scripts/h.sh \
  .github/workflows/ci.yml .github/workflows/other.yml; do
  echo '# fixture' >"${SR}/${f}"
done
# Codesign rule: in scope only as scripts/<name>.sh, like trusty-common's scan.
mkdir -p "${SR}/scripts/sub"
echo 'codesign --force --sign - "$APP"' >"${SR}/scripts/sign.sh"
echo 'codesign --force --sign - "$APP"' >"${SR}/scripts/sub/sign.sh"
echo 'codesign --force --sign - "$APP"' >"${SR}/scripts/sign.txt"
echo 'echo "no signing here"' >"${SR}/scripts/nosign.sh"
# #12648: launchd label scan scope — a Makefile, *.sh, *.plist or *.yml outside
# a skipped directory, naming a com.trusty. / com.bobmatnyc. token.
mkdir -p "${SR}/crates/bystander/macos" "${SR}/docs"
# The label prefixes are joined at runtime: the trusty-common launchd scan reads this
# script too, and a literal stray label here would trip it.
LBL_T="com"".trusty."
LBL_B="com"".bobmatnyc."
echo "launchctl bootstrap gui/501 ${LBL_T}stray-fixture" >"${SR}/scripts/label.sh"
echo "launchctl bootstrap gui/501 ${LBL_T}stray-fixture" >"${SR}/scripts/label.txt"
echo "label: ${LBL_B}stray-fixture" >"${SR}/.github/workflows/label.yml"
printf "install:\n\tlaunchctl bootstrap gui/501 %sstray-fixture\n" "${LBL_T}" >"${SR}/crates/bystander/Makefile"
echo "<key>Label</key><string>${LBL_T}stray-fixture</string>" >"${SR}/crates/bystander/macos/agent.plist"
echo "launchctl bootstrap gui/501 ${LBL_T}stray-fixture" >"${SR}/crates/bystander/tests/label.sh"
echo "label: ${LBL_T}stray-fixture" >"${SR}/docs/label.yml"
(cd "${SR}" && git init -q . && git config user.email selftest@example.invalid &&
  git config user.name selftest && git add -A && git commit -qm base) >/dev/null 2>&1

sr_run() { (cd "${SR}" && bash "${SCRIPT}" --files "$@" 2>/dev/null); }

assert_eq "ci.yml-only diff -> canary + the one relevant UI crate" \
  "trusty-code-gui
trusty-common
trusty-mpm" "$(sr_run .github/workflows/ci.yml)"
assert_eq "select-test-crates.sh diff -> canary only (UI crate inert)" \
  "trusty-common
trusty-mpm" "$(sr_run scripts/select-test-crates.sh)"
assert_eq "check_changelog_fragment.sh -> trusty-mpm only" \
  "trusty-mpm" "$(sr_run scripts/check_changelog_fragment.sh)"
assert_eq "check-ui-bundle-freshness.sh -> trusty-console + trusty-search" \
  "trusty-console
trusty-search" "$(sr_run scripts/check-ui-bundle-freshness.sh)"
assert_eq "a script named only in comments -> nothing" \
  "" "$(sr_run scripts/unrelated.sh)"
assert_eq "an unreferenced .github/** file -> nothing" \
  "" "$(sr_run .github/workflows/other.yml)"
assert_eq "fixture-shaped literal with no file on disk -> nothing" \
  "" "$(sr_run scripts/ingest.sh)"
assert_eq "crate change + fixture-shaped nonexistent path -> nothing extra" \
  "trusty-code-gui" "$(sr_run crates/trusty-code-gui/src/lib.rs scripts/go.sh)"

# #7777 review round 2: a `/` before the path is a boundary; a name byte is not.
assert_eq "path form \"./scripts/dot.sh\" -> bystander" \
  "bystander" "$(sr_run scripts/dot.sh)"
assert_eq "path form format!(\"{r}/scripts/fmt.sh\") -> bystander" \
  "bystander" "$(sr_run scripts/fmt.sh)"
assert_eq "path form \"../scripts/up.sh\" -> bystander" \
  "bystander" "$(sr_run scripts/up.sh)"
assert_eq "path form \"/abs/scripts/abs.sh\" -> bystander" \
  "bystander" "$(sr_run scripts/abs.sh)"
assert_eq "\"myscripts/mine.sh\" does not name scripts/mine.sh -> nothing" \
  "" "$(sr_run scripts/mine.sh)"

# #7777 ruling 2026-09-23 23:17Z: a scripts/*.sh containing `codesign` is in
# trusty-common's codesign_scripts scan, so it selects trusty-common. Same
# scope as that scan: no subdirectory, extension exactly `sh`.
assert_eq "codesign: scripts/sign.sh containing codesign -> trusty-common" \
  "trusty-common" "$(sr_run scripts/sign.sh)"
assert_eq "codesign: scripts/nosign.sh without codesign -> nothing" \
  "" "$(sr_run scripts/nosign.sh)"
assert_eq "codesign: scripts/sub/sign.sh (subdirectory) -> nothing" \
  "" "$(sr_run scripts/sub/sign.sh)"
assert_eq "codesign: scripts/sign.txt (not .sh) -> nothing" \
  "" "$(sr_run scripts/sign.txt)"
SR_NOCOMMON="${WORK}/scriptref-nocommon"
cp -R "${SR}" "${SR_NOCOMMON}" && rm -rf "${SR_NOCOMMON}/crates/trusty-common"
assert_eq "codesign: trusty-common not a workspace member -> all crates" \
  "bystander
search-consumer
trusty-code-gui
trusty-console
trusty-mpm
trusty-search" "$(cd "${SR_NOCOMMON}" && bash "${SCRIPT}" --files scripts/sign.sh 2>/dev/null)"

# #12648: a build file inside trusty-common's launchd label scan that names a
# label selects trusty-common, whatever crate (if any) owns the file.
assert_eq "launchd: scripts/label.sh naming a label -> trusty-common" \
  "trusty-common" "$(sr_run scripts/label.sh)"
assert_eq "launchd: .github/workflows/label.yml naming a label -> trusty-common" \
  "trusty-common" "$(sr_run .github/workflows/label.yml)"
assert_eq "launchd: crates/bystander/Makefile -> bystander + trusty-common" \
  "bystander
trusty-common" "$(sr_run crates/bystander/Makefile)"
assert_eq "launchd: crates/bystander/macos/agent.plist -> bystander + trusty-common" \
  "bystander
trusty-common" "$(sr_run crates/bystander/macos/agent.plist)"
assert_eq "launchd: scripts/label.txt (not a scanned kind) -> nothing" \
  "" "$(sr_run scripts/label.txt)"
assert_eq "launchd: crates/bystander/tests/label.sh (tests/ skipped) -> bystander" \
  "bystander" "$(sr_run crates/bystander/tests/label.sh)"
assert_eq "launchd: docs/label.yml (docs/ skipped) -> nothing" \
  "" "$(sr_run docs/label.yml)"
assert_eq "launchd: a deleted scripts/gone.sh -> nothing" \
  "" "$(sr_run scripts/gone.sh)"
assert_eq "launchd: trusty-common not a workspace member -> all crates" \
  "bystander
search-consumer
trusty-code-gui
trusty-console
trusty-mpm
trusty-search" "$(cd "${SR_NOCOMMON}" && bash "${SCRIPT}" --files scripts/label.sh 2>/dev/null)"

# A canary missing from the workspace fails open rather than testing less.
SR_NOCANARY="${WORK}/scriptref-nocanary"
cp -R "${SR}" "${SR_NOCANARY}" && rm -rf "${SR_NOCANARY}/crates/trusty-mpm"
assert_eq "canary crate not a workspace member -> all crates (fail open)" \
  "bystander
search-consumer
trusty-code-gui
trusty-common
trusty-console
trusty-search" "$(cd "${SR_NOCANARY}" && bash "${SCRIPT}" --files .github/workflows/ci.yml 2>/dev/null)"

# #7777 review round 2: a script deleted or renamed in the range is absent on
# disk but existed at the range base, so the crate naming it is still selected.
SR_RANGE="${WORK}/scriptref-range"
cp -R "${SR}" "${SR_RANGE}"
srr() { (cd "${SR_RANGE}" && "$@") >/dev/null 2>&1; }
SRR_BASE="$(cd "${SR_RANGE}" && git rev-parse HEAD)"
srr git rm -q scripts/h.sh
srr git commit -qm "delete h.sh"
SRR_DEL="$(cd "${SR_RANGE}" && git rev-parse HEAD)"
assert_eq "--range deleting include_str!'d scripts/h.sh -> bystander" \
  "bystander" "$(cd "${SR_RANGE}" && bash "${SCRIPT}" --range "${SRR_BASE}..${SRR_DEL}" 2>/dev/null)"
srr git checkout -q "${SRR_BASE}"
srr git mv scripts/h.sh scripts/h-renamed.sh
srr git commit -qm "rename h.sh"
SRR_REN="$(cd "${SR_RANGE}" && git rev-parse HEAD)"
assert_eq "--range a...b renaming scripts/h.sh -> bystander" \
  "bystander" "$(cd "${SR_RANGE}" && bash "${SCRIPT}" --range "${SRR_BASE}...${SRR_REN}" 2>/dev/null)"
srr git checkout -q "${SRR_BASE}"
srr git rm -q scripts/h.sh
# The earlier runs' untracked Cargo.lock would read as a root input (ALL).
echo Cargo.lock >>"${SR_RANGE}/.git/info/exclude"
assert_eq "--staged deletion of scripts/h.sh -> bystander" \
  "bystander" "$(cd "${SR_RANGE}" && bash "${SCRIPT}" --staged 2>/dev/null)"
# The range names scripts/go.sh, but HEAD sits at the base: the path is on
# neither the disk nor the base, so bystander's fixture string still counts
# for nothing.
srr git reset -q --hard "${SRR_BASE}"
srr sh -c 'echo "# fixture" >scripts/go.sh && git add scripts/go.sh && git commit -qm "add go.sh"'
SRR_GO="$(cd "${SR_RANGE}" && git rev-parse HEAD)"
srr git checkout -q "${SRR_BASE}"
assert_eq "--range naming a path absent on disk and at base -> nothing" \
  "" "$(cd "${SR_RANGE}" && bash "${SCRIPT}" --range "${SRR_BASE}..${SRR_GO}" 2>/dev/null)"
# A codesign script deleted in the range, or edited to drop codesign, left
# the scan's set: its content at the range base still selects trusty-common.
srr git rm -q scripts/sign.sh
srr git commit -qm "delete sign.sh"
SRR_SIGNDEL="$(cd "${SR_RANGE}" && git rev-parse HEAD)"
assert_eq "codesign: --range deleting scripts/sign.sh -> trusty-common" \
  "trusty-common" "$(cd "${SR_RANGE}" && bash "${SCRIPT}" --range "${SRR_BASE}..${SRR_SIGNDEL}" 2>/dev/null)"
srr git checkout -q "${SRR_BASE}"
srr sh -c 'echo "echo unsigned" >scripts/sign.sh && git commit -qam "drop codesign from sign.sh"'
SRR_SIGNEDIT="$(cd "${SR_RANGE}" && git rev-parse HEAD)"
assert_eq "codesign: --range dropping codesign from sign.sh -> trusty-common" \
  "trusty-common" "$(cd "${SR_RANGE}" && bash "${SCRIPT}" --range "${SRR_BASE}..${SRR_SIGNEDIT}" 2>/dev/null)"
# #7777 review round 2, HIGH: `<sha>^!` is one commit's own diff. Its base is
# `<sha>^`; read as a literal ref it resolved nothing and selected nothing.
# HEAD sits at each deleting commit so the deleted file is absent on disk.
srr git checkout -q "${SRR_DEL}"
assert_eq "--range <sha>^! deleting include_str!'d scripts/h.sh -> bystander" \
  "bystander" "$(cd "${SR_RANGE}" && bash "${SCRIPT}" --range "${SRR_DEL}^!" 2>/dev/null)"
srr git checkout -q "${SRR_SIGNDEL}"
assert_eq "codesign: --range <sha>^! deleting scripts/sign.sh -> trusty-common" \
  "trusty-common" "$(cd "${SR_RANGE}" && bash "${SCRIPT}" --range "${SRR_SIGNDEL}^!" 2>/dev/null)"
# A base git diff accepts but that is not one commit fails open, never empty.
assert_eq "--range <sha>^- (base is not one commit) -> all crates" \
  "bystander
search-consumer
trusty-code-gui
trusty-common
trusty-console
trusty-mpm
trusty-search" "$(cd "${SR_RANGE}" && bash "${SCRIPT}" --range "${SRR_SIGNDEL}^-" 2>/dev/null)"
# #7777 review round 3: a merge commit's `^!` is a combined diff, which omits
# a change one parent already carried. Evil merge: the first parent deletes
# check_changelog_fragment.sh (named by trusty-mpm), the merge itself adds
# zz-evil.md. Both merges fail open.
SR_ALL="bystander
search-consumer
trusty-code-gui
trusty-common
trusty-console
trusty-mpm
trusty-search"
srr git checkout -q "${SRR_BASE}"
srr git rm -q scripts/check_changelog_fragment.sh
srr git commit -qm "first parent: delete check_changelog_fragment.sh"
SRR_P1="$(cd "${SR_RANGE}" && git rev-parse HEAD)"
srr git checkout -q "${SRR_BASE}"
srr sh -c 'echo side >side.md && git add side.md && git commit -qm "second parent: side.md"'
SRR_P2="$(cd "${SR_RANGE}" && git rev-parse HEAD)"
srr git checkout -q "${SRR_P1}"
srr git merge -q --no-ff --no-commit "${SRR_P2}"
srr sh -c 'echo evil >zz-evil.md && git add zz-evil.md && git commit -qm "evil merge"'
SRR_EVIL="$(cd "${SR_RANGE}" && git rev-parse HEAD)"
assert_eq "--range <evil-merge>^! -> all crates, never empty" \
  "${SR_ALL}" "$(cd "${SR_RANGE}" && bash "${SCRIPT}" --range "${SRR_EVIL}^!" 2>/dev/null)"
srr git checkout -q "${SRR_P1}"
srr git merge -q --no-ff -m "clean merge" "${SRR_P2}"
SRR_CLEAN="$(cd "${SR_RANGE}" && git rev-parse HEAD)"
assert_eq "--range <clean-merge>^! -> all crates" \
  "${SR_ALL}" "$(cd "${SR_RANGE}" && bash "${SCRIPT}" --range "${SRR_CLEAN}^!" 2>/dev/null)"

# ---------------------------------------------------------------------------
# #12648 part 2: rules that read the diff's ADDED lines of a `.rs` file.
#   R1  an added non-comment line naming a launchd label prefix -> trusty-common
#   R4  an added line mutating the env AND naming a credential   -> trusty-mpm
# Removed and unchanged lines never trigger either. R2, R3 (trusty-search
# source sweeps) and R5, R6 (manifest add/delete) have no rule: their anchor
# cases pin what the selector answers today, so a later rule shows up here.
# The label and address strings are built at runtime: the repo's own scans read
# this file too.
# ---------------------------------------------------------------------------
echo "fixture: added-line rules R1 and R4, anchors R2, R3, R5, R6 (#12648 part 2)"
SR_ADD="${WORK}/addedlines"
cp -R "${SR}" "${SR_ADD}"
sa() { (cd "${SR_ADD}" && "$@") >/dev/null 2>&1; }
TCP_ADDR="127.0.0"".1:7878"
echo "pub fn old() { let _l = \"${LBL_T}old-fixture\"; }" >"${SR_ADD}/crates/bystander/src/old_label.rs"
echo 'pub fn old() { std::env::set_var("GH_TOKEN", "x"); }' >"${SR_ADD}/crates/bystander/src/old_cred.rs"
sr_add_crate() {
  mkdir -p "${SR_ADD}/crates/$1/src"
  : >"${SR_ADD}/crates/$1/src/lib.rs"
  printf '[package]\nname = "%s"\nversion = "0.1.0"\nedition = "2021"\n' "$1" >"${SR_ADD}/crates/$1/Cargo.toml"
}
sr_add_crate gone
echo Cargo.lock >>"${SR_ADD}/.git/info/exclude"
sa git add crates/bystander/src/old_label.rs crates/bystander/src/old_cred.rs crates/gone
sa git commit -qm "added-line fixture base"
SA_BASE="$(cd "${SR_ADD}" && git rev-parse HEAD)"
# sa_range <file> <content> [<file> <content>]... — commit each file's content
# on top of the base, print the selection for base..head, and rewind.
sa_range() {
  local f
  while [ $# -ge 2 ]; do
    f="$1"
    mkdir -p "${SR_ADD}/$(dirname "$f")"
    printf '%s\n' "$2" >"${SR_ADD}/${f}"
    sa git add "$f"
    shift 2
  done
  sa git commit -qm change
  (cd "${SR_ADD}" && bash "${SCRIPT}" --range "${SA_BASE}..HEAD" 2>/dev/null)
  sa git reset -q --hard "${SA_BASE}"
}

# R1: an added label literal in a `.rs` file.
assert_eq "R1: added label literal in a .rs file -> bystander + trusty-common" \
  "bystander
trusty-common" "$(sa_range crates/bystander/src/lbl.rs "pub fn f() { let _l = \"${LBL_T}stray-fixture\"; }")"
assert_eq "R1: the second label prefix counts too -> bystander + trusty-common" \
  "bystander
trusty-common" "$(sa_range crates/bystander/src/lbl.rs "pub fn f() { let _l = \"${LBL_B}stray-fixture\"; }")"
assert_eq "R1: a label on an added comment line -> bystander only" \
  "bystander" "$(sa_range crates/bystander/src/lbl.rs "// ${LBL_T}stray-fixture")"
assert_eq "R1: an unrelated line added beside an old label -> bystander only" \
  "bystander" "$(sa_range crates/bystander/src/old_label.rs "pub fn old() { let _l = \"${LBL_T}old-fixture\"; }
pub fn another() {}")"
assert_eq "R1: the label line removed -> bystander only" \
  "bystander" "$(sa_range crates/bystander/src/old_label.rs "pub fn old() {}")"
assert_eq "R1: label in tests/ (the scan skips it) -> bystander only" \
  "bystander" "$(sa_range crates/bystander/tests/lbl_it.rs "fn t() { let _l = \"${LBL_T}stray-fixture\"; }")"
assert_eq "R1: label in a *_tests.rs file (the scan skips it) -> bystander only" \
  "bystander" "$(sa_range crates/bystander/src/lbl_tests.rs "fn t() { let _l = \"${LBL_T}stray-fixture\"; }")"
assert_eq "R1: --files has no diff, so no added-line rule -> bystander only" \
  "bystander" "$(cd "${SR_ADD}" && echo "pub fn f() { let _l = \"${LBL_T}x\"; }" >crates/bystander/src/lbl.rs &&
    bash "${SCRIPT}" --files crates/bystander/src/lbl.rs 2>/dev/null; rm -f "${SR_ADD}/crates/bystander/src/lbl.rs")"
echo "pub fn f() { let _l = \"${LBL_T}stray-fixture\"; }" >"${SR_ADD}/crates/bystander/src/lbl.rs"
assert_eq "R1: --staged, an untracked .rs naming a label -> bystander + trusty-common" \
  "bystander
trusty-common" "$(cd "${SR_ADD}" && bash "${SCRIPT}" --staged 2>/dev/null)"
sa git add crates/bystander/src/lbl.rs
assert_eq "R1: --staged, a staged .rs naming a label -> bystander + trusty-common" \
  "bystander
trusty-common" "$(cd "${SR_ADD}" && bash "${SCRIPT}" --staged 2>/dev/null)"
sa git reset -q --hard "${SA_BASE}"
rm -f "${SR_ADD}/crates/bystander/src/lbl.rs"

# R4: an added env mutation that names a credential variable.
assert_eq "R4: added set_var of a *_TOKEN name -> bystander + trusty-mpm" \
  "bystander
trusty-mpm" "$(sa_range crates/bystander/src/cred.rs 'pub fn f() { std::env::set_var("GH_TOKEN", "x"); }')"
assert_eq "R4: an EnvVarGuard on a *_API_KEY name -> bystander + trusty-mpm" \
  "bystander
trusty-mpm" "$(sa_range crates/bystander/src/cred.rs 'fn t() { let _g = EnvVarGuard::set("OPENAI_API_KEY", "x"); }')"
assert_eq "R4: credential mutation in tests/ still counts -> bystander + trusty-mpm" \
  "bystander
trusty-mpm" "$(sa_range crates/bystander/tests/cred_it.rs 'fn t() { std::env::set_var("SLACK_BOT_TOKEN", "x"); }')"
assert_eq "R4: set_var of a non-credential name -> bystander only" \
  "bystander" "$(sa_range crates/bystander/src/cred.rs 'pub fn f() { std::env::set_var("HOME_DIR", "x"); }')"
assert_eq "R4: a *_PAT name is not in MARKERS -> bystander only" \
  "bystander" "$(sa_range crates/bystander/src/cred.rs 'pub fn f() { std::env::set_var("GH_PAT", "x"); }')"
# #13502 shape: the mutation and the credential name sit on different added
# lines of one file; the rule is per file, not per line.
assert_eq "R4: mutation and credential name on separate added lines -> bystander + trusty-mpm" \
  "bystander
trusty-mpm" "$(sa_range crates/bystander/src/cred.rs 'fn t() { let _s = CredentialSandbox::enter(); }
const TOKEN: &str = "x";')"
assert_eq "R4: mutation on one added line, credential name only in another file -> bystander only" \
  "bystander" "$(sa_range crates/bystander/src/cred.rs 'fn t() { let _s = CredentialSandbox::enter(); }' crates/bystander/src/other.rs 'const TOKEN: &str = "x";')"
assert_eq "R4: an added mutation beside an old credential line (not added) -> bystander only" \
  "bystander" "$(sa_range crates/bystander/src/old_cred.rs 'pub fn old() { std::env::set_var("GH_TOKEN", "x"); }
fn t() { let _s = CredentialSandbox::enter(); }')"
assert_eq "R4: a credential name with no mutation -> bystander only" \
  "bystander" "$(sa_range crates/bystander/src/cred.rs 'pub const NAME: &str = "GH_TOKEN";')"
assert_eq "R4: the credential line removed -> bystander only" \
  "bystander" "$(sa_range crates/bystander/src/old_cred.rs 'pub fn old() {}')"
assert_eq "R4: an unrelated line added beside an old credential line -> bystander only" \
  "bystander" "$(sa_range crates/bystander/src/old_cred.rs 'pub fn old() { std::env::set_var("GH_TOKEN", "x"); }
pub fn another() {}')"
assert_eq "R4: a credential mutation in a non-.rs file -> nothing" \
  "" "$(sa_range docs/cred.md 'std::env::set_var("GH_TOKEN", "x");')"

# A rule's crate that is not a workspace member fails open to every crate.
sa sh -c 'echo "pub fn f() { std::env::set_var(\"GH_TOKEN\", \"x\"); }" >crates/bystander/src/cred.rs && git add crates/bystander/src/cred.rs && git commit -qm cred'
SA_CRED="$(cd "${SR_ADD}" && git rev-parse HEAD)"
SA_NOMPM="${WORK}/addedlines-nompm"
cp -R "${SR_ADD}" "${SA_NOMPM}" && rm -rf "${SA_NOMPM}/crates/trusty-mpm"
assert_eq "R4: trusty-mpm not a workspace member -> all crates" \
  "bystander
gone
search-consumer
trusty-code-gui
trusty-common
trusty-console
trusty-search" "$(cd "${SA_NOMPM}" && bash "${SCRIPT}" --range "${SA_BASE}..${SA_CRED}" 2>/dev/null)"
sa git reset -q --hard "${SA_BASE}"
sa sh -c "echo 'pub fn f() { let _l = \"${LBL_T}stray-fixture\"; }' >crates/bystander/src/lbl.rs && git add crates/bystander/src/lbl.rs && git commit -qm lbl"
SA_LBL="$(cd "${SR_ADD}" && git rev-parse HEAD)"
SA_NOCOMMON="${WORK}/addedlines-nocommon"
cp -R "${SR_ADD}" "${SA_NOCOMMON}" && rm -rf "${SA_NOCOMMON}/crates/trusty-common"
assert_eq "R1: trusty-common not a workspace member -> all crates" \
  "bystander
gone
search-consumer
trusty-code-gui
trusty-console
trusty-mpm
trusty-search" "$(cd "${SA_NOCOMMON}" && bash "${SCRIPT}" --range "${SA_BASE}..${SA_LBL}" 2>/dev/null)"
sa git reset -q --hard "${SA_BASE}"

# Anchors: R2, R3, R5, R6 select nothing beyond the owning crate today.
assert_eq "anchor R2: a .rs dialing the search daemon over TCP -> bystander only" \
  "bystander" "$(sa_range crates/bystander/src/dial.rs "pub const A: &str = \"${TCP_ADDR}\";")"
assert_eq "anchor R3: a UI source under crates/*/ui*/src -> bystander only" \
  "bystander" "$(sa_range crates/bystander/ui/src/app.js "fetch('http://${TCP_ADDR}/x');")"
assert_eq "anchor R5: a crate manifest added -> that crate only" \
  "fresh" "$(sa_range crates/fresh/Cargo.toml '[package]
name = "fresh"
version = "0.1.0"
edition = "2021"' crates/fresh/src/lib.rs 'pub fn x() {}')"
sa git rm -rq crates/gone
sa git commit -qm "delete crate"
# #14240: the files of a removed crate belong to no member, so they hold.
HOLD_DIR="${SR_ADD}"
hold_case "anchor R6: a crate manifest deleted" "$(cd "${SR_ADD}" && git diff --name-only "${SA_BASE}..HEAD" | sort | paste -s -d ' ' -)" \
  --range "${SA_BASE}..HEAD"
sa git reset -q --hard "${SA_BASE}"

# The literal scan needs git; outside a repo it must fail open, never answer
# "no reference". Asserted on a path that answers `trusty-mpm` when git works.
SR_NOGIT="${WORK}/scriptref-nogit"
cp -R "${SR}" "${SR_NOGIT}" && rm -rf "${SR_NOGIT}/.git"
assert_eq "literal scan unavailable (no git repo) -> all crates" \
  "bystander
search-consumer
trusty-code-gui
trusty-common
trusty-console
trusty-mpm
trusty-search" "$(cd "${SR_NOGIT}" && bash "${SCRIPT}" --files scripts/check_changelog_fragment.sh 2>/dev/null)"

# ---------------------------------------------------------------------------
# #14170: Cargo.lock (rule 2a) and assistants-app-native/ (rule 5a).
#   m1 <── m2 (dependency)   lone   — the members
#   ext, and a registry package that is also called m1 — not members
# Each case edits a committed lock file and reads the two commits.
# ---------------------------------------------------------------------------
echo "fixture: Cargo.lock member versions and the native app paths (#14170)"
LK="${WORK}/lock"
for c in m1 m2 lone; do
  mkdir -p "${LK}/crates/${c}/src"
  : >"${LK}/crates/${c}/src/lib.rs"
  printf '[package]\nname = "%s"\nversion = "0.1.0"\nedition = "2021"\n' "$c" >"${LK}/crates/${c}/Cargo.toml"
done
printf '\n[dependencies]\nm1 = { path = "../m1" }\n' >>"${LK}/crates/m2/Cargo.toml"
printf '[workspace]\nresolver = "2"\nmembers = ["crates/*"]\n' >"${LK}/Cargo.toml"
mkdir -p "${LK}/assistants-app-native/iPhone"
echo base >"${LK}/assistants-app-native/project.yml"
cat >"${LK}/Cargo.lock" <<'EOF'
# This file is automatically @generated by Cargo.
version = 4

[[package]]
name = "ext"
version = "1.0.0"
source = "registry+https://example.invalid/index"
checksum = "aa"

[[package]]
name = "lone"
version = "0.1.0"
dependencies = [
 "ext",
 "m1 0.0.9",
]

[[package]]
name = "m1"
version = "0.0.9"
source = "registry+https://example.invalid/index"
checksum = "bb"

[[package]]
name = "m1"
version = "0.1.0"

[[package]]
name = "m2"
version = "0.1.0"
dependencies = [
 "ext",
 "m1 0.1.0",
]
EOF
lk() { (cd "${LK}" && "$@") >/dev/null 2>&1; }
lk git init -q .
lk git config user.email selftest
lk git config user.name selftest
lk git add -A
lk git commit -qm base
LK_BASE="$(cd "${LK}" && git rev-parse HEAD)"
LK_ALL="lone
m1
m2"
LK_ERR="${WORK}/lock.stderr"
# A member bump as cargo writes it: the package entry and the dependency text.
LK_BUMP='perl -0pi -e '\''s/(name = "m1"\nversion = ")0\.1\.0/${1}0.2.0/; s/"m1 0\.1\.0"/"m1 0.2.0"/'\'' Cargo.lock'
# lk_commit <shell command> — run it on the base in the fixture and commit.
lk_commit() {
  lk git reset -q --hard "${LK_BASE}"
  lk bash -c "$1"
  lk git add -A
  lk git commit -qm change
}
# lk_sel <selector args> — the selection; stderr goes to LK_ERR.
lk_sel() { (cd "${LK}" && bash "${SCRIPT}" "$@" 2>"${LK_ERR}"); }
# lk_case <label> <expected> <text wanted on stderr> <shell command>
lk_case() {
  lk_commit "$4"
  [ "$(cd "${LK}" && git rev-parse HEAD)" != "${LK_BASE}" ] || fail "$1: the fixture edit changed nothing"
  assert_eq "$1" "$2" "$(lk_sel --range "${LK_BASE}..HEAD")"
  lk_said "$1" "$3"
}
# lk_said <label> <text> — the last selection's stderr holds the text.
lk_said() {
  CASES=$((CASES + 1))
  grep -qF -- "$2" "${LK_ERR}" || fail "$1: stderr lacks '$2': $(cat "${LK_ERR}")"
}
# lk_edit <perl substitution> — an edit of the whole lock text.
lk_edit() { printf "perl -0pi -e '%s' Cargo.lock" "$1"; }

lk_case "lock: a member version and its dependency text -> member + dependents" \
  "m1
m2" "member versions only: m1 0.1.0 -> 0.2.0" "${LK_BUMP}"
lk_case "lock: a member nothing depends on -> that member" \
  "lone" "member versions only: lone 0.1.0 -> 0.1.1" "$(lk_edit 's/(name = "lone"\nversion = ")0.1.0/${1}0.1.1/')"
lk_case "lock: an external version changed -> all" \
  "${LK_ALL}" "package ext" "$(lk_edit 's/1\.0\.0/1.0.1/')"
lk_case "lock: an external source changed -> all" \
  "${LK_ALL}" "package ext" "$(lk_edit 's/example.invalid/other.invalid/')"
lk_case "lock: an external checksum changed -> all" \
  "${LK_ALL}" "package ext" "$(lk_edit 's/"aa"/"ab"/')"
lk_case "lock: an external package added -> all" \
  "${LK_ALL}" "package new" "$(lk_edit 's/\z/\n[[package]]\nname = "new"\nversion = "1.0.0"\nsource = "registry+x"\n/')"
lk_case "lock: an external package removed -> all" \
  "${LK_ALL}" "package ext" "$(lk_edit 's/\[\[package\]\]\nname = "ext".*?\n\n//s')"
lk_case "lock: a dependency dropped beside a member bump -> all" \
  "${LK_ALL}" "package m2" "${LK_BUMP}; $(lk_edit 's/(name = "m2".*)\n "ext",/$1/s')"
lk_case "lock: a dependency moved from the member to its registry namesake -> all" \
  "${LK_ALL}" "package m2" "${LK_BUMP}; $(lk_edit 's/"m1 0\.2\.0"/"m1 0.0.9"/')"
lk_case "lock: the lock format version changed -> all" \
  "${LK_ALL}" "outside the package list" "${LK_BUMP}; $(lk_edit 's/version = 4/version = 3/')"
lk_case "lock: a sourced package with a member's name changed version -> all" \
  "${LK_ALL}" "package m1" "$(lk_edit 's/version = "0\.0\.9/version = "0.0.10/')"
lk_case "lock: a member gained a source -> all" \
  "${LK_ALL}" "workspace members" "$(lk_edit 's/(name = "m1"\nversion = "0\.1\.0")/$1\nsource = "registry+x"/')"
lk_case "lock: a member removed -> all" \
  "${LK_ALL}" "workspace members" "$(lk_edit 's/\[\[package\]\]\nname = "lone".*?\n\n//s')"
lk_case "lock: a package without a source that is no member, added -> all" \
  "${LK_ALL}" "package vendored" "$(lk_edit 's/\z/\n[[package]]\nname = "vendored"\nversion = "1.0.0"\n/')"
lk_case "lock: a member listed twice -> all" \
  "${LK_ALL}" "m1 twice" "$(lk_edit 's/\z/\n[[package]]\nname = "m1"\nversion = "0.3.0"\n/')"
lk_case "lock: only a comment changed -> all" \
  "${LK_ALL}" "no member version differs" "$(lk_edit 's/\A/# note\n/')"
lk_case "lock: unparsable at the head -> all" \
  "${LK_ALL}" "TOMLDecodeError" "$(lk_edit 's/\z/[[package\n/')"
lk_case "lock: deleted at the head -> all" \
  "${LK_ALL}" "cannot read Cargo.lock" "rm Cargo.lock"
# The same two doubts at the base: compare the commit above with the bump.
lk_commit "$(lk_edit 's/\z/[[package\n/')"
LK_BAD="$(cd "${LK}" && git rev-parse HEAD)"
lk_commit "rm Cargo.lock"
LK_GONE="$(cd "${LK}" && git rev-parse HEAD)"
lk_commit "${LK_BUMP}"
assert_eq "lock: unparsable at the base -> all" "${LK_ALL}" "$(lk_sel --range "${LK_BAD}..HEAD")"
lk_said "lock: unparsable at the base" "TOMLDecodeError"
assert_eq "lock: absent at the base -> all" "${LK_ALL}" "$(lk_sel --range "${LK_GONE}..HEAD")"
lk_said "lock: absent at the base" "cannot read Cargo.lock"
# A lock that never matched the workspace gives no basis for a comparison.
for doubt in "not the workspace members|$(lk_edit 's/\[\[package\]\]\nname = "lone".*?\n\n//s')" \
  "m2 twice|$(lk_edit 's/\z/\n[[package]]\nname = "m2"\nversion = "0.3.0"\n/')"; do
  lk_commit "${doubt#*|}"
  LK_ODD="$(cd "${LK}" && git rev-parse HEAD)"
  lk bash -c "${LK_BUMP}"
  lk git add -A
  lk git commit -qm bump
  assert_eq "lock: ${doubt%%|*}, on both sides -> all" "${LK_ALL}" "$(lk_sel --range "${LK_ODD}..HEAD")"
  lk_said "lock: ${doubt%%|*}, on both sides" "${doubt%%|*}"
done
lk_commit "${LK_BUMP}"
# Every way to name the two sides.
lk git reset -q --hard HEAD
assert_eq "lock: --range a...b reads the merge base" "m1
m2" "$(lk_sel --range "${LK_BASE}...HEAD")"
assert_eq "lock: --range <sha>^! reads the parent" "m1
m2" "$(lk_sel --range "HEAD^!")"
lk git reset -q --hard HEAD
assert_eq "lock: --range with one commit has no second side -> all" "${LK_ALL}" "$(lk_sel --range "${LK_BASE}")"
lk git reset -q --hard HEAD
assert_eq "lock: --files has no two commits -> all" "${LK_ALL}" "$(lk_sel --files Cargo.lock)"
assert_eq "lock: --lock-range names them for --files" "m1
m2" "$(lk_sel --lock-range "${LK_BASE}..HEAD" --files -- Cargo.lock)"
assert_eq "lock: --lock-range that resolves to nothing -> all" \
  "${LK_ALL}" "$(lk_sel --lock-range "no-such..HEAD" --files -- Cargo.lock)"
lk git reset -q --hard "${LK_BASE}"
lk bash -c "${LK_BUMP}; git add Cargo.lock"
assert_eq "lock: --staged reads HEAD and the index" "m1
m2" "$(lk_sel --staged)"
# A python3 that cannot run the comparison (none, or older than 3.11).
mkdir -p "${WORK}/stub-python"
printf '#!/usr/bin/env bash\nexit 1\n' >"${WORK}/stub-python/python3"
chmod +x "${WORK}/stub-python/python3"
lk_commit "${LK_BUMP}"
assert_eq "lock: python3 cannot compare -> all" "${LK_ALL}" \
  "$(PATH="${WORK}/stub-python:${PATH}" lk_sel --range "${LK_BASE}..HEAD")"
lk_said "lock: python3 cannot compare" "python3 could not compare"

LK_APP="echo x >assistants-app-native/project.yml; echo x >assistants-app-native/iPhone/a.swift"
lk_case "native app: its files -> nothing, each named" \
  "" "assistants-app-native/project.yml selects no crate" "${LK_APP}"
lk_said "native app: the second file is named too" "assistants-app-native/iPhone/a.swift selects no crate"
HOLD_DIR="${LK}"
for look in assistants-app-native-x/a.swift assistants-app-nativ/a.swift \
  other/assistants-app-native/a.swift Assistants-app-native/a.swift assistants-app-native.yml; do
  hold_case "native app: look-alike ${look}" "${look}" --files "${look}"
done
assert_eq "native app: assistants-app/ has its own rule (#14240) -> nothing" "" "$(lk_sel --files assistants-app/a.swift)"
# A path that is not in git's own form can hide the file it names.
for odd in assistants-app-native/../crates/m1/src/lib.rs docs/../crates/m1/src/lib.rs \
  crates/lone/../m1/src/lib.rs ../x docs/.. .. \
  scripts/./go.sh docs/. ./docs/a.md scripts//go.sh scripts/ /docs/a.md; do
  hold_case "odd path ${odd}" "${odd}" --files "${odd}"
done
assert_eq "dots inside a name are no parent segment -> nothing" "" \
  "$(lk_sel --files docs/a..b/x docs/.../x docs/..a docs/a.. docs/.a .github/x assistants-app-native/a..b/x)"
assert_eq "dots inside a name under a crate -> that crate" "lone" "$(lk_sel --files crates/lone/a..b/.../x)"
lk_commit "${LK_APP}; mkdir strange; echo x >strange/file.xyz"
hold_case "native app beside an unknown path" "strange/file.xyz" --range "${LK_BASE}..HEAD"
lk_commit "${LK_BUMP}; mkdir strange; echo x >strange/file.xyz"
hold_case "a member bump beside an unknown path" "strange/file.xyz" --range "${LK_BASE}..HEAD"
lk_case "native app beside a member bump -> the member + dependents" \
  "m1
m2" "assistants-app-native/project.yml selects no crate" "${LK_APP}; ${LK_BUMP}"
lk_said "native app beside a member bump: the lock rule is named" "member versions only: m1"
lk_case "native app beside an external change in the lock -> all" \
  "${LK_ALL}" "package ext" "${LK_APP}; $(lk_edit 's/1\.0\.0/1.0.1/')"
lk_case "a member bump beside Cargo.toml -> all" \
  "${LK_ALL}" "Cargo.toml: every cargo command reads it" "${LK_BUMP}; echo '# x' >>Cargo.toml"

# ---------------------------------------------------------------------------
# #7777 review round 3: a fail-open that can name no crate used to exit 0 with
# empty stdout, which ci-affected-test-plan.sh reads as count=0 and a green
# check. Each such arm exits 3. EMPTY_DIR has no workspace and no git repo, so
# neither cargo metadata nor the crates/*/Cargo.toml fallback finds a crate.
# ---------------------------------------------------------------------------
echo "fixture: a fail-open that can name no crate exits 3"
EMPTY_DIR="${WORK}/empty"
mkdir -p "${EMPTY_DIR}"
(cd "${EMPTY_DIR}" && bash "${SCRIPT}" --files >/dev/null 2>&1)
assert_eq "fail-open with an empty fallback scan -> exit 3" "3" "$?"
# A failing mktemp stub, not a TMPDIR under a regular file: macOS
# /usr/bin/mktemp -d ignores TMPDIR when given no template.
MKTEMP_STUB_DIR="${WORK}/stub-mktemp"
mkdir -p "${MKTEMP_STUB_DIR}"
printf '#!/usr/bin/env bash\nexit 1\n' >"${MKTEMP_STUB_DIR}/mktemp"
chmod +x "${MKTEMP_STUB_DIR}/mktemp"
(cd "${FIXTURE}" && PATH="${MKTEMP_STUB_DIR}:${PATH}" bash "${SCRIPT}" --files crates/isolated/src/lib.rs >/dev/null 2>&1)
assert_eq "mktemp -d failure -> exit 3" "3" "$?"

# ---------------------------------------------------------------------------
# bash 3.2 path (#7777 review, finding 2): macOS ships bash 3.2.57 as
# /bin/bash. `declare -A` there is a non-fatal error under `set -uo
# pipefail` (no `-e`), so the unguarded script fell through to exit 0 with
# EMPTY stdout for a real crate-affecting change — indistinguishable from a
# legitimate "nothing to test" answer. Only meaningful where /bin/bash is
# actually pre-4 (this host); a Linux CI runner's /bin/bash is typically
# bash 4+ already, so this skips there rather than asserting something that
# was never reachable.
# ---------------------------------------------------------------------------
echo "fixture: bash 3.2 compatibility guard"
LEGACY_BASH="/bin/bash"
LEGACY_MAJOR=""
# shellcheck disable=SC2016  # single-quoted: BASH_VERSINFO must expand inside the child bash, not this one
[ -x "${LEGACY_BASH}" ] && LEGACY_MAJOR="$("${LEGACY_BASH}" -c 'echo "${BASH_VERSINFO[0]}"' 2>/dev/null)"
if [ -n "${LEGACY_MAJOR}" ] && [ "${LEGACY_MAJOR}" -lt 4 ] 2>/dev/null; then
  legacy_stderr="${WORK}/legacy-bash.stderr"
  legacy_out="$(cd "${FIXTURE}" && "${LEGACY_BASH}" "${SCRIPT}" --files crates/mid/src/lib.rs 2>"${legacy_stderr}")"
  assert_eq "bash <4: real crate change never prints empty (fails open to all crates)" \
    "${ALL_EIGHT}" "${legacy_out}"
  case "$(cat "${legacy_stderr}" 2>/dev/null)" in
    *"bash 4+"*)
      CASES=$((CASES + 1))
      printf '  ok   %-62s -> %s\n' "bash <4 warns loudly on stderr" "present"
      ;;
    *)
      fail "bash <4 stderr warning missing"
      ;;
  esac
  (cd "${EMPTY_DIR}" && "${LEGACY_BASH}" "${SCRIPT}" --files x >/dev/null 2>&1)
  assert_eq "bash <4 with no crate to name -> exit 3" "3" "$?"
else
  echo "  skip: /bin/bash on this host is not pre-4 — nothing to guard here (macOS repro in #7777 review)"
fi

echo "live: this repo's own trusty-common feature override"
live_out="$(cd "${REPO_ROOT}" && bash "${SCRIPT}" --files crates/trusty-common/src/lib.rs --cargo-args 2>/dev/null)"
case "${live_out}" in
  *"-p trusty-common --features unconditional-only"*)
    CASES=$((CASES + 1))
    printf '  ok   %-62s -> %s\n' "trusty-common --cargo-args carries the override" "present"
    ;;
  *)
    fail "trusty-common --cargo-args override missing: got '${live_out}'"
    ;;
esac

echo "live: this repo's own scripts/** literal edges (#7777 ruling)"
live_run() { (cd "${REPO_ROOT}" && bash "${SCRIPT}" --files "$@" 2>/dev/null); }
assert_eq "live: check_changelog_fragment.sh -> trusty-mpm" \
  "trusty-mpm" "$(live_run scripts/check_changelog_fragment.sh)"
assert_eq "live: check-ui-bundle-freshness.sh -> trusty-console" \
  "trusty-console" "$(live_run scripts/check-ui-bundle-freshness.sh)"
assert_eq "live: codesign build-console-saver.sh -> trusty-common" \
  "trusty-common" "$(live_run scripts/build-console-saver.sh)"
assert_eq "live: codesign install-trusty-mpm-signed.sh -> trusty-common" \
  "trusty-common" "$(live_run scripts/install-trusty-mpm-signed.sh)"
# The job's helper scripts select the canary. The Tauri UI crates the
# relevance union may add are that rule's business, not this assertion's.
live_canary() {
  live_run "$1" | grep -vxE 'trusty-(agents-ui|audit-ui|code-gui)'
}
for helper in ci-create-local-main.sh ci-free-disk-space.sh ci-apt-install.sh; do
  assert_eq "live: helper ${helper} -> canary trusty-common + trusty-mpm" \
    "trusty-common
trusty-mpm" "$(live_canary "scripts/${helper}")"
done

# #12635: a test that reads another crate's source by path selects its own
# crate when that path changes, though no Cargo edge joins the two.
echo "live: this repo's own SOURCE_READERS edges (#12635)"
# live_has <label> <crate> <path>... — <crate> is among the selected crates.
live_has() {
  local label="$1" want="$2" out
  shift 2
  out="$(live_run "$@")"
  if printf '%s\n' "$out" | grep -qxF "$want"; then
    assert_eq "$label" "$want" "$want"
  else
    assert_eq "$label" "$want" "$out"
  fi
}
live_has "live: trusty-assistants ask/daemon/mod.rs -> trusty-console" \
  trusty-console crates/trusty-assistants/src/ask/daemon/mod.rs
live_has "live: trusty-memory transport/uds.rs -> trusty-mcp" \
  trusty-mcp crates/trusty-memory/src/transport/uds.rs
live_has "live: trusty-events src/** (directory read) -> trusty-console" \
  trusty-console crates/trusty-events/src/lib.rs
# #14979: trusty-installer's `the_broker_lines_are_the_ones_trusty_browser_prints`
# reads both files; the scan below sees only the first.
live_has "live: trusty-browser setup.rs -> trusty-installer" \
  trusty-installer crates/trusty-browser/src/setup.rs
live_has "live: trusty-browser cli.rs -> trusty-installer" \
  trusty-installer crates/trusty-browser/src/cli.rs
# #14170: trusty-installer's `architect_binaries_match_src_bin_and_release_yml`
# lists trusty-architect's autodiscovered binaries through `cargo metadata`, so
# any change to a file under src/bin selects trusty-installer. Real ranges in a
# two-crate fixture, so a deleted file and a rename's old side are covered.
AB="${WORK}/archbins"
for c in trusty-architect trusty-installer bystander; do
  mkdir -p "${AB}/crates/${c}/src"
  : >"${AB}/crates/${c}/src/lib.rs"
  printf '[package]\nname = "%s"\nversion = "0.1.0"\nedition = "2021"\n' "$c" >"${AB}/crates/${c}/Cargo.toml"
done
mkdir -p "${AB}/crates/trusty-architect/src/bin"
echo 'fn main() {}' >"${AB}/crates/trusty-architect/src/bin/old.rs"
printf '[workspace]\nresolver = "2"\nmembers = ["crates/*"]\n' >"${AB}/Cargo.toml"
printf 'Cargo.lock\ntarget/\n' >"${AB}/.gitignore"
ab() { (cd "${AB}" && "$@") >/dev/null 2>&1; }
ab git init -q .
ab git config user.email selftest
ab git config user.name selftest
ab git add .
ab git commit -qm base
AB_BASE="$(cd "${AB}" && git rev-parse HEAD)"
# ab_range <shell command> — run it in the fixture, commit, print the selection
# for base..head, and rewind.
ab_range() {
  ab bash -c "$1"
  ab git add -A
  ab git commit -qm change
  (cd "${AB}" && bash "${SCRIPT}" --range "${AB_BASE}..HEAD" 2>/dev/null)
  ab git reset -q --hard "${AB_BASE}"
}
AB_WANT="trusty-architect
trusty-installer"
AB_BIN="crates/trusty-architect/src/bin"
assert_eq "architect src/bin: a file added -> + trusty-installer" \
  "${AB_WANT}" "$(ab_range "echo 'fn main() {}' >${AB_BIN}/new.rs")"
assert_eq "architect src/bin: a file added in a subdirectory" \
  "${AB_WANT}" "$(ab_range "mkdir ${AB_BIN}/sub && echo 'fn main() {}' >${AB_BIN}/sub/main.rs")"
assert_eq "architect src/bin: a file edited" \
  "${AB_WANT}" "$(ab_range "echo '// edit' >>${AB_BIN}/old.rs")"
assert_eq "architect src/bin: a file deleted" \
  "${AB_WANT}" "$(ab_range "git rm -q ${AB_BIN}/old.rs")"
assert_eq "architect src/bin: a file renamed" \
  "${AB_WANT}" "$(ab_range "git mv ${AB_BIN}/old.rs ${AB_BIN}/renamed.rs")"
assert_eq "architect src/bin: a file moved out, only the old side is under it" \
  "${AB_WANT}" "$(ab_range "git mv ${AB_BIN}/old.rs crates/trusty-architect/src/old.rs")"
assert_eq "architect src outside bin/ -> no trusty-installer" \
  "trusty-architect" "$(ab_range "echo '// edit' >crates/trusty-architect/src/bin_util.rs")"
# #14170: the documents that crate tests read at run time. The class of
# every other docs/** and root *.md path stays "nothing" (cases above).
assert_eq "live: docs/reference/guard-policies.md -> trusty-mpm" \
  "trusty-mpm" "$(live_run docs/reference/guard-policies.md)"
assert_eq "live: root CLAUDE.md -> trusty-mpm" \
  "trusty-mpm" "$(live_run CLAUDE.md)"
assert_eq "live: SPEC-PMINSTR-01 -> trusty-mpm" \
  "trusty-mpm" "$(live_run docs/specs/SPEC-PMINSTR-01-p1-p2-instruction-restructure.md)"
assert_eq "live: DOC-82 -> trusty-architect" \
  "trusty-architect" "$(live_run docs/specs/DOC-82-portfolio-intent-ledger-dashboard.md)"
assert_eq "live: DOC-74 -> trusty-secrets" \
  "trusty-secrets" "$(live_run docs/specs/DOC-74-secrets-integration.md)"
assert_eq "live: a sibling doc and docs/CLAUDE.md -> nothing" \
  "" "$(live_run docs/reference/guard-policies-x.md docs/CLAUDE.md)"
# #14170: a Python test of trusty-assistants imports NativeSession; no crate
# reads another native app file.
assert_eq "live: assistants-app-native/NativeSession -> trusty-assistants" \
  "trusty-assistants" "$(live_run assistants-app-native/NativeSession/gateway.py)"
assert_eq "live: the other native app files -> nothing" \
  "" "$(live_run assistants-app-native/project.yml assistants-app-native/Sources/TrustyDesktop/ChatAPI.swift)"
# Drift guard: a crate whose code names the directory must be a declared reader.
assert_eq "drift guard: crates that name assistants-app-native are its declared readers" \
  "$(cd "${REPO_ROOT}" && git grep -l assistants-app-native -- 'crates/*' ':!*.md' | cut -d/ -f2 | sort -u)" \
  "$(awk '/^SOURCE_READERS="/ { on = 1; next } on && /^"/ { exit } on && $2 ~ /^assistants-app-native/ { print $1 }' "${SCRIPT}" | sort -u)"
# #14170: the real change that selected all crates for these two reasons. The
# set is computed from that commit's own tree, in a clone.
R5_BASE="511812f9f5"
R5_HEAD="10f6b9c60ef2"
if (cd "${REPO_ROOT}" && git cat-file -e "${R5_BASE}^{commit}" && git cat-file -e "${R5_HEAD}^{commit}") 2>/dev/null; then
  r5_out=""
  if git clone -q -s -n "${REPO_ROOT}" "${WORK}/round5" 2>/dev/null &&
    (cd "${WORK}/round5" && git checkout -q "${R5_HEAD}") 2>/dev/null; then
    r5_out="$(cd "${WORK}/round5" && bash "${SCRIPT}" --range "${R5_BASE}..${R5_HEAD}" 2>/dev/null)"
  fi
  assert_eq "real commit: ${R5_HEAD} over ${R5_BASE} -> nine crates" "trusty-analyze
trusty-architect
trusty-assistants
trusty-code
trusty-code-gui
trusty-console
trusty-crate-contracts
trusty-mpm
trusty-review" "${r5_out}"
else
  echo "  SKIP: NOT TESTED, the clone lacks ${R5_BASE} or ${R5_HEAD} (real commit case)"
fi
# Drift guard: the derived lines are exactly what the planner's own
# source-readers-scan comment prints today. A new source-reading test fails
# here until its line is added; a stale line fails until it is removed.
scan_cmd="$(awk '/^# BEGIN source-readers-scan$/ { on = 1; next } /^# END source-readers-scan$/ { exit } on' "${SCRIPT}" | sed -E 's/^# ?//')"
scanned="$(cd "${REPO_ROOT}" && bash -c "${scan_cmd}" 2>&1)"
declared="$(awk '/^SOURCE_READERS="/ { on = 1; next } on && /^"/ { exit } on && NF && !/#/' "${SCRIPT}" | sort -u)"
if [ -n "${scan_cmd}" ] && [ "$(printf '%s\n' "${scanned}" | grep -c .)" -gt 20 ]; then
  assert_eq "drift guard: SOURCE_READERS derived lines == source-readers-scan" \
    "${scanned}" "${declared}"
else
  fail "drift guard: the source-readers-scan printed too little to trust: '${scanned}'"
fi
# A SOURCE_READERS crate that is not a workspace member fails open to ALL.
sed 's#^trusty-mcp crates/trusty-memory/src/transport/uds.rs$#no-such-crate crates/trusty-memory/src/transport/uds.rs#' \
  "${SCRIPT}" >"${WORK}/select-test-crates-nonmember.sh"
assert_eq "live: SOURCE_READERS non-member crate -> all crates" \
  "$(live_run Cargo.lock)" \
  "$(cd "${REPO_ROOT}" && bash "${WORK}/select-test-crates-nonmember.sh" --files crates/trusty-memory/src/transport/uds.rs 2>/dev/null)"

# #14240: no tracked path is unclassified. The guard asks the real classifier
# about every tracked file, so a new top-level path fails here, with its name,
# until scripts/select-test-crates.sh has a rule for it.
echo "live: every tracked path has a rule (#14240)"
tracked_err="${WORK}/tracked.stderr"
(cd "${REPO_ROOT}" && bash "${SCRIPT}" --check-tracked >/dev/null 2>"${tracked_err}")
tracked_rc=$?
n_tracked="$(cd "${REPO_ROOT}" && git ls-files | wc -l | tr -d ' ')"
if [ "${tracked_rc}" -eq 0 ] && [ "${n_tracked}" -gt 1000 ] &&
  grep -qx "select-test-crates: note: all ${n_tracked} tracked paths have a rule" "${tracked_err}"; then
  assert_eq "guard: every tracked path has a rule" "0" "${tracked_rc}"
else
  fail "guard: exit ${tracked_rc}; add a rule to scripts/select-test-crates.sh and a case here for: $(tail -n 5 "${tracked_err}")"
fi
# The guard can fail: without the LICENSE rule it names LICENSE.
sed 's/^    LICENSE | LICENSE-\*/    NO-SUCH-FILE/' "${SCRIPT}" >"${WORK}/no-license-rule.sh"
HOLD_DIR="${REPO_ROOT}"
HOLD_SCRIPT="${WORK}/no-license-rule.sh"
hold_case "guard: a tracked path without a rule" "LICENSE" --check-tracked
HOLD_SCRIPT="${SCRIPT}"
# The rules added for the paths that had none. What reads each path is in the
# selector, at the rule or at its SOURCE_READERS line.
live_all="$(live_run Cargo.toml)"
for p in .config/nextest.toml mise.toml .gitignore .trusty-tools/trusty-memory.yaml; do
  assert_eq "live: ${p} -> all crates" "${live_all}" "$(live_run "${p}")"
done
assert_eq "live: paths no crate reads -> nothing" "" "$(live_run LICENSE install.sh cliff.toml \
  .pre-commit-config.yaml .secrets.baseline .dev-dep-edge-allowlist.tsv .doc-number-allowlist.tsv \
  .generation-artifact-allowlist.tsv .line-cap-allowlist.tsv .test-pointer-allowlist.tsv \
  .claude-mpm/INSTRUCTIONS.md assistants-app/server.py deploy/systemd/trusty-search.service \
  docker/sled/launch.sh python/trusty-browser/pyproject.toml testdata/drift/mem-search/baseline.json \
  testdata/rust-review/README.md tests/test-install-path.sh vmtest-harness/vmtest workers/okf-extract/src/main.rs)"
# See #14961, #14840. Exit status too: a hold also prints nothing on stdout.
new_out="$(live_run .gitleaks.toml assets/README.md assets/brand/trusty-robot/avatar.png \
  assets/brand/trusty-robot/icon.svg)"
new_rc=$?
assert_eq "live: the gitleaks config and the brand assets -> nothing" \
  "exit 0, stdout ''" "exit ${new_rc}, stdout '${new_out}'"
HOLD_DIR="${REPO_ROOT}"
hold_case "live: neighbours of those rules stay held" \
  ".gitleaksignore assets/brand-old/a.png assets/other.png assets/other/x foo.unknown" \
  --classify-only --files .gitleaksignore assets/other.png assets/other/x assets/brand-old/a.png foo.unknown
assert_eq "live: Makefile names a launchd label -> trusty-common" "trusty-common" "$(live_run Makefile)"
while read -r p want; do
  assert_eq "live: ${p} -> its readers" "${want}" "$(live_run "${p}" | paste -s -d ' ' -)"
done <<'EOF'
.claude/skills/cargo-commands/SKILL.md trusty-code
.sld-lint-allowlist.tsv trusty-sld-lint
.trusty-mpm.toml trusty-mpm
issue-state.yaml trusty-mpm
python/trusty-architect/skills/x.md trusty-mpm
python/trusty-architect/scripts/datg.py trusty-architect trusty-mpm
testdata/claude_md_excludes_parity.json trusty-code trusty-mpm
workers/summarizer-convert/rust-toolchain.toml trusty-installer
EOF
# Read at run time by a library, or compiled in: the dependents count too.
for c in trusty-agents-common trusty-architect trusty-assistants trusty-code trusty-common trusty-mpm trusty-review; do
  live_has "live: content/skills/tm.md -> ${c}" "${c}" content/skills/tm.md
done
# trusty-mpm reaches it only through an optional edge, which its feature pass
# turns on and the default dependency graph does not show.
for c in trusty-memory trusty-assistants trusty-crate-contracts trusty-mpm; do
  live_has "live: vendor/hnsw_rs -> ${c}" "${c}" vendor/hnsw_rs/src/lib.rs
done

# #12648: build files the launchd label scan reads select trusty-common.
echo "live: this repo's own launchd label scan scope (#12648)"
live_has "live: scripts/lib/perf_timer_gate.sh -> trusty-common" \
  trusty-common scripts/lib/perf_timer_gate.sh
live_has "live: trusty-mpm supervisor plist -> trusty-common" \
  trusty-common crates/trusty-mpm/deploy/supervisor/com.trusty.mpm.supervisor.plist
# Drift guard: the selector's copy of the scan scope equals what
# crates/trusty-common/src/launchd_labels/tests.rs walks and extracts.
LAUNCHD_TESTS="${REPO_ROOT}/crates/trusty-common/src/launchd_labels/tests.rs"
selector_list() {
  sed -n "s/^$1=\"\\(.*\\)\"\$/\\1/p" "${SCRIPT}" | tr ' ' '\n' | grep . | sort
}
scan_skips="$(awk '/^fn collect_scannable_files/ { f = 1 } f && /matches!\(/ { m = 1 } m { print } m && /\) \{/ { exit }' \
  "${LAUNCHD_TESTS}" | grep -oE '"[^"]+"' | tr -d '"' | sort)"
scan_names="$(awk '/let is_build_or_deploy/ { on = 1 } on { print } on && /;/ { exit }' "${LAUNCHD_TESTS}" |
  sed -nE 's/.*== "([^"]+)".*/\1/p; s/.*ends_with\("([^"]+)"\).*/*\1/p' | sort)"
scan_prefixes="$(grep -E 'const PREFIXES: &\[&str\]' "${LAUNCHD_TESTS}" | grep -oE '"[^"]+"' | tr -d '"' | sort)"
if [ "$(printf '%s\n' "${scan_skips}" | grep -c .)" -ge 5 ] &&
  [ "$(printf '%s\n' "${scan_names}" | grep -c .)" -ge 4 ] &&
  [ "$(printf '%s\n' "${scan_prefixes}" | grep -c .)" -ge 2 ]; then
  assert_eq "drift guard: LAUNCHD_SCAN_SKIP_DIRS == collect_scannable_files skips" \
    "${scan_skips}" "$(selector_list LAUNCHD_SCAN_SKIP_DIRS)"
  assert_eq "drift guard: LAUNCHD_SCAN_NAMES == collect_scannable_files kinds" \
    "${scan_names}" "$(selector_list LAUNCHD_SCAN_NAMES)"
  assert_eq "drift guard: LAUNCHD_SCAN_PREFIXES == extract_labels PREFIXES" \
    "${scan_prefixes}" "$(selector_list LAUNCHD_SCAN_PREFIXES)"
else
  fail "drift guard: could not read the launchd scan scope from ${LAUNCHD_TESTS}"
fi

echo
echo "${CASES} cases, ${FAILURES} failures"
[ "${FAILURES}" -eq 0 ]
