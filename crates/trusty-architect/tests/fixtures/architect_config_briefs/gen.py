"""Records the architect_config briefs_archive_root goldens for tests/architect_config_briefs.rs (#12294 C3).

Usage: python3 -I gen.py <architect checkout> <freeze sha> <out.json>
Exports `scripts/` at the freeze commit (git archive, read-only; freeze_source.extract), imports the frozen
architect_config.py and runs load(root, environ) on one temp root per case. `file` is the exact text of
<root>/local/architect.json (absent: no file); `env` is the environ mapping, always with HOME=/home/user,
ARCHITECT_PROJECTS_ROOT and CLAUDE_CONFIG_DIR set (os.environ HOME too: _abs expands with it).
`expect` is {"briefs_archive_root", "unknown"} or {"error"} with the temp root written `$ROOT`.
Every value is synthetic.
"""
import json
import os
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE, OUT = sys.argv[1], sys.argv[2], sys.argv[3]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
os.environ["HOME"] = "/home/user"
import architect_config as ac  # noqa: E402

BASE_ENV = {"HOME": "/home/user", "ARCHITECT_PROJECTS_ROOT": "/p", "CLAUDE_CONFIG_DIR": "/c"}

CASES = [
    {"name": "no-file"},
    {"name": "absent-key", "file": '{"owner_name": "o"}'},
    {"name": "file-absolute", "file": '{"briefs_archive_root": "/data/briefs"}'},
    {"name": "file-tilde", "file": '{"briefs_archive_root": "~/arch"}'},
    {"name": "file-normalised", "file": '{"briefs_archive_root": "/a/b/../c/"}'},
    {"name": "file-empty", "file": '{"briefs_archive_root": ""}'},
    {"name": "env-wins", "file": '{"briefs_archive_root": "/data/briefs"}', "env": {"ARCHITECT_BRIEFS_ARCHIVE": "/env/b"}},
    {"name": "env-empty-is-unset", "file": '{"briefs_archive_root": "/data/briefs"}', "env": {"ARCHITECT_BRIEFS_ARCHIVE": ""}},
    {"name": "env-hides-a-bad-file-value", "file": '{"briefs_archive_root": 5}', "env": {"ARCHITECT_BRIEFS_ARCHIVE": "~/e"}},
    {"name": "file-not-string", "file": '{"briefs_archive_root": 5}'},
    {"name": "file-null", "file": '{"briefs_archive_root": null}'},
    {"name": "not-string-before-load-factor", "file": '{"briefs_archive_root": []}', "env": {"LOAD_FACTOR": "x"}},
    {"name": "port-before-not-string", "file": '{"briefs_archive_root": [], "dashboard_port": 0}'},
    {"name": "known-not-unknown", "file": '{"briefs_archive_root": "/x", "zeta": 1, "alpha": 2}'},
]


def run(case):
    with tempfile.TemporaryDirectory() as tmp:
        root = os.path.realpath(tmp)
        if "file" in case:
            os.makedirs(os.path.join(root, "local"))
            with open(os.path.join(root, "local", "architect.json"), "w", encoding="utf-8") as f:
                f.write(case["file"])
        env = dict(BASE_ENV, **case.get("env", {}))
        try:
            c = ac.load(root, env)
        except ac.ConfigError as e:
            return {"error": str(e).replace(root, "$ROOT")}
        return {"briefs_archive_root": c.briefs_archive_root, "unknown": list(c.unknown)}


out = [dict(c, expect=run(c)) for c in CASES]
golden = {"source": freeze_source.source(CHECKOUT, FREEZE, ["architect_config.py"], SRC),
          "base_env": BASE_ENV, "cases": out}
with open(OUT, "w", encoding="utf-8") as f:
    json.dump(golden, f, indent=1, ensure_ascii=False)
    f.write("\n")
