"""Each assistant's ask-daemon ``features``, for ``GET /api/assistants``.

Why: a client sends speech as a chat turn only to a daemon that refuses a
spoken approval, and each assistant has its own daemon (#14811).
What: ``FeatureCache.of`` reads ``GET /api/console/assistants/<id>/status``
and keeps the console's ``features`` list unchanged for ``TTL`` seconds. Mock
mode, a failed read and a non-list give ``[]``; nothing is ever added here.
Test: ``test_assistants.FeatureTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from typing import Any, Callable

from console_backend import BackendError

TTL = 30.0  # seconds; the daemon still refuses per turn when an entry is stale


def _read(backend: Any, instance: str) -> list[Any]:
    try:
        found = backend.status(instance).get("features")
    except BackendError as e:  # an older console answers 404
        sys.stderr.write(f"assistant features: {instance}: {e}\n")
        return []
    return found if isinstance(found, list) else []


class FeatureCache:
    """Instance id to its features; failures are kept too, so a hung daemon delays one list per ``TTL``."""

    def __init__(self, clock: Callable[[], float] = time.monotonic) -> None:
        self.clock = clock
        self._lock = threading.Lock()
        self._items: dict[str, tuple[float, list[Any]]] = {}

    def of(self, backend: Any, ids: list[str]) -> dict[str, list[Any]]:
        """``{id: features}`` for every id; stale ids are read side by side."""
        if backend is None:
            return {aid: [] for aid in ids}
        now = self.clock()
        with self._lock:
            out = {aid: item[1] for aid, item in self._items.items() if aid in ids and now - item[0] < TTL}
        stale = [aid for aid in ids if aid not in out]
        if stale:
            with ThreadPoolExecutor(max_workers=len(stale)) as pool:
                read = dict(zip(stale, pool.map(lambda aid: _read(backend, aid), stale)))
            with self._lock:
                self._items.update({aid: (now, found) for aid, found in read.items()})
            out.update(read)
        return out
