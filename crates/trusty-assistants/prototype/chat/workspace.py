"""Attachments, clips, briefs and share previews for the chat prototype.

Why: the second iteration of brief MB1796 (#12453) adds four small actions to
the one chat screen. They hold state the HTTP layer should not own, and the
share step must be provably local, so the logic lives here, apart from routes.
What: ``Workspace`` keeps attachments on disk under the run directory, clips
in memory, and briefs in memory mirrored to ``<run dir>/briefs.json`` so they
outlive a page reload and a server restart (#12453, fifth iteration). ``share_preview`` builds what a Slack, Google Docs
or Notion share would carry and returns it; it opens no socket, reads no
credential and sends nothing.
Test: ``test_workspace.py``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import json
import os
import re
import secrets
import sys
import threading
from pathlib import Path
from typing import Any, Iterable

MAX_ATTACHMENT_BYTES = 5 * 1024 * 1024
MAX_EXCERPT_CHARS = 2000
MAX_ITEMS = 500
PREVIEW_LABEL = "Preview — not sent"
_UNSAFE = re.compile(r"[^A-Za-z0-9._ -]")

# Destination labels are synthetic; no account, channel or workspace is read.
SHARE_TARGETS: dict[str, tuple[str, str]] = {
    "slack": ("Slack", "Slack · #fixture-briefs channel"),
    "gdocs": ("Google Docs", "Google Docs · new document in a fixture folder"),
    "notion": ("Notion", "Notion · new page under a fixture Briefs page"),
}


class WorkspaceError(ValueError):
    """A request the workspace refuses; ``status`` is the HTTP code to answer."""

    def __init__(self, status: int, message: str) -> None:
        super().__init__(message)
        self.status = status


def safe_filename(name: str) -> str:
    """Return a storable basename: no directory part, no leading dot, ASCII only.

    Test: ``test_workspace.AttachmentTests.test_filename_cannot_escape_run_dir``.
    """
    base = re.split(r"[\\/]", name or "")[-1]
    base = _UNSAFE.sub("_", base).strip(" .")
    return base[:100] or "file"


def collapse(text: str) -> str:
    """Collapse runs of whitespace so a browser selection matches the reply."""
    return " ".join(text.split())


class Workspace:
    """Per-server store for attachments, clips and briefs.

    Why: one place owns the run-directory files and the in-memory lists.
    What: thread-safe; ids are random hex; each list drops its oldest entry
    past ``MAX_ITEMS``. Attachment bytes live in ``<run_dir>/attachments``;
    briefs are re-read from ``<run_dir>/briefs.json`` at start.
    """

    def __init__(self, run_dir: Path) -> None:
        self.attach_dir = Path(run_dir) / "attachments"
        self.briefs_file = Path(run_dir) / "briefs.json"
        self._lock = threading.Lock()
        self._attachments: dict[str, dict[str, Any]] = {}
        self._clips: dict[str, dict[str, Any]] = {}
        self._briefs: dict[str, dict[str, Any]] = {b["id"]: b for b in self._load_briefs()}

    def _load_briefs(self) -> list[dict[str, Any]]:
        """Briefs saved by an earlier run; an unreadable file is moved aside and reported."""
        if not self.briefs_file.exists():
            return []
        try:
            items = json.loads(self.briefs_file.read_text(encoding="utf-8"))
            if not isinstance(items, list) or not all(isinstance(b, dict) and "id" in b for b in items):
                raise ValueError("not a list of briefs")
        except (OSError, ValueError) as e:
            bad = self.briefs_file.with_suffix(".json.bad")
            sys.stderr.write(f"briefs: {self.briefs_file} unreadable ({e}); moved to {bad}\n")
            os.replace(self.briefs_file, bad)
            return []
        return items[-MAX_ITEMS:]

    def _store_briefs(self) -> None:
        """Write all briefs atomically; the caller holds ``_lock``."""
        self.briefs_file.parent.mkdir(parents=True, exist_ok=True)
        tmp = self.briefs_file.with_suffix(".json.tmp")
        tmp.write_text(json.dumps(list(self._briefs.values())), encoding="utf-8")
        os.replace(tmp, self.briefs_file)

    @staticmethod
    def _put(table: dict[str, dict[str, Any]], key: str, value: dict[str, Any]) -> None:
        if len(table) >= MAX_ITEMS:
            del table[next(iter(table))]
        table[key] = value

    # -- attachments ---------------------------------------------------------

    def store_attachment(self, name: str, data: bytes, root: str | None = None) -> dict[str, Any]:
        """Write ``data`` under the run directory; return ``{id, name, size}`` (and ``root``).

        ``root`` is the name of the document root a picked file came from (#12617).

        Postcondition: the stored path is a direct child of ``attach_dir``.
        Test: ``test_workspace.AttachmentTests.test_turn_round_trips_name_and_size``.
        """
        if len(data) > MAX_ATTACHMENT_BYTES:
            raise WorkspaceError(413, "attachment over 5 MB")
        if not data:
            raise WorkspaceError(400, "empty attachment")
        att_id = "att_" + secrets.token_hex(8)
        clean = safe_filename(name)
        self.attach_dir.mkdir(parents=True, exist_ok=True)
        path = self.attach_dir / f"{att_id}-{clean}"
        if path.resolve().parent != self.attach_dir.resolve():
            raise WorkspaceError(400, "bad filename")
        path.write_bytes(data)
        meta = {"id": att_id, "name": clean, "size": len(data)}
        if root:
            meta["root"] = root  # #12617: the thread's project follows the first root file
        with self._lock:
            self._put(self._attachments, att_id, {**meta, "path": path})
        return meta

    def attachment_meta(self, ids: Iterable[str]) -> list[dict[str, Any]]:
        """Return ``{id, name, size}`` for each id; unknown ids raise 400."""
        out = []
        with self._lock:
            for att_id in ids:
                att = self._attachments.get(att_id)
                if att is None:
                    raise WorkspaceError(400, f"unknown attachment {att_id!r}")
                out.append({k: att[k] for k in ("id", "name", "size", "root") if k in att})
        return out

    def find_attachment(self, att_id: str) -> Path | None:
        """The stored file of ``att_id``, from memory or, after a restart, from disk (#12615); None if absent."""
        if not re.fullmatch(r"att_[0-9a-f]{16}", att_id or ""):
            return None
        with self._lock:
            known = self._attachments.get(att_id)
        if known is not None:
            return Path(known["path"])
        hits = sorted(self.attach_dir.glob(f"{att_id}-*")) if self.attach_dir.is_dir() else []
        return hits[0] if len(hits) == 1 and hits[0].parent == self.attach_dir else None

    def attachment_path(self, att_id: str) -> Path:
        with self._lock:
            return Path(self._attachments[att_id]["path"])

    # -- clips ---------------------------------------------------------------

    def add_clip(self, turn_id: str, reply: str | None, excerpt: str) -> dict[str, Any]:
        """Save an excerpt of turn ``turn_id``'s reply.

        Why: the excerpt must come from the conversational reply, which never
        holds tool content, so a clip cannot carry a tool name or result.
        What: ``reply`` is None for an unknown turn (404) and empty before the
        turn has streamed (409); the excerpt must occur in it, whitespace
        collapsed (400 otherwise).
        Test: ``test_workspace.ClipBriefTests.test_clip_keeps_source_turn_id``.
        """
        if reply is None:
            raise WorkspaceError(404, "unknown turn")
        if not reply:
            raise WorkspaceError(409, "turn has no reply yet")
        text = collapse(excerpt if isinstance(excerpt, str) else "")
        if not text or len(text) > MAX_EXCERPT_CHARS:
            raise WorkspaceError(400, "excerpt empty or too long")
        if text not in collapse(reply):
            raise WorkspaceError(400, "excerpt is not text from that reply")
        clip = {"id": "clip_" + secrets.token_hex(8), "turn_id": turn_id, "excerpt": text}
        with self._lock:
            self._put(self._clips, clip["id"], clip)
        return dict(clip)

    def clips(self) -> list[dict[str, Any]]:
        with self._lock:
            return [dict(c) for c in self._clips.values()]

    # -- briefs --------------------------------------------------------------

    def brief_from_clips(self, clip_ids: list[str]) -> dict[str, Any]:
        """Assemble a brief from chosen clips by the fixed template.

        Test: ``test_workspace.ClipBriefTests.test_brief_from_two_clips_contains_both``.
        """
        if not clip_ids:
            raise WorkspaceError(400, "choose at least one clip")
        with self._lock:
            missing = [c for c in clip_ids if c not in self._clips]
            if missing:
                raise WorkspaceError(400, f"unknown clip {missing[0]!r}")
            chosen = [dict(self._clips[c]) for c in clip_ids]
        items = [(c["excerpt"], c["turn_id"]) for c in chosen]
        title = f"Brief from {len(chosen)} clip" + ("s" if len(chosen) != 1 else "")
        return self._save_brief(title, "clips", items, [c["id"] for c in chosen])

    def brief_from_chat(self, turns: list[tuple[str, str, str]]) -> dict[str, Any]:
        """Assemble a brief from ``(turn_id, owner_text, reply)`` triples.

        Test: ``test_workspace.ClipBriefTests.test_brief_from_chat_uses_streamed_turns``.
        """
        items = []
        for turn_id, asked, reply in turns:
            if reply:
                items.append((f"Asked: {collapse(asked)}\nAnswer: {collapse(reply)}", turn_id))
        if not items:
            raise WorkspaceError(409, "no finished turns to brief")
        title = f"Brief from the chat ({len(items)} turn" + ("s)" if len(items) != 1 else ")")
        return self._save_brief(title, "chat", items, [t for _, t in items])

    def _save_brief(
        self, title: str, source: str, items: list[tuple[str, str]], refs: list[str]
    ) -> dict[str, Any]:
        # Fixed template: no model writes any of this text.
        lines = [
            "Summary",
            f"{len(items)} item(s) collected from the chat. Assembled by a fixed template.",
            "",
            "Items",
        ]
        for n, (text, turn_id) in enumerate(items, 1):
            lines.append(f"{n}. {text}")
            lines.append(f"   (source: {turn_id})")
        brief = {
            "id": "brief_" + secrets.token_hex(8),
            "title": title,
            "source": source,
            "refs": refs,
            "body": "\n".join(lines),
        }
        with self._lock:
            self._put(self._briefs, brief["id"], brief)
            self._store_briefs()
        return dict(brief)

    def briefs(self) -> list[dict[str, Any]]:
        """This workspace's briefs as ``{id, title, source}``, newest first.

        Test: ``test_drawer.BriefLinkTests``, ``test_drawer.BriefPersistenceTests``.
        """
        with self._lock:
            return [{k: b[k] for k in ("id", "title", "source")} for b in reversed(self._briefs.values())]

    def brief(self, brief_id: str) -> dict[str, Any]:
        with self._lock:
            found = self._briefs.get(brief_id)
        if found is None:
            raise WorkspaceError(404, "unknown brief")
        return dict(found)


def share_preview(brief: dict[str, Any], target: str) -> dict[str, Any]:
    """Return exactly what a share to ``target`` would carry, and stop.

    Why: the owner asked for sharing to Slack, Google Docs and Notion; the
    prototype must show the payload without touching any account (MB1796).
    What: pure formatting. ``sent`` is always False; no socket, no credential.
    ``copy_text`` is the title and body as one paste-ready text, which the
    page's Copy action puts on the clipboard so the owner pastes it himself.
    Test: ``test_workspace.ShareTests.test_each_target_previews_without_network``,
    ``test_workspace.ShareTests.test_copy_text_is_title_and_body_without_tool_content``.
    """
    if target not in SHARE_TARGETS:
        raise WorkspaceError(400, f"unknown share target {target!r}")
    name, destination = SHARE_TARGETS[target]
    title, body = brief["title"], brief["body"]
    if target == "slack":
        text = f"*{title}*\n\n{body}"
        copy_text = text  # the Slack body already leads with the title
    elif target == "notion":
        text = body.replace("Summary\n", "## Summary\n").replace("\nItems\n", "\n## Items\n")
        copy_text = f"# {title}\n\n{text}"
    else:
        text = body
        copy_text = f"{title}\n\n{text}"
    return {
        "copy_text": copy_text,
        "label": PREVIEW_LABEL,
        "sent": False,
        "target": target,
        "target_name": name,
        "destination": destination,
        "title": title,
        "body": text,
    }
