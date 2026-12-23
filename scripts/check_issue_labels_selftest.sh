#!/usr/bin/env bash
#
# check_issue_labels_selftest.sh — planted cases for scripts/check_issue_labels.py.
#
# Why: the issue label check must be shown able to fail. Each rule gets a case
#   that is red if the rule is removed from the script.
# What: builds issue and comment JSON per case, runs the script against the
#   repo's TICKETING.md, and compares `decision=`, `action=` and a substring of
#   `missing=` / the add/remove flags.
# Test: this IS the test. Run: ./scripts/check_issue_labels_selftest.sh
#   Override the script under test with CHECK=<path> (used for mutation runs).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="${CHECK:-$SCRIPT_DIR/check_issue_labels.py}"
TICKETING="${TICKETING:-$SCRIPT_DIR/../TICKETING.md}"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/issue-labels-selftest.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

pass=0
fail=0
MARK='<!-- issue-label-check -->'
OK_LABELS='"bug","trusty-search","ws/tm-x"'

# case NAME LABELS_CSV_JSON AUTHOR_TYPE COMMENTS_JSON WANT_DECISION WANT_ACTION WANT_SUBSTR
case_run() {
  local name="$1" labels="$2" author="$3" comments="$4" want_d="$5" want_a="$6" want_s="$7"
  local labs="" l out
  for l in $(printf '%s' "$labels" | tr ',' ' '); do labs="${labs:+$labs,}{\"name\":\"$l\"}"; done
  printf '{"labels":[%s],"user":{"type":"%s"}}' "$labs" "$author" >"$WORK/issue.json"
  printf '%s' "$comments" >"$WORK/comments.json"
  out="$(python3 -I "$CHECK" --ticketing "$TICKETING" --issue "$WORK/issue.json" \
    --comments "$WORK/comments.json" 2>&1)" || out="EXIT_NONZERO $out"
  if printf '%s\n' "$out" | grep -qx "decision=$want_d" \
    && printf '%s\n' "$out" | grep -qx "action=$want_a" \
    && { [ -z "$want_s" ] || printf '%s\n' "$out" | grep -qF -- "$want_s"; }; then
    pass=$((pass + 1))
    echo "ok   $name"
  else
    fail=$((fail + 1))
    echo "FAIL $name (want decision=$want_d action=$want_a substr='$want_s')"
    printf '%s\n' "$out" | sed 's/^/     /'
  fi
}

NONE='[]'
BOTMARK="[{\"id\":7,\"body\":\"$MARK\\nmissing\",\"user\":{\"type\":\"Bot\"}}]"
HUMANMARK="[{\"id\":8,\"body\":\"$MARK\\nmissing\",\"user\":{\"type\":\"User\"}}]"
PASSMARK="[{\"id\":7,\"body\":\"$MARK\\nIssue label check: this issue now has the required labels.\",\"user\":{\"type\":\"Bot\"}}]"
SUBSTR='[{"id":9,"body":"see no-component-label: x","user":{"type":"User"}}]'
NOCOMP='[{"id":9,"body":"no-component-label: no crate owns docs/x","user":{"type":"User"}}]'

case_run "pass"                   "bug,trusty-search,ws/tm-x"        User "$NONE" pass none ""
case_run "missing type"           "trusty-search,ws/tm-x"            User "$NONE" fail flag "a type label"
case_run "two types"              "bug,chore,trusty-search,ws/tm-x"  User "$NONE" fail flag "exactly one type label"
case_run "missing component"      "bug,ws/tm-x"                      User "$NONE" fail flag "a component label"
case_run "no-component comment"   "bug,ws/tm-x"                      User "$NOCOMP" pass none ""
case_run "subsystem label"        "bug,ci,ws/tm-x"                   User "$NONE" pass none ""
case_run "area:* component"       "bug,area:worktree,ws/tm-x"        User "$NONE" pass none ""
# #13249: each crate label once missing from TICKETING.md counts as a component.
for crate in trusty-architect trusty-assistants trusty-browser trusty-computer \
  trusty-events trusty-okf trusty-summarizer; do
  case_run "crate label $crate" "bug,$crate,ws/tm-x" User "$NONE" pass none ""
done
case_run "type:* legacy type"     "type:bug,trusty-search,ws/tm-x"   User "$NONE" pass none ""
case_run "missing ws"             "bug,trusty-search"                User "$NONE" fail flag "a workstream label"
case_run "bot author exempt"      "needs-triage"                     Bot  "$NONE" exempt none ""
case_run "ci-red-main exempt"     "ci-red-main"                      User "$NONE" exempt none ""
case_run "auto-reported exempt"   "auto-reported"                    User "$NONE" exempt none ""
case_run "version-drift exempt"   "version-drift-main"               User "$NONE" exempt none ""
case_run "fail adds label"        "bug,ws/tm-x"                      User "$NONE" fail flag "add_label=yes"
case_run "fail, label already on" "bug,ws/tm-x,needs-triage"         User "$NONE" fail flag "add_label=no"
case_run "fail, update marker"    "bug,ws/tm-x"                      User "$BOTMARK" fail flag "marker_comment_id=7"
case_run "clear with marker"      "bug,trusty-search,ws/tm-x,needs-triage" User "$BOTMARK" pass clear "remove_label=yes"
case_run "marker pass, no label: idempotent" "bug,trusty-search,ws/tm-x" User "$PASSMARK" pass none ""
case_run "marker pass, human needs-triage kept" "bug,trusty-search,ws/tm-x,needs-triage" User "$PASSMARK" pass none ""
case_run "no-component substring rejected" "bug,ws/tm-x" User "$SUBSTR" fail flag "a component label"
case_run "human needs-triage kept" "bug,trusty-search,ws/tm-x,needs-triage" User "$NONE" pass none ""
case_run "human marker not trusted" "bug,trusty-search,ws/tm-x,needs-triage" User "$HUMANMARK" pass none ""

# Fail-closed: a TICKETING.md with no label lists is an error, not a pass.
printf '# empty\n' >"$WORK/empty.md"
printf '{"labels":[],"user":{"type":"User"}}' >"$WORK/issue.json"
printf '[]' >"$WORK/comments.json"
if python3 -I "$CHECK" --ticketing "$WORK/empty.md" --issue "$WORK/issue.json" \
  --comments "$WORK/comments.json" >/dev/null 2>&1; then
  fail=$((fail + 1)); echo "FAIL empty TICKETING.md accepted"
else
  pass=$((pass + 1)); echo "ok   empty TICKETING.md rejected"
fi

echo "selftest: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
