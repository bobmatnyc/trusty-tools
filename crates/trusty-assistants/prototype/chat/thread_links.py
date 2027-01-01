"""A thread's project: suggested by inference, linked only by the owner (#14797).

Why: inference alone must never attach a thread to a project. A document-root
file or the assistant's ``--default-project`` only suggests one; the owner
accepts, dismisses, changes or unlinks, and every link change is recorded.
What: functions over one thread record (the caller holds the store's lock and
saves the record). ``suggest`` writes ``suggestion`` ``{"project", "source"}``
for a thread the owner has not linked, never a dismissed project, and replaces
only a weaker suggestion (``RANK``). ``link`` sets ``project`` and
``project_source``, clears the suggestion and appends one ``project_history``
row ``{"at", "from", "to", "actor", "source"}`` when the project changes.
``act`` runs ``accept`` (409 without a suggestion), ``dismiss`` (409 without
one; remembered in ``dismissed_projects``) or ``unlink`` (back to ``Unsorted``;
a no-op for a thread already there, which keeps its suggestion).
A record written before #14797 lacks these keys and reads as having none, so
loading it changes nothing. The project changes no permission, search scope
or file location; nothing here reaches the ask.
Test: ``test_thread_links.LinkTests``, ``test_threads.ProjectTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import time
from typing import Any

from request_state import ThreadError

UNSORTED = "Unsorted"
# Sources by strength; a suggestion replaces only a weaker one.
RANK = {"assistant-default": 1, "root": 2}
# Sources the owner did not choose; a thread with one of these may still get a suggestion.
# "root" and "assistant-default" are a link made before #14797, kept as it was.
UNCHOSEN = ("unsorted", "assistant-default", "root")
ACTIONS = ("accept", "dismiss", "unlink")


def suggest(item: dict[str, Any], project: str, source: str) -> None:
    """Offer ``project`` for a thread the owner has not linked; ``project`` stays as it is."""
    if item.get("project_source") not in UNCHOSEN or project == item.get("project"):
        return
    if project in item.get("dismissed_projects", []):
        return
    current = item.get("suggestion")
    if current is None or RANK[source] > RANK.get(current.get("source"), 0):
        item["suggestion"] = {"project": project, "source": source}


def link(item: dict[str, Any], project: str, project_source: str, row_source: str) -> None:
    """The owner's link; one history row when the project changes."""
    before = item.get("project")
    item["project"], item["project_source"] = project, project_source
    item["suggestion"] = None
    if before != project:
        item.setdefault("project_history", []).append(
            {"at": time.time(), "from": before, "to": project, "actor": "owner", "source": row_source})


def act(item: dict[str, Any], action: str) -> bool:
    """``accept``, ``dismiss`` or ``unlink``; True when ``item`` changed, a ``ThreadError`` 409 with nothing to accept or dismiss."""
    if action == "unlink":
        if item.get("project") == UNSORTED:  # #14797: not linked, so nothing to undo; the suggestion stays
            return False
        link(item, UNSORTED, "manual", "unlink")
        return True
    offered = item.get("suggestion")
    if not offered:
        raise ThreadError(409, "this thread has no project suggestion")
    if action == "accept":
        link(item, offered["project"], "accepted", offered["source"])
    else:
        item.setdefault("dismissed_projects", []).append(offered["project"])
        item["suggestion"] = None
    return True
