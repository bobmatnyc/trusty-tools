"""A live turn's model and tool steps as stream events (#14098).

Why: the chat clients showed nothing between the send and the answer. The
console now passes the ask daemon's step lines to a caller that sent
``X-TA-Progress: 1`` (``trusty-console/src/assistants_uds/ask_progress.rs``).
What: ``LiveSteps.receive`` checks one console ``activity`` object and
answers the stream events it becomes: a model step is one ``inference``
event, a tool step one ``tool`` event, each ``{"state", "name"?, "ms"?}``
with ``state`` ``running``, ``done`` or ``failed`` (``settle`` also sends ``ended``). Only a known kind and
state, a plain tool name (``mcp__<server>__`` stripped) and integer
milliseconds pass; anything else in the object is dropped, so no argument,
result or model text reaches a client. ``settle`` ends every step still
open, so a stream that ends on an answer, a stop, a failure or a lost
console connection leaves no step running.
Test: ``test_live_steps.LiveStepsTests``, ``test_live_steps.StreamTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import re
from typing import Any

EVENTS = {"model": "inference", "tool": "tool"}  # console kind -> stream event, as the clients read it
STATES = ("running", "done", "failed")
NAME_RE = re.compile(r"[A-Za-z0-9_.-]{1,64}", re.ASCII)
UNNAMED = "tool"


def safe_name(raw: Any) -> str:
    """``raw`` without an ``mcp__<server>__`` prefix when it is a plain token, else ``tool``."""
    if not isinstance(raw, str):
        return UNNAMED
    if raw.startswith("mcp__") and "__" in raw[5:]:
        raw = raw[5:].split("__", 1)[1]
    return raw if NAME_RE.fullmatch(raw) else UNNAMED


class LiveSteps:
    """The steps of one live turn: checked on the way in, settled at the end."""

    def __init__(self) -> None:
        self._open: list[tuple[str, dict[str, Any]]] = []

    def receive(self, activity: Any) -> list[tuple[str, dict[str, Any]]]:
        """The stream events for one console ``activity`` object; ``[]`` when it is not a valid step."""
        if not isinstance(activity, dict):
            return []
        event, state = EVENTS.get(activity.get("kind")), activity.get("state")
        if event is None or state not in STATES:
            return []
        data: dict[str, Any] = {"state": state}
        if event == "tool":
            data["name"] = safe_name(activity.get("name"))
        ms = activity.get("ms")
        if state != "running" and isinstance(ms, int) and not isinstance(ms, bool) and ms >= 0:
            data["ms"] = ms
        key = data.get("name")
        if state == "running":
            self._open.append((event, {"state": "running", **({"name": key} if key else {})}))
        else:
            for i, (open_event, open_data) in enumerate(self._open):
                if open_event == event and open_data.get("name") == key:
                    del self._open[i]
                    break
        return [(event, data)]

    def settle(self, state: str) -> list[tuple[str, dict[str, Any]]]:
        """An end event, as ``state``, for every step still open, in start order."""
        ended = [(event, {**data, "state": state}) for event, data in self._open]
        self._open = []
        return ended
