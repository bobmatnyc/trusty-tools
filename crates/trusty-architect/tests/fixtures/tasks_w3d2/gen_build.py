"""Goldens for the W3d2 dashboard_build port (#12293): build() on the fetch path over synthetic rows and log lines.

The gate host's name the script hard-codes is rewritten to "GATE" in the loaded source and the output (the Rust side
takes it from the rig), as tests/fixtures/build/gen.py does for the pipeline.
Usage: python3 -I -B gen_build.py <architect>/scripts > build.json
"""
import json
import re
import sys
import types

sys.path.insert(0, sys.argv[1])
import build_pipeline  # noqa: E402,F401

path = sys.argv[1] + "/dashboard_build.py"
src = open(path, encoding="utf-8").read()
src = re.sub(r'"[A-Z]{3} gate', '"GATE gate', src)
src = re.sub(r'"[A-Z]{3} %s: %s"', '"GATE %s: %s"', src)
db = types.ModuleType("dashboard_build")
db.__file__ = path
exec(compile(src, path, "exec"), db.__dict__)


def neutral(text):
    text = re.sub(r'"[A-Z][a-z]+: (?=[DAB][0-9])', '"Owner: ', text)
    return re.sub(r"\b[A-Z]{3} (?=evo-)", "GATE ", text)


NOW = 1795176000.0   # 2026-11-20T12:00:00Z


def run(i, **kw):
    return dict({"databaseId": i, "displayTitle": "t%d" % i, "status": "completed", "conclusion": "success", "headBranch": "main",
                 "headSha": "s%d" % i, "event": "push", "createdAt": "2026-11-20T10:00:00Z", "startedAt": "2026-11-20T10:00:05Z",
                 "updatedAt": "2026-11-20T10:05:00Z", "url": "https://github.com/acme/app/actions/runs/%d" % i, "workflowName": "CI"}, **kw)


def pr(n, branch, **kw):
    return dict({"number": n, "title": "PR %d" % n, "body": "", "headRefName": branch, "headRefOid": "h%d" % n,
                 "url": "https://github.com/acme/app/pull/%d" % n, "state": "OPEN", "isDraft": False,
                 "createdAt": "2026-11-20T09:00:00Z", "updatedAt": "2026-11-20T10:00:00Z", "mergedAt": None, "closedAt": None,
                 "author": {"login": "dev"}, "reviewDecision": None, "latestReviews": [], "mergeStateStatus": "CLEAN",
                 "mergeCommit": None, "statusCheckRollup": []}, **kw)


ROWS = [
    ["acme/app",
     [run(1), run(2, status="in_progress", conclusion=None, headBranch="feat/issue-42-x"),
      run(3, status="queued", conclusion=None, headBranch="fix_123"), run(4, conclusion="failure", headBranch="gh-7"),
      run(5, createdAt="2026-11-10T00:00:00Z", startedAt=None), run(6, startedAt="", createdAt="bad"),
      run(7, conclusion="skipped", workflowName=None, displayTitle=None, headBranch="i12/x"),
      run(8, status="waiting", conclusion=None, headBranch="feat/issue-42-x", databaseId=None)],
     [pr(10, "feat/issue-42-x", body="Closes #42 and fixes acme/app#43; refs: #42\nPart of #44", title="Fix: things"),
      pr(11, "fix_123", statusCheckRollup=[{"__typename": "CheckRun", "status": "IN_PROGRESS"}]),
      pr(12, "gh-7", state="MERGED"),
      pr(13, "other", statusCheckRollup=[{"__typename": "StatusContext", "state": "PENDING"}], title="resolved #9 x"),
      pr(14, "feat/issue-42-x", title="RESOLVES:  #77")]],
    ["acme/tool", [run(20, headBranch="wt-branch")], [pr(20, "wt-branch", body="close #5")], {"jobs": {}}],
]
ALERTS = [
    json.dumps({"ts": "2026-11-20T11:00:00Z", "kind": "pm_message", "detail": "sender=tm-a.b GATE gate green on #120. more"}),
    json.dumps({"ts": "2026-11-20T11:10:00Z", "kind": "pm_message", "detail": "from sender= x sender=tm-c GATE gate RED; fail"}),
    json.dumps({"ts": "2026-11-20T11:20:00Z", "kind": "pm_message", "detail": "sender=tm-d GATE gate running now"}),
    json.dumps({"ts": "2026-11-20T11:30:00Z", "kind": "pm_message", "detail": "GATE gate pass, no sender"}),
    json.dumps({"ts": "2026-11-10T11:30:00Z", "kind": "pm_message", "detail": "sender=tm-e GATE gate pass"}),
    json.dumps({"ts": "2026-11-20T11:40:00Z", "kind": "alert", "detail": "sender=tm-f GATE gate pass"}),
    "not json",
]
JOBS = [
    "start=2026-11-20T09:00:00Z end=2026-11-20T09:30:00Z host=gate-1 key=k1 rc=0 path=/w/app-wt/ args=cargo test -p x",
    "start=2026-11-20T10:00:00Z end=2026-11-20T10:10:00Z host= key=k2 rc=1 path=/w/tool args=clippy",
    "start=2026-11-20T11:00:00Z key=k3 path= a.b=c args=",
    "start=2026-11-17T11:00:00Z key=k4",
    "junk line",
]
BRANCHES = {"/w/app-wt/": "feat/issue-42-x", "/w/tool": None}
MCP = [json.dumps({"ts": "2026-11-20T10:30:00Z", "text": "PR acme/app#10 merged"}), json.dumps({"ts": "bad", "text": "x"}),
       json.dumps({"ts": "2026-11-20T10:31:00Z", "text": 5}), "[]", "nope"]
ACTIONS = ["- 2026-11-20T10:40Z arch: released acme/app v1.2", "-2026-11-20T10:41Z   tight", "- 2026-11-20T10:42Z", "* 2026-11-20T10:43Z x"]
CASES = [
    {"now": NOW, "days": 1, "rows": ROWS, "alert_lines": ALERTS, "job_lines": JOBS, "branches": BRANCHES, "mcp_lines": MCP,
     "action_lines": ACTIONS, "context": None},
    {"now": NOW, "days": 30, "rows": [r[:3] for r in ROWS], "alert_lines": [], "job_lines": [], "branches": {}, "mcp_lines": [],
     "action_lines": [], "context": {"unavailable": ["ledger x"]}},
    {"now": NOW, "days": 0, "rows": [], "alert_lines": ALERTS, "job_lines": JOBS, "branches": BRANCHES, "mcp_lines": [],
     "action_lines": [], "context": None},
]
out = []
for c in CASES:
    db._branch_cache.clear()
    db._branch_cache.update(c["branches"])
    r = db.build(c["now"], c["days"], repos=[], alert_lines=c["alert_lines"], fetch=lambda repos, c=c: c["rows"],
                 mcp_lines=c["mcp_lines"], action_lines=c["action_lines"], evo_lines=c["job_lines"], context=c["context"])
    out.append({"input": c, "expected": neutral(json.dumps(r))})
print(json.dumps(out, indent=1))
