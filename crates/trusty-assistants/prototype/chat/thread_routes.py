"""HTTP routes for threads and projects (#12617).

Why: ``server.py`` sits near its size cap; the thread routes, the
``--default-project`` flag and the binding of a turn to its thread live here.
What:

- ``POST <prefix>/chat/turn`` (through ``start_turn``) takes an optional
  ``thread_id``; without one a new ``Unsorted`` thread is made, the
  assistant's default its suggestion (#14797). The answer adds ``thread``,
  the thread's summary.
- ``POST <prefix>/chat/attach?name=..`` with header ``X-Doc-Root: <id>``:
  ``root_name`` turns the document root id of a picked file into the root's
  name (400 when unknown).
- ``GET /api/threads[?assistant=<id>]`` lists every registered assistant's
  threads, newest first, without turns, and ``projects``: one entry per
  document root and per project those threads use (``project_entries``,
  #12453); #14069: no other registry project, so no discovered entry.
- ``GET <prefix>/projects`` answers the projects a thread may be moved to:
  each document root's name, the assistant's default, ``Unsorted`` and every
  project the assistant's threads already use; ``entries`` gives each one's
  formal title and home folder (#12453, ``project_registry.py``).
- ``POST <prefix>/threads/<id>/project`` ``{"project"}`` is the owner's
  choice, one of those projects; it is recorded as ``manual``.
- #14797: ``POST <prefix>/threads/<id>/project/accept`` links the thread's
  suggestion, ``.../dismiss`` drops it for good and ``.../unlink`` moves the
  thread back to ``Unsorted`` (``ThreadStore.project_action``); each answers
  the summary, 409 for accept or dismiss without a suggestion.
- ``POST <prefix>/threads/<id>/delete`` retires the thread (``ThreadStore.delete``):
  ``{"deleted": <id>}``, or 409 while one of its turns is open (#12453).
- ``POST <prefix>/threads/<id>/name`` ``{"name"}`` is the owner's title
  (``ThreadStore.set_name``), recorded as ``manual``; 400 for a blank,
  multi-line or over-200-character title (#12453).
- ``POST <prefix>/threads`` ``{"parent"?, "from_turn"?, "from_part"?, "origin"?}``
  makes a thread with no project question; with a parent it is a child
  (``origin`` ``branch`` by default, or ``task``). A branch with
  ``from_turn`` holds the parent's turns up to and including that turn:
  ``from_part`` ``reply`` (default) keeps its reply, ``message`` only the
  owner's message (#12616).
- ``GET <prefix>/threads/<id>`` answers the whole thread, turns included,
  from its file, so it opens after a restart of the server or the console;
  its finished turns are known to the assistant again, so clips work (#12616).
  A ``thread-name:`` line a saved text still holds is stripped (``hide_names``).
  #13112: ``scheduled`` lists the finished scheduled runs of the plans this
  thread's schedule card made (``drawer_routes.scheduled_turns``); never stored.
- ``POST <prefix>/chat/cancel/<turn_id>`` (#12453 I7, ``ta tui``'s Ctrl-C):
  a turn never streamed is saved ``interrupted`` and never runs; a running
  live ask has its console connection closed, so the console drops its daemon
  stream. The answer is ``{"turn_id", "state"}``, the state the thread saved,
  or ``cancelling`` when the turn is still ``open`` after ``CANCEL_WAIT``.

Test: ``test_threads.ProjectTests``, ``test_thread_links.LinkTests``, ``test_threads_view.ThreadRouteTests``, ``test_cancel``,
``test_header_projects.ProjectRouteTests``, ``test_name_hidden.StoredLineTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import argparse
import re
import secrets
import time
import urllib.parse
from http import HTTPStatus
from typing import Any, Optional

import architect_chat
import drawer_routes
import pending_action
import project_registry
from app_dirs import check_assistant_id
from threads import UNSORTED, ThreadError, check_project, root_project

DELETE_RE = re.compile(r"^/api/threads/(thr_[0-9a-f]{16})/delete$")
NAME_RE = re.compile(r"^/api/threads/(thr_[0-9a-f]{16})/name$")
FEEDBACK_RE = re.compile(r"^/api/threads/([A-Za-z0-9_]{1,64})/feedback$")
PROJECT_RE = re.compile(r"^/api/threads/([A-Za-z0-9_]{1,64})/project$")
LINK_RE = re.compile(r"^/api/threads/(thr_[0-9a-f]{16})/project/(accept|dismiss|unlink)$")  # #14797
THREAD_PATH_RE = re.compile(r"^/api/threads/([^/]{1,80})$")
CANCEL_RE = re.compile(r"^/api/chat/cancel/([A-Za-z0-9_-]{1,64})$")
CANCEL_WAIT = 2.0  # seconds a cancel waits for the stopped turn to be saved


def add_args(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--default-project", action="append", default=[], metavar="ID=NAME",
                        help="an assistant's default project for its new threads (repeatable)")


def configure(parser: argparse.ArgumentParser, pairs: list[str]) -> dict[str, str]:
    """``--default-project id=name`` pairs as a dict; a malformed pair is a startup error."""
    out: dict[str, str] = {}
    for pair in pairs:
        aid, sep, name = pair.partition("=")
        try:
            if not sep:
                raise ValueError("expected ID=NAME")
            out[check_assistant_id(aid)] = check_project(name)
        except (ValueError, ThreadError) as e:
            parser.error(f"--default-project {pair!r}: {e}")
    return out


def check_state_dir(parser: argparse.ArgumentParser, roots: Any, run_dir: Any) -> None:
    """Refuse a run dir that holds, or sits inside, a document root: threads never go under a root."""
    if roots.contains(run_dir):
        parser.error(f"run dir {run_dir} overlaps a --doc-root; thread state never goes under a document root")


def _defaults(server: Any) -> dict[str, str]:
    return getattr(server, "default_projects", {})


def root_name(server: Any, root_id: Optional[str]) -> Optional[str]:
    """The name of the document root a picked file came from (header ``X-Doc-Root``); None for an upload."""
    if root_id is None:
        return None
    for root in server.doc_roots.describe():
        if root["id"] == root_id:
            return root["name"]
    raise ThreadError(HTTPStatus.BAD_REQUEST, "unknown document root")


TURN_INPUTS = ("typed", "spoken")  # #14811: the values of a turn's ``input`` mark


def turn_input(body: dict[str, Any]) -> Optional[str]:
    """The turn's mark, failing closed (#14811): ``"spoken"`` when ``spoken`` is true or ``input`` says so,
    ``"typed"`` only when ``input`` says typed and nothing says spoken, else None.

    Why: the ask daemon grants an owner chat yes with no Touch ID only on a typed turn.
    Test: ``test_server.SpokenTurnTests.test_the_input_mark_is_echoed_and_spoken_wins``.
    """
    if body.get("spoken") is True or body.get("input") == "spoken":
        return "spoken"
    return "typed" if body.get("input") == "typed" else None

def start_turn(server: Any, assistant: Any, body: dict[str, Any], text: str, atts: list[dict[str, Any]],
               answers: Optional[tuple] = None) -> dict[str, Any]:
    """Bind a new turn to its thread, making the thread when the page names none.

    Why: every turn lands in one persisted thread (#12617).
    What: an unknown ``thread_id`` (404) and a refused root name (400) are
    checked before anything changes; the turn enters the assistant's turn
    table only after its thread file holds it, so a reply is never streamed
    for a turn no thread records. A failed write is a ``ThreadError`` 500.
    #12453 Part F: ``answers`` marks a request answered in the same write
    (``ThreadStore.add_turn``).
    Test: ``test_threads.StreamNameTests.test_the_name_line_never_streams_and_names_the_thread``,
    ``test_threads.SaveFailureTests.test_a_refused_root_makes_no_thread_and_no_turn``,
    ``test_threads.SaveFailureTests.test_a_failed_write_answers_500_and_keeps_memory_unchanged``.
    """
    architect_chat.check_indirect(assistant.id, body.get("kind"))  # #14124: before anything changes
    tid = body.get("thread_id")
    if tid:
        assistant.threads.summary(tid)  # 404 for an unknown thread
    root_project(atts)  # 400 for a root name no project may carry, before a thread is made
    if not tid:
        tid = assistant.threads.create(_defaults(server).get(assistant.id))["id"]
    turn_id = "turn_" + secrets.token_hex(8)
    mark = turn_input(body)  # #14811: stored with the turn, sent with its ask
    spoken = mark == "spoken"
    thread = assistant.threads.add_turn(tid, turn_id, text, atts, answers, spoken=spoken)  # #12453 Part F
    assistant.new_turn(text, atts, turn_id, thread_id=tid, kind=body.get("kind"), spoken=spoken,
                       typed=mark == "typed")  # #13525: checked by the caller
    return {"turn_id": turn_id, "attachments": atts, "thread": thread}


def projects(server: Any, assistant: Any) -> list[str]:
    """The projects the owner may pick for one of ``assistant``'s threads."""
    names = [r["name"] for r in server.doc_roots.describe()]
    default = _defaults(server).get(assistant.id)
    names += ([default] if default else []) + [UNSORTED] + assistant.threads.projects()
    return list(dict.fromkeys(names))


def project_entries(server: Any, names: list[str]) -> list[dict[str, Any]]:
    """#12453: each label's ``{"name", "title", "path"}`` from the read-only registry; #14069: no unjoined registry project."""
    return project_registry.entries(names, server.doc_roots.folders(), getattr(server, "registry_home", None))


def serve_global(handler: Any) -> bool:
    """``GET /api/threads``: every registered assistant's threads; False for any other path."""
    url = urllib.parse.urlsplit(handler.path)
    if url.path != "/api/threads":
        return False
    want = urllib.parse.parse_qs(url.query).get("assistant", [None])[0]
    listed = [a for a in handler.server.assistants.refresh_quiet() if want in (None, a.id)]
    items = [t for a in listed for t in a.threads.summaries()]
    items.sort(key=lambda t: t["updated"], reverse=True)
    names = [r["name"] for r in handler.server.doc_roots.describe()] + [t["project"] for t in items]
    names += [t["suggestion"]["project"] for t in items if t.get("suggestion")]  # #14797: a suggestion's title too
    handler._json(HTTPStatus.OK, {"threads": items, "assistants": [a.id for a in listed],
                                  "projects": project_entries(handler.server, names)})  # #14069: labels only, no discovery
    return True


def serve_get(handler: Any, assistant: Any, path: str) -> bool:
    """A per-assistant thread GET; False when ``path`` is not one."""
    if path == "/api/projects":
        names = projects(handler.server, assistant)
        handler._json(HTTPStatus.OK, {"projects": names, "entries": project_entries(handler.server, names)})  # #12453
        return True
    m = THREAD_PATH_RE.match(path)
    if m is None:
        return False
    try:
        item = open_thread(assistant, m.group(1))
    except ThreadError as e:
        handler._json(e.status, {"error": str(e)})
        return True
    # See #13112: the scheduled runs of the plans this thread's card made; shown, never stored.
    # #14492: and the Architect's answers to a message this thread sent.
    asked = drawer_routes.asked_architect(item["turns"])
    scheduled = drawer_routes.scheduled_turns(handler.server.backend, assistant.id, item["id"], asked)
    handler._json(HTTPStatus.OK, {**item, "scheduled": scheduled})
    return True


def hide_names(turn: dict[str, Any]) -> None:
    """Strip ``thread-name:`` lines from every text of a saved turn the page draws: reply, result, work text, viz takeaway.

    Test: ``test_name_hidden.StoredLineTests``.
    """
    for key in ("reply", "result"):
        if isinstance(turn.get(key), str):
            turn[key] = pending_action.hide_names(turn[key])
    for step in turn.get("work") or []:
        if isinstance(step, dict) and isinstance(step.get("text"), str):
            step["text"] = pending_action.hide_names(step["text"])
    viz = turn.get("viz")
    if isinstance(viz, dict) and isinstance(viz.get("text"), str):
        viz["text"] = pending_action.hide_names(viz["text"])


def open_thread(assistant: Any, tid: str) -> dict[str, Any]:
    """The whole thread; its finished turns re-enter the assistant's turn table (#12616).

    Why: after a restart the in-memory turn table is empty, so a clip from a
    reopened reply would find no turn.
    Test: ``test_threads_view.ThreadRouteTests.test_a_thread_opens_with_its_transcript_after_a_restart``.
    """
    item = assistant.threads.get(tid)
    for t in item["turns"]:
        t.pop("reply_key", None)
        hide_names(t)  # #12453: a stored name line never reaches the page
        if t.get("reply"):
            assistant.new_turn(t["text"], t["attachments"], t["turn_id"], t["reply"], t.get("viz"), thread_id=item["id"])
    return item


def _saved_state(assistant: Any, tid: str, turn_id: str) -> str:
    turns = assistant.threads.get(tid)["turns"]
    return next((t.get("state", "open") for t in turns if t["turn_id"] == turn_id), "open")


def cancel_turn(server: Any, assistant: Any, turn_id: str) -> dict[str, Any]:
    """Stop one turn; its saved state, or ``cancelling`` when it is not saved yet.

    Why: ``ta tui``'s Ctrl-C must stop the ask, not only stop reading it; a
    live ask blocks its stream's thread in one console call (#12453 I7).
    What: an unknown turn is a 404. A turn already saved is left as it is. A
    turn never streamed is claimed, so it never streams, and saved
    ``interrupted``. A streaming turn has its console ask closed
    (``ConsoleBackend.cancel``; a mock turn stops when its stream is closed),
    then the route waits up to ``CANCEL_WAIT`` for the save.
    Test: ``test_cancel.LiveCancelTests``, ``test_cancel.BeforeStartTests``.
    """
    tid = assistant.thread_of(turn_id)
    if tid is None:
        raise ThreadError(HTTPStatus.NOT_FOUND, "unknown turn")
    state = _saved_state(assistant, tid, turn_id)
    if state != "open":
        return {"turn_id": turn_id, "state": state}
    if assistant.claim_turn(turn_id) is None:  # never streamed: it never runs now
        assistant.threads.finish_turn(tid, turn_id, "", None, state="interrupted")
        return {"turn_id": turn_id, "state": "interrupted"}
    if server.backend is not None:  # #13070: the loopback or the owner backend, whichever runs it
        if assistant.kind_of(turn_id) == "architect-direct":
            architect_chat.cancel(turn_id)
        else:
            server.owner_route.cancel(turn_id)
    deadline = time.monotonic() + CANCEL_WAIT
    while state == "open" and time.monotonic() < deadline:
        time.sleep(0.05)
        state = _saved_state(assistant, tid, turn_id)
    return {"turn_id": turn_id, "state": "cancelling" if state == "open" else state}


def serve_post(handler: Any, assistant: Any, path: str) -> bool:
    """A per-assistant thread POST; False when ``path`` is not one. Raises ``ThreadError``."""
    cancel = CANCEL_RE.match(path)
    if cancel:  # #12453 I7
        handler._read_json()
        handler._json(HTTPStatus.OK, cancel_turn(handler.server, assistant, cancel.group(1)))
        return True
    if path == "/api/threads":  # #12616: New thread, Branch from here, or a task's child thread
        body = handler._read_json()
        parent = body.get("parent") or None
        origin = body.get("origin") or ("branch" if parent else "owner")
        default = _defaults(handler.server).get(assistant.id)
        handler._json(HTTPStatus.OK, assistant.threads.create(default, parent, origin, body.get("from_turn"),
                                                              body.get("from_part") or "reply"))  # #12616
        return True
    feedback = FEEDBACK_RE.fullmatch(path)
    if feedback:
        body = handler._read_json()
        if not isinstance(body, dict) or set(body) != {"turn_id", "feedback"}:
            raise ThreadError(400, "Expected a reply and rating")
        receipt = assistant.threads.rate(feedback.group(1), body["turn_id"], body["feedback"])
        handler._json(HTTPStatus.OK, receipt)
        return True
    deletion = DELETE_RE.match(path)
    if deletion:  # #12453: retire a thread
        handler._read_json()
        handler._json(HTTPStatus.OK, assistant.threads.delete(deletion.group(1)))
        return True
    rename = NAME_RE.match(path)
    if rename:  # #12453: the owner's title, kept from then on
        body = handler._read_json()
        handler._json(HTTPStatus.OK, assistant.threads.set_name(rename.group(1), body.get("name")))
        return True
    action = LINK_RE.match(path)
    if action:  # #14797: the owner accepts, dismisses or unlinks; inference never links
        handler._read_json()
        handler._json(HTTPStatus.OK, assistant.threads.project_action(action.group(1), action.group(2)))
        return True
    m = PROJECT_RE.match(path)
    if m is None:
        return False
    body = handler._read_json()
    choice = check_project(body.get("project"))
    if choice not in projects(handler.server, assistant):
        raise ThreadError(HTTPStatus.BAD_REQUEST, "not a project of this assistant")
    handler._json(HTTPStatus.OK, assistant.threads.set_project(m.group(1), choice))  # #12617: manual, kept
    return True
