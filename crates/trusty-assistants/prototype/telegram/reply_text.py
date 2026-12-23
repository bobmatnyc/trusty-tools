"""Present public chat prose only. Never submit a TA form or action from Telegram."""

import json
import re

LIMIT = 3800
_REVIEW = "There’s a pending action. Please review it in Trusty Assistants. Nothing was approved here."
_FORM = re.compile(r"`{3,}[ \t]*ta-request\b", re.IGNORECASE)
_PENDING = re.compile(r"Pending action \S+ \(reply yes to approve\):")
_CLOSE = re.compile(r"^[ \t]*```[ \t]*\r?$", re.MULTILINE)
_TITLE = re.compile(r"(?im)^thread-name:[^\n]*\Z")


def visible_reply(answer):
    # Check the engine's approval header before splitting into messages.
    if _PENDING.search(answer):
        return _REVIEW
    form = _FORM.search(answer)
    if not form:
        return answer.strip() or "I didn’t get a text response. Please try again."

    prose = []
    start = 0
    question = ""
    while form:
        prose.append(answer[start : form.start()].strip())
        close = _CLOSE.search(answer, form.end())
        if not close:
            break
        block = answer[form.end() : close.start()].strip()
        if not prose[0] and not question:
            question = text_question(block)
        start = close.end()
        form = _FORM.search(answer, start)
        if not form:
            prose.append(_TITLE.sub("", answer[start:].strip()).strip())
    if question:
        prose.insert(0, question)
    return "\n\n".join(item for item in prose if item) or (
        "I couldn’t display that question. Ask me to rephrase it here as plain text."
    )


def text_question(block):
    if len(block) > 8192:
        return ""
    try:
        data = json.loads(block)
    except (ValueError, RecursionError):
        return ""
    if isinstance(data, dict) and set(data) == {"id", "question", "fields"}:
        question = data["question"]
        if (
            isinstance(question, str)
            and 0 < len(question.strip()) <= 1000
            and not _FORM.search(question)
            and not _PENDING.search(question)
            and isinstance(data["fields"], list)
            and data["fields"]
            and all(
                isinstance(f, dict) and f.get("kind") == "text" for f in data["fields"]
            )
        ):
            return question.strip()
    return ""


def parts(text):
    """Keep paragraphs together where possible."""
    while len(text) > LIMIT:
        end = LIMIT
        for separator in ("\n\n", "\n", " "):
            pos = text.rfind(separator, LIMIT // 2, LIMIT)
            if pos >= 0:
                end = pos
                break
        chunk = text[:end].rstrip()
        if chunk:
            yield chunk
        text = text[end:].lstrip()
    if text:
        yield text
