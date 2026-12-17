"""collect_capture.py — read a finished cell's capture and proxy metrics (#13697).

Why: the collector needs sizes, counts, token figures and timings from files
  whose bodies may hold prompts, replies and header values. Reading happens
  here; only numbers, tool names and pass/fail evidence leave this module.
What: `read_claude_capture(dir)` reads the Claude Code body capture
  (`*.request.json` / `*.response.json`, used by c2 and tm).
  `read_tcode_capture(dir)` reads the Trusty Code debug transcript (JSONL,
  one record per model call with `request`, `response`, `usage`).
  `read_proxy_metrics(path)` reads the proxy's JSONL and raises CellInvalid on
  a missing, empty or truncated file. Both capture readers return a `Capture`
  or None when the directory holds no request.
Test: scripts/tool_study/tests/test_collect.py (`CollectTests`).
"""

from __future__ import annotations

import json
from dataclasses import dataclass, field
from pathlib import Path


class CellInvalid(Exception):
    """A file the row depends on is missing or malformed; the row is invalid with this reason."""


def _compact(obj: object) -> int:
    return len(json.dumps(obj, separators=(",", ":"), ensure_ascii=False).encode("utf-8"))


def _num(obj: dict, *keys: str) -> float | None:
    for k in keys:
        v = obj.get(k)
        if isinstance(v, (int, float)) and not isinstance(v, bool):
            return v
    return None


@dataclass
class Capture:
    """Figures from one runner capture. `None` means not measured from this source."""

    method: str
    model_requests: int = 0
    first_request_bytes: int = 0
    tool_schema_bytes: int = 0
    tool_count: int = 0
    defer_count: int = 0
    system_bytes: int = 0
    tool_calls: list[str] = field(default_factory=list)  # names, in order, one per distinct call
    error_results: list[str] = field(default_factory=list)  # tool names whose result was an error
    executed_ok: list[str] = field(default_factory=list)  # tool names whose result was not an error
    tokens: dict[str, float] | None = None
    cost_sum: float | None = None
    reply: str | None = None


def _first(requests: list[tuple[str, dict, int]]) -> tuple[dict, int]:
    """The first call is the request with the fewest messages (ties: earliest name)."""
    name, req, size = min(requests, key=lambda r: (len(r[1].get("messages") or []), r[0]))
    return req, size


def _fill_first(cap: Capture, req: dict, size: int) -> None:
    tools = req.get("tools") or []
    cap.first_request_bytes = size
    cap.tool_schema_bytes = _compact(tools) if tools else 0
    cap.tool_count = len(tools)
    cap.defer_count = sum(1 for t in tools if isinstance(t, dict) and t.get("defer_loading"))
    cap.system_bytes = _compact(req["system"]) if req.get("system") else 0


def _load_json(path: Path) -> dict:
    try:
        data = json.loads(path.read_bytes())
    except ValueError as exc:
        raise CellInvalid(f"{path.name} is not JSON ({exc})") from None  # position only, never content
    if not isinstance(data, dict):
        raise CellInvalid(f"{path.name} is not a JSON object")
    return data


def read_claude_capture(cap_dir: Path) -> Capture | None:
    """Claude Code body capture: request files give sizes and the tool calls the history carries."""
    files = sorted(cap_dir.rglob("*.request.json"))
    if not files:
        return None
    reqs = [(f.name, _load_json(f), f.stat().st_size) for f in files]
    cap = Capture(method="request file size; tools compact JSON", model_requests=len(reqs))
    _fill_first(cap, *_first(reqs))
    uses: dict[str, str] = {}
    results: dict[str, bool] = {}
    for _n, req, _s in reqs:
        for msg in req.get("messages") or []:
            content = msg.get("content") if isinstance(msg, dict) else None
            for block in content if isinstance(content, list) else []:
                if not isinstance(block, dict):
                    continue
                if block.get("type") == "tool_use" and block.get("id") not in uses:
                    uses[block.get("id")] = str(block.get("name"))
                elif block.get("type") == "tool_result":
                    results[block.get("tool_use_id")] = bool(block.get("is_error"))
    cap.tool_calls = list(uses.values())
    cap.error_results = [uses[i] for i, err in results.items() if err and i in uses]
    cap.executed_ok = [uses[i] for i, err in results.items() if not err and i in uses]
    totals: dict[str, float] = {}
    responses = sorted(cap_dir.rglob("*.response.json"))
    parsed = 0
    for f in responses:
        try:
            usage = json.loads(f.read_bytes()).get("usage")
        except (ValueError, AttributeError):
            continue  # #13697: a streamed (SSE) body is not JSON; counted as unparsed below, never as zero
        if not isinstance(usage, dict):
            continue
        parsed += 1
        for k in ("input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"):
            v = _num(usage, k)
            if v is not None:
                totals[k] = totals.get(k, 0) + v
    # Tokens from the capture only when every model request has a parsed usage; else the usage record is used.
    cap.tokens = totals if responses and parsed == len(reqs) else None
    return cap


def read_tcode_capture(cap_dir: Path) -> Capture | None:
    """Trusty Code debug transcript: request JSON re-serialized compact; cost is the per-request sum."""
    records: list[tuple[str, dict, int]] = []
    for f in sorted(cap_dir.rglob("*.jsonl")):
        for i, line in enumerate(f.read_bytes().splitlines(), 1):
            try:
                rec = json.loads(line)
            except ValueError:
                raise CellInvalid(f"{f.name} line {i} is not JSON") from None
            records.append((f"{f.name}:{i:06d}", rec, 0))
    if not records:
        return None
    reqs = [(n, r.get("request") or {}, _compact(r.get("request") or {})) for n, r, _ in records]
    cap = Capture(method="request compact JSON; tools compact JSON", model_requests=len(reqs))
    _fill_first(cap, *_first(reqs))
    tokens: dict[str, float] = {}
    cost = 0.0
    costs = 0
    for _n, rec, _ in records:
        resp = rec.get("response") or {}
        usage = resp.get("usage") or {}
        pairs = (
            ("input_tokens", ("prompt_tokens",)),
            ("output_tokens", ("completion_tokens",)),
            ("cache_read_input_tokens", ("cache_read_input_tokens", "cache_read_tokens")),
            ("cache_creation_input_tokens", ("cache_creation_input_tokens", "cache_creation_tokens")),
        )
        for out, keys in pairs:
            v = _num(usage, *keys)
            if v is not None:
                tokens[out] = tokens.get(out, 0) + v
        c = _num(usage, "cost")
        if c is not None:
            cost += c
            costs += 1
        for choice in resp.get("choices") or []:
            message = choice.get("message") or {}
            for call in message.get("tool_calls") or []:
                fn = call.get("function") or {}
                cap.tool_calls.append(str(fn.get("name")))
                if fn.get("name") == "finish_task" and cap.reply is None:
                    try:
                        cap.reply = json.loads(fn.get("arguments") or "{}").get("summary")
                    except ValueError:
                        pass
            if isinstance(message.get("content"), str) and message["content"].strip():
                cap.reply = message["content"]
    cap.tokens = tokens or None
    cap.cost_sum = round(cost, 6) if costs == len(records) else None  # a record without cost: not measured
    return cap


@dataclass
class ProxyFigures:
    by_kind: dict[str, int]
    call_through: dict[str, int]
    calls: list[str]  # tool ids forwarded through tool_call with an upstream round trip
    codes: list[tuple[str, str]]  # (code, tool id) for error records
    tools_list_bytes: int | None


def read_proxy_metrics(path: Path) -> ProxyFigures:
    """Read the proxy JSONL; a missing, empty or truncated file raises CellInvalid."""
    if not path.is_file():
        raise CellInvalid(f"proxy metrics file missing ({path.name})")
    raw = path.read_bytes()
    if not raw:
        raise CellInvalid(f"proxy metrics file empty ({path.name})")
    if not raw.endswith(b"\n"):
        raise CellInvalid(f"proxy metrics file truncated: last line has no newline ({path.name})")
    fig = ProxyFigures(
        {}, {"count": 0, "request_bytes": 0, "response_bytes": 0, "upstream_round_trips": 0}, [], [], None
    )
    for i, line in enumerate(raw.splitlines(), 1):
        try:
            rec = json.loads(line)
        except ValueError:
            raise CellInvalid(f"proxy metrics line {i} is not JSON ({path.name})") from None
        kind = rec.get("kind", "protocol")
        fig.by_kind[kind] = fig.by_kind.get(kind, 0) + int(rec.get("round_trips", 1))
        if rec.get("method") == "tools/list":
            fig.tools_list_bytes = rec.get("response_bytes")
        if kind == "call_through":
            ct = fig.call_through
            ct["count"] += 1
            for k in ("request_bytes", "response_bytes", "upstream_round_trips"):
                ct[k] += int(rec.get(k) or 0)
            if rec.get("upstream_round_trips"):
                fig.calls.append(str(rec.get("id")))
        if rec.get("code"):
            fig.codes.append((str(rec["code"]), str(rec.get("id"))))
    return fig
