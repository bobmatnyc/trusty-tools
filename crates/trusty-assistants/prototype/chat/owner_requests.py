"""Requests for a response: an assistant's question to the owner (#12453 Part F).

Why: an assistant can end its turn by asking the owner a structured question.
The chat owns the request's state, on the turn, in the thread file; the
assistant only writes a fenced block and later reads the answer as a normal
owner turn.
What: ``parse(text)`` reads the one ``ta-request`` fence that ends a reply
and returns the request to store, or None. ``check_values`` checks an
answer's values against the stored fields, and ``answer_text`` writes the
owner turn that carries them. Nothing here touches the reply text: a reply is
stored as sent whether or not its request is valid. The caps and formats are
the README's "Requests for a response" section. ``FORMAT_NOTE`` teaches the
assistant the fence; ``thread_names.ask_text`` adds it to every ask.
Test: ``test_requests.ParseTests``, ``test_requests.AnswerFormatTests``, ``test_request_note.NoteTextTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import json
import re
from typing import Any, Optional

ID_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}$")
KINDS = ("text", "choice", "bool")
MAX_BLOCK = 8 * 1024  # bytes of JSON inside the fence
MAX_QUESTION = 1000
MAX_LABEL = 200
MAX_FIELDS = 12
MAX_CHOICES = 20
MAX_CHOICE = 200
MAX_VALUE = 4000  # characters of one text value
REQUEST_KEYS = {"id", "question", "fields"}
FIELD_KEYS = {"name", "label", "kind", "required"}
FENCE_RE = re.compile(r"^```ta-request[ \t]*\r?\n(.*?)^```\s*\Z", re.MULTILINE | re.DOTALL)
ANSWER_HEAD = "Answer to request {id}:"
# #12453: the format note every ask carries (``thread_names.ask_text``); kinds and caps come from the constants above.
FORMAT_NOTE = (
    "\n\n(Owner requests, not part of the question: only when you need the owner's answer to continue, end "
    "your reply with one fenced block of language ta-request holding one JSON object, for example\n"
    "```ta-request\n"
    '{"id": "pick-slot", "question": "Which slot?", "fields": [{"name": "slot", "label": "Slot", '
    '"kind": "choice", "choices": ["am", "pm"], "required": true}]}\n'
    "```\n"
    f"Keys: id, question, fields (1-{MAX_FIELDS}). Field keys: name, label, kind ({', '.join(KINDS[:-1])} or "
    f"{KINDS[-1]}), required; choices (1-{MAX_CHOICES}) for choice only. At most one per reply. It is the "
    "last thing in the reply; only the thread-name line may follow. Your turn ends there; the answer comes "
    "as your next question.)"
)


class RequestError(ValueError):
    """A request or an answer the chat refuses; the text says why."""


def _line(value: Any, cap: int, what: str) -> str:
    """One line of 1 to ``cap`` characters with no character below U+0020."""
    if not isinstance(value, str) or not value.strip() or len(value) > cap or any(c < " " for c in value):
        raise RequestError(f"{what} is 1 to {cap} plain characters")
    return value


def _field(raw: Any) -> dict[str, Any]:
    if not isinstance(raw, dict):
        raise RequestError("a field is an object")
    kind = raw.get("kind")
    allowed = FIELD_KEYS | ({"choices"} if kind == "choice" else set())
    if set(raw) - allowed or FIELD_KEYS - set(raw):
        raise RequestError(f"a {kind} field has exactly the keys {sorted(allowed)}")
    # #12453: fullmatch; ``$`` would also match before a trailing newline.
    if not isinstance(raw["name"], str) or not ID_RE.fullmatch(raw["name"]):
        raise RequestError("a field name matches ^[A-Za-z0-9_-]{1,64}$")
    if kind not in KINDS:
        raise RequestError(f"a field kind is one of {', '.join(KINDS)}")
    if not isinstance(raw["required"], bool):
        raise RequestError("required is true or false")
    out = {"name": raw["name"], "label": _line(raw["label"], MAX_LABEL, "a label"), "kind": kind,
           "required": raw["required"]}
    if kind == "choice":
        choices = raw.get("choices")
        if not isinstance(choices, list) or not 1 <= len(choices) <= MAX_CHOICES:
            raise RequestError(f"a choice field has 1 to {MAX_CHOICES} choices")
        out["choices"] = [_line(c, MAX_CHOICE, "a choice") for c in choices]
        if len(set(out["choices"])) != len(choices):
            raise RequestError("choices are unique")
    return out


def validate(raw: Any) -> dict[str, Any]:
    """The request to store, status ``open``; ``RequestError`` when ``raw`` is not a valid request."""
    if not isinstance(raw, dict) or set(raw) != REQUEST_KEYS:
        raise RequestError(f"a request has exactly the keys {sorted(REQUEST_KEYS)}")
    # #12453: fullmatch; ``$`` would also match before a trailing newline.
    if not isinstance(raw["id"], str) or not ID_RE.fullmatch(raw["id"]):
        raise RequestError("a request id matches ^[A-Za-z0-9_-]{1,64}$")
    question = raw["question"]
    if not isinstance(question, str) or not question.strip() or len(question) > MAX_QUESTION:
        raise RequestError(f"a question is 1 to {MAX_QUESTION} characters")
    fields = raw["fields"]
    if not isinstance(fields, list) or not 1 <= len(fields) <= MAX_FIELDS:
        raise RequestError(f"a request has 1 to {MAX_FIELDS} fields")
    checked = [_field(f) for f in fields]
    if len({f["name"] for f in checked}) != len(checked):
        raise RequestError("field names are unique")
    return {"id": raw["id"], "question": question, "fields": checked, "status": "open"}


def parse(text: str) -> Optional[dict[str, Any]]:
    """The request a finished reply ends with; None for no fence, two fences or an invalid one.

    Why: ruling 2 of #12453 Part F; a malformed request must fall back to plain text.
    What: the first line ```` ```ta-request ```` opens the fence, a line ```` ``` ````
    followed by nothing but whitespace closes it, and its body must parse. A
    second fence lands inside the first one's body, which then is not JSON, so
    two fences record nothing.
    Test: ``test_requests.ParseTests``.
    """
    m = FENCE_RE.search(text) if isinstance(text, str) else None
    if m is None or len(m.group(1).encode("utf-8")) > MAX_BLOCK:
        return None
    try:
        return validate(json.loads(m.group(1)))
    # #12453: a deeply nested body can raise RecursionError; it records no request, never ends the turn.
    except (ValueError, RecursionError, RequestError):  # JSONDecodeError is a ValueError
        return None


def finished(text: str) -> dict[str, Any]:
    """``finish_turn`` extras for a turn that finished ``done``: ``{"request": ...}`` or nothing."""
    found = parse(text)
    return {"request": found} if found else {}


def _value(field: dict[str, Any], value: Any) -> Any:
    name, kind = field["name"], field["kind"]
    if kind == "bool":
        if not isinstance(value, bool):
            raise RequestError(f"field {name} is true or false")
        return value
    if not isinstance(value, str):
        raise RequestError(f"field {name} is text")
    if kind == "choice" and value not in field["choices"]:
        raise RequestError(f"field {name} is not one of its choices")
    if len(value) > MAX_VALUE:
        raise RequestError(f"field {name} is over {MAX_VALUE} characters")
    if field["required"] and not value.strip():
        raise RequestError(f"field {name} is required")
    return value


def check_values(fields: list[dict[str, Any]], values: Any) -> dict[str, Any]:
    """The answer's values, checked against the stored fields; ``RequestError`` names the first fault.

    What: an object; no unknown names; every required field present; a ``bool``
    is a JSON boolean; ``text`` and ``choice`` are strings, a ``choice`` one of
    its choices, ``text`` at most ``MAX_VALUE``. An optional field may be
    absent or null; it is left out of the result.
    Test: ``test_requests.AnswerFormatTests.test_values_are_checked_against_the_fields``.
    """
    if not isinstance(values, dict):
        raise RequestError("values is an object of field name to value")
    names = {f["name"] for f in fields}
    unknown = sorted(set(values) - names)
    if unknown:
        raise RequestError(f"unknown field {unknown[0]}")
    out: dict[str, Any] = {}
    for f in fields:
        value = values.get(f["name"])
        if value is None:
            if f["required"]:
                raise RequestError(f"field {f['name']} is required")
            continue
        out[f["name"]] = _value(f, value)
    return out


def answer_text(request: dict[str, Any], values: dict[str, Any]) -> str:
    """The owner turn: ``Answer to request <id>:``, then one ``<name>: <JSON value>`` line per field.

    Fields come in the request's order; an absent optional field is ``null``.
    Test: ``test_requests.AnswerFormatTests.test_answer_text_is_the_documented_format``.
    """
    lines = [ANSWER_HEAD.format(id=request["id"])]
    for f in request["fields"]:
        lines.append(f"{f['name']}: {json.dumps(values.get(f['name']), ensure_ascii=False)}")
    return "\n".join(lines)
