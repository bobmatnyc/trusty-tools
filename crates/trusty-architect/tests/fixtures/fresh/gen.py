"""Records the `datg fresh` golden for tests/fresh_parity.rs (#12298 W4a Option A).

Run: python3 -I gen.py <Architect checkout> <freeze commit> > golden.json
Exports the Architect's scripts/ at the freeze commit once (freeze_source.extract) and imports datg from it.
Per case it writes the SYNTHETIC ledger files under a fresh temp dir (a project at `{tmp}/proj`; a file is
text or `{"dir": true}`) and records `datg.op_fresh(project, since, max_age, now, err)`: the exit code, the
stdout message and the `err` lines the CLI prints on stderr, or {error: the exception's last traceback line}.
The temp dir is written as `{tmp}`. Every id, title and time is made up.
"""
import json
import os
import shutil
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1:3]
for k in ("DATG_STATE_DIR", "DATG_SESSION", "TMUX_PANE"):
    os.environ.pop(k, None)
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
import datg  # noqa: E402

NOW = 1_796_256_000   # 2026-12-03T00:00Z
DATG = "proj/.trusty-mpm/datg"
STATE = DATG + "/state.json"
STAMP = DATG + "/stamp.json"
LOG = DATG + "/log.jsonl"


def state(session=None, config=None, v=3):
    st = {"code": "zq", "v": v, "next": {}, "goals": [], "items": [], "tasks": []}
    if session is not None:
        st["session"] = session
    if config is not None:
        st["config"] = config
    return json.dumps(st)


def ses(at="2026-12-02T22:00Z", epoch=None):
    s = {"task": "zq-T01"}
    if at is not None:
        s["written_at"] = at
    if epoch is not None:
        s["written_epoch"] = epoch
    return s


def act(ts, what="did a thing"):
    r = {"kind": "act", "who": "pm", "what": what}
    if ts is not ...:
        r = {"ts": ts, **r}
    return json.dumps(r) + "\n"


def other(ts):
    return json.dumps({"t": ts, "id": "zq-T01", "ev": "update", "note": "act"}) + "\n"


W = ses()                       # written 2026-12-02T22:00Z (epoch 1796248800)
E = ses(epoch=1_796_248_830)    # exact, 30 s past that minute

CASES = [
    ("no-acts", {STATE: state(W)}, None, None),
    ("act-before-write", {STATE: state(W), LOG: act("2026-12-02T21:00Z")}, None, None),
    ("act-within-gap", {STATE: state(W), LOG: act("2026-12-02T22:59Z")}, None, None),
    ("act-exactly-gap", {STATE: state(W), LOG: act("2026-12-02T23:00Z")}, None, None),
    ("act-past-gap", {STATE: state(W), LOG: act("2026-12-02T23:01Z")}, None, None),
    ("act-past-gap-seconds", {STATE: state(W), LOG: act("2026-12-02T23:00:01Z")}, None, None),
    ("act-far-past-gap", {STATE: state(W), LOG: act("2026-12-02T20:00Z") + act("2026-12-03T00:00Z")},
     None, None),
    ("exact-epoch-gap", {STATE: state(E), LOG: act("2026-12-02T23:00:31Z")}, None, None),
    ("exact-epoch-within", {STATE: state(E), LOG: act("2026-12-02T23:00:30Z")}, None, None),
    ("newest-by-ts-text", {STATE: state(W), LOG: act("2026-12-02T23:30Z") + act("2026-12-02T22:10Z")},
     None, None),
    ("non-act-lines-ignored", {STATE: state(W), LOG: other("2026-12-03T00:00Z")}, None, None),
    ("act-ts-unreadable", {STATE: state(W), LOG: act("later")}, None, None),
    ("act-ts-missing", {STATE: state(W), LOG: act(...)}, None, None),
    ("act-ts-number", {STATE: state(W), LOG: act(5)}, None, None),
    ("act-ts-lowercase", {STATE: state(W), LOG: act("2026-12-03t00:00z")}, None, None),
    ("no-written-at-with-acts", {STATE: state(ses(at=None)), LOG: act("2026-12-02T23:30Z")}, None, None),
    ("no-written-at-no-acts", {STATE: state(ses(at=None))}, None, None),
    ("no-session-with-acts", {STATE: state(), LOG: act("2026-12-02T23:30Z")}, None, None),
    ("rotated-act-only", {STATE: state(W), LOG: other("2026-12-03T00:00Z"),
                          DATG + "/log-20261202.jsonl": act("2026-12-02T23:30Z")}, None, None),
    ("rotated-ignored-once-log-has-one", {STATE: state(W), LOG: act("2026-12-02T22:30Z"),
                                          DATG + "/log-20261203.jsonl": {"dir": True}}, None, None),
    ("log-is-directory", {STATE: state(W), LOG: {"dir": True}}, None, None),
    ("rotated-is-directory", {STATE: state(W), LOG: other("2026-12-03T00:00Z"),
                              DATG + "/log-20261202.jsonl": {"dir": True}}, None, None),
    ("log-directory-before-written-at", {STATE: state(ses(at=None)), LOG: {"dir": True}}, None, None),
    # The state is read first: an unreadable state is exit 2 whatever the act log holds (a missing
    # state.json, since the port words a JSON syntax error differently from Python's json module).
    ("log-directory-state-missing", {DATG + "/keep": "", LOG: {"dir": True}}, None, None),
    ("gap-config-smaller", {STATE: state(W, {"fresh_gap_s": 600}), LOG: act("2026-12-02T22:11Z")}, None, None),
    ("gap-config-larger", {STATE: state(W, {"fresh_gap_s": 7200}), LOG: act("2026-12-02T23:30Z")}, None, None),
    ("gap-config-string", {STATE: state(W, {"fresh_gap_s": "600"}), LOG: act("2026-12-02T22:30Z")}, None, None),
    ("gap-config-zero", {STATE: state(W, {"fresh_gap_s": 0}), LOG: act("2026-12-02T23:30Z")}, None, None),
    ("gap-config-negative", {STATE: state(W, {"fresh_gap_s": -5}), LOG: act("2026-12-02T22:30Z")}, None, None),
    ("gap-config-bool", {STATE: state(W, {"fresh_gap_s": True}), LOG: act("2026-12-02T22:30Z")}, None, None),
    ("gap-config-float-equal", {STATE: state(W, {"fresh_gap_s": 3600.0}), LOG: act("2026-12-02T22:30Z")},
     None, None),
    ("gap-config-float-other", {STATE: state(W, {"fresh_gap_s": 60.5}), LOG: act("2026-12-02T22:30Z")},
     None, None),
    ("gap-config-null", {STATE: state(W, {"fresh_gap_s": None}), LOG: act("2026-12-02T22:30Z")}, None, None),
    ("gap-config-list", {STATE: state(W, {"fresh_gap_s": [1]}), LOG: act("2026-12-02T22:30Z")}, None, None),
    ("gap-config-absent", {STATE: state(W, {"other": 1}), LOG: act("2026-12-02T22:30Z")}, None, None),
    ("gap-config-empty-config", {STATE: state(W, {}), LOG: act("2026-12-02T22:30Z")}, None, None),
    ("gap-warn-no-act", {STATE: state(W, {"fresh_gap_s": "x"})}, None, None),
    ("since-floor-before-gap", {STATE: state(W), LOG: act("2026-12-03T00:00Z")}, "2026-12-02T22:30Z", None),
    ("max-age-before-gap", {STATE: state(W), LOG: act("2026-12-03T00:00Z")}, None, 30.0),
    ("stamp-floor-before-gap", {STATE: state(W), STAMP: '{"v": 3, "changed_epoch": 1796250000}',
                                LOG: act("2026-12-03T00:00Z")}, None, None),
    ("stamp-floor-dropped-gap-applies", {STATE: state(W, v=4), STAMP: '{"v": 3, "changed_epoch": 1796250000}',
                                         LOG: act("2026-12-03T00:00Z")}, None, None),
    ("ts-unreadable-after-floor", {STATE: state(W), LOG: act("later")}, "2026-12-02T22:30Z", None),
    ("since-unreadable", {STATE: state(W), LOG: act("2026-12-03T00:00Z")}, "later", None),
]


def write_files(tmp, files):
    for rel, body in files.items():
        path = os.path.join(tmp, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        if isinstance(body, dict) and body.get("dir"):
            os.makedirs(path, exist_ok=True)
            continue
        with open(path, "w", encoding="utf-8") as f:
            f.write(body)


def err(e):
    mod, name = type(e).__module__, type(e).__qualname__
    return (name if mod in ("builtins", "__main__") else f"{mod}.{name}") + f": {e}"


def untmp(value, tmp):
    text = json.dumps(value, ensure_ascii=False)
    for t in (os.path.realpath(tmp), tmp):
        text = text.replace(t, "{tmp}")
    assert tmp not in text and os.path.realpath(tmp) not in text
    return json.loads(text)


def main():
    root = tempfile.mkdtemp()
    cases = []
    for n, (name, files, since, max_age) in enumerate(CASES):
        tmp = os.path.join(root, f"c{n:03d}")
        os.makedirs(tmp)
        write_files(tmp, files)
        lines = []
        try:
            code, msg = datg.op_fresh(os.path.join(tmp, "proj"), since, max_age, NOW, err=lines)
            result = {"ok": [code, msg, lines]}
        except Exception as e:  # noqa: BLE001 - recorded, not hidden
            result = {"error": err(e)}
        cases.append({"name": name, "files": files, "since": since, "max_age": max_age,
                      **untmp({"result": result}, tmp)})
    src = freeze_source.source(CHECKOUT, FREEZE, ["datg.py"], SRC)
    out = {"source": src, "recorded_with": {"python": sys.version.split()[0]}, "now": NOW, "cases": cases}
    assert root not in json.dumps(out, ensure_ascii=False)
    json.dump(out, sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")
    shutil.rmtree(root)
    shutil.rmtree(os.path.dirname(SRC))


main()
