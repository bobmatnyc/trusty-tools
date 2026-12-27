"""The reads of one assistant's knowledge tree that a paired phone may make (#14392).

Why: the phone browses, searches and opens entries and changes nothing, so these reads need
their own exact routes, as the settings reads in phone_reads.py.
What: ``matches`` names the six requests. ``serve`` checks the phone's signed session and the
device's switch for this assistant (okg_switch.py), sends one fixed local request with a new body and answers with
a new object built from named fields. Each refusal is a fixed text; nothing of an upstream
error is passed on. The values themselves (length, page size, cursor) are the console's to
check. The owner token is for writes and is never read or sent here.
Test: ``test_okg_reads``.
"""

import http.client
import json
import re

import gateway
import okg_switch
import phone_reads
from phone_reads import _count as count, _items as items, _text as text

VERBS = {"types": (), "list": ("type",), "suggest": ("query",), "search": ("query",),
         "neighbours": ("id",), "show": ("id",)}
OPTIONAL = {"type", "limit", "cursor"}
ROUTE = re.compile(gateway.config_prefix + rf"({gateway.config_instance})/okg/({'|'.join(VERBS)})")
CONTRACT_VERSION = 1
REQUEST_LIMIT = 8 * 1024  # as the console
REPLY_LIMIT = 1024 * 1024  # as the console and `ta`
CURSOR = r"[0-9]{1,20}\.[0-9a-f]{16}"
WORD = r"[a-z_]{1,32}"
# Left out: ``item_id`` and ``resource``, which can be a message id, an address or a path on the Mac.
SOURCE_FIELDS = ("source_id", "kind", "timestamp", "trust")
# The names under which ingest and import write the same values as properties of an entry. The
# revision of a mail is its message id; ``source_fields`` holds set-aside values under any name.
HIDDEN_PROPERTIES = {"sources", "resource", "source_item_id", "source_path", "drive_file_id", "url", "thread_id",
                     "source_revision", "source_fields"}
SWITCHED_OFF = (403, "okg_off", "On your Mac, open Paired Devices and allow this device to read this assistant.")
OUTDATED = (503, "outdated", "Update Trusty Assistants on your Mac.")
# (status, kind) of the console's refusals the phone can act on: (status, kind, text) for the phone.
REFUSALS = {
    (400, "invalid_input"): (400, "invalid_input", "This request is not valid."),
    (404, "not_found"): (404, "not_found", "There is no such entry."),
    (409, "ambiguous"): (409, "ambiguous", "Several entries have this name."),
    (409, "changed"): (409, "changed", "The knowledge changed. Start at the first page."),
    (409, "superseded"): (409, "superseded", "A newer request took over."),
    (429, "busy"): (429, "busy", "Other reads are running. Try again."),
    (500, "unreadable"): (500, "unreadable", "This knowledge cannot be read."),
    (503, "ta_outdated"): OUTDATED,
    (503, "ta_missing"): OUTDATED,
}


def matches(method, path):
    """True for exactly the six reads. All are a POST because a query, a type and an id are content."""
    return method == "POST" and ROUTE.fullmatch(path) is not None


def requested(verb, body):
    """The body to send on; ValueError for a missing, unknown or wrongly typed field."""
    try:
        fields = json.loads(body)
    except RecursionError as error:
        raise ValueError("Not a request") from error
    own = set(VERBS[verb])
    if not isinstance(fields, dict) or not own - OPTIONAL <= fields.keys() <= own | {"limit", "cursor"}:
        raise ValueError("Unexpected request fields")
    for name, value in fields.items():
        if type(value) is not (int if name == "limit" else str):
            raise ValueError("Unexpected request value")
    return json.dumps(fields).encode()


def cursor(value):
    return None if value is None else text(value, CURSOR)


def flag(value):
    if not isinstance(value, bool):
        raise ValueError("Unexpected flag")
    return value


def entry(row):
    sources = [{key: text(source[key]) for key in SOURCE_FIELDS if key in source}
               for source in items(row["sources"], list)]
    return {**{key: text(row[key]) for key in ("id", "title", "type")},
            "sources": [source for source in sources if source], "sources_total": count(row["sources_total"])}


def type_count(row):
    return {"type": text(row["type"]), "count": count(row["count"])}


def hit(row):
    passage = row["passage"]
    if passage is not None:
        passage = {"field": text(passage["field"], WORD),
                   **{key: text(passage[key]) for key in ("before", "hit", "after")}}
    return {**entry(row), "passage": passage}


def neighbour(row):
    other = row["entry"]
    return {"label": text(row["label"]), "direction": text(row["direction"], WORD),
            "state": text(row["state"], WORD), "link": text(row["link"]),
            "entry": None if other is None else entry(other),
            "candidates": [entry(one) for one in items(row["candidates"], list)],
            "candidates_total": count(row["candidates_total"])}


ITEMS = {"types": type_count, "list": entry, "suggest": entry, "search": hit, "neighbours": neighbour}


def page(data, item):
    return {"total": count(data["total"]), "limit": count(data["limit"]), "next_cursor": cursor(data["next_cursor"]),
            "items": [item(row) for row in items(data["items"], list)]}


def named_fields(verb, assistant, data):
    """The answer's named fields; ValueError, KeyError or TypeError for any other shape."""
    if (data["version"], data["command"], data["instance"]) != (CONTRACT_VERSION, verb, assistant):
        raise ValueError("Unexpected answer")
    skipped = data["skipped"]
    result = {"version": CONTRACT_VERSION, "command": verb, "instance": assistant, "skipped": {
        "total": count(skipped["total"]),
        "reasons": {text(key, WORD): count(value) for key, value in items(skipped["reasons"], dict).items()}}}
    if verb != "show":
        if verb == "neighbours":
            result["entry"] = entry(data["entry"])
        return {**result, **page(data, ITEMS[verb])}
    body = data["body"]
    return {
        **result,
        "entry": entry(data["entry"]),
        # A value is free JSON and passes as it is; only the size limit bounds it.
        "properties": [{"name": text(row["name"]), "value": row["value"], "cut": flag(row["cut"])}
                       for row in items(data["properties"], list) if row["name"] not in HIDDEN_PROPERTIES],
        "properties_total": count(data["properties_total"]),
        "body": {"text": text(body["text"]), "cut": flag(body["cut"]),
                 **{key: count(body[key]) for key in ("from", "end", "total")}},
        "links": page(data["links"], neighbour),
        "next_cursor": cursor(data["next_cursor"]),
    }


def encoded(status, kind, message):
    return status, json.dumps({"error": message, "kind": kind}).encode()


def answer(chat_port, path, body):
    """(status, JSON bytes) for one admitted read. Every failure is a fixed refusal, never data."""
    assistant, verb = ROUTE.fullmatch(path).groups()
    try:
        port = gateway.local_console_port(chat_port)
        # The console's owner rule needs its own Origin, never one the phone sent.
        code, data = phone_reads.read_json(port, path, REPLY_LIMIT, f"http://127.0.0.1:{port}", body)
        if code == 200:
            # Not escaped: other scripts would grow up to three times.
            return 200, json.dumps(named_fields(verb, assistant, data), ensure_ascii=False, allow_nan=False).encode()
        return encoded(*REFUSALS.get((code, data.get("kind")), phone_reads.UNAVAILABLE))
    except (OSError, http.client.HTTPException, ValueError, KeyError, TypeError, RecursionError):
        return encoded(*phone_reads.UNAVAILABLE)  # the cause may hold upstream text, so it is not repeated


def switched_on(handler):
    """Whether the device of this request's session may read the assistant of its path (#14438)."""
    sessions = handler.server.sessions
    with sessions.lock:
        row = sessions.sessions.get(handler.headers.get("X-TA-Session", ""))
    return row is not None and okg_switch.allowed(
        sessions.store, row["key"], ROUTE.fullmatch(handler.path)[1])


def serve(handler):
    """Answer one matched request on ``mobile_gateway.MobileGateway``.

    What: the refusals of ``phone_reads.admit``; then 403 ``okg_off`` for a device whose switch
    for this assistant is off, before the body is looked at; 400 for a body this read does not take. The switch and
    the session are checked again after the upstream read.
    Test: ``test_okg_reads.RefusalTests``, ``test_okg_reads.UpstreamTests``.
    """
    body = phone_reads.admit(handler, REQUEST_LIMIT)
    if body is None:
        return
    if not switched_on(handler):
        return phone_reads.reply(handler, *encoded(*SWITCHED_OFF))
    try:
        body = requested(ROUTE.fullmatch(handler.path)[2], body)
    except ValueError:
        return phone_reads.reply(handler, *encoded(*REFUSALS[400, "invalid_input"]))
    status, data = answer(handler.upstream_port, handler.path, body)
    if not switched_on(handler):
        status, data = encoded(*SWITCHED_OFF)
    phone_reads.reply(handler, status, data)
