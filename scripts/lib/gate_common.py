"""Shared parts of the test gate, scripts/test_gate.py (#14204).

What: file digests, the comparable form of a command, and the toolchain rule.
Test: scripts/test_gate_selftest.sh
"""

import hashlib
import json
import re
import shlex

PLAN_SCHEMA = "test-gate-plan/1"
GUI = "trusty-code-gui"
NOTE = "select-test-crates: note: "
HOLD_EXIT = 10  # the selector's exit code for an unclassified path
HELD_PATH = "select-test-crates: unclassified path: "
SHA = re.compile(r"[0-9a-f]{40}")


class Doubt(Exception):
    """An input the gate cannot judge. It always ends in exit 5."""


class Unclassified(Doubt):
    """The selector holds: no rule knows these changed paths (#14240)."""

    def __init__(self, paths):
        super().__init__(f"{len(paths)} unclassified path(s): {', '.join(paths)}; add a rule and a selftest case "
                         "for each to scripts/select-test-crates.sh, then plan again")
        self.paths = paths


def dumps(value):
    return json.dumps(value, indent=2, sort_keys=True) + "\n"


def warnings_of(stderr):
    """The selector's stderr without its notes, which explain a rule and report no failure (#14170)."""
    return [line for line in stderr.splitlines() if line and not line.startswith(NOTE)]


def digest(plan):
    body = {k: v for k, v in plan.items() if k != "plan_id"}
    return hashlib.sha256(dumps(body).encode()).hexdigest()


def parse_command(text):
    """Return `(toolchain or None, comparable form)` of one command line.

    `+toolchain` moves to the first slot. `--locked` is dropped: it can only
    refuse to run, never change what runs. Option order does not matter.
    """
    try:
        words = shlex.split(text)
    except ValueError as err:
        raise Doubt(f"command cannot be parsed: {err}")
    if words[:1] != ["cargo"]:
        return None, ("other", tuple(words))
    words, toolchain = words[1:], None
    if words and words[0].startswith("+"):
        toolchain, words = words[0][1:], words[1:]
    split = words.index("--") if "--" in words else len(words)
    head, tail = words[:split], tuple(words[split + 1:])
    # A word without a dash belongs to the option before it, in its order.
    short = {"-p": "--package", "-F": "--features"}
    options, i = [], 1
    while i < len(head):
        name, eq, value = head[i].partition("=")
        name = short.get(name, name)
        if name in ("--package", "--exclude", "--features"):
            if not eq:
                i += 1
                value = head[i] if i < len(head) else ""
            options += [(name, v) for v in value.replace(",", " ").split()] or [(name, "")]
        elif head[i].startswith("-"):
            options.append((head[i], ""))
        else:
            last = options.pop() if options else ("", "")
            options.append((last[0], f"{last[1]} {head[i]}"))
        i += 1
    return toolchain, ("cargo", head[0] if head else "", tuple(sorted(o for o in options if o != ("--locked", ""))), tail)


def toolchain_ok(want, minimum, got):
    """`1.94` takes any 1.94.x, `1.98.1` only itself, `stable` any release from `minimum` on."""
    if got == want:
        return True
    if not re.fullmatch(r"\d+\.\d+(\.\d+)?", got):
        return False
    number = tuple(int(n) for n in got.split("."))
    if want == "stable":
        return number >= tuple(int(n) for n in minimum.split("."))
    return want.count(".") == 1 and got.startswith(want + ".")
