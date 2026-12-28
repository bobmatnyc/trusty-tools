"""The agents that agent-run knows, and how to read their figures (#14589).

Why: the agent is a parameter; the owner has not fixed the list yet.
What: one entry, `claude-bash`: Claude Code with the Bash tool only. `figures` reads tokens and cost from its last
`result` line. A figure that is missing, or 0 tokens in and out, is "unknown", never 0.
Test: `tests.test_refusals.FiguresTest`, `tests.test_flow`.
"""

from __future__ import annotations

import json
import math
from dataclasses import dataclass
from pathlib import Path
from typing import Literal

Figure = int | float | Literal["unknown"]
UNKNOWN: Literal["unknown"] = "unknown"
SYSTEM = ("You work alone on one task in a git checkout. Your only tool is Bash. Do the task, check it, report in a "
          "few lines, and stop.")
LINE_LIMIT = 4 * 1024 * 1024
TOKEN_KEYS = {"input": "input_tokens", "output": "output_tokens", "cache_read": "cache_read_input_tokens",
              "cache_write": "cache_creation_input_tokens"}


@dataclass(frozen=True)
class Agent:
    command: list[str]
    env: dict[str, str]
    url_variable: str       # gets the loopback URL of the model


@dataclass(frozen=True)
class Figures:
    tokens: dict[str, Figure]
    cost_usd: Figure
    is_error: bool          # the agent's own report says it failed, or there is no report


def claude_bash(task: str, model: str) -> Agent:
    defaults = {f"ANTHROPIC_DEFAULT_{m}_MODEL": model for m in ("SONNET", "OPUS", "HAIKU", "FABLE")}
    env = {"CLAUDE_CODE_USE_BEDROCK": "1", "CLAUDE_CODE_SKIP_BEDROCK_AUTH": "1", "AWS_REGION": "us-east-1",
           "CLAUDE_CODE_DISABLE_MODEL_ACCESS_FALLBACK": "1", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
           "CLAUDE_CODE_MAX_OUTPUT_TOKENS": "32768", "DISABLE_AUTOUPDATER": "1", **defaults}
    command = ["/opt/bin/agent", "--bare", "-p", task, "--tools", "Bash", "--model", model, "--system-prompt", SYSTEM,
               "--permission-mode", "bypassPermissions", "--output-format", "stream-json", "--verbose"]
    return Agent(command, env, "ANTHROPIC_BEDROCK_BASE_URL")


AGENTS = {"claude-bash": claude_bash}


def number(value: object) -> Figure:
    if isinstance(value, (int, float)) and not isinstance(value, bool) and 0 <= value < 1e15 and math.isfinite(value):
        return value
    return UNKNOWN


def last_report(log: Path) -> dict[str, object]:
    """The last `result` line. The agent can write anything here, so a line that is too long or not JSON is passed."""
    report: dict[str, object] = {}
    whole = True
    with open(log, "rb") as f:
        while line := f.readline(LINE_LIMIT):
            begins, whole = whole, line.endswith(b"\n") or len(line) < LINE_LIMIT
            if not begins or not whole or b'"result"' not in line:
                continue
            try:
                item = json.loads(line)
            except (ValueError, RecursionError):
                continue
            if isinstance(item, dict) and item.get("type") == "result":
                report = item
    return report


def figures(log: Path | None) -> Figures:
    report = last_report(log) if log else {}
    usage = report.get("usage")
    counts = usage if isinstance(usage, dict) else {}
    tokens = {name: number(counts.get(key)) for name, key in TOKEN_KEYS.items()}
    cost = number(report.get("total_cost_usd"))
    if tokens["input"] in (0, UNKNOWN) and tokens["output"] in (0, UNKNOWN):
        return Figures(dict.fromkeys(TOKEN_KEYS, UNKNOWN), cost or UNKNOWN, report.get("is_error") is not False)
    return Figures(tokens, cost, report.get("is_error") is not False)
