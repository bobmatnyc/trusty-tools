"""Slice 5 of the view goldens (#12299): dashboard_feed.py and board_feed.py.

Run by gen.py (exec'd into its namespace after gen_slice4.py, so it uses gen.py's NOW, sj and CALLS). Record these
goldens alone with `gen.py <checkout> <freeze> <out> feed feed_store board`: their freeze is newer than slices 1-4's.

feed (`call.kind` "feed"): dashboard_feed.build_feed(NOW, names, state_path, hourly_path, live, bases) and its
`json.dumps`; `names` is a list of [session id, tmux name] pairs, `live` the parsed --live document (absent: None).
feed_store (`call.kind` "store", `op`; every store call names its root as `root`): `latest` answers latest_accounts(ledger); `accounts` runs
write_accounts($ROOT/oq, accounts); `apply` runs apply_feed(feed, $ROOT/oq). The answer is {result, docs, tree,
stderr}: the op's answer (or {"raised": ...}), the accounts, sessions and meta documents after it, every file path
under the root (dot names left out) and what the script wrote to stderr.
board (`call.kind` "store"): board_feed.run(now=NOW, state_path, store_root=$ROOT/oq, boards, force, dry_run,
user_state, floor) with fetch_items and graphql_remaining on a fake runner: `gh` is a list of answers, the first whose
`match` strings all occur in the joined argv wins ({code, stdout, stderr}, or {"raise": true} for a missing gh).
The answer is {log, result, state, docs, calls, last_cost}: the lines run printed, its answer (or {"raised": ...}),
the state file's text (or None), the sessions documents, each call's argv cut to 60 characters per argument, and
fetch_items.last_cost.
Every store opened is the dir format with schema checks off and the clock at STAMP_ISO; no real home, store, gh
or clock is touched. Every name, id, host and number is synthetic.
"""
import contextlib
import io

S5_STAMP = "2025-12-02T18:26:40Z"   # the store clock: time.strftime of int(NOW)


@contextlib.contextmanager
def _store5():
    """Every dashboard_store.Store built inside: dir format, schema off, the fixed clock."""
    ds_ = importlib.import_module("dashboard_store")
    real = ds_.Store

    class Fixed(real):
        def __init__(self, root=None, fmt=None, actor=None, schema_mode=None, clock=None, prune_log=None):
            super().__init__(root, fmt="dir", actor=actor, schema_mode="off", clock=lambda: S5_STAMP,
                             prune_log=prune_log)

    ds_.Store = Fixed
    try:
        yield ds_
    finally:
        ds_.Store = real


def _caught5(f):
    try:
        return f()
    except Exception as e:  # noqa: BLE001 - recorded as the answer
        return {"raised": f"{type(e).__name__}: {e}"}


def _docs5(root):
    ds_ = importlib.import_module("dashboard_store")
    st = ds_.Store(os.path.join(root, "oq"), fmt="dir", actor="views-test", schema_mode="off")
    return {c: _caught5(lambda c=c: st.list_docs(c)) for c in ("accounts", "sessions", "meta")}


def call_feed(c, root):
    df = importlib.import_module("dashboard_feed")
    return df.build_feed(NOW, names=dict(c["names"]), state_path=c["state"], hourly_path=c["hourly"],
                         live=c.get("live"), bases=c["bases"])


def call_feed_store(c, root):
    df = importlib.import_module("dashboard_feed")
    err = io.StringIO()
    oq = os.path.join(root, "oq")
    with _store5(), contextlib.redirect_stderr(err):
        if c["op"] == "latest":
            res = _caught5(lambda: df.latest_accounts(c["ledger"]))
        elif c["op"] == "accounts":
            res = _caught5(lambda: df.write_accounts(oq, c["accounts"]))
        else:
            res = _caught5(lambda: df.apply_feed(c["feed"], oq))
    return {"result": res, "docs": _docs5(root), "tree": _tree4(root), "stderr": err.getvalue()}


def call_board(c, root):
    bf = importlib.import_module("board_feed")
    calls = []

    def runner(cmd, **kw):
        calls.append([a[:60] for a in cmd])
        joined = " ".join(cmd)
        for a in c["gh"]:
            if all(m in joined for m in a["match"]):
                if a.get("raise"):
                    raise FileNotFoundError(2, "No such file or directory", "gh")
                return subprocess.CompletedProcess(cmd, a.get("code", 0), stdout=a.get("stdout", ""),
                                                   stderr=a.get("stderr", ""))
        return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="no fake answer\n")

    floor = c.get("floor", bf.BUDGET_FLOOR)
    bf.fetch_items.last_cost = 0
    out = io.StringIO()
    with _store5(), contextlib.redirect_stdout(out):
        res = _caught5(lambda: bf.run(now=NOW, state_path=c["state"], store_root=os.path.join(root, "oq"),
                                      boards=tuple(c["boards"]), force=c.get("force", False),
                                      dry_run=c.get("dry_run", False), user_state=c.get("user_state"),
                                      fetch=lambda b: bf.fetch_items(b, runner=runner, floor=floor),
                                      budget=lambda b: bf.graphql_remaining(b, runner=runner), floor=floor))
    try:
        with open(c["state"], encoding="utf-8") as f:
            state = f.read()
    except OSError:
        state = None
    return {"log": out.getvalue(), "result": res, "state": state, "docs": _docs5(root)["sessions"], "calls": calls,
            "last_cost": bf.fetch_items.last_cost}


CALLS["feed"] = call_feed
CALLS["feed_store"] = call_feed_store
CALLS["board"] = call_board

# #12299: gitleaks' generic-api-key rule reads `"token_watch.py": "<40-hex blob>"` as a credential, so the slice 5
# goldens record that script's blob under this key instead. Applied by gen.py to every view's `source.scripts`.
SOURCE_KEYS = {"token_watch.py": "token_watch.py#blob"}

# ---------------------------------------------------------------- feed

H_NOW = "2025-12-02T18"     # hour_of(NOW)
H_1 = "2025-12-02T17"       # inside the 1 h window (hour_of(NOW - 3600))
H_5 = "2025-12-02T13"       # inside 24 h only
H_OLD = "2025-11-30T01"     # outside both


def turn(stop):
    return json.dumps({"type": "assistant", "message": {"stop_reason": stop, "usage": {"output_tokens": 3}}}) + "\n"


USER = json.dumps({"type": "user", "message": {"content": "x"}}) + "\n"


def agent(stop, age, extra=""):
    return {"repeat": USER + extra + (turn(stop) if stop is not None else ""), "count": 1, "mtime": int(NOW) - age}


def hour_row(hour, session, out, units, **kw):
    return dict({"hour": hour, "project": "-Users-x-proj", "session": session, "agent_type": "main",
                 "model": "claude-opus-x", "effort": "high", "out_tokens": out, "units": units}, **kw)


def open_hour(out, units, **kw):
    return dict({"turns": 2, "think": 0, "ctx": [100, 300], "out": out, "rd": 10, "cc": 5, "in": 1, "rw_exp": 0,
                 "rw_unexp": 0, "polls": 0, "units": units}, **kw)


def state(files=None, open_=None, **kw):
    return sj(dict({"files": files or {}, "open": open_ or {}, "seen": []}, **kw))


def main_file(session, last_ts, recent, kind="main"):
    return {"kind": kind, "project": "-Users-x-proj", "session": session, "agent_id": "", "last_ts": last_ts,
            "recent": recent, "polls": []}


T = "$ROOT/t"     # transcript root
T2 = "$ROOT/t2"   # a second root
FEED_FILES = {
    "t/-Users-x-proj/s-aa01/subagents/agent-a1.jsonl": agent("tool_use", 30),
    "t/-Users-x-proj/s-aa01/subagents/agent-a2.jsonl": agent(None, 600),
    "t/-Users-x-proj/s-aa01/subagents/agent-done.jsonl": agent("end_turn", 30),
    "t/-Users-x-proj/s-aa01/subagents/deep/agent-a3.jsonl": agent("tool_use", 100),
    "t/-Users-x-proj/s-aa01/subagents/agent-old.jsonl": agent("tool_use", 7 * 3600),
    "t/-Users-x-proj/s-aa01/subagents/notes.txt": agent("tool_use", 10),
    "t/-Users-x-proj/s-aa01/subagents/agent-x.json": agent("tool_use", 10),
    "t/-Users-x-proj/s-bb02/subagents/agent-b1.jsonl": agent("tool_use", 121),
    "t/-Users-x-proj/s-bb02/subagents/agent-crlf.jsonl": {
        "repeat": USER.replace("\n", "\r\n") + turn("tool_use").replace("\n", "\r\n"), "count": 1,
        "mtime": int(NOW) - 5},
    "t/-Users-x-proj/s-bb02/subagents/agent-badutf8.jsonl": {"hex": "7b22747970223a22e9227d0a", "mtime": int(NOW) - 5},
    "t/-Users-x-proj/s-bb02/subagents/agent-nullmsg.jsonl": {
        "repeat": json.dumps({"type": "assistant", "message": None}) + "\n", "count": 1, "mtime": int(NOW) - 5},
    # #12299: over TAIL (512 KiB) as 600 repeats of a short unit, so the golden holds no 600 KB line.
    "t/-Users-x-proj/s-cc03/subagents/agent-big.jsonl": {
        "repeat": "x" * 1000 + "\n" + turn("tool_use"), "count": 600, "mtime": int(NOW) - 5},
    "t/-Users-x-proj/loose.jsonl": "x\n",
    "t/stray.txt": "x",
    "t2/-Users-x-other/s-dd04/subagents/agent-d1.jsonl": agent("tool_use", 60),
    "inbox/token-watch-state.json": state(
        files={
            "f1": main_file("s-aa01", 1764699000.0, [[1000, 200, 30], [4000, 1500, 49]]),
            "f2": main_file("s-aa01", 1764690000.0, [[9, 9, 9]]),
            "f3": main_file("s-bb02", 1764699500, [[12345, 0, 0]]),
            "f4": main_file("s-cc03", 1764699500, [], ),
            "f5": main_file("s-dd04", None, [[5, 5, 5]]),
            "f6": main_file("s-ee05", 1764699500, [[7, 7, 7]], kind="sub"),
            "f7": main_file("s-ff06", 1764699400, [[2500.5, 0, 0]]),
        },
        open_={
            H_NOW + "|-Users-x-proj|s-aa01|main|claude-opus-x|high": open_hour(40, 0.1234),
            H_1 + "|-Users-x-proj|s-bb02|main|claude-sonnet-y": open_hour(7, 2),
            H_OLD + "|-Users-x-proj|s-aa01|main|claude-opus-x|high": open_hour(999, 9.0),
        }),
    "local/usage/token-hourly.jsonl": "".join(json.dumps(r) + "\n" for r in [
        hour_row(H_1, "s-aa01", 100, 0.5),
        hour_row(H_5, "s-aa01", 1000, 1.25),
        hour_row(H_5, "s-zz99", 50, 0.333),
        hour_row(H_OLD, "s-aa01", 77777, 50.0),
        hour_row(H_NOW, "s-bb02", 3, 0.004),
    ]) + "not json\n\n" + json.dumps(hour_row(H_5, "s-cc03", 2.5, 1)) + "\n",
}
FEED_CALL = {"kind": "feed", "names": [["s-aa01", "tm-alpha"], ["s-bb02", "tm-alpha"], ["s-cc03", "tm-beta"],
                                       ["s-gg07", "tm-idle"], ["s-ff06", ""]],
             "state": "$ROOT/inbox/token-watch-state.json", "hourly": "$ROOT/local/usage/token-hourly.jsonl",
             "bases": [T, T2, T],
             "live": {"tm-alpha": {"state": "working", "idle_min": 0}, "tm-beta": {"state": "waiting", "idle_min": 4},
                      "tm-gone": {"state": "exited"}, "tm-live-only": {"state": "idle", "idle_min": 30},
                      "tm-blank": None, "tm-nostate": {"idle_min": 2}}}
EMPTY_CALL = {"kind": "feed", "names": [], "state": "$ROOT/nope/state.json", "hourly": "$ROOT/nope/h.jsonl",
              "bases": ["$ROOT/nope"]}


def fcase(name, files=None, **call):
    return {"name": name, "files": FEED_FILES if files is None else files, "call": dict(FEED_CALL, **call)}


def hourly(*rows):
    return {"local/usage/token-hourly.jsonl": "".join(r + "\n" for r in rows)}


FEED = [
    fcase("main"),
    fcase("no-live", live=None),
    fcase("live-empty-list", live=[]),
    {"name": "empty", "files": {}, "call": EMPTY_CALL},
    {"name": "empty-live-only", "files": {}, "call": dict(EMPTY_CALL, live={"tm-x": {"state": "working"}})},
    fcase("live-entry-not-dict", live={"tm-alpha": "busy"}),
    fcase("live-is-int", live=5),
    fcase("live-is-list", live=["tm-alpha"]),
    fcase("state-not-object", files={"inbox/token-watch-state.json": "[1]"}),
    fcase("state-unparsable", files={"inbox/token-watch-state.json": "{nope", **hourly(json.dumps(hour_row(H_1, "s-aa01", 4, 1.5)))}),
    fcase("hourly-line-not-object", files=hourly("5")),
    fcase("hourly-hour-not-text", files=hourly(json.dumps({"hour": 7, "session": "s"}))),
    fcase("hourly-no-out-tokens", files=hourly(json.dumps({"hour": H_1, "session": "s-aa01", "units": 1}))),
    fcase("hourly-out-tokens-text", files=hourly(json.dumps(hour_row(H_1, "s-aa01", "12", 1)))),
    fcase("hourly-no-session", files=hourly(json.dumps({"hour": H_1, "out_tokens": 1}))),
    fcase("hourly-float-tokens", files=hourly(json.dumps(hour_row(H_1, "s-aa01", 2.5, 0.125)),
                                              json.dumps(hour_row(H_5, "s-aa01", 1, 0.375)))),
    fcase("open-missing-key", files={"inbox/token-watch-state.json": state(
        open_={H_NOW + "|p|s-aa01|main|m|e": {k: v for k, v in open_hour(1, 1.0).items() if k != "cc"}})}),
    fcase("open-short-key", files={"inbox/token-watch-state.json": state(open_={H_NOW + "|p|s": open_hour(1, 1.0)})}),
    fcase("open-units-text", files={"inbox/token-watch-state.json": state(
        open_={H_NOW + "|p|s-aa01|main|m": open_hour(1, "x")})}),
    fcase("files-not-object", files={"inbox/token-watch-state.json": state(files=[1])}),
    fcase("file-no-session", files={"inbox/token-watch-state.json": state(
        files={"f": {"kind": "main", "recent": [[1, 2, 3]], "last_ts": 5}})}),
    fcase("file-recent-row-text", files={"inbox/token-watch-state.json": state(
        files={"f": main_file("s-aa01", 5, [[1, "2", 3]])})}),
    fcase("transcript-message-not-object", files={
        "t/p/s-aa01/subagents/agent-q.jsonl": {"repeat": json.dumps({"type": "assistant", "message": "hi"}) + "\n",
                                               "count": 1, "mtime": int(NOW) - 5}}),
]

# ---------------------------------------------------------------- feed_store

LEDGER = "".join(json.dumps(r) + "\n" for r in [
    {"account": "Ops@Example.com", "pct5h": 10, "reset5h": "2025-12-02T20:00:00Z", "pctwk": 40, "resetwk": "x",
     "ts": "2025-12-02T10:00:00Z", "source": "probe"},
    {"account": "ops@example.com", "pct5h": 12, "ts": "2025-12-02T11:00:00Z", "source": "probe"},
    {"account": "ops@example.com", "pct5h": 99, "ts": "2025-12-01T11:00:00Z", "source": "old"},
    {"account": "acct6", "pct5h": 1, "ts": "2025-12-02T12:00:00Z"},
    {"account": "", "ts": "z"},
    {"account": "dev+bot@host.example.com", "pct5h": 5.5, "ts": 3},
    {"account": "dev+bot@host.example.com", "pct5h": 6.5, "ts": None},
    {"account": "@", "pct5h": 1},
    [1, 2],
]) + "garbage\n" + json.dumps({"account": "late@example.com", "pctwk": 1, "ts": "2025-12-02T09:00:00Z"}) + "\r\n"

ACCT_DOC = {"account": "ops@example.com", "pct5h": 12, "reset5h": None, "pctwk": None, "resetwk": None,
            "ts": "2025-12-02T11:00:00Z", "source": "probe"}
ACCT_FILES = {
    "oq/accounts/ops-example-com.json": sj(dict(ACCT_DOC, version=3)),
    "oq/accounts/stale-example-com.json": sj({"account": "stale@example.com", "version": 1}),
}
SESSION_DOCS = {
    "oq/sessions/S01.json": sj({"name": "tm-alpha", "usage": {"agents_active": 1, "measured_at": "old", "idle_min": 9},
                               "version": 4}),
    "oq/sessions/S02.json": sj({"name": "tm-beta", "usage": {"agents_active": 2, "measured_at": "old"}, "version": 1}),
    "oq/sessions/S03.json": sj({"name": "tm-none", "version": 1}),
    "oq/sessions/S04.json": sj({"name": 7, "version": 1}),
    "oq/meta/state.json": sj({"owner_name": "Owner", "fleet_usage": {"agents_total": 1}, "version": 2}),
}
FEED_DOC = {"sessions": {"tm-alpha": {"agents_active": 1, "measured_at": "new", "idle_min": 0},
                         "tm-beta": {"agents_active": 3, "measured_at": "new"}, "tm-none": None},
            "fleet": {"agents_total": 4, "measured_at": "new"}}


def scase(name, files, **call):
    return {"name": name, "files": files, "call": dict({"kind": "store", "root": "$ROOT"}, **call)}


FEED_STORE = [
    scase("latest", {"local/usage/ledger.jsonl": LEDGER}, op="latest", ledger="$ROOT/local/usage/ledger.jsonl"),
    scase("latest-missing", {}, op="latest", ledger="$ROOT/local/usage/none.jsonl"),
    scase("latest-is-dir", {"local/usage/ledger.jsonl": {"dir": True}}, op="latest",
          ledger="$ROOT/local/usage/ledger.jsonl"),
    scase("accounts-write-and-drop", ACCT_FILES, op="accounts",
          accounts={"ops-example-com": ACCT_DOC, "new-example-com": dict(ACCT_DOC, account="new@example.com")}),
    scase("accounts-unchanged", ACCT_FILES, op="accounts", accounts={"ops-example-com": ACCT_DOC,
                                                                      "stale-example-com": {"account": "stale@example.com"}}),
    scase("accounts-empty-keeps-all", ACCT_FILES, op="accounts", accounts={}),
    scase("accounts-fresh-store", {}, op="accounts", accounts={"a-example-com": dict(ACCT_DOC, pct5h=1.5)}),
    scase("accounts-other-format", {"oq/accounts.jsonl": ""}, op="accounts", accounts={"a": ACCT_DOC}),
    scase("apply", SESSION_DOCS, op="apply", feed=FEED_DOC),
    scase("apply-unchanged", SESSION_DOCS, op="apply",
          feed={"sessions": {"tm-alpha": {"agents_active": 1, "measured_at": "x", "idle_min": 3}},
                "fleet": {"agents_total": 1, "measured_at": "y"}}),
    scase("apply-no-meta", {k: v for k, v in SESSION_DOCS.items() if "meta" not in k}, op="apply", feed=FEED_DOC),
    scase("apply-empty-fleet", SESSION_DOCS, op="apply", feed={"sessions": {}, "fleet": {}}),
    scase("apply-other-format", {"oq/sessions.jsonl": ""}, op="apply", feed=FEED_DOC),
]

# ---------------------------------------------------------------- board

B_USER = {"key": "owner-a/45", "owner": "owner-a", "kind": "user", "number": 45, "gh_config": "gh-a",
          "min_interval_s": 3600, "url": "https://host.example.com/users/owner-a/projects/45",
          "sessions": ["tm-alpha", "tm-beta"]}
B_ORG = {"key": "org-b/2", "owner": "org-b", "number": 2, "gh_config": "gh-b",
         "url": "https://host.example.com/orgs/org-b/projects/2", "sessions": ["tm-gamma"]}
B_ORG2 = dict(B_ORG, key="org-b/3", number=3, sessions=["tm-alpha"])


def rate(n):
    return {"match": ["rate_limit"], "stdout": json.dumps({"resources": {"graphql": {"remaining": n}}})}


def node(i, status, number=None, title=None):
    content = {}
    if number is not None:
        content["number"] = number
    if title is not None:
        content["title"] = title
    return {"id": i, "status": {"name": status} if status else None, "content": content}


def page(nodes, more=False, cursor=None, cost=1, remaining=4999, extra=None):
    d = {"data": {"rateLimit": {"cost": cost, "remaining": remaining},
                  "owner": {"projectV2": {"items": {"totalCount": len(nodes),
                                                    "pageInfo": {"hasNextPage": more, "endCursor": cursor},
                                                    "nodes": nodes}}}}}
    d.update(extra or {})
    return json.dumps(d)


def q(match, stdout, **kw):
    return dict({"match": match, "stdout": stdout}, **kw)


NODES_A = [node("PVTI_a1", "Todo", 11), node("PVTI_a2", "Done", 12), node("PVTI_a3", None, None, "draft " + "w" * 50),
           node("PVTI_a4", "Todo", 0, "zero number"), "junk", node("", "Todo", 1), node("PVTI_a5", "In Progress", 13)]
GH_A = [rate(4000), q(["login=owner-a", "after=c1"], page(NODES_A[3:], cost=2)),
        q(["login=owner-a"], page(NODES_A[:3], more=True, cursor="c1", cost=1))]
SNAP_OLD = {"PVTI_a1": {"s": "In Progress", "n": "#11"}, "PVTI_a2": {"s": "Done", "n": "#12"},
            "PVTI_gone": {"s": "Todo", "n": "#9"}}
BSTATE = "local/cache/shadow/board-feed-state.json"
SESS = {
    "oq/sessions/S01.json": sj({"name": "tm-alpha", "version": 2}),
    "oq/sessions/S02.json": sj({"name": "tm-beta", "version": 1}),
    "oq/sessions/S03.json": sj({"name": "tm-gamma", "version": 5}),
}
SETTINGS = {"oq/meta/settings.json": sj({"user_state": "remote", "version": 1})}
BCALL = {"kind": "store", "root": "$ROOT", "state": "$ROOT/" + BSTATE, "boards": [B_USER], "gh": GH_A}


def bstate(boards=None, **kw):
    return {BSTATE: sj(dict({"boards": boards or {}}, **kw))}


def bcase(name, files=None, **call):
    return {"name": name, "files": dict(SESS, **(files or {})), "call": dict(BCALL, **call)}


BOARD = [
    bcase("first-sight", force=True),
    bcase("moves-v2", bstate({"owner-a/45": {"v": 2, "snapshot": SNAP_OLD, "recent": [{"ts": "t0", "item": "#1",
                                                                                  "from": "a", "to": "b"}] * 12,
                                             "last_run": 1.0}}), force=True),
    bcase("moves-legacy-snapshot", bstate({"owner-a/45": {"snapshot": SNAP_OLD, "last_run": 1.0}}), force=True),
    bcase("dry-run", bstate({"owner-a/45": {"v": 2, "snapshot": SNAP_OLD}}), dry_run=True),
    bcase("not-due-active", bstate({"owner-a/45": {"last_run": NOW - 600}}), user_state="active"),
    bcase("due-active-org", bstate({"org-b/2": {"last_run": NOW - 901}}), user_state="active", boards=[B_ORG],
          gh=[rate(3000), q(["login=org-b"], page([node("I1", "Todo", 1)], cost=1))]),
    bcase("sleeping", user_state="sleeping"),
    bcase("settings-remote-legacy-last-run", dict(SETTINGS, **bstate(last_run=NOW - 4000))),
    bcase("settings-remote-legacy-not-due", dict(SETTINGS, **bstate(last_run=NOW - 100))),
    bcase("settings-unknown-state", {"oq/meta/settings.json": sj({"user_state": "dancing", "version": 1}),
                                     **bstate(last_run=NOW - 1000)}),
    bcase("last-run-text", bstate({"owner-a/45": {"last_run": str(NOW - 5000)}}), user_state="away"),
    bcase("last-run-bad-text", bstate({"owner-a/45": {"last_run": "soon"}}), user_state="away"),
    bcase("boards-not-object", bstate(boards=[1]), user_state="away"),
    bcase("boards-is-null", {BSTATE: sj({"boards": None})}, force=True),
    bcase("state-unparsable", {BSTATE: "{x"}, force=True),
    bcase("budget-under-floor", force=True, gh=[rate(999)]),
    bcase("budget-shared-account", force=True, boards=[B_ORG, B_ORG2],
          gh=[rate("2500"), q(["number=2"], page([node("I1", "Todo", 1)], cost=3)),
              q(["number=3"], "", code=1, stderr="\n  HTTP 502: bad gateway\nmore\n")]),
    bcase("budget-unreadable", force=True, gh=[{"match": ["rate_limit"], "stdout": "{\"resources\": {}}"}]),
    bcase("budget-gh-missing", force=True, gh=[{"match": ["rate_limit"], "raise": True}]),
    bcase("budget-gh-fails-silently", force=True, gh=[{"match": ["rate_limit"], "code": 4, "stdout": ""}]),
    bcase("budget-infinite", force=True, gh=[{"match": ["rate_limit"],
                                              "stdout": "{\"resources\": {\"graphql\": {\"remaining\": Infinity}}}"}]),
    bcase("graphql-errors", force=True, gh=[rate(4000), q(["graphql"], json.dumps({"errors": [{"message": "x" * 200}]}))]),
    bcase("graphql-not-object", force=True, gh=[rate(4000), q(["graphql"], "[1]")]),
    bcase("graphql-bad-json", force=True, gh=[rate(4000), q(["graphql"], "{oops")]),
    bcase("graphql-no-items", force=True, gh=[rate(4000), q(["graphql"], json.dumps({"data": {"rateLimit": {}}}))]),
    bcase("graphql-nodes-null", force=True, gh=[rate(4000), q(["graphql"], json.dumps(
        {"data": {"rateLimit": {"cost": 1}, "owner": {"projectV2": {"items": {"nodes": None, "pageInfo": {}}}}}}))]),
    bcase("graphql-budget-mid-board", force=True, gh=[rate(4000), q(["graphql"], page(NODES_A[:2], more=True,
                                                                                      cursor="c9", remaining=10))]),
    bcase("graphql-cost-text", force=True, gh=[rate(4000), q(["graphql"], page([], cost="3"))]),
    bcase("store-conflict-free-map", dict(bstate(), **{"oq/sessions/S04.json": sj({"name": "tm-beta", "version": 1})}),
          force=True),
    bcase("store-other-format", {"oq/sessions.jsonl": ""}, force=True),
]
