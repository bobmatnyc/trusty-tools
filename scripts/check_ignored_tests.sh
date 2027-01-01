#!/usr/bin/env bash
#
# check_ignored_tests.sh — run the `#[ignore]`d tests that a publish depends on,
# and account for every one it does not run.
#
# Why: no gate in this repo has ever executed an ignored test. `ci.yml`'s shard
#   matrix says so in its own header ("ONNX-backed tests are #[ignore]-tagged;
#   they are intentionally skipped here"), and nothing downstream picks them up.
#   The ONNX/embedder tests among them are the ones that exercise the model
#   loading path a published daemon runs on a user's machine at first start — so
#   the code most likely to break a fresh install is the code with the least
#   coverage before an irreversible upload.
#
# What: two halves that only make sense together.
#
#   THE RUN. `scripts/prepublish-ignored-tests.tsv` names the ignored tests this
#     gate executes — the ones that need nothing a hosted Linux runner cannot
#     provide (a HuggingFace download, and the model cache the workflow warms
#     before this step). It builds a nextest filterset from those rows and runs
#     them with `--run-ignored all`.
#
#   THE ACCOUNTING. Selecting a subset is a claim about the rest, and an
#     unexamined claim is how #5620 happened: a gate that runs 15 of 442 ignored
#     tests and prints a green tick has said nothing about 427 of them while
#     looking like it has. So this enumerates EVERY ignored test in the
#     workspace, subtracts the ones it ran, and holds the remainder against a
#     recorded baseline. The number is printed on every run, in full, grouped by
#     crate.
#
#   WHY A RATCHET AND NOT A COMPLETE MANIFEST. 442 ignored tests, 321 of them
#     carrying no reason string at all, is not a backlog one PR classifies — and
#     a gate that demands 442 justifications before it can pass would not ship.
#     The baseline makes the number VISIBLE and ONE-WAY: adding an ignored test
#     without classifying it turns this red. Lowering the baseline is always
#     welcome. This is the same shape as scripts/rustdoc-link-baseline.tsv and
#     the SLOC ratchet allowlist, for the same reason.
#
#   THE FEATURE SET (#9663). A default-feature build never compiles a test
#     gated behind a non-default feature, so it was never counted. The
#     enumeration therefore runs twice — default features, and with the
#     explicit IGNORED_TEST_FEATURES list below — and counts the union. The
#     list is explicit rather than `--all-features`, which would pull heavy
#     backends (Candle, CUDA) into the build. A test behind a feature NOT on
#     the list is still uncounted; adding the feature to the list is how it
#     joins the ratchet. The RUN phase keeps default features, so a manifest
#     row may only select a test the default build compiles.
#
#   EXCLUDED FEATURES (#9663). Two features gate `#[ignore]` tests and stay off
#     IGNORED_TEST_FEATURES on purpose: trusty-common `embedder-candle` (3
#     tests, src/embedder/candle_embedder.rs) and trusty-search `candle` (2
#     tests, src/service/candle_embedder.rs). Counting them means compiling
#     the Candle ML stack in this job, and the run phase could never select
#     them. These 5 tests are uncounted, and the baseline excludes them.
#     Architect ruling 2026-10-10 (Gate 4 ratchet).
#
#   DEMO TEST INTENTIONS (#11489). A test whose source reads
#     `#[ignore = "intent(demo): ..."]` is a named intention in declared
#     demo/POC work, not a deferred test. scripts/check_demo_intentions.sh
#     confines intentions to declared demo paths, so this gate lists them as
#     INTENTION rows and leaves them out of the unselected count; adding one
#     never moves the baseline. A manifest row may not select one
#     (INTENTION-SELECTED): its empty body would pass and read as coverage.
#
# WHAT THIS GATE DOES NOT CLAIM. It does not claim the unselected ignored tests
#   pass, and it never prints a line that could be read that way. Its summary
#   states both numbers — ran N, did not run M — because "0 failed" and
#   "0 examined" being printed with the same word is the defect this repo has
#   now been bitten by twice (#5620, #5723).
#
# FAIL-CLOSED BEHAVIOUR:
#   - A RUN row that matches ZERO tests FAILS. A renamed or deleted test would
#     otherwise silently shrink the gate while every row still looked present —
#     the stale-manifest failure mode, and the reason this is not just a
#     hand-written `-E` string in the workflow.
#   - An enumeration that lists zero ignored tests FAILS as a vacuous scan.
#     Each of the two enumerations is held to this on its own (#9663).
#   - A featured build that fails (compile error, unknown feature) FAILS; it is
#     never read as "no feature-gated tests" (#9663).
#   - A RUN row selecting a test only the featured build compiles FAILS: the
#     default-feature run phase would silently not run it (#9663).
#   - An unselected count above the baseline FAILS.
#   - A nextest invocation that errors FAILS; a zero exit is never inferred.
#
# Exit codes: 0 = every selected test passed and the unselected count is at or
#   below baseline. 1 = a selected test failed, or the unselected count grew.
#   3 = the gate could not compute a verdict (vacuous enumeration, stale row,
#     row needing features, nextest failure). 2 = usage error.
#
# Test: scripts/check_ignored_tests_selftest.sh drives the live path through a
#   stub cargo: the feature-only count, the RATCHET, every fail-closed arm of
#   both enumerations, ROW-NEEDS-FEATURES, the intent(demo): exclusion and
#   INTENTION-SELECTED, and the default-feature run phase.
#   The STALE-ROW branch has no self-test case yet.

set -euo pipefail

usage() {
  echo "usage: scripts/check_ignored_tests.sh [--list-only]" >&2
  echo "           [--from-list <file> --from-features-list <file>]" >&2
  echo "       --list-only                 enumerate and reconcile; do not run any test" >&2
  echo "       --from-list <file>          score a captured default-feature 'cargo nextest" >&2
  echo "                                   list --message-format json' stream" >&2
  echo "       --from-features-list <file> the same, captured with --features" >&2
  echo "                                   \$IGNORED_TEST_FEATURES; required with --from-list" >&2
  exit 2
}

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(git -C "$SCRIPT_DIR" rev-parse --show-toplevel)"
bash "$SCRIPT_DIR/lib/require_full.sh" "$REPO_ROOT" || exit 2 # #14249
cd "$REPO_ROOT"

MANIFEST="${REPO_ROOT}/scripts/prepublish-ignored-tests.tsv"
LIST_ONLY=0
FROM_LIST=""
FROM_FEATURES_LIST=""

while [ "$#" -gt 0 ]; do
  case "$1" in
    --list-only) LIST_ONLY=1; shift ;;
    --from-list) FROM_LIST="${2:-}"; [ -n "$FROM_LIST" ] || usage; shift 2 ;;
    --from-features-list)
      FROM_FEATURES_LIST="${2:-}"; [ -n "$FROM_FEATURES_LIST" ] || usage; shift 2 ;;
    -h|--help) usage ;;
    *) echo "check_ignored_tests: unknown argument: $1" >&2; usage ;;
  esac
done

# #9663: scoring one stream would count the default build alone — the defect.
if { [ -n "$FROM_LIST" ] && [ -z "$FROM_FEATURES_LIST" ]; } \
  || { [ -z "$FROM_LIST" ] && [ -n "$FROM_FEATURES_LIST" ]; }; then
  echo "check_ignored_tests: --from-list and --from-features-list go together" >&2
  usage
fi

[ -f "$MANIFEST" ] || {
  echo "[FAIL] ignored-tests: manifest missing: ${MANIFEST}" >&2
  exit 3
}

# The Tauri desktop crates, excluded for the same reason every headless
# workspace job in ci.yml excludes them: they need WebKit2GTK, and nothing here
# runs an ignored test of theirs.
EXCLUDES=(
  --exclude trusty-code-gui
)

# #9663: the non-default features whose `#[ignore]` tests the enumeration
# counts. `memory-test-support` only takes effect beside `sm-memory` /
# `manager-memory`; this is the set ci.yml's trusty-mpm feature lane builds.
IGNORED_TEST_FEATURES="trusty-mpm/sm-memory,trusty-mpm/manager-memory,trusty-mpm/memory-test-support"

TMP_LIST="$(mktemp "${TMPDIR:-/tmp}/ignored-tests.list.XXXXXX")"
TMP_FLIST="$(mktemp "${TMPDIR:-/tmp}/ignored-tests.flist.XXXXXX")"
TMP_SEL="$(mktemp "${TMPDIR:-/tmp}/ignored-tests.sel.XXXXXX")"
trap 'rm -f "$TMP_LIST" "$TMP_FLIST" "$TMP_SEL"' EXIT

# ---------------------------------------------------------------------------
# STEP 1 — enumerate every ignored test in the workspace, twice: default
# features, then with IGNORED_TEST_FEATURES (#9663).
# ---------------------------------------------------------------------------
if [ -n "$FROM_LIST" ]; then
  for f in "$FROM_LIST" "$FROM_FEATURES_LIST"; do
    [ -f "$f" ] || { echo "check_ignored_tests: no such file: $f" >&2; exit 2; }
  done
  cp "$FROM_LIST" "$TMP_LIST"
  cp "$FROM_FEATURES_LIST" "$TMP_FLIST"
else
  echo "==> enumerating ignored tests (cargo nextest list --run-ignored ignored-only)" >&2
  # #5890: stderr used to go to /dev/null here, with no comment recorded
  # anywhere justifying the discard (checked git blame on this line — it has
  # had exactly one author, in the commit that introduced this file, #5731).
  # `--message-format json` on STDOUT is what the STEP 2 parser reads, so that
  # redirect stays; STDERR is left to inherit the script's own stderr instead.
  # Cargo's non-tty build output is one "Compiling <crate>" line per crate as
  # each finishes — exactly the periodic progress signal that tells a slow
  # build apart from a hang — and on a failure those lines are the compiler
  # diagnostics that used to be thrown away, already sitting in the job log
  # above the [FAIL] line below rather than needing to be captured and
  # replayed. Letting it inherit is not noise: it is the same build log any
  # plain `cargo build` in CI would print, and there is no cap to size because
  # nothing here re-buffers or truncates it.
  rc=0
  SKIP_UI_BUILD=1 cargo nextest list --workspace --locked "${EXCLUDES[@]}" \
    --run-ignored ignored-only --message-format json > "$TMP_LIST" || rc=$?
  if [ "$rc" -ne 0 ]; then
    echo "[FAIL] ignored-tests: 'cargo nextest list' exited ${rc} — the gate enumerated nothing." >&2
    echo "       A zero count from a failed enumeration is not a finding. See the compiler output" >&2
    echo "       above for why the build failed, fix it, and re-run." >&2
    exit 3
  fi

  # #9663: the featured enumeration. A failure here (compile error under the
  # feature, a renamed feature) is exit 3, never "no feature-gated tests".
  echo "==> enumerating ignored tests with --features ${IGNORED_TEST_FEATURES}" >&2
  rc=0
  SKIP_UI_BUILD=1 cargo nextest list --workspace --locked "${EXCLUDES[@]}" \
    --features "$IGNORED_TEST_FEATURES" \
    --run-ignored ignored-only --message-format json > "$TMP_FLIST" || rc=$?
  if [ "$rc" -ne 0 ]; then
    echo "[FAIL] ignored-tests: 'cargo nextest list --features ${IGNORED_TEST_FEATURES}' exited ${rc}" >&2
    echo "       — the feature-gated ignored tests were not enumerated. A failed featured build" >&2
    echo "       is not a count of zero. See the compiler output above, fix it, and re-run." >&2
    exit 3
  fi
fi

# ---------------------------------------------------------------------------
# STEP 2 — reconcile the enumeration against the manifest.
# Emits the nextest filterset for step 3 on fd 3 (TMP_SEL).
# ---------------------------------------------------------------------------
RECONCILE_RC=0
python3 - "$TMP_LIST" "$TMP_FLIST" "$MANIFEST" "$TMP_SEL" "$IGNORED_TEST_FEATURES" <<'PY' || RECONCILE_RC=$?
import json, sys, collections, os, re

list_path, flist_path, manifest_path, sel_path, features = sys.argv[1:6]

# --- Parse the manifest. Rows: <package>\t<exact test name>\t<why it is safe>
rows, baseline = [], None
with open(manifest_path) as fh:
    for line in fh:
        line = line.rstrip("\n")
        if line.startswith("# UNSELECTED-BASELINE:"):
            baseline = int(line.split(":", 1)[1].strip())
            continue
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        parts = line.split("\t")
        if len(parts) < 3:
            continue
        rows.append((parts[0].strip(), parts[1].strip(), parts[2].strip()))

if baseline is None:
    print("FAIL\tMANIFEST\tno '# UNSELECTED-BASELINE: <n>' line in the manifest — "
          "the gate cannot tell whether the unselected set grew")
    sys.exit(3)

# --- Parse one nextest enumeration into a set of (package, test-name).
# #9663: called once per stream; each must parse and list at least one test.
def enumerate_ignored(path, label):
    with open(path) as fh:
        data = fh.read().strip()
    try:
        doc = json.loads(data)
    except json.JSONDecodeError:
        print(f"FAIL\tENUMERATION\tcould not parse the {label} nextest list output as JSON")
        sys.exit(3)
    found = set()
    for _bin_id, binfo in (doc.get("rust-suites") or {}).items():
        pkg = binfo.get("package-name") or ""
        for tname, tinfo in (binfo.get("testcases") or {}).items():
            # `ignored-only` already filtered, but assert rather than assume.
            if tinfo.get("ignored") is False:
                continue
            found.add((pkg, tname))
    if not found:
        print(f"FAIL\tVACUOUS\tthe {label} enumeration listed ZERO ignored tests — "
              "either the filter is wrong or nothing was built; both mean this gate examined nothing")
        sys.exit(3)
    return found

default_tests = enumerate_ignored(list_path, "default-feature")
featured_tests = enumerate_ignored(flist_path, f"--features {features}")
# The union: a `cfg(not(feature))` test exists only in the default stream.
all_tests = sorted(default_tests | featured_tests)
feature_only = featured_tests - default_tests

# --- Match manifest rows against the enumeration.
selected, stale, needs_features = set(), [], []
for pkg, pattern, _why in rows:
    hits = [(p, t) for (p, t) in all_tests if p == pkg and re.fullmatch(pattern, t)]
    if not hits:
        stale.append(f"{pkg}\t{pattern}")
        continue
    needs_features.extend(h for h in hits if h in feature_only)
    selected.update(hits)

# #11489: `intent(demo):` test intentions. scripts/check_demo_intentions.sh
# governs where they may appear, so the ratchet neither counts nor runs them.
# Source scan: an `#[ignore = "intent(demo): ..."]` line, then the next
# `fn <name>`; a test matches on package and its last path segment.
def demo_intentions():
    import subprocess
    names = set()
    files = subprocess.run(["git", "ls-files", "--", "crates/*.rs"],
                           capture_output=True, text=True, check=True).stdout.split()
    pkg_of = {}
    for f in files:
        parts = f.split("/")
        if len(parts) < 3:
            continue
        crate_dir = "/".join(parts[:2])
        if crate_dir not in pkg_of:
            pkg_of[crate_dir] = None
            try:
                m = re.search(r'^name\s*=\s*"([^"]+)"', open(f"{crate_dir}/Cargo.toml").read(), re.M)
                pkg_of[crate_dir] = m.group(1) if m else None
            except OSError:
                pass
        pkg = pkg_of[crate_dir]
        try:
            text = open(f, encoding="utf-8", errors="replace").read()
        except OSError:
            continue
        if "intent(demo):" not in text or pkg is None:
            continue
        pending = False
        for line in text.splitlines():
            if re.search(r'#\[ignore\s*=\s*"intent\(demo\):', line):
                pending = True
                continue
            m = re.search(r'\bfn\s+([A-Za-z_][A-Za-z0-9_]*)', line)
            if pending and m:
                names.add((pkg, m.group(1)))
                pending = False
    return names

intent_names = demo_intentions()
intentions = {(p, t) for (p, t) in all_tests if (p, t.rsplit("::", 1)[-1]) in intent_names}

unselected = [t for t in all_tests if t not in selected and t not in intentions]
by_crate = collections.Counter(p for p, _ in unselected)

print(f"SUMMARY\t{len(all_tests)} ignored test(s) in the workspace; "
      f"{len(selected)} selected to RUN; {len(unselected)} NOT run "
      f"(baseline {baseline}); {len(intentions)} intent(demo): intention(s) "
      f"not counted; {len(feature_only)} compiled only under "
      f"--features {features}")
for pkg, tname in sorted(intentions):
    print(f"INTENTION\t{pkg}\t{tname}")
for crate, n in sorted(by_crate.items(), key=lambda kv: -kv[1]):
    print(f"UNSELECTED\t{crate}\t{n}")
for pkg, tname in sorted(feature_only):
    print(f"FEATURE-ONLY\t{pkg}\t{tname}")

failed = False

# FAIL CLOSED (#9663): the run phase builds default features, so a row that
# selects a feature-only test would run nothing for it and still pass.
for pkg, tname in sorted(set(needs_features)):
    print(f"FAIL\tROW-NEEDS-FEATURES\t{pkg}\t{tname} is compiled only under "
          f"--features {features}; the run phase keeps default features and "
          "would not run it. Remove the row; the test counts as unselected.")
    failed = True

# #11489: an intention has no body; running it would report coverage that
# does not exist.
for pkg, tname in sorted(selected & intentions):
    print(f"FAIL\tINTENTION-SELECTED\t{pkg}\t{tname} is an intent(demo): intention; "
          "it is never run as coverage. Remove the row.")
    failed = True

# FAIL CLOSED: a row that selects nothing is a manifest that has drifted from
# the tree. Left unreported it shrinks the gate invisibly.
for s in stale:
    print(f"FAIL\tSTALE-ROW\t{s} matched no ignored test — renamed, deleted, or "
          "no longer #[ignore]d. Fix or remove the row.")
    failed = True

if len(unselected) > baseline:
    print(f"FAIL\tRATCHET\t{len(unselected)} ignored test(s) are not run by this "
          f"gate, above the recorded baseline of {baseline}. Either add the new "
          "test to the manifest so the gate runs it, or raise the baseline in "
          "the same PR and say why in the PR body.")
    failed = True
elif len(unselected) < baseline:
    print(f"NOTE\tIMPROVED\t{len(unselected)} unselected vs baseline {baseline} "
          "— lower '# UNSELECTED-BASELINE:' in the manifest to lock the gain in")

# --- Emit the nextest filterset for the run phase.
with open(sel_path, "w") as fh:
    if selected:
        # nextest filterset syntax: `test(=<exact name>)` is an exact match,
        # scoped to the owning package so two crates with same-named tests
        # cannot select each other's.
        expr = " + ".join(f"(package({p}) and test(={t}))" for p, t in sorted(selected))
        fh.write(expr)

sys.exit(3 if (stale or needs_features) else (1 if failed else 0))
PY

if [ "$RECONCILE_RC" -ne 0 ]; then
  echo "[FAIL] ignored-tests: reconciliation refused (exit ${RECONCILE_RC}) — see the FAIL lines above." >&2
  exit "$RECONCILE_RC"
fi

if [ "$LIST_ONLY" -eq 1 ] || [ -n "$FROM_LIST" ]; then
  echo "[PASS] ignored-tests: reconciliation only (--list-only); no test was executed." >&2
  exit 0
fi

# ---------------------------------------------------------------------------
# STEP 3 — run the selected tests.
# #9663: default features only, deliberately. IGNORED_TEST_FEATURES widens the
# COUNT, not the run; STEP 2 refuses a row that would need the featured build.
# ---------------------------------------------------------------------------
EXPR="$(cat "$TMP_SEL")"
if [ -z "$EXPR" ]; then
  echo "[FAIL] ignored-tests: the manifest selected no tests at all — nothing would run." >&2
  exit 3
fi

echo "==> running $(grep -c 'package(' <<<"${EXPR//+/$'\n'}") selected ignored test(s)" >&2
rc=0
SKIP_UI_BUILD=1 cargo nextest run --workspace --locked "${EXCLUDES[@]}" \
  --run-ignored all --no-fail-fast -E "$EXPR" || rc=$?

if [ "$rc" -ne 0 ]; then
  echo "[FAIL] ignored-tests: a selected ignored test failed (nextest exit ${rc})." >&2
  exit 1
fi

echo "[PASS] ignored-tests: every selected ignored test passed." >&2
exit 0
