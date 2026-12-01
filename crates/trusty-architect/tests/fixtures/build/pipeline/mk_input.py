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

# #12284 stretch (#12289): build_waits.py edge cases on org-c/gamma, one PR per case.
def gpr(n, title, checks=None, reviews=None):
    p = {"number": n, "state": "OPEN", "title": title, "author": {"login": "dev5"}, "headRefOid": "g%d" % n,
         "createdAt": t(100000), "updatedAt": t(100)}
    if checks is not None:
        p["statusCheckRollup"] = checks
    if reviews is not None:
        p["latestReviews"] = reviews
    return p
def run_(name, concl, **kw):
    return dict({"__typename": "CheckRun", "name": name, "status": "COMPLETED", "conclusion": concl}, **kw)
def ctx_(context, state):
    c = {"__typename": "StatusContext", "state": state}
    if context:
        c["context"] = context
    return c
OK = [run_("ok", "SUCCESS")]
gamma = [gpr(n, "level %d" % n, OK) for n in (11, 12, 13, 14)]                       # wait level via owner items
gamma += [gpr(20 + i, "fails " + c, [run_("chk-" + c.lower(), c)])
          for i, c in enumerate(("FAILURE", "TIMED_OUT", "CANCELLED", "ACTION_REQUIRED", "STARTUP_FAILURE"), 1)]
gamma += [
 gpr(26, "status FAILURE", [ctx_("ctx-failure", "FAILURE")]),
 gpr(27, "status ERROR", [ctx_("ctx-error", "ERROR")]),
 gpr(28, "fallbacks", [run_("a", "FAILURE"), {"__typename": "CheckRun", "context": "ctx-b", "status": "COMPLETED", "conclusion": "SUCCESS", "state": "FAILURE"},
                       {"__typename": "CheckRun", "status": "COMPLETED", "conclusion": "SUCCESS", "state": "ERROR"}]),
 gpr(29, "conclusion ERROR only", [run_("e", "ERROR")]),
 gpr(30, "four failing", [run_("f%d" % i, "FAILURE") for i in range(1, 5)]),
 gpr(31, "pending context", [ctx_("ctx-p", "PENDING"), ctx_(None, "PENDING"), {"__typename": "CheckRun", "status": "IN_PROGRESS"}]),
 gpr(32, "five unfinished", [{"__typename": "CheckRun", "name": "q%d" % i, "status": s}
                             for i, s in enumerate(("QUEUED", "IN_PROGRESS", "WAITING", "PENDING", None), 1)]),
 gpr(33, "four unfinished", [{"__typename": "CheckRun", "name": "u%d" % i, "status": "QUEUED"} for i in range(1, 5)]),
 gpr(41, "approved", OK, [{"state": "APPROVED", "submittedAt": t(5000)}]),
 gpr(42, "changes", OK, [{"state": "CHANGES_REQUESTED", "submittedAt": t(5000), "author": {"login": "rev2"}}]),
 gpr(43, "critic blocked", OK),
 gpr(44, "critic approve", OK),
 gpr(45, "no review", OK),
]
waits_events = [{"ts": NOW - 400, "text": "critic BLOCKED #43"}, {"ts": NOW - 300, "text": "critic APPROVE #44"}]
waits_ext = {"items": [{"id": "D%d" % n, "title": "level case %d" % n, "text": "waiting on org-c/gamma#%d" % n, "created": NOW - off}
                       for n, off in ((11, 3599), (12, 3600), (13, 21599), (14, 21600))],
             "sessions": [], "unavailable": []}
json.dump({"now": NOW, "since": NOW - 86400, "rows": [["org-c/gamma", [], gamma, None]], "events": waits_events, "ext": waits_ext},
          open(sys.argv[1] + "/waits.input.json", "w"), indent=1)
