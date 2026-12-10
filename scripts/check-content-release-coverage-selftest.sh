#!/usr/bin/env bash
#
# check-content-release-coverage-selftest.sh — fixtures for the content
# release coverage gate (#11470).
#
# Why: the gate blocks a trusty-mpm release; a gate that cannot fail protects
#   nothing, so each verdict is driven here against a synthetic source tree
#   and a synthetic published set, with no network.
# What: case 1 replays 1.14.8 (requires owner-plain.md, newest published
#   lacks it) and must fail; case 2 a minimum above every published release
#   must fail; case 3 a covering release passes; case 4 a file served from
#   its pre-D07 supervisor path counts; case 5 a source with no
#   MIN_CONTENT_TAG cannot run (exit 2); case 6 a newest release that covers
#   everything over a minimum that lacks a file must fail and name the fix.
#   #12878: case 7 a newest release missing one Architect seed must fail,
#   naming the seed and the trusty-mpm version; case 8 a minimum missing a
#   seed skill (tm warns) passes; case 9 a minimum missing the CLAUDE.md
#   template (tm refuses) fails; case 10 an unresolvable seed table entry
#   cannot run (exit 2).
# Usage: bash scripts/check-content-release-coverage-selftest.sh
# Test: this IS the test; ci.yml runs it.

set -euo pipefail
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
GATE="${REPO_ROOT}/scripts/check-content-release-coverage.sh"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/coverage-selftest.XXXXXX")"
trap 'rm -rf "${WORK}"' EXIT
FAIL=0

# The seed files the fixture's seed tables name (#12878).
SEEDS=(instructions/architect/templates/CLAUDE.md instructions/architect/skills/tm-fleet-check.md
  instructions/architect/skills/architect-github.md instructions/architect/agents/runner.md)

# source <dir> <min-tag> — a minimal crates/trusty-mpm/src tree.
source_tree() {
  local src="$1/crates/trusty-mpm/src"
  local tier="${src}/core/project_skill_tier"
  mkdir -p "${src}/content" "${src}/core" "${tier}"
  printf '%s\n' '[package]' 'name = "trusty-mpm"' 'version = "9.8.7"' > "$1/crates/trusty-mpm/Cargo.toml"
  printf '%s\n' 'pub const CLAUDE_MD_TEMPLATE: &str = "architect/templates/CLAUDE.md";' \
    > "${tier}/architect_seed.rs"
  printf '%s\n' 'pub const SKILLS_DIR: &str = "architect/skills";' \
    'pub const FLEET_CHECK: ShippedSkill = ShippedSkill {' '    stem: "tm-fleet-check",' \
    '    previous: &[],' '};' 'pub const SHIPPED: &[ShippedSkill] = &[' '    FLEET_CHECK,' \
    '    // a comment line' '    first_release("architect-github"),' '];' \
    > "${tier}/architect_skills.rs"
  printf '%s\n' 'pub const AGENTS_DIR: &str = "architect/agents";' \
    'pub const SHIPPED_AGENTS: &[ShippedAgent] = &[' '    first_release("runner"),' '];' \
    > "${tier}/architect_agents.rs"
  [ -n "$2" ] && printf 'pub const MIN_CONTENT_TAG: &str = "%s";\n' "$2" > "${src}/content/min_content.rs"
  [ -n "$2" ] || : > "${src}/content/min_content.rs"
  printf '%s\n' 'pub const REQUIRED_INSTRUCTIONS: &[&str] = &[' '    "sections/core.md",' \
    '    "architect/identity.md",' '];' > "${src}/core/framework_content.rs"
  printf '%s\n' '        content_path: "output-styles/owner-plain.md",' > "${src}/core/bundle.rs"
}

# release <dir> <tag> <file>... — one published bundle carrying the files.
release() {
  local dir="$1" tag="$2"; shift 2
  local stage="${WORK}/stage-${tag}"
  mkdir -p "${dir}" "${stage}"
  for f in "$@"; do mkdir -p "${stage}/$(dirname "$f")"; : > "${stage}/$f"; done
  (cd "${stage}" && tar czf "${dir}/${tag}.tar.gz" "$@")
}

expect() {
  local name="$1" want="$2" rc=0; shift 2
  bash "${GATE}" "$@" > "${WORK}/out" 2>&1 || rc=$?
  if [ "${rc}" = "${want}" ]; then echo "ok   ${name} (exit ${rc})"
  else echo "FAIL ${name}: exit ${rc}, want ${want}"; sed 's/^/     /' "${WORK}/out"; FAIL=1; fi
}

source_tree "${WORK}/s1" content-v2.4.0
release "${WORK}/r1" content-v2.4.0 instructions/sections/core.md instructions/architect/identity.md
expect "1.14.8 replay: newest release lacks a required file" 1 \
  --source-root "${WORK}/s1" --releases-dir "${WORK}/r1"
grep -q "instructions/output-styles/owner-plain.md" "${WORK}/out" \
  || { echo "FAIL case 1 does not name the missing file"; FAIL=1; }

source_tree "${WORK}/s2" content-v2.5.0
expect "minimum above every published release" 1 \
  --source-root "${WORK}/s2" --releases-dir "${WORK}/r1"

release "${WORK}/r3" content-v2.5.0 instructions/sections/core.md \
  instructions/architect/identity.md instructions/output-styles/owner-plain.md "${SEEDS[@]}"
cp "${WORK}/r1/content-v2.4.0.tar.gz" "${WORK}/r3/"
expect "a covering release at the minimum" 0 \
  --source-root "${WORK}/s2" --releases-dir "${WORK}/r3"

release "${WORK}/r4" content-v2.5.0 instructions/sections/core.md \
  instructions/supervisor/identity.md instructions/output-styles/owner-plain.md "${SEEDS[@]}"
expect "a pre-D07 supervisor path counts" 0 \
  --source-root "${WORK}/s2" --releases-dir "${WORK}/r4"

source_tree "${WORK}/s5" ""
expect "no MIN_CONTENT_TAG" 2 --source-root "${WORK}/s5" --releases-dir "${WORK}/r3"

# #11470 F1: a host pinned to the minimum gets the minimum's files, so the
# minimum must carry them too, whatever the newest release carries.
expect "the minimum lacks a file the newest carries" 1 \
  --source-root "${WORK}/s1" --releases-dir "${WORK}/r3"
grep -q "raise MIN_CONTENT_TAG" "${WORK}/out" \
  || { echo "FAIL case 6 does not say to raise MIN_CONTENT_TAG"; FAIL=1; }

# #12878: the binary's seed list is checked against the newest release.
BASE=(instructions/sections/core.md instructions/architect/identity.md
  instructions/output-styles/owner-plain.md)
release "${WORK}/r7" content-v2.5.0 "${BASE[@]}" "${SEEDS[0]}" "${SEEDS[1]}" "${SEEDS[3]}"
expect "the newest release lacks an Architect seed" 1 \
  --source-root "${WORK}/s2" --releases-dir "${WORK}/r7"
grep -q "instructions/architect/skills/architect-github.md" "${WORK}/out" \
  && grep -q "trusty-mpm 9.8.7" "${WORK}/out" \
  || { echo "FAIL case 7 does not name the missing seed and the binary version"; FAIL=1; }

release "${WORK}/r8" content-v2.6.0 "${BASE[@]}" "${SEEDS[@]}"
cp "${WORK}/r7/content-v2.5.0.tar.gz" "${WORK}/r8/"
expect "the minimum lacks a seed skill the newest carries" 0 \
  --source-root "${WORK}/s2" --releases-dir "${WORK}/r8"

release "${WORK}/r9" content-v2.6.0 "${BASE[@]}" "${SEEDS[@]}"
release "${WORK}/r9" content-v2.5.0 "${BASE[@]}" "${SEEDS[1]}" "${SEEDS[2]}" "${SEEDS[3]}"
expect "the minimum lacks the CLAUDE.md template" 1 \
  --source-root "${WORK}/s2" --releases-dir "${WORK}/r9"
grep -q "instructions/architect/templates/CLAUDE.md" "${WORK}/out" \
  || { echo "FAIL case 9 does not name the template"; FAIL=1; }

source_tree "${WORK}/s10" content-v2.5.0
printf '%s\n' 'pub const AGENTS_DIR: &str = "architect/agents";' \
  'pub const SHIPPED_AGENTS: &[ShippedAgent] = &[' '    UNKNOWN,' '];' \
  > "${WORK}/s10/crates/trusty-mpm/src/core/project_skill_tier/architect_agents.rs"
expect "an unresolvable seed table entry" 2 \
  --source-root "${WORK}/s10" --releases-dir "${WORK}/r3"

[ "${FAIL}" -eq 0 ] && echo "check-content-release-coverage-selftest: all cases pass"
exit "${FAIL}"
