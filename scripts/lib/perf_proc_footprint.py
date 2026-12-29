"""perf_proc_footprint.py - physical footprint of the processes perf_proc_mem_sample.py samples.

Why: RSS counts shared pages in every process and falls while real use grows,
and the shims of one tool are one total row, so the growth of one process could
not be seen (#12742).
What: read-only. proc_pid_rusage (V4) gives the footprint and its lifetime peak,
proc_pidinfo (PROC_PIDTBSDINFO) the start time and parent; neither pauses the
process. A value that cannot be read is null, never 0, with its reason counted
in the row's `footprint_missing`:
  gone        the process ended before the read
  denied      no permission (another user's process)
  reused      the pid now belongs to another process than the one `ps` listed
  no_counter  this platform has no such counter
  error       any other failure
Test: `perf_proc_mem_sample.py --selftest` runs selftest() below;
`perf_timer_selftest.sh` runs the real counters.
"""
from __future__ import annotations

import errno
import json
import struct
import sys
import tempfile
from pathlib import Path
from typing import Callable, Dict, List, NamedTuple, Optional, Tuple

RUSAGE_INFO_V4, PROC_PIDTBSDINFO = 4, 3
RUSAGE_SIZE, BSDINFO_SIZE = 296, 136  # <sys/resource.h>, <sys/proc_info.h>
FOOTPRINT_AT, PEAK_AT, PPID_AT, START_AT = 72, 240, 16, 120  # byte offsets
REASONS = {errno.ESRCH: "gone", errno.EPERM: "denied"}
START_SLACK_S = 2  # `ps` prints whole seconds


class Counters(NamedTuple):
    start: float  # epoch seconds
    ppid: int
    footprint: int  # bytes
    peak: int  # bytes


class Listed(NamedTuple):
    """One trusty process as `ps` listed it."""
    role: str
    pid: int
    rss_kb: int
    etime_s: int


Reader = Callable[[int], Counters]  # raises OSError when the pid cannot be read


def system_reader() -> Optional[Reader]:
    """The macOS counters, or None on a platform without them."""
    try:
        import ctypes
        lib = ctypes.CDLL("/usr/lib/libproc.dylib", use_errno=True)
        rusage, pidinfo = lib.proc_pid_rusage, lib.proc_pidinfo
    except (ImportError, OSError, AttributeError):
        return None
    rusage.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_void_p]
    pidinfo.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_uint64, ctypes.c_void_p, ctypes.c_int]

    def read(pid: int) -> Counters:
        usage = ctypes.create_string_buffer(RUSAGE_SIZE)
        info = ctypes.create_string_buffer(BSDINFO_SIZE)
        # The start time is read last, so a pid reused between the calls shows.
        if rusage(pid, RUSAGE_INFO_V4, usage) != 0 \
                or pidinfo(pid, PROC_PIDTBSDINFO, 0, info, BSDINFO_SIZE) != BSDINFO_SIZE:
            raise OSError(ctypes.get_errno(), "process counters")
        sec, usec = struct.unpack_from("=QQ", info, START_AT)
        return Counters(sec + usec / 1e6, struct.unpack_from("=I", info, PPID_AT)[0],
                        struct.unpack_from("=Q", usage, FOOTPRINT_AT)[0],
                        struct.unpack_from("=Q", usage, PEAK_AT)[0])

    return read


def measure(p: Listed, read: Optional[Reader], ps_from: float, ps_to: float) -> Tuple[Optional[Counters], str]:
    """Counters of the process `ps` listed between ps_from and ps_to, or None and the reason."""
    if read is None:
        return None, "no_counter"
    try:
        got = read(p.pid)
    except OSError as exc:
        return None, REASONS.get(exc.errno or 0, "error")
    listed_at = got.start + p.etime_s
    if got.start > ps_to or not ps_from - START_SLACK_S <= listed_at <= ps_to + START_SLACK_S:
        return None, "reused"
    if got.footprint <= 0:  # an ended process that is not reaped yet
        return None, "gone"
    return got, ""


def add_footprints(ts: str, rows: List[dict], procs: List[Listed], read: Optional[Reader],
                   ps_from: float, ps_to: float) -> List[dict]:
    """Add the footprint fields to the role rows in place; return one row per shim process."""
    singles = {r["pid"]: r for r in rows if r.get("pid") is not None}
    totals = {r["role"]: r for r in rows if "count" in r}
    shim_rows: List[dict] = []
    for p in procs:
        got, why = measure(p, read, ps_from, ps_to)
        size = got.footprint // 1024 if got else None
        peak = got.peak // 1024 if got else None
        if p.role in totals:
            row = totals[p.role]
            row.setdefault("footprint_kb", None)
            if size is not None:
                row["footprint_kb"] = (row["footprint_kb"] or 0) + size
            shim_rows.append({"ts": ts, "role": p.role, "pid": p.pid,
                              "start_s": int(got.start) if got else None,
                              "ppid": got.ppid if got else None,
                              "footprint_kb": size, "footprint_peak_kb": peak, "rss_kb": p.rss_kb})
        else:
            row = singles[p.pid]
            row.update(footprint_kb=size, footprint_peak_kb=peak)
        if why:
            missing: Dict[str, int] = row.setdefault("footprint_missing", {})
            missing[why] = missing.get(why, 0) + 1
    return shim_rows


def append_shim_rows(out_dir: Path, ts: str, shim_rows: List[dict]) -> None:
    """Append to the UTC day's file. A failed write is reported and does not fail the tick."""
    if not shim_rows:
        return
    try:
        with open(out_dir / ("shims-%s.ndjson" % ts[:10]), "a") as fh:
            fh.write("".join(json.dumps(r) + "\n" for r in shim_rows))
    except OSError as exc:
        print("proc_mem_sample: shim rows not written: %s" % type(exc).__name__, file=sys.stderr)


def selftest() -> None:
    """Every case through an injected reader; no live process is read."""
    mib, ps_from, ps_to = 1 << 20, 1000.0, 1000.5
    table: Dict[int, object] = {
        1: Counters(900.4, 50, 30 * mib, 40 * mib),   # normal: 100 s old
        2: OSError(errno.ESRCH, "x"),                 # ended during the read
        3: OSError(errno.EPERM, "x"),                 # unreadable
        4: Counters(1000.7, 60, 9 * mib, 9 * mib),    # reused after ps, short etime
        5: Counters(990.0, 60, 9 * mib, 9 * mib),     # reused, etime does not fit
        6: Counters(900.0, 1, 0, 0),                  # ended, not reaped
        7: OSError(errno.EIO, "x"),
        8: Counters(900.0, 51, 10 * mib, 12 * mib),
    }

    def fake(pid: int) -> Counters:
        got = table[pid]
        if isinstance(got, OSError):
            raise got
        assert isinstance(got, Counters)
        return got

    def tick(read: Optional[Reader], shims: List[int], etimes: Dict[int, int]) -> Tuple[List[dict], List[dict]]:
        rows = [{"role": "console", "pid": 8, "rss_kb": 5},
                {"role": "memory-shim", "pid": None, "count": len(shims), "rss_kb": 7 * len(shims)},
                {"role": "host"}]
        listed = [Listed("console", 8, 5, 100)]
        listed += [Listed("memory-shim", pid, 7, etimes.get(pid, 100)) for pid in shims]
        return rows, add_footprints("2026-12-29T01:02:03Z", rows, listed, read, ps_from, ps_to)

    # Normal: single row, shim total, shim row; the host row is not touched.
    rows, shim = tick(fake, [1], {})
    assert rows[0] == {"role": "console", "pid": 8, "rss_kb": 5,
                       "footprint_kb": 10240, "footprint_peak_kb": 12288}, rows[0]
    assert rows[1]["footprint_kb"] == 30720 and "footprint_missing" not in rows[1], rows[1]
    assert rows[2] == {"role": "host"}, rows[2]
    assert shim == [{"ts": "2026-12-29T01:02:03Z", "role": "memory-shim", "pid": 1, "start_s": 900, "ppid": 50,
                     "footprint_kb": 30720, "footprint_peak_kb": 40960, "rss_kb": 7}], shim
    # Every failure is null with its reason counted, and the readable shim still sums.
    rows, shim = tick(fake, [1, 2, 3, 4, 5, 6, 7], {4: 0})
    assert rows[1]["footprint_kb"] == 30720, rows[1]
    assert rows[1]["footprint_missing"] == {"gone": 2, "denied": 1, "reused": 2, "error": 1}, rows[1]
    assert len(shim) == 7 and all(r["footprint_kb"] is None and r["start_s"] is None for r in shim[1:]), shim
    # No readable shim, and no counter on the platform: null, not 0.
    rows, _ = tick(fake, [2], {})
    assert rows[1]["footprint_kb"] is None, rows[1]
    rows, shim = tick(None, [1], {})
    assert rows[0]["footprint_kb"] is None and rows[0]["footprint_missing"] == {"no_counter": 1}, rows[0]
    assert rows[1]["footprint_kb"] is None and shim[0]["footprint_kb"] is None and shim[0]["rss_kb"] == 7
    # Same pid, new process: the start time tells the two histories apart.
    first = tick(fake, [1], {})[1][0]
    table[1] = Counters(980.0, 50, 2 * mib, 2 * mib)
    second = tick(fake, [1], {1: 20})[1][0]
    assert (first["pid"], first["start_s"]) == (1, 900) and (second["pid"], second["start_s"]) == (1, 980)
    # Daily file: UTC day in the name, appended; an unwritable directory does not raise.
    with tempfile.TemporaryDirectory() as tmp:
        for _ in range(2):
            append_shim_rows(Path(tmp), "2026-12-29T01:02:03Z", [first])
        day = Path(tmp) / "shims-2026-12-29.ndjson"
        assert [json.loads(line) for line in day.read_text().splitlines()] == [first, first]
        stderr, sys.stderr = sys.stderr, open(Path(tmp) / "err", "w+")
        try:
            append_shim_rows(Path(tmp) / "absent", "2026-12-29T01:02:03Z", [first])
            sys.stderr.seek(0)
            assert "shim rows not written: FileNotFoundError" in sys.stderr.read()
        finally:
            sys.stderr.close()
            sys.stderr = stderr
