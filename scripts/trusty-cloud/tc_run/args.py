"""The command line of `tc-run`: every verb's arguments and their defaults (#14140).

The five options that a session template may also set have no default here: `resolve` gives each its value (#14197).
Test: `tests.test_nodes.CliTest`, `tests.test_completion.RuleTest`.
"""
# #14187: split from cli.py for the 500-line cap.

from __future__ import annotations

import argparse
import os
from typing import Any

from . import completion

DEFAULT_MODEL_ID = "us.amazon.ergo-1.0"
DEFAULT_SIGNER_PORT = 8711
MAX_DEADLINE_MIN = 30.0     # #14140: the signer's MAX_DEADLINE_MIN; no run outlives its signer
DEFAULT_BUDGET_USD = 3.0
DEFAULT_PM_MAX_TURNS = 1000  # #14192: high enough that the budget or the deadline ends a run first (tcode's own: 8)

# #14197: what a session template may set, with the value that holds when nothing sets it.
TEMPLATED: dict[str, Any] = {"model_id": DEFAULT_MODEL_ID, "deadline_min": MAX_DEADLINE_MIN,
                             "budget_usd": DEFAULT_BUDGET_USD, "pm_max_turns": DEFAULT_PM_MAX_TURNS, "image": None}


def resolve(args: argparse.Namespace, values: dict[str, Any]) -> dict[str, str]:
    """Fill in each option no flag gave: the template, then `$TC_IMAGE`, then the built-in value. Returns what gave each."""
    sources = {}
    for option, builtin in TEMPLATED.items():
        env = os.environ.get("TC_IMAGE") if option == "image" else None
        if getattr(args, option) is not None:
            sources[option] = "flag"
        elif option in values:
            sources[option] = "template"
            setattr(args, option, values[option])
        else:
            sources[option] = "default" if env is None else "env"
            setattr(args, option, builtin if env is None else env)
    return sources


def parser() -> argparse.ArgumentParser:
    """The parser of every verb."""
    p = argparse.ArgumentParser(prog="tc-run", description="Drive one trusty-cloud session.")
    sub = p.add_subparsers(dest="verb", required=True)
    s = sub.add_parser("start", help="start a run; prints the run id")
    s.add_argument("--node", choices=["evo", "aws", "local"], required=True)
    s.add_argument("--repo", required=True, help="local git path or clone URL")
    s.add_argument("--sha", required=True)
    s.add_argument("--template", metavar="FOLDER", help="a session template: a folder with template.toml and optionally "
                   "CLAUDE.md; a flag wins over it. See README.md, 'Session templates'")
    task = s.add_mutually_exclusive_group(required=True)
    task.add_argument("--task")
    task.add_argument("--task-file", help="read the task text from this file (no shell quoting)")
    s.add_argument("--test", required=True, help="test command, run in a separate step")
    s.add_argument("--model", choices=["mock", "live", "fake-upstream"], default="mock",
                   help="model path; fake-upstream is a rehearsal through the signer to fake_bedrock.py")
    s.add_argument("--model-id", help=f"Bedrock model for PM and coder (default {DEFAULT_MODEL_ID})")
    s.add_argument("--mock-mode", default="echo", help="TCODE_MOCK_LLM value for --model mock")
    s.add_argument("--signer-url", help="the coder's signer endpoint for --model live (no credential here)")
    s.add_argument("--signer-port", type=int, default=None,
                   help="the signer's port on the Studio (ssh -R target); default: the port in the signer log's "
                        "start line (start the signer with --port 0), else 8711")
    s.add_argument("--signer-log", help="the signer's JSON log on the Studio; the driver stops the run on its stops")
    s.add_argument("--fwd-image", help="forwarder sidecar image with python3 3.11+ (live on the node)")
    s.add_argument("--fwd-idle-s", type=float, default=300.0,
                   help="forwarder idle timeout in seconds: the client timeout of a silent call (default 300)")
    s.add_argument("--region", default="us-east-1")
    s.add_argument("--image", help="coding image (or $TC_IMAGE)")
    s.add_argument("--test-image", help="builder/test image; required for --node evo, not used by --node local")
    s.add_argument("--cpus", help="container CPU limit, e.g. 2")
    s.add_argument("--memory", help="container memory limit, e.g. 4g")
    s.add_argument("--deadline-min", type=float,
                   help=f"enforced stop (default and most {MAX_DEADLINE_MIN:g})")
    s.add_argument("--follow-up-wait-s", type=float, default=completion.DEFAULT_WAIT_S,
                   help="how long a run whose last task has ended waits for a send, follow-up, cancel or finalize "
                        f"before it finalizes and tears down by itself (default {completion.DEFAULT_WAIT_S:g}, "
                        f"most {completion.MAX_WAIT_S:g})")
    s.add_argument("--budget-usd", type=float,
                   help=f"recorded; with --template a hard cap on the signer's budget (default {DEFAULT_BUDGET_USD:g})")
    s.add_argument("--pm-max-turns", type=int,
                   help=f"most model turns of the PM per task (default {DEFAULT_PM_MAX_TURNS}); tcode caps each "
                        "delegated worker by itself")
    s.add_argument("--wait-s", type=float, default=600.0, help="how long start waits for a session")
    w = sub.add_parser("watch", help="print events by rising seq")
    w.add_argument("run_id")
    w.add_argument("--after-seq", type=int, default=-1)
    w.add_argument("--follow", action="store_true", help="keep printing until the current task ends")
    w.add_argument("--json", action="store_true", help="raw envelopes")
    for verb, text in (("send", True), ("follow-up", True), ("cancel", False), ("stop", False),
                       ("finalize", False), ("status", False), ("teardown", False)):
        v = sub.add_parser(verb)
        v.add_argument("run_id")
        if text:
            v.add_argument("text", nargs="?")
            v.add_argument("--text-file", help="read the text from this file (no shell quoting)")
        if verb == "send":
            v.add_argument("--after-event", metavar="KIND[:TOOL]",
                           help="send only once this event is in the run's events, e.g. tool_started:bash")
            v.add_argument("--wait-s", type=float, default=300.0, help="how long --after-event waits")
    c = sub.add_parser("cleanup", help="remove what carries the run label; record it")
    which = c.add_mutually_exclusive_group(required=True)
    which.add_argument("run_id", nargs="?")
    which.add_argument("--all", action="store_true", help="every run's labelled containers and volumes on the node")
    a = sub.add_parser("_agent", help=argparse.SUPPRESS)
    a.add_argument("run_dir")
    return p
