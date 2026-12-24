"""Record what awaiting.json lists, by running the live Python through trusty-architect-replay (#14221).

Why: the stored outputs that predate the interactive and brief_pending rules can only come from a run of the Python.
What: for each `stale` recording, re-records its own argv, stdin, env, files and fakes; for each `new` case, records its argv on the files
of its `base` recording plus its own. Every run has the frozen clock. A recorded name leaves awaiting.json. The first failure stops the run.
Usage: python3 -I record.py REPLAY_BIN SCRIPTS_DIR
  REPLAY_BIN   the built trusty-architect-replay
  SCRIPTS_DIR  `scripts` in an EXPORTED copy of the Architect checkout (never the live one: the drivers are copied into it), no symlink in its path
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
REPLAY = os.path.join(os.path.dirname(HERE), "replay")
AWAITING = os.path.join(HERE, "awaiting.json")
SCHEMAS = os.path.join(HERE, "frozen-schemas.json")
DRIVERS = {"dashboard-db": "ddb_driver.py", "dashboard_derive": "dd_driver.py"}
CLOCK = "1795784400"


def load(path):
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def save(path, value, indent):
    with open(path, "w", encoding="utf-8") as f:
        json.dump(value, f, indent=indent, ensure_ascii=False)
        f.write("\n")


def put(root, files):
    for rel, text in files.items():
        path = os.path.join(root, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8", newline="") as f:
            f.write(text)


def record(replay_bin, scripts, port, name, case, with_schemas):
    """Run one case; the schema copy seeded for the run is taken out of the stored file again."""
    out = os.path.join(REPLAY, port, name)
    files = dict(case["files"], **(load(SCHEMAS)["files"] if with_schemas else {}))
    with tempfile.TemporaryDirectory() as tmp:
        seed = os.path.join(tmp, "seed")
        os.makedirs(seed)
        put(seed, files)
        new = os.path.join(tmp, "out.json")
        cmd = [replay_bin, "record", "--clock", CLOCK, "--out", new]
        for rel in sorted(files):
            cmd += ["--seed", f"{os.path.join(seed, rel)}={rel}"]
        for key, value in sorted(case["env"].items()):
            cmd += ["--env", f"{key}={value}"]
        if case["stdin"]:
            put(tmp, {"stdin": case["stdin"]})
            cmd += ["--stdin-file", os.path.join(tmp, "stdin")]
        if case.get("fakes"):
            save(os.path.join(tmp, "fakes.json"), case["fakes"]["stubs"], 1)
            cmd += ["--fakes", os.path.join(tmp, "fakes.json")]
        cmd += ["--", os.path.join(scripts, DRIVERS[port])] + case["argv"]
        subprocess.run(cmd, check=True)
        rec = load(new)
    if with_schemas:
        rec["files"] = {k: v for k, v in rec["files"].items() if not k.startswith("schemas/")}
    save(out, rec, 2)


def main(replay_bin, scripts):
    replay_bin, scripts = os.path.abspath(replay_bin), os.path.realpath(scripts)
    for port, driver in DRIVERS.items():
        shutil.copyfile(os.path.join(REPLAY, port, "driver.py"), os.path.join(scripts, driver))
    users = set(load(SCHEMAS)["recordings"])
    awaiting = load(AWAITING)
    for port, names in awaiting["stale"].items():
        for name in list(names):
            record(replay_bin, scripts, port, name, load(os.path.join(REPLAY, port, name)), port == "dashboard-db" and name in users)
            names.remove(name)
            save(AWAITING, awaiting, 1)
            print("recorded", port, name)
    for case in list(awaiting["new"]):
        base = load(os.path.join(REPLAY, "dashboard-db", case["base"]))
        merged = dict(base, argv=case["argv"], files=dict(base["files"], **case["files"]))
        record(replay_bin, scripts, "dashboard-db", case["name"], merged, False)
        awaiting["new"].remove(case)
        save(AWAITING, awaiting, 1)
        print("recorded dashboard-db", case["name"])


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(sys.argv[1], sys.argv[2])
