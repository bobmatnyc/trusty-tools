"""Records the morning_brief.py / dream_catchup.py goldens for tests/briefs_parity.rs (#12285).

Usage: OWNER_NAME=<name the script prints> python3 gen.py <architect checkout> <freeze sha> > golden.json
Runs the scripts at the phase freeze commit (#12285: never the in-repo
python/ copy) and records them in the golden's `source` (freeze_source.py).
The owner's name the script prints is replaced by `Owner`; temp paths by ROOT.
"""
import contextlib, datetime as dt, io, json, os, re, shutil, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402
CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
os.environ["TZ"] = "America/Chicago"
time.tzset()
import morning_brief as mb  # noqa: E402
import dream_catchup as dc  # noqa: E402

TMP = os.path.realpath(tempfile.mkdtemp())
OWNER = os.environ.get("OWNER_NAME", "")   # the name the script prints; set it when recording


def sub(s):
    return s.replace(TMP, "ROOT").replace(OWNER, "Owner") if OWNER else s.replace(TMP, "ROOT")


def expand(t):
    return re.sub(r"<(.+?)\*(\d+)>", lambda m: m.group(1) * int(m.group(2)), t)


def cfg_out(c):
    return {"enabled": c["enabled"], "time": c["time"], "days": sorted(c["days"]), "tz": c["tz"].key, "warnings": c["warnings"]}


RESOLVE = [None, {}, {"morning_brief": "x"}, {"morning_brief": {"enabled": "yes"}}, {"morning_brief": {"enabled": False}},
           {"morning_brief": {"time": "7:30"}}, {"morning_brief": {"time": "24:00"}}, {"morning_brief": {"time": "٠٧:٣٠"}},
           {"morning_brief": {"time": 730}}, {"morning_brief": {"time": "06:05", "days": "daily"}},
           {"morning_brief": {"days": ["Mon", " tuesday ", "SAT"]}}, {"morning_brief": {"days": ["xyz"]}}, {"morning_brief": {"days": []}},
           {"morning_brief": {"days": "weekend"}}, {"morning_brief": {"days": [1]}}, {"morning_brief": {"tz": "Europe/Paris"}},
           {"morning_brief": {"tz": "Bad/Zone"}, "tz": "Asia/Tokyo"}, {"morning_brief": {"tz": 5}, "tz": "nope"}, {"tz": ""},
           {"morning_brief": {"tz": "/etc/x", "enabled": None}}, {"morning_brief": {"enabled": [1, "a"], "time": None, "days": {"k": 1}}},
           {"morning_brief": None}]   # #12285: a null morning_brief warns nothing

ET = {"tz": "America/New_York"}
STEP = [
    ("mon-at", ET, {}, "2026-11-30T12:30:00Z"), ("mon-early", ET, {}, "2026-11-30T12:29:59Z"),
    ("mon-4h", ET, {}, "2026-11-30T16:30:00Z"), ("mon-late", ET, {}, "2026-11-30T16:30:01Z"),
    ("fired", ET, {"morning_brief": {"last": "2026-11-30"}}, "2026-11-30T13:00:00Z"),
    ("fired-yesterday", ET, {"morning_brief": {"last": "2026-11-27"}, "other": 1}, "2026-11-30T13:00:00.75Z"),
    ("saturday", ET, {}, "2026-11-28T13:00:00Z"), ("tuesday", ET, {}, "2026-12-01T12:45:00Z"),
    ("dst-monday", ET, {}, "2026-03-09T11:31:00Z"), ("dst-before", ET, {}, "2026-03-09T11:29:00Z"),
    ("daily-sunday", {"tz": "America/New_York", "morning_brief": {"days": "daily"}}, {}, "2026-11-29T12:31:00Z"),
    ("list-days", {"tz": "America/New_York", "morning_brief": {"days": ["wed", "sat"]}}, {}, "2026-11-28T12:31:00Z"),
    ("disabled", {"morning_brief": {"enabled": False}}, {}, "2026-11-30T12:31:00Z"),
    ("tokyo-midnight", {"morning_brief": {"tz": "Asia/Tokyo", "time": "00:15", "days": "daily"}}, {}, "2026-11-29T15:20:00Z"),
    ("empty-days", {"morning_brief": {"days": []}}, {}, "2026-11-30T13:31:00Z"),
    ("host-zone", {}, {}, "2026-11-30T13:31:00Z"), ("warned", {"tz": "Nope/Zone", "morning_brief": {"time": "x"}}, {}, "2026-11-30T13:40:00Z"),
]


def epoch(s):
    return dt.datetime.fromisoformat(s.replace("Z", "+00:00")).timestamp()


def main():
    out = {"source": None, "resolve": [], "host": [], "step": [], "due": [], "cred": []}
    for s in RESOLVE:
        out["resolve"].append({"settings": s, "got": cfg_out(mb.resolve(s))})
    real = mb._localtime_name
    for tz, link in [("America/Chicago", ""), ("Bad/Zone", "Europe/Paris"), ("", ""), ("", "Asia/Tokyo"), ("/abs", "")]:
        os.environ["TZ"] = tz
        mb._localtime_name = lambda link=link: link
        out["host"].append({"tz": tz, "link": link, "got": mb.host_zone().key})
    mb._localtime_name = real
    os.environ["TZ"] = "America/Chicago"
    for name, settings, state, now in STEP:
        mb.read_settings = lambda root=None, s=settings: s
        st = json.loads(json.dumps(state))
        got = mb.step(st, epoch(now), None)
        out["step"].append({"name": name, "settings": settings, "state": state, "now": epoch(now), "got": got, "state_after": st})
    for name, settings, state, now in [("before", ET, {}, "2026-11-30T11:29:00Z"), ("at", ET, {}, "2026-11-30T11:30:00Z"),
                                       ("fired", ET, {"dream": {"last": "2026-11-30"}}, "2026-11-30T20:00:00Z"),
                                       ("late-night", ET, {"dream": {"last": "2026-11-29"}}, "2026-12-01T04:59:00Z"),
                                       ("host", {}, {}, "2026-11-30T12:31:00Z")]:
        mb.read_settings = lambda root=None, s=settings: s
        st = json.loads(json.dumps(state))
        got = dc.due(st, epoch(now), None)
        out["due"].append({"name": name, "settings": settings, "state": state, "now": epoch(now), "got": got, "state_after": st})
    for t in json.load(open(os.path.join(HERE, "cred-corpus.json"))):
        out["cred"].append({"template": t, "got": dc.CRED.search(expand(t)) is not None})
    # dream: library pieces on the fixture tree
    root = os.path.join(TMP, "w")
    shutil.copytree(HERE, root, ignore=shutil.ignore_patterns("golden.json", "gen.py"))
    tr, store, log = os.path.join(root, "transcripts"), os.path.join(root, "store", "owner-queue"), os.path.join(root, "dream-log.md")
    since = dc.last_logged(log)
    out["last_logged"] = since.timestamp() if since else None
    out["prompts"] = {}
    for label, s in [("none", None), ("logged", since), ("late", dc.parse_ts("2026-11-22T07:00:00Z"))]:
        p, d = dc.bob_prompts(tr, s)
        out["prompts"][label] = {"since": s.timestamp() if s else None, "prompts": [[t.timestamp(), sub(x)] for t, x in p], "dropped": d}
    out["answers"] = {}
    for label, s in [("none", None), ("logged", since)]:
        rows = dc.answered_items(store, s)
        out["answers"][label] = [dict(r, at=r["at"].timestamp()) for r in rows]
    p, d = dc.bob_prompts(tr, since)
    out["render"] = {"logged": sub(dc.render("2026-11-30", since, p, d, dc.answered_items(store, since))),
                     "empty": sub(dc.render("2026-11-30", None, [], 0, []))}
    kinds = ["rec"] * 5 + ["other"] + ["free"] * 2
    synth = [{"id": f"S{i}", "at": dt.datetime(2026, 11, 1, tzinfo=dt.timezone.utc), "kind": k, "answer": "a", "title": "t", "rec": None} for i, k in enumerate(kinds)]
    out["render"]["pct"] = sub(dc.render("2026-11-30", None, [], 0, synth))
    # dream: the command line end to end (the real dashboard-db.py reads the fixture store)
    class Now(dt.datetime):
        @classmethod
        def now(cls, tz=None):
            return dt.datetime(2026, 11, 30, 3, 0, 0, tzinfo=dt.timezone.utc).astimezone(tz) if tz else dt.datetime(2026, 11, 29, 21, 0, 0)
    dc.datetime = Now
    out["cli"] = []
    for argv in (["--since", "2026-11-22T00:00:00Z"], [], ["--since", "garbage"]):
        od = os.path.join(TMP, "out")
        shutil.rmtree(od, ignore_errors=True)
        full = argv + ["--out", od, "--root", store, "--transcripts", tr, "--log", log]
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = dc.main(full)
        files = {f: sub(open(os.path.join(od, f)).read()) for f in sorted(os.listdir(od))}
        out["cli"].append({"argv": argv, "code": rc, "stdout": sub(buf.getvalue()), "files": files})
    buf, err = io.StringIO(), io.StringIO()
    sys.argv[0] = "dream_catchup.py"
    with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(err):
        for argv in (["-h"], ["--bogus"]):
            try:
                dc.main(argv)
            except SystemExit as e:
                out["cli"].append({"argv": argv, "code": e.code, "stdout": sub(buf.getvalue()), "stderr": sub(err.getvalue())})
                buf.seek(0); buf.truncate(); err.seek(0); err.truncate()
    # dashboard-db.py runs as a child process; the scripts tree id pins its imports.
    out["source"] = freeze_source.source(CHECKOUT, FREEZE, ["dashboard-db.py"], SRC)
    print(json.dumps(out, indent=1, ensure_ascii=False))
    shutil.rmtree(TMP)
    shutil.rmtree(os.path.dirname(SRC))


main()
