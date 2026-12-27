"""Answer and dismiss routes for an assistant's request (#12453 Part F).

Why: the owner answers a request with a form, or sets it aside. The answer
must reach the assistant as a normal owner turn, and must never be recorded
when that turn is not.
What:

- ``POST <prefix>/threads/<id>/turns/<turn id>/request/answer``
  ``{"id": <request id>, "values": {...}}`` (a shortcut's result also
  ``"token"``, #14459): the request must be the turn's,
  ``open``, and the values must fit it (``owner_requests.check_answer``);
  the assistant must have no turn streaming. Then ``thread_routes.start_turn``
  posts the owner turn ``owner_requests.answer_text`` and marks the request
  ``answered`` in the same thread-file write. The answer is the turn post's
  own body plus ``request``; the page streams the turn as any other. A
  shortcut result's turn is an ``ASK_KIND_SHORTCUT`` ask: the server names the
  kind from the stored request, and the daemon reads only on it.
- ``.../request/claim`` ``{"id", "device"}`` and ``.../request/release``
  ``{"id", "token", "started": false}`` (#14459, ``request_state.py``).
- ``.../request/resend`` ``{"id"}``: an unread result's turn once more.
- ``POST <prefix>/threads/<id>/turns/<turn id>/request/dismiss`` ``{"id"}``:
  an ``open`` request becomes ``dismissed``; no turn is posted.

Every refusal changes nothing and answers ``{"error"}`` with a 4xx or 500.
Test: ``test_requests.AnswerRouteTests``, ``test_requests.AnswerRefusalTests``, ``test_requests.DismissTests``,
``test_shortcut_claims.py``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import re
from http import HTTPStatus
from typing import Any

import owner_requests
import thread_routes
from console_backend import ASK_KIND_SHORTCUT
from threads import ThreadError

REQUEST_PATH_RE = re.compile(r"^/api/threads/([^/]{1,80})/turns/([A-Za-z0-9_-]{1,64})/request/(answer|dismiss|claim|release|resend)$")


def answer(server: Any, assistant: Any, tid: str, turn_id: str, body: dict[str, Any],
           resend: bool = False) -> dict[str, Any]:
    """Post the answer turn and mark the request ``answered``; ``ThreadError`` with nothing changed otherwise.

    ``resend`` posts an unread result's stored values again; the body's are not read (#14459).
    Test: ``test_requests.AnswerRouteTests.test_an_answer_posts_one_owner_turn_and_marks_the_request``,
    ``test_requests.AnswerRefusalTests``, ``test_shortcut_claims.UnreadTests``.
    """
    req = assistant.threads.request_of(tid, turn_id)  # 404 for an unknown thread or turn
    rid = body.get("id")
    if not req or req["id"] != rid:
        raise ThreadError(HTTPStatus.NOT_FOUND, "unknown request")
    if resend:
        if not req.get("unread"):
            raise ThreadError(HTTPStatus.CONFLICT, "request has no unread result to send again")
        values, stored = req["values"], None
    else:
        if req["status"] != "open":
            raise ThreadError(HTTPStatus.CONFLICT, f"request is {req['status']}, not open")
        try:
            values = stored = owner_requests.check_answer(req, body.get("values"))  # #14459: fields, or a result
        except owner_requests.RequestError as e:
            raise ThreadError(HTTPStatus.BAD_REQUEST, str(e)) from None
    if assistant.describe()["answering"]:  # its ask daemon runs one ask at a time
        raise ThreadError(HTTPStatus.CONFLICT, "assistant is busy; answer when its turn ends")
    text = owner_requests.answer_text(req, values)
    turn = {"thread_id": tid}
    if "shortcut" in req:  # #14459: the text holds the device's output
        turn["kind"] = ASK_KIND_SHORTCUT
    # Status and token are checked under the store lock: a second answer racing this one gets 409.
    started = thread_routes.start_turn(server, assistant, turn, text, [],
                                       answers=(turn_id, rid, stored, body.get("token")))
    return {**started, "request": assistant.threads.request_of(tid, turn_id)}


def serve_post(handler: Any, assistant: Any, path: str) -> bool:
    """A request route; False when ``path`` is none. Raises ``ThreadError``.

    Test: ``test_requests.RouteTests.test_a_request_path_with_a_trailing_newline_is_no_route``.
    """
    m = REQUEST_PATH_RE.fullmatch(path)  # #12453: ``$`` would also match before a trailing newline
    if m is None:
        return False
    tid, turn_id, action = m.groups()
    body = handler._read_json()
    store, rid = assistant.threads, body.get("id")
    if action in ("answer", "resend"):
        out = answer(handler.server, assistant, tid, turn_id, body, resend=action == "resend")
    elif action == "claim":
        out = store.claim_request(tid, turn_id, rid, body.get("device"))
    elif action == "release":
        out = store.release_request(tid, turn_id, rid, body.get("token"), body.get("started"))
    else:
        out = store.dismiss_request(tid, turn_id, rid)
    handler._json(HTTPStatus.OK, out)
    return True
