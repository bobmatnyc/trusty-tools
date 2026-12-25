"""``POST <prefix>/chat/turn``: the checks on a turn before it enters its thread.

Why: a refused turn makes no thread and no turn, and the page keeps the draft.
#14330: split out of ``server.py`` for the line cap.
What: ``post_turn`` answers ``thread_routes.start_turn``'s body or raises
``WorkspaceError``, which ``server.do_POST`` answers as ``{"error": ...}``.
Test: ``test_server.py``, ``test_live.py``.
"""

from __future__ import annotations

from http import HTTPStatus
from typing import Any

import architect_chat
import thread_routes
from console_backend import ASK_KIND_DIGEST
from workspace import WorkspaceError

MAX_TURN_ATTACHMENTS = 5


def post_turn(server: Any, assistant: Any, body: dict[str, Any]) -> dict[str, Any]:
    """Check one turn and start it; ``{"turn_id", "attachments", "thread"}``."""
    text = body.get("text", "")
    ids = body.get("attachments", [])
    if not isinstance(ids, list) or len(ids) > MAX_TURN_ATTACHMENTS:
        raise WorkspaceError(HTTPStatus.BAD_REQUEST, "attachments must be a short list")
    atts = assistant.workspace.attachment_meta(str(i) for i in ids)
    if not isinstance(text, str) or not (text.strip() or atts):
        raise WorkspaceError(HTTPStatus.BAD_REQUEST, 'expected {"text": "..."}')
    if server.backend is not None and not text.strip():
        # The console ask takes a question only; attachments stay local.
        raise WorkspaceError(HTTPStatus.BAD_REQUEST, "live mode needs question text; attachments are not sent")
    if "kind" in body and body["kind"] != ASK_KIND_DIGEST:  # #13525: the console takes digest alone
        raise WorkspaceError(HTTPStatus.BAD_REQUEST, f'kind must be "{ASK_KIND_DIGEST}" or absent')
    # A direct coding command belongs to the normal scoped ask engine, never the fleet inbox.
    if architect_chat.configured(assistant.id) and text.split(maxsplit=1)[0] not in ("/code", "/code-status"):
        body = dict(body, kind="architect-direct")
    return thread_routes.start_turn(server, assistant, body, text, atts)  # #12617: every turn has a thread
