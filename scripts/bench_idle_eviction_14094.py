#!/usr/bin/env python3
"""Baseline-vs-candidate memory and latency bench for #14094 (Linux).

Why: #14094 C4 needs matched rows for a baseline and a candidate
trusty-search binary: index-cap bytes, daemon RSS and embed-sidecar RSS as
separate figures, steady and peak memory, bytes reclaimed after idle, first
query latency after eviction, warm latency, and a correctness check.

What: for each arm, in sequence, on one fresh sandbox directory per arm:
  1. starts a daemon with scripts/sandbox_search_daemon.sh (env -i, its own
     HOME and data dir; never the live daemon, socket or data dir);
  2. clones the corpus (this public repo at a pinned sha) and indexes it;
  3. warm phase: runs the query set REPS times, records latency and the
     reference top-k; a failed or empty search here stops the run, so no
     result is ever built on one;
  4. CYCLES eviction cycles: no queries until the arm's eviction log line
     appears, waits SETTLE seconds (~100 s), reads RSS, then probes the first
     query after eviction until its results are complete (see below) and
     runs the rest of the set (top-k compared);
  5. stops the daemon by pid through the launcher's --stop.
A sampler thread reads /proc every 2 s for the daemon and its
trusty-embedderd children. Output is one JSON object on stdout and in --out.

First-query probe: during a rehydrate the daemon answers rc=0 with an empty
lexical lane (`meta.bm25_lane_degraded`). The probe re-queries every
--probe-interval seconds, up to --probe-timeout, and reports two times from
the probe's start: time to first result (the first response with any
results) and time to complete results (the first response with no degraded
lane and the pre-eviction top-k). Each degraded response is kept verbatim;
`degraded_as_complete` counts responses that carried results with a degraded
lane: rc=0 answers a client taking the first answer would have accepted.

Both arms get the same knobs: the idle window (TRUSTY_QUERY_IDLE_EVICT_SECS
for the candidate's query-idle park, TRUSTY_CHUNKS_IDLE_EVICT_SECS with cost
scaling off for the baseline's in-place chunk eviction), always-warm sidecar.

Test: scripts/tests/test_bench_idle_eviction_14094.py (fakes only; `--dry-run`
prints the plan).
Usage: python3 -I scripts/bench_idle_eviction_14094.py \
         --baseline-bin B/trusty-search --candidate-bin C/trusty-search \
         --work-dir ~/analytics/ts-14094-bench \
         --out ~/analytics/ts-14094-bench/result.json
"""

import argparse
import json
import math
import os
import shutil
import statistics
import subprocess
import sys
import threading
import time

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LAUNCHER = os.path.join(REPO, "scripts", "sandbox_search_daemon.sh")
CORPUS_URL = "https://github.com/bobmatnyc/trusty-tools.git"
CORPUS_SHA = "89a09eea7a"
INDEX_ID = "bench-corpus"
QUERIES = [
    "residency sweep cold park",
    "fn record_query_stamp",
    "how does the embedder supervisor restart a crashed sidecar",
    "BM25 corpus cap truncation",
    "reciprocal rank fusion",
    "watcher idle suspend",
    "schema migration runner",
    "memory pressure reclaim sweep",
    "IndexRegistry remove_and_get",
    "exact match floor for identifiers",
]
# The log line each arm writes when the idle index leaves memory.
EVICT_MARKER = {
    "baseline": "idle-eviction sweep complete",
    "candidate": "evict: index cold-parked",
}


def pct(values, p):
    """Nearest-rank percentile; None for an empty list."""
    if not values:
        return None
    ordered = sorted(values)
    rank = max(1, math.ceil(p / 100.0 * len(ordered)))
    return ordered[rank - 1]


def proc_status(pid):
    """VmRSS, RssAnon and VmHWM of `pid` in bytes, or None when it is gone."""
    try:
        with open(f"/proc/{pid}/status", encoding="utf-8") as fh:
            fields = dict(line.split(":", 1) for line in fh if ":" in line)
    except OSError:
        return None

    def kib(name):
        raw = fields.get(name, "").split()
        return int(raw[0]) * 1024 if raw else None

    return {"rss": kib("VmRSS"), "rss_anon": kib("RssAnon"), "hwm": kib("VmHWM")}


def sidecar_pids(parent):
    """Children of `parent` whose command names trusty-embedderd."""
    found = []
    for name in os.listdir("/proc"):
        if not name.isdigit():
            continue
        try:
            with open(f"/proc/{name}/stat", encoding="utf-8") as fh:
                stat = fh.read()
            with open(f"/proc/{name}/cmdline", "rb") as fh:
                cmd = fh.read().decode("utf-8", "replace")
        except OSError:
            continue
        ppid = int(stat.rsplit(")", 1)[1].split()[1])
        if ppid == parent and "embedderd" in cmd:
            found.append(int(name))
    return found


class Sampler(threading.Thread):
    """Samples daemon and sidecar memory every `period` seconds."""

    def __init__(self, pid, period=2.0):
        super().__init__(daemon=True)
        self.pid, self.period, self.samples, self.stop = pid, period, [], threading.Event()

    def read(self):
        daemon = proc_status(self.pid) or {}
        sidecar = sum((proc_status(p) or {}).get("rss") or 0 for p in sidecar_pids(self.pid))
        return {"t": time.time(), "daemon": daemon, "sidecar_rss": sidecar}

    def run(self):
        while not self.stop.is_set():
            self.samples.append(self.read())
            self.stop.wait(self.period)

    def window(self, start, end, key):
        out = []
        for s in self.samples:
            if start <= s["t"] <= end:
                v = s["sidecar_rss"] if key == "sidecar_rss" else s["daemon"].get(key)
                if v is not None:
                    out.append(v)
        return out


class Arm:
    """One daemon under test, in its own sandbox directory."""

    def __init__(self, name, binary, args):
        self.name, self.bin, self.args = name, os.path.abspath(binary), args
        self.dir = os.path.join(os.path.abspath(args.work_dir), name)
        self.sock = os.path.join(self.dir, "data", "trusty-search", "trusty-search.sock")
        self.log_path = os.path.join(self.dir, "daemon.log")
        self.proc = None

    def knobs(self):
        idle = str(self.args.idle_secs)
        knobs = {
            "TRUSTY_QUERY_IDLE_EVICT_SECS": idle,
            "TRUSTY_CHUNKS_IDLE_EVICT_SECS": idle,
            "TRUSTY_REHYDRATE_COST_SCALE_UNIT_MS": "0",
            "TRUSTY_EMBEDDERD_IDLE_SHUTDOWN_SECS": "0",
            "TRUSTY_RESIDENCY": "off",
            "RUST_LOG": "info",
        }
        if self.args.budget_mb is not None:
            knobs["TRUSTY_RESIDENT_INDEX_BUDGET_MB"] = str(self.args.budget_mb)
        return knobs

    def client_env(self):
        return {
            "HOME": os.path.join(self.dir, "home"),
            "PATH": "/usr/bin:/bin",
            "TRUSTY_SANDBOX": "1",
            "TRUSTY_SEARCH_SOCKET": self.sock,
            "TRUSTY_DATA_DIR": os.path.join(self.dir, "data", "trusty-search"),
        }

    def cli(self, *argv, timeout=600):
        return subprocess.run([self.bin, *argv], env=self.client_env(), capture_output=True,
                              text=True, timeout=timeout, cwd=os.path.join(self.dir, "home"))

    def start(self):
        os.makedirs(self.dir, exist_ok=False)
        env = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", **self.knobs()}
        argv = ["bash", LAUNCHER, "--bin", self.bin, "--dir", self.dir]
        if self.args.model_cache:
            argv += ["--model-cache", self.args.model_cache]
        log = open(self.log_path, "w", encoding="utf-8")  # noqa: SIM115 - lives with the daemon
        self.proc = subprocess.Popen(argv, env=env, stdout=log, stderr=subprocess.STDOUT)
        deadline = time.time() + 120
        while not os.path.exists(self.sock):
            if time.time() > deadline or self.proc.poll() is not None:
                raise RuntimeError(f"{self.name}: daemon socket never appeared; see {self.log_path}")
            time.sleep(1)
        with open(os.path.join(self.dir, "sandbox.pid"), encoding="utf-8") as fh:
            return int(fh.read().strip())

    def stop(self):
        subprocess.run(["bash", LAUNCHER, "--stop", self.dir], env={"PATH": "/usr/bin:/bin"},
                       capture_output=True, text=True, timeout=60)
        if self.proc is not None:
            self.proc.wait(timeout=30)

    def marker_count(self):
        with open(self.log_path, encoding="utf-8", errors="replace") as fh:
            return fh.read().count(EVICT_MARKER[self.name])

    def search_body(self, query):
        """(latency_ms, top-k ids or None, server latency_ms or None, body or None, error or None).

        `error` names why the response is unusable: exit code, unparsable JSON or empty results.
        """
        started = time.monotonic()
        out = self.cli("--index", INDEX_ID, "search", query, "--json", "-k", str(self.args.top_k))
        wall_ms = (time.monotonic() - started) * 1000.0
        if out.returncode != 0:
            return wall_ms, None, None, None, f"exit code {out.returncode}: {out.stderr[-2000:]}"
        try:
            body = json.loads(out.stdout)
        except json.JSONDecodeError as exc:
            return wall_ms, None, None, None, f"unparsable JSON: {exc}"
        results = body.get("results", body) if isinstance(body, dict) else body
        ids = [r.get("id") or f"{r.get('file')}:{r.get('start_line')}" for r in results or []]
        server = body.get("latency_ms") if isinstance(body, dict) else None
        return wall_ms, ids, server, body, None if ids else "empty results"

    def search(self, query):
        """(latency_ms, top-k ids, server latency_ms or None)."""
        wall_ms, ids, server, _, _ = self.search_body(query)
        return wall_ms, ids, server

    def health(self):
        out = self.cli("health", "--json", timeout=30)
        try:
            return json.loads(out.stdout)
        except json.JSONDecodeError:
            return {}


# `meta` flags that mark a lane as not populated. Absent reads as populated.
DEGRADED_FLAGS = ("bm25_lane_degraded", "vector_unavailable", "exact_match_degraded")


def degraded_lanes(body):
    """The `meta` flags set on a search response (empty when every lane ran)."""
    meta = body.get("meta") if isinstance(body, dict) else None
    meta = meta if isinstance(meta, dict) else {}
    return [flag for flag in DEGRADED_FLAGS if meta.get(flag) is True]


def probe_first_query(arm, query, reference, args):
    """Re-query `query` until its results are complete or the probe times out.

    Returns time to first result and time to complete results (ms from the
    probe start, None when never reached), every incomplete response seen,
    and the count of responses with results and a degraded lane.
    """
    started = time.monotonic()
    first_result_ms = complete_ms = None
    degraded, degraded_as_complete, attempts, ids = [], 0, 0, None
    while True:
        attempts += 1
        _, ids, _, body, _ = arm.search_body(query)
        elapsed = (time.monotonic() - started) * 1000.0
        has_results = bool(ids)
        lanes = degraded_lanes(body) if body is not None else ["no_response"]
        if has_results and first_result_ms is None:
            first_result_ms = elapsed
        if has_results and not lanes and ids == reference:
            complete_ms = elapsed
            break
        if has_results and lanes:
            degraded_as_complete += 1
        if lanes or not has_results or ids != reference:
            degraded.append({"elapsed_ms": round(elapsed, 1), "degraded_lanes": lanes,
                             "topk_matches_reference": ids == reference, "response": body})
        if elapsed >= args.probe_timeout * 1000.0:
            break
        time.sleep(args.probe_interval)
    return {"query": query, "attempts": attempts,
            "time_to_first_result_ms": None if first_result_ms is None else round(first_result_ms, 1),
            "time_to_complete_results_ms": None if complete_ms is None else round(complete_ms, 1),
            "degraded_as_complete": degraded_as_complete,
            "degraded_responses": degraded, "final_ids": ids}


def prepare_corpus(work_dir, sha):
    corpus = os.path.join(work_dir, "corpus")
    if not os.path.isdir(corpus):
        subprocess.run(["git", "clone", "--quiet", CORPUS_URL, corpus], check=True)
    subprocess.run(["git", "-C", corpus, "checkout", "--quiet", "--detach", sha], check=True)
    return corpus


def wait_ready(arm, timeout):
    deadline = time.time() + timeout
    while time.time() < deadline:
        out = arm.cli("index-status", INDEX_ID, "--json", timeout=60)
        try:
            body = json.loads(out.stdout)
        except json.JSONDecodeError:
            body = {}
        stages = body.get("stages") or {}
        if body.get("status") == "ready" and (stages.get("semantic") or {}).get("status") == "ready":
            return body
        time.sleep(10)
    raise RuntimeError(f"{arm.name}: index never reached ready in {timeout}s")


def run_arm(name, binary, corpus, args):
    arm = Arm(name, binary, args)
    pid = arm.start()
    sampler = Sampler(pid)
    sampler.start()
    try:
        root = os.path.join(corpus, args.subdir) if args.subdir else corpus
        # #14094: approve disposable corpus in this arm's sandbox (default-deny #767)
        # `index add` is the only approval verb (crates/trusty-search/src/commands/index_action.rs);
        # the work dir must sit outside denylisted prefixes such as /tmp (use ~/analytics).
        approve = arm.cli("index", "add", root, timeout=120)
        if approve.returncode != 0:
            raise RuntimeError(f"{name}: index approval failed: {approve.stderr[-2000:]}")
        out = arm.cli("index", root, "--name", INDEX_ID, "--json", timeout=args.index_timeout)
        if out.returncode != 0:
            raise RuntimeError(f"{name}: index failed: {out.stderr[-2000:]}")
        status = wait_ready(arm, args.index_timeout)
        warm_start = time.time()
        reference, warm = {}, []
        for rep in range(args.reps):
            for q in QUERIES:
                ms, ids, _, _, error = arm.search_body(q)
                # #14094: a failed reference would "match" a failed search after eviction
                if error is not None:
                    raise RuntimeError(f"{name}: warm search {q!r} failed in rep {rep + 1}: {error}")
                warm.append(ms)
                if rep == 0:
                    reference[q] = ids
        warm_end = time.time()
        steady_health = arm.health()
        cycles, first, complete, mismatches, reclaimed = [], [], [], 0, []
        degraded_as_complete, never_complete = 0, 0
        for c in range(args.cycles):
            before = sampler.read()
            seen = arm.marker_count()
            idle_start = time.time()
            while arm.marker_count() <= seen:
                if time.time() - idle_start > args.idle_secs + 300:
                    raise RuntimeError(f"{name}: no eviction within the idle window + 300 s")
                time.sleep(2)
            evicted_at = time.time()
            time.sleep(args.settle_secs)
            settled = sampler.read()
            q = QUERIES[c % len(QUERIES)]
            probe = probe_first_query(arm, q, reference[q], args)
            if probe["time_to_first_result_ms"] is not None:
                first.append(probe["time_to_first_result_ms"])
            if probe["time_to_complete_results_ms"] is not None:
                complete.append(probe["time_to_complete_results_ms"])
            else:
                never_complete += 1
            degraded_as_complete += probe["degraded_as_complete"]
            mismatches += int(probe["final_ids"] != reference[q])
            for other in QUERIES:
                if other != q:
                    _, oids, _ = arm.search(other)
                    mismatches += int(oids != reference[other])
            freed = (before["daemon"].get("rss") or 0) - (settled["daemon"].get("rss") or 0)
            reclaimed.append(freed)
            cycles.append({"evict_after_secs": round(evicted_at - idle_start, 1),
                           "rss_before": before["daemon"].get("rss"),
                           "rss_settled": settled["daemon"].get("rss"),
                           "reclaimed_bytes": freed, "first_query_probe": probe})
        final = sampler.read()
    finally:
        sampler.stop.set()
        sampler.join(timeout=5)
        arm.stop()

    def med(key):
        vals = sampler.window(warm_start, warm_end, key)
        return statistics.median(vals) if vals else None

    def peak(key):
        vals = [s["sidecar_rss"] if key == "sidecar_rss" else s["daemon"].get(key)
                for s in sampler.samples]
        vals = [v for v in vals if v is not None]
        return max(vals) if vals else None

    budget = steady_health.get("resident_budget") or {}
    chunks = status.get("chunk_count")
    return {
        "binary": arm.bin,
        "chunk_count": chunks,
        "index_cap_bytes": {
            "health_charged_bytes": budget.get("charged_bytes"),
            "budget_bytes": budget.get("budget_bytes"),
            "status_resident_bytes_est": status.get("resident_bytes_est"),
            "formula_bytes": chunks * 10 * 1024 + 64 * 1024 * 1024 if chunks else None,
        },
        "daemon_rss_bytes": {"steady": med("rss"), "peak": peak("rss"),
                             "vm_hwm": (final["daemon"] or {}).get("hwm")},
        "daemon_footprint_anon_bytes": {"steady": med("rss_anon"), "peak": peak("rss_anon")},
        "sidecar_rss_bytes": {"steady": med("sidecar_rss"), "peak": peak("sidecar_rss"),
                              "health_embedderd_rss_mb": steady_health.get("embedderd_rss_mb")},
        "reclaimed_after_idle_bytes": {"median": statistics.median(reclaimed) if reclaimed else None,
                                       "settle_secs": args.settle_secs},
        "first_query_after_eviction_ms": {
            "time_to_first_result": {"p50": pct(first, 50), "p95": pct(first, 95), "n": len(first)},
            "time_to_complete_results": {"p50": pct(complete, 50), "p95": pct(complete, 95),
                                         "n": len(complete), "never_complete": never_complete},
            "degraded_as_complete": degraded_as_complete,
            "probe_interval_secs": args.probe_interval,
            "probe_timeout_secs": args.probe_timeout,
        },
        "warm_query_ms": {"p50": pct(warm, 50), "p95": pct(warm, 95), "n": len(warm)},
        "correctness": {"topk_mismatches": mismatches,
                        "compared": args.cycles * len(QUERIES), "ok": mismatches == 0},
        "cycles": cycles,
    }


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--baseline-bin", required=True)
    ap.add_argument("--candidate-bin", required=True)
    ap.add_argument("--work-dir", required=True,
                    help="a NEW directory, never the live data dir and not under /tmp: "
                         "`index add` refuses denylisted prefixes; use e.g. ~/analytics/ts-14094-bench")
    ap.add_argument("--out", required=True)
    ap.add_argument("--sha", default=CORPUS_SHA)
    ap.add_argument("--subdir", default="crates/trusty-search",
                    help="corpus subtree to index; '' for the whole repo")
    ap.add_argument("--idle-secs", type=int, default=120)
    ap.add_argument("--settle-secs", type=int, default=100)
    ap.add_argument("--cycles", type=int, default=5)
    ap.add_argument("--reps", type=int, default=5)
    ap.add_argument("--top-k", type=int, default=10)
    ap.add_argument("--budget-mb", type=int, default=None)
    ap.add_argument("--model-cache", default=None)
    ap.add_argument("--index-timeout", type=int, default=3600)
    ap.add_argument("--probe-interval", type=float, default=0.5,
                    help="seconds between first-query probe attempts")
    ap.add_argument("--probe-timeout", type=float, default=120.0,
                    help="seconds a first-query probe waits for complete results")
    ap.add_argument("--dry-run", action="store_true")
    args = ap.parse_args()
    if not sys.platform.startswith("linux"):
        sys.exit("bench_idle_eviction_14094: Linux only (reads /proc); run it on a Linux host")
    work = os.path.abspath(args.work_dir)
    if os.path.exists(work) and os.listdir(work):
        sys.exit(f"bench_idle_eviction_14094: refusing a non-empty --work-dir {work}")
    for b in (args.baseline_bin, args.candidate_bin):
        if not os.path.isfile(b) or not os.path.isfile(os.path.join(os.path.dirname(b), "trusty-embedderd")):
            sys.exit(f"bench_idle_eviction_14094: {b} needs a sibling trusty-embedderd")
    if args.dry_run:
        print(json.dumps({"work_dir": work, "arms": ["baseline", "candidate"], "sha": args.sha,
                          "subdir": args.subdir, "knobs": Arm("candidate", args.candidate_bin,
                                                              args).knobs()}, indent=2))
        return
    os.makedirs(work, exist_ok=True)
    corpus = prepare_corpus(work, args.sha)
    result = {"issue": 14094, "corpus": {"url": CORPUS_URL, "sha": args.sha, "subdir": args.subdir},
              "queries": QUERIES, "idle_secs": args.idle_secs}
    for name, binary in (("baseline", args.baseline_bin), ("candidate", args.candidate_bin)):
        result[name] = run_arm(name, binary, corpus, args)
    with open(args.out, "w", encoding="utf-8") as fh:
        json.dump(result, fh, indent=2)
    print(json.dumps(result, indent=2))
    shutil.rmtree(os.path.join(work, "corpus"), ignore_errors=True)


if __name__ == "__main__":
    main()
