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
``thread`` event. A reply its thread file could not take is shown, then
followed by one ``failure`` event ``{"error": "reply not saved: ..."}``
before ``done``, so the page never takes a lost reply for a saved one.
#12615: each turn also records its work for the folded transcript: ``work``
(the text before each tool step and each tool step, in order), ``result``
(the text after the last tool step), ``files`` (what its steps produced, each
also sent as one ``file`` event ``{"name", "size", "kind", "url",
"preview"?}`` after its tool step) and ``worked_ms``.
#12453 I7: a live ask stopped by the turn's cancel route is saved
``interrupted`` and ends with ``done`` only, or with one ``failure`` event
before ``done`` when that save fails.
#12453 Part F: a turn that finishes ``done`` records the ``ta-request`` fence
its text ends with as ``request`` (``owner_requests.finished``). A failed
live ask whose ``failed`` save also fails sends one ``failure`` event whose
error carries both the ask error and the save error.
#13525: a live answer whose reply carries a non-empty ``drafts`` list sends one
``drafts`` event ``{"drafts": [...]}``, the list unchanged, after the text and
any ``viz``; the drafts are not stored with the turn
(``test_draft_dialog.StreamDraftsTests``).
#13193: a live answer whose console reply says ``owner: false`` sends one
``no_write_tools`` event ``{}`` after the reply's events and before ``done``;
``owner`` true or absent sends none.
#13419: a live ask sends one ``keepalive`` event ``{}`` per keepalive period
while it runs, so a phone's connection is never quiet over 10 s; a client
that leaves mid-ask stops the writes, and the ask still finishes and stores.
#14098: a stream opened with ``X-TA-Progress: 1`` asks the console for its
step stream and sends each model step as one ``inference`` event and each
tool step as one ``tool`` event (``live_steps``), as they happen; a quiet
period still sends a ``keepalive``. Every step still open is settled before
the reply's events (``done``) or the failure or stop (``failed``). A stream
without the header, whatever its ``Accept``, asks the console exactly as before.
Test: ``test_live_steps.StreamTests``, ``test_keepalive.KeepaliveTests``, ``test_keepalive.DisconnectTests``, ``test_requests.RecordTests``, ``test_requests.LiveAnswerTests``, ``test_cancel.LiveCancelTests``, ``test_threads.StreamNameTests``, ``test_threads.LiveNameTests``, ``test_name_hidden.MockTableTests``, ``test_transcript.WorkRecordTests``,
``test_threads.SaveFailureTests.test_a_reply_that_cannot_be_saved_ends_in_a_failure_event``,
``test_write_tools.StreamOwnerTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import queue
import sys
import threading
import time
from typing import Any, Callable, Optional

import ask_attachments
import live_steps
import mock_stream
import owner_requests
import pending_action
import thread_names
import turn_files
import viz
from console_backend import ASK_KIND_SHORTCUT, BackendError, Cancelled, ConsoleBackend, ConsoleStatus
from threads import ThreadError, reply_key

KEEPALIVE_SECS = 5.0  # #13419 AC1: under half the 10 s longest gap a phone may see while an ask runs


def _store(assistant: Any, turn_id: str, reply: str, name: Optional[str], **extra: Any) -> Optional[dict[str, Any]]:
    """The reply into the turn's thread; the renamed thread's summary when the reply carried a name."""
    tid = assistant.thread_of(turn_id)
    if tid is None:
        return None
    assistant.threads.finish_turn(tid, turn_id, reply, name, **extra)
    return assistant.threads.summary(tid) if name else None


def _try_store(assistant: Any, turn_id: str, reply: str, name: Optional[str],
               **extra: Any) -> tuple[Optional[dict[str, Any]], Optional[str]]:
    """``_store``; a failed write is logged and answered as ``(None, error text)``, never dropped (#12617)."""
    try:
        return _store(assistant, turn_id, reply, name, **extra), None
    except ThreadError as e:
        sys.stderr.write(f"turn_stream: reply of {turn_id} not saved: {e}\n")
        return None, f"reply not saved: {e}"


def _settle(handler: Any, renamed: Optional[dict[str, Any]], lost: Optional[str]) -> None:
    """The renamed thread as one ``thread`` event, or the save failure as one ``failure`` event."""
    if renamed:
        handler._send_event("thread", {k: renamed[k] for k in ("id", "name", "project", "project_source")})
    if lost:
        handler._send_event("failure", {"error": lost})


class Work:
    """#12615: a turn's work steps in order, the text after the last one, and its produced files."""

    def __init__(self) -> None:
        self.t0 = time.monotonic()
        self.steps: list[dict[str, Any]] = []
        self.segment: list[str] = []
        self.files: list[dict[str, Any]] = []

    def tool(self, ms: int) -> None:
        if self.segment:  # the text so far was work narration, not the result
            self.steps.append({"kind": "text", "text": "".join(self.segment)})
            self.segment = []
        self.steps.append({"kind": "tool", "ms": ms})

    def record(self) -> dict[str, Any]:
        ms = int((time.monotonic() - self.t0) * 1000)
        return {"work": self.steps, "result": "".join(self.segment), "files": self.files, "worked_ms": ms}


class _Out:
    """#13419 AC3: the stream's writes; the first failed write marks the client gone and ends every later write.

    It never raises, so a write can never skip the store that follows a
    finished ask (the owner ruling: the ask finishes when the browser leaves).
    """

    def __init__(self, handler: Any) -> None:
        self._handler = handler
        self.gone = False

    def _send_event(self, event: str, data: dict[str, Any]) -> None:
        if self.gone:
            return
        try:
            self._handler._send_event(event, data)
        except OSError:  # #13419: any socket failure (abort, timeout), not only a broken pipe
            self.gone = True


_END = object()  # #14098: the worker's last item on the step queue


def _ask_with_keepalive(out: _Out, period: float, ask: Callable[[], Any],
                        steps: Optional["queue.Queue[Any]"] = None,
                        on_step: Callable[[Any], None] = lambda _item: None) -> Any:
    """#13419 AC1: ``ask()`` on a worker thread; one ``keepalive`` event ``{}`` per ``period`` while it runs.

    Answers ``ask``'s result, or raises its exception, on the calling thread.
    Returns only once the ask has ended, so the caller stores after it.
    #14098: with ``steps``, each item the ask puts there goes to ``on_step`` on this thread, in order,
    and a ``keepalive`` goes out only after a ``period`` with none; every write stays on this thread.
    """
    result: dict[str, Any] = {}
    finished = threading.Event()

    def run() -> None:
        try:
            result["reply"] = ask()
        except BaseException as e:  # noqa: BLE001 - re-raised on the stream's thread
            result["error"] = e
        finally:
            finished.set()
            if steps is not None:
                steps.put(_END)

    threading.Thread(target=run, name="ta-chat-ask", daemon=True).start()
    if steps is None:
        while not finished.wait(period):
            out._send_event("keepalive", {})
    else:
        while True:
            try:
                item = steps.get(timeout=period)
            except queue.Empty:
                out._send_event("keepalive", {})
                continue
            if item is _END:
                break
            on_step(item)
    if "error" in result:
        raise result["error"]
    return result["reply"]


def emit_architect(handler: Any, assistant: Any, turn_id: str) -> None:
    """Stream a direct inbox reply only as text, never as a request, action or tool result."""
    import architect_chat

    out, work = _Out(handler), Work()
    try:
        text, mid = _ask_with_keepalive(out, KEEPALIVE_SECS, lambda: architect_chat.relay(assistant, turn_id))
    except (BackendError, ThreadError) as exc:
        error = str(exc) if isinstance(exc, BackendError) else "Could not save the delivery receipt. Check before resending."
        _try_store(assistant, turn_id, "", None, state="failed", error=error, **work.record())
        out._send_event("failure", {"error": error})
    else:
        assistant.set_reply(turn_id, text, None)
        work.segment.append(text)
        saved = _try_store(assistant, turn_id, text, None, architect_receipt=mid,
                           architect_thread=assistant.thread_of(turn_id), **work.record())
        out._send_event("chunk", {"text": text})
        _settle(out, *saved)
    out._send_event("done", {})


def emit_live(handler: Any, assistant: Any, turn_id: str, backend: ConsoleBackend) -> None:
    """One console ask; its final answer as one chunk, or one failure event.

    The reply is stored on ``assistant`` before the stream is written, so
    it lands in that assistant's thread even if the page has moved on.
    #13419: a ``keepalive`` event ``{}`` goes out every ``KEEPALIVE_SECS``
    (``server.keepalive_secs`` when set) while the ask runs; a closed client
    stops the writes, never the ask or its store.
    """
    work = Work()
    out = _Out(handler)
    # Only the requesting stream gets lifecycle metadata. A console ask
    # does not prove a model or tool ran.
    progress = getattr(handler, "headers", {}).get("X-TA-Progress") == "1"

    period = getattr(handler.server, "keepalive_secs", KEEPALIVE_SECS)
    # #14098: the console's model and tool steps, only for a stream that asked.
    steps, live = (queue.Queue(), live_steps.LiveSteps()) if progress else (None, None)
    step_args = {"on_activity": steps.put} if steps is not None else {}

    def show(activity: Any) -> None:
        for event, data in live.receive(activity):
            out._send_event(event, data)

    def settle(state: str) -> None:
        for event, data in (live.settle(state) if live else ()):
            out._send_event(event, data)

    try:
        # #12617: the naming request rides on the question; no second model call.
        # #12453: the window's thread id rides as thread_key, so the console keeps one ask thread per window.
        # #13525, #14459: a digest or a shortcut result names its kind; an ordinary ask passes none.
        kind = assistant.kind_of(turn_id)
        forms = kind != ASK_KIND_SHORTCUT  # #14459: a result turn may ask for nothing
        extra = {"kind": kind} if kind is not None else {}
        tid = assistant.thread_of(turn_id)
        if tid and kind is None and (ratings := assistant.threads.ratings(tid)):
            extra["reply_feedback"] = ratings
        if assistant.spoken_of(turn_id):  # #14811: the daemon refuses it as an approval
            extra["spoken"] = True
        elif assistant.typed_of(turn_id):  # #14811: only a typed yes skips Touch ID
            extra["turn_input"] = "typed"
        if progress:
            out._send_event("progress", {"state": "dispatched"})
        # #14330: the turn's files, where the ask daemon reads them, until the ask ends.
        with ask_attachments.staged(handler.server, assistant, tid, assistant.attachments_of(turn_id)) as names:
            if names:
                extra["attachments"] = names
            reply = _ask_with_keepalive(out, period, lambda: backend.ask(
                thread_names.ask_text(assistant.text_of(turn_id), shortcuts=kind is None, forms=forms), instance=assistant.id, key=turn_id,
                thread_key=assistant.thread_of(turn_id), thread=assistant.thread_of(turn_id), **extra, **step_args),
                steps, show)
    except Cancelled:  # #12453 I7: the console connection was closed by the turn's cancel
        settle("ended")  # #14098: a stopped turn leaves no step running; the step itself did not report a failure
        # #12453 I7: a failed `interrupted` save is sent as a failure event, never dropped.
        _settle(out, *_try_store(assistant, turn_id, "", None, state="interrupted", **work.record()))
    except BackendError as e:
        settle("ended")  # #14098: a failed or lost console ask leaves no step running
        _, lost = _try_store(assistant, turn_id, "", None, state="failed", error=str(e), **work.record())
        # #12453 Part F: a failed `failed` save rides on the one failure event; stderr alone hides it.
        failure = {"error": f"{e}; {lost}" if lost else str(e)}
        # #14811: a fixed code for a daemon too old for the spoken marker; clients do not parse the text.
        if (assistant.spoken_of(turn_id) and isinstance(e, ConsoleStatus)
                and e.status == 502 and e.kind == "protocol_mismatch"):
            failure["code"] = "spoken_marker_unsupported"
        out._send_event("failure", failure)
    else:
        # #12617: the name line is never shown. #12453: a Pending action block is left as stored.
        settle("done")  # #14098: the answer ends any step the console left open
        if progress:
            out._send_event("progress", {"state": "reply_received"})
        text, found, name = pending_action.process(reply)
        assistant.set_reply(turn_id, text, found)
        work.segment.append(text)
        # #12832 Dc4: the files the ask saved for this thread join the turn.
        work.files.extend(turn_files.ask_saved(handler.server.assistants_dir, assistant, assistant.thread_of(turn_id), reply.files))
        # #12453 Part F: a closing ta-request fence is recorded on the turn; the text is stored as is.
        renamed, lost = _try_store(assistant, turn_id, text, name, viz=found,
                                   reply_key=reply_key(assistant.text_of(turn_id), thread_names.split_name(reply)[0]),
                                   **owner_requests.finished(text, shortcuts=kind is None, forms=forms),  # #14459
                                   **work.record())  # before any reply byte
        if progress and not lost and assistant.thread_of(turn_id) is not None:
            out._send_event("progress", {"state": "saved"})
        out._send_event("chunk", {"text": text})
        if found:  # after the text, never before it
            out._send_event("viz", found)
        drafts = getattr(reply, "drafts", None)
        if drafts:  # #13525: display only; never stored, sent or proposed
            out._send_event("drafts", {"drafts": drafts})
        _settle(out, renamed, lost)
        if getattr(reply, "owner", None) is False:  # #13193: only the console's own false, never a guess
            out._send_event("no_write_tools", {})
    out._send_event("done", {})


def emit_script(handler: Any, assistant: Any, turn_id: str) -> None:
    """Play the mock script: chunks through the name filter, tool content to the ledger only."""
    srv = handler.server
    sent: list[str] = []
    shown: Optional[dict[str, Any]] = None
    names = thread_names.NameFilter()  # #12617: holds back a partial name line between chunks
    script = mock_stream.script_for(assistant.id, assistant.script or (), assistant.text_of(turn_id))
    stored = False
    work = Work()  # #12615
    tid = assistant.thread_of(turn_id)
    gate = pending_action.PendingGate()

    def send(text: str) -> None:
        if text:
            handler._send_event("chunk", {"text": text})
            sent.append(text)
            work.segment.append(text)

    def show_head(text: str) -> None:
        nonlocal shown
        text, found = viz.extract(text)
        if found is not None and isinstance(found.get("text"), str):  # #12453: a table takeaway drops the name line too
            found = {**found, "text": thread_names.split_name(found["text"])[0]}
        shown = shown or found
        send(names.feed(text))

    def show_block(text: str) -> None:
        blocks.append(text)
        if not gate_open:  # the first block text: show the held head text, keep a blank line before the block
            gate_open.append(True)
            send(names.flush())  # #13196: a name line before the block is not the reply's last line
            done = "".join(sent)
            head_shown.append(done)
            if done.strip():
                send("\n" * max(0, 2 - (len(done) - len(done.rstrip("\n")))))
        send(names.feed(text))  # #13196: the block's final name line names the thread; the rest stays as stored

    gate_open: list[bool] = []
    head_shown: list[str] = []  # #13196: the block's name line is judged with the head's fences
    blocks: list[str] = []
    try:
        for seq, step in enumerate(script):
            time.sleep(srv.delay)
            if isinstance(step, mock_stream.Text):
                head, block = gate.feed(step.text)  # #12453: a Pending action block is left as stored
                show_head(head)
                if block:
                    show_block(block)
                continue
            # Tool content goes to the ledger only; the browser gets a marker.
            base = {"turn_id": turn_id, "assistant": assistant.id, "seq": seq, "tool": step.name}
            srv.ledger.record({**base, "phase": "call", "args": step.args, "ts": time.time()})
            handler._send_event("tool", {"state": "running"})
            started = time.monotonic()
            time.sleep(srv.delay * 2)
            srv.ledger.record({**base, "phase": "result", "result": step.result, "ts": time.time()})
            handler._send_event("tool", {"state": "done"})
            work.tool(int((time.monotonic() - started) * 1000))
            if step.produces and tid:  # #12615: the file is stored with the thread, then linked
                work.files.append(turn_files.save_produced(assistant, tid, *step.produces))
                handler._send_event("file", work.files[-1])
        show_head(gate.finish())  # a held partial line that never became a header
        tail, name = names.finish()
        send(tail)
        if shown and blocks and "text" in shown:  # a table viz redraws the reply from its takeaway
            kept = pending_action.split_block_name("".join(blocks), "".join(head_shown))[0]
            shown = {**shown, "text": pending_action.attach(shown["text"], kept)}
        if shown:
            handler._send_event("viz", shown)
        stored = True
        reply = "".join(sent)  # #12453 Part F: only a turn that finished done can hold a request
        _settle(handler, *_try_store(assistant, turn_id, reply, name, viz=shown,
                                     **owner_requests.finished(reply, shortcuts=assistant.kind_of(turn_id) is None,
                                                              forms=assistant.kind_of(turn_id) != ASK_KIND_SHORTCUT),
                                     **work.record()))
        handler._send_event("done", {})
    finally:
        # The reply is the conversational text only: what clips may quote.
        assistant.set_reply(turn_id, "".join(sent), shown)
        if not stored:  # the browser left mid-turn: the thread keeps what was shown
            _try_store(assistant, turn_id, "".join(sent), names.name, state="interrupted", viz=shown, **work.record())
