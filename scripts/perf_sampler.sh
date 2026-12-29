#!/usr/bin/env bash
#
# perf_sampler.sh — read-only daily under-load sampler for trusty-memory and
# trusty-search (issue #10210, phase 4).
#
# Why: the daily Mac sampler (#10210 part 2) watches a live daemon on a busy
#   host. It must never change ranking or load the host further, must label a
#   busy-host sample instead of hiding it, and must never report a failed or
#   cut-short run as a good one (#10210 fail-closed review).
# What: every --interval-s seconds plus 0..--jitter-s seconds of jitter, for
#   --duration-s seconds, takes one sample:
#     load   1- and 15-minute load average; `under_load` is set at L1 >= 2
#            (the memory README idle line)
#     memory `memory.status` and `tools/call console_metrics` on the socket
#     search `search.health`, `search.indexes.list` (details) and the daemon
#            RSS from `ps`
#   It sends no other method: no recall, no search query, no write. A load
#   is recorded in every row and never stops the run, unless --load-stop L is
#   given: then a sample reading L1 > L ends the run before any call (#14231).
#   Only whitelisted numbers are kept. Palaces and indexes are named by rank
#   label (p01.. / i01.., largest disk bytes first, fixed at first sight); the
#   id-to-label map lives in a temp dir removed on exit. No data root, palace
#   or index name, socket, host path or daemon error text reaches the output.
#   Output, in the gitignored --out-dir: `samples.ndjson` (one row per
#   sample) and `envelope.json` (schema 1, same top-level keys for both
#   tools; `results` holds p50/p95/max per metric over the good samples).
#   A run removes any earlier envelope from --out-dir before its first sample.
#   Outcomes, fail-closed:
#     ok       every sample good, ran to --duration-s or --max-samples
#     stopped  L1 > --load-stop after at least one good sample (partial)
#     skipped  L1 > --load-stop before the first sample; no call made
#     failed   load unreadable, no daemon socket, no reply, an RPC error, a
#              reply that is not JSON or whose result is not an object
#              (#10210), or a required figure missing, not a
#              number, or zero where zero is impossible (RSS, RAM, disk).
#              The first failed sample ends the run.
#   A failed or skipped run has empty `results`; it never carries a summary.
#   Call times (#14646): one RPC waits up to 60 s (WAIT_MS) for its reply, only
#   to measure it. A reply after more than 5 s (SLOW_MS) fails the run, and no
#   reply within 60 s fails it with its own reason. A partial console_metrics
#   reply (`metrics.partial: true`) fails too. Each sample row, good or failed,
#   holds `calls` (method, ms, outcome: ok | slow | partial | error | no_reply),
#   `sample_ms` and `outside_rpc_ms` (sample_ms less its calls; the pause
#   between samples is in neither). The envelope's `calls` summarises them for
#   every outcome, failed runs included.
#   Run time: the first call over 5 s ends the run, so the wait adds at most
#   60 s once: --duration-s + 5 s + 60 s + the last sample's outside_rpc_ms.
#   It writes no status file and no committed file (status wiring is phase 5).
#
# Usage: scripts/perf_sampler.sh --tool memory|search [--socket PATH]
#          [--pid PID] [--duration-s S] [--interval-s S] [--jitter-s S]
#          [--max-samples N] [--load-stop L] [--out-dir DIR] [--label mac|evo]
#   --socket       daemon socket (default: the daemon's own resolution from
#                  TRUSTY_DATA_DIR_OVERRIDE / TRUSTY_DATA_DIR /
#                  TRUSTY_SEARCH_SOCKET, else the per-user live location)
#   --pid          search daemon pid for `ps` (default: the socket's holder)
#   --load-stop    default 0 (off)
#   --duration-s   default 1800; --interval-s default 10, minimum 10;
#   --jitter-s     default 5; --max-samples default 0 (no cap)
#   --out-dir      default .trusty-mpm/perf/<tool>/sampler/<UTC stamp>
#   Test hooks (scripts/perf_sampler_selftest.sh):
#   PERF_SAMPLER_LOAD_CMD   prints "L1 L15"; non-zero exit = unreadable
#   PERF_SAMPLER_RPC_CMD    run as `$CMD SOCKET REQUEST`, prints the reply
#   PERF_SAMPLER_RSS_CMD    run as `$CMD PID`, prints RSS in KiB
#   PERF_SAMPLER_SLEEP_CMD  run as `$CMD SECONDS` instead of sleep
#   PERF_SAMPLER_SLOW_MS / PERF_SAMPLER_WAIT_MS  shorter call limits. A value
#                  above the default (5000 / 60000) is refused, so neither can
#                  relax a run; the envelope's `calls` records both.
#
# Exit: 0 ok, 20 failed, 30 skipped, 31 stopped, 2 bad usage or missing tool.
#
# Test: scripts/perf_sampler_selftest.sh (stubbed cases; `--live` adds the
#   sandbox-daemon smoke for both tools)
#
# Portability: bash 3.2 (macOS) and bash 5 (Linux); needs jq, perl, awk, ps.

# #7812: re-exec under bash when started from zsh (the harness shell).
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OS="$(uname -s)"
UNDER_LOAD=2
SLOW_MS=5000  # a reply after this fails the run
WAIT_MS=60000 # how long one call waits, to measure a late reply (#14646)

usage() {
	printf 'perf_sampler: error: %s\n' "$1" >&2
	exit 2
}

tool="" socket="" pid="" label="" out_dir=""
duration_s=1800 interval_s=10 jitter_s=5 max_samples=0 load_stop=0
while [ "$#" -gt 0 ]; do
	[ "$#" -ge 2 ] || usage "$1 needs a value"
	case "$1" in
	--tool) tool="$2" ;;
	--socket) socket="$2" ;;
	--pid) pid="$2" ;;
	--duration-s) duration_s="$2" ;;
	--interval-s) interval_s="$2" ;;
	--jitter-s) jitter_s="$2" ;;
	--max-samples) max_samples="$2" ;;
	--load-stop) load_stop="$2" ;;
	--out-dir) out_dir="$2" ;;
	--label) label="$2" ;;
	*) usage "unknown argument: $1" ;;
	esac
	shift 2
done
case "$tool" in memory | search) ;; *) usage "--tool must be memory or search" ;; esac
for n in "$duration_s" "$interval_s" "$jitter_s" "$max_samples"; do
	case "$n" in '' | *[!0-9]*) usage "seconds and counts must be whole numbers: '$n'" ;; esac
done
# #10210: the issue sets a >= 10 s interval for the daily sampler.
[ "$interval_s" -ge 10 ] || usage "--interval-s must be at least 10"
[ "$duration_s" -ge 1 ] || usage "--duration-s must be at least 1"
case "$load_stop" in '' | *[!0-9.]*) usage "--load-stop must be a number" ;; esac
case "$pid" in *[!0-9]*) usage "--pid must be a number" ;; esac
[ -n "$label" ] || { if [ "$OS" = Darwin ]; then label=mac; else label=evo; fi; }
case "$label" in mac | evo) ;; *) usage "--label must be mac or evo" ;; esac
for t in jq perl awk ps; do command -v "$t" >/dev/null 2>&1 || usage "$t not found"; done
perl -MSocket -MTime::HiRes -e 1 >/dev/null 2>&1 || usage "perl lacks Socket or Time::HiRes"
slow_ms="${PERF_SAMPLER_SLOW_MS:-$SLOW_MS}" wait_ms="${PERF_SAMPLER_WAIT_MS:-$WAIT_MS}"
for n in "$slow_ms" "$wait_ms"; do
	case "$n" in '' | 0* | *[!0-9]* | ??????*) usage "call limits must be whole milliseconds, at most $WAIT_MS: '$n'" ;; esac
done
# #14646: an override may only tighten a run, never let a slow call pass.
[ "$slow_ms" -le "$SLOW_MS" ] && [ "$wait_ms" -le "$WAIT_MS" ] && [ "$slow_ms" -lt "$wait_ms" ] ||
	usage "call limits: PERF_SAMPLER_SLOW_MS at most $SLOW_MS, PERF_SAMPLER_WAIT_MS at most $WAIT_MS and above it"

if [ "$OS" = Darwin ]; then data_home="$HOME/Library/Application Support"; else data_home="${XDG_DATA_HOME:-$HOME/.local/share}"; fi
if [ -z "$socket" ] && [ "$tool" = memory ]; then
	socket="${TRUSTY_DATA_DIR_OVERRIDE:-$data_home}/trusty-memory/trusty-memory.sock"
elif [ -z "$socket" ]; then
	if [ -n "${TRUSTY_SEARCH_SOCKET:-}" ]; then socket="$TRUSTY_SEARCH_SOCKET"
	elif [ -n "${TRUSTY_DATA_DIR:-}" ]; then socket="$TRUSTY_DATA_DIR/trusty-search.sock"
	else socket="${TRUSTY_DATA_DIR_OVERRIDE:-$data_home}/trusty-search/trusty-search.sock"; fi
fi

stamp="$(date -u +%Y%m%dT%H%M%SZ)"
[ -n "$out_dir" ] || out_dir="$REPO_ROOT/.trusty-mpm/perf/$tool/sampler/$stamp"
mkdir -p "$out_dir" || usage "cannot create the output dir"
out_dir="$(cd "$out_dir" && pwd)"
# Output inside a work tree must be git-ignored, or a run could be committed.
if git -C "$out_dir" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
	git -C "$out_dir" check-ignore -q "$out_dir/envelope.json" ||
		usage "refusing the output dir: inside a git work tree and not ignored"
fi
samples="$out_dir/samples.ndjson"
: >"$samples"
# #10210: a reused --out-dir must not keep an earlier envelope; a run killed
# before `finish` would leave it beside this run's samples, read as today's.
rm -f "$out_dir/envelope.json" "$out_dir/envelope.json.tmp"
[ ! -e "$out_dir/envelope.json" ] && [ ! -e "$out_dir/envelope.json.tmp" ] ||
	usage "cannot remove the earlier envelope from the output dir"
scratch="$(mktemp -d "${TMPDIR:-/tmp}/perf_sampler.XXXXXX")"
trap 'rm -rf "$scratch"' EXIT
ranks="$scratch/ranks.tsv" # id <TAB> label; never copied to the output
: >"$ranks"

log() { printf 'perf_sampler: %s\n' "$*" >&2; }
[ "$slow_ms/$wait_ms" = "$SLOW_MS/$WAIT_MS" ] || log "test call limits: slow $slow_ms ms, wait $wait_ms ms"

# Monotonic milliseconds; bash 3.2 and BSD date have no sub-second clock.
now_ms() { perl -MTime::HiRes=clock_gettime,CLOCK_MONOTONIC -e 'printf "%d\n", clock_gettime(CLOCK_MONOTONIC) * 1000'; }

# One timed exchange (#14646). Args: WAIT_MS TIMING_FILE SOCKET REQUEST [HOOK...].
# Prints the reply and writes "MS answered|closed|timeout" to TIMING_FILE. The
# alarm bounds connect, send and read together, which `nc -w` (an idle limit)
# does not. The daemon answers one newline-ended frame per connection.
read -r -d '' RPC_PL <<'EOF' || true
use strict; use warnings; use Socket; use Time::HiRes qw(clock_gettime CLOCK_MONOTONIC alarm);
my ($wait, $timing, $sock, $req, @hook) = @ARGV;
my ($buf, $state, $fh, $pid) = ("", "closed");
my $t0 = clock_gettime(CLOCK_MONOTONIC);
my $done = eval {
	local $SIG{ALRM} = sub { die "timeout\n" };
	alarm($wait / 1000);
	if (@hook) {
		$pid = open($fh, "-|", @hook, $sock, $req) or die "hook\n";
	} else {
		local $SIG{PIPE} = "IGNORE";
		socket($fh, PF_UNIX, SOCK_STREAM, 0) && connect($fh, pack_sockaddr_un($sock)) or die "connect\n";
		for (my $out = "$req\n"; length $out;) {
			my $n = syswrite($fh, $out);
			defined $n or die "send\n";
			substr($out, 0, $n) = "";
		}
		shutdown($fh, 1);
	}
	while (sysread($fh, $buf, 65536, length $buf)) { last if !@hook && index($buf, "\n") >= 0; }
	alarm(0);
	1;
};
my $err = $@;
my $ms = (clock_gettime(CLOCK_MONOTONIC) - $t0) * 1000;
$ms = int($ms) + ($ms > int($ms) ? 1 : 0); # up, so a call just over a limit is over it
if ($done) { $state = "answered" if length $buf; }
elsif ($err eq "timeout\n") { $state = "timeout"; }
if ($pid) {
	kill "KILL", $pid if !$done;
	close($fh);
	$state = "closed" if $done && $?;
}
open(my $t, ">", $timing) or exit 1;
print $t "$ms $state\n";
close($t) or exit 1;
print $buf if $state eq "answered";
EOF

read_load() { # prints "L1 L15" or fails
	if [ -n "${PERF_SAMPLER_LOAD_CMD:-}" ]; then
		$PERF_SAMPLER_LOAD_CMD
	elif [ "$OS" = Darwin ]; then
		sysctl -n vm.loadavg | awk '{print $2, $4}'
	else
		awk '{print $1, $3}' /proc/loadavg
	fi | awk 'NR == 1 && $1 ~ /^[0-9]+(\.[0-9]+)?$/ && $2 ~ /^[0-9]+(\.[0-9]+)?$/ {print $1, $2; ok = 1} END {exit !ok}'
}
gt() { awk -v a="$1" -v b="$2" 'BEGIN { exit !(a + 0 > b + 0) }'; }

# #10210: the only methods this sampler may send. Anything else is a bug.
rpc() { # $1 = method, $2 = params JSON; prints the `result` or fails with a code
	case "$1" in
	memory.status | search.health | search.indexes.list) ;;
	tools/call) [ "$2" = '{"name":"console_metrics","arguments":{}}' ] || return 3 ;;
	*) return 3 ;;
	esac
	local req reply name="$1" code=0 out="" ms="" state="" outcome
	[ "$name" != tools/call ] || name=console_metrics
	rm -f "$scratch/timing"
	[ -n "${PERF_SAMPLER_RPC_CMD:-}" ] || [ -S "$socket" ] || return 4
	req="$(jq -cn --arg m "$1" --argjson p "$2" '{jsonrpc: "2.0", id: 1, method: $m, params: $p}')"
	# shellcheck disable=SC2086 # the hook is a command line, split into words
	reply="$(perl -e "$RPC_PL" -- "$wait_ms" "$scratch/timing" "$socket" "$req" ${PERF_SAMPLER_RPC_CMD:-} 2>/dev/null)" || reply=""
	[ ! -s "$scratch/timing" ] || read -r ms state <"$scratch/timing"
	if [ "$state" = timeout ]; then code=11
	elif [ -z "$reply" ] || [ -z "$ms" ]; then code=5
	else
		out="$(rpc_result "$name" "$reply")" || code=$?
		# #14646: the longer wait measures a late reply; it still fails.
		if [ "$code" -eq 0 ] && [ "$ms" -gt "$slow_ms" ]; then code=9; fi
	fi
	case "$code" in 0) outcome=ok ;; 5 | 11) outcome=no_reply ;; 9) outcome=slow ;; 10) outcome=partial ;; *) outcome=error ;; esac
	jq -cn --arg m "$name" --argjson ms "${ms:-null}" --arg o "$outcome" \
		'{method: $m, ms: $ms, outcome: $o}' >>"$scratch/calls"
	printf '%s\n' "$out"
	return "$code"
}
rpc_result() { # $1 = method name, $2 = reply; prints the `result` or fails with a code
	jq -e . >/dev/null 2>&1 <<<"$2" || return 6
	# A daemon error message can name paths; only its code is kept (on stdout).
	if jq -e 'has("error")' >/dev/null <<<"$2"; then
		jq -r 'if (.error.code | type) == "number" then .error.code else "(not a number)" end' <<<"$2"
		return 7
	fi
	jq -e 'has("result") and .result != null' >/dev/null <<<"$2" || return 8
	# #14646: a console_metrics reply cut off by the daemon's own time limit.
	if [ "$1" = console_metrics ] && jq -e '(try (.result.content[0].text | fromjson | .metrics.partial)
		catch null) == true' >/dev/null 2>&1 <<<"$2"; then return 10; fi
	jq -c .result <<<"$2"
}
secs() { # $1 = ms; one decimal, or three where one would not show it is over the limit
	awk -v ms="$1" -v lim="$slow_ms" 'BEGIN {s = sprintf("%.1f", ms / 1000)
		if (ms > lim && s * 1000 <= lim) s = sprintf("%.3f", ms / 1000); print s}'
}
rpc_reason() { # $1 = method, $2 = rpc exit code, $3 = rpc stdout (error code)
	local ms="" why late=""
	[ ! -s "$scratch/timing" ] || read -r ms _ <"$scratch/timing"
	case "$2" in
	3) why="method not on the read-only allowlist" ;;
	4) why="no daemon socket" ;;
	5) why="no reply from the daemon${ms:+; the call ended after $(secs "$ms") s}" ;;
	6) why="reply is not JSON" ;;
	7) why="daemon returned JSON-RPC error code ${3:-none}" ;;
	9) why="" ;;
	10) why="reply was partial, cut off by the daemon's own time limit" ;;
	11) why="no reply within $(awk -v ms="$wait_ms" 'BEGIN {print ms / 1000}') s" ;;
	*) why="reply has no result" ;;
	esac
	case "$2" in 6 | 7 | 8 | 9 | 10)
		[ "${ms:-0}" -le "$slow_ms" ] ||
			late="answered after $(secs "$ms") s, limit $(awk -v ms="$slow_ms" 'BEGIN {print ms / 1000}') s" ;;
	esac
	[ -z "$why" ] || [ -z "$late" ] || why="$why; "
	echo "$1: $why$late"
}

# Give every id a stable rank label, largest first at first sight.
# $1 = prefix (p|i), stdin = JSON array of {id, size}. Prints {id: label}.
rank_map() {
	local prefix="$1" next
	jq -r 'sort_by(-(.size // 0), .id) | .[].id' >"$scratch/ids"
	while IFS= read -r id; do
		awk -F'\t' -v id="$id" '$1 == id {f = 1} END {exit !f}' "$ranks" && continue
		next=$(($(awk -F'\t' -v p="$prefix" 'index($2, p) == 1' "$ranks" | wc -l) + 1))
		printf '%s\t%s%02d\n' "$id" "$prefix" "$next" >>"$ranks"
	done <"$scratch/ids"
	jq -Rn '[inputs | split("\t") | {(.[0]): .[1]}] | add // {}' <"$ranks"
}

# #10210: true only for a JSON object; empty or non-object input is false.
is_object() { jq -e 'type == "object"' >/dev/null 2>&1 <<<"$1"; }

# Required figures: present, numeric and finite; the `pos` list must be > 0.
# Prints the bad names; empty output means all present, and it is never empty
# for a non-object input or a jq failure.
check_fields() { # $1 = metrics JSON, $2 = required names, $3 = positive names
	# #10210: an empty or non-object input printed nothing, read as "all present".
	is_object "$1" || { echo "(metrics not an object)"; return 1; }
	jq -r --arg req "$2" --arg pos "$3" '
		. as $m
		| [($req | split(" ")[] | select(. != "")) as $k
		   | select(($m[$k] | type) != "number" or ($m[$k] | isinfinite) or ($m[$k] | isnan)) | $k]
		  + [($pos | split(" ")[] | select(. != "")) as $k
		   | select(($m[$k] | type) == "number" and $m[$k] <= 0) | "\($k)=0"]
		| join(" ")' <<<"$1" || { echo "(metrics check failed)"; return 1; }
}

sample_memory() { # sets metrics, per_rank, version, residency
	local status cm code
	status="$(rpc memory.status '{}')" || { code=$?; fail_reason="$(rpc_reason memory.status "$code" "$status")"; return 1; }
	cm="$(rpc tools/call '{"name":"console_metrics","arguments":{}}')" || {
		code=$?
		fail_reason="$(rpc_reason console_metrics "$code" "$cm")"
		return 1
	}
	# #10210: these jq calls run under `|| ok_sample=0`, so set -e is off; a
	# non-object reply must fail here, not leave an empty `metrics` behind.
	is_object "$status" || { fail_reason="memory.status: result is not an object"; return 1; }
	cm="$(jq -c '.content[0].text // empty | fromjson? // empty' <<<"$cm" 2>/dev/null)" || cm=""
	[ -n "$cm" ] || { fail_reason="console_metrics: reply carries no metrics report"; return 1; }
	jq -e '.metrics | type == "object"' >/dev/null 2>&1 <<<"$cm" ||
		{ fail_reason="console_metrics: metrics is not an object"; return 1; }
	metrics="$(jq -c --argjson s "$status" '.metrics
		| {ram_bytes, ram_heap_bytes, ram_file_backed_bytes, disk_bytes, palace_count,
		   cached_palace_count, total_drawers, total_vectors, total_kg_triples, total_rooms,
		   status_palace_count: $s.palace_count, status_cached_palace_count: $s.cached_palace_count,
		   status_total_drawers: $s.total_drawers, status_total_vectors: $s.total_vectors}' <<<"$cm")" ||
		{ fail_reason="memory: figures could not be read from the reply"; return 1; }
	missing="$(check_fields "$metrics" "ram_bytes disk_bytes palace_count cached_palace_count total_drawers total_vectors total_kg_triples status_palace_count status_total_drawers" "ram_bytes disk_bytes")" || true
	[ -z "$missing" ] || { fail_reason="memory: required figure missing, not a number or zero: $missing"; return 1; }
	# #10210: an unreadable palace list fails the sample too.
	if ! { jq -c '[.metrics.palaces[]? | {id: (.id // .name), size: .disk_bytes}]' <<<"$cm" >"$scratch/list" &&
		map="$(rank_map p <"$scratch/list")" &&
		per_rank="$(jq -c --argjson map "$map" '[.metrics.palaces[]? | {label: $map[(.id // .name)],
			disk_bytes, drawer_count, vector_count, kg_triple_count}] | sort_by(.label)' <<<"$cm")"; }; then
		fail_reason="console_metrics: palace list could not be read"
		return 1
	fi
	version="$(jq -r '.version // "unknown"' <<<"$status")"
	residency="$(jq -c '{cached: .cached_palace_count, total: .palace_count}' <<<"$metrics")"
}

daemon_pid() {
	[ -z "$pid" ] || { echo "$pid"; return 0; }
	local phys cand
	# #10210: the daemon binds a temp name and renames it, so lsof on the
	# socket path finds nothing; its daemon.lock beside the socket names it.
	phys="$(cd -P "$(dirname "$socket")" 2>/dev/null && pwd)/$(basename "$socket")"
	for cand in $(head -c 32 "$(dirname "$socket")/daemon.lock" 2>/dev/null | tr -cd '0-9') \
		$(lsof -t "$phys" 2>/dev/null); do
		case "$(ps -o comm= -p "$cand" 2>/dev/null)" in *trusty-search*) echo "$cand"; return 0 ;; esac
	done
	return 1
}
read_rss() { # $1 = pid; prints KiB
	if [ -n "${PERF_SAMPLER_RSS_CMD:-}" ]; then $PERF_SAMPLER_RSS_CMD "$1"; else ps -o rss= -p "$1"; fi |
		awk 'NR == 1 && $1 ~ /^[0-9]+$/ {print $1; ok = 1} END {exit !ok}'
}

sample_search() { # sets metrics, per_rank, version, residency
	local health list code dpid rss
	health="$(rpc search.health '{}')" || { code=$?; fail_reason="$(rpc_reason search.health "$code" "$health")"; return 1; }
	list="$(rpc search.indexes.list '{"details":true}')" || {
		code=$?
		fail_reason="$(rpc_reason search.indexes.list "$code" "$list")"
		return 1
	}
	# #10210: set -e is off here too (see sample_memory); fail on a non-object.
	is_object "$health" || { fail_reason="search.health: result is not an object"; return 1; }
	is_object "$list" || { fail_reason="search.indexes.list: result is not an object"; return 1; }
	dpid="$(daemon_pid)" || { fail_reason="search: daemon pid not found for ps"; return 1; }
	rss="$(read_rss "$dpid")" || { fail_reason="search: ps gave no RSS for the daemon"; return 1; }
	metrics="$(jq -c --argjson rss "$rss" --argjson list "$list" '
		{daemon_rss_kb: $rss, health_rss_mb: .rss_mb, cpu_pct, uptime_secs, indexes,
		 indexes_populated, indexes_empty, total_chunks, disk_bytes,
		 background_reindex_queue_depth, deferred_embed_queue_depth,
		 embedder_recent_timeout_count, listed_indexes: ($list.indexes | length),
		 health_ok: (if .status == "ok" then 1 else 0 end)}' <<<"$health")" ||
		{ fail_reason="search: figures could not be read from the reply"; return 1; }
	missing="$(check_fields "$metrics" "daemon_rss_kb cpu_pct uptime_secs indexes total_chunks listed_indexes" "daemon_rss_kb")" || true
	[ -z "$missing" ] || { fail_reason="search: required figure missing, not a number or zero: $missing"; return 1; }
	# #10210: an unreadable index list or residency fails the sample too.
	if ! { jq -c '[.indexes[]? | if type == "object" then {id, size: .size_bytes} else {id: ., size: 0} end]' \
		<<<"$list" >"$scratch/list" &&
		map="$(rank_map i <"$scratch/list")" &&
		per_rank="$(jq -c --argjson map "$map" '[.indexes[]? | select(type == "object")
			| {label: $map[.id], size_bytes}] | sort_by(.label)' <<<"$list")"; }; then
		fail_reason="search.indexes.list: index list could not be read"
		return 1
	fi
	version="$(jq -r '.version // "unknown"' <<<"$health")"
	local res
	res="$(jq -c '{cached: (.warmboot_summary | if type == "object" then .indexes_loaded else null end),
		total: .indexes}' <<<"$health")" || { fail_reason="search.health: residency could not be read"; return 1; }
	residency="$res"
}

if [ "$OS" = Darwin ]; then
	host_os="macOS $(sw_vers -productVersion 2>/dev/null || echo unknown)"
	host_cpu="$(sysctl -n machdep.cpu.brand_string 2>/dev/null || echo unknown)"
	host_ram="$(sysctl -n hw.memsize 2>/dev/null | awk '{printf "%d", $1 / 1073741824 + 0.5}')"
else
	# shellcheck source=/dev/null
	host_os="$(. /etc/os-release 2>/dev/null && echo "${NAME:-Linux} ${VERSION_ID:-}" || echo Linux)"
	host_cpu="$(awk -F': ' '/model name/ {print $2; exit}' /proc/cpuinfo)"
	host_ram="$(awk '/MemTotal/ {printf "%d", $2 / 1048576 + 0.5}' /proc/meminfo)"
fi
commit="$(git -C "$SCRIPT_DIR" rev-parse HEAD 2>/dev/null || echo unknown)"
utc_start="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
start_s="$(date +%s)"
version=unknown residency='{"cached":null,"total":null}'
load_first="" load_last=""

# Write the envelope and exit. $1 = outcome, $2 = reason (empty for ok).
finish() {
	local outcome="$1" reason="$2" rc=0
	case "$outcome" in failed) rc=20 ;; skipped) rc=30 ;; stopped) rc=31 ;; esac
	[ -z "$reason" ] || log "$outcome: $reason"
	jq -s --arg tool "trusty-$tool" --arg version "$version" --arg commit "$commit" \
		--arg label "$label" --arg os "$host_os" --arg cpu "$host_cpu" --argjson ram "${host_ram:-0}" \
		--arg utc_start "$utc_start" --arg utc_end "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
		--arg outcome "$outcome" --arg reason "$reason" --argjson residency "$residency" \
		--arg first "$load_first" --arg last "$load_last" --argjson interval "$interval_s" \
		--argjson jitter "$jitter_s" --argjson duration "$duration_s" --argjson stop "$load_stop" \
		--argjson ul "$UNDER_LOAD" --argjson slow_ms "$slow_ms" --argjson wait_ms "$wait_ms" '
		def ld($s): if $s == "" then null else ($s | split(" ") | {l1: (.[0] | tonumber), l15: (.[1] | tonumber)}) end;
		def pct($xs; $p): ($xs | sort) as $s | $s[((($p * ($s | length)) | ceil) - 1) | if . < 0 then 0 else . end];
		def unit($k): if ($k | test("_bytes$")) then "bytes" elif ($k | test("_kb$")) then "KiB"
			elif ($k | test("_mb$")) then "MiB" elif ($k | test("_pct$")) then "pct"
			elif ($k | test("_secs$")) then "s" else "count" end;
		def row($dim; $k; $xs; $extra): {dimension: $dim, metric: $k, unit: unit($k), n: ($xs | length),
			k: null, p50: pct($xs; 0.5), p95: pct($xs; 0.95), max: ($xs | max), value: $xs[-1],
			threshold: null, notes: "under-load sampler; nearest-rank percentiles over good samples"} + $extra;
		# #14646: `n` is the number of times behind the figures; null without any.
		def times($xs): {n: ($xs | length)} + (if $xs == [] then {p50_ms: null, p95_ms: null, max_ms: null}
			else {p50_ms: pct($xs; 0.5), p95_ms: pct($xs; 0.95), max_ms: ($xs | max)} end);
		[.[] | select(.status == "good")] as $good
		| (if $outcome == "ok" or $outcome == "stopped" then
			([$good[].metrics | to_entries[] | select(.value | type == "number")] | group_by(.key)
			 | map(row("sampler"; .[0].key; map(.value); {})))
			+ ([$good[] | .ranks[] | . as $r | to_entries[] | select(.key != "label" and (.value | type) == "number")
			    | {label: $r.label, key, value}] | group_by([.label, .key])
			   | map(row("storage"; .[0].key; map(.value); {rank_label: .[0].label})))
		   else [] end) as $results
		| {schema: 1, kind: "perf_sampler", tool: $tool, version: $version, commit: $commit,
		   label: $label, host: {id: $label, os: $os, cpu: $cpu, ram_gb: $ram},
		   date: ($utc_start[0:10]), utc_start: $utc_start, utc_end: $utc_end, corpus: "live",
		   load: {first: ld($first), last: ld($last), max_l1: ([.[].load1] | max),
		          max_l15: ([.[].load15] | max), stop_above_l1: (if $stop > 0 then $stop else null end), under_load_at_l1: $ul},
		   outcome: $outcome, reason: (if $reason == "" then null else $reason end),
		   sampling: {interval_s: $interval, jitter_s: $jitter, duration_s: $duration,
		              samples: length, good: ($good | length),
		              under_load: ([$good[] | select(.under_load)] | length)},
		   calls: {limit_ms: $slow_ms, wait_ms: $wait_ms,
		           methods: ([.[].calls[]?] | group_by(.method) | map({method: .[0].method, calls: length,
		             failed: ([.[] | select(.outcome != "ok")] | length),
		             no_reply: ([.[] | select(.outcome == "no_reply")] | length)}
		             + times([.[] | select(.outcome != "no_reply") | .ms]))),
		           outside_rpc: times([.[].outside_rpc_ms | numbers])},
		   residency: $residency, results: $results}' "$samples" >"$out_dir/envelope.json.tmp" ||
		{ log "could not build the envelope"; rm -f "$out_dir/envelope.json.tmp"; exit 20; }
	mv "$out_dir/envelope.json.tmp" "$out_dir/envelope.json"
	log "trusty-$tool $outcome (exit $rc); envelope in the output dir"
	exit "$rc"
}

seq=0 good=0
while :; do
	seq=$((seq + 1))
	t0="$(now_ms)" || finish failed "sample $seq: clock unreadable"
	: >"$scratch/calls"
	if ! load="$(read_load)"; then
		finish failed "sample $seq: load average unreadable"
	fi
	load_last="$load"
	[ -n "$load_first" ] || load_first="$load"
	l1="${load%% *}" l15="${load##* }"
	if gt "$load_stop" 0 && gt "$l1" "$load_stop"; then
		jq -cn --argjson seq "$seq" --argjson l1 "$l1" --argjson l15 "$l15" \
			'{seq: $seq, load1: $l1, load15: $l15, status: "stopped"}' >>"$samples"
		why="sample $seq: 1-minute load $l1 > $load_stop"
		if [ "$good" -eq 0 ]; then finish skipped "$why; no sample taken"; fi
		finish stopped "$why; stopped after $good good samples"
	fi
	fail_reason="" metrics="" per_rank="[]"
	ok_sample=1
	if [ "$tool" = memory ]; then sample_memory || ok_sample=0; else sample_search || ok_sample=0; fi
	# #10210: backstop; a bad shape that slipped past a sampler fails the run
	# (exit 20, envelope) instead of killing it at --argjson (exit 2).
	if [ "$ok_sample" -eq 1 ] &&
		{ ! is_object "$metrics" || ! jq -e 'type == "array"' >/dev/null 2>&1 <<<"$per_rank"; }; then
		ok_sample=0 fail_reason="reply could not be turned into figures"
	fi
	if t1="$(now_ms)"; then took=$((t1 - t0)); else
		ok_sample=0 took=null fail_reason="${fail_reason:-clock unreadable}"
	fi
	timing="$(jq -cs --argjson t "$took" '{calls: ., sample_ms: $t,
		outside_rpc_ms: (if $t == null then null else $t - ([.[].ms // 0] | add // 0) end)}' "$scratch/calls")"
	if [ "$ok_sample" -eq 0 ]; then
		jq -cn --argjson seq "$seq" --argjson l1 "$l1" --argjson l15 "$l15" --arg r "$fail_reason" \
			--argjson tm "$timing" \
			'{seq: $seq, load1: $l1, load15: $l15, status: "failed", reason: $r} + $tm' >>"$samples"
		finish failed "sample $seq: $fail_reason"
	fi
	good=$((good + 1))
	jq -cn --argjson seq "$seq" --argjson t "$(($(date +%s) - start_s))" --argjson l1 "$l1" \
		--argjson l15 "$l15" --argjson ul "$UNDER_LOAD" --argjson m "$metrics" --argjson r "$per_rank" --argjson tm "$timing" \
		'{seq: $seq, t_s: $t, load1: $l1, load15: $l15, under_load: ($l1 >= $ul), status: "good",
		  metrics: $m, ranks: $r} + $tm' >>"$samples"
	if [ "$max_samples" -gt 0 ] && [ "$seq" -ge "$max_samples" ]; then break; fi
	wait_s=$((interval_s + (jitter_s > 0 ? RANDOM % (jitter_s + 1) : 0)))
	[ $(($(date +%s) - start_s + wait_s)) -le "$duration_s" ] || break
	${PERF_SAMPLER_SLEEP_CMD:-sleep} "$wait_s"
done
[ "$good" -ge 1 ] || finish failed "no good sample"
finish ok ""
