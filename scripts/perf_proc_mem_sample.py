#!/usr/bin/env python3
"""perf_proc_mem_sample.py - R1: one read-only sample of trusty process RSS and host memory.

READ-ONLY PROMISE: this script never stops, restarts, kills or signals a
process, installs anything, changes a daemon config, or runs cargo. It only
reads: `launchctl list`, `ps -axo pid,rss,etime,command`, `sysctl
vm.swapusage`, `sysctl kern.memorystatus_vm_pressure_level` (read, optional),
`memory_pressure -Q`, `vm_stat`, the process counters of
lib/perf_proc_footprint.py, and its own history files.

Writes (skipped with --dry-run, which prints to stdout and writes nothing):
  <repo>/.trusty-mpm/perf/proc-mem/<YYYY-MM>.ndjson   one sample (append)
  <repo>/.trusty-mpm/perf/proc-mem/findings.ndjson      warn/alert findings (append)
  <repo>/.trusty-mpm/perf/proc-mem/shims-<YYYY-MM-DD>.ndjson  one row per shim
      process (append); key pid + start_s, because pids are reused. No rule
      reads this file.
The timer (perf_timer.sh) prunes this directory: it keeps the newest 6 monthly
and 14 daily files and trims findings.ndjson to its last 2000 lines over 1 MiB. A missing
command (OSError) or a non-zero exit from one fails the run (exit 20) with no
row written.

Why: item 5 of the performance-monitoring inventory (memory usage trend). The
2026-12-11 hand sample showed a 4.5 GB search daemon and 180+ stdio shims; a
15-minute series lets rules A-E flag growth before the host swaps.
What: roles come from a fixed map (launchd label, else the executable name);
command lines, paths and session names are read for classification only and
never reach any output. Per-process rows, one row per shim tool (count, total
RSS, oldest etime, largest single RSS), one host row. Process and shim rows
also carry the physical footprint, which no rule reads (#12742). Rules (inventory sec. 4):
  B  absolute RSS caps per role (warn / alert)
  D  host: swap > 3 GB or free% < 30 warn; swap > 3.5 GB or pressure level
     warn/critical alert
  E  more than 200 shims of one tool: warn
  A  role RSS >= 1.5x (warn) / 2x (alert) the trailing 14-day median for 3
     consecutive samples; needs >= 7 days and >= 200 baseline samples, and
     a current RSS >= 200 MiB (#14231; for shims, the tool's total)
  C  one pid, no restart, 24 h of samples rising monotonically (1% noise
     tolerance) by > 20% (and > 10 MiB): leak candidate, warn
Findings repeat-suppression: an identical (rule, role, pid, level) finding is
written at most once per 6 hours; stdout always reports every current one.
Exit: 0 clean, 10 warn, 11 alert, 20 failed (nothing written), 2 bad usage.
Test: `perf_proc_mem_sample.py --selftest` (parsers and rules on synthetic data).
"""
from __future__ import annotations

import argparse
import calendar
import json
import os
import statistics
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Dict, List, Optional, Tuple

sys.path.append(str(Path(__file__).resolve().parent / "lib"))  # python3 -I leaves it out
import perf_proc_footprint as footprint  # noqa: E402

# --- fixed role map -------------------------------------------------------
# launchd label -> role. Names match the existing 2026-12.ndjson lines.
ROLE_BY_LABEL = {
    "com.trusty.search": "search-daemon",
    "com.trusty.memory": "memory-daemon",
    "com.trusty.mpm": "mpm-daemon",
    "com.trusty.mpm.architect-dashboard": "architect-dashboard",
    "com.trusty.mpm.supervisor": "mpm-supervisor",
    "com.trusty.console": "console",
    "com.trusty.browser": "browser-broker",
    "com.trusty.computer": "computer-broker",
    "com.trusty.events": "events",
    "com.trusty.architect.chat": "architect-chat",
    "com.trusty.architect.dashboard-apex": "dashboard-apex",
    "com.trusty.architect-sched": "architect-sched",
    "com.trusty.agents.slack": "tagent-slack",
    "com.trusty.assistants.plan": "assistants-plan",
}
ASSISTANTS_ASK_PREFIX = "com.trusty.assistants.ask."
# executable basename (+ cheap argument tests) -> shim role, per tool.
SHIM_BY_EXE = {
    "trusty-search": "search-shim",
    "trusty-memory": "memory-shim",
    "trusty-review": "review-shim",
    "trusty-mpm": "mpm-shim",
    "trusty-computer-mcp": "computer-shim",
    "trusty-browser-mcp": "browser-shim",
    "trusty-gworkspace-mcp": "gworkspace-shim",
}
SHIM_ROLES = set(SHIM_BY_EXE.values())

# Rule B caps in MiB: role -> (warn, alert); default for every other role.
CAPS_MB = {
    "search-daemon": (6144, 8192),
    "memory-daemon": (1536, 3072),
    "search-embedder": (1536, 2560),
    "mpm-daemon": (400, 800),
    "architect-dashboard": (1024, 2048),
}
CAP_DEFAULT_MB = (150, 400)
SWAP_WARN_MB, SWAP_ALERT_MB, FREE_WARN_PCT = 3072, 3584, 30
SHIM_COUNT_LIMIT = 200
A_WARN, A_ALERT, A_SAMPLES = 1.5, 2.0, 3
A_MIN_RSS_KB = 200 * 1024
A_MIN_BASE, A_MIN_SPAN_S, A_WINDOW_S = 200, 7 * 86400, 14 * 86400
C_RISE, C_MIN_SPAN_S, C_MIN_POINTS, C_MIN_RISE_KB = 1.2, 23 * 3600, 12, 10240
DEDUP_S = 6 * 3600
CMD_TIMEOUT_S = 30


class SampleError(Exception):
    """A source could not be read; the message carries no command line."""


@dataclass
class Proc:
    pid: int
    rss_kb: int
    etime_s: int
    cmd: str = field(repr=False)  # classification only; never output


Point = Tuple[int, int, Optional[int], Optional[int], str]  # epoch,rss,pid,etime,role


def run(argv: List[str]) -> str:
    try:
        out = subprocess.run(argv, capture_output=True, text=True, errors="replace",
                             timeout=CMD_TIMEOUT_S, check=True)
    except (OSError, subprocess.SubprocessError) as exc:
        raise SampleError("%s failed: %s" % (argv[0], type(exc).__name__))
    return out.stdout


def parse_etime(text: str) -> int:
    """ps etime `[[dd-]hh:]mm:ss` -> seconds."""
    days = 0
    rest = text.strip()
    if "-" in rest:
        d, rest = rest.split("-", 1)
        days = int(d)
    parts = [int(p) for p in rest.split(":")]
    if not 2 <= len(parts) <= 3:
        raise ValueError("bad etime")
    while len(parts) < 3:
        parts.insert(0, 0)
    h, m, s = parts
    return days * 86400 + h * 3600 + m * 60 + s


def parse_launchctl(text: str) -> Dict[int, str]:
    """pid -> role for running trusty launchd jobs."""
    roles: Dict[int, str] = {}
    for line in text.splitlines():
        cols = line.split()
        if len(cols) < 3 or not cols[0].isdigit() or "trusty" not in cols[2]:
            continue
        label = cols[2]
        if label.startswith(ASSISTANTS_ASK_PREFIX):
            role = "assistants-ask"
        elif label.endswith(".mobile-gateway"):
            role = "mobile-gateway"
        else:
            role = ROLE_BY_LABEL.get(label, "other-service")
        roles[int(cols[0])] = role
    return roles


def parse_ps(text: str) -> List[Proc]:
    procs: List[Proc] = []
    for line in text.splitlines()[1:]:
        cols = line.split(None, 3)
        if len(cols) < 4 or not (cols[0].isdigit() and cols[1].isdigit()):
            continue
        try:
            procs.append(Proc(int(cols[0]), int(cols[1]), parse_etime(cols[2]), cols[3]))
        except ValueError:
            continue
    return procs


def classify(p: Proc, launchd: Dict[int, str]) -> Optional[str]:
    """Role for a process, or None when it is not a trusty process."""
    if p.pid in launchd:
        return launchd[p.pid]
    toks = p.cmd.split()
    exe = os.path.basename(toks[0]) if toks else ""
    if "py-embedder" in p.cmd:
        return "search-embedder"
    if exe == "tcode" and "serve" in toks:
        return "tcode-serve"
    if exe == "trusty-console" and "serve" in toks:
        return "console"
    if exe == "trusty-events":
        return "events"
    if exe == "trusty-memory" and "serve" in toks:
        return "other-service" if "--foreground" in toks else "memory-shim"
    if exe == "trusty-search" and "serve" in toks:
        return "search-shim"
    if exe == "trusty-mpm" and "--stdio" in toks:
        return "mpm-shim"
    if exe in SHIM_BY_EXE and exe not in ("trusty-search", "trusty-memory", "trusty-mpm"):
        return SHIM_BY_EXE[exe]
    if exe.startswith("trusty-") and exe != "trusty-mpm":
        return "other-service"
    return None


def host_info() -> dict:
    swap = run(["sysctl", "vm.swapusage"])
    try:
        used = swap.split("used =")[1].split()[0]
        swap_used_mb = int(float(used.rstrip("M")))
    except (IndexError, ValueError):
        raise SampleError("sysctl vm.swapusage: unparsable")
    free_pct: Optional[int] = None
    for tok in run(["memory_pressure", "-Q"]).split():
        if tok.endswith("%") and tok[:-1].isdigit():
            free_pct = int(tok[:-1])
    if free_pct is None:
        raise SampleError("memory_pressure: unparsable")
    host: dict = {"swap_used_mb": swap_used_mb, "free_pct": free_pct}
    vm = run(["vm_stat"])
    page = 16384
    pages: Dict[str, int] = {}
    for line in vm.splitlines():
        if "page size of" in line:
            page = int(line.split("page size of")[1].split()[0])
        elif ":" in line:
            k, v = line.split(":", 1)
            v = v.strip().rstrip(".")
            if v.isdigit():
                pages[k.strip()] = int(v)
    for key, name in (("Pages free", "vm_free_mb"), ("Pages active", "vm_active_mb"),
                      ("Pages inactive", "vm_inactive_mb"), ("Pages wired down", "vm_wired_mb")):
        if key in pages:
            host[name] = pages[key] * page // 1048576
    try:  # optional: 1 normal, 2 warn, 4 critical
        host["pressure_level"] = int(run(["sysctl", "-n", "kern.memorystatus_vm_pressure_level"]).strip())
    except (SampleError, ValueError):
        host["pressure_level"] = None
    return host


def build_rows(ts: str, procs: List[Proc], launchd: Dict[int, str], host: dict) -> List[dict]:
    base = {"swap_used_mb": host["swap_used_mb"], "free_pct": host["free_pct"]}
    rows: List[dict] = []
    shims: Dict[str, List[Proc]] = {}
    for p in procs:
        role = classify(p, launchd)
        if role is None:
            continue
        if role in SHIM_ROLES:
            shims.setdefault(role, []).append(p)
        else:
            rows.append(dict(ts=ts, role=role, pid=p.pid, rss_kb=p.rss_kb,
                             etime_s=p.etime_s, **base))
    rows.sort(key=lambda r: (r["pid"]))
    for role in sorted(shims):
        ps_ = shims[role]
        rows.append(dict(ts=ts, role=role, pid=None, count=len(ps_),
                         rss_kb=sum(p.rss_kb for p in ps_),
                         max_rss_kb=max(p.rss_kb for p in ps_),
                         oldest_etime_s=max(p.etime_s for p in ps_), **base))
    rows.append(dict(ts=ts, role="host", **host))
    return rows


def listed_procs(procs: List[Proc], launchd: Dict[int, str]) -> List[footprint.Listed]:
    named = ((classify(p, launchd), p) for p in procs)
    return [footprint.Listed(role, p.pid, p.rss_kb, p.etime_s) for role, p in named if role is not None]


def finding(ts: str, level: str, rule: str, role: str, row: Optional[dict],
            threshold: str, rss_kb: Optional[int] = None) -> dict:
    row = row or {}
    return {"ts": ts, "level": level, "rule": rule, "role": role,
            "pid": row.get("pid"),
            "rss_kb": rss_kb if rss_kb is not None else row.get("rss_kb"),
            "etime_s": row.get("etime_s", row.get("oldest_etime_s")),
            "threshold": threshold}


def eval_bde(ts: str, rows: List[dict]) -> List[dict]:
    out: List[dict] = []
    for r in rows:
        role = r["role"]
        if role == "host":
            swap, free, lvl = r["swap_used_mb"], r["free_pct"], r.get("pressure_level")
            if swap > SWAP_ALERT_MB:
                out.append(finding(ts, "alert", "D", "host", None, "swap_used_mb %d > %d" % (swap, SWAP_ALERT_MB)))
            elif swap > SWAP_WARN_MB:
                out.append(finding(ts, "warn", "D", "host", None, "swap_used_mb %d > %d" % (swap, SWAP_WARN_MB)))
            if lvl is not None and lvl >= 2:
                out.append(finding(ts, "alert", "D", "host", None, "memory pressure level %d" % lvl))
            elif free < FREE_WARN_PCT:
                out.append(finding(ts, "warn", "D", "host", None, "free_pct %d < %d" % (free, FREE_WARN_PCT)))
            continue
        if role in SHIM_ROLES:
            if r["count"] > SHIM_COUNT_LIMIT:
                out.append(finding(ts, "warn", "E", role, r, "count %d > %d" % (r["count"], SHIM_COUNT_LIMIT)))
            size_mb, tag = r["max_rss_kb"] // 1024, "largest shim"
        else:
            size_mb, tag = r["rss_kb"] // 1024, "rss"
        warn, alert = CAPS_MB.get(role, CAP_DEFAULT_MB)
        if role in SHIM_ROLES:
            warn, alert = CAP_DEFAULT_MB
        if size_mb > alert:
            out.append(finding(ts, "alert", "B", role, r, "%s %d MB > %d MB" % (tag, size_mb, alert)))
        elif size_mb > warn:
            out.append(finding(ts, "warn", "B", role, r, "%s %d MB > %d MB" % (tag, size_mb, warn)))
    return out


def epoch(ts: str) -> int:
    return calendar.timegm(time.strptime(ts, "%Y-%m-%dT%H:%M:%SZ"))


def load_history(proc_dir: Path, now: int) -> List[dict]:
    months = {time.strftime("%Y-%m", time.gmtime(t)) for t in (now, now - A_WINDOW_S - 86400)}
    rows: List[dict] = []
    for m in sorted(months):
        f = proc_dir / ("%s.ndjson" % m)
        if not f.is_file():
            continue
        for line in f.read_text(errors="replace").splitlines():
            try:
                d = json.loads(line)
                d["_e"] = epoch(d["ts"])
            except (ValueError, KeyError, TypeError):
                continue
            if d["_e"] >= now - A_WINDOW_S - 86400 and d.get("role") != "host":
                rows.append(d)
    return rows


def role_series(rows: List[dict]) -> Dict[str, List[Point]]:
    """Per role, one point per timestamp: max per-pid RSS (shims: total)."""
    best: Dict[Tuple[str, int], Point] = {}
    for d in rows:
        if not isinstance(d.get("rss_kb"), int):
            continue
        key = (d["role"], d["_e"])
        pt: Point = (d["_e"], d["rss_kb"], d.get("pid"), d.get("etime_s", d.get("oldest_etime_s")), d["role"])
        if key not in best or pt[1] > best[key][1]:
            best[key] = pt
    out: Dict[str, List[Point]] = {}
    for (role, _), pt in sorted(best.items(), key=lambda kv: kv[0][1]):
        out.setdefault(role, []).append(pt)
    return out


def pid_series(rows: List[dict]) -> Dict[int, List[Point]]:
    out: Dict[int, List[Point]] = {}
    for d in sorted(rows, key=lambda r: r["_e"]):
        if isinstance(d.get("pid"), int) and isinstance(d.get("rss_kb"), int) and d["role"] not in SHIM_ROLES:
            out.setdefault(d["pid"], []).append((d["_e"], d["rss_kb"], d["pid"], d.get("etime_s"), d["role"]))
    return out


def eval_a(ts: str, now: int, series: Dict[str, List[Point]]) -> List[dict]:
    out: List[dict] = []
    for role, pts in series.items():
        if not pts or pts[-1][0] != now or len(pts) < A_SAMPLES + A_MIN_BASE or pts[-1][1] < A_MIN_RSS_KB:
            continue
        recent = pts[-A_SAMPLES:]
        if recent[-1][0] - recent[0][0] > 3 * 3600:
            continue  # not consecutive samples
        base = [p for p in pts[:-A_SAMPLES] if p[0] >= now - A_WINDOW_S]
        if len(base) < A_MIN_BASE or base[-1][0] - base[0][0] < A_MIN_SPAN_S:
            continue
        med = statistics.median(p[1] for p in base)
        if med <= 0:
            continue
        low = min(p[1] for p in recent) / med
        last = recent[-1]
        row = {"pid": last[2], "rss_kb": last[1], "etime_s": last[3]}
        if low >= A_ALERT:
            out.append(finding(ts, "alert", "A", role, row, "%.2fx 14-day median, 3 samples" % low))
        elif low >= A_WARN:
            out.append(finding(ts, "warn", "A", role, row, "%.2fx 14-day median, 3 samples" % low))
    return out


def eval_c(ts: str, now: int, series: Dict[int, List[Point]]) -> List[dict]:
    out: List[dict] = []
    for pid, pts in series.items():
        if pts[-1][0] != now:
            continue
        seg = [pts[-1]]
        for prev in reversed(pts[:-1]):
            cur = seg[-1]
            if cur[0] - prev[0] > 6 * 3600 or cur[3] is None or prev[3] is None \
                    or abs((cur[3] - prev[3]) - (cur[0] - prev[0])) > 120:
                break  # gap or restart (etime does not follow wall clock)
            seg.append(prev)
        seg.reverse()
        if len(seg) < C_MIN_POINTS or seg[-1][0] - seg[0][0] < C_MIN_SPAN_S:
            continue
        if any(b[1] < a[1] * 0.99 for a, b in zip(seg, seg[1:])):
            continue
        first, last = seg[0][1], seg[-1][1]
        if first > 0 and last / first >= C_RISE and last - first >= C_MIN_RISE_KB:
            row = {"pid": pid, "rss_kb": last, "etime_s": seg[-1][3]}
            out.append(finding(ts, "warn", "C", seg[-1][4], row,
                               "+%d%% over %dh, no restart" % ((last / first - 1) * 100,
                                                               (seg[-1][0] - seg[0][0]) // 3600)))
    return out


def recent_finding_keys(path: Path, now: int) -> set:
    keys = set()
    if not path.is_file():
        return keys
    for line in path.read_text(errors="replace").splitlines()[-400:]:
        try:
            d = json.loads(line)
            if epoch(d["ts"]) >= now - DEDUP_S:
                keys.add((d["rule"], d["role"], d.get("pid"), d["level"]))
        except (ValueError, KeyError, TypeError):
            continue
    return keys


def find_repo_root() -> Path:
    env = os.environ.get("PERF_REPO_ROOT")
    if env:
        return Path(env)
    here = Path(__file__).resolve().parent
    for d in [here] + list(here.parents):
        if (d / ".git").exists():
            return d
    raise SampleError("repo root not found; set PERF_REPO_ROOT")


def selftest() -> int:
    assert parse_etime("05:07") == 307 and parse_etime("1:02:03") == 3723
    assert parse_etime("5-14:00:01") == 5 * 86400 + 14 * 3600 + 1
    now = 1_800_000_000
    ts = "t"
    # Rule A: 8 days flat, then 3 samples at a multiple of it; under 200 MiB, no finding (#14231).
    for base_kb, level_mult, want in ((200000, 1.6, "warn"), (200000, 2.1, "alert"), (200000, 1.2, None),
                                      (10000, 4.0, None), (100000, 2.047, None), (100000, 2.048, "alert")):
        flat = [(now - 900 * i - 3 * 900, base_kb, 1, 5000 + i, "r") for i in range(800)]
        tail = [(now - 900 * k, round(base_kb * level_mult), 1, 9, "r") for k in (2, 1, 0)]
        got = eval_a(ts, now, {"r": sorted(flat + tail)})
        assert (got[0]["level"] if got else None) == want, (base_kb, level_mult, got)
    # Rule C: 96 samples over 24 h rising 100 -> 130 MB, pid stable -> warn; with a restart -> none.
    pts = [(now - 900 * (95 - i), 100000 + i * 316, 7, 10000 + 900 * i, "r") for i in range(96)]
    assert eval_c(ts, now, {7: pts})[0]["rule"] == "C"
    broken = pts[:50] + [(p[0], p[1], p[2], 100 + 900 * k, p[4]) for k, p in enumerate(pts[50:])]
    assert eval_c(ts, now, {7: broken}) == []
    # Rules B, D, E.
    rows = [dict(role="search-daemon", pid=1, rss_kb=7 * 1024 * 1024, etime_s=1),
            dict(role="memory-shim", pid=None, count=201, rss_kb=1, max_rss_kb=1, oldest_etime_s=1),
            dict(role="host", swap_used_mb=3600, free_pct=20, pressure_level=1)]
    got = {(f["rule"], f["role"], f["level"]) for f in eval_bde(ts, rows)}
    assert got == {("B", "search-daemon", "warn"), ("E", "memory-shim", "warn"),
                   ("D", "host", "alert"), ("D", "host", "warn")}, got
    # One process with a non-UTF-8 command line must not fail the tick (#12742).
    assert run([sys.executable, "-c", "import os; os.write(1, b'a\\xff')"]) == "a\ufffd"
    footprint.selftest()
    # #12742: the footprint fields change no rule result, and no rule reads the daily file.
    procs = [Proc(1, 7 << 20, 90000, "x"), Proc(2, 200 << 10, 90000, "trusty-memory serve")]
    host = {"swap_used_mb": 0, "free_pct": 90}
    plain = build_rows(ts, procs, {1: "search-daemon"}, host)
    full = build_rows(ts, procs, {1: "search-daemon"}, host)
    shims = footprint.add_footprints(ts, full, listed_procs(procs, {1: "search-daemon"}),
                                     lambda pid: footprint.Counters(now - 90000, 1, 9 << 30, 9 << 30), now, now)
    assert [r["footprint_kb"] for r in full[:2]] == [9 << 20] * 2 and [r["pid"] for r in shims] == [2]
    assert [{k: v for k, v in r.items() if not k.startswith("footprint")} for r in full] == plain
    assert [f["rule"] for f in eval_bde(ts, plain)] == ["B", "B"] and eval_bde(ts, full) == eval_bde(ts, plain)
    old, new = ([dict(r, _e=now - 900 * k, rss_kb=r["rss_kb"] * (1000 - k) // 1000, etime_s=90000 - 900 * k)
                 for k in range(1000) for r in rs[:2]] for rs in (plain, full))
    assert role_series(new) == role_series(old) and pid_series(new) == pid_series(old)
    with tempfile.TemporaryDirectory() as tmp:
        footprint.append_shim_rows(Path(tmp), time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(now)), shims)
        assert len(list(Path(tmp).iterdir())) == 1 and load_history(Path(tmp), now) == []
    print("selftest ok")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="R1 read-only process memory sample")
    ap.add_argument("--dry-run", action="store_true", help="print rows and findings; write nothing")
    ap.add_argument("--selftest", action="store_true")
    ap.add_argument("--out-dir", help="default <repo>/.trusty-mpm/perf/proc-mem")
    args = ap.parse_args()
    if args.selftest:
        return selftest()
    try:
        out_dir = Path(args.out_dir) if args.out_dir else find_repo_root() / ".trusty-mpm/perf/proc-mem"
        launchd = parse_launchctl(run(["launchctl", "list"]))
        ps_from = time.time()
        procs = parse_ps(run(["ps", "-axo", "pid,rss,etime,command"]))
        ps_to = time.time()
        host = host_info()
    except SampleError as exc:
        print("proc_mem_sample: failed: %s" % exc, file=sys.stderr)
        return 20
    now = int(time.time())
    ts = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(now))
    rows = build_rows(ts, procs, launchd, host)
    if not any(r["role"] not in ("host",) for r in rows):
        print("proc_mem_sample: failed: no trusty process found", file=sys.stderr)
        return 20
    shim_rows = footprint.add_footprints(ts, rows, listed_procs(procs, launchd),
                                         footprint.system_reader(), ps_from, ps_to)
    history = load_history(out_dir, now)
    cur = [dict(r, _e=now) for r in rows if r["role"] != "host"]
    all_rows = [h for h in history if h["_e"] != now] + cur
    findings = eval_bde(ts, rows)
    findings += eval_a(ts, now, role_series(all_rows))
    findings += eval_c(ts, now, pid_series(all_rows))
    warn = sum(f["level"] == "warn" for f in findings)
    alert = sum(f["level"] == "alert" for f in findings)
    if args.dry_run:
        for r in rows + shim_rows:
            print(json.dumps(r))
        for f in findings:
            print(json.dumps(f))
    else:
        out_dir.mkdir(parents=True, exist_ok=True)
        with open(out_dir / ("%s.ndjson" % ts[:7]), "a") as fh:
            fh.write("".join(json.dumps(r) + "\n" for r in rows))
        fpath = out_dir / "findings.ndjson"
        seen = recent_finding_keys(fpath, now)
        fresh = [f for f in findings if (f["rule"], f["role"], f["pid"], f["level"]) not in seen]
        if fresh:
            with open(fpath, "a") as fh:
                fh.write("".join(json.dumps(f) + "\n" for f in fresh))
        footprint.append_shim_rows(out_dir, ts, shim_rows)
    tags = ",".join(sorted({"%s:%s" % (f["rule"], f["role"]) for f in findings})[:5])
    print("proc_mem_sample: rows=%d warn=%d alert=%d%s%s" % (
        len(rows), warn, alert, " " + tags if tags else "", " (dry-run)" if args.dry_run else ""))
    return 11 if alert else 10 if warn else 0


if __name__ == "__main__":
    sys.exit(main())
