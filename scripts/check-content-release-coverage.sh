#!/usr/bin/env bash
#
# check-content-release-coverage.sh — a trusty-mpm release needs content that
# is published (#11470).
#
# Why: trusty-mpm 1.14.8 required `instructions/output-styles/owner-plain.md`,
#   which no published content-v* release carried. Its bundle tests read the
#   repository's own content/ tree, so they passed; the binary failed on every
#   host pinned to the newest release, content-v2.4.0.
# What: reads MIN_CONTENT_TAG (crates/trusty-mpm/src/content/min_content.rs)
#   and the files tm requires (REQUIRED_INSTRUCTIONS in
#   core/framework_content.rs, every `content_path` in core/bundle.rs). It
#   finds the newest published, non-draft, non-pre-release content-v* release
#   (the one `tm content update` pins) and fails unless that release is at or
#   above MIN_CONTENT_TAG and its bundle carries every required file. The
#   bundle at MIN_CONTENT_TAG must be published and carry them too, because tm
#   accepts a pin at the minimum.
#   #12878: the Architect seed files count too, read from the tables the
#   binary loads them from (CLAUDE_MD_TEMPLATE in architect_seed.rs, SHIPPED
#   in architect_skills.rs, SHIPPED_AGENTS in architect_agents.rs), so there
#   is no second list. The newest release must carry every seed. The minimum
#   must carry the CLAUDE.md template, the one seed the Architect cannot run
#   without; tm warns about any other missing seed. Each failure names the
#   trusty-mpm version.
# Usage:
#   scripts/check-content-release-coverage.sh
#   scripts/check-content-release-coverage.sh --source-root DIR --releases-dir DIR
#   scripts/check-content-release-coverage.sh --print-seeds [--source-root DIR]
#     --releases-dir: a fixture of the published set, one <tag>.tar.gz per
#     release, every one counted as published (the selftest uses it).
#     --print-seeds: print the seed bundle paths and exit; the Rust test
#     the_release_gate_reads_the_binarys_seed_list_12878 pins it to seed_paths().
# Exit: 0 covered; 1 not covered; 2 the check could not run.
# Test: scripts/check-content-release-coverage-selftest.sh.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SOURCE_ROOT="${REPO_ROOT}"
RELEASES_DIR=""
PRINT_SEEDS=0
REPO="bobmatnyc/trusty-tools"

while [ $# -gt 0 ]; do
  case "$1" in
    --source-root) SOURCE_ROOT="$2"; shift 2 ;;
    --releases-dir) RELEASES_DIR="$2"; shift 2 ;;
    --print-seeds) PRINT_SEEDS=1; shift ;;
    *) echo "check-content-release-coverage: unknown argument $1" >&2; exit 2 ;;
  esac
done

bash "$(dirname "${BASH_SOURCE[0]}")/lib/require_full.sh" "$SOURCE_ROOT" || exit 2 # #14249
SRC="${SOURCE_ROOT}/crates/trusty-mpm/src"
TIER="${SRC}/core/project_skill_tier"

# const_str <file> <NAME> — the value of `pub const NAME: &str = "...";`.
const_str() {
  sed -n "s/^pub const $2: &str = \"\\([^\"]*\\)\";\$/\\1/p" "$1" | head -n 1
}

# table_names <file> <TABLE> <field> — each entry of `pub const TABLE: &[..] = &[`,
# in order: a `first_release("x")` entry is x; a `CONST` entry is the
# `<field>: "x"` of `const CONST: Shipped.. = Shipped.. {`. Exit 1 when an
# entry does not resolve.
table_names() {
  awk -v table="$2" -v field="$3" '
    $0 ~ "^(pub )?const [A-Z_]+: Shipped[A-Za-z]+ = Shipped[A-Za-z]+ [{]" {
      cur = $0; sub(/^(pub )?const /, "", cur); sub(/:.*/, "", cur); next
    }
    cur != "" && $0 ~ "^ *" field ": \"" {
      v = $0; sub("^ *" field ": \"", "", v); sub(/".*/, "", v); def[cur] = v; cur = ""; next
    }
    $0 ~ "^pub const " table ": &[[]" { inside = 1; next }
    inside && /^\];/ { inside = 0; next }
    inside {
      e = $0; sub(/\/\/.*/, "", e); gsub(/[ ,]/, "", e)
      if (e != "") order[++n] = e
    }
    END {
      for (i = 1; i <= n; i++) {
        e = order[i]
        if (e ~ /^first_release[(]"/) { sub(/^first_release[(]"/, "", e); sub(/"[)]$/, "", e); print e }
        else if (e in def) print def[e]
        else { print "unresolved table entry " e > "/dev/stderr"; bad = 1 }
      }
      if (n == 0) bad = 1
      exit bad
    }' "$1"
}

# seed_paths — every Architect seed as a bundle path, in the binary's order.
seed_paths() {
  local template skills_dir agents_dir name
  template="$(const_str "${TIER}/architect_seed.rs" CLAUDE_MD_TEMPLATE)"
  skills_dir="$(const_str "${TIER}/architect_skills.rs" SKILLS_DIR)"
  agents_dir="$(const_str "${TIER}/architect_agents.rs" AGENTS_DIR)"
  [ -n "${template}" ] && [ -n "${skills_dir}" ] && [ -n "${agents_dir}" ] || return 1
  echo "instructions/${template}"
  table_names "${TIER}/architect_skills.rs" SHIPPED stem > "${SEED_TMP}" || return 1
  while read -r name; do echo "instructions/${skills_dir}/${name}.md"; done < "${SEED_TMP}"
  table_names "${TIER}/architect_agents.rs" SHIPPED_AGENTS name > "${SEED_TMP}" || return 1
  while read -r name; do echo "instructions/${agents_dir}/${name}.md"; done < "${SEED_TMP}"
}

SEED_TMP="$(mktemp "${TMPDIR:-/tmp}/content-seeds.XXXXXX")"
trap 'rm -f "${SEED_TMP}"' EXIT
if ! SEEDS="$(seed_paths)"; then
  echo "[FAIL] content-coverage: cannot read the Architect seed list from ${TIER}" >&2
  exit 2
fi
if [ "${PRINT_SEEDS}" = 1 ]; then
  printf '%s\n' "${SEEDS}"
  exit 0
fi
BINARY_VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' "${SOURCE_ROOT}/crates/trusty-mpm/Cargo.toml" | head -n 1)"
BINARY_VERSION="trusty-mpm ${BINARY_VERSION:-(unknown version)}"
MIN_TAG="$(sed -n 's/^pub const MIN_CONTENT_TAG: &str = "\(content-v[0-9.]*\)";/\1/p' \
  "${SRC}/content/min_content.rs")"
if [ -z "${MIN_TAG}" ]; then
  echo "[FAIL] content-coverage: no MIN_CONTENT_TAG in ${SRC}/content/min_content.rs" >&2
  exit 2
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/content-coverage.XXXXXX")"
trap 'rm -rf "${WORK}" "${SEED_TMP}"' EXIT

# The required files, as bundle paths.
{
  sed -n '/^pub const REQUIRED_INSTRUCTIONS: &\[&str\] = &\[/,/^\];/p' \
    "${SRC}/core/framework_content.rs" | sed -n 's/^ *"\([^"]*\)",$/\1/p'
  sed -n 's/^ *content_path: "\([^"]*\)",$/\1/p' "${SRC}/core/bundle.rs"
} | sed 's|^|instructions/|' > "${WORK}/required.base"
# #12878: the template is required at every accepted pin; every seed at the newest.
printf '%s\n' "${SEEDS}" | head -n 1 >> "${WORK}/required.base"
sort -u "${WORK}/required.base" > "${WORK}/required"
printf '%s\n' "${SEEDS}" | cat - "${WORK}/required" | sort -u > "${WORK}/required.newest"
if [ ! -s "${WORK}/required" ]; then
  echo "[FAIL] content-coverage: read no required content paths from ${SRC}" >&2
  exit 2
fi

# version_key <tag> — a sortable key for content-vX.Y.Z.
version_key() {
  local v="${1#content-v}"
  IFS=. read -r a b c <<<"${v}"
  printf '%05d.%05d.%05d\n' "${a}" "${b}" "${c}"
}

# The published stable tags, one per line.
if [ -n "${RELEASES_DIR}" ]; then
  find "${RELEASES_DIR}" -maxdepth 1 -name 'content-v*.tar.gz' -exec basename {} .tar.gz \; \
    > "${WORK}/tags"
else
  if ! gh api --paginate "repos/${REPO}/releases?per_page=100" \
      --jq '.[] | select(.draft == false and .prerelease == false) | .tag_name' \
      > "${WORK}/all" 2> "${WORK}/gh.err"; then
    echo "[FAIL] content-coverage: could not list ${REPO} releases: $(cat "${WORK}/gh.err")" >&2
    exit 2
  fi
  grep -E '^content-v[0-9]+\.[0-9]+\.[0-9]+$' "${WORK}/all" > "${WORK}/tags" || true
fi

NEWEST=""
NEWEST_KEY=""
while read -r tag; do
  [ -n "${tag}" ] || continue
  key="$(version_key "${tag}")"
  if [ -z "${NEWEST_KEY}" ] || [[ "${key}" > "${NEWEST_KEY}" ]]; then
    NEWEST="${tag}"; NEWEST_KEY="${key}"
  fi
done < "${WORK}/tags"

if [ -z "${NEWEST}" ]; then
  echo "[FAIL] content-coverage: no published content-v* release exists" >&2
  exit 1
fi
if [[ "${NEWEST_KEY}" < "$(version_key "${MIN_TAG}")" ]]; then
  echo "[FAIL] content-coverage: trusty-mpm needs ${MIN_TAG} (MIN_CONTENT_TAG), but the newest" >&2
  echo "       published content release is ${NEWEST}; publish ${MIN_TAG} first." >&2
  exit 1
fi

# fetch_bundle <tag> — the bundle's path on stdout; exit 2 when it cannot be had.
fetch_bundle() {
  if [ -n "${RELEASES_DIR}" ]; then
    echo "${RELEASES_DIR}/$1.tar.gz"
    return 0
  fi
  if ! gh release download "$1" -R "${REPO}" -p "$1.tar.gz" -D "${WORK}" --clobber \
      2> "${WORK}/gh.err"; then
    echo "[FAIL] content-coverage: could not download $1: $(cat "${WORK}/gh.err")" >&2
    return 2
  fi
  echo "${WORK}/$1.tar.gz"
}

# A required file may still be served from its pre-D07 path
# (architect_compat::legacy_instruction_path): architect/<f> from
# supervisor/<f>, and the Architect style from the supervisor style.
legacy_path() {
  case "$1" in
    instructions/architect/*) echo "instructions/supervisor/${1#instructions/architect/}" ;;
    instructions/output-styles/trusty-mpm-architect.md)
      echo "instructions/output-styles/trusty-mpm-supervisor.md" ;;
  esac
}

# missing_in <bundle> [list] — the files of list (default: required) the bundle
# lacks, one per line.
missing_in() {
  local path legacy
  tar tzf "$1" | sed 's|^\./||' | sort -u > "${WORK}/carried"
  while read -r path; do
    grep -qxF "${path}" "${WORK}/carried" && continue
    legacy="$(legacy_path "${path}")"
    [ -n "${legacy}" ] && grep -qxF "${legacy}" "${WORK}/carried" && continue
    echo "${path}"
  done < "${2:-${WORK}/required}"
}

BUNDLE="$(fetch_bundle "${NEWEST}")" || exit 2
MISSING="$(missing_in "${BUNDLE}" "${WORK}/required.newest")"
if [ -n "${MISSING}" ]; then
  echo "[FAIL] content-coverage: ${NEWEST}, the newest published content release, lacks files" >&2
  echo "       ${BINARY_VERSION} requires (Architect seeds included); publish a content" >&2
  echo "       release that carries them and raise MIN_CONTENT_TAG to it:" >&2
  printf '%s\n' "${MISSING}" | sed 's/^/         /' >&2
  exit 1
fi

# #11470 F1: tm accepts any pin at or above MIN_CONTENT_TAG, so a host pinned
# to the minimum itself must find every required file there too.
if [ "${MIN_TAG}" != "${NEWEST}" ]; then
  if ! grep -qxF "${MIN_TAG}" "${WORK}/tags"; then
    echo "[FAIL] content-coverage: ${MIN_TAG} (MIN_CONTENT_TAG) is not a published content" >&2
    echo "       release; raise MIN_CONTENT_TAG to a published release that carries every" >&2
    echo "       required file." >&2
    exit 1
  fi
  BUNDLE="$(fetch_bundle "${MIN_TAG}")" || exit 2
  MISSING="$(missing_in "${BUNDLE}")"
  if [ -n "${MISSING}" ]; then
    echo "[FAIL] content-coverage: ${MIN_TAG}, the MIN_CONTENT_TAG release, lacks files ${BINARY_VERSION}" >&2
    echo "       requires, so a host pinned to it breaks; raise MIN_CONTENT_TAG to a release" >&2
    echo "       that carries them (${NEWEST} does):" >&2
    printf '%s\n' "${MISSING}" | sed 's/^/         /' >&2
    exit 1
  fi
fi

CHECKED="${NEWEST}"
[ "${MIN_TAG}" = "${NEWEST}" ] || CHECKED="${NEWEST} and ${MIN_TAG}"
echo "[PASS] content-coverage: ${CHECKED} (MIN_CONTENT_TAG ${MIN_TAG}) carry all $(wc -l < "${WORK}/required" | tr -d ' ') required files; ${NEWEST} carries all $(printf '%s\n' "${SEEDS}" | wc -l | tr -d ' ') Architect seeds ${BINARY_VERSION} loads" >&2
