"""Read metered model requests only from the chat server's registered assistants.

Group before transport. Thread names are resolved inside each assistant. No
questions, answers, raw provider logs or account bindings leave the server.
"""
from __future__ import annotations

import json
import math
import re
import urllib.parse
from datetime import datetime
from pathlib import Path
from typing import Any
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

PAGE = Path(__file__).parent / "static" / "usage.html"
FIELDS = ("input_tokens", "output_tokens", "cache_read_tokens", "cache_write_tokens")
# See #12453: Python 3.9 fromisoformat reads at most 6 fraction digits.
FRACTION = re.compile(r"(\.[0-9]{6})[0-9]+")


def report(server: Any, zone: ZoneInfo) -> dict[str, Any]:
    rows: list[dict[str, Any]] = []
    excluded = 0
    unmetered = 0
    missing = []
    assistants = {}
    for agent in server.assistants.refresh_quiet():
        assistants[agent.id] = agent.name or agent.id
        groups: dict[tuple[str, str], dict[str, Any]] = {}
        titles = {t["id"]: t["name"] for t in agent.threads.summaries()}
        seen = set()
        if server.assistants_dir is None:
            missing.append(agent.id)
            continue
        path = server.assistants_dir / agent.id / "stores" / "ask-usage.jsonl"
        try:
            with path.open("rb") as source:
                for raw in source:
                    try:
                        event = json.loads(raw)
                        # See #12453: a `lost` row counts requests the ledger missed.
                        if isinstance(event, dict) and "lost" in event:
                            lost = event["lost"]
                            if type(lost) is not int or not 0 < lost <= 2**32-1:
                                raise ValueError()
                            unmetered += lost
                            continue
                        key, thread = event["id"], event["thread"]
                        if not all(isinstance(x, str) and 0 < len(x) <= 160 for x in (key, thread)):
                            raise ValueError()
                        if key in seen:
                            continue
                        stamp = datetime.fromisoformat(
                            FRACTION.sub(r"\1", event["at"].replace("Z", "+00:00"), count=1))
                        if stamp.tzinfo is None:
                            raise ValueError()
                        day = stamp.astimezone(zone).date().isoformat()
                        tokens = [event["usage"][k] for k in FIELDS]
                        if not all(type(x) is int and 0 <= x <= 2**32-1 for x in tokens):
                            raise ValueError()
                        price = event["estimated_usd"]
                        if price is not None and (type(price) not in (int, float) or not math.isfinite(price) or price < 0):
                            raise ValueError()
                        nanos = round(price * 1_000_000_000) if price is not None else 0
                    except (AttributeError, KeyError, TypeError, ValueError, OverflowError, RecursionError):
                        excluded += 1
                        continue
                    seen.add(key)
                    title = titles.get(thread) or ("General" if thread == "ta-ask:" + agent.id else thread)
                    row = groups.setdefault((day, thread), dict(day=day, assistant=agent.id, thread=thread,
                                              title=title, requests=0, unpriced=0, nanos=0, tokens=0))
                    row["requests"] += 1
                    row["tokens"] += sum(tokens)
                    row["unpriced"] += int(price is None)
                    row["nanos"] += nanos
        except OSError:
            missing.append(agent.id)
        rows.extend(groups.values())
    return dict(rows=rows, assistants=assistants, missing=missing, excluded=excluded,
                unmetered=unmetered, zone=zone.key)


def serve(handler: Any) -> bool:
    url = urllib.parse.urlsplit(handler.path)
    if url.path == "/usage":
        handler._send_bytes(200, PAGE.read_bytes(), "text/html; charset=utf-8")
    elif url.path == "/api/usage":
        try:
            zone = ZoneInfo(urllib.parse.parse_qs(url.query).get("zone", ["UTC"])[0])
        except (ValueError, ZoneInfoNotFoundError, OSError):
            handler._json(400, {"error": "Unknown time zone"})
            return True
        handler._json(200, report(handler.server, zone))
    else:
        return False
    return True
