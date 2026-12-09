#!/usr/bin/env python3
"""Decide whether a GitHub issue carries the labels TICKETING.md requires.

Why: new issues filed outside the ticketing agent miss their type, component or
  workstream label. The workflow `.github/workflows/issue-label-check.yml` flags
  them; this script is its decision function, kept free of network access so
  `scripts/check_issue_labels_selftest.sh` can plant cases against it.

What: reads TICKETING.md (label lists), the issue JSON and the comments JSON,
  prints `key=value` lines. `decision=` is `pass`, `fail` or `exempt`;
  `action=` is `none`, `flag` or `clear`, which the workflow performs.
  Rule: exactly one type label (legacy `type:*` counts as a type), at least one
  component label (a TICKETING.md crate or subsystem label, or `area:*`) or a
  comment starting `no-component-label:`, and at least one `ws/*` label.

Test: scripts/check_issue_labels_selftest.sh

Run with `python3 -I`. Exit 0 on any decision; exit 2 on bad input.
"""

import argparse
import json
import re
import sys

MARKER = "<!-- issue-label-check -->"
FLAG_LABEL = "needs-triage"
EXEMPT_LABELS = {"ci-red-main", "auto-reported", "version-drift-main"}
NO_COMPONENT_PREFIX = "no-component-label:"
PASS_LINE = "Issue label check: this issue now has the required labels."


def _paragraph_after(lines, start_pattern):
    """Backticked tokens of the paragraph beginning at the line matching start_pattern."""
    for i, line in enumerate(lines):
        if re.match(start_pattern, line):
            para = []
            for nxt in lines[i:]:
                if not nxt.strip():
                    break
                para.append(nxt)
            text = " ".join(para)
            text = re.sub(r"^[^:]*:", "", text, count=1)
            return set(re.findall(r"`([^`]+)`", text))
    return set()


def parse_ticketing(text):
    """Return (type_labels, component_labels) read from TICKETING.md."""
    lines = text.splitlines()
    types = _paragraph_after(lines, r"^\*\*Type")
    # The crate paragraph is "Crate labels: ..." and mentions the rename in
    # prose with backticks; every backticked token there is a label name.
    crates = _paragraph_after(lines, r"^Crate labels:")
    subsystems = _paragraph_after(lines, r"^Subsystem labels")
    return types, crates | subsystems


def decide(issue, comments, types, components):
    labels = {lb["name"] if isinstance(lb, dict) else lb for lb in issue.get("labels", [])}
    author_type = (issue.get("user") or {}).get("type", "")
    marker = next(
        (
            c
            for c in comments
            if MARKER in (c.get("body") or "") and (c.get("user") or {}).get("type") == "Bot"
        ),
        None,
    )
    out = {"marker_comment_id": marker["id"] if marker else ""}

    if author_type == "Bot" or labels & EXEMPT_LABELS:
        out.update(decision="exempt", action="none", missing="")
        return out

    type_hits = {n for n in labels if n in types or n.startswith("type:")}
    comp_ok = any(n in components or n.startswith("area:") for n in labels) or any(
        (c.get("body") or "").lstrip().startswith(NO_COMPONENT_PREFIX) for c in comments
    )
    ws_ok = any(n.startswith("ws/") for n in labels)

    missing = []
    if not type_hits:
        missing.append("a type label (exactly one of: " + ", ".join(sorted(types)) + ")")
    elif len(type_hits) > 1:
        missing.append("exactly one type label (found " + ", ".join(sorted(type_hits)) + ")")
    if not comp_ok:
        missing.append(
            "a component label (a crate or subsystem label, or `area:*`), "
            "or a comment starting `no-component-label: <reason>`"
        )
    if not ws_ok:
        missing.append("a workstream label (`ws/<session-name>`)")

    out["missing"] = "; ".join(missing)
    if missing:
        out.update(decision="fail", action="flag")
        out["add_label"] = "no" if FLAG_LABEL in labels else "yes"
        return out
    out["decision"] = "pass"
    # Clear only on the workflow's own FLAGGED -> pass transition: the bot
    # marker still shows the missing-labels text. A marker already showing
    # pass means any `needs-triage` now present was set by a human.
    flagged = marker is not None and PASS_LINE not in (marker.get("body") or "")
    if flagged:
        out["action"] = "clear"
        out["remove_label"] = "yes" if FLAG_LABEL in labels else "no"
    else:
        out["action"] = "none"
    return out


def render_body(out):
    if out["decision"] == "pass":
        return f"{MARKER}\n{PASS_LINE}\n"
    items = "\n".join(f"- {m}" for m in out["missing"].split("; "))
    return (
        f"{MARKER}\nThis issue is missing required labels (TICKETING.md):\n\n{items}\n\n"
        f"Add them and `{FLAG_LABEL}` is removed automatically.\n"
    )


def main(argv):
    ap = argparse.ArgumentParser()
    ap.add_argument("--ticketing", required=True)
    ap.add_argument("--issue", required=True)
    ap.add_argument("--comments", required=True)
    ap.add_argument("--body-out", help="write the marker comment body here")
    args = ap.parse_args(argv)
    try:
        with open(args.ticketing, encoding="utf-8") as f:
            types, components = parse_ticketing(f.read())
        with open(args.issue, encoding="utf-8") as f:
            issue = json.load(f)
        with open(args.comments, encoding="utf-8") as f:
            comments = json.load(f)
    except (OSError, ValueError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 2
    # Fail closed: an unparsed list would flag every issue (or none).
    if len(types) != 6 or len(components) < 30:
        print("error: could not read the label lists from TICKETING.md", file=sys.stderr)
        return 2
    out = decide(issue, comments, types, components)
    for key in ("decision", "action", "add_label", "remove_label", "marker_comment_id", "missing"):
        print(f"{key}={out.get(key, '')}")
    if args.body_out and out["action"] != "none":
        with open(args.body_out, "w", encoding="utf-8") as f:
            f.write(render_body(out))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
