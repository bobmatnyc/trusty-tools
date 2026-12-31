#!/usr/bin/env bash
# scripts/bump-version.sh
#
# Why: trusty-tools releases each crate independently (tag `<prefix>-v<version>`),
# and the manual ritual — read the current version, hand-compute the next semver,
# edit Cargo.toml, regenerate the unreleased CHANGELOG section, then recall the
# exact tag/push commands — is error-prone. This helper does the mechanical bump
# and changelog staging, then PRINTS (never runs) the tag/push commands so the
# human stays in the loop per the repo's manual-tag release convention.
#
# What: Given a crate directory under crates/ and a bump level
# (major|minor|patch), reads the package `version = "X.Y.Z"` from
# crates/<crate-dir>/Cargo.toml, computes the next semver, edits that line in
# place, runs `cargo update -p <package-name> --precise <next>` so
# Cargo.lock's entry for that package matches the bumped manifest (issue
# #3199 — every release PR previously failed CI's `--locked` build until a
# human pushed a manual lock-sync follow-up commit), then calls
# scripts/assemble-changelog.sh <crate-dir> <next> to fold the crate's
# per-PR `changelog.d/` fragments into a `## [<next>]` CHANGELOG section and
# delete the consumed fragments (issue #4476). For every current crate the tag
# prefix equals the crate-dir name (tag_prefix_for() is the single,
# easy-to-extend place that derives it). Finally it prints — but does NOT
# execute — the `git tag` and `git push` commands.
#
# FRAGMENT CONSUMPTION IS THE RELEASE CUT'S JOB, AND ONLY ITS JOB (#5674).
# Assembly used to run unconditionally, right after `cargo update`, with no way
# to ask for a bump without it. That is correct at a release cut and wrong every
# other time: a bump landing in the same PR as its source change — a
# cargo-semver-checks BREAK forcing one mid-PR, say — ate four in-flight
# fragments on PR #5673, and `scripts/check_changelog_fragment.sh` then failed
# that PR for lacking a fragment this script had just deleted. The repair was
# manual (commit 879b5fe2 restored the fragments and reverted the CHANGELOG
# section).
#
# `--no-changelog` is the opt-OUT, deliberately not an opt-in. A forgotten
# opt-out costs a red gate on the PR — loud, and the fragments are recoverable
# from git. A forgotten opt-in would publish a release whose CHANGELOG has no
# section for it, which nothing checks and nobody sees until a reader looks for
# an entry that is not there. The default therefore stays exactly what the
# release path already relies on.
#
# Test: scripts/bump_version_selftest.sh drives the real script against a
# throwaway workspace (WORKSPACE_ROOT derives from the script's own location)
# with a stub `cargo` on PATH, and asserts both directions: the default consumes
# fragments and writes the section, --no-changelog bumps the manifest and leaves
# changelog.d/ untouched. `bash -n` and `shellcheck` cover syntax and lint.
#
# Usage:
#   scripts/bump-version.sh <crate-dir> <major|minor|patch> [--no-changelog]
#
# Example:
#   scripts/bump-version.sh trusty-search patch
#   scripts/bump-version.sh trusty-git-analytics minor
#   scripts/bump-version.sh trusty-review minor --no-changelog

set -euo pipefail

WORKSPACE_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# Why: keep a single place where the release tag prefix is derived so it is easy
# to extend if a crate ever needs a prefix that differs from its directory name.
# For every CURRENT crate the tag prefix IS the crate directory name — including
# trusty-git-analytics, whose tags are `trusty-git-analytics-v*` (the cargo
# *package* short-name `tga` is never used as a tag prefix). The caller already
# passes the crate-dir, so today this is an identity mapping.
# What: prints the tag prefix for a given crate-dir.
tag_prefix_for() {
  local crate_dir="$1"
  echo "${crate_dir}"
}

# #13646: a crate version is X.Y.Z or X.Y.Z-<prerelease> (e.g. 2.0.0-rc.1);
# prerelease identifiers are dot-separated [0-9A-Za-z-] runs. Anything else is
# refused, never guessed at.
SEMVER_RE='^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$'

usage() {
  echo "Usage: scripts/bump-version.sh <crate-dir> <major|minor|patch> [--no-changelog]" >&2
  echo "" >&2
  echo "  <crate-dir>            directory under crates/ (e.g. trusty-search)" >&2
  echo "  <major|minor|patch>    semver component to increment" >&2
  echo "                         (a prerelease such as 2.0.0-rc.1 plus any bump finalizes to 2.0.0)" >&2
  echo "  --no-changelog         bump the manifest only; leave changelog.d/ alone" >&2
  echo "" >&2
  echo "Reads the package version from crates/<crate-dir>/Cargo.toml, bumps it," >&2
  echo "syncs Cargo.lock (cargo update -p <package> --precise <next>), assembles" >&2
  echo "the crate's changelog.d/ fragments into a [<next>] CHANGELOG section, and" >&2
  echo "PRINTS the tag/push commands for you to run (it never tags or pushes)." >&2
  echo "" >&2
  echo "Pass --no-changelog when the bump lands in the same PR as the source" >&2
  echo "change it accompanies: the fragments belong to work still in flight, and" >&2
  echo "consuming them fails that PR's changelog-fragment gate (issue #5674)." >&2
  echo "A release cut takes no flag — assembly is what it is for." >&2
  exit 2
}

# Why: the package version is the FIRST `version = "..."` line in a crate
# Cargo.toml (it sits in the [package] table, above any dependency version
# pins). Anchoring on the first occurrence avoids accidentally matching a
# dependency's `version = "..."`.
# What: prints the X.Y.Z string from crates/<crate-dir>/Cargo.toml, or fails.
read_package_version() {
  local manifest="$1"
  local version
  # `|| true`: no match must reach the ERROR below, not die silently under
  # pipefail + errexit (#13646).
  version="$(grep -m1 -E '^version[[:space:]]*=[[:space:]]*"[0-9][^"]*"' "${manifest}" \
    | sed -E 's/^version[[:space:]]*=[[:space:]]*"([^"]*)".*/\1/' || true)"
  if [[ -z "${version}" ]] || ! [[ "${version}" =~ ${SEMVER_RE} ]]; then
    echo "ERROR: could not find a package version (version = \"X.Y.Z[-prerelease]\") in ${manifest}" >&2
    return 1
  fi
  echo "${version}"
}

# Why: `cargo update -p <name>` needs the crate's cargo PACKAGE name, which can
# differ from its crates/ directory name (e.g. crates/trusty-git-analytics has
# package name "tga" — see tag_prefix_for() above). By Cargo convention the
# [package] table is always the first table in a manifest, so the FIRST
# `name = "..."` line is the package name — the same first-occurrence anchor
# read_package_version() relies on for the version line just below it.
# What: prints the crate's cargo package name from crates/<crate-dir>/Cargo.toml,
# or fails.
read_package_name() {
  local manifest="$1"
  local name
  name="$(grep -m1 -E '^name[[:space:]]*=[[:space:]]*"[^"]+"' "${manifest}" \
    | sed -E 's/^name[[:space:]]*=[[:space:]]*"([^"]+)".*/\1/')"
  if [[ -z "${name}" ]]; then
    echo "ERROR: could not find a package name (name = \"...\") in ${manifest}" >&2
    return 1
  fi
  echo "${name}"
}

# Why: centralise the semver arithmetic so it is unit-testable in isolation.
# What: given X.Y.Z and a level, returns the next version (resetting lower
# components: a minor bump zeroes patch; a major bump zeroes minor and patch).
bump_semver() {
  local current="$1" level="$2"
  local core pre major minor patch
  core="${current%%-*}"
  pre=""
  [[ "${current}" == *-* ]] && pre="${current#*-}"
  IFS='.' read -r major minor patch <<<"${core}"
  # A prerelease finalizes (npm semantics, #13646): when the level's component
  # is already the one the prerelease leads up to, the bump just drops the
  # prerelease (2.0.0-rc.1 + major|minor|patch -> 2.0.0; 1.2.3-rc.1 + patch ->
  # 1.2.3). Otherwise it bumps as usual (1.2.3-rc.1 + minor -> 1.3.0).
  case "${level}" in
    major)
      if [[ -n "${pre}" && "${minor}" -eq 0 && "${patch}" -eq 0 ]]; then :
      else major=$((major + 1)); minor=0; patch=0; fi ;;
    minor)
      if [[ -n "${pre}" && "${patch}" -eq 0 ]]; then :
      else minor=$((minor + 1)); patch=0; fi ;;
    patch)
      if [[ -n "${pre}" ]]; then :
      else patch=$((patch + 1)); fi ;;
    *)
      echo "ERROR: invalid bump level '${level}' (expected major|minor|patch)" >&2
      return 1
      ;;
  esac
  echo "${major}.${minor}.${patch}"
}

# Why: edit only the package version line, leaving dependency pins untouched.
# What: rewrites the FIRST matching `version = "<old>"` line to <new> in place.
# Robustness details:
#   - The match is RIGHT-anchored (`"<old>"$`) so a trailing-comment-free
#     package version line matches exactly and a longer string such as
#     "<old>-beta" never matches.
#   - `old` is regex-escaped before being interpolated into awk's `~` pattern,
#     so the dots in a semver like 1.2.3 match literal dots (awk treats `.` as
#     "any char" otherwise).
#   - The replacement uses index()/substr() (literal), not sub() (regex), so
#     the new version is inserted verbatim with no metacharacter surprises.
#   - The temp file is created in the SAME directory as the manifest so `mv` is
#     a guaranteed-atomic rename (never a cross-filesystem copy), and a trap
#     removes it if awk fails or the process is interrupted under `set -e`.
write_package_version() {
  local manifest="$1" old="$2" new="$3"
  local tmp="${manifest}.bump.$$"
  # shellcheck disable=SC2064  # expand tmp now so the trap targets this exact file
  trap "rm -f '${tmp}'" RETURN
  awk -v old="${old}" -v new="${new}" '
    BEGIN {
      # Escape regex metacharacters in old so dots match literally.
      old_re = old
      gsub(/[][(){}.^$*+?|\\]/, "\\\\&", old_re)
    }
    !done && $0 ~ "^version[[:space:]]*=[[:space:]]*\"" old_re "\"$" {
      pos = index($0, "\"" old "\"")
      if (pos > 0) {
        $0 = substr($0, 1, pos - 1) "\"" new "\"" substr($0, pos + length(old) + 2)
        done = 1
      }
    }
    { print }
  ' "${manifest}" >"${tmp}"
  mv "${tmp}" "${manifest}"
}

main() {
  # #5674: `--no-changelog` is the only flag, and it may sit anywhere in the
  # argument list. Everything else is positional, exactly as before.
  local assemble_changelog=1
  local arg
  local -a positional=()
  for arg in "$@"; do
    case "${arg}" in
      --no-changelog) assemble_changelog=0 ;;
      -*)
        echo "ERROR: unknown option '${arg}'" >&2
        usage
        ;;
      *) positional+=("${arg}") ;;
    esac
  done
  # `${a[@]+"${a[@]}"}` — bash 3.2 treats an empty array as unbound under
  # `set -u`, and the no-argument case must reach usage(), not a crash.
  set -- ${positional[@]+"${positional[@]}"}

  [[ $# -ne 2 ]] && usage

  local crate_dir="$1" level="$2"

  case "${level}" in
    major | minor | patch) ;;
    *)
      echo "ERROR: invalid bump level '${level}' (expected major|minor|patch)" >&2
      usage
      ;;
  esac

  # #14249: before any write; cargo drops Cargo.lock entries in a sparse worktree
  bash "${WORKSPACE_ROOT}/scripts/lib/require_full.sh" "${WORKSPACE_ROOT}" || exit 2

  local crate_path="${WORKSPACE_ROOT}/crates/${crate_dir}"
  if [[ ! -d "${crate_path}" ]]; then
    echo "ERROR: crate directory not found: crates/${crate_dir}" >&2
    exit 1
  fi

  local manifest="${crate_path}/Cargo.toml"
  if [[ ! -f "${manifest}" ]]; then
    echo "ERROR: Cargo.toml not found: crates/${crate_dir}/Cargo.toml" >&2
    exit 1
  fi

  # Pre-flight (BEFORE mutating any Cargo.toml): the changelog assembler must
  # exist and be executable. Failing here keeps the repo unmodified rather than
  # leaving it half-bumped (version edited but CHANGELOG never staged).
  # Skipped under --no-changelog, which never calls the assembler at all.
  local changelog_script="${WORKSPACE_ROOT}/scripts/assemble-changelog.sh"
  if [[ "${assemble_changelog}" -eq 1 && ! -x "${changelog_script}" ]]; then
    echo "ERROR: ${changelog_script} is missing or not executable — refusing to" >&2
    echo "       bump ${manifest} to avoid leaving the repo half-bumped." >&2
    exit 1
  fi

  local current next prefix
  current="$(read_package_version "${manifest}")"
  next="$(bump_semver "${current}" "${level}")"
  prefix="$(tag_prefix_for "${crate_dir}")"

  # Defensive no-op guard: a computed version equal to the current one means
  # nothing would change — abort rather than print a misleading "Bumped" line.
  if [[ "${next}" == "${current}" ]]; then
    echo "ERROR: computed version ${next} equals current version ${current}; nothing to bump" >&2
    exit 1
  fi

  # Pre-flight the changelog assembly BEFORE mutating anything (issue #4476).
  # The old flow discovered changelog problems only AFTER Cargo.toml had already
  # been bumped, leaving the repo half-bumped and the operator holding a "do NOT
  # re-run this script" warning. Validating first — fragments exist, categories
  # are known, no leftover `## [Unreleased]` section, `[next]` not already cut —
  # means a changelog problem costs nothing to recover from.
  if [[ "${assemble_changelog}" -eq 1 ]]; then
    if ! "${changelog_script}" "${crate_dir}" "${next}" --check; then
      echo "ERROR: changelog pre-flight failed for crates/${crate_dir}." >&2
      echo "       Nothing has been modified — fix the fragments and re-run." >&2
      exit 1
    fi
  fi

  write_package_version "${manifest}" "${current}" "${next}"

  # Verify the rewrite actually landed: a silent awk non-match (e.g. an
  # unexpected manifest layout) must abort here instead of printing "Bumped".
  #
  # Why flexible whitespace: write_package_version()/read_package_version()
  # already tolerate arbitrary spacing around `=` (`[[:space:]]*`) because some
  # crate manifests use column-aligned fields, e.g. `version     = "0.6.4"` in
  # crates/trusty-review/Cargo.toml. This check used to be a literal
  # `grep -qF "version = \"${next}\""` (single space only), which produced a
  # false-negative "ERROR: version rewrite failed" on trusty-review's aligned
  # Cargo.toml during the 0.6.4 patch release even though the awk rewrite above
  # succeeded — see issue #1888. Match with the same [[:space:]]* tolerance the
  # rest of this script uses so the verification can't diverge from the write.
  local next_re="${next//./\\.}"
  if ! grep -qE "^version[[:space:]]*=[[:space:]]*\"${next_re}\"" "${manifest}"; then
    echo "ERROR: version rewrite failed — ${manifest} still contains ${current}" >&2
    exit 1
  fi
  echo "Bumped crates/${crate_dir}/Cargo.toml: ${current} -> ${next} (${level})" >&2

  # Sync Cargo.lock to the bumped manifest (issue #3199): CI's --locked builds
  # reject a Cargo.lock whose entry for this package still pins the OLD
  # version, and until this step existed a human had to notice the failure and
  # push a manual `cargo update -p <crate> --precise <version>` follow-up
  # commit on every release PR. Resolve the cargo PACKAGE name (not the
  # crates/ directory name — they differ for trusty-git-analytics/"tga") and
  # run the equivalent update here so the release PR is --locked-clean on the
  # first push.
  local pkg_name
  pkg_name="$(read_package_name "${manifest}")"
  if ! command -v cargo >/dev/null 2>&1; then
    echo "ERROR: cargo not found on PATH — cannot sync Cargo.lock for package" >&2
    echo "       '${pkg_name}' (crates/${crate_dir}). crates/${crate_dir}/Cargo.toml" >&2
    echo "       has ALREADY been bumped to ${next}; install/enable cargo, then run" >&2
    echo "       this from ${WORKSPACE_ROOT} before committing:" >&2
    echo "         cargo update -p ${pkg_name} --precise ${next}" >&2
    echo "       Skipping this will fail CI's --locked build." >&2
    exit 1
  fi
  echo "Syncing Cargo.lock: cargo update -p ${pkg_name} --precise ${next} ..." >&2
  if ! (cd "${WORKSPACE_ROOT}" && cargo update -p "${pkg_name}" --precise "${next}"); then
    echo "ERROR: cargo update -p ${pkg_name} --precise ${next} failed. Note:" >&2
    echo "       crates/${crate_dir}/Cargo.toml has ALREADY been bumped to ${next} —" >&2
    echo "       resolve the Cargo.lock issue manually before committing, or run" >&2
    echo "       \`git checkout crates/${crate_dir}/Cargo.toml\` to start over." >&2
    exit 1
  fi

  # Assemble the crate's per-PR changelog fragments into a [next] section and
  # delete the consumed fragments (issue #4476). The pre-flight above already
  # validated this exact operation, so a failure here is unexpected rather than
  # routine — but it is still fatal, and the fragments are left untouched on
  # any failure path inside the assembler.
  if [[ "${assemble_changelog}" -eq 1 ]]; then
    echo "Assembling CHANGELOG section from changelog.d/ fragments ..." >&2
    "${changelog_script}" "${crate_dir}" "${next}"
  else
    echo "Skipping changelog assembly (--no-changelog): crates/${crate_dir}/changelog.d/" >&2
    echo "fragments are left in place for the release cut to consume." >&2
  fi

  # No duplicate-`## [Unreleased]`-heading stopgap is needed any more. The old
  # one (issue #2793) existed because generate-changelog.sh ran
  # `git cliff --unreleased --prepend`, which blindly stacked a fresh
  # `## [Unreleased]` on top of whatever hand-written draft was already there.
  # assemble-changelog.sh never emits an `[Unreleased]` heading into the file at
  # all — fragments ARE the unreleased set — and its pre-flight refuses to run
  # while a leftover one survives. The failure mode is not reachable.

  # Print — but DO NOT RUN — the manual tag/push commands (human stays in loop).
  # Under --no-changelog there is no CHANGELOG.md edit to stage and no release
  # to tag: the bump rides along in the PR that carries the source change, so
  # naming a tag here would invite one to be cut off an unmerged branch.
  local tag="${prefix}-v${next}"
  echo "" >&2
  echo "Next steps (review, then run these yourself):" >&2
  echo "" >&2
  if [[ "${assemble_changelog}" -eq 1 ]]; then
    echo "  git add crates/${crate_dir}/Cargo.toml crates/${crate_dir}/CHANGELOG.md Cargo.lock" >&2
    echo "  git commit -m \"chore(release): ${crate_dir} ${next}\"" >&2
    echo "  git tag ${tag}" >&2
    echo "  git push origin ${tag}" >&2
  else
    echo "  git add crates/${crate_dir}/Cargo.toml Cargo.lock" >&2
    echo "  git commit -m \"chore: bump ${crate_dir} to ${next}\"" >&2
    echo "" >&2
    echo "No tag: --no-changelog bumps the manifest only. The release cut runs" >&2
    echo "this script WITHOUT that flag, which assembles the fragments — the" >&2
    echo "ones this run left in place — and prints the tag commands." >&2
  fi
}

main "$@"
