"""Records the gh_limit.poll goldens for tests/gh_limit_poll_parity.rs (#12294 C4a).

Usage: python3 -I gen.py <architect checkout> <freeze sha> <out.json>
Exports `scripts/` at the freeze commit (git archive, read-only; freeze_source.extract), loads the frozen
fleet-poll.py by path and calls its `gh_limit.poll(now, alert, dry_run, logdir, accounts, reader, path)` the way
`gh_limit_alerts` does, with the frozen `alert` as make_alert. Each case is a list of steps on one temp world:
- `stamp`: the stamp file's text before the first step (absent: no file);
- `logs`: per step, text appended to a daemon log file before the poll (`{name: text}`);
- `accounts`: [name, has_dir]; a config dir `$TMP/cfg-<name>` exists only when has_dir;
- `reads`: per step, the reader's answers in call order: {"resources": {...}} or {"raise": class};
- `now`, `dry_run` per step.
`expect` per step holds the alerts, the exception the poll raised ("Class: message" or null), the accounts the
reader was called for, and the stamp and quota files' exact text afterwards (null: no file).
The quota file's `_note` ends with an internal task id tag; the recording drops that tag (ID_TAG), the port's one
departure. Every value is synthetic; no real log, stamp, account or network is read.
"""
import importlib.util
import json
import os
import re
import shutil
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE, OUT = sys.argv[1], sys.argv[2], sys.argv[3]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
for k in ("GH_COOLDOWN_FILE", "GH_QUOTA_FILE", "SUPERVISOR_INBOX_DIR", "TM_DAEMON_LOG_DIR", "PYTEST_CURRENT_TEST"):
    os.environ.pop(k, None)
spec = importlib.util.spec_from_file_location("fleet_poll", os.path.join(SRC, "fleet-poll.py"))
fp = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fp)
gl = fp.gh_limit

ID_TAG = re.compile(r", ar-\w+@\d+\)")
NOW = 1_791_600_000.0          # 2026-10-10T02:40:00Z
DAY = "2026-10-10"
PREV = "2026-10-09"
LOG = f"trusty-mpm.log.{DAY}"
OLD = f"trusty-mpm.log.{PREV}"


def stamp_at(t):
    import time
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(t))


def refusal(t, comp="trusty_mpm::session_manager::worktree_reclaim", acct="acme", level="WARN"):
    return (f"{stamp_at(t)}.268621Z  {level} {comp}: worktree-reclaim: lookup failed reason=`gh` exited 1: GraphQL: "
            f"API rate limit already exceeded for user ID 1. (resolved gh identity: GH_CONFIG_DIR=/home/user/.trusty-mpm/gh-accounts/{acct}, -GH_TOKEN)\n")


NOISE = f"{stamp_at(NOW - 30)}.000000Z  INFO trusty_mpm::x: nothing to see\n"


def res(core=None, graphql=None, search=None):
    out = {}
    for k, v in (("core", core), ("graphql", graphql), ("search", search)):
        if v is not None:
            out[k] = {"limit": v[0], "remaining": v[1], "reset": v[2]}
    return {"resources": out}


RESET = int(NOW) + 1800
RESET2 = RESET + 3600
OK = res((5000, 4000, RESET), (5000, 4900, RESET), (30, 30, RESET))

CASES = [
    {"name": "first-run-reads-only-the-last-15-min", "steps": [
        {"logs": {LOG: refusal(NOW - 1200) + NOISE + refusal(NOW - 120) + refusal(NOW - 60, acct="zeta")}}]},
    {"name": "block-extends-then-rearms-after-quiet", "stamp": json.dumps({"log": LOG, "offset": 0}), "steps": [
        {"logs": {LOG: refusal(NOW - 60)}},
        {"now": NOW + 300, "logs": {LOG: refusal(NOW + 240, comp="trusty_mpm::gh::pr_watch", acct="")}},
        {"now": NOW + 1500, "logs": {LOG: refusal(NOW + 1450)}}]},
    {"name": "two-blocks-in-one-read", "stamp": json.dumps({"log": LOG, "offset": 0}), "steps": [
        {"logs": {LOG: refusal(NOW - 2400) + refusal(NOW - 2300) + refusal(NOW - 600)}}]},
    {"name": "midnight-rotation", "stamp": json.dumps({"log": OLD, "offset": 0}), "steps": [
        {"logs": {OLD: refusal(NOW - 9000 - 86400 + 86000), LOG: refusal(NOW - 30)}}]},
    {"name": "missing-file", "stamp": json.dumps({"log": LOG, "offset": 40}), "steps": [{}]},
    {"name": "truncated-file-restarts", "stamp": json.dumps({"log": LOG, "offset": 99999}), "steps": [
        {"logs": {LOG: refusal(NOW - 30)}}]},
    {"name": "partial-line-waits", "stamp": json.dumps({"log": LOG, "offset": 0}), "steps": [
        {"logs": {LOG: refusal(NOW - 30).rstrip("\n")}},
        {"now": NOW + 60, "logs": {LOG: "\n"}}]},
    {"name": "bad-time-and-no-level", "stamp": json.dumps({"log": LOG, "offset": 0}), "steps": [
        {"logs": {LOG: "garbage line API rate limit already exceeded\n" + refusal(NOW - 10, level="warn")}}]},
    {"name": "non-ascii-component-and-tie", "stamp": json.dumps({"log": LOG, "offset": 0, "account": "kept"}), "steps": [
        {"logs": {LOG: refusal(NOW - 50, comp="x::réessai", acct="") + refusal(NOW - 40, comp="x::b", acct="")
                  + refusal(NOW - 40, comp="x::a", acct="") + refusal(NOW - 30, comp="x::a", acct="")
                  + refusal(NOW - 20, comp="x::réessai", acct="")}}]},
    {"name": "stamp-not-json", "stamp": "{not json", "steps": [{"logs": {LOG: refusal(NOW - 30)}}]},
    {"name": "core-thresholds-burn-and-rearm", "accounts": [["acme", True]], "steps": [
        {"reads": [res((5000, 2600, RESET))]},
        {"now": NOW + 30, "reads": []},
        {"now": NOW + 61, "reads": [res((5000, 2500, RESET))]},
        {"now": NOW + 200, "reads": [res((5000, 1200, RESET), (5000, 4000, RESET), (30, 5, RESET))]},
        {"now": NOW + 300, "reads": [res((5000, 400, RESET), (5000, 900, RESET), (30, 4, RESET))]},
        {"now": NOW + 400, "reads": [res((5000, 4999, RESET2))]},
        {"now": NOW + 500, "reads": [res((5000, 100, RESET2))]}]},
    {"name": "jump-past-two-thresholds", "accounts": [["acme", True], ["zeta", True]], "steps": [
        {"reads": [res((5000, 1000, RESET)), OK]}]},
    {"name": "failed-read-keeps-last-good", "accounts": [["acme", True]], "steps": [
        {"reads": [OK]},
        {"now": NOW + 61, "reads": [{"raise": "RuntimeError"}]},
        {"now": NOW + 122, "reads": [res((0, 0, RESET))]},
        {"now": NOW + 183, "reads": [{"resources": {"core": {"limit": 5000}}}]},
        {"now": NOW + 244, "reads": [{"resources": {"core": {"limit": "x", "remaining": 1, "reset": 1}}}]},
        {"now": NOW + 305, "reads": [res((5000, 2000, RESET), (5000, None, RESET))]},
        {"now": NOW + 366, "reads": [res((5000, 2000, RESET), ("5000", 1, RESET))]},
        {"now": NOW + 427, "reads": [{"resources": [1]}]},
        {"now": NOW + 488, "reads": [OK]}]},
    {"name": "missing-config-dir-is-skipped", "accounts": [["acme", False], ["zeta", True]], "steps": [
        {"reads": [OK]}]},
    {"name": "cooldown-makes-no-call", "accounts": [["acme", True]], "steps": [
        {"logs": {LOG: refusal(NOW - 30)}, "reads": []},
        {"now": NOW + 700, "reads": [OK]}]},
    {"name": "dry-run-writes-nothing", "accounts": [["acme", True]], "steps": [
        {"dry_run": True, "logs": {LOG: refusal(NOW - 30)}, "reads": []},
        {"dry_run": True, "now": NOW + 1000, "reads": [res((5000, 100, RESET))]}]},
    {"name": "bad-offset-raises", "stamp": json.dumps({"log": LOG, "offset": "x"}), "steps": [{}]},
    {"name": "null-offset-raises", "stamp": json.dumps({"log": LOG, "offset": None}), "steps": [{}]},
    {"name": "bad-last-refusal-raises", "stamp": json.dumps({"log": LOG, "offset": 0, "last_refusal": "soon"}), "steps": [
        {"logs": {LOG: refusal(NOW - 30)}}]},
    {"name": "bad-until-raises", "stamp": json.dumps({"log": LOG, "offset": 0, "until": [1]}), "steps": [{}]},
    {"name": "bad-rest-entry-raises", "stamp": json.dumps({"log": LOG, "offset": 0, "rest": {"acme": [1]}}),
     "accounts": [["acme", True]], "steps": [{}]},
    {"name": "bad-rest-at-raises", "stamp": json.dumps({"log": LOG, "offset": 0, "rest": {"acme": {"at": "x"}}}),
     "accounts": [["acme", True]], "steps": [{}]},
]


class Reader:
    def __init__(self, tmp):
        self.tmp, self.answers, self.calls = tmp, [], []

    def __call__(self, cfg):
        self.calls.append(os.path.basename(cfg)[len("cfg-"):])
        a = self.answers.pop(0)
        if "raise" in a:
            raise {"RuntimeError": RuntimeError}[a["raise"]]("gh api rate_limit exit 1")
        return json.loads(json.dumps(a["resources"]))


def text_of(path, tmp):
    if not os.path.exists(path):
        return None
    with open(path, encoding="utf-8") as f:
        return ID_TAG.sub(")", f.read().replace(tmp, "$TMP"))


def run_case(case):
    tmp = os.path.realpath(tempfile.mkdtemp())
    try:
        logs = os.path.join(tmp, "logs")
        os.makedirs(logs)
        stamp, quota = os.path.join(tmp, "gh-cooldown.json"), os.path.join(tmp, "usage", "gh-quota.json")
        os.environ["GH_QUOTA_FILE"] = quota
        if "stamp" in case:
            with open(stamp, "w", encoding="utf-8") as f:
                f.write(case["stamp"])
        accounts = []
        for name, has_dir in case.get("accounts", []):
            cfg = os.path.join(tmp, f"cfg-{name}")
            if has_dir:
                os.makedirs(cfg)
            accounts.append((name, cfg))
        reader = Reader(tmp)
        out = []
        for step in case["steps"]:
            for name, text in step.get("logs", {}).items():
                with open(os.path.join(logs, name), "a", encoding="utf-8") as f:
                    f.write(text)
            reader.answers, reader.calls = list(step.get("reads", [])), []
            raised = None
            try:
                alerts = gl.poll(step.get("now", NOW), fp.alert, dry_run=step.get("dry_run", False), logdir=logs,
                                 accounts=accounts, reader=reader, path=stamp)
            except Exception as e:  # fleet-poll's gh_limit_alerts logs it and raises nothing
                alerts, raised = [], f"{type(e).__name__}: {e}"
            assert raised or not reader.answers, (case["name"], "unused answers")
            out.append({"alerts": alerts, "raised": raised, "calls": reader.calls,
                        "stamp": text_of(stamp, tmp), "quota": text_of(quota, tmp)})
        return out
    finally:
        os.environ.pop("GH_QUOTA_FILE", None)
        shutil.rmtree(tmp)


cases = []
for c in CASES:
    steps = [dict(s, now=s.get("now", NOW)) for s in c["steps"]]
    cases.append(dict(c, steps=steps, expect=run_case(dict(c, steps=steps))))
golden = {"source": freeze_source.source(CHECKOUT, FREEZE, ["fleet-poll.py"], SRC), "now": NOW, "cases": cases}
with open(OUT, "w", encoding="utf-8") as f:
    json.dump(golden, f, indent=1, ensure_ascii=False)
    f.write("\n")
