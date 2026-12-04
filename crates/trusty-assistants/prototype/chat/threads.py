"""Persistent chat threads, their names and their projects (#12617).

Why: one in-memory conversation per assistant lost everything on a restart
of the chat server or of the console. A thread must keep its turns, its
inferred name and its project, and a manual project choice must win over any
later automatic one.
What: ``ThreadStore`` keeps one JSON file per thread in
``<app support>/trusty-assistants/<assistant>/threads/<thread id>.json``,
written atomically (temp file and ``os.replace``) on every change and re-read
at start; an unreadable file is moved aside to ``.bad``. Thread ids match
``THREAD_RE`` before they are joined to a path. A thread's name starts as the
start of its first message (``name_source: "first-message"``) and becomes the
model's name once a reply carries one (``"model"``). Its project is set at
creation from the assistant's default or ``Unsorted``, raised to a document
root's name by the first root-bearing file (``"root"``), and set by the owner
(``"manual"``); ``AUTO_RANK`` makes an automatic choice replace only a weaker
automatic one, so a manual choice is never overridden.
Test: ``test_threads.py``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import json
import os
import re
import secrets
import sys
import threading
import time
from pathlib import Path
from typing import Any, Iterable, Optional

from workspace import WorkspaceError, collapse

THREAD_RE = re.compile(r"^thr_[0-9a-f]{16}$")
UNSORTED = "Unsorted"
MAX_PROJECT = 80
MAX_TITLE_START = 60
# #12617: automatic sources by strength; "manual" is not automatic and is never replaced by one.
AUTO_RANK = {"unsorted": 0, "assistant-default": 1, "root": 2}
SUMMARY_KEYS = ("id", "assistant", "name", "name_source", "project", "project_source", "parent", "origin",
                "from_turn", "created", "updated")


class ThreadError(WorkspaceError):
    """A thread request the store refuses; ``status`` is the HTTP code."""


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


def first_words(text: str, atts: Iterable[dict[str, Any]]) -> str:
    """The provisional name: the start of the first message, else its first file's name."""
    words = collapse(text)
    if not words:
        words = next((str(a.get("name", "")) for a in atts), "") or "New thread"
    return words if len(words) <= MAX_TITLE_START else words[: MAX_TITLE_START - 1].rstrip() + "…"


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
            try:
                item = json.loads(path.read_text(encoding="utf-8"))
                if not isinstance(item, dict) or item.get("id") != path.stem or not THREAD_RE.match(path.stem):
                    raise ValueError("not a thread record")
                if not isinstance(item.get("turns"), list):
                    raise ValueError("thread has no turns list")
            except (OSError, ValueError) as e:
                bad = path.with_suffix(".json.bad")
                sys.stderr.write(f"threads: {path} unreadable ({e}); moved to {bad}\n")
                os.replace(path, bad)
                continue
            out.append(item)
        return out

    def _save(self, item: dict[str, Any]) -> None:
        """Write one thread atomically; the caller holds ``_lock``."""
        item["updated"] = time.time()
        self.folder.mkdir(parents=True, exist_ok=True)
        path = self.folder / f"{check_thread_id(item['id'])}.json"
        tmp = path.with_suffix(".json.tmp")
        tmp.write_text(json.dumps(item), encoding="utf-8")
        os.replace(tmp, path)

    def _get(self, tid: Any) -> dict[str, Any]:
        found = self._items.get(check_thread_id(tid))
        if found is None:
            raise ThreadError(404, "unknown thread")
        return found

    def create(self, default_project: Optional[str] = None, parent: Optional[str] = None,
               origin: str = "owner", from_turn: Optional[str] = None) -> dict[str, Any]:
        """A new empty thread, its project chosen with no input: the assistant default, else ``Unsorted``.

        Why: "New thread" and "Branch from here" never ask for a project (#12616, #12617).
        What: ``parent`` must be one of this assistant's threads; it is recorded with ``from_turn``.
        Test: ``test_threads.ProjectTests.test_new_thread_takes_the_assistant_default_else_unsorted``.
        """
        if origin not in ("owner", "branch", "task"):
            raise ThreadError(400, "origin is owner, branch or task")
        if origin == "branch" and parent is None:  # #12616: "Branch from here" always names its parent
            raise ThreadError(400, "a branch needs its parent thread")
        now = time.time()
        item = {
            "id": "thr_" + secrets.token_hex(8), "assistant": self.assistant, "name": "New thread",
            "name_source": "new", "project": default_project or UNSORTED,
            "project_source": "assistant-default" if default_project else "unsorted",
            "parent": None, "origin": origin, "from_turn": None, "created": now, "updated": now, "turns": [],
        }
        with self._lock:
            if parent is not None:
                self._get(parent)
                item["parent"], item["from_turn"] = parent, (str(from_turn)[:64] if from_turn else None)
            self._items[item["id"]] = item
            self._save(item)
            return self._summary(item)

    @staticmethod
    def _summary(item: dict[str, Any]) -> dict[str, Any]:
        return {**{k: item.get(k) for k in SUMMARY_KEYS}, "turn_count": len(item["turns"])}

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
            return json.loads(json.dumps(self._get(tid)))

    def projects(self) -> list[str]:
        with self._lock:
            return sorted({t["project"] for t in self._items.values()})

    def _auto_project(self, item: dict[str, Any], project: str, source: str) -> None:
        """#12617: an automatic choice replaces only a weaker automatic one; never a manual one."""
        current = item.get("project_source")
        if current in AUTO_RANK and AUTO_RANK[source] > AUTO_RANK[current]:
            item["project"], item["project_source"] = project, source

    def add_turn(self, tid: Any, turn_id: str, text: str, atts: list[dict[str, Any]]) -> dict[str, Any]:
        """Record the owner's message; the first one names the thread and a root file sets its project.

        Test: ``test_threads.NameTests.test_first_message_names_the_thread_until_a_model_name``,
        ``test_threads.ProjectTests.test_first_root_file_sets_the_project``.
        """
        with self._lock:
            item = self._get(tid)
            if not item["turns"] and item["name_source"] == "new":
                item["name"], item["name_source"] = first_words(text, atts), "first-message"
            root = next((a["root"] for a in atts if a.get("root")), None)
            if root:
                self._auto_project(item, check_project(root), "root")
            item["turns"].append({"turn_id": turn_id, "text": text, "attachments": atts, "at": time.time(),
                                  "reply": "", "viz": None, "state": "open"})
            self._save(item)
            return self._summary(item)

    def finish_turn(self, tid: Any, turn_id: str, reply: str, name: Optional[str],
                    state: str = "done", **extra: Any) -> None:
        """Store a reply and, when it carried one, the model's name; a reply without one keeps the name.

        ``extra`` carries the turn's work record (#12615) and is stored as given.
        Test: ``test_threads.NameTests.test_reply_without_a_name_keeps_the_current_name``.
        """
        with self._lock:
            item = self._get(tid)
            for turn in item["turns"]:
                if turn["turn_id"] == turn_id:
                    turn.update(reply=reply, state=state, **extra)
            if name:
                item["name"], item["name_source"] = name, "model"
            self._save(item)

    def set_project(self, tid: Any, project: Any) -> dict[str, Any]:
        """The owner's choice; recorded as ``manual`` and kept from then on.

        Test: ``test_threads.ProjectTests.test_manual_choice_survives_a_later_root_file``.
        """
        with self._lock:
            item = self._get(tid)
            item["project"], item["project_source"] = check_project(project), "manual"
            self._save(item)
            return self._summary(item)

