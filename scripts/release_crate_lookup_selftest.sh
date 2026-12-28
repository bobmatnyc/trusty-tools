#!/usr/bin/env bash
#
# release_crate_lookup_selftest.sh — the release checks on a crate outside
# crates/ (#14506).
#
# Why: trusty-summarizer-convert lives in workers/summarizer-convert, a
#   workspace of its own. Every release check looked only under crates/, so
#   0.3.0 was published without one. A check that starts to find the crate is
#   only worth having if it still fails on a wrong state.
# What: builds a git repo with a bare origin and copies of the real scripts:
#     crates/trusty-git-analytics      package `tga` (directory name differs)
#     crates/trusty-summarizer         the worker's path dependency
#     workers/summarizer-convert       package trusty-summarizer-convert
#     vendor/hnsw_rs                   excluded, no [workspace] table: vendored
#   and asserts exit status AND message of each check per state. Only `gh` and
#   `curl` are full stand-ins; `cargo` passes `metadata --no-deps` to the real
#   cargo, answers `package` with a small archive, and logs `publish`.
#     check-publish-ready.sh      pass, tag missing, version mismatch
#     check-tag-publish-parity.sh pass, tag missing, version mismatch, drift
#     preflight-publish.sh        pass, tag missing, version mismatch, dirty tree
#   The first two do not read the working tree's state; CHECK 3 of preflight
#   does, so only preflight has a dirty-tree case.
#   Then: unknown, ambiguous and unreadable lookups, the helpers those checks
#   call, and the steps a `<crate>-v<version>` tag starts in the workflows.
# Usage: bash scripts/release_crate_lookup_selftest.sh
#   SELFTEST_SCRIPTS=<dir> takes the scripts from another checkout's scripts/.
#   SELFTEST_RELEASE_YML=<file> takes release.yml from another checkout.
# Test: this IS the test; ci.yml's `parity-selftest` job runs it.
# Portability: bash 3.2 (macOS) and bash 5 (Linux CI); git, python3, cargo.

set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPTS="${SELFTEST_SCRIPTS:-${HERE}}"
RELEASE_YML="${SELFTEST_RELEASE_YML:-${HERE}/../.github/workflows/release.yml}"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/release-crate-lookup.XXXXXX")"
trap 'chmod -R u+rw "$WORK" 2>/dev/null; rm -rf "$WORK"' EXIT

export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR GITHUB_OUTPUT ALLOW_UNMERGED_PUBLISH PREFLIGHT_ALLOW_DETACHED
REAL_CARGO="$(command -v cargo)" || { echo "FAIL: cargo is not on PATH" >&2; exit 1; }
export REAL_CARGO WORK

PASSED=0
FAILED=0
CONVERT=trusty-summarizer-convert
R="${WORK}/repo"
g() { git -C "$R" "$@" > /dev/null 2>&1; }

# --- stand-ins -------------------------------------------------------------
mkdir -p "${WORK}/bin"
cat > "${WORK}/bin/gh" <<'STUB'
#!/usr/bin/env bash
# preflight CHECK 8 (#14243: no bypass): one green pre-publish run gated HEAD.
case "$*" in
  *" user "*) echo bobmatnyc ;;
  *"/pre-publish.yml/runs?"*) printf '{"workflow_runs":[{"id":7,"created_at":"2026-01-01T00:00:00Z","status":"completed","conclusion":"success","html_url":"https://gh/run/7","event":"workflow_dispatch","head_branch":"main","head_sha":"%s","head_repository":{"full_name":"bobmatnyc/trusty-tools"}}]}' "$(git rev-parse HEAD)" ;;
  *"/contents/.github/workflows/pre-publish.yml?"*) echo '{"sha":"ea48707508dc233b7fb3a43816ba29dcafde8607"}' ;;
  *"/actions/runs/7/jobs?"*) echo '{"jobs":[{"id":71,"name":"Resolve target commit","conclusion":"success","run_attempt":1}]}' ;;
  *"/check-runs/71/annotations"*) printf '[{"title":"Pre-publish gate target","message":"Verified commit %s"}]' "$(git rev-parse HEAD)" ;;
  *) exit 1 ;;
esac
STUB
# preflight CHECK 4: every version reads as not yet published.
cat > "${WORK}/bin/curl" <<'STUB'
#!/usr/bin/env bash
while [ $# -gt 0 ]; do [ "$1" = "-o" ] && : > "$2"; shift; done
printf 404
STUB
cat > "${WORK}/bin/cargo" <<'STUB'
#!/usr/bin/env bash
sub="$1"
case "$sub" in
  metadata)
    case " $* " in
      *" --no-deps "*) exec "$REAL_CARGO" "$@" ;;
    esac
    # publish-dry-run-order.sh's resolved graph: summarizer <- mcp.
    cat <<'JSON'
{"workspace_members":["mcp","sum"],
 "packages":[{"id":"mcp","name":"trusty-mcp","publish":null},{"id":"sum","name":"trusty-summarizer","publish":null}],
 "resolve":{"nodes":[{"id":"mcp","dependencies":[]},{"id":"sum","dependencies":["mcp"]}]}}
JSON
    ;;
  package)
    # Fails, as cargo does, for a package that is not in the cwd's workspace.
    pkg="$3"
    meta="$("$REAL_CARGO" metadata --no-deps --format-version 1 2>/dev/null)" || exit 101
    out="$(printf '%s' "$meta" | python3 -c '
import json, sys
m = json.load(sys.stdin)
for p in m["packages"]:
    if p["name"] == sys.argv[1]:
        print(m["target_directory"] + "/package/" + p["name"] + "-" + p["version"] + ".crate")' "$pkg")"
    [ -n "$out" ] || { echo "error: package ID specification \`${pkg}\` did not match any packages" >&2; exit 101; }
    mkdir -p "$(dirname "$out")" && echo x > "$out"
    ;;
  publish) echo "$*" >> "${WORK}/publish.log" ;;
  *) echo "cargo stand-in: unexpected '$*'" >&2; exit 97 ;;
esac
STUB
chmod +x "${WORK}/bin/"*
export PATH="${WORK}/bin:${PATH}"

# --- fixture ---------------------------------------------------------------
# crate <dir> <package> <version> [extra manifest text] — a bin-only crate.
crate() {
  mkdir -p "$R/$1/src"
  printf '[package]\nname = "%s"\nversion = "%s"\nedition = "2021"\n%b' "$2" "$3" "${4:-}" > "$R/$1/Cargo.toml"
  echo 'fn main() {}' > "$R/$1/src/main.rs"
}
changelog() { printf '# Changelog\n\n## [%s] - 2026-01-01\n' "$2" > "$R/$1/CHANGELOG.md"; }

ROOT_TOML='[workspace]
members = [
    "crates/*",
]
resolver = "2"
# Kept out of the workspace: "workers/not-this-one"
exclude = ["workers/okf-extract", "workers/summarizer-convert", # a ] comment
  "vendor/hnsw_rs"]
default-members = ["crates/trusty-summarizer"]
'

git init -q --bare -b main "${WORK}/origin.git"
git init -q -b main "$R"
g remote add origin "${WORK}/origin.git"
cp -R "$SCRIPTS" "$R/scripts"
printf '%s' "$ROOT_TOML" > "$R/Cargo.toml"
printf 'target/\n' > "$R/.gitignore"
crate crates/trusty-git-analytics tga 1.4.2
changelog crates/trusty-git-analytics 1.4.2
crate crates/trusty-summarizer trusty-summarizer 0.3.0
changelog crates/trusty-summarizer 0.3.0
crate vendor/hnsw_rs hnsw_rs 0.3.4
crate workers/okf-extract trusty-okf-xberg-worker 0.1.0 'publish = false\n[workspace]\n'
worker() { # <version>
  crate workers/summarizer-convert "$CONVERT" "$1" \
    '\n[workspace]\n\n[dependencies]\ntrusty-summarizer = { path = "../../crates/trusty-summarizer", version = "0.3" }\n'
}
worker 0.3.0
g add -A; g commit -qm "release 0.3.0"; g push -q origin main
BASE="$(git -C "$R" rev-parse HEAD)"

# reset — back to the released commit: no tags anywhere, main at BASE.
reset() {
  chmod -R u+rw "$R" 2> /dev/null
  g checkout -q -f main; g reset -q --hard "$BASE"; g clean -qfdx
  local t
  for t in $(git -C "$R" tag); do g tag -d "$t"; g push -q origin ":refs/tags/$t"; done
  g push -q -f origin main
}
tag() { g tag "$1"; g push -q origin "$1"; }

# expect <label> <exit> <fixed text in output> <command...>, run in the repo.
expect() {
  local label="$1" want="$2" text="$3" out rc=0
  shift 3
  out="$(cd "$R" && "$@" 2>&1)" || rc=$?
  if [ "$rc" -eq "$want" ] && [[ "$out" == *"$text"* ]]; then
    echo "  ok   ${label} (exit ${rc})"
    PASSED=$((PASSED + 1))
  else
    echo "  FAIL ${label}: exit ${rc}, wanted ${want} with '${text}'"
    tail -n 12 <<< "$out" | sed 's/^/         /'
    FAILED=$((FAILED + 1))
  fi
}
ready() { bash scripts/check-publish-ready.sh "$@"; }
parity() { bash scripts/check-tag-publish-parity.sh "$@"; }
preflight() { bash scripts/preflight-publish.sh "$@"; }

echo "correct state: tagged, merged, clean"
reset; tag "${CONVERT}-v0.3.0"; tag trusty-git-analytics-v1.4.2
expect "publish-ready passes for the worker" 0 "OK — ${CONVERT} 0.3.0 is safe to publish" ready "$CONVERT"
expect "parity passes for the worker" 0 "OK — ${CONVERT} 0.3.0 tag and publish commit agree" parity "$CONVERT"
expect "preflight passes for the worker" 0 "OK — ${CONVERT} 0.3.0 passed all 11 checks" preflight "$CONVERT"
expect "preflight SemVer line is a recorded skip" 0 "SKIP ${CONVERT}: no library target" preflight "$CONVERT"
expect "preflight CHECK 9 is a skip, not a pass" 0 "[SKIP] changelog-assembled: ${CONVERT} is outside crates/ and keeps no changelog" preflight "$CONVERT"
expect "preflight summary names the skip" 0 "NOTE — check 9 was skipped: ${CONVERT}" preflight "$CONVERT"
expect "preflight CHECK 9 still passes for a crates/ crate" 0 "[PASS] changelog-assembled" preflight tga
expect "publish-ready passes for a crate named unlike its directory" 0 "OK — trusty-git-analytics 1.4.2 is safe" ready tga
expect "parity passes for the same crate by directory" 0 "OK — tga 1.4.2" parity trusty-git-analytics
expect "preflight passes for the same crate" 0 "OK — tga 1.4.2 passed all 11 checks" preflight tga

echo "missing tag"
reset
expect "publish-ready refuses a missing tag" 1 "FAIL: GUARD 2 (version tag) — no pushed tag '${CONVERT}-v0.3.0'" ready "$CONVERT"
expect "parity refuses a missing tag" 1 "FAIL: TAG-MISSING" parity "$CONVERT"
expect "preflight refuses a missing tag" 1 "[FAIL] tag-exists: no local tag (${CONVERT}-v0.3.0)" preflight "$CONVERT"

echo "version mismatch: the manifest says 0.3.1, the tag says 0.3.0"
reset; worker 0.3.1; g commit -qam bump; g push -q origin main; tag "${CONVERT}-v0.3.0"
expect "publish-ready refuses the mismatch" 1 "no pushed tag '${CONVERT}-v0.3.1'" ready "$CONVERT"
expect "parity refuses the mismatch" 1 "Looked for: ${CONVERT}-v0.3.1" parity "$CONVERT"
expect "preflight refuses the mismatch" 1 "no local tag (${CONVERT}-v0.3.1)" preflight "$CONVERT"
expect "preflight refuses a version argument the manifest does not declare" 1 "[FAIL] version-arg" preflight "$CONVERT" 0.3.0

echo "other wrong states"
reset; tag "${CONVERT}-v0.3.0"; echo x > "$R/workers/summarizer-convert/stray.rs"
expect "preflight refuses a dirty tree" 1 "[FAIL] clean-tree" preflight "$CONVERT"
reset; tag "${CONVERT}-v0.3.0"; g commit -q --allow-empty -m later; g push -q origin main
expect "parity refuses a tag behind the publish commit" 1 "FAIL: TAG-DRIFT" parity "$CONVERT"
reset; mkdir -p "$R/workers/summarizer-convert/changelog.d"
printf 'Fixed\n\n- x\n' > "$R/workers/summarizer-convert/changelog.d/1-x.md"
expect "a stranded worker fragment is still a finding" 1 "STRANDED-FRAGMENTS" bash scripts/check-changelog-assembled.sh "$CONVERT"
reset; rm "$R/crates/trusty-summarizer/CHANGELOG.md"
expect "a crates/ crate with no changelog still fails" 1 "NO-SECTION" bash scripts/check-changelog-assembled.sh trusty-summarizer

echo "lookups that must not pass"
reset
expect "publish-ready: a crate that exists nowhere" 1 "no crate found matching 'no-such-crate'" ready no-such-crate
expect "parity: a crate that exists nowhere" 2 "no crate found matching 'no-such-crate'" parity no-such-crate
expect "preflight: a crate that exists nowhere" 2 "no crate found matching 'no-such-crate'" preflight no-such-crate
expect "SemVer gate: a crate that exists nowhere" 3 "'no-such-crate' is neither" bash scripts/check_semver.sh --crate no-such-crate
expect "a vendored crate is not a release crate" 1 "no crate found matching 'hnsw_rs'" ready hnsw_rs
expect "preflight: a publish = false worker is refused" 2 "is publish = false" preflight trusty-okf-xberg-worker
rm -r "$R/workers/summarizer-convert"
expect "an excluded directory that is absent finds nothing" 1 "no crate found matching '${CONVERT}'" ready "$CONVERT"

# undecided <label>: every script that looks a crate up must stop and say so.
undecided() {
  expect "$1: publish-ready stops" 1 "crate-lookup: ERROR" ready "$CONVERT"
  expect "$1: parity stops" 2 "crate-lookup: ERROR" parity "$CONVERT"
  expect "$1: preflight stops" 2 "crate-lookup: ERROR" preflight "$CONVERT"
  expect "$1: SemVer gate gives no verdict" 3 "crate-lookup: ERROR" bash scripts/check_semver.sh --crate "$CONVERT"
  expect "$1: changelog check stops" 2 "crate-lookup: ERROR" bash scripts/check-changelog-assembled.sh "$CONVERT"
  expect "$1: size check stops" 1 "crate-lookup: ERROR" bash scripts/check-crate-size.sh "$CONVERT" 0.3.0
  expect "$1: contract target stops" 1 "crate-lookup: ERROR" env INPUT_CRATE="$CONVERT" bash scripts/resolve_contract_target.sh --gate g
  expect "$1: dry-run order stops" 1 "crate-lookup: ERROR" bash scripts/publish-dry-run-order.sh --list-only "$CONVERT"
}
reset; tag "${CONVERT}-v0.3.0"; crate crates/other "$CONVERT" 0.3.0
undecided "two crates share the name"
reset; tag "${CONVERT}-v0.3.0"
printf '[workspace]\nmembers = ["crates/*"]\nexclude = ["workers/summarizer-convert"\n' > "$R/Cargo.toml"
expect "unterminated exclude list: publish-ready stops" 1 "crate-lookup: ERROR" ready "$CONVERT"
if [ "$(id -u)" -ne 0 ]; then
  reset; tag "${CONVERT}-v0.3.0"; chmod 000 "$R/workers/summarizer-convert/Cargo.toml"
  expect "unreadable worker manifest: publish-ready stops" 1 "crate-lookup: ERROR" ready "$CONVERT"
  reset; tag "${CONVERT}-v0.3.0"; chmod 000 "$R/Cargo.toml"
  expect "unreadable root manifest: parity stops" 2 "crate-lookup: ERROR" parity "$CONVERT"
  reset; tag "${CONVERT}-v0.3.0"; chmod 000 "$R/crates/trusty-summarizer/Cargo.toml"
  expect "unreadable crates/ manifest: parity stops" 2 "crate-lookup: ERROR" parity "$CONVERT"
fi

echo "what a ${CONVERT}-v* tag starts"
reset
expect "contract target: the worker resolves, no contracts.json" 10 "contracts=workers/summarizer-convert/contracts.json" \
  env REF_TYPE=tag REF_NAME="${CONVERT}-v0.3.0" bash scripts/resolve_contract_target.sh --gate g
expect "contract target: an unknown tag still fails" 1 "unknown crate 'no-such-crate'" \
  env REF_TYPE=tag REF_NAME=no-such-crate-v0.3.0 bash scripts/resolve_contract_target.sh --gate g
expect "SemVer gate: the worker is a recorded skip" 0 "0 crate(s) checked, 1 skipped" bash scripts/check_semver.sh --crate "$CONVERT"
expect "dry-run order: the worker comes after its dependencies" 0 "$(printf '  trusty-mcp\n  trusty-summarizer\n  %s' "$CONVERT")" \
  bash scripts/publish-dry-run-order.sh --list-only "$CONVERT"
expect "dry-run order: an unknown crate still fails" 1 "no publishable crates matched" bash scripts/publish-dry-run-order.sh --list-only no-such-crate
expect "dry-run order: a publish = false worker fails" 1 "no publishable crates matched" bash scripts/publish-dry-run-order.sh --list-only trusty-okf-xberg-worker
: > "${WORK}/publish.log"
expect "dry-run order: every step is a dry run" 0 "OK — every crate" bash scripts/publish-dry-run-order.sh "$CONVERT"
expect "dry-run order: the worker is named by its manifest" 0 \
  "publish --dry-run --manifest-path workers/summarizer-convert/Cargo.toml" cat "${WORK}/publish.log"

# release.yml's own step text, run in the fixture.
awk '/^      - name: Resolve crates.io package identity$/ { on = 1; next }
     on && /^      - / { exit }
     on && /^        run: [|]/ { run = 1; next }
     run && /^  [^ ]/ { exit }
     run { print substr($0, 11) }' "$RELEASE_YML" > "${WORK}/identity.tmpl"
identity() { # <crate>
  sed "s/\${{ needs.setup.outputs.crate }}/$1/" "${WORK}/identity.tmpl" > "${WORK}/identity.sh"
  GITHUB_OUTPUT=/dev/null bash "${WORK}/identity.sh"
}
expect "release.yml identity: the worker" 0 "pkg_name=${CONVERT} publishable=true" identity "$CONVERT"
expect "release.yml identity: a crates/ crate" 0 "crate=trusty-git-analytics pkg_name=tga publishable=true" identity trusty-git-analytics
expect "release.yml identity: a package name is not a tag prefix" 1 "::error::" identity tga
expect "release.yml identity: a crate that exists nowhere" 1 "::error::" identity no-such-crate

# A release branch: the commit is its tip, not on main.
ancestry() { bash scripts/check-tag-ancestry.sh --tag "$1" HEAD; }
reset; g checkout -q -b "release/${CONVERT}-0.3.1"; worker 0.3.1; g commit -qam rel
g push -q -f origin "release/${CONVERT}-0.3.1"
expect "tag ancestry: a worker release branch passes" 0 "workers/summarizer-convert/Cargo.toml version 0.3.1" ancestry "${CONVERT}-v0.3.1"
expect "tag ancestry: a version mismatch on the branch fails" 1 "says version 0.3.1, release wants 0.3.2" ancestry "${CONVERT}-v0.3.2"
expect "tag ancestry: an unknown crate on the branch fails" 1 "cannot read crates/no-such-crate/Cargo.toml" ancestry no-such-crate-v0.3.1
expect "tag ancestry: a package name is not a tag prefix" 1 "cannot read crates/tga/Cargo.toml" ancestry tga-v1.4.2

echo "this checkout"
# shellcheck disable=SC2016  # the inner bash expands these
expect "the real worker resolves to its directory" 0 "workers/summarizer-convert ${CONVERT}" \
  bash -c '. "$1/lib/crate_lookup.sh" && crate_lookup "$2" "$3"' _ "$SCRIPTS" "${HERE}/.." "$CONVERT"

echo "release_crate_lookup_selftest: ${PASSED} passed, ${FAILED} failed"
[ "$FAILED" -eq 0 ]
