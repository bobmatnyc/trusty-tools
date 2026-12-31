#!/usr/bin/env bash
#
# check-pr-version-bump.sh — pre-merge half of the version-parity gate
# (issue #4421; original defect class #3366).
#
# Why: `scripts/check-version-parity.sh` runs on PUSH TO MAIN ONLY, so drift is
#   only ever caught AFTER it lands. A crate sails through review fully green
#   and main goes red minutes later. It recurred TWICE on 2026-07-30 alone
#   (`trusty-installer 0.4.10` at 6078b21c, nine consecutive red runs;
#   `trusty-agents-common 0.3.0` at e8f30ef0, hours after the first fix). #3366
#   proposed a merge-time guard and was closed without one being written, which
#   is why the hole kept producing incidents.
#
#   #4421 offered three options. This implements the SECOND — the lighter
#   PR-time check — and the post-merge tarball diff stays exactly as it is:
#
#     1. Run the full parity check on PRs. Rejected: it downloads and diffs the
#        published tarball for every publishable crate against the PR's tree,
#        so a PR that touches nothing publishable still pays the whole cost,
#        and it fails CLOSED on registry trouble — one crates.io hiccup would
#        block every open PR. It also mis-fires on a merge train, where crate
#        N's parity depends on crate N-1 having landed.
#     2. (chosen) Fail when a PR changes `crates/<X>/src/**` without bumping
#        `crates/<X>/Cargo.toml`'s version AND that version is already live on
#        crates.io. This is exactly the shape of both 07-30 recurrences,
#        needs one sparse-index GET per touched crate (no tarballs), is
#        deterministic from the diff, and answers a question that is TRUE of
#        the PR itself rather than of a moving main.
#     3. Keep it post-merge but louder. Rejected as the primary remedy: main
#        still goes red, which is the cost #4421 is about. (The louder half
#        landed anyway — see ci.yml's notify job, #4179.)
#
# SOURCE CLASSIFICATION (#5765): what counts as `crates/<X>/src/**` is
#   `scripts/lib/source_class.sh`, shared with
#   `scripts/check_changelog_fragment.sh`. Read that file's THE RULING section
#   before changing this gate's reach — it records why this gate counts a test
#   file as source and the changelog gate does not, which is the disagreement
#   the shared definition exists to keep deliberate.
#
# What: for every crate whose `crates/<X>/src/**` changed between the merge
#   base and HEAD:
#     - crate absent at HEAD (deleted by the PR)  -> SKIP
#     - `publish = false`                          -> SKIP
#     - version differs from the merge base        -> PASS (bumped)
#     - version unchanged, not live on crates.io   -> PASS (nothing to drift from)
#     - version unchanged, ALREADY live            -> FAIL (the #3366 defect)
#     - crates.io unreachable                      -> WARN, does not fail
#
#   The unreachable case deliberately does NOT fail. This gate is a pre-merge
#   EARLY WARNING; `scripts/check-version-parity.sh` on main remains the
#   fail-closed authority, so a registry outage costs late detection (today's
#   status quo) instead of blocking every PR in the repo.
#
# ATTRIBUTION (issue #4688). `PR_VERSION_BUMP_BASE` must name the base BRANCH
#   as it exists NOW (`origin/main`), never a frozen commit SHA. The gate blames
#   whatever `git merge-base BASE HEAD`..HEAD contains, so the base ref decides
#   which commits are "the PR's". `github.event.pull_request.base.sha` — what
#   this gate originally used — is the base tip recorded when the PR was last
#   opened/synchronized, and it goes stale the moment anything else merges.
#   Meanwhile `actions/checkout` resolves a `pull_request` event to
#   `refs/pull/N/merge`, whose first parent is CURRENT main. Pair a stale base
#   with a current merge ref and the diff spans every commit main took in
#   between, so the gate reports another author's crate as this PR's drift.
#
#   That is not hypothetical: run 30839255128 failed PR #4666 — a docs-only
#   change to two files under docs/specs/ — with
#   `[FAIL] trusty-common 0.27.0`, because its merge base resolved to
#   4e7d7073, ~20 commits behind main. Rebasing "fixed" it only by moving the
#   base past the innocent commits. Against the live branch tip the merge base
#   IS main's tip (the merge ref's own first parent), so the diff is exactly
#   what the PR contributes to the merged result — no more, no less.
#
#   Keeping the MERGE REF as HEAD is deliberate and separate from the base
#   question: it evaluates the post-merge tree, so a PR that touches
#   `crates/X/src/**` while main independently bumps X reads the bumped version
#   and passes, which checking the raw PR head would get wrong.
#
# Usage:
#   PR_VERSION_BUMP_BASE=<base-branch-ref> bash scripts/check-pr-version-bump.sh
#
# Exit: 0 when every touched crate is clear (or only warnings were raised);
#   1 when at least one crate changed source under an already-published version,
#   or when the diff resolved to zero paths at all (the #4618 scan floor — see
#   the inline note in `main`).
#
# Test: scripts/check-ci-helpers-selftest.sh (`check-pr-version-bump:` cases)
#   exercises the crate-extraction and version-decision logic against synthetic
#   diffs with the registry lookup stubbed; the live crates.io path is covered
#   by running this script against a real branch (see the #4421 PR body). The
#   shared path classification has its own fixtures in
#   scripts/check_source_class_selftest.sh.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=lib/source_class.sh
. "$(dirname "${BASH_SOURCE[0]}")/lib/source_class.sh"
bash "$(dirname "${BASH_SOURCE[0]}")/lib/require_full.sh" "$REPO_ROOT" || exit 2 # #14249
cd "${REPO_ROOT}"

BASE="${PR_VERSION_BUMP_BASE:-origin/main}"

# PACKAGE_FIELD_AWK — read one [package] field of a Cargo manifest in ONE
# process. Every manifest read in this file goes through it.
#
# Why: the three readers this replaced each piped
#   `sed -n '/^\[package\]/,/^\[[^p]/p'` into a `grep` that exits early. grep
#   leaves on its first match, sed's remaining writes land on a closed pipe, and
#   `set -o pipefail` (line 93) turns that into a failed pipeline: GNU sed
#   reports the failed flush as exit 4, BSD sed dies on SIGPIPE (141). The gate
#   then aborted mid-run, before printing any verdict, as soon as a crate's
#   `[package]` block outgrew the buffer between the two processes —
#   trusty-common's reached 6755 bytes and did exactly that (#6478). awk opens
#   the manifest itself, so there is no pipe to break.
# What: prints the value of the first `<field> = <value>` line inside
#   `[package]`, then stops. The block ends at the first following table whose
#   name does not start with `p`, which is the range the sed form matched — so
#   `[package.metadata]` still counts as inside. A double-quoted value is
#   unquoted; a bare value (`publish = false`) has its trailing comment and
#   whitespace trimmed. Absent field: no output, exit 0.
# Test: scripts/check-ci-helpers-selftest.sh, the two
#   `check-pr-version-bump: oversized [package] block ...` cases, whose fixture
#   manifests are large enough to have tripped the old pipe.
PACKAGE_FIELD_AWK='
  /^\[package\]/ { in_pkg = 1; next }
  in_pkg && /^\[[^p]/ { exit }
  in_pkg && $0 ~ "^" field "[ \t]*=" {
    sub("^" field "[ \t]*=[ \t]*", "")
    if (substr($0, 1, 1) == "\"") { sub(/^"/, ""); sub(/".*/, "") }
    else { sub(/[ \t]*#.*$/, ""); sub(/[ \t]+$/, "") }
    print
    exit
  }
'

# manifest_field <file> <field> — first `field = value` in [package], or empty.
manifest_field() {
  [ -r "$1" ] || return 0
  awk -v field="$2" "${PACKAGE_FIELD_AWK}" "$1"
}

# manifest_field_of_text <field> — the same scan over manifest text on stdin.
# Feed it a here-string, never a pipe: the `exit` above would close a pipe on
# the writer exactly the way the sed form was closed on (#6478).
manifest_field_of_text() {
  awk -v field="$1" "${PACKAGE_FIELD_AWK}"
}

# manifest_is_unpublishable <file> — true when [package] carries publish = false.
#
# #6478: fails CLOSED — an unreadable manifest reports unpublishable, because
# the other arm asserts "publishable" about a file this function never read.
# The stderr line keeps the resulting [SKIP] from being silent.
manifest_is_unpublishable() {
  if [ ! -r "$1" ]; then
    echo "check-pr-version-bump: cannot read $1 — treating it as publish = false" >&2
    return 0
  fi
  [ "$(manifest_field "$1" publish)" = "false" ]
}

# sparse_index_path <crate-name> — crates.io sparse-index route for a name.
sparse_index_path() {
  local name="$1"
  local n=${#name}
  case "$n" in
    1) echo "1/${name}" ;;
    2) echo "2/${name}" ;;
    3) echo "3/${name:0:1}/${name}" ;;
    *) echo "${name:0:2}/${name:2:2}/${name}" ;;
  esac
}

# is_version_published <crate-name> <version>
#   0 = published, 1 = not published, 2 = could not determine.
is_version_published() {
  local name="$1" version="$2"
  # Allow the selftest to substitute a deterministic oracle for the network.
  if [ -n "${PR_VERSION_BUMP_REGISTRY_STUB:-}" ]; then
    "${PR_VERSION_BUMP_REGISTRY_STUB}" "$name" "$version"
    return $?
  fi

  local url="https://index.crates.io/$(sparse_index_path "$name")"
  local body status
  body="$(curl -sS --max-time 20 --retry 2 --retry-delay 2 -w '\n%{http_code}' "$url" 2>/dev/null)" || return 2
  status="${body##*$'\n'}"
  body="${body%$'\n'*}"

  case "$status" in
    404) return 1 ;;
    200) ;;
    *) return 2 ;;
  esac

  if grep -qF "\"vers\":\"${version}\"" <<<"$body"; then
    return 0
  fi
  return 1
}

main() {
  local merge_base
  if ! merge_base="$(git merge-base "${BASE}" HEAD 2>/dev/null)"; then
    echo "check-pr-version-bump: cannot resolve merge-base against '${BASE}'" >&2
    return 1
  fi
  echo "Merge base: ${merge_base}"

  local changed changed_count touched
  changed="$(git diff --name-only --no-renames "${merge_base}" HEAD)"

  # #4618 scan floor. Two very different situations both leave `touched` empty,
  # and only ONE of them is a pass:
  #   - the diff RESOLVED and simply contains no crate source (a docs-only or
  #     CI-only PR) — nothing can drift, so passing is correct;
  #   - the diff resolved to NOTHING AT ALL, which no real PR does. That means
  #     something upstream broke — a wrong base ref, a shallow clone with no
  #     merge base, a detached HEAD — and the gate would report OK having
  #     examined zero paths.
  # Asserting a non-zero overall path count before the legitimate-empty branch
  # below separates them, so an unresolvable base fails loudly instead of
  # reading as a clean bill of health. Same floor and wording as
  # scripts/check_changelog_fragment.sh, which faces the identical hazard.
  changed_count="$(printf '%s' "${changed}" | grep -c . || true)"
  if [ "${changed_count:-0}" -eq 0 ]; then
    echo "FAIL: SCAN FLOOR — the diff ${merge_base}..HEAD lists 0 changed path(s)." >&2
    echo "      Nothing was examined, so this gate could not have failed. Check that" >&2
    echo "      '${BASE}' is the right base and that CI checked out with fetch-depth: 0." >&2
    echo "      A gate that scans nothing is not a passing gate (issue #4618)." >&2
    return 1
  fi

  # #5765: the definition of "crate source" is `scripts/lib/source_class.sh`,
  # shared with scripts/check_changelog_fragment.sh. This gate applies
  # `is_crate_src_path` ALONE and does NOT exempt test files: a crates.io
  # tarball ships them, so editing one under an already-published version is
  # the drift this gate exists to catch. That ruling, and why the changelog
  # gate applies the opposite one to the same path, are recorded in that file.
  touched="$(
    while IFS= read -r path; do
      [ -n "${path}" ] || continue
      is_crate_src_path "${path}" || continue
      crate_of_src_path "${path}"
    done <<<"${changed}" | sort -u
  )" || true

  if [ -z "${touched}" ]; then
    echo "[ OK ] ${changed_count} changed path(s) examined; none under crates/<crate>/src/**"
    return 0
  fi

  local failures=0 warnings=0 crate manifest name version base_manifest base_version
  while IFS= read -r crate; do
    [ -n "${crate}" ] || continue
    manifest="crates/${crate}/Cargo.toml"

    if [ ! -f "${manifest}" ]; then
      echo "[SKIP] ${crate} — crate removed by this PR"
      continue
    fi
    if manifest_is_unpublishable "${manifest}"; then
      echo "[SKIP] ${crate} — publish = false"
      continue
    fi

    name="$(manifest_field "${manifest}" name)"
    version="$(manifest_field "${manifest}" version)"
    if [ -z "${name}" ] || [ -z "${version}" ]; then
      echo "[WARN] ${crate} — could not read name/version from ${manifest}"
      warnings=$((warnings + 1))
      continue
    fi

    # #6478: same one-process read as manifest_field, via a here-string rather
    # than a pipe. Missing at the merge base means a new crate, handled below.
    base_manifest="$(git show "${merge_base}:${manifest}" 2>/dev/null || true)"
    base_version="$(manifest_field_of_text version <<<"${base_manifest}")"

    if [ -z "${base_version}" ]; then
      echo "[ OK ] ${name} — new crate on this branch, nothing published to drift from"
      continue
    fi
    if [ "${version}" != "${base_version}" ]; then
      echo "[ OK ] ${name} — version bumped ${base_version} -> ${version}"
      continue
    fi

    set +e
    is_version_published "${name}" "${version}"
    local rc=$?
    set -e

    case "${rc}" in
      1)
        echo "[ OK ] ${name} ${version} — src changed, version not yet published"
        ;;
      0)
        echo "[FAIL] ${name} ${version} — src/** changed under a version that is ALREADY"
        echo "       published on crates.io, and Cargo.toml was not bumped. Merging this"
        echo "       turns main's 'Version parity' workflow red (issues #4421, #3366)."
        echo "       Fix: bump ${manifest}'s version (patch/minor/major per the change)."
        # Name the commits instead of asserting the PR owns them (#4688). A
        # blamed author previously had no way to tell "my change" from "main's
        # change swept in by a stale base" without bisecting by hand; #4666 cost
        # exactly that. If these subjects are not yours, the base ref is wrong —
        # see the ATTRIBUTION note in this file's header.
        echo "       Commits in ${merge_base:0:10}..HEAD touching crates/${crate}/src/:"
        git log --no-merges --format='         %h %s' \
          "${merge_base}..HEAD" -- "crates/${crate}/src/" || true
        failures=$((failures + 1))
        ;;
      *)
        echo "[WARN] ${name} ${version} — crates.io lookup failed; cannot tell whether this"
        echo "       version is published. Not failing the PR: the post-merge parity check"
        echo "       (scripts/check-version-parity.sh) still fails closed on main."
        warnings=$((warnings + 1))
        ;;
    esac
  done <<<"${touched}"

  echo
  if [ "${failures}" -gt 0 ]; then
    echo "check-pr-version-bump: ${failures} crate(s) would drift on merge."
    return 1
  fi
  echo "check-pr-version-bump: clear (${warnings} warning(s))."
  return 0
}

main "$@"
