"""Records the `ledger_spec_check.py` golden for tests/ledger_spec_parity.rs (#12298).

Run: python3 -I gen.py <Architect checkout> <freeze commit> > golden.json
Exports the Architect's scripts/ at the freeze commit (freeze_source.extract). Per case, writes a
SYNTHETIC spec file and SYNTHETIC unittest modules (`lsc_guards`, `lsc_base`) into a fresh temp dir and
runs, in a child `python3 -I -X utf8`, the frozen `main(args)` with the module-level `run` wrapped: the
wrapper calls the frozen `run(spec, "<case module>")` and saves its return value. The real
`test_ledger_spec.py`, `datg.py` and `il_dashboard_sync.py` are never imported and no ledger is read.
The golden keeps, per case: the inputs (spec text, module sources, args with `{spec}` for the spec
path), stdout, exit code, whether stderr was empty, and `run`'s rows and stale names (null when `run`
was not reached). Stderr text is kept for the `cli-` cases only (argparse's usage and error lines);
elsewhere it would be a traceback, which names temp paths and differs by Python version. No temp
path is written. Every text is made up.
One redaction (#12298): the frozen help text names a private ledger task id. In the `cli-help`
case only, the `(<id>, stdlib only)` parenthetical of stdout has its id replaced by `<task-id>`;
the rule must match exactly once or the recording fails. Nothing else is rewritten.
"""
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1:3]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
VIEW = "docs/specs/SPEC-ARCHITECT-LEDGER.md"   # the spec the real script reads by default

# The child: the frozen main() with run's module argument set to the case module.
CHILD = r'''import json, sys
src, casedir, module, saved = sys.argv[1:5]
args = json.loads(sys.argv[5])
sys.argv = ["ledger_spec_check.py"]
sys.path.insert(0, casedir)
sys.path.insert(0, src)
import ledger_spec_check as m
frozen = m.run
def run(spec=m.SPEC, module_=None, stream=None):
    rows, stale = frozen(spec, module)
    with open(saved, "w", encoding="utf-8") as f:
        json.dump({"rows": rows, "stale": stale}, f)
    return rows, stale
m.run = run
sys.exit(m.main(args))
'''


def spec(*ids, extra=""):
    """A made-up spec: a header, one `- **L-n` line per id, `extra` text after."""
    body = "".join(f"- **L-{n} Made-up rule {n}.** Synthetic text.\n" for n in ids)
    return "# Synthetic ledger spec\n\n## Invariants\n\n" + body + extra


def mod(*tests, head="", classes=None):
    """A made-up unittest module: one class `Guards` with `tests` (name, body) unless `classes` given."""
    src = "import unittest\n" + head + "\n\n"
    for cname, base, members in (classes or [("Guards", "unittest.TestCase", tests)]):
        src += f"class {cname}({base}):\n"
        for name, body in members:
            if name.startswith("@"):
                src += f"    {name}\n"
                continue
            src += f"    def {name}(self):\n        {body}\n\n"
        if not members:
            src += "    pass\n\n"
    return src


PASS = "self.assertTrue(True)"
FAIL = "self.assertEqual(1, 2)"
ERROR = 'raise ValueError("made-up error")'
SKIP = 'self.skipTest("made-up skip")'
TWELVE = [(f"test_L_{n}_made_up_guard", PASS) for n in range(1, 13)]
# A base TestCase in another module, imported by name (the shape of `Base` from test_dashboard_tasks).
BASE = '''import unittest


class Base(unittest.TestCase):
    flag = True

    def test_L_2_inherited_guard(self):
        self.assertTrue(self.flag)

    def test_shared_helper(self):
        self.assertTrue(True)
'''
CHILD_MOD = '''import unittest
from lsc_base import Base


class Child(Base):
    flag = False

    def test_L_1_own_guard(self):
        self.assertTrue(True)


class Grandchild(Base):
    def test_L_3_own_guard(self):
        self.assertTrue(True)
'''
LONG = "self.fail(" + repr("long detail " + "éx" * 120 + " end") + ")"
LINES = 'raise ValueError("first line\\nsecond   \\n\\n")'
SEPS = 'raise ValueError("alpha\\u2028omega \\x1c tail\\t")'
OK = "{spec}"
# The one redaction (see the docstring): the task id in the help text's parenthetical.
HELP_ID = re.compile(r"\(ar-T[0-9A-Za-z]+, stdlib only\)")

# name, spec text, {module file: source}, module name, args
CASES = [
    ("twelve-all-pass", spec(*range(1, 13)), {"lsc_guards.py": mod(*TWELVE)}, "lsc_guards",
     ["--spec", OK]),
    ("twelve-spec-order-shuffled", spec(12, 3, 10, 1, 2, 11, 4, 5, 9, 6, 7, 8),
     {"lsc_guards.py": mod(*reversed(TWELVE))}, "lsc_guards", ["--spec", OK]),
    ("suffix-id-and-duplicate", spec(1, 2, 2, extra="- **L-3x Not an id.** Text.\n- **L-1 Again.**\n"),
     {"lsc_guards.py": mod(("test_L_1_a", PASS), ("test_L_2_a", PASS), ("test_L_3_a", PASS))},
     "lsc_guards", ["--spec", OK]),
    ("no-test", spec(1, 2, 3), {"lsc_guards.py": mod(("test_L_1_a", PASS), ("test_L_3_a", PASS))},
     "lsc_guards", ["--spec", OK]),
    ("stale", spec(1), {"lsc_guards.py": mod(("test_L_1_a", PASS), ("test_L_7_gone", PASS),
                                             ("test_helper", PASS), ("test_L_x_bad", PASS),
                                             ("test_L_1", PASS), ("test_L_01_zero", PASS))},
     "lsc_guards", ["--spec", OK]),
    ("pass-fail-error-skip", spec(1, 2, 3, 4),
     {"lsc_guards.py": mod(("test_L_1_pass", PASS), ("test_L_2_fail", FAIL), ("test_L_3_error", ERROR),
                           ("test_L_4_skip", SKIP))}, "lsc_guards", ["--spec", OK]),
    ("long-detail-cut", spec(1, 2), {"lsc_guards.py": mod(("test_L_1_long", LONG), ("test_L_2_ok", PASS))},
     "lsc_guards", ["--spec", OK]),
    ("detail-last-line", spec(1, 2), {"lsc_guards.py": mod(("test_L_1_lines", LINES),
                                                           ("test_L_2_seps", SEPS))},
     "lsc_guards", ["--spec", OK]),
    ("failures-before-errors", spec(1), {"lsc_guards.py": mod(("test_L_1_a_error", ERROR),
                                                              ("test_L_1_b_fail", FAIL))},
     "lsc_guards", ["--spec", OK]),
    ("expected-failure-and-unexpected-success", spec(1, 2),
     {"lsc_guards.py": mod(("@unittest.expectedFailure", ""), ("test_L_1_expected", FAIL),
                           ("@unittest.expectedFailure", ""), ("test_L_2_unexpected", PASS))},
     "lsc_guards", ["--spec", OK]),
    ("inherited-from-imported-base", spec(1, 2, 3), {"lsc_base.py": BASE, "lsc_guards.py": CHILD_MOD},
     "lsc_guards", ["--spec", OK]),
    ("test-prints-to-stdout", spec(1),
     {"lsc_guards.py": mod(("test_L_1_prints", 'print("made-up test output")'),
                           head='print("made-up import output")')}, "lsc_guards", ["--spec", OK]),
    ("module-missing", spec(1, 2), {}, "lsc_missing", ["--spec", OK]),
    ("empty-spec-no-tests", "# Synthetic spec with no invariants\n", {"lsc_guards.py": mod()},
     "lsc_guards", ["--spec", OK]),
    ("empty-spec-with-tests", "# Synthetic spec with no invariants\n",
     {"lsc_guards.py": mod(("test_L_1_a", PASS))}, "lsc_guards", ["--spec", OK]),
    ("spec-line-shapes", "- **L-01 Leading zero.**\r\n- **L-1 Same id.**\r\n  - **L-2 Indented.**\r\n"
     "-  **L-3 Two spaces.**\r- **L-4. Dot after.**\n- **L-5_ Underscore after.**\n- **L-6é Letter.**\n"
     "- **L-7́ Mark.**\n- **L-٨ Arabic-Indic eight.**\n- **L-9\n- *L-10 One star.**\n"
     "﻿- **L-11 After a BOM.**\n- **L-12**\n",
     {"lsc_guards.py": mod(("test_L_1_a", PASS), ("test_L_7_a", PASS), ("test_L_8_a", PASS),
                           ("test_L_9_a", PASS), ("test_L_12_a", PASS), ("test_L_٤_a", PASS))},
     "lsc_guards", ["--spec", OK]),
    ("spec-missing", None, {"lsc_guards.py": mod(("test_L_1_a", PASS))}, "lsc_guards", ["--spec", OK]),
    ("import-crash", spec(1), {"lsc_guards.py": mod(("test_L_1_a", PASS),
                                                    head='print("before the crash")\nraise RuntimeError("x")')},
     "lsc_guards", ["--spec", OK]),
    ("cli-help", spec(1), {}, "lsc_guards", ["--help"]),
    ("cli-unknown-option", spec(1), {}, "lsc_guards", ["--spec", OK, "--bogus"]),
    ("cli-spec-without-value", spec(1), {}, "lsc_guards", ["--spec"]),
]


def run_case(name, spec_text, modules, module, args):
    tmp = tempfile.mkdtemp()
    case, scratch = os.path.join(tmp, "case"), os.path.join(tmp, "scratch")
    os.makedirs(case)
    os.makedirs(scratch)
    spec_path = os.path.join(case, "spec.md")
    if spec_text is not None:
        with open(spec_path, "w", encoding="utf-8", newline="") as f:
            f.write(spec_text)
    for fname, src in modules.items():
        with open(os.path.join(case, fname), "w", encoding="utf-8") as f:
            f.write(src)
    saved = os.path.join(scratch, "run.json")
    argv = [a.replace("{spec}", spec_path) for a in args]
    env = {"PATH": "/usr/bin:/bin", "LC_ALL": "en_US.UTF-8", "LANG": "en_US.UTF-8"}
    p = subprocess.run([sys.executable, "-I", "-X", "utf8", "-B", "-c", CHILD, SRC, case, module, saved,
                        json.dumps(argv)], env=env, cwd=scratch, capture_output=True, timeout=60)
    got = json.load(open(saved, encoding="utf-8")) if os.path.isfile(saved) else None
    stdout = p.stdout.decode("utf-8")
    if name == "cli-help":
        stdout, n = HELP_ID.subn("(<task-id>, stdlib only)", stdout)
        assert n == 1, (name, n)
    out = {"name": name, "spec": spec_text, "modules": modules, "module": module, "args": args,
           "stdout": stdout, "exit": p.returncode, "stderr_empty": p.stderr == b"",
           "stderr": p.stderr.decode("utf-8") if name.startswith("cli-") else None,
           "rows": got and got["rows"], "stale": got and got["stale"]}
    shutil.rmtree(tmp)
    assert tmp not in json.dumps(out), name
    return out


def blob(path):
    return subprocess.run(["git", "-C", CHECKOUT, "rev-parse", f"{FREEZE}:{path}"], check=True,
                          capture_output=True).stdout.decode().strip()


def main():
    cases = [run_case(*c) for c in CASES]
    # test_ledger_spec.py is the module the real script loads by default; recorded, never run here.
    source = freeze_source.source(CHECKOUT, FREEZE, ["ledger_spec_check.py", "test_ledger_spec.py"], SRC)
    json.dump({"source": source, "frozen_view": {VIEW: blob(VIEW)},
               "recorded_with": {"python": sys.version.split()[0]}, "child": CHILD, "cases": cases},
              sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")
    shutil.rmtree(os.path.dirname(SRC))


main()
