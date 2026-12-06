"""tutorial_steps.py — the pure parts of scripts/tutorial_sandbox.py.

Why: keeps the runner under the 500-SLOC cap; these functions touch no
  process, sandbox or environment, so the selftest can drive them directly.
What: the tutorial fence parser (parse_blocks), secret redaction
  (secret_values, redact), bounded output and env-dump readers, and the host
  snapshot and diff used by the macOS host check.
Test: scripts/tutorial_sandbox_selftest.sh
"""

from __future__ import annotations

import glob
import os
import re
from dataclasses import dataclass
from pathlib import Path

SECRET_NAME = re.compile(r"TOKEN|SECRET|KEY|PASSWORD", re.IGNORECASE)
MIN_SECRET_LEN = 4
FENCE_OPEN = re.compile(r"^ {0,3}(`{3,}|~{3,})\s*([^\s`]*)")
PLATFORM_MARKERS = {"On macOS:": "mac", "On Linux:": "linux"}


@dataclass
class Block:
    """One ```bash fence: its 1-based line, governing heading and platform."""

    index: int
    line: int
    heading: str
    platform: str | None
    code: str


def parse_blocks(text: str) -> list[Block]:
    """Return every ```bash fence in document order, with heading and platform.

    Front matter, other fence languages and fences nested in a longer fence are
    skipped. The platform is set when the last non-blank line before the fence
    is exactly a PLATFORM_MARKERS key.
    """
    lines = text.splitlines()
    i, blocks, heading, prev = 0, [], "", ""
    if lines and lines[0].strip() == "---":
        i = next((k + 1 for k in range(1, len(lines)) if lines[k].strip() == "---"), 0)
    while i < len(lines):
        line = lines[i]
        m = FENCE_OPEN.match(line)
        if not m:
            if line.startswith("## "):
                heading = line[3:].strip()
            if line.strip():
                prev = line.strip()
            i += 1
            continue
        fence, lang, start = m.group(1), m.group(2).lower(), i + 1
        close = re.compile(r"^ {0,3}" + re.escape(fence[0]) + "{" + str(len(fence)) + r",}\s*$")
        i += 1
        body = []
        while i < len(lines) and not close.match(lines[i]):
            body.append(lines[i])
            i += 1
        i += 1
        if lang == "bash":
            blocks.append(Block(len(blocks) + 1, start, heading,
                                PLATFORM_MARKERS.get(prev), "\n".join(body) + "\n"))
        prev = ""
    return blocks


def secret_values(env: dict[str, str]) -> dict[str, str]:
    """Map value -> name for every secret-named variable worth redacting."""
    return {v: k for k, v in env.items() if SECRET_NAME.search(k) and len(v) >= MIN_SECRET_LEN}


def redact(text: str, values: dict[str, str]) -> str:
    """Replace every secret value (longest first) with [REDACTED:<name>]."""
    for value in sorted(values, key=len, reverse=True):
        text = text.replace(value, f"[REDACTED:{values[value]}]")
    return text


def read_bounded(path: Path, limit: int) -> tuple[str, int]:
    """Return (text, bytes dropped): the whole file, or its head and tail."""
    try:
        data = path.read_bytes()
    except FileNotFoundError:
        return "", 0
    if len(data) <= limit:
        return data.decode("utf-8", "replace"), 0
    half = limit // 2
    dropped = len(data) - 2 * half
    text = (data[:half].decode("utf-8", "replace")
            + f"\n[... {dropped} bytes truncated ...]\n"
            + data[-half:].decode("utf-8", "replace"))
    return text, dropped


def read_envdump(path: Path) -> dict[str, str]:
    """Parse a NUL-separated NAME=value dump written by __ts_envdump."""
    try:
        raw = path.read_bytes().decode("utf-8", "replace")
    except FileNotFoundError:
        return {}
    pairs = (item.split("=", 1) for item in raw.split("\0") if "=" in item)
    return {k: v for k, v in pairs}


def snapshot(patterns: list[str], home: Path) -> dict[str, tuple[str, int, int]]:
    """List each watched path, and everything under a watched directory.

    Returns path -> (kind, size, mtime_ns). A pattern may name a file, a
    directory or a glob; one matching nothing contributes nothing, so a path
    created during the run shows up as added.
    """
    out: dict[str, tuple[str, int, int]] = {}

    def record(p: str) -> None:
        try:
            st = os.lstat(p)
        except OSError:
            return
        kind = "d" if os.path.isdir(p) and not os.path.islink(p) else "f"
        out[p] = (kind, st.st_size, st.st_mtime_ns)

    for pat in patterns:
        expanded = str(home) + pat[1:] if pat.startswith("~/") else pat
        for top in sorted(glob.glob(expanded)):
            record(top)
            for dirpath, dirnames, filenames in os.walk(top):
                for name in dirnames + filenames:
                    record(os.path.join(dirpath, name))
    return out


def diff_snapshots(before: dict, after: dict) -> list[str]:
    """Return one `+ path`, `- path` or `~ path` line per difference, sorted."""
    changes = [f"- {p}" for p in before if p not in after]
    changes += [f"+ {p}" for p in after if p not in before]
    changes += [f"~ {p}" for p in before if p in after and before[p] != after[p]]
    return sorted(changes, key=lambda c: c[2:])
