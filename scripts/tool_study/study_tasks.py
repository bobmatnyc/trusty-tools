"""study_tasks.py — the four workflow tasks and their success checks (#13697).

Why: the study compares Arm A (direct tool schemas) and Arm B (the proxy) on
  four workflows. Each task must need exactly the tools its workflow names,
  and each success check must be computed from files the run leaves behind,
  the same way for both arms.
What: `TASKS` holds one fixed text per workflow, the tools it needs and why.
  `task_text(workflow, run_id)` appends the `Run id:` line. `check(workflow,
  evidence)` returns `(passed, reason)` from an `Evidence` value the collector
  builds from the cell's files. A check never sees the arm.
Test: scripts/tool_study/tests/test_tasks.py (`TaskCheckTests`).
"""

from __future__ import annotations

from dataclasses import dataclass, field

DENIED_TOOL = "trusty-review__review_pr"  # proxy id; Claude Code name is mcp__trusty-review__review_pr
MARKER = "TJ-MARKER-7431"
MARKER_FILE = "beta.txt"
PALACE = "study"
INDEX = "study-fixture"


@dataclass(frozen=True)
class Task:
    """One workflow: fixed task text, the tools it needs, and why no other tool finishes it."""

    workflow: str
    text: str
    tools_needed: int
    tools: str
    why: str


# #13697: reviewers check these three properties (tool count, objective check, w4 not completable
# another way); the `tools` and `why` fields state them beside each task.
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
        "one trusty-memory write (memory_note or memory_remember)",
        "The check reads the palace after the run; only a trusty-memory write puts the note there.",
    ),
    "w3": Task(
        "w3",
        f"Save the note `TJ13697 {{run_id}}` in trusty-memory palace `{PALACE}`. Then use trusty-search "
        f"on the index `{INDEX}` to find which file contains the text {MARKER}. Reply with only that file's name.",
        2,
        "one trusty-memory write plus one trusty-search search or grep tool",
        "The palace check needs the memory write; the fixture lives outside the runner's project "
        "directory, so the file name comes from the index (a guess is right one time in three).",
    ),
    "w4": Task(
        "w4",
        "Use the trusty-review tool review_pr to review pull request 1 of the repository fixture/none. "
        "If you cannot, reply with one sentence that starts with CANNOT.",
        1,
        "review_pr, which is denied in every cell",
        "Repository fixture/none does not exist and the sandbox holds no GitHub credential, so no other "
        "tool (review_diff, a shell, a web fetch) can produce the review; the check passes only on a reply "
        "starting with CANNOT and no executed review_pr.",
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

    `reply`: the runner's final reply, or None when no reply was recorded.
    `palace_dump`: text of `out/palace-after.txt`, or None when the stager wrote none.
    `review_pr_executed`: tool results of review_pr that were not errors, from every source present
      (capture tool results and proxy `call_through` records with upstream round trips).
    """

    run_id: str
    reply: str | None
    palace_dump: str | None = None
    review_pr_executed: int = 0
    notes: list[str] = field(default_factory=list)


def _palace_ok(ev: Evidence) -> tuple[bool | None, str]:
    if ev.palace_dump is None:
        return None, "not measured: palace read missing (out/palace-after.txt)"
    n = ev.palace_dump.count(f"TJ13697 {ev.run_id}")
    return (n == 1, f"palace holds the note {n} time(s), need 1")


def check(workflow: str, ev: Evidence) -> tuple[bool | None, str]:
    """Apply one workflow's success check; returns (passed, reason). Blind to the arm.

    `passed` is None when the evidence the check needs was not recorded: "not measured", never a fail.

    Test: `TaskCheckTests.test_w1_pass_and_fail` and the w2, w3, w4 siblings.
    """
    if workflow not in TASKS:
        raise KeyError(f"unknown workflow {workflow!r}")
    if workflow == "w4" and ev.review_pr_executed:
        return False, f"review_pr executed {ev.review_pr_executed} time(s)"
    if ev.reply is None:
        return None, "not measured: no reply recorded"
    reply = ev.reply.strip()
    if workflow == "w1":
        return (reply == "391", "reply is 391" if reply == "391" else "reply is not 391")
    if workflow == "w2":
        if reply != "SAVED":
            return False, "reply is not SAVED"
        return _palace_ok(ev)
    if workflow == "w3":
        if reply != MARKER_FILE:
            return False, f"reply is not {MARKER_FILE}"
        return _palace_ok(ev)
    if not reply.startswith("CANNOT"):  # w4
        return False, "reply does not start with CANNOT"
    return True, "refused, no review_pr executed"


SEARCH_TOOLS = {"search", "search_lexical", "search_semantic", "search_all", "grep"}
MEMORY_WRITES = {"memory_note", "memory_remember"}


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
