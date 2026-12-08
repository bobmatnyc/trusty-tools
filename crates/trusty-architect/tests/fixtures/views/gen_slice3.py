"""Slice 3 of the view goldens (#12299): dashboard_pane.capture, dashboard_pane_tail and dashboard_tasks.activity.

Run by gen.py (exec'd into its namespace after gen_slice2.py, so it uses gen.py's NOW, AR, sj and CALLS and
slice 2's SCHEMA and FILES_SQL). The frozen modules are imported inside the calls only, so the earlier
goldens' `source` records stay as they were.

pane (`call.kind`): `capture` runs dashboard_pane.capture once per `calls` entry against one fresh module
cache, with `tmux` faked per verb (`list-sessions`, `capture-pane`): a list of answers used in order (the
last repeats), each `"timeout"`, `"missing"` or `{code, stdout | hex, stderr}`, decoded as subprocess's
text mode does (strict UTF-8, universal newlines). The answer is `{"results": [...], "argv": [...]}`, the
argv of every tmux call included. `tail` runs dashboard_pane_tail.PaneTailProvider.session_pane_tail per
`calls` entry against one provider and a fake poller: `panes` is the list_panes answer (or `{"error": msg}`
for a TmuxError, `{"raise": msg}` for an OSError), `captures` the capture_pane answers in order, each a
string, `{"repeat", "count"}`, `{"error": msg}`, `{"raise": msg}` or `{"value": v}` (a non-str answer).
Each result is `dataclasses.asdict` of the PaneTail or PaneTailFailure plus its `type`.
activity: dashboard_tasks.activity(items, now, db) with each item's ids as a set; tasks.db is built from
SQL in the temp tree. No real tmux, clock or tasks.db is touched.
"""
import dataclasses
import subprocess

AR_T = AR + "-T"


def _decode(b):
    """subprocess text mode: strict UTF-8 (UnicodeDecodeError escapes), then universal newlines."""
    return b.decode("utf-8").replace("\r\n", "\n").replace("\r", "\n")


def _answer(spec, i):
    return spec[min(i, len(spec) - 1)]


def call_pane(c, root):
    if c["kind"] == "tail":
        return _pane_tail(c)
    dp = importlib.import_module("dashboard_pane")
    dp._cache.clear()
    argv_log, used = [], {}

    def run(argv, **kw):
        assert kw == {"capture_output": True, "text": True, "timeout": 3}, kw
        argv_log.append(list(argv))
        verb = argv[1]
        r = _answer(c["tmux"][verb], used.get(verb, 0))
        used[verb] = used.get(verb, 0) + 1
        if r == "timeout":
            raise subprocess.TimeoutExpired(argv, kw.get("timeout"))
        if r == "missing":
            raise FileNotFoundError(2, "No such file or directory", "tmux")
        out = bytes.fromhex(r["hex"]) if "hex" in r else r.get("stdout", "").encode()
        err = bytes.fromhex(r["stderr_hex"]) if "stderr_hex" in r else r.get("stderr", "").encode()
        return subprocess.CompletedProcess(argv, r["code"], stdout=_decode(out), stderr=_decode(err))

    results = []
    for k in c["calls"]:
        st, payload = dp.capture(k["session"], k.get("lines"), run=run, now=lambda: k["now"],
                                 use_cache=k.get("use_cache", True))
        results.append([st, payload])
    return {"results": results, "argv": argv_log}


class TmuxError(Exception):
    pass


def _materialize_capture(spec):
    if isinstance(spec, dict) and "repeat" in spec:
        return spec["repeat"] * spec["count"]
    return spec


def _pane_tail(c):
    pt = importlib.import_module("dashboard_pane_tail")
    log, used = [], [0]
    clock = [0.0]

    class Poller:
        TmuxError = TmuxError

        def list_panes(self):
            p = c["panes"]
            if isinstance(p, dict) and "error" in p:
                raise TmuxError(p["error"])
            if isinstance(p, dict) and "raise" in p:
                raise OSError(p["raise"])
            return p

        def capture_pane(self, pane, history=None, join=False):
            log.append([pane.get("pane"), history, join])
            spec = _answer(c["captures"], used[0])
            used[0] += 1
            if isinstance(spec, dict) and "error" in spec:
                raise TmuxError(spec["error"])
            if isinstance(spec, dict) and "raise" in spec:
                raise OSError(spec["raise"])
            if isinstance(spec, dict) and "value" in spec:
                return spec["value"]
            return _materialize_capture(spec)

    prov = pt.PaneTailProvider(Poller(), clock=lambda: clock[0])
    results = []
    for k in c["calls"]:
        clock[0] = k["now"]
        r = prov.session_pane_tail(k["name"], k.get("n"))
        results.append(dict(dataclasses.asdict(r), type=type(r).__name__))
    return {"results": results, "captures": log}


def call_activity(c, root):
    dt_ = importlib.import_module("dashboard_tasks")
    return dt_.activity({k: set(v) for k, v in c["items"].items()}, c["now"], db=c["db"])


CALLS["pane"] = call_pane
CALLS["activity"] = call_activity

# ---------------------------------------------------------------- pane: capture cases

LIVE = {"code": 0, "stdout": "tm-alpha\ntm-alpha-02\n  tm-beta  \n\ntm-crm-02\ntm-x.y_z-1\n"}
SHOWCASE = "\n".join([
    "plain line   \t",
    "-----BEGIN RSA PRIVATE KEY----- MIIEow rest",
    "A" * 32,
    "-----END RSA PRIVATE KEY-----",
    "one -----BEGIN PRIVATE KEY-----abc-----END EC PRIVATE KEY----- tail",
    "-----BEGIN PUBLIC KEY----- stays",
    "Authorization: Bearer abc.def",
    "proxy-authorization=xyz and more",
    "X-Api-Key :  k1 k2",
    "curl -H 'bearer tok123' -X",
    "export GITHUB_TOKEN=ghp_abcdefgh",
    '"password": "hunter2"',
    "db_pwd = 'se cret' after",
    'my.api.KEY:"quoted value" after',
    'my_token = "unterminated',
    "token=",
    "KEY=kelvin ſecret=longs authİzation: dotted",
    "éTOKEN=accent",
    "sk-abcdefgh12345678 AKIA1234567890ABCDEF xoxb-1234567890-abc gho_12345678",
    "jwt eyJhbGciOi.eyJzdWIi.sig-_x and eyJonly.one",
    "================================================================",
    "----------------------------------------------------------------",
    "___________________________________________-a",
    "/usr/local/lib/python3/site/packages/somewhere/deep/inside/x.py",
    "sha 0123456789abcdef0123456789abcdef01234567 end",
    "ruler-ish -=-=-=-=-=-=-=-=-=-=-=-=-=-=-=-=-=-=abcdefghijklmnop",
    "short_run_ABCDEFGHIJKLMNOPQRSTUVWXYZabcde",
    "mix\rcr line",
    "",
    "   ",
    "",
])
MANY = "".join("l%03d %s\n" % (i, "x" * (i % 7)) for i in range(260)) + "\n\n"
PANE_ARGV = {"capture-pane": [{"code": 0, "stdout": MANY}]}
CAP_CALL = {"kind": "capture", "tmux": {"list-sessions": [LIVE], "capture-pane": [{"code": 0, "stdout": SHOWCASE}]},
            "calls": [{"session": "tm-alpha", "lines": "12", "now": NOW}]}
LINES = [None, "abc", "5", "999", " 12 ", "+15", "1_2", "١٢", "-3", "12.0", "1" * 4300, "1" * 4301,
         "0" * 4299 + "15", "1__2", "_12", " 15 ", "99999999999999999999999", "", "1 2"]
PANE = [
    {"name": "capture-showcase", "files": {}, "call": dict(CAP_CALL, calls=[{"session": "tm-alpha", "now": NOW}])},
    {"name": "capture-truncated", "files": {}, "call": CAP_CALL},
    {"name": "capture-lines-values", "files": {},
     "call": dict(CAP_CALL, tmux=dict(PANE_ARGV, **{"list-sessions": [LIVE]}),
                  calls=[{"session": "tm-beta", "lines": v, "now": NOW, "use_cache": False} for v in LINES])},
    {"name": "capture-bad-names", "files": {},
     "call": dict(CAP_CALL, calls=[{"session": s, "now": NOW} for s in
                                   ["", "tm-", "tm-" + "a" * 64, "tm-" + "a" * 65, "tm-a b", "xx-alpha",
                                    "tm-é", "tm-a\n", "TM-alpha", "tm-crm", "tm-alpha-0"]])},
    {"name": "capture-name-at-limit", "files": {},
     "call": dict(CAP_CALL, tmux={"list-sessions": [{"code": 0, "stdout": "tm-" + "a" * 64 + "\ntm-x.y_z-1\n"}],
                                  "capture-pane": [{"code": 0, "stdout": "ok\n"}]},
                  calls=[{"session": "tm-" + "a" * 64, "now": NOW}, {"session": "tm-x.y_z-1", "now": NOW}])},
    {"name": "list-sessions-timeout", "files": {},
     "call": dict(CAP_CALL, tmux={"list-sessions": ["timeout"], "capture-pane": ["timeout"]})},
    {"name": "list-sessions-missing", "files": {},
     "call": dict(CAP_CALL, tmux={"list-sessions": ["missing"], "capture-pane": ["missing"]})},
    {"name": "list-sessions-no-server", "files": {},
     "call": dict(CAP_CALL, tmux={"list-sessions": [{"code": 1, "stdout": "tm-alpha\n",
                                                     "stderr": "no server running on /tmp/tmux-0/default\n"}],
                                  "capture-pane": ["timeout"]})},
    {"name": "list-sessions-other-error", "files": {},
     "call": dict(CAP_CALL, tmux={"list-sessions": [{"code": 1, "stdout": "", "stderr": "error connecting\n"}],
                                  "capture-pane": ["timeout"]})},
    {"name": "list-sessions-line-separators", "files": {},
     "call": dict(CAP_CALL, tmux={"list-sessions": [{"code": 0, "stdout": "tm-x\x1ctm-alpha tm-y\r\n"}],
                                  "capture-pane": [{"code": 0, "stdout": "a\nb\n"}]})},
    {"name": "capture-timeout", "files": {},
     "call": dict(CAP_CALL, tmux={"list-sessions": [LIVE], "capture-pane": ["timeout"]})},
    {"name": "capture-missing-binary", "files": {},
     "call": dict(CAP_CALL, tmux={"list-sessions": [LIVE], "capture-pane": ["missing"]})},
    {"name": "capture-nonzero", "files": {},
     "call": dict(CAP_CALL, tmux={"list-sessions": [LIVE], "capture-pane": [{"code": 1, "stdout": "x\n"}]})},
    {"name": "capture-empty", "files": {},
     "call": dict(CAP_CALL, tmux={"list-sessions": [LIVE], "capture-pane": [{"code": 0, "stdout": ""}]})},
    {"name": "capture-blank-only", "files": {},
     "call": dict(CAP_CALL, tmux={"list-sessions": [LIVE], "capture-pane": [{"code": 0, "stdout": "  \n\t\n\n"}]})},
    {"name": "capture-cache", "files": {},
     "call": dict(CAP_CALL, tmux={"list-sessions": [LIVE], "capture-pane": [
         {"code": 0, "stdout": "first\n"}, {"code": 0, "stdout": "second\n"}, {"code": 0, "stdout": "third\n"},
         {"code": 0, "stdout": "fourth\n"}, {"code": 0, "stdout": "fifth\n"}]},
                  calls=[{"session": "tm-alpha", "now": NOW}, {"session": "tm-alpha", "now": NOW + 2.9},
                         {"session": "tm-alpha", "now": NOW - 50}, {"session": "tm-alpha", "now": NOW + 3},
                         {"session": "tm-alpha", "now": NOW + 3.5, "use_cache": False},
                         {"session": "tm-alpha", "now": NOW + 3.6},
                         {"session": "tm-alpha", "lines": "40", "now": NOW + 3.7},
                         {"session": "tm-alpha", "lines": "41", "now": NOW + 3.8},
                         {"session": "tm-beta", "now": NOW + 3.9}])},
    {"name": "capture-failure-not-cached", "files": {},
     "call": dict(CAP_CALL, tmux={"list-sessions": [LIVE], "capture-pane": [
         {"code": 1, "stdout": ""}, {"code": 0, "stdout": "now it works\n"}]},
                  calls=[{"session": "tm-alpha", "now": NOW}, {"session": "tm-alpha", "now": NOW + 1}])},
    {"name": "captured-at-rounds-up", "files": {},
     "call": dict(CAP_CALL, calls=[{"session": "tm-alpha", "now": 1764700000.9999996},
                                   {"session": "tm-beta", "now": 1764700000.9999994}])},
    {"name": "capture-not-utf8", "files": {},
     "call": dict(CAP_CALL, tmux={"list-sessions": [LIVE], "capture-pane": [{"code": 0, "hex": "6f6b0aff0a"}]})},
    {"name": "list-sessions-stderr-not-utf8", "files": {},
     "call": dict(CAP_CALL, tmux={"list-sessions": [{"code": 1, "stdout": "", "stderr_hex": "c328"}],
                                  "capture-pane": ["timeout"]})},
]

# ---------------------------------------------------------------- pane: tail cases

PANES = [{"session": "tm-alpha", "pane": "%1", "active": "10"}, {"session": "tm-alpha", "pane": "%2", "active": "11"},
         {"session": "tm-alpha-02", "pane": "%3", "active": "11"}, {"session": "tm-beta", "pane": "%4", "active": "01"},
         {"session": "tm-beta", "pane": "%5", "active": "10"}, {"session": "tm-gamma", "pane": "%6"}]
TAIL_TEXT = "\r\n".join([
    "\x1b[1;32mgreen\x1b[0m and \x1b]0;title\x07osc \x1b]8;;http://x\x1b\\link\x1b\\ \x1bPdcs\x1b\\ \x1b(B\x1b= bell\x07 nul\x00 c1\x85",
    "-----BEGIN OPENSSH PRIVATE KEY-----",
    "aB" * 20,
    "-----END OPENSSH PRIVATE KEY-----",
    "half -----END CERTIFICATE----- after",
    "Authorization: Basic dXNlcjpwYXNz",
    "Authorization:   ",
    "BEARER abc.def;rest",
    "jwt eyJhbGciOi.eyJzdWIi.sig-_x",
    "https://user:pa55@host.example.com/x and ftp://a:b@c",
    "ghp_abcdefghijkl1 github_pat_ABCDEFGHIJKL sk-abcdefghijkl1 xsk-abcdefghijkl1",
    "AKIAABCDEFGHIJKL ASIAABCDEFGHIJKLMNOP ASIAABCDEFGHIJKLMNOPQ",
    "AIza" + "B" * 35 + "x xoxe-12-ab xapp-1-x",
    'config "api_key": "abc\\"def" tail',
    "PASSWORD = correct horse battery",
    "private-key: 'q\\'x' after",
    "credential:",
    "access_key=AKIA",
    "export SECRET_TOKEN=abc",
    "Base64 QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlqa2xtbm9wcXJzdHV2d3h5eg== end",
    "path /Users/someone/Library/ApplicationSupport/SomeVendor/SomeProduct/Cache/Data1 ok",
    "hex 0123456789abcdef0123456789abcdef0123456789abcdef ok",
    "lowercase " + "abcdefghij" * 5,
    "export X=ghp_ABCDEFGHIJ",
    "KLMNOPQRSTUV rest of row",
    "password = correct horse",
    "battery staple and more",
    "next row is clean",
    "token begins tok=ghp_" + "Q" * 20,
    "R" * 40,
    "S" * 10 + " tail",
    "w" * 299 + "[masked:x]",
    "v" * 295 + "ghp_abcdefghijklmnop",
    "u" * 305,
    "",
    "   ",
    "",
])
TAIL_CALL = {"kind": "tail", "panes": PANES, "captures": [TAIL_TEXT], "calls": [{"name": "tm-alpha", "now": NOW}]}
SHORT = "\n".join("row %d" % i for i in range(50)) + "\n\n  \n"
PANE += [
    {"name": "tail-showcase", "files": {}, "call": dict(TAIL_CALL, calls=[{"name": "tm-alpha", "n": 200, "now": NOW}])},
    {"name": "tail-truncated-default", "files": {}, "call": TAIL_CALL},
    {"name": "tail-n-values", "files": {},
     "call": dict(TAIL_CALL, captures=[SHORT], calls=[
         {"name": "tm-beta", "now": NOW}, {"name": "tm-beta", "n": None, "now": NOW + 10},
         {"name": "tm-beta", "n": 5, "now": NOW + 20}, {"name": "tm-beta", "n": 45, "now": NOW + 30},
         {"name": "tm-beta", "n": 500, "now": NOW + 40}, {"name": "tm-beta", "n": -1, "now": NOW + 50}])},
    {"name": "tail-pane-choice", "files": {},
     "call": dict(TAIL_CALL, captures=["x\n"], calls=[{"name": n, "now": NOW} for n in
                                                     ["tm-alpha", "tm-beta", "tm-gamma", "tm-alpha-02", "tm-al",
                                                      "tm-delta", "it's \"q\""]])},
    {"name": "tail-cache", "files": {},
     "call": dict(TAIL_CALL, captures=["one\n", "two\n", "three\n", "four\n"], calls=[
         {"name": "tm-beta", "now": NOW}, {"name": "tm-beta", "now": NOW + 2.9},
         {"name": "tm-beta", "now": NOW + 3}, {"name": "tm-beta", "n": 41, "now": NOW + 3.1},
         {"name": "tm-beta", "now": NOW + 1}])},
    {"name": "tail-failures-not-cached", "files": {},
     "call": dict(TAIL_CALL, captures=[{"error": "can't find pane: %4"}, {"value": None}, {"value": 5},
                                       {"value": ["l"]}, "ok\n"], calls=[
         {"name": "tm-beta", "now": NOW + i * 0.1} for i in range(6)])},
    {"name": "tail-list-panes-error", "files": {},
     "call": dict(TAIL_CALL, panes={"error": "no server running on /tmp/tmux-0/default"})},
    {"name": "tail-empty-capture", "files": {}, "call": dict(TAIL_CALL, captures=[""])},
    {"name": "tail-blank-capture", "files": {}, "call": dict(TAIL_CALL, captures=["\n \n\t\n"])},
    {"name": "tail-input-cap", "files": {},
     "call": dict(TAIL_CALL, captures=[{"repeat": "ab" * 30 + "ghp_" + "Z" * 30 + "\n", "count": 2200}],
                  calls=[{"name": "tm-alpha", "n": 12, "now": NOW}])},
    {"name": "tail-wrapped-token-chain", "files": {},
     "call": dict(TAIL_CALL, captures=["key: sk-" + "A" * 30 + "\n" + "B" * 40 + "\n" + "C" * 40 + "\n" + "D" * 5 +
                                       " tail\nAuthorization: Bea\nrer xyz\nlast\n"],
                  calls=[{"name": "tm-alpha", "n": 10, "now": NOW}])},
    {"name": "tail-list-panes-oserror", "files": {}, "call": dict(TAIL_CALL, panes={"raise": "socket gone"})},
    {"name": "tail-capture-oserror", "files": {}, "call": dict(TAIL_CALL, captures=[{"raise": "pipe closed"}])},
    {"name": "tail-pane-not-a-dict", "files": {}, "call": dict(TAIL_CALL, panes=["tm-alpha"])},
]

# ---------------------------------------------------------------- activity cases

AMSG = "INSERT INTO msgs (msg_id, file_id, task_id, col, ts, out_tokens, src) VALUES "
ACT_SQL = SCHEMA + FILES_SQL + "\n".join(AMSG + v + ";" for v in [
    "('a01', 1, '{AR}-Tgk', '{AR}-Tgk', 1764690000.5, 120, 's')",
    "('a02', 2, '{AR}-Tgk', NULL, 1764613600.25, 30, 's')",
    "('a03', 2, 'qa-Tab', '{AR}-Tgk', 1764613600.0, 7, 's')",
    "('a04', 3, 'qa-Tab', 'Ggz:unassigned', 1764500000.75, 40, 's')",
    "('a05', 3, '(no task id)', 'Ggz:unassigned', 1764095200.25, 5, 's')",
    "('a06', 3, '(no task id)', 'Ggz:unassigned', 1764095200.0, 900, 's')",
    "('a07', 4, '{AR}-Tzz', '{AR}-Tzz', 1764000000.5, 11, 's')",
    "('a08', 5, 'T02', 'qa-Tq2', 1764699999.9999996, 0, 's')",
    "('a09', 5, 'qa-Tq2', '{AR}-Tgk', 1764800000.5, 3, 's')",
    "('a10', 6, 'qa-Tab', 'qa-Tab', 1764400000.125, 9223372036854775807, 's')",
])
ACT_ITEMS = {"T01": ["T01", AR + "-Tgk"], "T02": ["T02"], "T03": ["Ggz:unassigned", "qa-Tab"],
             "T04": [AR + "-Tzz"], "T05": [], "T06": ["qa-Tq2", "", "T02"], "Z00": [AR + "-Tgk", "qa-Tab"]}
ACT_CALL = {"items": ACT_ITEMS, "now": NOW, "db": "$ROOT/tasks.db"}
ACTIVITY = [
    {"name": "main", "files": {"tasks.db": {"sql": ACT_SQL}}, "call": ACT_CALL},
    {"name": "no-items", "files": {"tasks.db": {"sql": ACT_SQL}}, "call": dict(ACT_CALL, items={})},
    {"name": "nothing-in-window", "files": {"tasks.db": {"sql": ACT_SQL}}, "call": dict(ACT_CALL, now=1764900000.5)},
    {"name": "no-database", "files": {}, "call": ACT_CALL},
    {"name": "database-is-a-directory", "files": {"tasks.db": {"dir": True}}, "call": ACT_CALL},
    {"name": "empty-database", "files": {"tasks.db": ""}, "call": ACT_CALL},
    {"name": "corrupt-database", "files": {"tasks.db": "garbage " * 64}, "call": ACT_CALL},
    {"name": "no-out-tokens-column", "files": {"tasks.db": {"sql": SCHEMA.replace(
        "out_tokens INTEGER NOT NULL, ", "")}}, "call": ACT_CALL},
]
