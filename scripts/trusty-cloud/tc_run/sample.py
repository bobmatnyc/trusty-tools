"""What one resource sample of the coding container says (`Node.sample`).

Test: `tests.test_nodes`.
"""
# #14197: moved out of `nodes`, for the line cap.

from __future__ import annotations

from typing import Any


def parse_size(text: str) -> int | None:
    """`45.6MiB` -> bytes; `None` when it does not parse."""
    units = {"b": 1, "kb": 1000, "kib": 1024, "mb": 1000**2, "mib": 1024**2,
             "gb": 1000**3, "gib": 1024**3, "tb": 1000**4, "tib": 1024**4}
    text = text.strip()
    num = "".join(ch for ch in text if ch.isdigit() or ch == ".")
    unit = text[len(num):].strip().lower()
    if not num or unit not in units:
        return None
    return int(float(num) * units[unit])


def parse_sample(text: str) -> dict[str, Any] | None:
    """Parse `CPU%|used / limit`, `---`, then cgroup `cpu.stat` lines."""
    head, _, stat = text.partition("---")
    out: dict[str, Any] = {}
    line = head.strip().splitlines()[-1] if head.strip() else ""
    if "|" in line:
        cpu, _, mem = line.partition("|")
        try:
            out["cpu_pct"] = float(cpu.strip().rstrip("%"))
        except ValueError:
            pass
        used, _, limit = mem.partition("/")
        if parse_size(used) is not None:
            out["mem_bytes"] = parse_size(used)
        if parse_size(limit) is not None:
            out["mem_limit_bytes"] = parse_size(limit)
    for row in stat.splitlines():
        parts = row.split()
        if len(parts) == 2 and parts[0] in ("nr_periods", "nr_throttled", "throttled_usec", "memory_peak") \
                and parts[1].isdigit():
            out[parts[0]] = int(parts[1])
    return out or None
