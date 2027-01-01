"""Per-assistant state for the chat prototype's selector (#12453, MB1796).

Why: the third iteration puts an assistant selector in the header. Each
assistant keeps its own instructions label, state, history, clips, files and
briefs, and a reply that arrives after the owner switched assistant must land
in its own assistant's thread. Keying every piece of state by assistant id
on the server makes that true by construction: a turn lives in one
``Assistant``'s table, and its reply is written there and nowhere else.
What: ``Assistant`` owns a turn table, a ``Workspace`` under
``<run_dir>/<id>/`` and an in-flight count. ``Registry`` maps ids to
assistants. Mock mode registers the two scripted assistants of
``mock_stream.MOCK_ASSISTANTS``. Live mode serves only the ids of an explicit
allowlist (``--assistants``, default ``uat`` alone, the Architect's GO):
the first is registered at start, the others only when the console's
``GET /api/console/assistants`` also lists them. An id outside the allowlist
is never registered and never reaches the console.
Test: ``test_assistants.py``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import re
import secrets
import threading
from pathlib import Path
from typing import Any, Optional

import architect_chat
import mock_stream
from app_dirs import SHARED
from console_backend import INSTANCE, BackendError, ConsoleBackend
from threads import ThreadStore
from workspace import Workspace

ASSISTANT_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}$")
MAX_TURNS = 500


class Assistant:
    """One assistant's turns, workspace and in-flight count."""

    def __init__(
        self,
        assistant_id: str,
        name: str,
        instructions: str,
        run_dir: Path,
        script: Optional[tuple[mock_stream.Step, ...]] = None,
    ) -> None:
        if not ASSISTANT_RE.match(assistant_id) or assistant_id == SHARED:  # #12453: reserved
            raise ValueError(f"bad assistant id {assistant_id!r}")
        self.id = assistant_id
        self.name = name
        self.instructions = instructions
        self.script = script  # None: live, answered by the console
        self.workspace = Workspace(Path(run_dir) / assistant_id)
        self.threads = ThreadStore(Path(run_dir) / assistant_id / "threads", assistant_id)  # #12617: persisted threads
        self._lock = threading.Lock()
        self._turns: dict[str, dict[str, Any]] = {}
        self._inflight = 0

    def describe(self) -> dict[str, Any]:
        with self._lock:
            n = self._inflight
        return {
            "id": self.id,
            "name": self.name,
            "instructions": self.instructions,
            "state": "answering" if n else "idle",
            "answering": n,
        }

    def begin(self) -> None:
        with self._lock:
            self._inflight += 1

    def end(self) -> None:
        with self._lock:
            self._inflight = max(0, self._inflight - 1)

    def new_turn(
        self,
        text: str,
        attachments: list[dict[str, Any]],
        turn_id: str = "",
        reply: str = "",
        viz: Optional[dict[str, Any]] = None,
        thread_id: Optional[str] = None,
        kind: Optional[str] = None,
        spoken: bool = False,
        typed: bool = False,
    ) -> str:
        """Add a turn; a ``turn_id`` given with a ``reply`` is a finished history turn.

        #13525: ``kind`` is the ask kind the page asked for (``"digest"``), kept for the console ask.
        """
        turn_id = turn_id or "turn_" + secrets.token_hex(8)
        with self._lock:
            if turn_id in self._turns:
                return turn_id
            if len(self._turns) >= MAX_TURNS:
                del self._turns[next(iter(self._turns))]
            self._turns[turn_id] = {
                "text": text,
                "attachments": attachments,
                "streamed": bool(reply),
                "reply": reply,
                "viz": viz,
                "thread": thread_id,  # #12617: the thread whose file records this turn
                "kind": kind,  # #13525
                "spoken": spoken,  # #14811
                "typed": typed and not spoken,  # #14811: the one mark that lets a chat yes skip Touch ID
            }
        return turn_id

    def thread_of(self, turn_id: str) -> Optional[str]:
        """The thread a turn belongs to; None for a console history turn."""
        with self._lock:
            turn = self._turns.get(turn_id)
            return None if turn is None else turn["thread"]

    def kind_of(self, turn_id: str) -> Optional[str]:
        """#13525: the turn's ask kind; None for an ordinary ask or an unknown turn."""
        with self._lock:
            turn = self._turns.get(turn_id)
            return None if turn is None else turn.get("kind")

    def spoken_of(self, turn_id: str) -> bool:
        """#14811: True only for a turn the client marked as spoken."""
        with self._lock:
            turn = self._turns.get(turn_id)
            return turn is not None and turn.get("spoken") is True

    def typed_of(self, turn_id: str) -> bool:
        """#14811: True only for a turn the client marked as typed."""
        with self._lock:
            turn = self._turns.get(turn_id)
            return turn is not None and turn.get("typed") is True

    def text_of(self, turn_id: str) -> str:
        with self._lock:
            return self._turns[turn_id]["text"]

    def attachments_of(self, turn_id: str) -> list[dict[str, Any]]:
        """#14330: the turn's files as ``{id, name, size}``; empty for none or an unknown turn."""
        with self._lock:
            turn = self._turns.get(turn_id)
            return [] if turn is None else list(turn["attachments"])

    def claim_turn(self, turn_id: str) -> Optional[str]:
        """Mark a turn streamed; return None on success, else an error code."""
        with self._lock:
            turn = self._turns.get(turn_id)
            if turn is None:
                return "unknown"
            if turn["streamed"]:
                return "streamed"
            turn["streamed"] = True
            return None

    def set_reply(self, turn_id: str, reply: str, viz: Optional[dict[str, Any]] = None) -> None:
        """Store the reply and its optional viz on this assistant's own turn; never on another's."""
        with self._lock:
            if turn_id in self._turns:
                self._turns[turn_id].update(reply=reply, viz=viz)

    def viz_of(self, turn_id: str) -> Optional[dict[str, Any]]:
        """The turn's viz payload (``viz.py``); None when it has none or is not this assistant's."""
        with self._lock:
            turn = self._turns.get(turn_id)
            return None if turn is None else turn["viz"]

    def reply_of(self, turn_id: str) -> Optional[str]:
        """Return the conversational reply text; None for a turn this assistant lacks."""
        with self._lock:
            turn = self._turns.get(turn_id)
            return None if turn is None else turn["reply"]

    def chat_log(self) -> list[tuple[str, str, str]]:
        with self._lock:
            return [(k, t["text"], t["reply"]) for k, t in self._turns.items()]


class Registry:
    """Assistant ids to ``Assistant``; the first registered id is the default.

    Why: the unprefixed routes of the first two iterations still answer, for
    the default assistant (``uat`` live, ``mock-a`` mock).
    What: ``allow`` is the allowlist; None means ``uat`` live and both
    scripted assistants mock. ``allows`` is checked before any console call.
    Test: ``test_assistants.AllowlistTests``.
    """

    def __init__(
        self, run_dir: Path, backend: Optional[ConsoleBackend], allow: Optional[list[str]] = None
    ) -> None:
        self.run_dir = Path(run_dir)
        self.backend = backend
        self._lock = threading.Lock()
        self._items: dict[str, Assistant] = {}
        if allow is None:
            allow = list(mock_stream.MOCK_ASSISTANTS) if backend is None else [INSTANCE]
        bad = [a for a in allow if not ASSISTANT_RE.match(a) or a == SHARED]  # #12453: reserved
        if not allow or bad:
            raise ValueError(f"bad assistant allowlist {allow!r}")
        self.allow = list(dict.fromkeys(allow))
        if backend is None:
            for aid, (name, label, script) in mock_stream.MOCK_ASSISTANTS.items():
                if aid in self.allow:
                    self._add(Assistant(aid, name, label, self.run_dir, script))
            if not self._items:
                raise ValueError(f"no scripted assistant in allowlist {allow!r}")
        else:
            self._add(self._live(self.allow[0]))
        self.default_id = next(iter(self._items))

    def allows(self, aid: str) -> bool:
        return aid in self.allow

    def _live(self, aid: str) -> Assistant:
        label = f"instructions: {aid}'s own instructions.md, held by the console (not read here)"
        if architect_chat.configured(aid):
            return Assistant(aid, "Architect", "Messages go directly to Architect. Use /reply to check for an answer.", self.run_dir)
        return Assistant(aid, aid, label, self.run_dir)

    def _add(self, assistant: Assistant) -> None:
        self._items.setdefault(assistant.id, assistant)

    def get(self, aid: str) -> Optional[Assistant]:
        with self._lock:
            return self._items.get(aid)

    def refresh(self) -> list[Assistant]:
        """Live: the allowlisted ids the console lists, registered. Mock: the scripted ones.

        Mock: the two scripted assistants. Raises ``BackendError`` when the
        console list fails; known assistants keep their state either way.
        """
        if self.backend is None:
            with self._lock:
                return list(self._items.values())
        ids = [aid for aid in self.backend.list_ids() if aid in self.allow]
        with self._lock:
            for aid in ids:
                if aid not in self._items:
                    self._add(self._live(aid))
            return [self._items[aid] for aid in ids]

    def refresh_quiet(self) -> list[Assistant]:
        """``refresh``, else the assistants already registered (#12617: threads outlive a console outage)."""
        try:
            return self.refresh()
        except BackendError:
            with self._lock:
                return list(self._items.values())
