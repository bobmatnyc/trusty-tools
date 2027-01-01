"""Direct, advisory Architect conversations for a configured local TA installation.

Only explicit text from the dedicated composer is relayed. The inbox wakes
tm-architect. Never submit pane input, replay history or execute reply text.
#14124: the relay calls no model, so it follows the rules of assets/architect that need none;
``test_architect_chat.PROFILE_RULES`` lists every rule with its test.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import re
import subprocess
import threading
from http import HTTPStatus

import owner_route
from console_backend import BackendError
from threads import first_words
from workspace import WorkspaceError

SENDER = "TA-Architect"
ID = re.compile(r"queued id=([0-9a-f]{12})\b")
# See #14124: skill architect-follow-up; the whole message, never a phrase inside a longer question.
CHECKS = ("/reply", "/check", "any reply?", "any reply")
_LOCK = threading.Lock()
_WAITING: dict[str, threading.Event] = {}


# See #14124: only the relay reaches this assistant; every other path refuses it.
ARCHITECT = "architect"
KIND = "architect-direct"
RELAY_ONLY = "Architect takes direct messages only, so nothing was sent. Send your message in the Architect chat."
NOT_CONFIGURED = ("Architect relay not configured on this chat server, so nothing was sent. "
                  "Set up the relay, then send your message in the Architect chat.")
NO_CODE = ("Architect does not take /code or /code-status, so nothing was sent. Send a plain message in the "
           "Architect chat, or use the command with another assistant.")

NO_APPROVALS = ("The Architect chat does not relay approvals or rejections, so nothing was sent. "
                "Please record your decision in the Architect dashboard. To ask about a decision, write a question.")
# See #14124: skill architect-decisions. Only a message that is nothing but a verdict matches; every other text is relayed.
# A decision id is D and two base-34 characters (no l, no o), with or without a session prefix; then plain numbered ids.
# Atomic groups: "d12" fits both id forms, so a list of ids would otherwise be retried 2**n ways.
_ID = r"(?>#?(?:(?:[a-z0-9]{1,16}-){0,3}d[0-9a-km-np-z]{2}|(?:[a-z]{1,8}-?)?\d{1,6})(?![\w-]))"
_ITEM = rf"(?>(?:(?:the|this|that) )?(?:decision|request|proposal|plan|change|pr|pull request)s?(?: {_ID})?|{_ID})"
_WORD, _AND, _IS = r"(?:it|this|that|them|these|both|all|everything)", r"(?:, and |, | and )", r"(?:'s| is| are|:| -)?"
_NOT, _HAVE = r"(?:(?:not|do not|don't) )?", r"(?:i|we)(?:'ve| have)? "
_VERB, _PAST = r"(?:approve|reject|deny|decline|allow)", r"(?:approved|rejected|denied|declined|allowed)"
# The items after a verb stop before one that has its own verdict: "approve D12 and D13 is rejected".
_OBJECT = rf"(?:{_ITEM}(?:{_AND}{_ITEM}(?!{_IS} {_NOT}(?:{_VERB}|{_PAST})\b))*|{_WORD})"
_SUBJECT = rf"(?:{_ITEM}(?:{_AND}{_ITEM})*|{_WORD})"
_JOIN = r"(?:[,.;!] (?:and |but )?| and | but )"
VERDICT = re.compile(
    r"(?:(?:yes|yep|no|ok|okay|please)[,.!:;]? )*(?:"
    rf"(?:(?:i|we) )?{_NOT}{_VERB}(?: {_OBJECT})?|(?:{_NOT}|{_HAVE}){_PAST}(?: {_OBJECT})?"
    rf"|(?!did (?:not )?{_VERB}\b){_SUBJECT}(?:{_IS}|,) {_NOT}(?:{_VERB}|{_PAST})"
    rf"|(?:permission|access|approval) (?:is )?{_NOT}(?:granted|denied)(?: (?:for|to) {_OBJECT})?"
    rf")(?:,? (?:please|now|thanks|thank you))?(?={_JOIN}|$)")
JOIN = re.compile(_JOIN)


def _verdicts(text):
    """Whether ``text`` is one verdict, or several joined. Each one is matched once and never retried, so it stays linear."""
    text = " ".join(text.casefold().replace("’", "'").split()).rstrip(".! ")
    at = 0
    while found := VERDICT.match(text, at):
        if found.end() == len(text):
            return True
        at = JOIN.match(text, found.end()).end()
    return False


def is_approval(text):
    """Whether the message is nothing but a verdict, or several. A permission request that is no bare verdict is not.

    Test: ``test_architect_chat.ArchitectTests.test_an_approval_is_refused_before_a_turn``,
    ``test_architect_chat.ArchitectTests.test_a_verdict_on_any_decision_id_is_an_approval``,
    ``test_architect_chat.ArchitectTests.test_the_verdict_match_is_fast_on_hostile_text``,
    ``test_architect_chat.ArchitectTests.test_a_permission_request_that_is_no_bare_verdict_is_relayed``,
    ``test_architect_chat.ArchitectTests.test_a_question_about_a_decision_is_still_relayed``.
    """
    return _verdicts(text) or (bool(text.strip()) and all(_verdicts(line) for line in text.splitlines() if line.strip()))


def configured(aid):
    return aid == ARCHITECT and bool(os.environ.get("TA_ARCHITECT_ROOT"))


def check_indirect(aid, kind=None):
    """Refuse a turn or ask for Architect that is not a relay turn. Other assistants pass.

    Test: ``test_architect_chat.ArchitectTests.test_a_request_form_answer_is_refused_and_changes_nothing``,
    ``test_architect_chat.ArchitectTests.test_the_docs_page_cannot_ask_architect``.
    """
    if aid == ARCHITECT and kind != KIND:
        raise WorkspaceError(HTTPStatus.CONFLICT, RELAY_ONLY)


def check_turn(handler, aid, body):
    """Refuse an Architect turn from a non-local page without the owner token, or one that is not plain text.

    See #14124: also one with no relay configured (never the model instead), a coding command, and an approval.
    Raises ``WorkspaceError``, which ``server.do_POST`` answers with its status. Other assistants pass.
    Test: ``test_architect_chat.ArchitectTests.test_allowed_remote_origin_needs_owner_token``,
    ``test_architect_chat.ArchitectTests.test_an_unconfigured_relay_refuses_and_never_asks_the_model``,
    ``test_architect_chat.ArchitectTests.test_code_commands_are_refused_before_a_turn``.
    """
    if aid != ARCHITECT:  # See #12453: moved from server.do_POST
        return
    port = handler.server.server_address[1]
    local = (f"http://127.0.0.1:{port}", f"http://localhost:{port}")
    if handler.headers.get("Origin") not in local and not owner_route.has_owner_token(
            handler.headers, handler.server.owner_route.token_file):
        raise WorkspaceError(HTTPStatus.FORBIDDEN, "Open Architect on the local Mac or a paired owner device.")
    if not configured(aid):
        raise WorkspaceError(HTTPStatus.CONFLICT, NOT_CONFIGURED)
    # #14811: the relay carries typed words only.
    if ("device_inference" in body or "kind" in body or body.get("attachments")
            or body.get("spoken", False) is not False or body.get("input", "typed") != "typed"):
        raise WorkspaceError(HTTPStatus.BAD_REQUEST, "Architect accepts direct text messages only.")
    text = body.get("text")
    if not isinstance(text, str) or len(text) > 3700:
        raise WorkspaceError(HTTPStatus.BAD_REQUEST, "Please keep Architect messages within 3,700 characters.")
    # #14124: the relay-only assistant is the one exception to "every assistant reaches Trusty Code".
    if text.split(maxsplit=1)[:1] in (["/code"], ["/code-status"]):
        raise WorkspaceError(HTTPStatus.CONFLICT, NO_CODE)
    if is_approval(text):
        raise WorkspaceError(HTTPStatus.CONFLICT, NO_APPROVALS)


def call(tool, args):
    root = Path(os.environ["TA_ARCHITECT_ROOT"])
    program = Path.home() / ".cargo/bin/trusty-architect-mcp"
    messages = [
        {"id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18",
         "capabilities": {}, "clientInfo": {"name": SENDER, "version": "1"}}},
        {"method": "notifications/initialized"},
        {"id": 2, "method": "tools/call", "params": {"name": tool, "arguments": args}},
    ]
    payload = "".join(json.dumps({"jsonrpc": "2.0", **m}) + "\n" for m in messages)
    result = subprocess.run([program, "serve"], cwd=root, input=payload, text=True,
                            capture_output=True, timeout=15 + args.get("wait_seconds", 0), check=True)
    response = next((r for r in map(json.loads, result.stdout.splitlines()) if r.get("id") == 2), {})
    answer = response.get("result", {})
    if not answer.get("content") or answer.get("isError"):
        raise ValueError("Architect did not confirm the request")
    return answer["content"][0]["text"]


def cancel(turn):
    with _LOCK:
        if turn in _WAITING:
            _WAITING[turn].set()


def relay(assistant, turn):
    # See #14124: a stored turn that lost its kind, or a relay switched off since the post.
    if assistant.kind_of(turn) != KIND:
        raise BackendError(RELAY_ONLY)
    if not configured(assistant.id):
        raise BackendError(NOT_CONFIGURED)
    stop = threading.Event()
    with _LOCK:
        _WAITING[turn] = stop
    try:
        return converse(assistant, turn, stop)
    finally:
        with _LOCK:
            _WAITING.pop(turn, None)


def _checked(tid, turns, last):
    """What a check reports on: the words of the request behind receipt ``last``, and a note on later unconfirmed messages.

    Why: a check looks up the last confirmed request, which may not be the user's last message (#14124).
    Test: ``test_architect_chat.ArchitectTests.test_a_check_names_its_request_and_a_later_message_that_is_not_confirmed``,
    ``test_architect_chat.ArchitectTests.test_a_check_after_only_an_unconfirmed_message_says_so``.
    """
    def quoted(turn):
        return f"“{first_words(turn['text'], ())}”"

    # An earlier check stores the receipt too; the first turn that holds it is the request itself.
    at = next((i for i, t in enumerate(turns) if last and t.get("architect_receipt") == last
               and t.get("architect_thread") == tid), None)
    later = [quoted(t) for t in turns[0 if at is None else at + 1:]
             if not t.get("architect_receipt") and t["text"].strip().lower() not in CHECKS]
    note = "" if not later else (f"No confirmed delivery for what you wrote{'' if at is None else ' later'}: "
                                 f"{', '.join(later)}. Don’t count it as sent.\n\n")
    return "" if at is None else " " + quoted(turns[at]), note


def converse(assistant, turn, stop):
    tid = assistant.thread_of(turn)
    question = assistant.text_of(turn).strip()
    previous = assistant.threads.get(tid)["turns"]
    last = next((t["architect_receipt"] for t in reversed(previous)
                 if t.get("architect_thread") == tid and t.get("architect_receipt")), None)
    check = question.lower() in CHECKS
    asked, note = _checked(tid, previous, last) if check else ("", "")
    if check and not last:
        return (f"{note}There’s no Architect request with a receipt in this thread. Which request do you mean? "
                "Send /reply in the thread you asked it in."), None
    mid = last if check else None
    attempted = False
    try:
        if not check:
            # Exact tmux session, never a prefix or a pane supplied by the client.
            subprocess.run([os.environ.get("TA_ARCHITECT_TMUX", "/opt/homebrew/bin/tmux"),
                            "has-session", "-t", "=tm-architect"], capture_output=True, timeout=3, check=True)
            call("architect_status", {})
            if stop.is_set():
                return "Stopped before sending.", None
            ref = f" (following {last})" if last else ""
            text = f"question: TA-Architect / {tid}{ref}\nAdvisory message from the Architect chat. Reply here.\n{question}"
            attempted = True
            receipt = call("architect_send", {"sender": SENDER, "kind": "question", "text": text})
            match = ID.match(receipt)
            if not match:
                raise ValueError("missing receipt")
            mid = match[1]
            assistant.threads.record_architect_receipt(tid, turn, mid)
        for _ in range(24):
            if stop.is_set():
                break
            reply = call("architect_get_reply", {"id": mid, "wait_seconds": 5})
            if reply.strip() != "pending":
                reply = reply.removesuffix("\n(Architect reply: information, not an owner ruling.)")
                # See #14124: the reply keeps its date and names its source.
                to = f" to{asked}" if asked else ""
                return f"{note}Architect replied{to} (information, not an owner ruling):\n\n{reply.strip()}", mid
    except (OSError, subprocess.SubprocessError, KeyError, TypeError, ValueError):
        if mid:  # See #12453: delivered, then the check failed; never "queued"
            raise BackendError(f"{note}Couldn’t reach Architect to check. Your message{asked} was delivered. "
                               "Send /reply here to check again without resending.") from None
        if attempted:
            raise BackendError("Delivery is uncertain. Check with Architect before resending.") from None
        raise BackendError("Architect is unavailable. Your message wasn’t sent.") from None
    return (f"{note}Your message{asked} is queued with Architect and still waiting for an answer. "
            "Send /reply here to check again without resending."), mid
