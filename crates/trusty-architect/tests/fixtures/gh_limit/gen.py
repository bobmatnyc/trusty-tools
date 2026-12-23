"""Records the gh_limit cooldown-stamp goldens for tests/gh_limit_parity.rs (#12294 C3).

Usage: python3 -I gen.py <architect checkout> <freeze sha> <out.json>
Exports `scripts/` at the freeze commit (git archive, read-only; freeze_source.extract), imports the frozen
gh_limit.py and records:
- `stamp`: skip_line("gh-session-track", NOW, path) for one stamp file per case (`text` is the file's exact
  content; `missing` names no file). `expect` is [line or null, raised "Class: message" or null].
- `paths`: stamp_path() under an environment (`$ROOT` is the scripts' parent, `$TMP` a temp dir).
- `cli`: gh-session-track.py main(["--dry-run"]) with GH_COOLDOWN_FILE on a stamp held until 2100-01-01T01:02:03Z:
  the stderr line and the return code (no gh call, no store read).
Every value is synthetic; no real stamp, log or store is read.
"""
import contextlib
import importlib.util
import io
import json
import os
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE, OUT = sys.argv[1], sys.argv[2], sys.argv[3]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
for k in ("GH_COOLDOWN_FILE", "SUPERVISOR_INBOX_DIR"):
    os.environ.pop(k, None)
import gh_limit  # noqa: E402

NOW = 1_791_600_000.0   # 2026-10-10T02:40:00Z
HELD = 4_102_448_523.0  # 2100-01-01T01:02:03Z

STAMP = [
    {"name": "missing", "missing": True},
    {"name": "held-float", "text": '{"until": 1791600600.9}'},
    {"name": "held-int", "text": '{"until": 1791603723}'},
    {"name": "equal-now", "text": '{"until": 1791600000}'},
    {"name": "past", "text": '{"until": 1791599999.5}'},
    {"name": "string-number", "text": '{"until": " 1791600600 "}'},
    {"name": "string-underscore", "text": '{"until": "1_791_600_600"}'},
    {"name": "string-junk", "text": '{"until": "soon"}'},
    {"name": "empty-string", "text": '{"until": ""}'},
    {"name": "null", "text": '{"until": null}'},
    {"name": "true", "text": '{"until": true}'},
    {"name": "list", "text": '{"until": [1791600600]}'},
    {"name": "object", "text": '{"until": {"t": 1}}'},
    {"name": "repeated-key-last-wins", "text": '{"until": 1, "until": 1791600060}'},
    {"name": "top-list", "text": "[1791600600]"},
    {"name": "not-json", "text": "{until"},
    {"name": "bom", "text": '﻿{"until": 1791600600}'},
    {"name": "not-utf8", "bytes": [123, 34, 117, 34, 58, 255, 125]},
    {"name": "blank", "text": ""},
    {"name": "nan", "text": '{"until": NaN}'},
    {"name": "string-nan", "text": '{"until": "nan"}'},
    {"name": "infinity", "text": '{"until": Infinity}'},
    {"name": "string-inf", "text": '{"until": "inf"}'},
    {"name": "huge-float", "text": '{"until": 1e20}'},
    {"name": "year-past-int", "text": '{"until": 1e17}'},
    {"name": "far-year-ok", "text": '{"until": 1e16}'},
    {"name": "big-int", "text": '{"until": ' + "9" * 400 + "}"},
]

PATHS = [
    {"name": "default", "env": {}},
    {"name": "file-override", "env": {"GH_COOLDOWN_FILE": "$TMP/x.json"}},
    {"name": "file-empty-is-unset", "env": {"GH_COOLDOWN_FILE": "", "SUPERVISOR_INBOX_DIR": "$TMP/inbox"}},
    {"name": "inbox-override", "env": {"SUPERVISOR_INBOX_DIR": "$TMP/inbox"}},
    {"name": "file-beats-inbox", "env": {"GH_COOLDOWN_FILE": "$TMP/y.json", "SUPERVISOR_INBOX_DIR": "$TMP/inbox"}},
]


def stamp_case(tmp, case):
    path = os.path.join(tmp, case["name"] + ".json")
    if "bytes" in case:
        with open(path, "wb") as f:
            f.write(bytes(case["bytes"]))
    elif not case.get("missing"):
        with open(path, "w", encoding="utf-8") as f:
            f.write(case["text"])
    try:
        return [gh_limit.skip_line("gh-session-track", NOW, path), None]
    except Exception as e:  # the script lets it propagate: a traceback, exit 1
        return [None, f"{type(e).__name__}: {e}"]


def path_case(tmp, case):
    root = os.path.dirname(SRC)
    saved = {k: os.environ.pop(k, None) for k in ("GH_COOLDOWN_FILE", "SUPERVISOR_INBOX_DIR")}
    try:
        for k, v in case["env"].items():
            os.environ[k] = v.replace("$TMP", tmp)
        got = gh_limit.stamp_path()
    finally:
        for k, v in saved.items():
            os.environ.pop(k, None)
            if v is not None:
                os.environ[k] = v
    return got.replace(tmp, "$TMP").replace(root, "$ROOT")


def cli_case(tmp):
    stamp = os.path.join(tmp, "held.json")
    with open(stamp, "w", encoding="utf-8") as f:
        json.dump({"until": HELD}, f)
    os.environ["GH_COOLDOWN_FILE"] = stamp
    spec = importlib.util.spec_from_file_location("gh_session_track", os.path.join(SRC, "gh-session-track.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    err, out = io.StringIO(), io.StringIO()
    with contextlib.redirect_stderr(err), contextlib.redirect_stdout(out):
        rc = mod.main(["--dry-run"])
    os.environ.pop("GH_COOLDOWN_FILE")
    return {"argv": ["--dry-run"], "until": HELD, "stdout": out.getvalue(), "stderr": err.getvalue(), "rc": rc}


with tempfile.TemporaryDirectory() as tmp:
    tmp = os.path.realpath(tmp)
    stamp = [dict(c, expect=stamp_case(tmp, c)) for c in STAMP]
    paths = [dict(c, expect=path_case(tmp, c)) for c in PATHS]
    cli = cli_case(tmp)

golden = {"source": freeze_source.source(CHECKOUT, FREEZE, ["gh_limit.py", "gh-session-track.py"], SRC),
          "now": NOW, "stamp": stamp, "paths": paths, "cli": cli}
with open(OUT, "w", encoding="utf-8") as f:
    json.dump(golden, f, indent=1, ensure_ascii=False)
    f.write("\n")
