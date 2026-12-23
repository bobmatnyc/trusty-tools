"""Present public chat prose only. Never submit a TA form or action from Telegram."""

import json
import re

LIMIT = 3800
_REVIEW = "There’s a pending action. Please review it in Trusty Assistants. Nothing was approved here."
_FORM = re.compile(r"`{3,}[ \t]*ta-request\b", re.IGNORECASE)
_PENDING = re.compile(r"pending[ \t]+action", re.IGNORECASE)


def visible_reply(answer):
    if _PENDING.search(answer):
        return _REVIEW
    form = _FORM.search(answer)
    if form:
        # Keep the assistant's conversational lead-in. Field values, IDs and
        # trailing metadata are private, even when a fence is incomplete.
        lead = answer[: form.start()].strip()
        if lead:
            return lead
        block = answer[form.end() :].partition("```")[0].strip()
        if len(block) <= 8192:
            try:
                data = json.loads(block)
            except (ValueError, RecursionError):
                data = None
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
                        isinstance(f, dict) and f.get("kind") == "text"
                        for f in data["fields"]
                    )
                ):
                    return question.strip()
        return "I couldn’t display that question. Ask me to rephrase it here as plain text."
    return answer.strip() or "I didn’t get a text response. Please try again."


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
