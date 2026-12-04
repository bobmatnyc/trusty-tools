"""One turn's event stream, mock or live, with the thread-name line removed (#12617).

Why: ``server.py`` sits near its size cap, and the stream now also strips the
reply's ``thread-name:`` line and records the reply in its thread, so the two
emitters live here.
What: ``emit_live`` makes one console ask whose question carries the naming
request (``thread_names.ask_text``) and sends the answer, name line removed,
as one ``chunk``; ``emit_script`` plays the mock script through a
``NameFilter``, so a name line split over chunks never reaches the browser.
Both store the shown text on the assistant's turn, record it in the turn's
thread with the name, and, when the reply carried a name, send one
``thread`` event ``{"id", "name", "project", "project_source"}`` before
``done``. A reply with no name keeps the thread's name and sends no
``thread`` event.
Test: ``test_threads.StreamNameTests``, ``test_threads.LiveNameTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import time
from typing import Any, Optional

import mock_stream
import thread_names
import viz
from console_backend import BackendError, ConsoleBackend


def _store(assistant: Any, turn_id: str, reply: str, name: Optional[str], **extra: Any) -> Optional[dict[str, Any]]:
    """The reply into the turn's thread; the renamed thread's summary when the reply carried a name."""
    tid = assistant.thread_of(turn_id)
    if tid is None:
        return None
    assistant.threads.finish_turn(tid, turn_id, reply, name, **extra)
    return assistant.threads.summary(tid) if name else None


def _record(handler: Any, assistant: Any, turn_id: str, reply: str, name: Optional[str], **extra: Any) -> None:
    """``_store``, then the renamed thread's summary to the page as one ``thread`` event."""
    s = _store(assistant, turn_id, reply, name, **extra)
    if s:
        handler._send_event("thread", {k: s[k] for k in ("id", "name", "project", "project_source")})


def emit_live(handler: Any, assistant: Any, turn_id: str, backend: ConsoleBackend) -> None:
    """One console ask; its final answer as one chunk, or one failure event.

    The reply is stored on ``assistant`` before the stream is written, so
    it lands in that assistant's thread even if the page has moved on.
    """
    try:
        # #12617: the naming request rides on the question; no second model call.
        reply = backend.ask(thread_names.ask_text(assistant.text_of(turn_id)), instance=assistant.id)
    except BackendError as e:
        _store(assistant, turn_id, "", None, state="failed", error=str(e))
        handler._send_event("failure", {"error": str(e)})
    else:
        body, name = thread_names.split_name(reply)  # #12617: the name line is never shown
        text, found = viz.extract(body)
        assistant.set_reply(turn_id, text, found)
        renamed = _store(assistant, turn_id, text, name, viz=found)  # stored before any byte is sent
        handler._send_event("chunk", {"text": text})
        if found:  # after the text, never before it
            handler._send_event("viz", found)
        if renamed:
            handler._send_event("thread", {k: renamed[k] for k in ("id", "name", "project", "project_source")})
    handler._send_event("done", {})


def emit_script(handler: Any, assistant: Any, turn_id: str) -> None:
    """Play the mock script: chunks through the name filter, tool content to the ledger only."""
    srv = handler.server
    sent: list[str] = []
    shown: Optional[dict[str, Any]] = None
    names = thread_names.NameFilter()  # #12617: holds back a partial name line between chunks
    script = mock_stream.script_for(assistant.id, assistant.script or (), assistant.text_of(turn_id))
    stored = False
    try:
        for seq, step in enumerate(script):
            time.sleep(srv.delay)
            if isinstance(step, mock_stream.Text):
                text, found = viz.extract(step.text)
                shown = shown or found
                text = names.feed(text)
                if text:
                    handler._send_event("chunk", {"text": text})
                    sent.append(text)
                continue
            # Tool content goes to the ledger only; the browser gets a marker.
            base = {"turn_id": turn_id, "assistant": assistant.id, "seq": seq, "tool": step.name}
            srv.ledger.record({**base, "phase": "call", "args": step.args, "ts": time.time()})
            handler._send_event("tool", {"state": "running"})
            time.sleep(srv.delay * 2)
            srv.ledger.record({**base, "phase": "result", "result": step.result, "ts": time.time()})
            handler._send_event("tool", {"state": "done"})
        tail, name = names.finish()
        if tail:
            handler._send_event("chunk", {"text": tail})
            sent.append(tail)
        if shown:
            handler._send_event("viz", shown)
        stored = True
        _record(handler, assistant, turn_id, "".join(sent), name, viz=shown)
        handler._send_event("done", {})
    finally:
        # The reply is the conversational text only: what clips may quote.
        assistant.set_reply(turn_id, "".join(sent), shown)
        if not stored:  # the browser left mid-turn: the thread keeps what was shown
            _store(assistant, turn_id, "".join(sent), names.name, state="interrupted", viz=shown)
