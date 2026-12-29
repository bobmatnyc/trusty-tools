"""Routes behind the chat page's drawer: brief links and delegated tasks.

Why: the fifth iteration of MB1796 (#12453) adds a drawer between the history
and the composer. It lists the selected assistant's briefs as links that open
the stored brief, and the tasks that assistant delegated to a harness, taken
from a real source only. ``server.py`` sits at its size cap, so these routes
live here.
What: ``serve_page`` answers ``GET /assistants/<id>/briefs/<brief id>``, a
same-origin HTML page showing one stored brief of that assistant (escaped
text, Foundry styles). ``serve_api`` answers, for an already resolved
assistant, ``GET /api/briefs`` (``{"briefs": [{id, title, source, url}]}``,
newest first), ``GET /api/briefs/<id>`` (the brief), ``GET /api/tasks`` and
``GET /api/plans`` (#12865, ``plans_state``). ``serve_post`` answers
``POST /api/plans``, the schedule confirm card's create (#13112, ``plan_body``).
``scheduled_turns`` gives the thread view the scheduled runs of the plans a thread's card made (#13112).
``tasks_state`` asks the console's handoffs route in console mode and passes
a well-formed 200 answer through (``"source": "console"``). When the route does
not answer 200 and an assistants dir is set, it reads that assistant's
``handoffs.jsonl`` read-only (``handoff_ledger``, ``"source": "ledger"``).
Anything else is ``{"state": "unavailable", "reason": ...}``. Mock mode is
always unavailable: no task is invented.
Test: ``test_drawer.py``, ``test_ledger.py``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import html
import os
import re
from http import HTTPStatus
from pathlib import Path
from typing import Any, Optional

import design_assets
import handoff_ledger
from console_backend import ARCHITECT_ORIGIN, BackendError, ConsoleBackend, ConsoleStatus
from workspace import WorkspaceError

BRIEF_ID = r"brief_[0-9a-f]{16}"
PAGE_RE = re.compile(rf"^/assistants/([A-Za-z0-9_-]{{1,64}})/briefs/({BRIEF_ID})$")
BRIEF_RE = re.compile(rf"^/api/briefs/({BRIEF_ID})$")
MOCK_REASON = "mock stream (tests only): no handoff ledger"
TASK_FIELDS = ("key", "harness", "at", "outcome", "title")
MAX_TASKS = 200
MAX_TITLE = 60
MAX_REASON = 200
PLAN_FIELDS = ("id", "title", "cadence", "tz", "state")  # #12865: next_run_local is a string or null
MAX_PLANS = 200
PLAN_BODY_KEYS = ("instruction", "rule", "title", "tz", "check", "origin_thread")  # #13112: the card's create body, never `monitor`
ORIGIN_THREAD_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}$")  # #13112: as `ta plan add --origin-thread` checks it
# #14492: the receipts `ta` adds under a reply whose message went, now or in an earlier turn
# (`ask/architect_messages.rs` `SENT_MARK`, `EARLIER_MARK`)
SENT_MARKS = ("Sent to the Architect (id ", "Nothing was sent now; this message already went earlier (id ")
SCHEDULED_TURNS = 200  # #13112: the console's own cap on one turns read (`MAX_TURN_LIMIT`)
OUTCOMES = ("pending", "dispatched", "failed", "outcome_unknown")  # the page shows any other as "status unavailable"


def brief_url(aid: str, brief_id: str) -> str:
    return f"/assistants/{aid}/briefs/{brief_id}"


def _unavailable(reason: str) -> dict[str, Any]:
    return {"state": "unavailable", "reason": reason[:MAX_REASON]}


def _count(n: Any) -> bool:
    return isinstance(n, int) and not isinstance(n, bool) and n >= 0


def env_assistants_dir() -> Optional[Path]:
    """``$TA_ASSISTANTS_DIR`` when set and non-blank, as ``ta`` reads it; else None (no fallback)."""
    raw = os.environ.get("TA_ASSISTANTS_DIR", "").strip()
    return Path(raw) if raw else None


def ledger_tasks(assistants_dir: Path, aid: str) -> dict[str, Any]:
    """The delegated-tasks answer read from ``aid``'s own handoff ledger, never written.

    Why: the console route exists only in PR #12556; a stack without it still
    has the ledger ``ta handoff`` writes (MB1796, #12453).
    What: no ``<dir>/<aid>`` home is unavailable (a wrong dir must not read as
    "no tasks"); a home with no ledger file is unavailable ("no handoff ledger", as the route), an existing empty one a verified empty list; only
    unreadable lines is ``incomplete``; otherwise ``ok`` with at most
    ``MAX_TASKS`` newest tasks, ``truncated`` when the byte window or the cap
    cut any. Every answer from the ledger says ``"source": "ledger"``.
    Test: ``test_ledger.LedgerFallbackTests``.
    """
    if not (assistants_dir / aid).is_dir():
        return _unavailable("no assistant home in the configured assistants dir")
    try:
        read = handoff_ledger.read_ledger(handoff_ledger.ledger_path(assistants_dir, aid))
    except OSError as e:
        return _unavailable(f"handoff ledger unreadable: {e.strerror or e}")
    if read is None:  # as the #12556 route: no ledger file is unavailable, not "no tasks"
        return {**_unavailable("no handoff ledger"), "source": "ledger"}
    if not read["tasks"] and read["skipped"]:
        return {"state": "incomplete", "source": "ledger", "reason": "no readable handoff records",
                "skipped": read["skipped"], "truncated": read["truncated"]}
    tasks = read["tasks"]
    return {"state": "ok", "source": "ledger", "tasks": tasks[:MAX_TASKS], "skipped": read["skipped"],
            "truncated": read["truncated"] or len(tasks) > MAX_TASKS}


def tasks_state(backend: Optional[ConsoleBackend], aid: str, assistants_dir: Optional[Path] = None) -> dict[str, Any]:
    """The delegated-tasks answer for assistant ``aid``.

    Why: the panel must tell "no source" apart from "verified empty"; an
    empty list is shown only when a real source says so (MB1796).
    What: mock mode (``backend`` None) is unavailable. Console mode calls
    ``GET /api/console/assistants/<aid>/handoffs`` through the pinned
    loopback connection with the console Origin header. A body of the shape
    ``{"state": "unavailable", "reason"}``, ``{"state": "incomplete", "skipped",
    "reason"?}`` (only unreadable ledger lines) or ``{"state": "ok", "tasks":
    [...], "skipped"?}`` passes through, each task cut to its five string fields
    and the title to 60 characters. The outcome passes as given; the page shows
    only the four dispatch states and "status unavailable" for any other. A 404, a refused connection, a non-JSON body
    or any other shape is unavailable with a short cause. A passed-through
    answer carries ``"source": "console"``. When the console does not answer
    200 (an error status or no connection) and ``assistants_dir`` is set, the
    answer is ``ledger_tasks`` instead: the console route always wins when it
    answers 200.
    Test: ``test_drawer.ConsoleTasksTests``, ``test_drawer.TasksTests``,
    ``test_ledger.LedgerFallbackTests.test_console_route_answering_200_takes_precedence``.
    """
    if backend is None:
        return _unavailable(MOCK_REASON)
    try:
        body = backend.handoffs(aid)
    except BackendError as e:
        if assistants_dir is not None:
            return ledger_tasks(assistants_dir, aid)
        if " HTTP 404" in str(e):
            return _unavailable("console has no handoffs route")
        return _unavailable(f"console handoffs: {e}")
    if body.get("state") == "unavailable" and isinstance(body.get("reason"), str):
        return {**_unavailable(body["reason"]), "source": "console"}
    if body.get("state") == "incomplete" and _count(body.get("skipped")):
        reason = body.get("reason")
        return {"state": "incomplete", "source": "console", "skipped": body["skipped"],
                "reason": reason[:MAX_REASON] if isinstance(reason, str) else ""}
    tasks = body.get("tasks")
    if body.get("state") != "ok" or not isinstance(tasks, list) or len(tasks) > MAX_TASKS:
        return _unavailable("console handoffs: unexpected body")
    out = []
    for t in tasks:
        if not isinstance(t, dict) or not all(isinstance(t.get(k), str) for k in TASK_FIELDS):
            return _unavailable("console handoffs: a task is not {key, harness, at, outcome, title}")
        out.append({k: t[k][:MAX_TITLE] if k == "title" else t[k] for k in TASK_FIELDS})
    answer: dict[str, Any] = {"state": "ok", "source": "console", "tasks": out}
    if _count(body.get("skipped")):
        answer["skipped"] = body["skipped"]
    return answer


def plans_state(backend: Optional[ConsoleBackend], aid: str) -> dict[str, Any]:
    """The scheduled-plans answer for assistant ``aid`` (#12865).

    Why: the drawer lists the assistant's plans from a real source only. ``ta``
    owns the plan store and computes each next run and cadence, so the console
    route, which runs ``ta plan list``, is the one source; there is no file fallback.
    What: mock mode (``backend`` None) is unavailable. Console mode calls
    ``GET /api/console/assistants/<aid>/plans``. A ``{"plans": [...]}`` body of at
    most ``MAX_PLANS`` plans, each with the ``PLAN_FIELDS`` strings and a string or
    null ``next_run_local``, is ``{"state": "ok", "source": "console", "plans"}``
    with those six fields and the title cut to 60, plus ``instruction``,
    ``last_slot`` and ``origin_thread`` (strings) and ``rule`` and a routine check's ``check`` (#12800; objects) when
    the plan has them, for the schedule card's duplicate check and the thread
    view's scheduled turns (#13112). An error status (the console's
    503 when it finds no ``ta``), a refused connection or any other shape is
    unavailable with a short cause.
    Test: ``test_drawer.ConsolePlansTests``, ``test_drawer.TasksTests.test_mock_mode_plans_are_unavailable``.
    """
    if backend is None:
        return _unavailable("mock stream (tests only): no plan store")
    try:
        body = backend.plans(aid)
    except BackendError as e:
        return _unavailable(f"console plans: {e}")
    plans = body.get("plans") if isinstance(body, dict) else None
    if not isinstance(plans, list) or len(plans) > MAX_PLANS:
        return _unavailable("console plans: unexpected body")
    out = []
    for p in plans:
        if not isinstance(p, dict) or not all(isinstance(p.get(k), str) for k in PLAN_FIELDS):
            return _unavailable("console plans: a plan is not {id, title, cadence, tz, state}")
        local = p.get("next_run_local")
        if local is not None and not isinstance(local, str):
            return _unavailable("console plans: next_run_local is not a string or null")
        row = {k: p[k][:MAX_TITLE] if k == "title" else p[k] for k in PLAN_FIELDS}
        # See #13112: the schedule card matches a plan by instruction and rule and names its last run;
        # the thread view links a plan to its thread. Uncut, when well-formed.
        match = {k: p[k] for k, kind in (("instruction", str), ("rule", dict), ("check", dict), ("last_slot", str), ("origin_thread", str))
                 if isinstance(p.get(k), kind)}
        out.append({**row, "next_run_local": local, **match})
    return {"state": "ok", "source": "console", "plans": out}


def plan_body(body: Any) -> dict[str, Any]:
    """The create body the page's confirm card may send, or ``ValueError`` (#13112).

    Why: the card creates a plan only from the owner's click, with the zone
    it shows (#14325); the proxy passes nothing else to the console.
    What: a JSON object with only ``PLAN_BODY_KEYS``: a non-blank ``instruction``,
    a ``rule`` object (the console and ``ta`` validate its fields), a non-blank
    ``tz``, an optional string ``title``, an optional ``check`` object (#12800; the
    console and ``ta`` validate it) and an optional ``origin_thread``, the
    card's thread id (1 to 64 of ``[A-Za-z0-9_-]``). Returns those keys, nothing added.
    Test: ``test_plan_create.PlanCreateTests``.
    """
    if not isinstance(body, dict):
        raise ValueError("expected a JSON object")
    extra = sorted(set(body) - set(PLAN_BODY_KEYS))
    if extra:
        raise ValueError(f"unexpected field {extra[0]!r}: expected instruction, rule, title, tz, check")
    if not isinstance(body.get("instruction"), str) or not body["instruction"].strip():
        raise ValueError("instruction must be non-blank text")
    if not isinstance(body.get("rule"), dict):
        raise ValueError("rule must be an object")
    if not isinstance(body.get("tz"), str) or not body["tz"].strip():
        raise ValueError("tz must name a time zone")
    if "title" in body and not isinstance(body["title"], str):
        raise ValueError("title must be text")
    if "check" in body and not isinstance(body["check"], dict):  # #12800: null would be a plan with tools
        raise ValueError("check must be an object")
    if "origin_thread" in body and not (isinstance(body["origin_thread"], str) and ORIGIN_THREAD_RE.match(body["origin_thread"])):
        raise ValueError("origin_thread must be a thread id: 1 to 64 of A-Z a-z 0-9 _ -")
    return {k: body[k] for k in PLAN_BODY_KEYS if k in body}


def scheduled_turns(backend: Optional[ConsoleBackend], aid: str, tid: str,
                    asked_architect: bool = False) -> list[dict[str, Any]]:
    """The finished scheduled runs of the plans thread ``tid`` asked for (#13112), oldest first.

    Why: the owner asked to see a scheduled result in the thread whose card made
    the plan. The plan records its ``origin_thread`` and the console names each
    scheduled turn's ``plan``, so the link is an id, never a time.
    What: mock mode is empty. One plan read (``plans_state``) gives the ids of the
    plans whose ``origin_thread`` is ``tid``; with any, one console turns read keeps
    the turns with ``origin`` ``scheduled`` whose ``plan`` is one of them, as
    ``{at, answer, plan}``, plus ``check`` for a routine check (#12800). Any console failure is an empty list (fail closed, no
    error). Nothing is written to the thread store.
    #14492: with ``asked_architect`` the answers of the Architect to this thread are in
    the list too, as ``{at, answer, architect: true}``, by the console's ``thread_key``.
    Test: ``test_scheduled_thread.ScheduledTurnsTests``.
    """
    if backend is None:
        return []
    try:
        plans = plans_state(backend, aid)
        mine = {p["id"] for p in plans.get("plans", []) if p.get("origin_thread") == tid}
        turns = backend.turns(limit=SCHEDULED_TURNS, instance=aid) if mine or asked_architect else []
    except (BackendError, OSError, ValueError):
        return []
    out: list[dict[str, Any]] = []
    for t in turns:
        if t.get("origin") == "scheduled" and t.get("plan") in mine:
            out.append({"at": t["at"], "answer": t["answer"], "plan": t["plan"],
                        **({"check": t["check"]} if "check" in t else {})})
        elif t.get("origin") == ARCHITECT_ORIGIN and t.get("thread_key") == tid:  # #14492
            out.append({"at": t["at"], "answer": t["answer"], "architect": True})
    return out


def asked_architect(turns: list[dict[str, Any]]) -> bool:
    """Whether a stored reply carries the receipt of a message to the Architect (#14492).

    Why: without one the thread can have no answer, so its read costs no console call.
    """
    return any(mark in str(t.get("reply") or "") for t in turns for mark in SENT_MARKS)


def serve_post(handler: Any, assistant: Any, path: str) -> bool:
    """``POST /api/plans``: one plan through the console's create route (#13112); False for another path.

    What: ``plan_body`` checks the body (400 with its reason). Mock mode answers
    503. A console answer outside 2xx keeps a 4xx status and the console's own
    ``error`` text (a 400 is ``ta``'s message); anything else is 502. Success is
    201 with the console's ``{"plan"}``. ``server.do_POST`` checks ``Origin`` first.
    Test: ``test_plan_create.PlanCreateTests``.
    """
    if path != "/api/plans":
        return False
    raw = handler._read_json()
    try:
        body = plan_body(raw)
    except ValueError as e:
        handler._json(HTTPStatus.BAD_REQUEST, {"error": str(e)})
        return True
    backend = handler.server.backend
    if backend is None:
        handler._json(HTTPStatus.SERVICE_UNAVAILABLE, {"error": "mock stream (tests only): no plan store"})
        return True
    try:
        created = backend.create_plan(body, assistant.id)
    except ConsoleStatus as e:
        status = e.status if 400 <= e.status < 500 else HTTPStatus.BAD_GATEWAY
        handler._json(status, {"error": e.error or str(e)})
    except BackendError as e:
        handler._json(HTTPStatus.BAD_GATEWAY, {"error": str(e)})
    else:
        handler._json(HTTPStatus.CREATED, created)
    return True


def serve_api(handler: Any, assistant: Any, path: str) -> bool:
    """Answer a drawer route for ``assistant``; False when ``path`` is not one."""
    ws = assistant.workspace
    if path == "/api/briefs":
        listed = [{**b, "url": brief_url(assistant.id, b["id"])} for b in ws.briefs()]
        handler._json(HTTPStatus.OK, {"briefs": listed})
    elif path == "/api/tasks":
        handler._json(HTTPStatus.OK, tasks_state(handler.server.backend, assistant.id, handler.server.assistants_dir))
    elif path == "/api/plans":
        handler._json(HTTPStatus.OK, plans_state(handler.server.backend, assistant.id))
    elif BRIEF_RE.match(path):
        try:
            handler._json(HTTPStatus.OK, ws.brief(BRIEF_RE.match(path).group(1)))
        except WorkspaceError as e:
            handler._json(e.status, {"error": str(e)})
    else:
        return False
    return True


PAGE = """<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title} · brief (prototype)</title>
<link rel="icon" href="/design/favicon.svg" type="image/svg+xml">
<link rel="stylesheet" href="/design/tokens.css">
<link rel="stylesheet" href="/design/foundry.css">
<script>document.documentElement.dataset.theme = matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";</script>
<style>
body {{ background: var(--trusty-content-bg); color: var(--trusty-text-primary); font-family: var(--trusty-font); margin: 0; padding: var(--trusty-space-4); }}
main {{ max-width: 820px; margin: 0 auto; }}
pre {{ white-space: pre-wrap; overflow-wrap: anywhere; font-family: var(--trusty-mono); font-size: 13px; }}
.mono {{ font-family: var(--trusty-mono); font-size: var(--trusty-fs-xs); color: var(--trusty-text-muted); }}
</style></head>
<body><main>
<p class="mono">brief · {assistant} · from {source} · assembled by a fixed template</p>
<h1 class="display">{title}</h1>
<pre>{body}</pre>
</main></body></html>
"""


def serve_page(handler: Any) -> bool:
    """Answer ``GET /assistants/<id>/briefs/<brief id>``; False when the path is another one.

    An unknown or non-allowlisted assistant, or a brief of another assistant,
    answers 404: the lookup only reads that assistant's own workspace.
    """
    m = PAGE_RE.match(handler.path)
    if m is None:
        return False
    assistant = handler.server.assistant(m.group(1))
    try:
        if assistant is None:
            raise WorkspaceError(HTTPStatus.NOT_FOUND, "unknown assistant")
        brief = assistant.workspace.brief(m.group(2))
    except WorkspaceError as e:
        handler._json(e.status, {"error": str(e)})
        return True
    esc = {k: html.escape(str(brief[k])) for k in ("title", "source", "body")}
    page = PAGE.format(assistant=html.escape(assistant.id), **esc)
    handler._send_bytes(HTTPStatus.OK, design_assets.versioned_page(page.encode("utf-8")), "text/html; charset=utf-8")
    return True
