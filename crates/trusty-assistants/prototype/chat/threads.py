"""Persistent chat threads, their names and their projects (#12617).

Why: one in-memory conversation per assistant lost everything on a restart
of the chat server or of the console. A thread must keep its turns, its
inferred name and its project, and a manual project choice must win over any
later automatic one.
What: ``ThreadStore`` keeps one JSON file per thread in
``<app support>/trusty-assistants/<assistant>/threads/<thread id>.json``,
written atomically (temp file and ``os.replace``) on every change and re-read
at start; a file that does not parse as a thread record (``REQUIRED_KEYS``)
is moved aside to ``.bad``, while a read error propagates. A change is made
on a copy and kept in memory only once its file is written; a failed write
is a ``ThreadError`` 500. Thread ids match
``THREAD_RE`` before they are joined to a path. A thread's name starts as the
start of its first message (``name_source: "first-message"``) and becomes the
model's name once a reply carries one (``"model"``); a title the owner sets
(``"manual"``, ``set_name``) is never replaced by a model name. A new thread
is ``Unsorted``; #14797: the assistant's default and a document root's name
are only suggestions (``thread_links.py``), and the project changes only by
the owner's choice, accept or unlink, each change one ``project_history`` row.
#12453 Part F: a finished turn may hold one ``request`` (``owner_requests.py``);
answering or dismissing it changes the same thread file, and a summary's
``waiting`` counts the open ones. A turn still ``open`` at start is saved
``interrupted`` (``_end_dead_turns``); ``request_state.py`` holds what that
does to a request, and #14459's claims.
Test: ``test_threads.py``, ``test_requests.py``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import contextlib
import copy
import json
import hashlib
import os
import re
import secrets
import sys
import threading
import time
from pathlib import Path
from typing import Any, Iterable, Optional

import request_state
import thread_links
from request_state import ThreadError
from workspace import collapse

THREAD_RE = re.compile(r"^thr_[0-9a-f]{16}$")
UNSORTED = "Unsorted"
MAX_PROJECT = 80
MAX_TITLE_START = 60
MAX_TITLE = 200  # #12453: an owner-set thread title
# #14797: ``suggestion`` is None for a thread without one, a record from before #14797 included.
SUMMARY_KEYS = ("id", "assistant", "name", "name_source", "project", "project_source", "suggestion", "parent",
                "origin", "from_turn", "from_part", "created", "updated")
# #12616: "Branch from here" on the owner's message, or on the assistant's turn (its reply, failed or not).
BRANCH_PARTS = ("message", "reply")
# #12617: a record missing one of these is a bad file; ``updated`` orders the list.
REQUIRED_KEYS = ("name", "name_source", "project", "project_source", "created", "updated")


def check_thread_id(tid: Any) -> str:
    """Return ``tid`` when it is a thread id; it becomes a file name."""
    if not isinstance(tid, str) or not THREAD_RE.match(tid):
        raise ThreadError(404, "unknown thread")
    return tid


def check_project(name: Any) -> str:
    """A project name: one line, 1 to ``MAX_PROJECT`` characters."""
    if not isinstance(name, str) or not name.strip() or len(name) > MAX_PROJECT or any(c < " " for c in name):
        raise ThreadError(400, f"a project is 1 to {MAX_PROJECT} plain characters")
    return name.strip()


def root_project(atts: Iterable[dict[str, Any]]) -> Optional[str]:
    """The project the first root-bearing file names, checked; None when no file has a root."""
    root = next((a["root"] for a in atts if a.get("root")), None)
    return check_project(root) if root else None


def first_words(text: str, atts: Iterable[dict[str, Any]]) -> str:
    """The provisional name: the start of the first message, else its first file's name."""
    words = collapse(text)
    if not words:
        words = next((str(a.get("name", "")) for a in atts), "") or "New thread"
    return words if len(words) <= MAX_TITLE_START else words[: MAX_TITLE_START - 1].rstrip() + "…"


def _parse(stem: str, text: str) -> dict[str, Any]:
    """One thread record from its file text; ``ValueError`` when it is not one."""
    item = json.loads(text)
    if not isinstance(item, dict) or item.get("id") != stem or not THREAD_RE.match(stem):
        raise ValueError("not a thread record")
    if not isinstance(item.get("turns"), list):
        raise ValueError("thread has no turns list")
    missing = [k for k in REQUIRED_KEYS if k not in item]
    if missing:
        raise ValueError(f"thread record lacks {', '.join(missing)}")
    if isinstance(item["updated"], bool) or not isinstance(item["updated"], (int, float)):
        raise ValueError("thread record's updated is not a time")
    return item


def reply_key(question: str, answer: str) -> str:
    return hashlib.sha256((question + "\0" + answer.rstrip()).encode()).hexdigest()


def branch_turns(source: dict[str, Any], from_turn: str, part: str) -> list[dict[str, Any]]:
    """Copies of ``source``'s turns up to and including ``from_turn``; 404 when the thread lacks it.

    Why: a child thread started with "Branch from here" opens with the transcript so far (#12616).
    What: ``part`` ``reply`` keeps the last turn whole, reply and state included (a failed turn
    too); ``message`` keeps only the owner's message and attachments, state ``unanswered``.
    Turn ids are kept, so produced-file links still point at the parent's files. No copy
    holds a ``request`` (#12453 Part F), so one question is answered in one thread only.
    Test: ``test_requests.BranchTests.test_a_branch_copies_no_request``, ``test_threads_view.ThreadRouteTests.test_branch_from_here_copies_the_transcript_up_to_that_message``.
    """
    ids = [t.get("turn_id") for t in source["turns"]]
    if from_turn not in ids:
        raise ThreadError(404, f"turn {from_turn} is not in thread {source['id']}")
    turns = copy.deepcopy(source["turns"][: ids.index(from_turn) + 1])
    for t in turns:  # #12453 Part F: a branch never holds an actionable request; the reply text is kept
        t.pop("request", None)
        t.pop("feedback", None)
    if part == "message":
        last = turns[-1]
        turns[-1] = {"turn_id": last["turn_id"], "text": last.get("text", ""), "attachments": last.get("attachments", []),
                     "at": last.get("at"), "reply": "", "viz": None, "state": "unanswered"}
        if last.get("spoken"):  # #14811
            turns[-1]["spoken"] = True
    return turns


def _turn(item: dict[str, Any], turn_id: Any) -> dict[str, Any]:
    """One turn of ``item``; 404 when the thread does not hold it."""
    turn = next((t for t in item["turns"] if t.get("turn_id") == turn_id), None)
    if turn is None:
        raise ThreadError(404, f"turn {turn_id} is not in thread {item['id']}")
    return turn


class ThreadStore:
    """One assistant's threads, mirrored to one file each."""

    def __init__(self, folder: Path, assistant: str) -> None:
        self.folder = Path(folder)
        self.assistant = assistant
        self._lock = threading.Lock()
        self._items: dict[str, dict[str, Any]] = {}
        for item in self._load():
            self._items[item["id"]] = item

    def _load(self) -> list[dict[str, Any]]:
        if not self.folder.is_dir():
            return []
        out = []
        for path in sorted(self.folder.glob("thr_*.json")):
            raw = path.read_bytes()  # #12617: a read error is not a bad file; it propagates
            try:
                item = _parse(path.stem, raw.decode("utf-8"))
            except ValueError as e:  # JSONDecodeError and UnicodeDecodeError are ValueErrors
                bad = path.with_suffix(".json.bad")
                sys.stderr.write(f"threads: {path} unreadable ({e}); moved to {bad}\n")
                os.replace(path, bad)
                continue
            out.append(self._end_dead_turns(item))
        return out

    def _end_dead_turns(self, item: dict[str, Any]) -> dict[str, Any]:
        """#12453 Part F: at start, a turn saved ``open`` is one no process can finish.

        Why: the turn table is in memory, so after a restart an answer turn
        still ``open`` can never stream, and its request would stay ``answered``.
        What: each such turn becomes ``interrupted`` and its request is
        ``request_state.lost``, as ``finish_turn`` does; the thread is then saved. A
        thread with no ``open`` turn is not rewritten. A failed save is logged
        and the repair is kept in memory only, so the request still shows open.
        Test: ``test_requests.RestartTests``.
        """
        dead = [t for t in item["turns"] if t.get("state") == "open"]
        if not dead:
            return item
        for t in dead:
            t["state"] = "interrupted"
            request_state.lost(item, t["turn_id"])
        try:
            self._save(item)
        except ThreadError as e:
            sys.stderr.write(f"threads: {e}; its dead turns are interrupted in memory only\n")
        return item

    def _save(self, item: dict[str, Any]) -> None:
        """Write one thread atomically, then keep it in memory; the caller holds ``_lock``.

        Why: a turn the file does not hold must not exist in memory either (#12617).
        What: an ``OSError`` becomes ``ThreadError`` 500 and leaves ``_items`` as it was.
        Test: ``test_threads.SaveFailureTests.test_store_keeps_memory_when_the_write_fails``.
        """
        item["updated"] = time.time()
        path = self.folder / f"{check_thread_id(item['id'])}.json"
        tmp = path.with_suffix(".json.tmp")
        try:
            self.folder.mkdir(parents=True, exist_ok=True)
            tmp.write_text(json.dumps(item), encoding="utf-8")
            os.replace(tmp, path)
        except OSError as e:
            with contextlib.suppress(OSError):
                tmp.unlink(missing_ok=True)
            raise ThreadError(500, f"thread {item['id']} not saved: {e}") from e
        self._items[item["id"]] = item

    def _copy(self, tid: Any) -> dict[str, Any]:
        """A deep copy of one thread to change; ``_save`` makes it the stored one."""
        return copy.deepcopy(self._get(tid))

    def _get(self, tid: Any) -> dict[str, Any]:
        found = self._items.get(check_thread_id(tid))
        if found is None:
            raise ThreadError(404, "unknown thread")
        return found

    def create(self, default_project: Optional[str] = None, parent: Optional[str] = None,
               origin: str = "owner", from_turn: Optional[str] = None, from_part: str = "reply") -> dict[str, Any]:
        """A new ``Unsorted`` thread; #14797: the assistant's default is its first suggestion.

        Why: "New thread" and "Branch from here" never ask for a project (#12616, #12617).
        What: ``parent`` must be one of this assistant's threads; it is recorded with ``from_turn``.
        A branch with ``from_turn`` holds the parent's turns up to and including that turn
        (``branch_turns``); with no ``from_turn``, and for any other origin, the thread is empty.
        Test: ``test_threads.ProjectTests.test_new_thread_is_unsorted_and_the_default_is_its_first_suggestion``,
        ``test_threads_view.ThreadRouteTests.test_branch_from_here_copies_the_transcript_up_to_that_message``.
        """
        if origin not in ("owner", "branch", "task"):
            raise ThreadError(400, "origin is owner, branch or task")
        if origin == "branch" and parent is None:  # #12616: "Branch from here" always names its parent
            raise ThreadError(400, "a branch needs its parent thread")
        if from_part not in BRANCH_PARTS:
            raise ThreadError(400, "from_part is message or reply")
        now = time.time()
        item = {
            "id": "thr_" + secrets.token_hex(8), "assistant": self.assistant, "name": "New thread",
            "name_source": "new", "project": UNSORTED, "project_source": "unsorted", "suggestion": None,
            "parent": None, "origin": origin, "from_turn": None, "from_part": None, "created": now, "updated": now,
            "turns": [],
        }
        if default_project:  # #14797: a configured default is suggested, never linked
            thread_links.suggest(item, default_project, "assistant-default")
        with self._lock:
            if parent is not None:
                source = self._get(parent)
                item["parent"], item["from_turn"] = parent, (str(from_turn)[:64] if from_turn else None)
                if origin == "branch" and from_turn:  # #12616: the child holds the transcript up to that message
                    item["turns"] = branch_turns(source, str(from_turn), from_part)
                    item["from_part"] = from_part
                    item["name"], item["name_source"] = source["name"], "branch"
            self._save(item)
            return self._summary(item)

    @staticmethod
    def _summary(item: dict[str, Any]) -> dict[str, Any]:
        # #12453 Part F: ``waiting`` counts open requests; a turn written before Part F has none.
        waiting = sum(1 for t in item["turns"] if (t.get("request") or {}).get("status") == "open")
        return {**{k: item.get(k) for k in SUMMARY_KEYS}, "turn_count": len(item["turns"]), "waiting": waiting}

    def summaries(self) -> list[dict[str, Any]]:
        """Every thread without its turns, newest first."""
        with self._lock:
            items = [self._summary(t) for t in self._items.values()]
        return sorted(items, key=lambda t: t["updated"], reverse=True)

    def summary(self, tid: Any) -> dict[str, Any]:
        with self._lock:
            return self._summary(self._get(tid))

    def get(self, tid: Any) -> dict[str, Any]:
        """The whole thread, turns included (a deep copy)."""
        with self._lock:
            item = json.loads(json.dumps(self._get(tid)))
        item.setdefault("project_history", [])  # #14797: a record without one answers an empty history; the file is unchanged
        for turn in item["turns"]:
            if "request" in turn:
                turn["request"] = request_state.view(turn["request"])  # #14459: no claim token leaves
        return item

    def projects(self) -> list[str]:
        with self._lock:
            return sorted({t["project"] for t in self._items.values()})

    def add_turn(self, tid: Any, turn_id: str, text: str, atts: list[dict[str, Any]],
                 answers: Optional[tuple] = None, spoken: bool = False) -> dict[str, Any]:
        """Record the owner's message; the first one names the thread and a root file suggests its project.

        #12453 Part F: ``answers`` is ``(request turn id, request id, values[, token])``,
        applied by ``request_state.take`` in the same write that records this turn,
        so either both are kept or neither is.
        Test: ``test_threads.StreamNameTests.test_first_message_names_the_thread_until_a_model_name``,
        ``test_threads.ProjectTests.test_first_root_file_suggests_the_project``,
        ``test_requests.AnswerRouteTests.test_an_answer_posts_one_owner_turn_and_marks_the_request``.
        """
        project = root_project(atts)  # #12617: refused before anything changes
        with self._lock:
            item = self._copy(tid)
            if answers is not None:  # #12453 Part F: checked under the lock, so two answers cannot both win
                request_state.take(_turn(item, answers[0]), answers[1], turn_id, *answers[2:])
            if not item["turns"] and item["name_source"] == "new":
                item["name"], item["name_source"] = first_words(text, atts), "first-message"
            if project:  # #14797: inference suggests; it never links
                thread_links.suggest(item, project, "root")
            item["turns"].append({"turn_id": turn_id, "text": text, "attachments": atts, "at": time.time(),
                                  "reply": "", "viz": None, "state": "open"})
            if spoken:  # #14811: a typed turn's record is unchanged
                item["turns"][-1]["spoken"] = True
            self._save(item)
            return self._summary(item)

    def rate(self, tid: str, turn_id: str, rating: str) -> dict[str, str]:
        """Persist a reversible reaction on a finished reply, never as an owner turn."""
        if rating not in ("up", "down", "none") or not isinstance(turn_id, str):
            raise ThreadError(400, "Invalid reply feedback")
        with self._lock:
            item = self._copy(tid)
            turn = _turn(item, turn_id)
            if turn.get("state") != "done" or not turn.get("reply", "").strip():
                raise ThreadError(409, "Wait for the reply to finish")
            if rating != turn.get("feedback", "none"):
                if rating == "none":
                    turn.pop("feedback", None)
                else:
                    turn["feedback"] = rating
                self._save(item)
            return dict(assistant=self.assistant, thread_id=tid, turn_id=turn_id, feedback=rating)

    def ratings(self, tid: str) -> list[tuple[str, bool]]:
        """Only digests of replies in this thread travel with the next model ask."""
        with self._lock:
            result = []
            for t in reversed(self._get(tid)["turns"]):
                if t.get("feedback") in ("up", "down") and t.get("state") == "done":
                    result.append((t.get("reply_key") or reply_key(t["text"], t["reply"]), t["feedback"] == "up"))
                    if len(result) == 8:
                        break
            return result

    def record_architect_receipt(self, tid: str, turn_id: str, mid: str) -> None:
        """Keep the delivery receipt across disconnects and restarts, scoped to its original thread."""
        with self._lock:
            item = self._copy(tid)
            _turn(item, turn_id).update(architect_receipt=mid, architect_thread=tid)
            self._save(item)

    def finish_turn(self, tid: Any, turn_id: str, reply: str, name: Optional[str],
                    state: str = "done", **extra: Any) -> None:
        """Store a reply and, when it carried one, the model's name; a reply without one keeps the name.

        ``extra`` carries the turn's work record (#12615) and is stored as given.
        A turn id the thread does not hold is a ``ThreadError`` 404, never a quiet no-op (#12617).
        #12453 Part F: an answer turn that ends in any state but ``done`` is ``request_state.lost``.
        Test: ``test_threads.StreamNameTests.test_reply_without_a_name_keeps_the_current_name``,
        ``test_threads.SaveFailureTests.test_finishing_an_unknown_turn_is_an_error``,
        ``test_requests.LiveAnswerTests.test_a_failed_answer_turn_reopens_the_request``.
        """
        with self._lock:
            item = self._copy(tid)
            turn = _turn(item, turn_id)
            turn.update(reply=reply, state=state, **extra)
            if name and item.get("name_source") != "manual":  # #12453: the owner's title is kept
                item["name"], item["name_source"] = name, "model"
            # #12453 Part F: any state but done means the assistant never read the answer
            (request_state.read if state == "done" else request_state.lost)(item, turn_id)
            self._save(item)

    def dismiss_request(self, tid: Any, turn_id: Any, request_id: Any) -> dict[str, Any]:
        """#12453 Part F: an ``open`` request becomes ``dismissed``; no turn is posted.

        Test: ``test_requests.DismissTests``.
        """
        with self._lock:
            item = self._copy(tid)
            req = request_state.dismiss(_turn(item, turn_id), request_id)
            self._save(item)
            return {"request": copy.deepcopy(req), "thread": self._summary(item)}

    def claim_request(self, tid: Any, turn_id: Any, request_id: Any, device: Any) -> dict[str, Any]:
        """#14459: ``{"token", "request"}`` for the one device that may run the shortcut."""
        with self._lock:
            item = self._copy(tid)
            turn = _turn(item, turn_id)
            token = request_state.claim(turn, request_id, device)
            self._save(item)
            return {"token": token, "request": request_state.view(copy.deepcopy(turn["request"]))}

    def release_request(self, tid: Any, turn_id: Any, request_id: Any, token: Any, started: Any) -> dict[str, Any]:
        """#14459: give a claim back; ``request_state.release`` holds the rule."""
        with self._lock:
            item = self._copy(tid)
            turn = _turn(item, turn_id)
            request_state.release(turn, request_id, token, started)
            self._save(item)
            return {"request": copy.deepcopy(turn["request"])}

    def delete(self, tid: Any) -> dict[str, str]:
        """#12453: retire one thread; its file is renamed ``.json.deleted``, so a restart never loads it.

        Why: the owner removes a thread from the list for good; a child thread keeps its own copied turns.
        What: a thread with a turn still ``open`` is a 409, a failed rename a 500 that keeps it in memory.
        Test: ``test_threads.ProjectTests.test_deleting_one_thread_preserves_its_fork_and_survives_restart``.
        """
        with self._lock:
            item = self._get(tid)
            if any(t.get("state") == "open" for t in item["turns"]):
                raise ThreadError(409, "Finish or stop the active turn before deleting this thread.")
            path = self.folder / f"{item['id']}.json"
            try:
                os.replace(path, path.with_suffix(".json.deleted"))  # _load reads thr_*.json only
            except OSError as error:
                raise ThreadError(500, "Could not delete the thread") from error
            del self._items[item["id"]]
            return {"deleted": item["id"]}

    def request_of(self, tid: Any, turn_id: Any) -> Optional[dict[str, Any]]:
        """A copy of one turn's request, None when it has none; 404 for an unknown thread or turn."""
        with self._lock:
            turn = _turn(self._get(tid), turn_id)
            return request_state.view(copy.deepcopy(turn.get("request")))

    def set_name(self, tid: Any, name: Any) -> dict[str, Any]:
        """#12453: the owner's title, recorded as ``manual``; a later model name never replaces it.

        What: one printable line of 1 to 200 characters after trimming, else a ``ThreadError`` 400.
        Test: ``test_threads_view.ThreadRouteTests.test_manual_title_survives_reply_and_restart``.
        """
        title = name.strip() if isinstance(name, str) else ""
        if not title or len(title) > MAX_TITLE or not title.isprintable():
            raise ThreadError(400, "Enter a single-line thread title of 1 to 200 characters.")
        with self._lock:
            item = self._copy(tid)
            item["name"], item["name_source"] = title, "manual"
            self._save(item)
            return self._summary(item)

    def set_project(self, tid: Any, project: Any) -> dict[str, Any]:
        """The owner's choice; recorded as ``manual`` and kept from then on, with one history row (#14797).

        Test: ``test_threads.ProjectTests.test_manual_choice_survives_a_later_root_file``,
        ``test_thread_links.LinkTests.test_change_and_unlink_each_add_one_history_row``.
        """
        choice = check_project(project)
        with self._lock:
            item = self._copy(tid)
            thread_links.link(item, choice, "manual", "manual")
            self._save(item)
            return self._summary(item)

    def project_action(self, tid: Any, action: str) -> dict[str, Any]:
        """#14797: the owner's ``accept``, ``dismiss`` or ``unlink`` (``thread_links.act``); its summary.

        Test: ``test_thread_links.LinkTests``.
        """
        with self._lock:
            item = self._copy(tid)
            if thread_links.act(item, action):  # #14797: a no-op unlink leaves the file as it is
                self._save(item)
            return self._summary(item)

