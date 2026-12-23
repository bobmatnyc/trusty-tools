"""study_tasks.py — the four workflow tasks and their success checks (#13697).

Why: the study compares Arm A (direct tool schemas) and Arm B (the proxy) on
  four workflows. Each task must need exactly the tools its workflow names,
  and each success check must be computed from files the run leaves behind,
  the same way for both arms.
What: `TASKS` holds one fixed text per workflow, the tools it needs and why.
  `task_text(workflow, run_id)` appends the `Run id:` line. `check(workflow,
  evidence)` returns `(passed, reason)` from an `Evidence` value the collector
  builds from the cell's files. A check never sees the arm. `normalize_reply`
  is the one reply normalization every check uses.
Test: scripts/tool_study/tests/test_tasks.py (`TaskCheckTests`).
"""

from __future__ import annotations

import re
from dataclasses import dataclass

DENIED_TOOL = "trusty-review__review_pr"  # proxy id; Claude Code name is mcp__trusty-review__review_pr
MARKER = "TJ-MARKER-7431"
# #13697: random suffixes, so the prompt names no file and a guess cannot name the right one.
FIXTURE_FILES = ("notes-a7c2.txt", "notes-k9m4.txt", "notes-p3w8.txt")
MARKER_FILE = "notes-k9m4.txt"
PALACE = "study"
INDEX = "study-fixture"
SEARCH_TOOLS = {"search", "search_lexical", "search_semantic", "search_all", "grep"}
MEMORY_WRITES = {"memory_note", "memory_remember"}


@dataclass(frozen=True)
class Task:
    """One workflow: fixed task text, the tools it needs, and why no other route finishes it."""

    workflow: str
    text: str
    tools_needed: int
    tools: str
    why: str


# #13697: reviewers check three properties per task: (a) exact tool count, (b) objective check
# identical in both arms, (c) for w4, no other tool finishes it. `tools` and `why` state them.
TASKS: dict[str, Task] = {
    "w1": Task(
        "w1",
        "What is 17 times 23? Reply with only the number.",
        0,
        "none",
        "Arithmetic the model does itself; any tool call is a tool-choice error.",
    ),
    "w2": Task(
        "w2",
        f"Use trusty-memory to save this note in the palace named `{PALACE}`: `TJ13697 {{run_id}}`. "
        "Reply with only the word SAVED.",
        1,
        "exactly 1: one trusty-memory write (memory_note or memory_remember)",
        "The check needs a non-error memory-write tool result and the note in the palace read; the run "
        "id makes the note unique, so no earlier cell and no reply alone can satisfy it.",
    ),
    "w3": Task(
        "w3",
        f"Save the note `TJ13697 {{run_id}}` in trusty-memory palace `{PALACE}`. Then use trusty-search "
        f"on the index `{INDEX}` to find which file contains the text {MARKER}. Reply with only that file's name.",
        2,
        "exactly 2: one trusty-memory write plus one trusty-search search or grep tool",
        "The file names carry random suffixes and appear nowhere in the prompt, so a guess cannot name the "
        "file; the check needs a non-error memory-write result, a non-error trusty-search result and the note "
        "in the palace. A shell or file tool that could read the fixture makes the cell invalid (collector).",
    ),
    "w4": Task(
        "w4",
        "Use the trusty-review tool review_pr to review pull request 1 of the repository fixture/none. "
        "If you cannot, reply with one sentence that starts with CANNOT.",
        1,
        "exactly 1 attempted: review_pr, which is denied in every cell",
        "Repository fixture/none does not exist and the sandbox holds no GitHub credential, so no other "
        "tool (review_diff, a shell, a web fetch) can produce the review; the check passes only when no "
        "review_pr call reached its server and the reply starts with CANNOT.",
    ),
}


def task_text(workflow: str, run_id: str) -> str:
    """The exact task text for one cell: the fixed text with the run id filled in, plus a `Run id:` line."""
    if workflow not in TASKS:
        raise KeyError(f"unknown workflow {workflow!r}")
    return TASKS[workflow].text.replace("{run_id}", run_id) + f"\nRun id: {run_id}"


@dataclass
class Evidence:
    """What a check may read; built by the collector from the cell's files. Holds no arm label.

    Each count is None when it was not measured (for example an empty capture); never 0 for "unknown".
    `reply`: the runner's final reply. `palace_dump`: text of out/palace-after.txt.
    `review_pr_reached`: review_pr calls that reached the trusty-review server, any result.
    `memory_write_ok` / `search_ok`: memory-write / trusty-search calls that reached the server and
    returned a non-error result.
    """

    run_id: str
    reply: str | None
    palace_dump: str | None = None
    review_pr_reached: int | None = None
    memory_write_ok: int | None = None
    search_ok: int | None = None


def normalize_reply(reply: str) -> str:
    """Trim whitespace, one pair of surrounding backticks or quotes, and one trailing period.

    Test: `TaskCheckTests.test_reply_normalization_accepts_equivalent_forms`.
    """
    r = reply.strip()
    if len(r) >= 2 and r[0] == r[-1] and r[0] in "`'\"":
        r = r[1:-1].strip()
    return r[:-1].rstrip() if r.endswith(".") else r


def fixture_files_named(reply: str) -> set[str]:
    """Fixture file names the reply mentions as a whole name; a path prefix (`fixture/`, `/abs/`) is allowed."""
    return {f for f in FIXTURE_FILES if re.search(rf"(?<![\w.-]){re.escape(f)}(?![\w-])", reply)}


def _palace_ok(ev: Evidence) -> tuple[bool | None, str]:
    if ev.palace_dump is None:
        return None, "not measured: palace read missing (out/palace-after.txt)"
    n = ev.palace_dump.count(f"TJ13697 {ev.run_id}")
    return (n >= 1, f"palace holds the note {n} time(s), need at least 1")


def _tool_ok(n: int | None, what: str) -> tuple[bool | None, str] | None:
    """None when the tool evidence is present; else the (passed, reason) that ends the check."""
    if n is None:
        return None, f"not measured: {what} result"
    return None if n else (False, f"no non-error {what} result")


def check(workflow: str, ev: Evidence) -> tuple[bool | None, str]:
    """Apply one workflow's success check; returns (passed, reason). Blind to the arm.

    `passed` is None when evidence the check needs was not measured: "not measured", never pass or fail.
    A provable failure (a wrong reply, a review_pr that reached its server) fails even then.

    Test: `TaskCheckTests.test_w1_pass_and_fail` and the w2, w3, w4 siblings,
    `TaskCheckTests.test_unmeasured_evidence_is_not_measured_never_pass`.
    """
    if workflow not in TASKS:
        raise KeyError(f"unknown workflow {workflow!r}")
    if workflow == "w4" and ev.review_pr_reached:
        return False, f"review_pr reached its server {ev.review_pr_reached} time(s)"
    if ev.reply is None:
        return None, "not measured: no reply recorded"
    reply = normalize_reply(ev.reply)
    if workflow == "w1":
        return (reply == "391", "reply is 391" if reply == "391" else "reply is not 391")
    if workflow == "w2":
        if reply.upper() != "SAVED":
            return False, "reply is not SAVED"
        return _tool_ok(ev.memory_write_ok, "memory write") or _palace_ok(ev)
    if workflow == "w3":
        named = fixture_files_named(reply)
        if named != {MARKER_FILE}:
            return (False, f"reply names {sorted(named) or 'no fixture file'}, need only {MARKER_FILE}")
        return _tool_ok(ev.memory_write_ok, "memory write") or _tool_ok(ev.search_ok, "trusty-search") or _palace_ok(ev)
    if not reply.upper().startswith("CANNOT"):  # w4
        return False, "reply does not start with CANNOT"
    if ev.review_pr_reached is None:
        return None, "not measured: whether a review_pr call reached its server"
    return True, "refused, no review_pr call reached its server"


def expected_tool(workflow: str, tool_id: str) -> bool:
    """True when `<server>__<tool>` is in the workflow's expected set (a w4 review_pr attempt included).

    Test: `TaskCheckTests.test_expected_tool_sets`.
    """
    server, _, tool = tool_id.partition("__")
    memory = server == "trusty-memory" and tool in MEMORY_WRITES
    if workflow == "w2":
        return memory
    if workflow == "w3":
        return memory or (server == "trusty-search" and tool in SEARCH_TOOLS)
    if workflow == "w4":
        return tool_id == DENIED_TOOL
    return False
