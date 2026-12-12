#!/usr/bin/env python3
"""Selftest of the memory/search drift test; no daemon, no live palace.

Why: the drift script talks to live MCP servers; these cases pin its pure
math, its palace guard and its failure paths against fakes. What: every
`test_*` function runs, each prints PASS or FAIL, and any FAIL exits 1. Set
DRIFT_SCRIPT to run the cases against another copy of the script.
Test: `python3 -I scripts/test_drift_test_mem_search.py`.
"""
import importlib.util, io, json, os, shutil, subprocess, sys, tempfile, time, traceback
from contextlib import redirect_stderr, redirect_stdout
from datetime import datetime, timedelta, timezone

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.environ.get("DRIFT_SCRIPT", os.path.join(HERE, "drift_test_mem_search.py"))
_spec = importlib.util.spec_from_file_location("drift_under_test", SCRIPT)
M = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(M)

STALE = M.TEST_PREFIX + "20260101t000000z-abcdef"


def fake_mcp(cfg):
    """A stand-in for Mcp: in-memory palaces, guard enforced like Mcp.call."""

    class Fake:
        def __init__(self, cmd):
            self.server, self.closed = {"version": "t"}, False
            self.palaces = {k: dict(v) for k, v in cfg.get("palaces", {}).items()}
            cfg.setdefault("inst", []).append(self)

        def call(self, name, args, timeout=None):
            if name in cfg.get("raise", {}):
                raise cfg["raise"][name]
            if name in cfg.get("tools", {}):  # #12742: scripted search/index_status answers
                return cfg["tools"][name](args)
            pal = args.get("palace") or args.get("palace_id") or args.get("name")
            if name in M.GUARDED_TOOLS and pal not in getattr(self, "guard").owned:
                raise PermissionError(f"fake: {name} on unowned {pal!r}")
            if name == "palace_list":
                return {"palaces": sorted(self.palaces)}, 1.0, None
            if name == "palace_create":
                self.palaces[pal] = {}
            if name == "room_list":
                return {"rooms": []}, 1.0, None
            if name == "memory_list":
                return {"drawers": [{"drawer_id": k, "content": v} for k, v in self.palaces[pal].items()]}, 1.0, None
            if name == "memory_remember":
                if args["text"] in cfg.get("fail_texts", ()):
                    return None, 1.0, "seed boom"
                did = f"t{len(self.palaces[pal])}"
                self.palaces[pal][did] = args["text"]
                return {"drawer_id": did}, 1.0, None
            if name == "memory_recall":
                return {"results": [{"drawer_id": k} for k in self.palaces.get(pal, {})]}, 1.0, None
            if name == "palace_delete":
                self.palaces.pop(pal, None)
            return {}, 1.0, None

        def close(self):
            self.closed = True

    return Fake


def with_fake(cfg, fn):
    old, M.Mcp = M.Mcp, fake_mcp(cfg)
    err = io.StringIO()
    try:
        with redirect_stderr(err):
            return fn(), err.getvalue()
    finally:
        M.Mcp = old


def new_info():
    return {"versions": {}, "indexes": {}, "palaces": {}, "warmup_ms": {}}


def test_pure():
    assert M.pct([1, 2, 3, 4, 5, 6, 7, 8, 9, 10], 50) == 5 and M.pct([1, 2, 3, 4, 5, 6, 7, 8, 9, 10], 95) == 10
    assert M.pct([7], 95) == 7 and M.pct([], 50) is None
    sc = M.score_query(["a", "x/b.rs", "c"], ["b.rs", "zzz"], M.path_match)
    assert sc == {"r5": 0.5, "r10": 0.5, "rr": 0.5}, sc
    assert M.search_degraded({"meta": {"embedder_error": "x"}, "results": []}) == ["embedder_error"]
    assert "lexical_only" in M.search_degraded({"meta": {}, "results": [{"match_reason": "bm25"}]})
    base = {"search": {"n": 5, "recall10": 0.9, "p95_ms": 100, "degraded_share": 0.0}}
    bad = {"search": {"n": 5, "recall10": 0.8, "p95_ms": 200, "degraded_share": 0.2}}
    assert len(M.compare(bad, base, "t")) == 3 and M.compare(base, base, "t") == []
    warm = {"search": dict(base["search"], embed_cold_share=0.0)}
    sk = []
    assert len(M.compare({"search": dict(bad["search"], embed_cold_share=0.5)}, warm, "t", sk)) == 2
    assert "differs by more than" in sk[0], sk
    assert M.cold_share([{"embed_ms": 0}, {"embed_ms": 12}]) == 0.5 and M.cold_share([{}]) is None
    assert M.best_mode(["docs/a.md", "b.MD"]) == "text" and M.best_mode(["docs/a.md", "x.rs"]) == "code"
    assert M.dup_count(["A b", "a  B", "c"]) == 1
    r = {"date": "2000-01-01", "quote": "fixture text alpha"}
    assert M.ruling_intact(r, ['On 2000-01-01 Alice: "fixture text alpha".'])
    resp = {"results": [], "rulings_degraded": True, "vector_unavailable": False}
    assert M.memory_degraded(resp) == [] and M.memory_degraded(dict(resp, lexical_only=True)) == ["lexical_only"]
    assert len(M.compare({"search:as-called": bad["search"]}, base, "t")) == 3, "old `search` lane skipped"


def test_guard():
    g, live = M.PalaceGuard(), {"supervisor", "cto"}
    for op, name, ex in [("claim", "supervisor", live), ("claim", "drift-dream-test-x", live),
                         ("claim", STALE, live | {STALE}), ("check", "supervisor", None)]:
        try:
            g.claim(name, ex) if op == "claim" else g.check(name)
        except PermissionError:
            continue
        raise AssertionError(f"guard {op} {name!r} was not refused")
    fresh = g.new_name()
    g.claim(fresh, live)
    g.check(fresh)
    for obj, tool in [(type("X", (), {})(), "memory_recall"), (type("Y", (), {"allowed": M.DREAM_TOOLS})(), "palace_dream"),
                      (type("Z", (), {"allowed": M.DREAM_TOOLS, "guard": g})(), "palace_delete")]:
        try:
            M.Mcp.call(obj, tool, {"palace": "cto", "palace_id": "cto"})
        except PermissionError:
            continue
        raise AssertionError(f"{tool} on a live palace was not refused")


def test_baseline_payload():
    brow = {"ts": "t", "versions": {}, "palaces": {}, "golden_sha256": {}, "thresholds": {},
            "embed_cold_share": {}, "metrics": {}, "indexes": {"ix": {"chunks": 1, "root": "/" + "Users/x/p"}}}
    bp = M.baseline_payload(brow)
    assert bp["indexes"] == {"ix": {"chunks": 1}} and "root" in brow["indexes"]["ix"], bp


# ---- #11351 HIGH 1: no silent absent lane


def test_load_golden_missing():
    p = "/nonexistent/golden.private.json"
    with redirect_stderr(io.StringIO()):
        g, _ = M.load_golden([p])
    assert g.get("missing") == [p], f"missing golden file not recorded: {g}"


def test_compare_absent_lane():
    ref = {"memory": {"n": 4, "recall10": 1.0, "p95_ms": 10, "degraded_share": 0.0}}
    out = M.compare({"memory": {"n": 0}}, ref, "vs-baseline")
    assert len(out) == 1 and "n=0" in out[0], f"n=0 lane the baseline expects is not a finding: {out}"
    assert len(M.compare({}, ref, "vs-baseline")) == 1, "absent lane the baseline expects is not a finding"


def test_coverage_findings():
    golden = {"search": [{"id": "s"}], "memory": [{"palace": "supervisor"}], "missing": ["/x/golden.private.json"]}
    mt = {"search:as-called": {"n": 0}, "search:best-mode": {"n": 1}, "memory": {"n": 1}}
    out = M.coverage_findings(golden, mt, "cto", None)
    assert any("golden file missing" in f for f in out), out
    assert any("search:as-called" in f and "n=0" in f for f in out), out
    assert any("dream" in f and "not a golden source palace" in f for f in out), out
    full = {"search:as-called": {"n": 1}, "search:best-mode": {"n": 1}, "memory": {"n": 1}}
    assert M.coverage_findings(dict(golden, missing=[]), full, None, None) == []


# ---- #11351 HIGH 2: recall over the full set. A seed failure aborts instead (#11815,
# scripts/tests/test_drift_mem_search_isolation.py).


def test_memory_partial_targets():
    cfg = {"palaces": {"supervisor": {"a": "drawer A"}}}
    golden = {"search": [], "memory": [{"id": "q1", "palace": "supervisor", "query": "q", "expected": ["a", "b"]}]}
    rows, info = [], new_info()
    with_fake(cfg, lambda: M.run_memory(golden, rows, info, "/nonexistent"))
    assert len(rows) == 1 and rows[0]["r10"] == 0.5, f"recall computed over a shrunk set: {rows}"
    f = M.memory_findings(info)
    assert any("missing from the seeded palace" in x for x in f), f"missing targets not a finding: {f}"


# ---- #11351 HIGH 3: no silent test-palace or process leak


def test_memory_delete_on_raise():
    golden = {"search": [], "memory": [{"id": "q1", "palace": "supervisor", "query": "q", "expected": ["a"]}]}
    cfg = {"palaces": {"supervisor": {"a": "A"}}, "raise": {"room_list": RuntimeError("room_list boom")}}
    info = new_info()
    try:
        _, err = with_fake(cfg, lambda: M.run_memory(golden, [], info, "/nonexistent"))
    except RuntimeError:
        err = None
    assert cfg["inst"][0].closed, "client not closed after run_memory raised"
    assert info.get("deletes"), "delete not recorded after run_memory raised"
    cfg2 = {"palaces": {"supervisor": {"a": "A"}}, "raise": {"palace_delete": RuntimeError("delete boom")}}
    info2, err2 = new_info(), ""
    try:
        _, err2 = with_fake(cfg2, lambda: M.run_memory(golden, [], info2, "/nonexistent"))
    except RuntimeError as e:
        raise AssertionError(f"a failing delete aborted the run: {e}; closed={cfg2['inst'][0].closed}")
    assert cfg2["inst"][0].closed, "client not closed after a delete raised"
    pal = next(iter(info2["deletes"]))
    assert "delete boom" in info2["deletes"][pal]["error"] and pal in err2, (info2, err2)
    assert any("not verified" in x for x in M.memory_findings(info2))


def test_stale_sweep():
    now = datetime.now(timezone.utc)
    young = M.TEST_PREFIX + (now - timedelta(minutes=10)).strftime("%Y%m%dt%H%M%Sz") + "-abc123"
    keep = {"supervisor", young, "drift-dream-test-x", M.TEST_PREFIX + "20260101t000000z-zzzzzz", "cto"}
    cfg = {"palaces": {n: {} for n in keep | {STALE}}}
    info = new_info()
    with_fake(cfg, lambda: M.run_memory({"search": [], "memory": []}, [], info, "/nonexistent"))
    left = set(cfg["inst"][0].palaces)
    assert STALE not in left, f"stale test palace not swept: {left}"
    assert keep <= left, f"sweep touched a palace outside the guard: {keep - left}"
    assert list(info.get("stale_swept", {})) == [STALE], info.get("stale_swept")
    assert any("stale test palace" in x for x in M.memory_findings(info)), "sweep not reported"


def test_run_search_closes():
    cfg = {"raise": {"search": RuntimeError("search boom")}}
    try:
        with_fake(cfg, lambda: M.run_search({"search": [{"index": "ix"}], "memory": []}, [], new_info()))
    except RuntimeError:
        pass
    assert cfg["inst"][0].closed, "run_search left its client open after a raise"


LOADING = "MCP error -32000: unavailable: index_loading (reload in progress)"


class FakeClock:
    """A monotonic clock that `sleep` advances, so a warmup cap needs no real wait."""

    def __init__(self):
        self.t, self.sleeps = 0.0, []

    def now(self):
        return self.t

    def sleep(self, d):
        self.sleeps.append(d)
        self.t += d


def scripted_search(warm_errors, answers):
    """A `search` tool: warmup calls (query "readme") answer `warm_errors` in turn, then succeed;
    a golden query answers answers[query] = (resp, err)."""
    warm = list(warm_errors)

    def search(args):
        if args["query"] == "readme":
            return (None, 30000.0, warm.pop(0)) if warm else ({"results": []}, 2.0, None)
        resp, err = answers[args["query"]]
        return resp, 3.0, err
    return search


def hit(path):
    return {"results": [{"path": path, "match_reason": "hybrid"}], "meta": {}}


def test_warmup_waits_out_index_loading():
    clk = FakeClock()
    golden = {"search": [{"id": "q1", "index": "ix", "query": "alpha", "expected": ["a.rs"]}], "memory": []}
    cfg = {"tools": {"search": scripted_search(["query_timeout after 30000 ms", LOADING, LOADING],
                                               {"alpha": (hit("a.rs"), None)}),
                     "index_status": lambda a: ({"chunk_count": 1}, 1.0, None)}}
    info, rows = new_info(), []
    with_fake(cfg, lambda: M.run_search(golden, rows, info, 120, clk.sleep, clk.now))
    w = info["search_warmup"]["ix"]
    assert w["ready"] and w["cold_parked"] and w["attempts"] == 4, w
    assert clk.sleeps == [1.0, 2.0, 4.0], f"backoff not applied: {clk.sleeps}"
    assert info["warmup_ms"]["search:ix"] == 30000, info["warmup_ms"]
    assert all(r["r10"] == 1.0 and r["error"] is None for r in rows), rows


def test_warmup_gives_up_past_cap():
    clk = FakeClock()
    golden = {"search": [{"id": "q1", "index": "ix", "query": "alpha", "expected": ["a.rs"]}], "memory": []}
    cfg = {"tools": {"search": scripted_search([LOADING] * 1000, {"alpha": (None, LOADING)}),
                     "index_status": lambda a: (None, 1.0, LOADING)}}
    info = new_info()
    with_fake(cfg, lambda: M.run_search(golden, [], info, 20, clk.sleep, clk.now))
    w = info["search_warmup"]["ix"]
    assert not w["ready"] and w["cold_parked"] and w["error_class"] == "index_loading", w
    assert clk.t == 20 and w["wall_ms"] == 20000 and w["attempts"] == 6, (clk.t, w)


def test_query_error_kept_and_split():
    golden = {"search": [{"id": f"q{i}", "index": "ix", "query": f"find thing {i}", "expected": ["a.rs"]}
                         for i in range(3)], "memory": []}
    answers = {"find thing 0": (hit("a.rs"), None),
               "find thing 1": (None, LOADING + " for query 'find thing 1'" + "x" * 400),
               "find thing 2": (None, "boom: disk")}
    cfg = {"tools": {"search": scripted_search([], answers), "index_status": lambda a: ({}, 1.0, None)}}
    d = tempfile.mkdtemp(prefix="drift-selftest-")
    res = os.path.join(d, "runs.jsonl")
    argv = ["--lanes", "search", "--golden-public", os.path.join(d, "none.json"), "--golden-private",
            os.path.join(d, "none2.json"), "--baseline", os.path.join(d, "nobase.json"), "--results", res]
    old, M.load_golden = M.load_golden, lambda paths: (dict(golden, missing=[]), {})
    try:
        rc, _ = with_fake(cfg, lambda: M.main(argv))
    finally:
        M.load_golden = old
    row = json.loads(open(res).read().splitlines()[-1])
    shutil.rmtree(d, ignore_errors=True)
    q = {(x["lane"], x["id"]): x for x in row["queries"]}[("search:as-called", "q1")]
    assert q["error_class"] == "index_loading" and "index_loading" in q["error"], q
    assert len(q["error"]) <= 200 and "find thing 1" not in q["error"], q["error"]
    other = {(x["lane"], x["id"]): x for x in row["queries"]}[("search:as-called", "q2")]
    assert other["error_class"] == "other" and other["error"] == "boom: disk", other
    for lane in M.SEARCH_LANES:
        m = row["metrics"][lane]
        assert m["recall10"] == round(1 / 3, 4) and m["cold_park_failures"] == 1, m
        assert m["excl_cold_park"]["n"] == 2 and m["excl_cold_park"]["recall10"] == 0.5, m
    assert rc == 0, f"exit {rc}: no baseline, no previous run, so no findings expected"


def test_mcp_init_kills_child():
    made, real = [], subprocess.Popen

    def rec(*a, **k):
        p = real(*a, **k)
        made.append(p)
        return p

    subprocess.Popen = rec
    try:
        M.Mcp(["sh", "-c", "exec 1>&-; sleep 30"])
    except RuntimeError:
        pass
    finally:
        subprocess.Popen = real
    time.sleep(0.2)
    alive = made[0].poll() is None
    if alive:
        made[0].kill()
    assert not alive, "initialize failure left the server child running"


def test_close_kills():
    calls = []

    class P:
        def poll(self):
            return None

        def terminate(self):
            calls.append("terminate")

        def wait(self, timeout=None):
            calls.append("wait")
            if "kill" not in calls:
                raise subprocess.TimeoutExpired("srv", timeout)

        def kill(self):
            calls.append("kill")

    M.Mcp.close(type("C", (), {"p": P()})())
    assert calls[:3] == ["terminate", "wait", "kill"], f"close did not kill a child that ignored terminate: {calls}"


def main():
    fails = 0
    for name, fn in [(k, v) for k, v in globals().items() if k.startswith("test_") and callable(v)]:
        try:
            with redirect_stdout(io.StringIO()):
                fn()
            print(f"PASS {name}")
        except Exception as e:
            fails += 1
            print(f"FAIL {name}: {type(e).__name__}: {e}")
            if os.environ.get("DRIFT_TRACE"):
                traceback.print_exc()
    print("selftest ok" if not fails else f"selftest FAILED: {fails} case(s)")
    return 1 if fails else 0


if __name__ == "__main__":
    sys.exit(main())
