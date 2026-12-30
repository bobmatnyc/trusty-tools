#!/usr/bin/env bash
#
# publish-dry-run-order.sh — dependency-ordered `cargo publish --dry-run`
# preflight (issue #3366, requirement 2).
#
# Why: on 2026-07-20 a crate was published against sibling code that was not
#   yet live on crates.io — a publish-ORDERING mistake, distinct from (but
#   related to) the version-parity drift this issue's other guard
#   (scripts/check-version-parity.sh) detects. The established lesson from
#   that incident (see project memory "Cross-crate publish ordering") is:
#   `cargo publish --dry-run` resolves dependencies against the LIVE registry
#   and is the thing that actually catches "calls into a sibling crate that
#   isn't live yet" — but only if it is run for EVERY affected crate, IN
#   DEPENDENCY ORDER, immediately before a release. Today that ordering is a
#   manually-computed, documented recipe (.claude/skills/cargo-publish/SKILL.md
#   "Cross-Crate Publish Ordering") — this script makes the ordering itself
#   mechanical so a release doesn't depend on someone re-deriving the
#   dependency graph by hand under time pressure.
#
# What: runs `cargo metadata --all-features` once, computes a topological
#   order over every PUBLISHABLE workspace crate (i.e. not `publish = false`)
#   using internal (workspace-to-workspace) dependency edges only, then runs
#   `cargo publish --dry-run -p <crate>` for each crate in that order —
#   dependencies always before dependents. Any single dry-run failure stops
#   the run immediately (fail fast: a downstream crate's dry-run failing
#   because an upstream sibling isn't live yet is exactly the class of bug
#   this script exists to catch before a real publish).
#
# Graph completeness (#5358) — the order is only as safe as the graph it is
#   computed from, and `cargo publish` resolves MORE than a default build does:
#
#   * FEATURES: `--all-features` is required. Plain `cargo metadata` resolves
#     default features only, so an optional/feature-gated sibling edge is
#     absent from `resolve` entirely. `trusty-analyze` reaches `trusty-review`
#     only through its optional, `review`-gated dependency
#     (crates/trusty-analyze/Cargo.toml), so that edge was invisible and the
#     printed order put `trusty-analyze` BEFORE `trusty-review` — the 2026-08-10
#     release failure this issue records.
#   * KINDS: dependency kind is deliberately NOT filtered. `resolve`'s flat
#     per-node `dependencies` list is the union of normal, build, and dev
#     edges, and all three must already be live on crates.io — `cargo publish`
#     resolves a full lockfile for the packaged crate, dev-dependencies
#     included (`trusty-mpm` depends on `trusty-review` as a dev-dependency
#     ONLY, and still cannot be published before it). Narrowing to normal
#     edges via `deps[].dep_kinds` would reintroduce this same defect.
#
#   There is deliberately no fallback to a feature-less resolve if
#   `--all-features` fails: `set -e` stopping loudly beats silently ordering a
#   release off an incomplete graph, which is what this guard exists to prevent.
#
# Usage:
#   scripts/publish-dry-run-order.sh              # every publishable crate, in order
#   scripts/publish-dry-run-order.sh --list-only  # print the order, run nothing
#   scripts/publish-dry-run-order.sh trusty-search trusty-common
#                                                  # only these crates (+ already
#                                                  # in the right relative order),
#                                                  # for a partial-release dry run
#
# Wired into CI (issue #3366 scope-extension): `.github/workflows/release.yml`
# runs this automatically, scoped to just the tagged crate (+ its publishable
# dependency closure), as its own `publish-dry-run` job on every `*-v*` tag
# push — see that job's header comment for why a single-crate-scoped,
# tag-triggered run is workable where a full-workspace-per-PR gate would not
# be (cost, registry rate limits), and why it is deliberately kept
# INDEPENDENT of (not blocking) the binary-release build/release jobs.
#
# Also usable manually (`make publish-dry-run-order`) exactly like
# check-publish-ready.sh and preflight-publish.sh, e.g. to dry-run a
# multi-crate release batch before tagging anything.
#
# Requires: python3 (present on GitHub Actions ubuntu-latest runners and on
#   every developer machine referenced elsewhere in this repo's scripts).
#
# Test: exercised manually — see the issue #3366 PR description for the raw
#   printed order against this workspace's real dependency graph, and for a
#   `--list-only` run confirming publishable-but-undeclared crates (e.g. a
#   brand-new crate) sort after everything they depend on.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
bash "$(dirname "${BASH_SOURCE[0]}")/lib/require_full.sh" "$REPO_ROOT" || exit 2 # #14249
cd "${REPO_ROOT}"

LIST_ONLY=0
FILTER=()
for arg in "$@"; do
  case "$arg" in
    --list-only) LIST_ONLY=1 ;;
    -h|--help)
      grep '^#' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *) FILTER+=("$arg") ;;
  esac
done

# #14506: a requested crate outside the root workspace is not in the metadata
# below. Its path dependencies join the filter, and it goes last in the order.
# shellcheck source=lib/crate_lookup.sh
. "${REPO_ROOT}/scripts/lib/crate_lookup.sh"
STANDALONE=""
STANDALONE_DEPS=""
for want in ${FILTER[@]+"${FILTER[@]}"}; do
  rc=0
  found="$(crate_lookup "${REPO_ROOT}" "${want}")" || rc=$?
  [[ "${rc}" -ne 2 ]] || exit 1
  if [[ "${rc}" -ne 0 ]] || ! crate_is_standalone "${found%% *}"; then continue; fi
  meta="$(cargo metadata --no-deps --format-version=1 --manifest-path "${found%% *}/Cargo.toml")"
  deps="$(python3 -c '
import json, sys
pkg = next(p for p in json.load(sys.stdin)["packages"] if p["name"] == sys.argv[1])
print("no" if pkg["publish"] == [] else "yes")
print("\n".join(sorted({d["name"] for d in pkg["dependencies"] if d.get("path")})))' "${want}" <<<"${meta}")"
  [[ "${deps%%$'\n'*}" == "yes" ]] || continue
  STANDALONE="${STANDALONE}${found%% *} ${want}"$'\n'
  STANDALONE_DEPS="${STANDALONE_DEPS}${deps#yes}"$'\n'
done
while IFS= read -r dep; do
  [[ -z "${dep}" ]] || FILTER+=("${dep}")
done <<<"${STANDALONE_DEPS}"

# ---------------------------------------------------------------------------
# Compute the topological publish order via `cargo metadata` + a small Python
# helper (Kahn's algorithm, ties broken alphabetically for determinism).
#
# The metadata JSON is captured to a temp FILE (rather than piped directly
# into the python3 heredoc) because `python3 - <<'EOF' ... EOF` consumes
# stdin for the heredoc script body itself — piping `cargo metadata | python3
# -` would collide with that, silently starving the script of both its own
# source and the JSON. Passing the metadata as a file argument sidesteps the
# collision entirely.
# ---------------------------------------------------------------------------
TMP_METADATA="$(mktemp "${TMPDIR:-/tmp}/publish-dry-run-order.metadata.XXXXXX.json")"
trap 'rm -f "${TMP_METADATA}"' EXIT

# #5358: --all-features, or optional/feature-gated sibling edges are missing
# from `resolve` and a crate gets ordered before a sibling it really needs.
cargo metadata --format-version=1 --locked --all-features >"${TMP_METADATA}"

ORDER="$(python3 - "${TMP_METADATA}" "${FILTER[@]}" <<'PYEOF'
import json
import sys

metadata_path = sys.argv[1]
filt = set(sys.argv[2:])
with open(metadata_path) as f:
    data = json.load(f)

members = set(data["workspace_members"])
packages = {p["id"]: p for p in data["packages"] if p["id"] in members}

# publish == None means "publishable to any registry"; [] means `publish = false`.
publishable = {pid for pid, p in packages.items() if p.get("publish") is None}

# Internal (workspace-to-workspace) dependency edges, keyed by package id.
#
# #5358: read the flat `dependencies` list, NOT `deps[].dep_kinds` — it is the
# union of normal, build and dev edges, and `cargo publish` needs all three
# resolvable against the live registry. Combined with the `--all-features`
# metadata invocation above, this is the complete set of internal edges
# `cargo publish` will resolve.
resolve_nodes = {n["id"]: n for n in data["resolve"]["nodes"]}
edges = {pid: set() for pid in publishable}
for pid in publishable:
    node = resolve_nodes.get(pid)
    if not node:
        continue
    for dep_id in node.get("dependencies", []):
        # #9271: a crate's dev-dependency on ITSELF (trusty-memory turns its own
        # test features on that way) is no ordering constraint — cargo publish
        # strips a path-only dev-dependency — and would read as a cycle.
        if dep_id in publishable and dep_id != pid:
            edges[pid].add(dep_id)

# Kahn's algorithm: repeatedly emit any publishable crate whose remaining
# unemitted dependencies are all already emitted, breaking ties by name for
# deterministic output.
#
# #5358: copy each edge SET, not just the outer dict. `dict(edges)` is shallow,
# so the loop's `deps.difference_update(ready)` below emptied the very sets
# `edges` holds — leaving every `edges[pid]` empty once the sort finished. The
# `--list-only <crate>` closure walk further down reads `edges`, so it found no
# transitive dependencies and emitted the requested crates alone. That is the
# form release.yml's `publish-dry-run` job runs (one crate name, release.yml),
# so the job dry-ran the tagged crate against whatever was already live and
# checked none of its siblings.
remaining = {pid: set(deps) for pid, deps in edges.items()}
emitted = []
name_of = {pid: packages[pid]["name"] for pid in publishable}
while remaining:
    ready = sorted(
        (pid for pid, deps in remaining.items() if not deps),
        key=lambda pid: name_of[pid],
    )
    if not ready:
        cyclic = ", ".join(sorted(name_of[pid] for pid in remaining))
        print(f"ERROR: dependency cycle among publishable crates: {cyclic}", file=sys.stderr)
        sys.exit(1)
    for pid in ready:
        emitted.append(pid)
        del remaining[pid]
    for deps in remaining.values():
        deps.difference_update(ready)

ordered_names = [name_of[pid] for pid in emitted]

if filt:
    # Keep only requested crates (still in dependency order) plus any
    # publishable crate they transitively depend on, so a partial run never
    # tries to dry-run a crate before an unlisted sibling it needs.
    pid_of = {v: k for k, v in name_of.items()}
    wanted = {pid_of[n] for n in filt if n in pid_of}
    closure = set()
    stack = list(wanted)
    while stack:
        pid = stack.pop()
        if pid in closure:
            continue
        closure.add(pid)
        stack.extend(edges.get(pid, ()))
    ordered_names = [n for n in ordered_names if pid_of[n] in closure]

for n in ordered_names:
    print(n)
PYEOF
)"

# A sibling the order lacks is one nothing would dry-run before the crate.
while IFS= read -r dep; do
  if [[ -n "${dep}" ]] && ! grep -qxF -- "${dep}" <<<"${ORDER}"; then
    echo "publish-dry-run-order: path dependency '${dep}' is not a publishable workspace crate." >&2
    exit 1
  fi
done <<<"${STANDALONE_DEPS}"
while read -r _ name; do
  [[ -z "${name}" ]] || ORDER="${ORDER}${ORDER:+$'\n'}${name}"
done <<<"${STANDALONE}"

if [[ -z "${ORDER}" ]]; then
  echo "publish-dry-run-order: no publishable crates matched (check crate names)." >&2
  exit 1
fi

echo "publish-dry-run-order: dependency-ordered publish sequence:" >&2
echo "${ORDER}" | sed 's/^/  /' >&2

if [[ "${LIST_ONLY}" -eq 1 ]]; then
  exit 0
fi

# SKIP_UI_BUILD=1 unconditionally (matches ci.yml's global convention): the
# UI-embedding crates (trusty-search, trusty-memory, trusty-analyze,
# trusty-console) invoke pnpm from build.rs unless this is set, which fails
# inside `cargo publish`'s isolated verification tarball (no network/pnpm
# there) — see docs/reference/release-workflow.md's "UI-embedding crates"
# note. A no-op for every other crate, so it is simplest to always set it
# rather than special-case which crates in the computed order need it.
export SKIP_UI_BUILD=1

while IFS= read -r crate; do
  [[ -z "${crate}" ]] && continue
  target=(-p "${crate}")
  dir="$(sed -n "s/ ${crate}\$//p" <<<"${STANDALONE}")"
  [[ -z "${dir}" ]] || target=(--manifest-path "${dir}/Cargo.toml")
  echo "publish-dry-run-order: cargo publish --dry-run ${target[*]}" >&2
  if ! cargo publish --dry-run "${target[@]}"; then
    echo "publish-dry-run-order: FAILED at ${crate} — fix before publishing anything" \
         "after it in the order above (a downstream crate failing here usually" \
         "means an upstream sibling version isn't live on crates.io yet)." >&2
    exit 1
  fi
done <<<"${ORDER}"

echo "publish-dry-run-order: OK — every crate in the computed order passed --dry-run." >&2
