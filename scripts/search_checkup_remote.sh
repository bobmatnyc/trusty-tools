#!/usr/bin/env bash
#
# search_checkup_remote.sh — the trusty-search lane of the fortnightly checkup,
# run on the remote Linux builder (issue #12742).
#
# Why: the checkup's search side ran only on the Mac, against the live daemon,
#   so it shared the Studio's foreground and had no Linux numbers. This lane
#   runs the two existing search measurements on the builder against a sandbox daemon
#   and prints an aggregates-only summary for docs/trusty-search/perf/<date>.md.
#   It adds no benchmark: it reuses scripts/drift_test_mem_search.py (search
#   lanes, public golden set) and the `baseline_trusty_tools` suite with its
#   schema-1 envelope (crates/trusty-search/tests/support/perf_envelope.rs).
# What, from the Mac, in a committed clean linked worktree:
#   1. `evo cargo build --release -p trusty-search --bins` (syncs this tree to
#      the builder ~/evo/src/<key>; binaries land in ~/evo/target/<key>/release).
#   2. Builder `up`: copies CORPUS_PATHS of the synced tree to
#      ~/analytics/ts-checkup/run-<stamp>/corpus, fails if a golden path is
#      not in the copy (--check-corpus), marks it a test corpus,
#      starts scripts/sandbox_search_daemon.sh on run-<stamp>/sb (the only
#      launcher allowed, #9121), allowlists and indexes the copy, and waits
#      until every stage reads ready (CHECKUP_INDEX_WAIT_S, default 5400).
#      The corpus lives under ~/analytics because the daemon refuses /tmp.
#   3. Builder `drift`: runs the drift test's search lanes on the sandbox with the
#      public golden set re-pointed at the sandbox index, an empty private set,
#      no baseline (the committed one is a Mac run; hosts are never compared)
#      and a run-local results file; keeps the lane metrics only.
#   4. `evo cargo test --release -p trusty-search --test baseline_trusty_tools
#      -- --include-ignored --test-threads=1` with the suite's env set through
#      cargo `--config env.*` (evo forwards no other variable), envelope to
#      the run dir.
#   5. Builder `down`: stops the sandbox; copies drift.json and envelope.json to
#      --out-dir; removes the run dir (only a path under
#      ~/analytics/ts-checkup/run-*). The daemon is stopped on any exit.
#   6. Prints the summary (also --out-dir/summary.md): lane recall@5/@10,
#      MRR, p50/p95, degraded and cold shares, finding count, and the envelope
#      rows. No query text, golden content, file path or drawer text.
#
# Usage: CHECKUP_REMOTE_HOST=<ssh host> scripts/search_checkup_remote.sh [--out-dir DIR]
#   CHECKUP_REMOTE_HOST  required for a Mac run: the builder's ssh host (no default)
#   MPM_UTILS_SCRIPTS    required for a Mac run: the directory holding the evo wrapper (no default)
#        scripts/search_checkup_remote.sh --summarize DRIFT_JSON ENVELOPE_JSON BENCH_LOG
#        scripts/search_checkup_remote.sh --reduce-drift RUNS_JSONL   (the drift.json step)
#        scripts/search_checkup_remote.sh --check-corpus GOLDEN_JSON CORPUS_DIR
#        scripts/search_checkup_remote.sh --check-lane DRIFT_JSON   (exit 1 on a crashed or empty search lane)
#        (builder side, called by the Mac run) --remote up|drift|down KEY RUN [ID]
#   --out-dir  default .trusty-mpm/perf/trusty-search/checkup/<UTC stamp>
# Exit: 0 the lane ran clean: bench passed with an envelope, the search lane
#   produced metrics, cleanup succeeded (drift findings alone stay exit 0, they
#   are in the summary); 1 a step failed, the bench failed or wrote no
#   envelope, the search lane crashed or was empty, or cleanup failed
#   (the summary is still written); 2 usage.
#
# Test: scripts/search_checkup_remote_selftest.sh
#
# Portability: bash 3.2 (macOS) and bash 5 (Linux); needs jq, rsync, python3.

if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
# The evo wrapper directory comes only from MPM_UTILS_SCRIPTS; no path is baked in
# (main_mac stops when it is unset or empty).
MPM_UTILS="${MPM_UTILS_SCRIPTS:-}"
# The builder's ssh host comes only from CHECKUP_REMOTE_HOST; no host is baked in
# (main_mac stops when it is unset or empty).
REMOTE_HOST="${CHECKUP_REMOTE_HOST:-}"
REMOTE_SSH=(ssh -o BatchMode=yes -o ConnectTimeout=10 "$REMOTE_HOST")
RUN_PARENT='analytics/ts-checkup'
TOOLCHAIN="1.99.0"
INDEX_NAME=ts-checkup
# #12742 (df-D61): the corpus is only what the public golden set and the
# baseline_trusty_tools queries target; the whole tree (350k chunks) did not
# finish embedding inside the wait on a loaded builder. --check-corpus refuses a
# run when a golden path falls outside this list.
CORPUS_PATHS=(crates/trusty-search/src crates/trusty-memory/src docs/adr docs/reference)

die() {
	printf 'search_checkup_remote: %s\n' "$1" >&2
	exit "${2:-1}"
}

# --- summary (pure: reads two JSON files and a test log) ---------------------

# Keep only the aggregates of the last drift row: per-lane metrics, versions,
# index sizes and the finding count. Drops `queries`, `findings` text, golden
# digests and warm-up detail, so nothing query-shaped leaves the builder.
reduce_drift() {
	tail -n 1 "$1" | jq '{ts, versions, indexes: [.indexes[]? | {chunks, disk_bytes}], metrics, findings_count: (.findings | length), lane_failed: ([.findings[]? | select(startswith("search lane failed"))] | length)}'
}

# Fail unless the search lane produced scored metrics. The drift test turns a
# thrown lane into a finding and exits 2, the same as a plain drift finding, so
# only the metrics tell a crash (none, or none with n > 0) from real drift.
lane_ok() {
	jq -e '((.lane_failed // 0) == 0) and ([(.metrics // {}) | to_entries[] | select(.key | startswith("search")) | select((.value.n // 0) > 0)] | length > 0)' "$1" >/dev/null
}

# Render the aggregates-only markdown summary on stdout.
summarize() {
	local drift=$1 env=$2 log=$3
	[ -r "$drift" ] || die "no drift metrics at $drift"
	printf '# trusty-search checkup, remote Linux lane\n\n'
	jq -r '"- date: \(.ts)\n- trusty-search: \(.versions["trusty-search"] // "?")\n- index chunks: \([.indexes[]?.chunks] | add // "?")\n- drift findings: \(.findings_count) (lane errors and coverage only: the Mac baseline is another host, so no compare)"' "$drift"
	printf '\n## Drift test, search lanes\n\n'
	printf '| lane | n | R@5 | R@10 | MRR | p50 ms | p95 ms | degraded | cold |\n|---|---|---|---|---|---|---|---|---|\n'
	jq -r '.metrics | to_entries[] | select(.key | startswith("search"))
		| .value as $m | "| \(.key) | \($m.n) | \($m.recall5) | \($m.recall10) | \($m.mrr) | \($m.p50_ms) | \($m.p95_ms) | \($m.degraded_share) | \($m.embed_cold_share // "-") |"' "$drift"
	printf '\n## baseline_trusty_tools\n\n'
	if [ -r "$log" ]; then
		grep -E '^test result:' "$log" | sed 's/^/- /' || printf -- '- no test result line\n'
	fi
	if [ -r "$env" ]; then
		jq -r '"- host: \(.host.os) \(.host.cpu // "") \(.host.ram_gb // "?") GB, load \(.load.before // "?") -> \(.load.after // "?")\n"' "$env"
		printf '| dimension | metric | unit | n | p50 | p95 | p99 | max | value |\n|---|---|---|---|---|---|---|---|---|\n'
		jq -r 'def r2(x): if x == null then "-" else (x * 100 | round / 100) end; .results[] | "| \(.dimension) | \(.metric) | \(.unit) | \(.n // "-") | \(r2(.p50)) | \(r2(.p95)) | \(r2(.p99)) | \(r2(.max)) | \(r2(.value)) |"' "$env"
	else
		printf -- '- no envelope written\n'
	fi
}

# --- Builder side ----------------------------------------------------------------

# Fail unless every path the golden set expects is a file in the corpus copy.
check_corpus() {
	local golden=$1 corpus=$2 missing
	missing=$(jq -r '.search[].expected[]' "$golden" | sort -u | while IFS= read -r f; do
		[ -f "$corpus/$f" ] || printf '%s\n' "$f"
	done)
	[ -z "$missing" ] || die "narrowed corpus lacks golden path(s): $(printf '%s' "$missing" | tr '\n' ' ')(add their directory to CORPUS_PATHS)"
}

# The environment every sandbox CLI call runs under: nothing but the sandbox.
sandbox_env() {
	local run=$1
	echo env -i HOME="$run/sb/home" PATH=/usr/bin:/bin TRUSTY_SANDBOX=1 \
		TRUSTY_DATA_DIR="$run/sb/data/trusty-search" TRUSTY_NO_AUTO_DISCOVER=1
}

remote_up() {
	local key=$1 run=$2 src="$HOME/evo/src/$1" bin="$HOME/evo/target/$1/release/trusty-search"
	local wait_s=${CHECKUP_INDEX_WAIT_S:-5400} sock="$run/sb/data/trusty-search/trusty-search.sock" t=0
	[ -x "$bin" ] || die "no release binary at $bin"
	mkdir -p "$run/sb"
	mkdir -p "$run/corpus"
	(cd "$src" && rsync -a --relative "${CORPUS_PATHS[@]}" "$run/corpus/")
	check_corpus "$src/testdata/drift/mem-search/golden.public.json" "$run/corpus"
	: >"$run/corpus/.trusty-search-test-corpus"
	# #12742: the subshell's own fds point at /dev/null too, or it holds the
	# ssh channel open and the Mac side never returns.
	(cd "$run" && setsid bash "$src/scripts/sandbox_search_daemon.sh" --bin "$bin" --dir "$run/sb" \
		--model-cache "$HOME/.cache/fastembed" >"$run/daemon.log" 2>&1 </dev/null &) >/dev/null 2>&1 </dev/null
	until [ -S "$sock" ]; do
		t=$((t + 2)); [ "$t" -le 90 ] || die "sandbox socket did not appear: $run/daemon.log"
		sleep 2
	done
	cd "$run/corpus"
	$(sandbox_env "$run") "$bin" index add "$run/corpus" >"$run/index.log" 2>&1
	$(sandbox_env "$run") "$bin" index "$run/corpus" --name "$INDEX_NAME" --timeout "$wait_s" >>"$run/index.log" 2>&1
	t=0
	local stages
	while :; do
		stages=$($(sandbox_env "$run") "$bin" index-status "$INDEX_NAME" --json | jq -r '[.stages[]?.status] | join(" ")')
		case " $stages " in *" failed "*) die "index stage failed ($stages): $run/index.log" ;; esac
		[ -z "$(printf '%s\n' $stages | grep -vx ready)" ] && [ -n "$stages" ] && break
		t=$((t + 15)); [ "$t" -le "$wait_s" ] || die "index not ready after ${wait_s}s ($stages)"
		sleep 15
	done
	local id=$INDEX_NAME
	printf 'INDEX_ID=%s\n' "$id"
}

remote_drift() {
	local key=$1 run=$2 id=$3 src="$HOME/evo/src/$1" rel="$HOME/evo/target/$1/release" rc=0
	jq --arg id "$id" '.search |= map(.index = $id)' "$src/testdata/drift/mem-search/golden.public.json" >"$run/golden.public.json"
	printf '{"search": [], "memory": []}\n' >"$run/golden.private.json"
	(cd "$src" && env -i HOME="$run/sb/home" PATH="$rel:/usr/bin:/bin" TRUSTY_SANDBOX=1 \
		TRUSTY_DATA_DIR="$run/sb/data/trusty-search" TRUSTY_NO_AUTO_DISCOVER=1 \
		python3 -I scripts/drift_test_mem_search.py --lanes search \
		--golden-public "$run/golden.public.json" --golden-private "$run/golden.private.json" \
		--baseline "$run/no-baseline.json" --results "$run/runs.jsonl" >"$run/drift.log" 2>&1) || rc=$?
	# The drift test exits 2 on findings; anything else, or no row, is a failure.
	[ "$rc" -eq 0 ] || [ "$rc" -eq 2 ] || die "drift test exited $rc: $run/drift.log"
	reduce_drift "$run/runs.jsonl" >"$run/drift.json"
	lane_ok "$run/drift.json" || die "search lane crashed or produced no metrics: $run/drift.log"
}

remote_down() {
	local key=$1 run=$2
	case "$run" in *..*) die "refusing run dir $run" ;; esac
	case "$run" in "$HOME/$RUN_PARENT"/run-*) ;; *) die "refusing run dir $run" ;; esac
	[ ! -e "$run/sb/sandbox.pid" ] || bash "$HOME/evo/src/$key/scripts/sandbox_search_daemon.sh" --stop "$run/sb"
	rm -rf "$run"
}

# --- Mac side ----------------------------------------------------------------

main_mac() {
	# #12742: key, run and out_dir are globals: the EXIT trap runs after this
	# function returns, when its locals are gone (`key: unbound variable`).
	out_dir=$1 key='' run=''
	local sha stamp id log rc=0 up_out have_env=1 remote_home
	# Before any ssh, scp or evo call: there is no default builder host.
	[ -n "$REMOTE_HOST" ] || die "CHECKUP_REMOTE_HOST is not set; set it to the ssh host of the builder evo syncs to"
	[ -n "$MPM_UTILS" ] || die "MPM_UTILS_SCRIPTS is not set; set it to the directory holding the evo wrapper"
	# df-D67: no operator path is baked in; a missing path names its variable.
	[ -x "$MPM_UTILS/evo" ] || die "MPM_UTILS_SCRIPTS: $MPM_UTILS not found; set MPM_UTILS_SCRIPTS"
	[ -z "$(git -C "$REPO_ROOT" status --porcelain)" ] || die "tree is dirty; commit first (evo syncs the committed tree)"
	key=$("$MPM_UTILS/evo" key) || die "evo key failed"
	sha=$(git -C "$REPO_ROOT" rev-parse HEAD)
	stamp=$(date -u +%Y%m%dT%H%M%SZ)
	remote_home=$("${REMOTE_SSH[@]}" 'printf %s "$HOME"') && [ -n "$remote_home" ] ||
		die "CHECKUP_REMOTE_HOST: could not resolve \$HOME on $REMOTE_HOST; set CHECKUP_REMOTE_HOST"
	run="$remote_home/$RUN_PARENT/run-$stamp"
	mkdir -p "$out_dir"
	log="$out_dir/bench.log"
	"$MPM_UTILS/evo" cargo +"$TOOLCHAIN" build --release -p trusty-search --bins >"$out_dir/build.log" 2>&1 ||
		die "release build failed: $out_dir/build.log"
	"${REMOTE_SSH[@]}" "test -f \"\$HOME/evo/src/$key/scripts/search_checkup_remote.sh\"" ||
		die "CHECKUP_REMOTE_HOST: ~/evo/src/$key/scripts/search_checkup_remote.sh not found on $REMOTE_HOST; set CHECKUP_REMOTE_HOST to the builder evo syncs to"
	evo_remote() { "${REMOTE_SSH[@]}" "bash ~/evo/src/$key/scripts/search_checkup_remote.sh --remote $*"; }
	# Tear down on every exit. A failed `down` fails the lane (fail closed), and a
	# lane that already failed keeps its own status. Only the recorded daemon pid
	# is ever stopped (remote_down).
	cleanup_mac() {
		local st=$?
		trap - EXIT
		if ! evo_remote down "$key" "$run" >>"$out_dir/down.log" 2>&1; then
			echo "search_checkup_remote: builder cleanup failed; see $out_dir/down.log" >&2
			[ "$st" -ne 0 ] || st=1
		fi
		exit "$st"
	}
	trap cleanup_mac EXIT
	up_out=$(evo_remote up "$key" "$run") || die "sandbox or index setup failed on the builder ($run)"
	id=$(printf '%s\n' "$up_out" | sed -n 's/^INDEX_ID=//p')
	[ -n "$id" ] || die "sandbox or index setup failed on the builder ($run)"
	evo_remote drift "$key" "$run" "$id" || die "drift step failed on the builder ($run/drift.log)"
	# #12742: evo refuses a bare `cargo test` (D3b); a bench is not a gate.
	"$MPM_UTILS/evo" --iterate cargo +"$TOOLCHAIN" test --release -p trusty-search --test baseline_trusty_tools \
		--config "env.TRUSTY_SEARCH_BENCH_SOCKET=\"$run/sb/data/trusty-search/trusty-search.sock\"" \
		--config "env.TRUSTY_SEARCH_BENCH_INDEX=\"$id\"" \
		--config "env.TRUSTY_SEARCH_TEST_CORPUS_ROOT=\"$run/corpus\"" \
		--config "env.TRUSTY_SEARCH_BENCH_ENVELOPE=\"$run/envelope.json\"" \
		--config "env.TRUSTY_SEARCH_BENCH_COMMIT=\"$sha\"" \
		--config 'env.TRUSTY_SEARCH_BENCH_LABEL="remote-linux"' \
		-- --include-ignored --nocapture --test-threads=1 >"$log" 2>&1 || rc=$?
	scp -q "$REMOTE_HOST:$run/drift.json" "$out_dir/drift.json" || die "could not copy drift.json"
	scp -q "$REMOTE_HOST:$run/envelope.json" "$out_dir/envelope.json" || have_env=0
	summarize "$out_dir/drift.json" "$out_dir/envelope.json" "$log" | tee "$out_dir/summary.md"
	[ "$rc" -eq 0 ] || die "bench exited $rc: $log"
	[ "$have_env" -eq 1 ] || die "bench wrote no envelope"
	lane_ok "$out_dir/drift.json" || die "search lane crashed or produced no metrics ($out_dir/drift.json)"
}

case "${1:-}" in
--reduce-drift)
	[ $# -eq 2 ] || die "--reduce-drift takes RUNS_JSONL" 2
	reduce_drift "$2"
	;;
--check-lane)
	[ $# -eq 2 ] || die "--check-lane takes DRIFT_JSON" 2
	lane_ok "$2" || die "search lane crashed or produced no metrics ($2)"
	;;
--check-corpus)
	[ $# -eq 3 ] || die "--check-corpus takes GOLDEN_JSON CORPUS_DIR" 2
	check_corpus "$2" "$3"
	;;
--summarize)
	[ $# -eq 4 ] || die "--summarize takes DRIFT_JSON ENVELOPE_JSON BENCH_LOG" 2
	summarize "$2" "$3" "$4"
	;;
--remote)
	[ $# -ge 4 ] || die "--remote takes PHASE KEY RUN [ID]" 2
	case "$2" in
	up) remote_up "$3" "$4" ;;
	drift) [ $# -eq 5 ] || die "--remote drift takes KEY RUN ID" 2; remote_drift "$3" "$4" "$5" ;;
	down) remote_down "$3" "$4" ;;
	*) die "unknown remote phase $2" 2 ;;
	esac
	;;
--out-dir)
	[ $# -eq 2 ] || die "--out-dir takes DIR" 2
	main_mac "$2"
	;;
"")
	main_mac "$REPO_ROOT/.trusty-mpm/perf/trusty-search/checkup/$(date -u +%Y%m%dT%H%M%SZ)"
	;;
*) die "unknown argument $1" 2 ;;
esac
