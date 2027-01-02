"""Records the dashboard_feed.py and board_feed.py replay fixtures (#12299 W4b slice 5, the #12032 replay criterion).

Why: #12032 (carried into #12299) asks for a replay of `dashboard_feed` and `board_feed` with zero diffs in stdout,
stderr, exit code and written files. Every input here is synthetic: `pm-` session names, `s-` session ids,
`owner-a`/`org-b` board owners, `host.example.com` URLs and example.com accounts. Nothing is copied from live data.
What: for each case, lays its input files into a fresh temp directory, copies the script's `driver.py` beside the
frozen Python scripts as `feeds_<script>_driver.py`, and runs `trusty-architect-replay record` with a frozen clock,
writing `<script>/<case>.json` next to this file. The frozen scripts are an export of the Architect checkout at the
slice 5 freeze (`git archive <sha> scripts | tar -x`) into a temp directory; nothing runs inside the live checkout.
Every `gh` call answers from a fake; the graphql argv is built with the frozen `board_feed.items_query`.
Usage: python3 -I -B gen_feeds.py <exported scripts dir> <trusty-architect-replay binary> [script...]
   or: python3 -I -B gen_feeds.py --list   (print every script's case names as JSON; record nothing)
Test: tests/replay_feeds.rs, tests/feeds_live_14224.rs.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
CLOCK = 1795784400            # 2026-11-27T13:00:00Z
H_NOW, H_1, H_5, H_OLD = "2026-11-27T13", "2026-11-27T12", "2026-11-27T08", "2026-11-20T01"
SHADOW = "local/cache/shadow"
STORE = SHADOW + "/owner-queue"
CFG = ".trusty-tools/trusty-mpm/claude-config"   # the default claude-config dir under the sandbox HOME


def dump(v):
    return json.dumps(v, indent=1) + "\n"


def jsonl(rows):
    return "".join(json.dumps(r) + "\n" for r in rows)


def docs(coll, rows):
    return {f"{STORE}/{coll}/{i}.json": dump({**d, "version": v}) for i, v, d in rows}


def case(name, argv, files=None, env=None, fakes=None):
    return {"name": name, "argv": argv, "files": files or {}, "env": env or {}, "stdin": None, "fakes": fakes}


# ---- dashboard_feed ---------------------------------------------------------------------------------------------

def turn(stop):
    return json.dumps({"type": "assistant", "message": {"stop_reason": stop}}) + "\n"


USER = json.dumps({"type": "user", "message": {"content": "x"}}) + "\n"


def hour_row(hour, session, out, units):
    return {"hour": hour, "project": "-Users-x-proj", "session": session, "agent_type": "main",
            "model": "claude-opus-x", "effort": "high", "out_tokens": out, "units": units}


def open_hour(out, units):
    return {"turns": 2, "think": 0, "ctx": [100, 300], "out": out, "rd": 10, "cc": 5, "in": 1, "rw_exp": 0,
            "rw_unexp": 0, "polls": 0, "units": units}


def main_file(session, last_ts, recent):
    return {"kind": "main", "project": "-Users-x-proj", "session": session, "agent_id": "",
            "last_ts": last_ts, "recent": recent, "polls": []}


def feed_inputs(tbase="t", sess="sess", inbox="inbox"):
    return {
        f"{tbase}/-Users-x-proj/s-aa01/subagents/agent-a1.jsonl": USER + turn("tool_use"),
        f"{tbase}/-Users-x-proj/s-aa01/subagents/agent-a2.jsonl": USER,
        f"{tbase}/-Users-x-proj/s-aa01/subagents/agent-done.jsonl": USER + turn("end_turn"),
        f"{tbase}/-Users-x-proj/s-aa01/subagents/deep/agent-a3.jsonl": USER + turn("tool_use"),
        f"{tbase}/-Users-x-proj/s-bb02/subagents/agent-b1.jsonl": USER + turn("tool_use"),
        f"{tbase}/-Users-x-proj/s-bb02/subagents/notes.txt": "x\n",
        f"{sess}/101.json": json.dumps({"sessionId": "s-aa01", "tmux": "pm-alpha:0.0"}),
        f"{sess}/102.json": json.dumps({"sessionId": "s-bb02", "tmux": "pm-alpha:1.0"}),
        f"{sess}/103.json": json.dumps({"sessionId": "s-cc03", "tmux": "pm-beta:0.0"}),
        f"{sess}/104.json": json.dumps({"sessionId": "s-dd04", "tmux": "no-colon"}),
        f"{sess}/notes.txt": "x",
        f"{inbox}/token-watch-state.json": dump({
            "files": {"f1": main_file("s-aa01", 1795784000.0, [[1000, 200, 30], [4000, 1500, 49]]),
                      "f2": main_file("s-cc03", 1795784100, [[12345, 0, 0]])},
            "open": {H_NOW + "|-Users-x-proj|s-aa01|main|claude-opus-x|high": open_hour(40, 0.1234),
                     H_OLD + "|-Users-x-proj|s-aa01|main|claude-opus-x|high": open_hour(999, 9.0)},
            "seen": []}),
        "local/usage/token-hourly.jsonl": jsonl([
            hour_row(H_1, "s-aa01", 100, 0.5), hour_row(H_5, "s-bb02", 1000, 1.25),
            hour_row(H_5, "s-zz99", 50, 0.333), hour_row(H_OLD, "s-aa01", 77777, 50.0),
        ]) + "not json\n",
        "local/usage/ledger.jsonl": jsonl([
            {"account": "ops@example.com", "pct5h": 12, "ts": "2026-11-27T11:00:00Z", "source": "probe"},
            {"account": "ops@example.com", "pct5h": 99, "ts": "2026-11-26T11:00:00Z", "source": "old"},
            {"account": "acct6", "pct5h": 1, "ts": "2026-11-27T12:00:00Z"},
            {"account": "dev@host.example.com", "pctwk": 30, "ts": "2026-11-27T10:00:00Z"},
        ]),
    }


LIVE = {"live.json": json.dumps({"pm-alpha": {"state": "working", "idle_min": 0},
                                 "pm-beta": {"state": "waiting", "idle_min": 4},
                                 "pm-gone": {"state": "exited"}, "pm-live-only": {"state": "idle"}})}
FEED_ENV = {"TRANSCRIPT_BASE": "{ROOT}/t", "SESSIONS_DIR": "{ROOT}/sess"}
STALE = docs("accounts", [("stale-example-com", 1, {"account": "stale@example.com"}),
                          ("ops-example-com", 2, {"account": "ops@example.com", "pct5h": 12, "reset5h": None,
                                                  "pctwk": None, "resetwk": None, "ts": "2026-11-27T11:00:00Z",
                                                  "source": "probe"})])


def dashboard_feed():
    full = {**feed_inputs(), **LIVE}
    return [
        case("full-live", ["--live", "live.json"], full, FEED_ENV),
        case("no-live", [], feed_inputs(), FEED_ENV),
        case("defaults-config-dir", [], {**feed_inputs(tbase=CFG + "/projects", sess=CFG + "/sessions"),
                                         ".claude/projects/-Users-x-x/s-ee05/subagents/agent-e1.jsonl": USER}),
        case("empty", [], {}),
        case("inbox-env", [], feed_inputs(inbox="altbox"), {**FEED_ENV, "SUPERVISOR_INBOX_DIR": "{ROOT}/altbox"}),
        case("live-missing", ["--live", "nope.json"], feed_inputs(), FEED_ENV),
        case("live-bad-json", ["--live=live.json"], {**feed_inputs(), "live.json": "{oops"}, FEED_ENV),
        case("out-relative", ["--out", SHADOW + "/alt/feed.json"], feed_inputs(), FEED_ENV),
        case("store-explicit", ["--store-root", SHADOW + "/q2"], feed_inputs(), FEED_ENV),
        case("ledger-explicit-missing", ["--ledger", "local/usage/none.jsonl"], feed_inputs(), FEED_ENV),
        case("ledger-is-dir", ["--ledger", "local/usage"], feed_inputs(), FEED_ENV),
        case("accounts-drop-stale", [], {**feed_inputs(), **STALE}, FEED_ENV),
        case("state-not-object", [], {**feed_inputs(), "inbox/token-watch-state.json": "[1]"}, FEED_ENV),
        case("bad-arg", ["--bogus"], {}),
        case("help", ["-h"], {}),
    ]


# ---- board_feed -------------------------------------------------------------------------------------------------

B_USER = {"key": "owner-a/45", "owner": "owner-a", "kind": "user", "number": 45, "gh_config": "gh-a",
          "min_interval_s": 3600, "url": "https://host.example.com/users/owner-a/projects/45",
          "sessions": ["pm-alpha", "pm-beta"]}
B_ORG = {"key": "org-b/2", "owner": "org-b", "number": 2, "gh_config": "gh-b",
         "url": "https://host.example.com/orgs/org-b/projects/2", "sessions": ["pm-gamma"]}
B_ORG2 = dict(B_ORG, key="org-b/3", number=3, sessions=["pm-alpha"])
RIG = {"local/rig.json": dump({"boards": [B_USER, B_ORG, B_ORG2]})}
SESS = docs("sessions", [("S01", 2, {"name": "pm-alpha"}), ("S02", 1, {"name": "pm-beta"}),
                         ("S03", 5, {"name": "pm-gamma"})])
BSTATE = SHADOW + "/board-feed-state.json"


def node(i, status, number=None, title=None):
    content = {k: v for k, v in (("number", number), ("title", title)) if v is not None}
    return {"id": i, "status": {"name": status} if status else None, "content": content}


def page(nodes, more=False, cursor=None, cost=1, remaining=4000):
    return json.dumps({"data": {"rateLimit": {"cost": cost, "remaining": remaining},
                                "owner": {"projectV2": {"items": {"totalCount": len(nodes),
                                                                  "pageInfo": {"hasNextPage": more,
                                                                               "endCursor": cursor},
                                                                  "nodes": nodes}}}}})


def gql_argv(bf, board, after=None):
    a = ["api", "graphql", "-f", f"query={bf.items_query(board)}", "-f", f"login={board['owner']}",
         "-F", f"number={board['number']}"]
    return a + (["-f", f"after={after}"] if after else [])


def rate(n):
    return {"argv": ["api", "rate_limit"], "stdout": json.dumps({"resources": {"graphql": {"remaining": n}}}),
            "stderr": "", "exit": 0}


def answer(argv, stdout, exit_=0, stderr=""):
    return {"argv": argv, "stdout": stdout, "stderr": stderr, "exit": exit_}


def board_feed(bf):
    good = [rate(4000),
            answer(gql_argv(bf, B_USER), page([node("PVTI_a1", "Todo", 11), node("PVTI_a2", "Done", 12)],
                                              more=True, cursor="c1")),
            answer(gql_argv(bf, B_USER, "c1"), page([node("PVTI_a3", None, None, "draft " + "w" * 50),
                                                     node("PVTI_a4", "In Progress", 13)], cost=2)),
            answer(gql_argv(bf, B_ORG), page([node("I1", "Todo", 1)], cost=3)),
            answer(gql_argv(bf, B_ORG2), "", 1, "\n  HTTP 502: bad gateway\nmore\n")]
    snap = {"PVTI_a1": {"s": "In Progress", "n": "#11"}, "PVTI_gone": {"s": "Todo", "n": "#9"}}
    moved = {BSTATE: dump({"boards": {"owner-a/45": {"v": 2, "snapshot": snap, "recent": [], "last_run": 1.0}}})}
    base = {**RIG, **SESS}
    return [
        case("force-first-sight", ["--force"], base, fakes={"gh": good}),
        case("force-moves", ["--force"], {**base, **moved}, fakes={"gh": good}),
        case("dry-run", ["--dry-run"], {**base, **moved}, fakes={"gh": good}),
        case("not-due", [], {**base, BSTATE: dump({"boards": {}, "last_run": CLOCK - 60})}, fakes={"gh": good}),
        case("due-remote", [], {**base, BSTATE: dump({"boards": {}, "last_run": CLOCK - 4000}),
                                **docs("meta", [("settings", 1, {"user_state": "remote"})])}, fakes={"gh": good}),
        case("sleeping", [], {**base, **docs("meta", [("settings", 1, {"user_state": "sleeping"})])},
             fakes={"gh": good}),
        case("budget-low", ["--force"], base, fakes={"gh": [rate(500)]}),
        case("budget-gh-fails", ["--force"], base,
             fakes={"gh": [answer(["api", "rate_limit"], "", 4, "gh: auth required\n")]}),
        case("state-explicit", ["--force", "--state", SHADOW + "/b2/state.json", "--store-root=" + STORE],
             base, fakes={"gh": good}),
        case("boards-not-object", [], {**base, BSTATE: dump({"boards": [1]})}, fakes={"gh": good}),
        case("no-rig", ["--force"], SESS, fakes={"gh": good}),
        case("bad-arg", ["--forc", "--nope"], {}),
        case("help", ["--help"], {}),
    ]


# ---- live mode (#14224): the same cases on the live paths, plus the script changes since the 13d3208646 freeze ----

TMUX = ["list-sessions", "-F", "#{session_name}"]
CUT, FULL = "pm-abcdefghijklmnopqrst", "pm-abcdefghijklmnopqrstuvwxyz"     # the registry cuts a name at 23 characters


def live(c):
    """Case `c` with every trial-store path moved to its live place, and the live switch set."""
    inbox = "altbox" if "SUPERVISOR_INBOX_DIR" in c["env"] else "inbox"

    def moved(s):
        for old, new in ((SHADOW + "/dashboard-feed.json", inbox + "/dashboard-feed.json"),
                         (BSTATE, "inbox/board-feed-state.json"), (STORE, "local/owner-queue"),
                         (SHADOW + "/", "elsewhere/")):
            s = s.replace(old, new)
        return s

    return {**c, "argv": [moved(a) for a in c["argv"]], "files": {moved(k): v for k, v in c["files"].items()},
            "env": {**c["env"], "TRUSTY_ARCHITECT_FEEDS_LIVE": "1"}}


def dashboard_feed_live():
    none = {"tmux": [answer(TMUX, "", 1, "no server running\n")]}
    cut = {**feed_inputs(), "sess/105.json": json.dumps({"sessionId": "s-ff06", "tmux": CUT + ":0.0"})}

    def names(*n):
        return {"tmux": [answer(TMUX, "".join(x + "\n" for x in n))]}
    more = [
        case("names-restored", [], cut, FEED_ENV, names("pm-alpha", FULL)),
        case("names-ambiguous", [], cut, FEED_ENV, names(FULL, FULL + "2")),
        case("names-tmux-fails", [], cut, FEED_ENV, none),
        case("ledger-is-dir-keeps-accounts", ["--ledger", "local/usage"], {**feed_inputs(), **STALE}, FEED_ENV, none),
        case("ledger-missing-keeps-accounts", ["--ledger", "nope.jsonl"], {**feed_inputs(), **STALE}, FEED_ENV, none),
    ]
    quiet = [c for c in dashboard_feed() if c["name"] not in ("bad-arg", "help")]
    return [live({**c, "fakes": none}) for c in quiet] + [live(c) for c in more]


def board_feed_live(bf):
    base = {**RIG, **SESS}
    ok = {"gh": [rate(500)]}

    def stamp(u):
        return {**base, "inbox/gh-cooldown.json": json.dumps({"until": u})}
    more = [
        case("cooldown-held", ["--force"], stamp(CLOCK + 60), fakes=ok),
        case("cooldown-over", ["--force"], stamp(CLOCK), fakes=ok),
        case("cooldown-bad-json", ["--force"], {**base, "inbox/gh-cooldown.json": "{oops"}, fakes=ok),
    ]
    # no-rig: in live mode the port refuses a missing board table; the script's table is in its code.
    return [live(c) for c in board_feed(bf) if c["name"] not in ("bad-arg", "help", "no-rig")] + [live(c) for c in more]


def record(recorder, prog, script, c, tmp):
    seed = os.path.join(tmp, "seed")
    shutil.rmtree(seed, ignore_errors=True)
    os.makedirs(seed)
    for rel, text in c["files"].items():
        p = os.path.join(seed, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w", encoding="utf-8") as fh:
            fh.write(text)
    cmd = [recorder, "record", "--clock", str(CLOCK), "--out", os.path.join(HERE, script, c["name"] + ".json")]
    for top in sorted(os.listdir(seed)):
        cmd += ["--seed", f"{os.path.join(seed, top)}={top}"]
    for k, v in c["env"].items():
        cmd += ["--env", f"{k}={v}"]
    if c["fakes"]:
        ff = os.path.join(tmp, "fakes.json")
        with open(ff, "w", encoding="utf-8") as fh:
            json.dump(c["fakes"], fh)
        cmd += ["--fakes", ff]
    cmd += ["--", prog] + c["argv"]
    r = subprocess.run(cmd, capture_output=True, text=True)
    if r.returncode:
        sys.exit(f"{script}/{c['name']}: {r.stderr.strip()}")


def scripts_of(bf):
    return {"dashboard_feed": dashboard_feed, "board_feed": lambda: board_feed(bf),
            "dashboard_feed_live": dashboard_feed_live, "board_feed_live": lambda: board_feed_live(bf)}


class NoQuery:
    """Stands in for the frozen `board_feed` where only the case names count."""
    @staticmethod
    def items_query(_board):
        return ""


def main(argv):
    if argv == ["--list"]:        # #14224: feeds_live_14224.rs checks its list of open cases against this
        print(json.dumps({s: [c["name"] for c in cases()] for s, cases in scripts_of(NoQuery).items()}))
        return
    scripts_dir, recorder = argv[0], argv[1]
    sys.path.insert(0, scripts_dir)
    import board_feed as bf  # noqa: E402 - the frozen module, for its query text
    scripts = scripts_of(bf)
    for script in argv[2:] or ["dashboard_feed", "board_feed"]:
        prog = os.path.join(scripts_dir, f"feeds_{script}_driver.py")
        shutil.copyfile(os.path.join(HERE, script.removesuffix("_live"), "driver.py"), prog)
        os.makedirs(os.path.join(HERE, script), exist_ok=True)
        for old in os.listdir(os.path.join(HERE, script)):
            if old.endswith(".json"):
                os.remove(os.path.join(HERE, script, old))
        with tempfile.TemporaryDirectory() as tmp:
            cases = scripts[script]()
            for c in cases:
                record(recorder, prog, script, c, tmp)
        print(f"{script}: {len(cases)} recordings")


if __name__ == "__main__":
    main(sys.argv[1:])
