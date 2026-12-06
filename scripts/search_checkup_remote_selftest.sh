#!/usr/bin/env bash
#
# search_checkup_remote_selftest.sh — offline checks of the remote Linux search
# checkup lane: its summary and its exit status (issue #12742).
#
# Why: the summary is the only output that may be committed, so it must carry
#   the aggregates and nothing query-shaped.
# What: feeds `--reduce-drift` a drift row that holds per-query ids, finding
#   text and golden digests, then `--summarize` that result with a fixture
#   envelope and test log, and asserts: the lane and envelope rows appear, the
#   test result line appears, and no query id, query text, finding text or
#   digest does. Checks that --check-corpus fails, naming the path, when a
#   golden path is missing from the narrowed corpus, and that the real golden
#   set fits CORPUS_PATHS. Also checks the usage errors exit 2. Then runs the
#   whole Mac side of the lane in a throwaway clean git repo with stub `ssh`,
#   `scp` and `evo` commands, one case per failure branch: bench failure,
#   missing envelope, crashed and empty search lane, cleanup failure, daemon
#   setup failure; each must exit non-zero, and a drift-only run must exit 0.
#   Needs jq, git and rsync; no remote host.
# Usage: scripts/search_checkup_remote_selftest.sh
#   SEARCH_CHECKUP_SCRIPT=<path> runs the checks against another copy of the
#   lane script (used to show the new cases fail against an older script).
# Exit: 0 all pass, 1 a check failed.
#
# Test: this IS the test.

if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

S="${SEARCH_CHECKUP_SCRIPT:-$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/search_checkup_remote.sh}"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fails=0
check() {
	if eval "$2"; then echo "ok   $1"; else echo "FAIL $1"; fails=$((fails + 1)); fi
}

cat >"$tmp/runs.jsonl" <<'EOF'
{"ts": "2026-12-01T00:00:00Z", "lanes": ["search"], "versions": {"trusty-search": "9.9.9"}, "indexes": {"ts-checkup": {"chunks": 100, "disk_bytes": 5}}, "golden_sha256": {"golden.public.json": "deadbeef0001"}, "metrics": {"search:as-called": {"n": 14, "recall5": 0.5, "recall10": 0.6, "mrr": 0.4, "p50_ms": 10, "p95_ms": 30, "degraded_share": 0.0, "embed_cold_share": 0.1}}, "findings": ["coverage: QSECRET-ID missing"], "queries": [{"lane": "search:as-called", "id": "QSECRET-ID", "why": "how reciprocal rank fusion merges"}]}
{"ts": "2026-12-05T00:00:00Z", "lanes": ["search"], "versions": {"trusty-search": "1.2.0"}, "indexes": {"ts-checkup": {"chunks": 71294, "disk_bytes": 539021543}}, "golden_sha256": {"golden.public.json": "deadbeef0002"}, "warmup_ms": {"search:ts-checkup": 812}, "metrics": {"search:as-called": {"n": 14, "recall5": 0.7143, "recall10": 0.7857, "mrr": 0.5, "p50_ms": 42, "p95_ms": 120, "degraded_share": 0.0, "embed_cold_share": 0.0714}, "search:best-mode": {"n": 14, "recall5": 0.8571, "recall10": 0.8571, "mrr": 0.6, "p50_ms": 40, "p95_ms": 90, "degraded_share": 0.0, "embed_cold_share": 0.0}}, "findings": ["search:as-called: QSECRET-ID query text how reciprocal rank fusion merges"], "queries": [{"lane": "search:as-called", "id": "QSECRET-ID", "why": "how reciprocal rank fusion merges"}]}
EOF
cat >"$tmp/envelope.json" <<'EOF'
{"schema": 1, "tool": "trusty-search", "version": "1.2.0", "commit": "abc", "label": "remote-linux", "host": {"id": null, "os": "linux", "cpu": "x86_64", "ram_gb": 47.0}, "date": "2026-12-05", "corpus": "ts-checkup", "load": {"before": 3.1, "after": 4.2}, "residency": {"cached": null, "total": null}, "results": [{"dimension": "speed", "metric": "search latency", "unit": "ms", "n": 50, "k": null, "p50": 41.5, "p95": 88.5, "p99": 120.5, "max": 130.5, "value": null, "threshold": 2000.0, "notes": "nearest-rank percentiles"}, {"dimension": "throughput", "metric": "search qps", "unit": "ops/s", "n": 50, "k": null, "p50": null, "p95": null, "p99": null, "max": null, "value": 23.5, "threshold": null, "notes": null}]}
EOF
printf 'running 7 tests\nquery: how reciprocal rank fusion merges -> crates/x.rs\ntest result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 9.10s\n' >"$tmp/bench.log"

bash "$S" --reduce-drift "$tmp/runs.jsonl" >"$tmp/drift.json"
bash "$S" --summarize "$tmp/drift.json" "$tmp/envelope.json" "$tmp/bench.log" >"$tmp/summary.md"

check "reduce keeps the last row's metrics" '[ "$(jq -r ".metrics[\"search:as-called\"].recall10" "$tmp/drift.json")" = 0.7857 ]'
check "reduce keeps the finding count only" '[ "$(jq -r .findings_count "$tmp/drift.json")" = 1 ] && [ "$(jq -r "has(\"findings\")" "$tmp/drift.json")" = false ]'
check "summary has both search lanes" 'grep -q "| search:as-called | 14 | 0.7143 | 0.7857 | 0.5 | 42 | 120 |" "$tmp/summary.md" && grep -q "| search:best-mode |" "$tmp/summary.md"'
check "summary has the version and chunk total" 'grep -q "trusty-search: 1.2.0" "$tmp/summary.md" && grep -q "index chunks: 71294" "$tmp/summary.md"'
check "summary has the test result line" 'grep -q "^- test result: ok. 7 passed" "$tmp/summary.md"'
check "summary has the envelope rows" 'grep -q "| speed | search latency | ms | 50 | 41.5 | 88.5 | 120.5 | 130.5 | - |" "$tmp/summary.md" && grep -q "| throughput | search qps |" "$tmp/summary.md"'
check "summary carries no query id, text, path or digest" '! grep -qE "QSECRET-ID|reciprocal rank|crates/x.rs|deadbeef" "$tmp/summary.md"'
check "summary without an envelope says so" 'bash "$S" --summarize "$tmp/drift.json" "$tmp/none.json" "$tmp/bench.log" | grep -q "no envelope written"'
mkdir -p "$tmp/corpus/a" && : >"$tmp/corpus/a/x.rs"
printf '{"search": [{"expected": ["a/x.rs"]}, {"expected": ["b/y.md"]}]}\n' >"$tmp/golden.json"
printf '{"search": [{"expected": ["a/x.rs"]}]}\n' >"$tmp/golden-ok.json"
check "narrowed corpus missing a golden path fails and names it" 'set +e; out=$(bash "$S" --check-corpus "$tmp/golden.json" "$tmp/corpus" 2>&1); rc=$?; set -e; [ "$rc" -ne 0 ] && printf "%s" "$out" | grep -q "lacks golden path(s): b/y.md"'
check "corpus holding every golden path passes" 'bash "$S" --check-corpus "$tmp/golden-ok.json" "$tmp/corpus"'
check "the real golden set fits CORPUS_PATHS" 'mkdir -p "$tmp/real" && (cd "$(dirname "$S")/.." && rsync -a --relative $(sed -n "s/^CORPUS_PATHS=(\(.*\))\$/\1/p" "$S") "$tmp/real/") && bash "$S" --check-corpus "$(dirname "$S")/../testdata/drift/mem-search/golden.public.json" "$tmp/real"'
check "usage error exits 2" 'set +e; bash "$S" --summarize a b >/dev/null 2>&1; rc=$?; set -e; [ "$rc" -eq 2 ]'
check "unknown remote phase exits 2" 'set +e; bash "$S" --remote nope k r >/dev/null 2>&1; rc=$?; set -e; [ "$rc" -eq 2 ]'

# --- the Mac side, with stubbed ssh / scp / evo -------------------------------
# One throwaway clean git repo holds a copy of the lane script; the stubs read
# STUB_* variables and log every ssh phase to $STUB_LOG.
repo="$tmp/repo"
mkdir -p "$repo/scripts" "$tmp/bin" "$tmp/utils"
cp "$S" "$repo/scripts/search_checkup_remote.sh"
git -C "$repo" init -q
git -C "$repo" add -A
git -C "$repo" -c user.name=t -c user.email=t@t commit -q -m init
cat >"$tmp/utils/evo" <<'EOF'
#!/usr/bin/env bash
[ -z "${STUB_ANY:-}" ] || echo evo >>"$STUB_ANY"
case "$1" in
key) echo selftestkey ;;
--iterate) exit "${STUB_BENCH_RC:-0}" ;;
*) exit 0 ;;
esac
EOF
cat >"$tmp/bin/ssh" <<'EOF'
#!/usr/bin/env bash
[ -z "${STUB_ANY:-}" ] || echo ssh >>"$STUB_ANY"
for a; do last=$a; done
case "$last" in
*'printf %s "$HOME"'*) printf %s "${STUB_REMOTE_HOME:-/remote/home}"; exit 0 ;;
'test -f '*) [ "${STUB_REMOTE_SRC:-ok}" = ok ] || exit 1; exit 0 ;;
esac
phase=$(printf '%s' "$last" | sed -n 's/.*--remote \([a-z]*\).*/\1/p')
echo "$phase" >>"$STUB_LOG"
case "$phase" in
up)
	case "${STUB_UP:-ok}" in
	ok) echo INDEX_ID=ts-checkup ;;
	noid) echo "sandbox socket did not appear" >&2; exit 1 ;;
	idfail) echo INDEX_ID=ts-checkup; exit 75 ;;
	esac
	;;
drift) exit 0 ;;
down) exit "${STUB_DOWN_RC:-0}" ;;
esac
EOF
cat >"$tmp/bin/scp" <<'EOF'
#!/usr/bin/env bash
[ -z "${STUB_ANY:-}" ] || echo scp >>"$STUB_ANY"
for a; do last=$a; src=$prev; prev=$a; done
case "$src" in
*drift.json) cp "$STUB_DRIFT_JSON" "$last" ;;
*envelope.json) [ "${STUB_NOENV:-0}" = 0 ] || exit 1; cp "$STUB_ENV_JSON" "$last" ;;
esac
EOF
chmod +x "$tmp/utils/evo" "$tmp/bin/ssh" "$tmp/bin/scp"
# drift rows: a clean one, a drift-only one (a finding but real metrics) and a
# crashed one (the lane error, no metrics), through the script's own reducer.
head -n 2 "$tmp/runs.jsonl" | tail -n 1 >"$tmp/row-drift.jsonl"
sed 's/"metrics": {.*}}, "findings"/"metrics": {}, "findings"/; s/"findings": \["[^]]*"\]/"findings": ["search lane failed: RuntimeError: boom"]/' "$tmp/row-drift.jsonl" >"$tmp/row-crash.jsonl"
bash "$S" --reduce-drift "$tmp/row-drift.jsonl" >"$tmp/lane-drift.json"
bash "$S" --reduce-drift "$tmp/row-crash.jsonl" >"$tmp/lane-crash.json"
# run_lane NAME: runs the lane with the caller's STUB_* env; sets lane_rc.
run_lane() {
	: >"$tmp/log-$1"
	set +e
	CHECKUP_REMOTE_HOST=stub-builder STUB_LOG="$tmp/log-$1" STUB_ENV_JSON="$tmp/envelope.json" MPM_UTILS_SCRIPTS="$tmp/utils" PATH="$tmp/bin:$PATH" \
		bash "$repo/scripts/search_checkup_remote.sh" --out-dir "$tmp/out-$1" >"$tmp/stdout-$1" 2>"$tmp/stderr-$1"
	lane_rc=$? # shellcheck disable=SC2034 # read by the eval-ed check bodies
	set -e
}
check "lane, drift findings only, bench ok: exit 0 and down ran" 'STUB_DRIFT_JSON="$tmp/lane-drift.json" run_lane green; [ "$lane_rc" -eq 0 ] && grep -qx down "$tmp/log-green"'
check "lane, bench failure: exit non-zero, summary still written" 'STUB_BENCH_RC=101 STUB_DRIFT_JSON="$tmp/lane-drift.json" run_lane bench; [ "$lane_rc" -ne 0 ] && [ -s "$tmp/out-bench/summary.md" ] && grep -qx down "$tmp/log-bench"'
check "lane, bench wrote no envelope: exit non-zero" 'STUB_NOENV=1 STUB_DRIFT_JSON="$tmp/lane-drift.json" run_lane noenv; [ "$lane_rc" -ne 0 ]'
check "lane, crashed search lane (no metrics): exit non-zero" 'STUB_DRIFT_JSON="$tmp/lane-crash.json" run_lane crash; [ "$lane_rc" -ne 0 ] && grep -qx down "$tmp/log-crash"'
check "lane, empty drift metrics: exit non-zero" 'printf "{\"metrics\": {}, \"findings_count\": 0}\n" >"$tmp/lane-empty.json"; STUB_DRIFT_JSON="$tmp/lane-empty.json" run_lane empty; [ "$lane_rc" -ne 0 ]'
check "--check-lane: drift passes, crash fails" 'bash "$S" --check-lane "$tmp/lane-drift.json" && ! bash "$S" --check-lane "$tmp/lane-crash.json" 2>/dev/null'
check "lane, cleanup failure on a green run: exit non-zero" 'STUB_DOWN_RC=1 STUB_DRIFT_JSON="$tmp/lane-drift.json" run_lane cleanup; [ "$lane_rc" -ne 0 ] && grep -q "cleanup failed" "$tmp/stderr-cleanup"'
check "lane, daemon not ready (no INDEX_ID): exit non-zero, down ran, no bench" 'STUB_UP=noid STUB_DRIFT_JSON="$tmp/lane-drift.json" run_lane noid; [ "$lane_rc" -ne 0 ] && grep -qx down "$tmp/log-noid" && ! grep -qx drift "$tmp/log-noid"'
check "lane, setup exits non-zero after printing INDEX_ID: exit non-zero, no drift step" 'STUB_UP=idfail STUB_DRIFT_JSON="$tmp/lane-drift.json" run_lane idfail; [ "$lane_rc" -ne 0 ] && grep -qx down "$tmp/log-idfail" && ! grep -qx drift "$tmp/log-idfail"'
check "lane, missing local MPM_UTILS_SCRIPTS: exit non-zero naming the variable, no ssh" 'set +e; CHECKUP_REMOTE_HOST=stub-builder MPM_UTILS_SCRIPTS="$tmp/nope" STUB_LOG="$tmp/log-nolocal" PATH="$tmp/bin:$PATH" bash "$repo/scripts/search_checkup_remote.sh" --out-dir "$tmp/out-nolocal" >/dev/null 2>"$tmp/stderr-nolocal"; rc=$?; set -e; [ "$rc" -ne 0 ] && grep -q "MPM_UTILS_SCRIPTS: $tmp/nope not found; set MPM_UTILS_SCRIPTS" "$tmp/stderr-nolocal" && [ ! -e "$tmp/log-nolocal" ]'
check "lane, remote synced script missing: exit non-zero naming the variable, no remote up" 'STUB_REMOTE_SRC=missing STUB_DRIFT_JSON="$tmp/lane-drift.json" run_lane noremote; [ "$lane_rc" -ne 0 ] && grep -q "CHECKUP_REMOTE_HOST: ~/evo/src/selftestkey" "$tmp/stderr-noremote" && ! grep -qx up "$tmp/log-noremote"'
check "lane, CHECKUP_REMOTE_HOST unset: exit non-zero naming the variable, no ssh, scp or evo call" 'set +e; env -u CHECKUP_REMOTE_HOST STUB_ANY="$tmp/any-nohost" MPM_UTILS_SCRIPTS="$tmp/utils" PATH="$tmp/bin:$PATH" bash "$repo/scripts/search_checkup_remote.sh" --out-dir "$tmp/out-nohost" >/dev/null 2>"$tmp/stderr-nohost"; rc=$?; set -e; [ "$rc" -ne 0 ] && grep -q "CHECKUP_REMOTE_HOST" "$tmp/stderr-nohost" && [ ! -e "$tmp/any-nohost" ]'
check "lane, MPM_UTILS_SCRIPTS unset: exit non-zero naming the variable, no ssh, scp or evo call" 'set +e; env -u MPM_UTILS_SCRIPTS CHECKUP_REMOTE_HOST=stub-builder STUB_ANY="$tmp/any-noutils" PATH="$tmp/bin:$PATH" bash "$repo/scripts/search_checkup_remote.sh" --out-dir "$tmp/out-noutils" >/dev/null 2>"$tmp/stderr-noutils"; rc=$?; set -e; [ "$rc" -ne 0 ] && grep -q "MPM_UTILS_SCRIPTS is not set" "$tmp/stderr-noutils" && [ ! -e "$tmp/any-noutils" ]'

[ "$fails" -eq 0 ] || { echo "search_checkup_remote_selftest: $fails check(s) failed"; exit 1; }
echo "search_checkup_remote_selftest: all checks passed"
