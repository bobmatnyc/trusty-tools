"""Answer and dismiss routes for an assistant's request (#12453 Part F).

Why: the owner answers a request with a form, or sets it aside. The answer
must reach the assistant as a normal owner turn, and must never be recorded
when that turn is not.
What:

- ``POST <prefix>/threads/<id>/turns/<turn id>/request/answer``
  ``{"id": <request id>, "values": {...}}``: the request must be the turn's,
  ``open``, and the values must fit it (``owner_requests.check_answer``);
  the assistant must have no turn streaming. Then ``thread_routes.start_turn``
  posts the owner turn ``owner_requests.answer_text`` and marks the request
  ``answered`` in the same thread-file write. The answer is the turn post's
  own body plus ``request``; the page streams the turn as any other.
- ``POST <prefix>/threads/<id>/turns/<turn id>/request/dismiss`` ``{"id"}``:
  an ``open`` request becomes ``dismissed``; no turn is posted.

Every refusal changes nothing and answers ``{"error"}`` with a 4xx or 500.
Test: ``test_requests.AnswerRouteTests``, ``test_requests.AnswerRefusalTests``, ``test_requests.DismissTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import re
from http import HTTPStatus
from typing import Any

import owner_requests
import thread_routes
from threads import ThreadError

REQUEST_PATH_RE = re.compile(r"^/api/threads/([^/]{1,80})/turns/([A-Za-z0-9_-]{1,64})/request/(answer|dismiss)$")


def answer(server: Any, assistant: Any, tid: str, turn_id: str, body: dict[str, Any]) -> dict[str, Any]:
    """Post the answer turn and mark the request ``answered``; ``ThreadError`` with nothing changed otherwise.

    Test: ``test_requests.AnswerRouteTests.test_an_answer_posts_one_owner_turn_and_marks_the_request``,
    ``test_requests.AnswerRefusalTests``.
    """
    req = assistant.threads.request_of(tid, turn_id)  # 404 for an unknown thread or turn
    rid = body.get("id")
    if not req or req["id"] != rid:
        raise ThreadError(HTTPStatus.NOT_FOUND, "unknown request")
    if req["status"] != "open":
        raise ThreadError(HTTPStatus.CONFLICT, f"request is {req['status']}, not open")
    try:
        values = owner_requests.check_answer(req, body.get("values"))  # #14459: fields, or a shortcut's result
    except owner_requests.RequestError as e:
        raise ThreadError(HTTPStatus.BAD_REQUEST, str(e)) from None
    if assistant.describe()["answering"]:  # its ask daemon runs one ask at a time
        raise ThreadError(HTTPStatus.CONFLICT, "assistant is busy; answer when its turn ends")
    text = owner_requests.answer_text(req, values)
    # The status is checked again under the store lock: a second answer racing this one gets 409.
    started = thread_routes.start_turn(server, assistant, {"thread_id": tid}, text, [],
                                       answers=(turn_id, rid, values))
    return {**started, "request": assistant.threads.request_of(tid, turn_id)}


def serve_post(handler: Any, assistant: Any, path: str) -> bool:
    """The answer or dismiss route; False when ``path`` is neither. Raises ``ThreadError``.

    Test: ``test_requests.RouteTests.test_a_request_path_with_a_trailing_newline_is_no_route``.
    """
    m = REQUEST_PATH_RE.fullmatch(path)  # #12453: ``$`` would also match before a trailing newline
    if m is None:
        return False
    tid, turn_id, action = m.groups()
    body = handler._read_json()
    if action == "answer":
        handler._json(HTTPStatus.OK, answer(handler.server, assistant, tid, turn_id, body))
    else:
        handler._json(HTTPStatus.OK, assistant.threads.dismiss_request(tid, turn_id, body.get("id")))
    return True
