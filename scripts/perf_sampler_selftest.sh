#!/usr/bin/env bash
#
# perf_sampler_selftest.sh — cases for scripts/perf_sampler.sh (issue #10210,
# phase 4).
#
# Why: the sampler must fail closed and must not leak a private name or path
#   (#10210 criteria 5 and 6). A sampler only ever seen passing cannot be told
#   apart from one that reports every run as ok, so each case asserts the exit
#   code, the envelope outcome and what the run wrote.
# What: stub mode (the default, no daemon, no cargo) drives the sampler through
#   its PERF_SAMPLER_* hooks: a stub socket client answering from canned
#   replies that carry a private palace/index name and a host path, a load
#   sequence, an RSS reading and a no-op sleep. Cases: a good memory run and a
#   good search run (same top-level envelope keys, rank labels only, no name
#   or path, allowlisted methods only), L1 60-71 with no --load-stop (runs);
#   with --load-stop 8, L1 8.0 (runs), L1 above 8 before the first sample
#   (skipped) and after one (stopped); and one failed case per
#   failure branch: load unreadable, no reply, not JSON, an RPC error whose
#   message names a path, a missing figure, a zero RAM figure, an unreadable
#   RSS, a zero RSS, and a string result from memory.status, console_metrics
#   `.metrics` and search.indexes.list. A last case kills the sampler with
#   SIGKILL in a reused --out-dir holding an earlier ok envelope and checks
#   none is left. The call-time cases (#14646) run a fake daemon on a real
#   socket with the default limits (a fast sample, then a reply after 5.5 s)
#   and, with shorter limits, no reply, a late error reply, and partial replies.
#   `--live` instead starts one sandbox daemon per tool with
#   scripts/sandbox_memory_daemon.sh and scripts/sandbox_search_daemon.sh
#   (search pinned to TRUSTY_EMBEDDER=stdio, so no python venv download),
#   creates a palace and an index with private names, runs the real sampler
#   for two samples each, greps both outputs for the names and paths, compares
#   the envelope keys and stops both daemons. It runs installed binaries only.
#
# Test: this IS the test. Run directly:
#   ./scripts/perf_sampler_selftest.sh          # stub cases
#   ./scripts/perf_sampler_selftest.sh --live   # sandbox-daemon smoke
#
# Portability: bash 3.2 (macOS) and bash 5 (Linux); needs jq and perl.

if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SAMPLER="$SCRIPT_DIR/perf_sampler.sh"
SECRET="zz-p4-secret"

work="$(mktemp -d "${TMPDIR:-/tmp}/perf_sampler_selftest.XXXXXX")"
sockdir="$(mktemp -d /tmp/pss.XXXXXX)" # short: a socket path must stay under 104 bytes
daemon_pid=""
cleanup() {
	[ -z "$daemon_pid" ] || kill "$daemon_pid" 2>/dev/null || true
	rm -rf "$sockdir"
	if [ -z "${PERF_SELFTEST_KEEP:-}" ]; then rm -rf "$work"; else echo "work dir: $work"; fi
}
trap cleanup EXIT

fail=0
pass() { printf 'PASS %s\n' "$1"; }
bad() {
	printf 'FAIL %s: %s\n' "$1" "$2"
	fail=1
}
# Fails when the output dir names a private palace/index or a host path.
leaks() { # $1 = dir, rest = extra literal strings
	local dir="$1"
	shift
	grep -rlE "$SECRET|/Users/|/home/|/private/|/tmp/|Application Support|data_root|root_path" "$dir" && return 0
	for s in "$@"; do grep -rlF "$s" "$dir" && return 0; done
	return 1
}

# A version manager's shim does not run under the sandbox's `env -i` PATH, so
# the live mode passes the first real binary on PATH.
real_bin() {
	local d
	local IFS=:
	for d in $PATH; do
		case "$d" in */shims | */shims/*) continue ;; esac
		[ -x "$d/$1" ] && { echo "$d/$1"; return 0; }
	done
	echo "$1"
}

# --live: one real sandbox daemon per tool, two real samples each (#10210
# criterion 5 grep test and the phase 4 binary smoke).
live() {
	local mem="$work/m" srch="$work/s" mpid spid out
	# Short dirs: the sandbox socket path must stay under 100 bytes.
	mem="$(mktemp -d /tmp/p4m.XXXXXX)" srch="$(mktemp -d /tmp/p4s.XXXXXX)"
	# trusty-search refuses an index root under any temp dir, so the empty
	# root sits in the ignored .trusty-mpm/ of this checkout.
	local root="$SCRIPT_DIR/../.trusty-mpm/perf/selftest/$SECRET-root-$$"
	mkdir -p "$root"
	root="$(cd "$root" && pwd)"
	# A fresh search daemon accepts no index root (default-deny); allow this
	# one in the sandbox HOME's config dir (macOS and XDG locations).
	local cfg
	for cfg in "$srch/home/Library/Application Support/trusty-search" "$srch/home/.config/trusty-search"; do
		mkdir -p "$cfg"
		printf '[[index]]\npath = "%s"\n' "$root" >"$cfg/allowlist.toml"
	done
	"$SCRIPT_DIR/sandbox_memory_daemon.sh" --bin "$(real_bin trusty-memory)" --dir "$mem" >"$work/mem.log" 2>&1 &
	mpid=$!
	TRUSTY_EMBEDDER=stdio "$SCRIPT_DIR/sandbox_search_daemon.sh" --bin "$(real_bin trusty-search)" \
		--dir "$srch" >"$work/srch.log" 2>&1 &
	spid=$!
	local msock="$mem/data/trusty-memory/trusty-memory.sock" ssock="$srch/data/trusty-search.sock"
	for _ in $(seq 1 60); do [ -S "$msock" ] && [ -S "$ssock" ] && break; sleep 1; done
	if [ -S "$msock" ] && [ -S "$ssock" ]; then
		printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"palace_create\",\"params\":{\"name\":\"$SECRET-palace\",\"force\":true}}" |
			nc -U -w 5 "$msock" >"$work/mk-palace" || true
		printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"search.index.create\",\"params\":{\"id\":\"$SECRET-index\",\"root_path\":\"$root\"}}" |
			nc -U -w 5 "$ssock" >"$work/mk-index" || true
		for t in memory search; do
			out="$work/live-$t"
			local sock="$msock" rc=0
			[ "$t" = memory ] || sock="$ssock"
			PERF_SAMPLER_SLEEP_CMD=true "$SAMPLER" --tool "$t" --socket "$sock" --max-samples 2 \
				--out-dir "$out" >/dev/null 2>"$work/live-$t.err" || rc=$?
			local named
			named="$(jq -r '[.results[] | select(.rank_label) | .rank_label] | unique | join(",")' "$out/envelope.json" 2>/dev/null || echo none)"
			if [ "$rc" != 0 ]; then
				bad "live $t" "exit $rc: $(jq -r .reason "$out/envelope.json" 2>/dev/null || tail -n 1 "$work/live-$t.err")"
			elif [ -z "$named" ] || [ "$named" = none ]; then
				bad "live $t" "the private palace/index was not sampled (rank labels '$named'; setup: $(head -c 200 "$work/mk-palace" "$work/mk-index" | tr '\n' ' '))"
			elif leak="$(leaks "$out" "$mem" "$srch" "$HOME")"; then
				bad "live $t" "private name or path in $leak"
			else
				pass "live $t: exit 0, $(jq -r '"\(.outcome) good=\(.sampling.good) under_load=\(.sampling.under_load) version=\(.version)"' "$out/envelope.json"), rank labels $named, no name or path"
			fi
		done
		if [ "$(jq -c keys "$work/live-memory/envelope.json" 2>/dev/null)" = "$(jq -c keys "$work/live-search/envelope.json" 2>/dev/null)" ]; then
			pass "live: same top-level envelope keys for memory and search"
		else
			bad "live keys" "memory and search envelope keys differ"
		fi
	else
		bad "live" "a sandbox socket did not appear within 60 s: memory: $(tail -n 2 "$work/mem.log" | tr '\n' ' ') search: $(tail -n 2 "$work/srch.log" | tr '\n' ' ')"
	fi
	"$SCRIPT_DIR/sandbox_memory_daemon.sh" --stop "$mem" >/dev/null 2>&1 || bad "live" "memory sandbox did not stop"
	"$SCRIPT_DIR/sandbox_search_daemon.sh" --stop "$srch" >/dev/null 2>&1 || bad "live" "search sandbox did not stop"
	wait "$mpid" "$spid" 2>/dev/null || true
	rm -rf "$mem" "$srch"
	rmdir "$root" 2>/dev/null || true
}
if [ "${1:-}" = --live ]; then
	live
	if [ "$fail" -ne 0 ]; then echo "perf_sampler_selftest --live: FAILED"; exit 1; fi
	echo "perf_sampler_selftest --live: all cases passed"
	exit 0
fi

cat >"$work/rpc" <<'EOF'
#!/usr/bin/env bash
# Stub socket client: $1 = socket, $2 = request. Replies from canned JSON.
m="$(jq -r .method <<<"$2")"
[ "$m" != tools/call ] || m="tools/call:$(jq -r .params.name <<<"$2")"
echo "$m" >>"$STUB_CALLS"
case " ${STUB_BREAK:-} $m " in # #14646: late or missing replies to console_metrics
*" hang tools/call:console_metrics "*) exec sleep 30 ;;
*" late "*"tools/call:console_metrics "*) sleep 3.3 ;;
esac
case " ${STUB_BREAK:-} $m " in
*" cmerror "*"tools/call:console_metrics "*)
	echo '{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"zz-p4-secret"}}'; exit 0 ;;
esac
case " ${STUB_BREAK:-} " in
*" noreply "*) exit 0 ;;
*" notjson "*) echo "<html>bad gateway</html>"; exit 0 ;;
*" rpcerror "*) echo '{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"no project root at /Users/stub/zz-p4-secret-palace"}}'; exit 0 ;;
# #10210: a hard kill mid-run (case 17); the sampler's own processes only.
*" kill "*) kill -KILL "$(cat "$STUB_PIDFILE")"; exit 0 ;;
esac
# #10210: a result that is a JSON string instead of an object (case 7-14 table).
case " ${STUB_BREAK:-} $m " in
*" strstatus memory.status "* | *" strlist search.indexes.list "*)
	echo '{"jsonrpc":"2.0","id":1,"result":"zz-p4-secret not an object"}'; exit 0 ;;
esac
case "$m" in
memory.status) r='{"cached_palace_count":1,"data_root":"/Users/stub/Library/Application Support/trusty-memory","palace_count":2,"total_drawers":40,"total_kg_triples":9,"total_vectors":40,"version":"9.9.9"}' ;;
tools/call:console_metrics)
	ram=1000000
	case " ${STUB_BREAK:-} " in *" zeroram "*) ram=0 ;; esac
	rep="$(jq -cn --argjson ram "$ram" '{service_id: "trusty-memory", status: "ok", version: "9.9.9",
		metrics: {data_root: "/Users/stub/Library/Application Support/trusty-memory", ram_bytes: $ram,
		ram_heap_bytes: 900, ram_file_backed_bytes: 100, disk_bytes: 5000, palace_count: 2,
		cached_palace_count: 1, total_drawers: 40, total_vectors: 40, total_kg_triples: 9, total_rooms: 1,
		palaces: [{id: "zz-p4-secret-small", name: "zz-p4-secret-small", disk_bytes: 1000, drawer_count: 10,
		  vector_count: 10, kg_triple_count: 2},
		 {id: "zz-p4-secret-big", name: "zz-p4-secret-big", disk_bytes: 4000, drawer_count: 30,
		  vector_count: 30, kg_triple_count: 7}]}}')"
	case " ${STUB_BREAK:-} " in *" missing "*) rep="$(jq -c 'del(.metrics.total_vectors)' <<<"$rep")" ;; esac
	# #14646: the daemon's own time limit cut the collection off.
	case " ${STUB_BREAK:-} " in *" partial "*) rep="$(jq -c '.metrics += {partial: true, missing_phases: ["store_walk"], disk_bytes: null}' <<<"$rep")" ;; esac
	case " ${STUB_BREAK:-} " in *" strmetrics "*) rep="$(jq -c '.metrics = "zz-p4-secret"' <<<"$rep")" ;; esac
	r="$(jq -cn --arg t "$rep" '{content: [{type: "text", text: $t}]}')"
	;;
search.health) r='{"status":"ok","version":"0.61.0","rss_mb":20,"cpu_pct":1.5,"uptime_secs":100,"indexes":2,"indexes_populated":2,"indexes_empty":0,"total_chunks":300,"disk_bytes":9000,"background_reindex_queue_depth":0,"deferred_embed_queue_depth":0,"embedder_recent_timeout_count":0,"transport":{"socket_path":"/Users/stub/.trusty/trusty-search.sock"},"warmboot_summary":{"indexes_loaded":2}}' ;;
search.indexes.list) r='{"indexes":[{"id":"zz-p4-secret-a","root_path":"/Users/stub/code/zz-p4-secret-a","size_bytes":100},{"id":"zz-p4-secret-b","root_path":"/Users/stub/code/zz-p4-secret-b","size_bytes":900}]}' ;;
*) echo '{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"stub: unexpected method"}}'; exit 0 ;;
esac
jq -cn --argjson r "$r" '{jsonrpc: "2.0", id: 1, result: $r}'
EOF
cat >"$work/load" <<'EOF'
#!/usr/bin/env bash
# Prints the next "L1 L15" line of $STUB_LOADS, repeating the last one.
n=$(($(cat "$STUB_LOADN") + 1)); echo "$n" >"$STUB_LOADN"
line="$(tr ',' '\n' <<<"$STUB_LOADS" | sed -n "${n}p")"
[ -n "$line" ] || line="$(tr ',' '\n' <<<"$STUB_LOADS" | tail -n 1)"
[ "$line" != fail ] || exit 1
echo "$line 1.00"
EOF
cat >"$work/rss" <<'EOF'
#!/usr/bin/env bash
case " ${STUB_BREAK:-} " in *" norss "*) exit 1 ;; *" zerorss "*) echo 0; exit 0 ;; esac
echo 51200
EOF
cat >"$work/launch" <<'EOF'
#!/usr/bin/env bash
# Records the sampler's pid for the kill stub; exec keeps the pid.
echo $$ >"$STUB_PIDFILE"
exec "$@"
EOF
cat >"$work/fake_daemon.pl" <<'EOF'
# Fake daemon: SOCKET SLOW_AT DELAY_S. Answers through the stub client, call
# number SLOW_AT after DELAY_S. A connection stays open until the next one, so
# the sampler must stop at the end of the reply, not at end of file.
use strict; use IO::Socket::UNIX;
my ($path, $slow_at, $delay) = @ARGV;
my $srv = IO::Socket::UNIX->new(Local => $path, Listen => 5) or die "listen: $!";
$SIG{PIPE} = "IGNORE";
my ($n, $held) = (0);
while (my $c = $srv->accept) {
	my $req = <$c>;
	chomp $req;
	select(undef, undef, undef, $delay) if ++$n == $slow_at;
	open(my $r, "-|", $ENV{STUB_RPC}, $path, $req) or die;
	print {$c} (<$r>);
	$c->flush;
	$held = $c;
}
EOF
chmod +x "$work/rpc" "$work/load" "$work/rss" "$work/launch"

# run_case NAME TOOL LOADS [sampler flags]; sets rc, out, env (envelope), calls.
run_case() {
	local name="$1" tool="$2" loads="$3"
	shift 3
	out="$work/$name/out"
	calls="$work/$name/calls"
	mkdir -p "$out"
	: >"$calls"
	echo 0 >"$work/$name/loadn"
	rc=0
	STUB_CALLS="$calls" STUB_PIDFILE="$work/$name/pid" STUB_LOADS="$loads" STUB_LOADN="$work/$name/loadn" \
		PERF_SAMPLER_RPC_CMD="${RPC_HOOK-$work/rpc}" PERF_SAMPLER_LOAD_CMD="$work/load" \
		PERF_SAMPLER_RSS_CMD="$work/rss" PERF_SAMPLER_SLEEP_CMD=true \
		"$work/launch" "$SAMPLER" --tool "$tool" --socket "$work/none.sock" --pid 4242 --out-dir "$out" \
		--max-samples 3 "$@" >"$work/$name/stdout" 2>"$work/$name/stderr" || rc=$?
	env="$out/envelope.json"
}
summary() { jq -r '"\(.outcome) good=\(.sampling.good) results=\(.results | length)"' "$env" 2>/dev/null || echo "no-envelope"; }

# 1-2. Good runs: ok, rank labels only, nothing private, allowlisted methods.
for tool in memory search; do
	run_case "good-$tool" "$tool" "1.50"
	got="$rc $(summary)"
	if [ "$rc" != 0 ] || ! jq -e '.outcome == "ok" and .sampling.good == 3 and (.results | length) > 0
		and .reason == null' "$env" >/dev/null; then
		bad "good $tool" "got '$got'"
	elif leak="$(leaks "$out")"; then
		bad "good $tool" "private name or path in $leak"
	elif ! jq -e '.calls.limit_ms == 5000 and .calls.wait_ms == 60000 and .calls.outside_rpc.n == 3
		and (.calls.methods | length == 2 and all(.calls == 3 and .n == 3 and .failed == 0 and .no_reply == 0
			and .p50_ms > 0 and .max_ms >= .p95_ms))' "$env" >/dev/null ||
		! jq -es 'all((.calls | length == 2 and all(.ms > 0 and .outcome == "ok"))
			and .outside_rpc_ms >= 0 and .sample_ms == .outside_rpc_ms + ([.calls[].ms] | add))' "$out/samples.ndjson" >/dev/null; then
		bad "good $tool" "call times: $(jq -c .calls "$env")"
	elif sort -u "$calls" | grep -qvxE 'memory.status|tools/call:console_metrics|search.health|search.indexes.list'; then
		bad "good $tool" "sent a method off the allowlist: $(sort -u "$calls" | tr '\n' ' ')"
	else
		pass "good $tool: $got, methods $(sort -u "$calls" | tr '\n' ' ')"
	fi
	cp "$env" "$work/env-$tool.json"
done
labels="$(jq -r '[.results[] | select(.rank_label) | .rank_label] | unique | join(",")' "$work/env-memory.json") $(jq -r '[.results[] | select(.rank_label) | .rank_label] | unique | join(",")' "$work/env-search.json")"
big="$(jq -r '.results[] | select(.rank_label == "p01" and .metric == "disk_bytes") | .p50' "$work/env-memory.json")"
if [ "$labels" = "p01,p02 i01,i02" ] && [ "$big" = 4000 ]; then
	pass "rank labels: $labels; p01 is the largest palace (disk_bytes $big)"
else
	bad "rank labels" "got '$labels', p01 disk_bytes '$big'"
fi
# 3. One reader: memory and search envelopes carry the same top-level keys.
km="$(jq -c 'keys' "$work/env-memory.json")"
ks="$(jq -c 'keys' "$work/env-search.json")"
if [ "$km" = "$ks" ] && jq -e '.schema == 1 and (.results[0] | has("p95") and has("metric"))' "$work/env-search.json" >/dev/null; then
	pass "same top-level envelope keys for memory and search: $km"
else
	bad "envelope keys" "memory $km vs search $ks"
fi

# 3b. #14231: with no --load-stop a busy host is sampled, and the load recorded.
run_case load-any memory "60.50,71.25,66.00"
if [ "$rc" = 0 ] && jq -e '.outcome == "ok" and .sampling.good == 3 and .sampling.under_load == 3
	and .load.max_l1 == 71.25 and .load.stop_above_l1 == null' "$env" >/dev/null &&
	[ "$(jq -s -c 'map(.load1)' "$out/samples.ndjson")" = "[60.50,71.25,66.00]" ]; then
	pass "L1 60-71, no stop: $(summary), max_l1 $(jq .load.max_l1 "$env") recorded"
else
	bad "L1 60-71, no stop" "got '$rc $(summary)' $(jq -s -c 'map(.load1)' "$out/samples.ndjson")"
fi

# 4. L1 exactly 8 is not above --load-stop 8: the run completes.
run_case load-8 memory "8.00" --load-stop 8
if [ "$rc" = 0 ] && [ "$(summary)" = "ok good=3 results=$(jq '.results | length' "$work/env-memory.json")" ]; then
	pass "L1 8.00: runs, $(summary)"
else
	bad "L1 8.00" "got '$rc $(summary)'"
fi
# 5. L1 above 8 before any sample: skipped, no daemon call, no results.
run_case load-skip search "8.01" --load-stop 8
if [ "$rc" = 30 ] && jq -e '.outcome == "skipped" and .results == [] and .sampling.good == 0
	and (.reason | test("1-minute load 8.01 > 8"))' "$env" >/dev/null && [ ! -s "$calls" ]; then
	pass "L1 8.01 first: exit 30, skipped ($(jq -r .reason "$env")), no call made"
else
	bad "L1 8.01 first" "got '$rc $(summary)', calls $(wc -l <"$calls" | tr -d ' ')"
fi
# 6. L1 above 8 after one good sample: stopped, the reason recorded, exit 31.
run_case load-stop memory "1.00,9.10" --load-stop 8
if [ "$rc" = 31 ] && jq -e '.outcome == "stopped" and .sampling.good == 1
	and (.reason | test("1-minute load 9.10 > 8; stopped after 1 good"))' "$env" >/dev/null; then
	pass "L1 9.10 mid-run: exit 31, stopped ($(jq -r .reason "$env"))"
else
	bad "L1 9.10 mid-run" "got '$rc $(summary)'"
fi

# 7-14. Each failure branch: exit 20, outcome failed, empty results, no leak.
# case<TAB>tool<TAB>loads<TAB>STUB_BREAK<TAB>reason substring
TAB="$(printf '\t')"
FAILS="load-unreadable${TAB}memory${TAB}fail${TAB}-${TAB}load average unreadable
no-reply${TAB}memory${TAB}1.00${TAB}noreply${TAB}memory.status: no reply from the daemon
not-json${TAB}search${TAB}1.00${TAB}notjson${TAB}search.health: reply is not JSON
rpc-error${TAB}memory${TAB}1.00${TAB}rpcerror${TAB}memory.status: daemon returned JSON-RPC error code -32603
missing-figure${TAB}memory${TAB}1.00${TAB}missing${TAB}required figure missing, not a number or zero: total_vectors
zero-ram${TAB}memory${TAB}1.00${TAB}zeroram${TAB}required figure missing, not a number or zero: ram_bytes=0
no-rss${TAB}search${TAB}1.00${TAB}norss${TAB}search: ps gave no RSS for the daemon
zero-rss${TAB}search${TAB}1.00${TAB}zerorss${TAB}required figure missing, not a number or zero: daemon_rss_kb=0
str-status${TAB}memory${TAB}1.00${TAB}strstatus${TAB}memory.status: result is not an object
str-metrics${TAB}memory${TAB}1.00${TAB}strmetrics${TAB}console_metrics: metrics is not an object
str-list${TAB}search${TAB}1.00${TAB}strlist${TAB}search.indexes.list: result is not an object"
while IFS="$TAB" read -r name tool loads brk want; do
	STUB_BREAK="${brk#-}" run_case "$name" "$tool" "$loads"
	if [ "$rc" != 20 ] || ! jq -e '.outcome == "failed" and .results == [] and .sampling.good == 0' "$env" >/dev/null; then
		bad "$name" "got '$rc $(summary)'"
	elif ! jq -r .reason "$env" | grep -qF "$want"; then
		bad "$name" "reason '$(jq -r .reason "$env")' lacks '$want'"
	elif leak="$(leaks "$out")"; then
		bad "$name" "private name or path in $leak"
	else
		pass "$name: exit 20, failed ($(jq -r .reason "$env"))"
	fi
done <<EOF
$FAILS
EOF

# 15. A failure after good samples still fails the run and drops the summary.
run_case late-fail memory "1.00,1.00,fail"
if [ "$rc" = 20 ] && jq -e '.outcome == "failed" and .results == [] and .sampling.good == 2' "$env" >/dev/null; then
	pass "failure after 2 good samples: exit 20, failed, no summary"
else
	bad "late failure" "got '$rc $(summary)'"
fi

# 18-24. #14646: every call's time is kept, and a late reply still fails.
# late_case NAME WANT_REGEX JQ_FILTER: exit 20, the reason, and the envelope.
late_case() {
	if [ "$rc" != 20 ] || ! jq -e '.outcome == "failed" and .results == []' "$env" >/dev/null; then
		bad "$1" "got '$rc $(summary)', reason '$(jq -r .reason "$env")'"
	elif ! jq -r .reason "$env" | grep -qE "$2"; then
		bad "$1" "reason '$(jq -r .reason "$env")' does not match '$2'"
	elif ! jq -e --slurpfile rows "$out/samples.ndjson" "$3" "$env" >/dev/null; then
		bad "$1" "timings: $(jq -c .calls "$env") rows: $(tail -n 1 "$out/samples.ndjson")"
	elif leak="$(leaks "$out")"; then
		bad "$1" "private name or path in $leak"
	else
		pass "$1: exit 20 ($(jq -r .reason "$env")), calls $(jq -c '.calls.methods | map([.method, .calls, .no_reply, .n, .max_ms])' "$env")"
	fi
}
# shellcheck disable=SC2016 # jq variables, not shell ones, down to case 23
{
# 18. Real socket, default limits: a fast sample, then call 4 answers after
# 5.5 s. A high load does not excuse it (#14231).
STUB_CALLS=/dev/null STUB_RPC="$work/rpc" perl "$work/fake_daemon.pl" "$sockdir/d.sock" 4 5.5 &
daemon_pid=$!
for _ in $(seq 1 100); do [ -S "$sockdir/d.sock" ] && break; sleep 0.1; done
RPC_HOOK="" run_case slow-socket memory "60.00" --socket "$sockdir/d.sock"
kill "$daemon_pid" 2>/dev/null || true
wait "$daemon_pid" 2>/dev/null || true
daemon_pid=""
late_case slow-socket '^sample 2: console_metrics: answered after [0-9.]+ s, limit 5 s$' '
	.sampling == (.sampling + {samples: 2, good: 1}) and .load.max_l1 == 60 and .calls.limit_ms == 5000
	and (.calls.methods | map({(.method): .}) | add
		| .console_metrics.calls == 2 and .console_metrics.failed == 1 and .console_metrics.n == 2
		and .console_metrics.max_ms > 5000 and .console_metrics.p50_ms < 5000 and .["memory.status"].n == 2)
	and ($rows | length == 2 and .[0].status == "good" and .[1].calls[1].outcome == "slow"
		and .[1].outside_rpc_ms >= 0 and .[1].outside_rpc_ms < 5000)'
# 19-22. The same through the stub client, with short limits.
export PERF_SAMPLER_SLOW_MS=3000 PERF_SAMPLER_WAIT_MS=4000
STUB_BREAK="hang" run_case hang memory "1.00"
late_case hang '^sample 1: console_metrics: no reply within 4 s$' '.calls.wait_ms == 4000
	and (.calls.methods[] | select(.method == "console_metrics") | .calls == 1 and .no_reply == 1 and .n == 0 and .max_ms == null)
	and ($rows[0].calls[1] | .outcome == "no_reply" and .ms >= 4000)'
export PERF_SAMPLER_WAIT_MS=20000
STUB_BREAK="late cmerror" run_case late-error memory "1.00"
late_case late-error '^sample 1: console_metrics: daemon returned JSON-RPC error code -32000; answered after [0-9.]+ s, limit 3 s$' \
	'$rows[0].calls[1] | .outcome == "error" and .ms > 3000'
STUB_BREAK="partial" run_case partial memory "1.00"
late_case partial "^sample 1: console_metrics: reply was partial, cut off by the daemon's own time limit\$" \
	'$rows[0].calls[1] | .outcome == "partial" and .ms > 0'
STUB_BREAK="late partial" run_case late-partial memory "1.00"
late_case late-partial "reply was partial, .* time limit; answered after [0-9.]+ s, limit 3 s\$" \
	'$rows[0].calls[1] | .outcome == "partial" and .ms > 3000'
unset PERF_SAMPLER_SLOW_MS PERF_SAMPLER_WAIT_MS
}
# 23. The limits can only be shortened, so an override cannot hide a slow call.
for o in SLOW_MS=5001 WAIT_MS=60001 WAIT_MS=5000 SLOW_MS=0 SLOW_MS=x; do
	rc=0
	env "PERF_SAMPLER_$o" "$SAMPLER" --tool memory --socket "$work/none.sock" --out-dir "$work/override" >/dev/null 2>&1 || rc=$?
	if [ "$rc" = 2 ]; then pass "PERF_SAMPLER_$o refused: exit 2"; else bad "override $o" "exit $rc"; fi
done

# 17. #10210: a reused --out-dir holding an earlier ok envelope (and a stray
# .tmp), then a hard kill mid-run: no ok envelope may be left to read as today's.
mkdir -p "$work/stale-kill/out"
echo '{"schema":1,"outcome":"ok","reason":null,"results":[]}' >"$work/stale-kill/out/envelope.json"
cp "$work/stale-kill/out/envelope.json" "$work/stale-kill/out/envelope.json.tmp"
STUB_BREAK="kill" run_case stale-kill memory "1.00"
if [ -e "$env" ] || [ -e "$env.tmp" ]; then
	bad "stale envelope after kill" "exit $rc; left: $(cd "$out" && echo *) ($(summary))"
else
	pass "stale envelope after kill: exit $rc, no envelope.json or envelope.json.tmp left"
fi

# 16. The interval floor is 10 s (#10210).
rc=0
"$SAMPLER" --tool memory --interval-s 9 --out-dir "$work/floor" >/dev/null 2>&1 || rc=$?
if [ "$rc" = 2 ]; then pass "--interval-s 9 refused: exit 2"; else bad "interval floor" "exit $rc"; fi

if [ "$fail" -ne 0 ]; then
	echo "perf_sampler_selftest: FAILED"
	exit 1
fi
echo "perf_sampler_selftest: all cases passed"
