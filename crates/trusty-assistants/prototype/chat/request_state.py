"""The states of one stored request: open, claimed, answered, unread, dismissed (#12453 Part F, #14459).

Why: a shortcut runs on one device, once. Two devices can show the same open
card, and an answer's reply can be lost after the shortcut already ran.
What: pure changes to the request dict a turn holds; ``threads.ThreadStore``
calls each under its lock and saves the file.

- ``claim``: one device takes a shortcut request before it runs it and gets a
  token; the same device claiming again gets the same token, another a 409.
  No claim ends by time. ``release`` gives it back, with the token, when
  nothing was started.
- ``take``: the request is answered. A shortcut's result needs the token, or,
  for ``values`` None, sends the stored result again when it was not read.
- ``lost``: the answer turn ended unread. A form's request goes back to open;
  a shortcut's keeps its result and is marked ``unread``, never offered again.
- ``view``: what a page or an app sees: ``claimed`` in place of the claim.

Test: ``test_shortcut_claims.py``, ``test_requests.RestartTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import hmac
import re
import secrets
import time
from typing import Any, Optional

from workspace import WorkspaceError

DEVICE_RE = re.compile(r"[A-Za-z0-9_-]{8,64}")
ELSEWHERE = "request is running on another device"


class ThreadError(WorkspaceError):
    """A thread request the store refuses; ``status`` is the HTTP code."""


def find(turn: dict[str, Any], request_id: Any) -> dict[str, Any]:
    """The request ``turn`` holds under ``request_id``; 404 otherwise."""
    req = turn.get("request")
    if not req or req.get("id") != request_id:
        raise ThreadError(404, "unknown request")
    return req


def open_one(turn: dict[str, Any], request_id: Any) -> dict[str, Any]:
    """``find``, and 409 unless the request is ``open``."""
    req = find(turn, request_id)
    if req.get("status") != "open":
        raise ThreadError(409, f"request is {req.get('status')}, not open")
    return req


def _holds(req: dict[str, Any], token: Any) -> None:
    claim = req.get("claim")
    if claim is None:
        raise ThreadError(409, "claim the request before its result")
    if not isinstance(token, str) or not hmac.compare_digest(claim["token"].encode(), token.encode("utf-8", "replace")):
        raise ThreadError(409, ELSEWHERE)


def claim(turn: dict[str, Any], request_id: Any, device: Any) -> str:
    """The token of ``device``'s claim on an open shortcut request."""
    req = open_one(turn, request_id)
    if "shortcut" not in req:
        raise ThreadError(400, "only a shortcut request is claimed")
    if not isinstance(device, str) or not DEVICE_RE.fullmatch(device):
        raise ThreadError(400, "device is 8 to 64 letters, digits, _ or -")
    held = req.setdefault("claim", {"device": device, "token": secrets.token_hex(16)})
    if held["device"] != device:
        raise ThreadError(409, ELSEWHERE)
    return held["token"]


def release(turn: dict[str, Any], request_id: Any, token: Any, started: Any) -> None:
    """Give a claim back: its token, and ``started`` exactly false."""
    req = open_one(turn, request_id)
    _holds(req, token)
    if started is not False:
        raise ThreadError(409, "a started shortcut is not given back")
    del req["claim"]


def take(turn: dict[str, Any], request_id: Any, answer_turn: str, values: Optional[dict[str, Any]],
         token: Any = None) -> None:
    """``answer_turn`` answers the request with ``values``; None sends an unread result again."""
    if values is None:
        req = find(turn, request_id)
        if not req.get("unread"):
            raise ThreadError(409, "request has no unread result to send again")
        del req["unread"]
        req["answer_turn"] = answer_turn
        return
    req = open_one(turn, request_id)
    if "shortcut" in req:
        _holds(req, token)
        del req["claim"]
    req.update(status="answered", values=values, answer_turn=answer_turn, answered_at=time.time())


def dismiss(turn: dict[str, Any], request_id: Any) -> dict[str, Any]:
    """An open request, claimed or not, becomes ``dismissed``."""
    req = open_one(turn, request_id)
    req.pop("claim", None)
    req.update(status="dismissed", dismissed_at=time.time())
    return req


def _answered_by(item: dict[str, Any], turn_id: str) -> list[dict[str, Any]]:
    return [t for t in item["turns"]
            if (t.get("request") or {}).get("status") == "answered" and t["request"].get("answer_turn") == turn_id]


def lost(item: dict[str, Any], turn_id: str) -> None:
    """The assistant never read what turn ``turn_id`` carried."""
    for t in _answered_by(item, turn_id):
        req = t["request"]
        if "shortcut" in req:  # #14459: it ran; never offered again
            req["unread"] = True
        else:
            t["request"] = {k: req[k] for k in ("id", "question", "fields") if k in req} | {"status": "open"}


def read(item: dict[str, Any], turn_id: str) -> None:
    """Turn ``turn_id`` finished: what it carried was read."""
    for t in _answered_by(item, turn_id):
        t["request"].pop("unread", None)


def view(req: Optional[dict[str, Any]]) -> Optional[dict[str, Any]]:
    """``req`` as it leaves the server: never the token or the device id."""
    if not req or "claim" not in req:
        return req
    return {k: v for k, v in req.items() if k != "claim"} | {"claimed": True}
