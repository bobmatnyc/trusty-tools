import json, sys
NOW = 1795200000.0
def t(off):  # ISO time `off` seconds before NOW
    import datetime
    return datetime.datetime.fromtimestamp(NOW - off, datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
run_pr = {"databaseId": 11, "headSha": "h1", "event": "pull_request", "url": "https://example.invalid/r/11", "workflowName": "CI", "status": "in_progress", "createdAt": t(3000)}
run_rel = {"databaseId": 12, "headSha": "m9", "event": "push", "url": "https://example.invalid/r/12", "workflowName": "Release binaries", "status": "completed", "conclusion": "success", "createdAt": t(5000), "startedAt": t(4990), "updatedAt": t(4000), "headBranch": "main"}
run_old = {"databaseId": 13, "headSha": "m8", "workflowName": "Publish", "status": "queued", "createdAt": t(200000)}
alpha_prs = [
 {"number": 1, "state": "OPEN", "title": "first", "url": "u1", "author": {"login": "dev1"}, "headRefName": "b1", "headRefOid": "h1", "createdAt": t(7200), "updatedAt": t(600),
  "statusCheckRollup": [{"__typename": "CheckRun", "name": "build", "status": "IN_PROGRESS", "startedAt": t(3000)}, {"__typename": "StatusContext", "context": "lint", "state": "SUCCESS", "startedAt": t(3100)}]},
 {"number": 1, "state": "OPEN", "title": "first dup"},
 {"number": 3, "state": "OPEN", "title": "third", "isDraft": True, "author": {"login": "dev2"}, "headRefOid": "h3", "createdAt": t(30000), "updatedAt": t(900),
  "statusCheckRollup": [{"__typename": "CheckRun", "name": "test", "status": "COMPLETED", "conclusion": "FAILURE", "startedAt": t(29000), "completedAt": t(28000)}],
  "latestReviews": [{"state": "CHANGES_REQUESTED", "submittedAt": t(27000), "author": {"login": "rev1"}}]},
 {"number": 4, "state": "OPEN", "title": "stale one", "url": "u4", "author": {"login": "dev3"}, "createdAt": t(40 * 86400), "updatedAt": t(20 * 86400)},
 {"number": 5, "state": "OPEN", "title": "fifth", "author": {"login": "dev1"}, "headRefOid": "h5", "createdAt": t(50000), "updatedAt": t(1000), "mergeStateStatus": "BLOCKED",
  "statusCheckRollup": [{"__typename": "CheckRun", "name": "build", "status": "COMPLETED", "conclusion": "SUCCESS", "startedAt": t(49000), "completedAt": t(48000)}],
  "latestReviews": [{"state": "APPROVED", "submittedAt": t(47000)}, {"state": "COMMENTED"}]},
 {"number": 6, "state": "OPEN", "title": "sixth", "createdAt": t(400), "updatedAt": t(300)},
 {"number": 7, "state": "MERGED", "title": "merged", "mergedAt": t(100)},
]
beta_prs = [
 {"number": 1, "state": "OPEN", "title": "beta one", "author": {"login": "dev4"}, "headRefOid": "hb", "createdAt": t(90000), "updatedAt": t(100),
  "statusCheckRollup": [{"__typename": "CheckRun", "name": "a", "status": "QUEUED"}, {"__typename": "StatusContext", "context": "ext", "state": "PENDING"},
                        {"__typename": "CheckRun", "name": "b", "status": "QUEUED"}, {"__typename": "CheckRun", "name": "c", "status": "WAITING"}]},
]
rows = [
 ["org-a/alpha", [run_pr, run_rel, run_old], alpha_prs, {"jobs": {"11": [{"runner_name": "evo-1", "labels": ["self-hosted", "evo"]}, {"runner_name": "mac-mini", "labels": ["self-hosted", "macOS"]}], "12": [{"labels": ["ubuntu-latest"]}]}}],
 ["Org-A/Alpha", [], [{"number": 99, "state": "OPEN"}], None],
 ["org-b/beta", [], beta_prs, {"releases": [{"tag": "v1.0.0", "published": NOW - 7000, "url": "u", "assets": [{"name": "x.tar.gz", "size": 10}]}]}],
]
events = [
 {"ts": NOW - 500, "text": "pinned #1 and #5"},
 {"ts": NOW - 200, "text": "critic BLOCKED #6"},
 {"ts": NOW - 100, "text": "critic APPROVE #9"},
 {"ts": NOW - 50, "text": "spin #5"},
]
ext = {"items": [{"id": "D1", "title": "decide on alpha five " + "x" * 80, "text": "waiting on org-a/alpha#5", "created": NOW - 20000},
                 {"id": "A2", "title": "later", "text": "org-a/alpha#5 again", "created": NOW - 10000}],
       "sessions": [{"session": "s1", "repo": "org-a/alpha",
                     "waiting_on": [{"who": "owner", "what": "review #3", "since": NOW - 8000}, {"who": "owner", "what": "again #3", "since": NOW - 9000},
                                    {"who": "pm", "what": "CI build for #6", "since": NOW - 300}, {"who": None, "what": "pin #6", "since": None}],
                     "owed": [{"check": "ci", "expect": "green", "ref": "#1"}]},
                    {"session": "s2", "repo": "", "waiting_on": [], "owed": [{"check": "critic", "expect": "pass", "ref": "org-b/beta#1"}]}],
       "unavailable": ["IL ledger s3: boom"]}
base = {"now": NOW, "since": NOW - 86400, "rows": rows, "events": events}
json.dump(dict(base, ext=ext), open(sys.argv[1] + "/with-ext.input.json", "w"), indent=1)
json.dump(dict(base, ext=None), open(sys.argv[1] + "/no-ext.input.json", "w"), indent=1)
