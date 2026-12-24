"""collect_capture.py — read a finished cell's capture and proxy metrics (#13697).

Why: the collector needs sizes, counts, token figures and timings from files
  whose bodies may hold prompts, replies and header values. Reading happens
  here; only numbers, hashes, tool names and pass/fail evidence leave this module.
What: `read_claude_capture(dir, cell_id)` reads the Claude Code body capture
  (`*.request.json` / `*.response.json`, used by c2 and tm).
  `read_tcode_capture(dir, cell_id)` reads the Trusty Code debug transcript
  (JSONL, one record per model call with `request`, `response`, `usage`).
  Both return a `Capture` (or None when the directory holds no request) whose
  `calls` lists every tool call with its result status, and whose `first`
  holds the first request's model, tool names and the sha256 of its system
  text and task text with the cell id replaced. `read_proxy_metrics(path)`
  reads the proxy's JSONL and raises CellInvalid on a missing, empty or
  truncated file.
Test: scripts/tool_study/tests/test_collect.py (`CollectTests`, `ToolChoiceErrorTests`, `TmListedServersTests`).
"""

from __future__ import annotations

import hashlib
import json
import re
from dataclasses import dataclass, field
from pathlib import Path

# #13697: the text Claude Code writes as the tool result when it refuses a call itself. Unverified
# against a live run (README "Unverified points"); any other review_pr result counts as reaching the server.
RUNNER_DENIAL = re.compile(r"haven't granted it yet|Permission to use \S+ has been denied|No such tool available")
# The result text Trusty Code writes for an MCP error (McpBridgeTool::execute, crates/trusty-code/src/mcp/tool.rs).
TC_MCP_ERROR = re.compile(r"MCP tool '[^']*' on server '[^']*' (?:reported an error|failed)")

DEFER_PLACEHOLDER = "DeferredToolPlaceholder"  # #13697: Claude Code's own entry when it defers tool schemas
# #13697: one deferred tool as Claude Code lists it, a full name alone on its line; a bare server name never matches.
LISTED_TOOL = re.compile(r"^[ \t]*(mcp__[A-Za-z0-9-]+__[A-Za-z0-9_-]+)[ \t\r]*$", re.MULTILINE)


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


def _text(content: object) -> str:
    """Text of a message or result `content`: a string, or the `text` of its text blocks."""
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return "\n".join(str(b.get("text", "")) for b in content if isinstance(b, dict))
    return ""


def _sha(text: str, cell_id: str) -> str:
    norm = text.replace(cell_id, "<CELL_ID>") if cell_id else text
    return hashlib.sha256(norm.encode("utf-8")).hexdigest()[:16]


@dataclass
class First:
    """The first request: model, tool names, sha256 (16 hex) of system text and of the first user message."""

    model: str
    tool_names: list[str]
    system_sha: str
    task_sha: str


@dataclass
class Capture:
    """Figures from one runner capture."""

    method: str
    model_requests: int = 0
    first_request_bytes: int = 0
    tool_schema_bytes: int = 0
    tool_count: int = 0
    defer_count: int = 0
    system_bytes: int = 0
    first: First | None = None
    placeholder: bool = False  # the first request holds DEFER_PLACEHOLDER with `defer_loading`
    listed_tools: set[str] = field(default_factory=set)  # LISTED_TOOL names in its system-role messages
    # (tool name as the runner saw it, status): status is ok, error, runner_denied or no_result.
    calls: list[tuple[str, str]] = field(default_factory=list)
    tokens: dict[str, float] | None = None
    tokens_gap: str = ""  # why `tokens` is None
    cost_sum: float | None = None
    reply: str | None = None

    @property
    def tool_calls(self) -> list[str]:
        return [n for n, _s in self.calls]


def _first(requests: list[tuple[str, dict, int]]) -> tuple[dict, int]:
    """The first call is the request with the fewest messages (ties: earliest name)."""
    name, req, size = min(requests, key=lambda r: (len(r[1].get("messages") or []), r[0]))
    return req, size


def _fill_first(cap: Capture, req: dict, size: int, cell_id: str) -> None:
    tools = req.get("tools") or []
    cap.first_request_bytes = size
    cap.tool_schema_bytes = _compact(tools) if tools else 0
    cap.tool_count = len(tools)
    cap.defer_count = sum(1 for t in tools if isinstance(t, dict) and t.get("defer_loading"))
    cap.system_bytes = _compact(req["system"]) if req.get("system") else 0
    msgs = [m for m in req.get("messages") or [] if isinstance(m, dict)]
    system = _text(req.get("system")) or "\n".join(_text(m.get("content")) for m in msgs if m.get("role") == "system")
    user = next((_text(m.get("content")) for m in msgs if m.get("role") == "user"), "")
    deferred = [t.get("name") for t in tools if isinstance(t, dict) and t.get("defer_loading")]
    cap.placeholder = DEFER_PLACEHOLDER in deferred
    # #13697: messages only; the top-level `system` names server tools in prose in both arms.
    cap.listed_tools = {
        n for m in msgs if m.get("role") == "system" for n in LISTED_TOOL.findall(_text(m.get("content")))
    }
    names = [str(t.get("name") or (t.get("function") or {}).get("name")) for t in tools if isinstance(t, dict)]
    cap.first = First(str(req.get("model")), names, _sha(system, cell_id), _sha(user, cell_id))


def _load_json(path: Path) -> dict:
    try:
        data = json.loads(path.read_bytes())
    except ValueError as exc:
        raise CellInvalid(f"{path.name} is not JSON ({exc})") from None  # position only, never content
    if not isinstance(data, dict):
        raise CellInvalid(f"{path.name} is not a JSON object")
    return data


def _response_usage(raw: bytes) -> dict | None:
    """The `usage` of one captured response, or None when the body does not hold the final counts.

    What: a JSON message gives its `usage`. A streamed (SSE) body gives the input counts in `message_start` and the
      running totals in each `message_delta`, so a later value replaces an earlier one; without `message_stop` the
      stream was cut and its counts are partial (#13697).
    Test: `test_streamed_tm_responses_*` in scripts/tool_study/tests/test_collect.py.
    """
    try:
        body = json.loads(raw)
        return body["usage"] if isinstance(body, dict) and isinstance(body.get("usage"), dict) else None
    except ValueError:
        pass
    usage: dict = {}
    seen: set[str] = set()
    for line in raw.splitlines():
        if not line.startswith(b"data:"):
            continue
        try:
            event = json.loads(line[5:])
        except ValueError:
            return None
        if not isinstance(event, dict):
            return None
        kind = str(event.get("type"))
        holder = event.get("message") if kind == "message_start" else event if kind == "message_delta" else None
        if isinstance(holder, dict) and isinstance(holder.get("usage"), dict):
            usage.update({k: v for k, v in holder["usage"].items() if v is not None})
            seen.add(kind)
        elif kind == "message_stop":
            seen.add(kind)
    return usage if seen == {"message_start", "message_delta", "message_stop"} else None


def read_claude_capture(cap_dir: Path, cell_id: str = "") -> Capture | None:
    """Claude Code body capture: request files give sizes and the tool calls the history carries."""
    files = sorted(cap_dir.rglob("*.request.json"))
    if not files:
        return None
    reqs = [(f.name, _load_json(f), f.stat().st_size) for f in files]
    cap = Capture(method="request file size; tools compact JSON", model_requests=len(reqs))
    _fill_first(cap, *_first(reqs), cell_id)
    uses: dict[str, str] = {}
    results: dict[str, str] = {}
    for _n, req, _s in reqs:
        for msg in req.get("messages") or []:
            content = msg.get("content") if isinstance(msg, dict) else None
            for block in content if isinstance(content, list) else []:
                if not isinstance(block, dict):
                    continue
                if block.get("type") == "tool_use" and block.get("id") not in uses:
                    uses[block.get("id")] = str(block.get("name"))
                elif block.get("type") == "tool_result":
                    err, text = bool(block.get("is_error")), _text(block.get("content"))
                    results[block.get("tool_use_id")] = (
                        "runner_denied" if err and RUNNER_DENIAL.search(text) else "error" if err else "ok"
                    )
    cap.calls = [(name, results.get(i, "no_result")) for i, name in uses.items()]
    responses = sorted(cap_dir.rglob("*.response.json"))
    usages = [u for f in responses if (u := _response_usage(f.read_bytes())) is not None]
    # #13697: a sum over some of the requests, or a count some response lacks, is never shown as a total.
    if len(usages) == len(responses) == len(reqs):
        cap.tokens = {}
        for k in ("input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"):
            values = [_num(u, k) for u in usages]
            if None not in values:
                cap.tokens[k] = sum(values)
    else:
        cap.tokens_gap = f"{len(reqs)} requests, {len(responses)} responses, {len(usages)} with final usage"
    return cap


def read_tcode_capture(cap_dir: Path, cell_id: str = "") -> Capture | None:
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
    _fill_first(cap, *_first(reqs), cell_id)
    tokens: dict[str, float] = {}
    cost = 0.0
    costs = 0
    calls: dict[str, str] = {}
    results: dict[str, str] = {}
    for _n, rec, _ in records:
        for msg in (rec.get("request") or {}).get("messages") or []:
            if isinstance(msg, dict) and msg.get("role") == "tool" and msg.get("tool_call_id"):
                results[msg["tool_call_id"]] = "error" if TC_MCP_ERROR.search(_text(msg.get("content"))) else "ok"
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
                calls.setdefault(str(call.get("id") or f"#{len(calls)}"), str(fn.get("name")))
                if fn.get("name") == "finish_task" and cap.reply is None:
                    try:
                        cap.reply = json.loads(fn.get("arguments") or "{}").get("summary")
                    except ValueError:
                        pass
            if isinstance(message.get("content"), str) and message["content"].strip():
                cap.reply = message["content"]
    cap.calls = [(name, results.get(i, "no_result")) for i, name in calls.items()]
    cap.tokens = tokens or None
    cap.cost_sum = round(cost, 6) if costs == len(records) else None  # a record without cost: not measured
    return cap


@dataclass
class ProxyFigures:
    by_kind: dict[str, int]
    call_through: dict[str, int]
    records: list[dict]  # tools/call records: tool, id, code, is_error, upstream_round_trips (no other field)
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
    fig = ProxyFigures({}, {"count": 0, "request_bytes": 0, "response_bytes": 0, "upstream_round_trips": 0}, [], None)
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
        if rec.get("method") == "tools/call":
            keep = ("tool", "id", "code", "is_error", "upstream_round_trips")
            fig.records.append({k: rec.get(k) for k in keep})
    return fig
