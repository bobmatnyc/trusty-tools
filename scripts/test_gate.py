#!/usr/bin/env python3
"""test_gate.py: plan the required checks for a change, then judge results against that plan.

Why: DOC-98 fixes which checks each tier requires. Gate rows on the build hosts
  and GitHub CI need one tool that says which checks a change owes and refuses a
  pass when one is absent, stale or red (#14204, tier rules in #14170).
What: `plan` reads a clean checkout whose HEAD is the head sha and writes a plan.
  The test scope comes from scripts/select-test-crates.sh, which this file calls
  and never copies. The CI toolchains and the clippy and MSRV commands come from
  the ci.yml of the tree under test. `verify` reads a plan and one row results
  file and writes a verdict. Neither command runs a check.
Exit: 0 pass, 1 failed check, 2 usage, 3 missing check, 4 stale result,
  5 unknown impact or unreadable input. A plan with a known scope exits 0.
  A path the selector has no rule for holds a pr or combined plan with 5 (#14240).
  With several findings the first of 5, 1, 4, 3 decides.
Spec: docs/specs/DOC-98-tiered-testing.md, section 9.
Test: scripts/test_gate_selftest.sh
"""

import argparse
import sys
from pathlib import Path

sys.dont_write_bytecode = True  # leave no __pycache__ in the checkout
sys.path.insert(0, str(Path(__file__).resolve().parent / "lib"))

from gate_common import dumps  # noqa: E402
from gate_plan import build_plan  # noqa: E402
from gate_verify import EXITS, build_verdict  # noqa: E402


def show_plan(plan):
    impact = plan["impact"]
    print(f"test-gate plan: tier {plan['tier']}, impact {impact['state']}: {impact['reason']}")
    for path in impact.get("wide_paths", []):
        print(f"  selects every crate: {path}")
    for path in impact.get("unclassified_paths", []):
        print(f"  unclassified: {path}")
    for check in plan["checks"]:
        print(f"  {'required' if check['required'] else 'optional'}  {check['id']}  "
              f"[{check['toolchain']}]  {check['command']}")


def show_verdict(verdict):
    print(f"test-gate verdict: {verdict['state']} (exit {verdict['exit']}) {verdict['reason']}")
    for check in verdict["checks"]:
        mark = "" if check["required"] else " (optional: a failure decides, its absence does not)"
        seconds = check.get("seconds")
        print(f"  {check['state']:8}{check['id']}{mark}  {check.get('source') or '-'}  "
              f"{'-' if seconds is None else seconds}s  {check['why'] or ''}")
    proofs = verdict.get("proofs_declared")
    print(f"  proofs declared: {proofs or 'none'}")
    for step in verdict["extra_steps"]:
        print(f"  extra   {step['step']}  exit {step['exit_code']}{'  RED' if step['red'] else ''}")


def main(argv=None):
    parser = argparse.ArgumentParser(description="Plan required checks, or verify results against a plan.")
    sub = parser.add_subparsers(dest="mode", required=True)
    plan = sub.add_parser("plan", help="write the plan; runs no check")
    plan.add_argument("--repo", required=True, help="top of a clean checkout at the head commit")
    plan.add_argument("--base", required=True, help="full sha, an ancestor of head")
    plan.add_argument("--head", required=True, help="full sha")
    plan.add_argument("--tier", required=True, choices=("pr", "combined", "full"))
    plan.add_argument("--proof", nargs=3, action="append", default=[],
                      metavar=("RED_COMMIT", "TEST", "COMMAND"), help="declare a red-then-green proof")
    plan.add_argument("--reuse-from", action="append", default=[], metavar="COMMIT",
                      help="full sha of another commit whose crate results may be reused")
    verify = sub.add_parser("verify", help="judge a results file against a plan")
    verify.add_argument("--plan", required=True)
    verify.add_argument("--results", required=True)
    for command in (plan, verify):
        command.add_argument("--out", required=True, help="file to write")
    args = parser.parse_args(argv)
    try:
        if args.mode == "plan":
            value = build_plan(args.repo, args.base, args.head, args.tier, args.proof, args.reuse_from)
            Path(args.out).write_text(dumps(value), encoding="utf-8")
            show_plan(value)
            return EXITS["unknown"] if value["impact"]["state"] == "unknown" else 0
        value = build_verdict(args.plan, args.results)
        Path(args.out).write_text(dumps(value), encoding="utf-8")
        show_verdict(value)
        return value["exit"]
    except Exception as err:  # exit 1 means a failed check; an internal error is doubt
        print(f"test-gate: internal error: {type(err).__name__}: {err}", file=sys.stderr)
        return EXITS["unknown"]


if __name__ == "__main__":
    sys.exit(main())
