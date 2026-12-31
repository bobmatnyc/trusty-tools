#!/usr/bin/env python3
"""Cases and disabled-arm proofs for scripts/test_gate.py (#14204).

Why: see scripts/test_gate_selftest.sh, the entry point.
What: `case_*` functions each check one behavior of the gate found in `env.gate`.
  MUTANTS replaces one piece of the gate's source at a time; the named case must
  then fail. No case runs cargo beyond `cargo metadata`.
Test: this IS the test.
"""

import copy
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent.parent
ROOT = SCRIPTS.parent
FIXTURES = Path(__file__).resolve().parent / "fixtures"
MAIN = "0" * 40
GIT_ENV = {"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t", "GIT_COMMITTER_NAME": "t",
           "GIT_COMMITTER_EMAIL": "t", "GIT_CONFIG_GLOBAL": "/dev/null",
           "GIT_CONFIG_NOSYSTEM": "1", "GIT_ALLOW_PROTOCOL": "file",
           "GIT_AUTHOR_DATE": "2026-01-01T00:00:00Z", "GIT_COMMITTER_DATE": "2026-01-01T00:00:00Z"}
GATE_SOURCES = ("test_gate.py", "lib/gate_common.py", "lib/gate_plan.py", "lib/gate_verify.py")
SELECTOR_FILES = ("select-test-crates.sh", "ci-crate-relevance.sh", "detect-docs-only.sh", "lib/source_class.sh")
GATE_FILES = (*GATE_SOURCES, *SELECTOR_FILES, "lib/require_full.sh")
CRATES = {"alpha": "", "trusty-okf": "", "beta": 'alpha = { path = "../alpha" }', "lonely": "", "trusty-common": "",
          "trusty-mpm": "", "trusty-code": "", "trusty-search": "", "trusty-sld-lint": "",
          "trusty-code-gui": 'trusty-code = { path = "../trusty-code" }'}


def sh(args, cwd):
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    done = subprocess.run([str(a) for a in args], cwd=str(cwd), env={**env, **GIT_ENV}, text=True,
                          stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    return done.returncode, done.stdout


def git(repo, *args):
    code, out = sh(["git", "-C", repo, *args], repo)
    if code != 0:
        raise RuntimeError(f"git {args}: {out}")
    return out.strip()


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def make_gate(target, edits=(), selector=None):
    for name in GATE_FILES:
        (target / name).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(SCRIPTS / name, target / name)
    for old, new in edits:
        texts = {target / n: (target / n).read_text(encoding="utf-8") for n in GATE_SOURCES}
        if sum(t.count(old) for t in texts.values()) != 1:
            raise RuntimeError(f"mutant text does not occur exactly once: {old!r}")
        for path, text in texts.items():
            write(path, text.replace(old, new))
    if selector is not None:
        write(target / "select-test-crates.sh", selector)
    return target / "test_gate.py"


def make_template(repo):
    """A small workspace with this repository's ci.yml and no remote."""
    members = "".join(f'"crates/{c}",' for c in CRATES)
    write(repo / "Cargo.toml", f'[workspace]\nresolver = "2"\nmembers = [{members}]\n')
    for name, deps in CRATES.items():
        write(repo / f"crates/{name}/Cargo.toml",
              f'[package]\nname = "{name}"\nversion = "0.0.0"\nedition = "2021"\n[dependencies]\n{deps}\n')
        write(repo / f"crates/{name}/src/lib.rs", "" if name == "lonely" else "#[test]\nfn holds() {}\n")
    write(repo / ".github/workflows/ci.yml", (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8"))
    for name in SELECTOR_FILES:
        write(repo / "scripts" / name, (SCRIPTS / name).read_text(encoding="utf-8"))
    write(repo / "docs/a.md", "a\n")
    write(repo / ".gitignore", "target/\n")
    code, out = sh(["cargo", "metadata", "--format-version", "1", "--offline"], repo)
    if code != 0:
        raise RuntimeError(out)
    git(repo, "init", "-q", "-b", "main")
    git(repo, "add", "--", ".")
    git(repo, "commit", "-q", "-m", "base")


class Env:
    """One gate copy, one scratch directory, and the fixtures all cases share."""

    def __init__(self, work, template, gate, plans=None):
        self.work, self.template, self.gate, self.plans = work, template, gate, plans or {}
        work.mkdir(parents=True, exist_ok=True)

    def repo(self, changes):
        """A clone of the template with one more commit; returns `(repo, base, head)`."""
        repo = self.work / "repo"
        shutil.copytree(self.template, repo)
        base = git(repo, "rev-parse", "HEAD")
        for path, text in changes.items():
            write(repo / path, text)
            git(repo, "add", "--", path)
        git(repo, "commit", "-q", "-m", "change")
        return repo, base, git(repo, "rev-parse", "HEAD")

    def plan(self, repo, base, head, tier="pr", *extra, gate=None, name="plan.json"):
        out = self.work / name
        code, text = sh([sys.executable, gate or self.gate, "plan", "--repo", repo, "--base", base, "--head", head,
                         "--tier", tier, "--out", out, *extra], self.work)
        return code, json.loads(out.read_text()) if out.exists() else {}, text

    def verify(self, plan, results):
        """`plan` and `results` are values, or raw text for a malformed file."""
        paths = []
        for name, value in (("p.json", plan), ("r.json", results)):
            write(self.work / name, value if isinstance(value, str) else json.dumps(value))
            paths.append(self.work / name)
        out = self.work / "v.json"
        code, text = sh([sys.executable, self.gate, "verify", "--plan", paths[0], "--results", paths[1],
                         "--out", out], self.work)
        assert out.exists(), text
        return code, json.loads(out.read_text())


def want(got, expected, note=""):
    assert got == expected, f"{note}: expected {expected!r}, got {got!r}"


def ids(plan, required=True):
    return [c["id"] for c in plan["checks"] if c["required"] == required]


def state(verdict, cid):
    return next(c["state"] for c in verdict["checks"] if c["id"] == cid)


def tests_of(plan):
    """Required checks that depend on the crate scope."""
    return [i for i in ids(plan) if i.startswith("test:") or i == "clippy:trusty-code-gui"]


# --- plan cases -----------------------------------------------------------

ALWAYS = ["fmt", "clippy", "msrv", "secret-scan"]
GUI_CHECKS = ["clippy:trusty-code-gui", "test:trusty-code-gui"]


def feature_passes():
    """The cargo and script lines of the clippy and msrv jobs besides the main one."""
    text = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
    found = re.findall(r"^        run: ((?:cargo clippy|cargo check|bash scripts/check_engine_import_path.sh "
                       r"--dep-graph).*)$", text, re.M)
    return sorted(c for c in found if "--workspace" not in c and "-p trusty-code-gui" not in c and "cuda" not in c)


def case_plan_isolated_change(env):
    repo, base, head = env.repo({"crates/beta/src/lib.rs": "#[test]\nfn new() {}\n"})
    code, plan, _ = env.plan(repo, base, head)
    want(code, 0)
    want(tests_of(plan), ["test:beta"])
    want(ids(plan)[:4], ALWAYS)
    want(plan["impact"]["state"], "selected")
    want(plan["tree"], git(repo, "rev-parse", "HEAD^{tree}"))
    test = plan["checks"][-1]
    want((test["command"], test["expects_tests"]), ("cargo test -p beta --no-fail-fast", True))
    assert "crates/beta/src/lib.rs" in test["reason"], test["reason"]
    want(git(repo, "status", "--porcelain"), "", "the checkout stays clean")


def case_plan_dependents_and_zero_tests(env):
    repo, base, head = env.repo({"crates/alpha/src/lib.rs": "", "crates/lonely/src/lib.rs": "// c\n"})
    _, plan, _ = env.plan(repo, base, head)
    want(tests_of(plan), ["test:alpha", "test:beta", "test:lonely"])
    want([c["expects_tests"] for c in plan["checks"][-3:]], [False, True, False])


def case_plan_shared_input(env):
    repo, base, head = env.repo({"clippy.toml": "# x\n", "docs/a.md": "b\n"})
    _, plan, _ = env.plan(repo, base, head, "combined")
    want(plan["impact"]["state"], "wide")
    want(plan["impact"]["wide_paths"], ["clippy.toml"])
    want(sum(i.startswith("test:") and i.count(":") == 1 for i in ids(plan)), len(CRATES))
    commands = {c["id"]: c["command"] for c in plan["checks"]}
    want(commands["test:trusty-common"],
         "cargo test -p trusty-common --features unconditional-only --no-fail-fast")
    assert "clippy:trusty-code-gui" in ids(plan)
    want(ids(plan, required=False), [], "every planned check is required")


UNCLASSIFIED = ["odd.x", "strange/file name.xyz"]


def case_plan_unclassified_path_holds(env):
    """No rule knows two of the paths: `pr` and `combined` owe nothing yet and are held (#14240)."""
    where = env.repo({"crates/beta/src/lib.rs": "// x\n", "clippy.toml": "# x\n", **dict.fromkeys(UNCLASSIFIED, "x\n")})
    for tier in ("pr", "combined"):
        held(env, "unclassified", *where, tier)
        _, plan, text = env.plan(*where, tier)
        want(plan["impact"].get("unclassified_paths"), UNCLASSIFIED, tier)
        assert all(f"unclassified: {p}\n" in text for p in UNCLASSIFIED), text


def case_plan_unclassified_path_in_a_docs_only_change(env):
    """detect-docs-only.sh calls a README inert also where no crate is; the `pr` tier is held all the same."""
    where = env.repo({"docs/a.md": "b\n", "crates/newthing/README.md": "r\n"})
    held(env, "unclassified", *where)
    _, plan, _ = env.plan(*where)
    want(plan["impact"].get("unclassified_paths"), ["crates/newthing/README.md"])


def case_plan_unclassified_path_in_the_full_tier(env):
    """The full tier tests everything whatever the paths are, so it is not held; it still names them."""
    where = env.repo({"crates/beta/src/lib.rs": "// x\n", **dict.fromkeys(UNCLASSIFIED, "x\n")})
    code, plan, text = env.plan(*where, "full")
    want((code, plan["impact"]["state"], plan["impact"].get("unclassified_paths")), (0, "wide", UNCLASSIFIED), text)
    other = Env(env.work / "plain", env.template, env.gate)
    _, plain, _ = other.plan(*other.repo({"crates/beta/src/lib.rs": "// x\n"}), "full")
    want(ids(plan), ids(plain))
    assert "unclassified_paths" not in plain["impact"], plain["impact"]


def lock_bump(env, name, old="0.0.0", new="0.0.1"):
    """The two files a version bump of one member changes."""
    lock = (env.template / "Cargo.lock").read_text(encoding="utf-8")
    manifest = (env.template / f"crates/{name}/Cargo.toml").read_text(encoding="utf-8")
    entry = f'name = "{name}"\nversion = "{old}"'
    want(lock.count(entry), 1, "one lock entry")
    return {"Cargo.lock": lock.replace(entry, entry.replace(old, new)),
            f"crates/{name}/Cargo.toml": manifest.replace(f'version = "{old}"', f'version = "{new}"')}


def case_plan_member_version_in_the_lock(env):
    """A member bump narrows, also when the gate asks about Cargo.lock alone (#14170)."""
    where = env.repo(lock_bump(env, "alpha"))
    code, plan, text = env.plan(*where)
    want(code, 0, text)
    # ci-crate-relevance.sh still names the GUI job for every Cargo.lock change.
    want((plan["impact"]["state"], tests_of(plan)), ("selected", ["test:alpha", "test:beta", *GUI_CHECKS]))
    want(plan["selector"]["crates"], ["alpha", "beta"])
    want(plan["selector"]["warnings"], [])
    assert any("member versions only: alpha" in n for n in plan["selector"]["notes"]), plan["selector"]


def case_plan_wide_is_not_failed_open(env):
    """The reason a rule prints for a wide path is no detection failure (#14170)."""
    _, plan, _ = env.plan(*env.repo({"clippy.toml": "# x\n"}))
    want(plan["impact"]["reason"], "1 changed path(s) select every crate")
    want(plan["selector"]["warnings"], [])
    want(len(plan["selector"]["notes"]), 1)


def case_plan_docs_only(env):
    """Only a docs-only pull request is exempt, as in ci.yml; the plan still names what it skips."""
    repo, base, head = env.repo({"docs/a.md": "b\n", "crates/alpha/README.md": "r\n"})
    code, plan, _ = env.plan(repo, base, head)
    want((code, ids(plan)), (0, ["secret-scan"]))
    want(ids(plan, required=False)[:3], ["fmt", "clippy", "msrv"])
    assert all("docs-only" in c["reason"] for c in plan["checks"] if not c["required"])
    want(plan["impact"]["selected_not_tested"], ["alpha", "beta"])
    _, plan, _ = env.plan(repo, base, head, "combined")
    want((tests_of(plan), ids(plan)[:4]), (["test:alpha", "test:beta"], ALWAYS), "combined")


def case_plan_docs_read_by_a_crate_test(env):
    repo, base, head = env.repo({"docs/reference/guard-policies.md": "x\n"})
    _, plan, _ = env.plan(repo, base, head, "combined")
    assert "test:trusty-mpm" in ids(plan), ids(plan)


def case_plan_ci_passes_required(env):
    """The feature passes and the lanes are required whenever ci.yml runs them, in every tier."""
    extra = ["test:trusty-common:lanes", "test:trusty-mpm:sm-memory,manager-memory,memory-test-support"]
    repo, base, head = env.repo({"crates/trusty-common/src/lib.rs": "// x\n", "crates/trusty-mpm/src/lib.rs": "// x\n"})
    for tier in ("pr", "combined", "full"):
        _, plan, _ = env.plan(repo, base, head, tier)
        commands = [c["command"] for c in plan["checks"] if c["required"]]
        want([c for c in feature_passes() if c not in commands], [], tier)
        want(len(feature_passes()), 9)
        want([i for i in ids(plan) if i in extra], extra, tier)


OKF = "test:trusty-okf:extract-worker"
SANDBOX = {"SKIP_UI_BUILD": "1", "TRUSTY_OKF_REQUIRE_SANDBOX": "1"}


def case_plan_env_from_ci(env):
    """A check carries the variables of its ci.yml step that change what runs, and names no other."""
    repo, base, head = env.repo({"crates/trusty-okf/src/lib.rs": "// x\n"})
    for tier in ("pr", "full"):
        code, plan, text = env.plan(repo, base, head, tier)
        want(code, 0, text)
        found = {c["id"]: c["env"] for c in plan["checks"]}
        want(found.pop(OKF), SANDBOX, text)
        want(found.pop("secret-scan"), {})
        want(found.pop("test:trusty-common:lanes", None), {"SKIP_UI_BUILD": "1", "CI": ""} if tier == "full" else None)
        want([i for i, e in found.items() if e != {"SKIP_UI_BUILD": "1"}], [])
        assert "secrets." not in json.dumps(plan), "a plan copies no expression"


def case_plan_unknown_ci_variable(env):
    """A variable on neither list, at any level, and a value or a place the gate cannot read hold the plan."""
    path = ".github/workflows/ci.yml"
    text = (ROOT / path).read_text(encoding="utf-8")
    okf = '          TRUSTY_OKF_REQUIRE_SANDBOX: "1"\n'
    for n, (old, new, reason) in enumerate((
            (okf, okf + '          BRAND_NEW: "1"\n', "BRAND_NEW"),
            (okf, "          TRUSTY_OKF_REQUIRE_SANDBOX: ${{ matrix.x }}\n", "TRUSTY_OKF_REQUIRE_SANDBOX"),
            (okf, okf + "        # a comment\n", None),
            ("          LEG_CRATES: ", "          NEW_IN_STEP: 1\n          LEG_CRATES: ", "NEW_IN_STEP"),
            ('\nenv:\n  SKIP_UI_BUILD: "1"\n', '\nenv:\n  SKIP_UI_BUILD: "1"\n  NEW_ON_TOP: x\n', "NEW_ON_TOP"),
            ("          rc=0\n          cargo nextest run --profile ci -p trusty-okf --features extract-worker",
             "          export A=1\n          cargo nextest run --profile ci -p trusty-okf --features extract-worker",
             "exports a variable"))):
        want(text.count(old), 1, old)
        inner = Env(env.work / str(n), env.template, env.gate)
        where = inner.repo({path: text.replace(old, new), "crates/trusty-okf/src/lib.rs": "// x\n"})
        if reason:
            held(inner, reason, *where)
        else:
            want(inner.plan(*where)[0], 0)


def case_plan_gui_follows_ci_relevance(env):
    """ci.yml runs the GUI job for a change its relevance script names, whatever the selector says."""
    repo, base, head = env.repo({"scripts/ci-crate-relevance-selftest.sh": "# x\n"})
    _, plan, _ = env.plan(repo, base, head)
    want(tests_of(plan), GUI_CHECKS)


def case_plan_release(env):
    repo, base, head = env.repo({"docs/a.md": "b\n"})
    code, plan, _ = env.plan(repo, base, head, "full")
    want((code, tests_of(plan)[:4]), (0, ["test:workspace", *GUI_CHECKS, "test:trusty-common:lanes"]))


def case_plan_deterministic(env):
    repo, base, head = env.repo({"crates/alpha/src/lib.rs": "", "clippy.toml": "# x\n"})
    env.plan(repo, base, head, name="1.json")
    env.plan(repo, base, head, name="2.json")
    want((env.work / "1.json").read_bytes(), (env.work / "2.json").read_bytes())
    assert str(env.work) not in (env.work / "1.json").read_text(), "a plan names no local path"


def case_plan_proof(env):
    repo, base, head = env.repo({"crates/beta/src/lib.rs": "#[test]\nfn new() {}\n"})
    _, plan, _ = env.plan(repo, base, head, "pr", "--proof", base, "new", "cargo test -p beta new")
    red, green = plan["checks"][-2:]
    want((red["id"], red["commit"], green["commit"]), ("proof:1:red", base, head))
    code, plan, _ = env.plan(repo, base, head, "pr", "--proof", head, "new", "cargo test -p beta new")
    want((code, plan["impact"]["state"]), (5, "unknown"), "a red commit equal to head")


def case_plan_stale_lockfile(env):
    repo, base, head = env.repo({"crates/lonely/Cargo.toml": (
        env.template / "crates/lonely/Cargo.toml").read_text() + 'beta = { path = "../beta" }\n'})
    held(env, "Cargo.lock", repo, base, head)
    want(git(repo, "status", "--porcelain"), "", "the checkout stays clean")


def held(env, reason, *args, **kw):
    code, plan, text = env.plan(*args, **kw)
    want((code, plan["impact"]["state"], plan["checks"]), (5, "unknown", []), text)
    assert reason in plan["impact"]["reason"], plan["impact"]["reason"]


def case_plan_dirty_checkout(env):
    repo, base, head = env.repo({"docs/a.md": "b\n"})
    write(repo / "new.txt", "x")
    held(env, "not clean", repo, base, head)


def case_plan_other_selector_in_tree(env):
    for n, name in enumerate(SELECTOR_FILES):
        text = (SCRIPTS / name).read_text(encoding="utf-8") + "# newer\n"
        inner = Env(env.work / str(n), env.template, env.gate)
        held(inner, f"scripts/{name}", *inner.repo({f"scripts/{name}": text, "crates/beta/src/lib.rs": "// x\n"}))


def case_plan_hidden_changes(env):
    repo, base, head = env.repo({"crates/beta/src/lib.rs": "#[test]\nfn new() {}\n"})
    write(repo / "crates/beta/src/new.rs", "x")
    git(repo, "config", "status.showUntrackedFiles", "no")
    held(env, "not clean", repo, base, head)
    write(repo / ".git/info/exclude", "new.rs\n")
    held(env, "not clean", repo, base, head)
    (repo / "crates/beta/src/new.rs").unlink()
    for flag in ("assume-unchanged", "skip-worktree"):
        git(repo, "update-index", f"--{flag}", "crates/beta/src/lib.rs")
        held(env, "hides files", repo, base, head)
        git(repo, "update-index", f"--no-{flag}", "crates/beta/src/lib.rs")
    git(repo, "update-index", "--skip-worktree", "crates/beta/src/lib.rs")
    (repo / "crates/beta/src/lib.rs").unlink()
    held(env, "git sparse-checkout disable", repo, base, head)


def case_plan_ignores_git_config(env):
    source = '#[test]\nfn a() { let x = "com.trusty.foo"; std::env::set_var("API_TOKEN", x); }\n'
    repo, base, head = env.repo({"crates/beta/src/lib.rs": source})
    _, plain, _ = env.plan(repo, base, head)
    want([i for i in tests_of(plain) if i.count(":") == 1], ["test:beta", "test:trusty-common", "test:trusty-mpm"])
    for key, value in (("color.ui", "always"), ("diff.noprefix", "true"), ("diff.mnemonicPrefix", "true"),
                       ("grep.column", "true"), ("status.showUntrackedFiles", "no")):
        git(repo, "config", key, value)
    want(env.plan(repo, base, head)[1], plain)


def case_plan_wrong_commits(env):
    repo, base, head = env.repo({"docs/a.md": "b\n"})
    held(env, "not at the head", repo, base, base)
    held(env, "not an ancestor", repo, head, base)
    held(env, "full commit sha", repo, "main", head)


def broken_selector(env, body, reason):
    body = "#!/usr/bin/env bash\n" + body
    repo, base, head = env.repo({"crates/beta/src/lib.rs": "// x\n", "scripts/select-test-crates.sh": body})
    gate = make_gate(env.work / "stub", selector=body)
    for name in GATE_SOURCES:  # a disabled arm stays disabled in the stub's copy
        shutil.copy(env.gate.parent / name, gate.parent / name)
    held(env, reason, repo, base, head, gate=gate)


def case_plan_selector_fails(env):
    broken_selector(env, 'echo "alpha beta"; exit 3\n', "exited 3")


def case_plan_selector_holds_without_a_path(env):
    broken_selector(env, 'case "$*" in *--range*) echo beta; exit 10 ;; esac\n'
                    + "printf '" + "\\n".join(sorted(CRATES)) + "\\n'\n", "unclassified")


def case_plan_selector_silent(env):
    broken_selector(env, "exit 0\n", "does not select every crate")


def case_plan_selector_contradicts_itself(env):
    names = "\\n".join(CRATES)
    broken_selector(env, f"""case "$*" in *--range*) ;; *Cargo.toml) printf '{names}\\n' ;; *) echo beta ;; esac\n""",
                    "omits crates")


def case_plan_ci_command_gone(env):
    text = (ROOT / ".github/workflows/ci.yml").read_text()
    main = "run: cargo check --workspace --exclude trusty-code-gui"
    assert main in text
    repo, base, head = env.repo({".github/workflows/ci.yml": text.replace(main, "run: cargo check")})
    held(env, "job msrv no longer runs", repo, base, head)


# --- verify cases ---------------------------------------------------------

def step_for(plan, check, **changes):
    test = check["kind"] in ("test", "proof-green", "proof-red")
    toolchain = {"stable": "1.99.0", "1.94": "1.94.1"}.get(check["toolchain"], check["toolchain"])
    step = {"step": check["id"], "command": check["command"], "toolchain": toolchain, "env": check["env"],
            "kind": check["kind"], "commit": plan["head"], "tree": plan["tree"], "merged_main": None,
            "tested_commit": check["commit"], "tested_tree": check["tree"], "rc": 0, "verdict": "GREEN",
            "start": "2026-01-01T00:00:00Z", "end": "2026-01-01T00:01:00Z", "build_s": None,
            "test_run_s": None, "passed": 3 if test else None, "failed": 0 if test else None,
            "ignored": 0 if test else None, "failing": [], "fresh": True, "reused_from": None,
            "log_out": "logs/x.out", "log_err": "logs/x.err"}
    if check["kind"] == "secret-scan":
        step.update(end=None, toolchain=None, env={})
    if check["kind"] == "proof-red":
        step.update(rc=101, passed=0, failed=1, failing=["tests::" + check["scope"]], verdict="RED")
    return {**step, **changes}


def good(env, tier="pr"):
    """The shared plan of a tier and a results file that satisfies it."""
    plan = copy.deepcopy(env.plans[tier])
    steps = [step_for(plan, c) for c in plan["checks"] if c["required"]]
    next(s for s in steps if s["kind"] == "secret-scan").update(scan_report(env, plan, "scan.txt"))
    return plan, {"schema": "row-results/0", "row": "row-1", "host": "host-1", "steps": steps}


def pick(results, name):
    return next(s for s in results["steps"] if s["step"] == name)


def changed(env, name, code, /, cid=None, tier="pr", **fields):
    plan, results = good(env, tier)
    pick(results, name).update(fields)
    got, verdict = env.verify(plan, results)
    want(got, code, f"{name} {fields}: {verdict['reason']}")
    want(state(verdict, cid or name), {1: "failed", 3: "missing", 4: "stale", 5: "unknown", 0: "pass"}[code])
    return verdict


def case_verify_pass(env):
    for tier in ("pr", "full", "proof"):
        plan, results = good(env, tier)
        code, verdict = env.verify(plan, results)
        want((code, verdict["state"]), (0, "pass"), verdict["reason"])
        want(verdict["seconds_fresh"], 60.0 * (len(results["steps"]) - 1))
        want(verdict["checks"][0]["log"], "logs/x.out")


def case_verify_failed(env):
    changed(env, "test:beta", 1, rc=101)
    changed(env, "clippy", 1, rc=101)


def case_verify_failed_with_exit_zero(env):
    verdict = changed(env, "test:beta", 1, failed=1, failing=["m::t"])
    want(next(c for c in verdict["checks"] if c["id"] == "test:beta")["failing"], ["m::t"])


def case_verify_zero_tests(env):
    changed(env, "test:beta", 1, passed=0, ignored=4)


def case_verify_omitted(env):
    """Each required check of the full plan, feature passes and lanes included, and one crate test."""
    full = [("full", i) for i in ids(env.plans["full"])]
    for tier, name in [("pr", "test:beta"), *full]:
        plan, results = good(env, tier)
        results["steps"].remove(pick(results, name))
        code, verdict = env.verify(plan, results)
        want((code, state(verdict, name)), (3, "missing"))


def case_verify_plan_without_required_check(env):
    plan, results = good(env)
    plan["checks"] = [c for c in plan["checks"] if c["id"] != "clippy"]
    want(env.verify(plan, results)[0], 5, "an edited plan")
    plan["plan_id"] = redigest(plan)
    code, verdict = env.verify(plan, results)
    want(code, 5)
    assert "omits required checks" in verdict["reason"]


def redigest(plan):
    body = {k: v for k, v in plan.items() if k != "plan_id"}
    return hashlib.sha256((json.dumps(body, indent=2, sort_keys=True) + "\n").encode()).hexdigest()


def case_verify_edited_plan(env):
    plan, results = good(env)
    plan["checks"][-1]["expects_tests"] = False
    want(env.verify(plan, results)[0], 5)


def case_verify_stale_tree(env):
    changed(env, "test:beta", 4, tested_tree="2" * 40, tested_commit="1" * 40, merged_main=MAIN)
    changed(env, "test:beta", 4, tested_tree="2" * 40)


def case_verify_stale_commit(env):
    changed(env, "test:beta", 4, tested_commit="1" * 40)


def case_verify_stale_toolchain(env):
    changed(env, "clippy", 4, toolchain="1.99.0")
    changed(env, "msrv", 4, toolchain="1.95.0")
    changed(env, "test:beta", 4, toolchain="1.97.1")
    changed(env, "test:beta", 4, toolchain="nightly")


def case_verify_stale_environment(env):
    changed(env, "test:beta", 4, env={"SKIP_UI_BUILD": "1", "RUSTFLAGS": "--cfg x"})
    changed(env, "test:beta", 4, lockfile_sha256="0" * 64)


def case_verify_sandbox_flag(env):
    changed(env, OKF, 0, tier="full", env=SANDBOX)
    changed(env, OKF, 4, tier="full", env={"SKIP_UI_BUILD": "1"})
    changed(env, OKF, 4, tier="full", env={**SANDBOX, "TRUSTY_OKF_REQUIRE_SANDBOX": "0"})
    lanes = "test:trusty-common:lanes"
    changed(env, lanes, 0, tier="full", env={"SKIP_UI_BUILD": "1"})
    changed(env, lanes, 4, tier="full", env={"SKIP_UI_BUILD": "1", "CI": "true"})


ROW_ENV = {"SKIP_UI_BUILD": "1", "RUST_TEST_THREADS": "14", "CARGO_BUILD_JOBS": "14", "RUSTC_WRAPPER": "sccache",
           "CARGO_TARGET_DIR": "/target", "TMPDIR": "/tmp", "RUSTUP_TOOLCHAIN": "1.99.0", "CARGO_TERM_COLOR": "never",
           "FASTEMBED_CACHE_DIR": "/cache"}


def case_verify_row_environment(env):
    """The commands and variables of a real full row; the variables of the short list do not count."""
    plan, results = good(env, "full")
    counts = {c: {"passed": 1, "failed": 0, "ignored": 0} for c in CRATES}
    gui = [pick(results, i) for i in GUI_CHECKS]
    results["steps"] = [s for s in results["steps"] if s not in gui]
    for name, command, toolchain in (
            ("fmt", "cargo +1.99.0 fmt --check", "1.99.0"), ("msrv", "cargo +1.94.1 check --workspace", "1.94.1"),
            ("clippy", "cargo +1.98.1 clippy --workspace --all-targets -- -D warnings", "1.98.1"),
            ("test:workspace", "cargo +1.99.0 test --locked --workspace --no-fail-fast", "1.99.0")):
        pick(results, name).update(command=command, toolchain=toolchain, env=ROW_ENV, per_crate=counts)
    code, verdict = env.verify(plan, results)
    want(code, 0, verdict["reason"])
    want([state(verdict, i) for i in (*ALWAYS, "test:workspace", *GUI_CHECKS)], ["pass"] * 7)
    for name, value in (("RUSTFLAGS", "--cfg x"), ("CARGO_BUILD_TARGET", "x"), ("CARGO_PROFILE_DEV_OPT_LEVEL", "3"),
                        ("TRUSTY_NEW", "1"), ("RUSTC_WRAPPER", "/opt/other"), ("CI", "true")):
        changed(env, "test:workspace", 4, tier="full", env={**ROW_ENV, name: value})
    # Without a +toolchain, RUSTUP_TOOLCHAIN decides what ran.
    changed(env, "msrv", 4, tier="full", env=ROW_ENV)
    changed(env, "msrv", 0, tier="full", env={**ROW_ENV, "RUSTUP_TOOLCHAIN": "1.94.1-x86_64-unknown-linux-gnu"})


def case_verify_red_named_step_decides(env):
    """A red step on the planned tree that names a check fails it, beside a green one and in any form."""
    for change in ({"command": "cargo test -p beta --no-fail-fast --lib"}, {"env": {}}, {"toolchain": "1.97.1"}):
        for keep in (True, False):
            plan, results = good(env)
            green = pick(results, "test:beta")
            red = {**green, "step": "again", "check": "test:beta", "rc": 101, "failing": ["t"], **change}
            results["steps"] = [s for s in results["steps"] if keep or s is not green] + [red]
            code, verdict = env.verify(plan, results)
            want((code, state(verdict, "test:beta")), (1, "failed"), str(change))


def case_verify_stale_command(env):
    changed(env, "test:beta", 4, check="test:beta", command="cargo test -p beta --features x --no-fail-fast")


def case_verify_unlisted_command_is_missing(env):
    for name, command in (("test:beta", "cargo test -p beta --features x --no-fail-fast"),
                          ("test:beta", "cargo test -p beta --lib --no-fail-fast"),
                          ("test:beta", "cargo test -p beta --no-fail-fast --exclude"),
                          ("test:beta", "cargo test --package '' -p beta --no-fail-fast"),
                          ("test:beta", "cargo test --workspace --no-fail-fast"),
                          ("test:beta", "cargo test -p alpha -p beta --no-fail-fast"),
                          ("msrv", "cargo check --workspace --exclude trusty-code-gui --exclude alpha"),
                          ("msrv", "cargo check -p alpha"),
                          ("clippy", "cargo clippy --workspace --all-targets"),
                          ("clippy", "cargo clippy --workspace -- -D warnings")):
        verdict = changed(env, name, 3, command=command)
        want([s["step"] for s in verdict["extra_steps"]], [name], command)


def case_verify_accepted_equivalents(env):
    """Every listed equivalence; a command outside this list is `missing`."""
    for tier, name, command, rule in (
            ("pr", "fmt", "cargo +1.99.0 fmt --check", "fmt-at-virtual-root"),
            ("pr", "msrv", "cargo +1.94.1 check --workspace", "wider-package-set"),
            ("pr", "clippy", "cargo +1.98.1 clippy --workspace --all-targets -- -D warnings", "wider-package-set"),
            ("pr", "test:beta", "cargo test --locked --no-fail-fast --package=beta", "same-command"),
            ("full", "test:workspace", "cargo test --locked --workspace --no-fail-fast", "wider-package-set"),
            ("full", "clippy:trusty-code-gui", "cargo clippy --workspace --all-targets -- -D warnings",
             "leaf-crate-in-workspace"),
            ("full", "test:trusty-code-gui", "cargo test -p trusty-code-gui --no-fail-fast",
             "reports-every-failure")):
        verdict = changed(env, name, 0, tier=tier, command=command)
        want(next(c for c in verdict["checks"] if c["id"] == name)["accepted_by"], rule)


def gui_from_workspace(env, per_crate):
    plan, results = good(env, "full")
    results["steps"].remove(pick(results, "test:trusty-code-gui"))
    pick(results, "test:workspace").update(command="cargo test --workspace --no-fail-fast", per_crate=per_crate)
    return env.verify(plan, results)


def case_verify_gui_needs_its_own_counts(env):
    counts = {"passed": 1, "failed": 0, "ignored": 0}
    want(gui_from_workspace(env, {"trusty-code-gui": counts})[0], 0)
    want(gui_from_workspace(env, {"alpha": counts})[0], 3)
    want(gui_from_workspace(env, {"trusty-code-gui": {**counts, "passed": 0}})[0], 3)


def scan_report(env, plan, name, **changes):
    """The neutral copy of a real scan report, for this plan; returns the step's fields."""
    text = (FIXTURES / "test_gate_secret_scan.txt").read_text(encoding="utf-8")
    text = text.replace("BASE", plan["base"][:10]).replace("HEAD", plan["head"])
    for old, new in changes.items():
        assert old in text
        text = text.replace(old, new)
    write(env.work / name, text)
    return {"log_out": name, "sha256": hashlib.sha256(text.encode()).hexdigest()}


def case_verify_secret_evidence(env):
    plan = env.plans["pr"]
    verdict = changed(env, "secret-scan", 0, **scan_report(env, plan, "a.txt"))
    want(next(c["seconds"] for c in verdict["checks"] if c["id"] == "secret-scan"), None, "a null end")
    changed(env, "secret-scan", 3, log_out="absent.txt")
    changed(env, "secret-scan", 3, sha256="0" * 64)
    changed(env, "secret-scan", 3, sha256=None)
    changed(env, "secret-scan", 3, **scan_report(env, {**plan, "head": "1" * 40}, "b.txt"))
    changed(env, "secret-scan", 3, **scan_report(env, {**plan, "base": "1" * 40}, "c.txt"))
    changed(env, "secret-scan", 3, **scan_report(env, plan, "d.txt", **{"result: PASS": "note: PASS"}))
    changed(env, "secret-scan", 1, **scan_report(env, plan, "e.txt", **{"result: PASS": "result: FAIL"}))
    changed(env, "secret-scan", 1, rc=1)
    line = "result: PASS"
    for text in ("FAIL: gitleaks found 2\nresult: PASS", " result: FAIL\nresult: PASS", "result: PASS\nresult: PASS",
                 "leaks found: 2\nresult: PASS", "result: PASS with 1 failure", "result: PASSED",
                 f"commit {'9' * 40}\nresult: PASS", f"range {'9' * 10}..{'9' * 10}\nresult: PASS"):
        changed(env, "secret-scan", 1, **scan_report(env, plan, "f.txt", **{line: text}))
    for old, new in ((f"head {plan['head']}", f"head {'9' * 40}"), (f"base {plan['base'][:10]}", f"base {'8' * 10}"),
                     ("names lane: 0 hits", "names lane: 3 hits"), ("result=OK", "result=FAIL")):
        changed(env, "secret-scan", 1, **scan_report(env, plan, "g.txt", **{old: new}))


def case_verify_scan_wording(env):
    """The worktree path and phrases that report nothing found do not count against a PASS."""
    plan, line = env.plans["pr"], "worktree WORKTREE head"
    for path in ("/x/fix-fail-open", "/x/12-gate-red", "/x/ingest-failure-lock"):
        changed(env, "secret-scan", 0, **scan_report(env, plan, "h.txt", **{line: f"worktree {path} head"}))
    changed(env, "secret-scan", 1, **scan_report(env, plan, "i.txt", **{
        f"{line} {plan['head']}": f"worktree /x/red head {'9' * 40}"}))
    changed(env, "secret-scan", 1, **scan_report(env, plan, "j.txt", **{line: "worktree /x FAIL head"}))
    for text, code in (("0 failed", 0), ("no error found", 0), ("10 failed", 1), ("1 error found", 1),
                       ("gitleaks exit 1", 1), ("gitleaks exited with code 0", 0)):
        changed(env, "secret-scan", code, **scan_report(env, plan, "k.txt", **{"WARN: base not refreshed": text}))


def case_verify_scan_needs_the_tool_line(env):
    plan, line = env.plans["pr"], "PASS: names 0, gitleaks clean, public-leaks OK\n"
    changed(env, "secret-scan", 3, **scan_report(env, plan, "l.txt", **{line: ""}))
    changed(env, "secret-scan", 3, **scan_report(env, plan, "m.txt", **{line: " " + line}))
    changed(env, "secret-scan", 1, **scan_report(env, plan, "n.txt", **{line: line * 2}))


def case_verify_null_end_is_for_the_scan_only(env):
    changed_plan, results = good(env)
    pick(results, "test:beta")["end"] = None
    want(env.verify(changed_plan, results)[0], 5)


def reuse(plan, crate="beta", **changes):
    """Evidence for a pass at the plan's extra source commit (else its base), as the plan knows it."""
    commit = next((c for c in plan["reuse_sources"] if c != plan["base"]), plan["base"])
    known = plan["reuse_sources"][commit]
    source = {"row": "row-0", "log": "logs/y.out", "commit": commit, "tree": known["tree"], "merged_main": None,
              "command": f"cargo test -p {crate} --no-fail-fast", "toolchain": "1.99.0",
              "env": {"SKIP_UI_BUILD": "1"}, "host": "host-1", "rc": 0, "verdict": "GREEN", "passed": 3, "failed": 0,
              "failing": [], "fresh": True, "reused_from": None, "changed_paths": known["changed_paths"],
              "selector": {"range": f"{commit}..{plan['head']}", "rc": 0, "crates": known["crates"], "stderr": ""}}
    source.update(changes)
    return {"fresh": False, "reused_from": source, "tested_commit": source["commit"], "tested_tree": source["tree"]}


def case_verify_reused(env):
    """The change since the source touches only `lonely`, so the pass of `beta` stands."""
    plan = env.plans["reuse"]
    want([r["crates"] for c, r in plan["reuse_sources"].items() if c != plan["base"]], [["lonely"]])
    entry = next(c for c in changed(env, "test:beta", 0, tier="reuse", **reuse(plan))["checks"] if c["id"] == "test:beta")
    want((entry["source"], entry["source_row"]), ("reused", "row-0"))


def case_verify_stale_reuse(env):
    plan = env.plans["reuse"]
    for change in ({"toolchain": "1.98.1"}, {"host": "host-2"}, {"env": {}}, {"rc": 101}, {"passed": 9},
                   {"command": "cargo test -p beta --features x --no-fail-fast"}):
        changed(env, "test:beta", 4, tier="reuse", **reuse(plan, **change))
    changed(env, "fmt", 4, tier="reuse", **reuse(plan))


def case_verify_reuse_source_quality(env):
    """A source that ran on a merged main, is itself reused, is not green, or names a wrong commit or tree."""
    plan = env.plans["reuse"]
    for change in ({"merged_main": MAIN}, {"fresh": False, "reused_from": {"row": "row-00"}}, {"failing": ["m::t"]},
                   {"verdict": "RED"}, {"tree": "2" * 40}, {"commit": "zz"}, {"commit": "3" * 40}):
        source = reuse(plan, **change)
        if "commit" in change:
            source["reused_from"]["selector"]["range"] = f"{change['commit']}..{plan['head']}"
            source.update(tested_commit=plan["head"])
        changed(env, "test:beta", 4, tier="reuse", **source)
    merged = {**reuse(plan), "tested_commit": "1" * 40, "tested_tree": "2" * 40, "merged_main": MAIN}
    changed(env, "test:beta", 4, tier="reuse", **merged)
    changed(env, "test:beta", 4, tier="reuse", **{**merged, "merged_main": None})


def case_verify_reuse_contradicts_plan(env):
    """The plan's own answer for the range decides, not the evidence."""
    plan = env.plans["reuse"]
    good_selector = reuse(plan)["reused_from"]["selector"]
    for change in ({"changed_paths": []}, {"changed_paths": ["crates/beta/src/lib.rs", "Cargo.toml"]},
                   {"selector": {**good_selector, "crates": []}}):
        changed(env, "test:beta", 4, tier="reuse", **reuse(plan, **change))
    base = plan["reuse_sources"][plan["base"]]
    assert "beta" in base["crates"], base
    for crates in (["alpha"], base["crates"]):
        changed(env, "test:beta", 4, tier="reuse", **reuse(
            plan, commit=plan["base"], tree=base["tree"], changed_paths=base["changed_paths"],
            selector={**good_selector, "range": f"{plan['base']}..{plan['head']}", "crates": crates}))


def case_verify_reuse_of_an_equal_tree(env):
    """Two commits with one tree: the selector has no change set to answer for."""
    plan = copy.deepcopy(env.plans["reuse"])
    next(r for c, r in plan["reuse_sources"].items() if c != plan["base"]).update(changed_paths=[], crates=[])
    plan["plan_id"] = redigest(plan)
    _, results = good(env, "reuse")
    pick(results, "test:beta").update(reuse(plan))
    want(env.verify(plan, results)[0], 4)


def case_verify_reuse_sweeping_crate(env):
    """trusty-search reads all crate sources; trusty-sld-lint reads docs/specs too."""
    for tier, crate, code in (("reuse", "trusty-search", 4), ("reuse", "trusty-sld-lint", 4),
                              ("reuse-docs", "trusty-search", 0), ("reuse-docs", "trusty-sld-lint", 4)):
        changed(env, f"test:{crate}", code, tier=tier, **reuse(env.plans[tier], crate))


def case_verify_reuse_without_evidence(env):
    plan = env.plans["reuse"]
    partial = reuse(plan)
    del partial["reused_from"]["merged_main"]
    for fields in ({"fresh": False, "reused_from": None}, {"fresh": False, "reused_from": {"row": "row-0"}},
                   reuse(plan, log=""), partial,
                   reuse(plan, selector={**reuse(plan)["reused_from"]["selector"], "stderr": "warning"})):
        _, results = good(env, "reuse")
        pick(results, "test:beta").update(fields)
        want(env.verify(plan, results)[0], 5, str(fields))


def case_verify_reuse_with_selector_notes(env):
    """A note explains a rule; only another line on stderr is doubt (#14170)."""
    selector = reuse(env.plans["reuse"])["reused_from"]["selector"]
    note = "select-test-crates: note: x selects no crate\n"
    changed(env, "test:beta", 0, tier="reuse", **reuse(env.plans["reuse"], selector={**selector, "stderr": note}))
    _, results = good(env, "reuse")
    pick(results, "test:beta").update(
        reuse(env.plans["reuse"], selector={**selector, "stderr": note + "select-test-crates: WARNING: y\n"}))
    want(env.verify(env.plans["reuse"], results)[0], 5)


def case_verify_release_refuses_reuse(env):
    plan = env.plans["full"]
    fields = reuse(env.plans["reuse"], command="cargo test -p trusty-code-gui", toolchain="1.98.1")
    want(plan["reuse_sources"], {})
    verdict = changed(env, "test:trusty-code-gui", 4, tier="full", **fields)
    assert "full tier accepts no reused" in str(verdict["checks"])


def case_verify_extra_steps(env):
    plan, results = good(env)
    extra = step_for(plan, plan["checks"][1], step="second", toolchain="1.99.0", rc=101, verdict="RED")
    results["steps"] += [extra, {**extra, "step": "odd", "command": "make lint"}]
    code, verdict = env.verify(plan, results)
    want(code, 0)
    want([(s["step"], s["red"]) for s in verdict["extra_steps"]], [("second", True), ("odd", True)])


def case_verify_red_optional_check_decides(env):
    """A docs-only pull request may omit the cargo steps, but a red one still fails."""
    plan, results = good(env, "docs")
    want([s["step"] for s in results["steps"]], ["secret-scan"])
    want(env.verify(plan, results)[0], 0)
    clippy = next(c for c in plan["checks"] if c["id"] == "clippy")
    results["steps"].append(step_for(plan, clippy, rc=101, verdict="RED"))
    code, verdict = env.verify(plan, results)
    want((code, state(verdict, "clippy")), (1, "failed"))


def case_verify_red_ci_pass_decides(env):
    """Each feature pass and the lanes, red once in every tier."""
    for tier in ("pr", "full"):
        for check in env.plans[tier]["checks"]:
            if check["command"] in feature_passes() or check["id"].endswith(":lanes"):
                changed(env, check["id"], 1, tier=tier, rc=101)


def case_verify_contradicting_row(env):
    plan, results = good(env)
    code, verdict = env.verify(plan, {**results, "verdict": "RED"})
    want(code, 1, "a red row with green steps only")
    assert "none of its steps does" in verdict["reason"], verdict["reason"]
    counts = {"alpha": {"passed": 1, "failed": 1}}
    changed(env, "test:workspace", 1, tier="full", per_crate=counts)
    red = step_for(plan, plan["checks"][1], step="second", toolchain="1.99.0", rc=101, verdict="RED")
    results["steps"].append(red)
    want(env.verify(plan, {**results, "verdict": "RED"})[0], 0, "a red extra step explains the row")


def case_verify_shows_proofs(env):
    for tier, count in (("pr", 0), ("proof", 1)):
        want(env.verify(*good(env, tier))[1]["proofs_declared"], count)


def case_verify_red_repeat_decides(env):
    plan, results = good(env)
    results["steps"].insert(0, {**pick(results, "test:beta"), "rc": 101})
    want(env.verify(plan, results)[0], 1)


def case_verify_proof(env):
    changed(env, "proof:1:red", 1, tier="proof", rc=0, failing=[])
    changed(env, "proof:1:red", 1, tier="proof", failing=[])
    changed(env, "proof:1:green", 1, tier="proof", passed=0)


def case_verify_unreadable(env):
    plan, results = good(env)
    for bad_plan, bad_results in ((plan, "{"), (plan, ""), (plan, "[]"), (plan, {**results, "steps": []}),
                                  (plan, {**results, "schema": "x"}), ("", results), ("{}", results),
                                  ({**plan, "checks": []}, results)):
        want(env.verify(bad_plan, bad_results)[0], 5)
    held_plan = {**plan, "impact": {**plan["impact"], "state": "unknown"}}
    held_plan["plan_id"] = redigest(held_plan)
    want(env.verify(held_plan, results)[0], 5)


def case_verify_malformed_step(env):
    for fields in ({"rc": None}, {"rc": True}, {"tested_tree": None}, {"end": "2025-01-01T00:00:00Z"}, {"log_out": ""},
                   {"start": "soon"}, {"passed": None}, {"passed": "3"}, {"toolchain": ""}, {"fresh": None},
                   {"command": "cargo +1.90.0 test -p beta --no-fail-fast"}):
        plan, results = good(env)
        pick(results, "test:beta").update(fields)
        want(env.verify(plan, results)[0], 5, str(fields))


def case_verify_row_sample(env):
    """The row file format as the build hosts write it, against a full plan."""
    plan, _ = good(env, "full")
    text = (FIXTURES / "test_gate_row_results.json").read_text()
    text = text.replace("BASE", plan["base"]).replace("HEAD", plan["head"]).replace("TREE", plan["tree"])
    code, verdict = env.verify(plan, text)
    want(code, 4)
    want([state(verdict, i) for i in ALWAYS + ["test:workspace"]], ["pass", "pass", "pass", "missing", "stale"])
    want([s["step"] for s in verdict["extra_steps"]], ["Clippy199"])


# --- disabled arms --------------------------------------------------------

# (arm, text in the gate, replacement, case that must then fail)
MUTANTS = [
    ("the lock sides of a single path", '"--lock-range", f"{base}..{head}", "--files", "--", p)', '"--files", "--", p)',
     case_plan_member_version_in_the_lock),
    ("the selector's hold", "got.returncode == HOLD_EXIT", "False", case_plan_unclassified_path_in_the_full_tier),
    ("full tier: never held", 'if tier != "full":\n            raise', "raise", case_plan_unclassified_path_in_the_full_tier),
    ("notes are no warnings", "if line and not line.startswith(NOTE)", "if line", case_plan_wide_is_not_failed_open),
    ("reuse: selector warnings", 'or warnings_of(asked["stderr"])', "", case_verify_reuse_without_evidence),
    ("failed check", 'return "failed", f"exit', 'return "pass", f"exit', case_verify_failed),
    ("failures at exit 0", 'step["rc"] != 0 or step.get("failed") or step["failing"] or', 'step["rc"] != 0 or',
     case_verify_failed_with_exit_zero),
    ("zero tests", 'if check["expects_tests"] and passed == 0:', "if False:", case_verify_zero_tests),
    ("missing check", 'if best else ("missing", "no result")', 'if best else ("pass", "")', case_verify_omitted),
    ("stale tree", 'if step["tested_tree"] != check["tree"]:', "if False:", case_verify_stale_tree),
    ("stale commit", 'if step["tested_commit"] != check["commit"]:', "if False:", case_verify_stale_commit),
    ("stale toolchain", 'if not toolchain_ok(want, plan["inputs"]["stable_minimum"], step["toolchain"]):',
     "if False:", case_verify_stale_toolchain),
    ("stale environment", 'if compared(plan, step) != compared(plan, check):', "if False:", case_verify_stale_environment),
    ("stale command or features", 'step.get("check") == check["id"]', "False", case_verify_stale_command),
    ("unlisted command", "    for other in check[\"accepts\"]:\n", '    if form[1] == check["kind"]:\n        return "any"\n'
     '    for other in check["accepts"]:\n', case_verify_unlisted_command_is_missing),
    ("equivalence table", 'for other in check["accepts"]:', "for other in ():", case_verify_accepted_equivalents),
    ("crate counts of a workspace run", 'if rule == "leaf-crate-in-workspace" and', "if False and",
     case_verify_gui_needs_its_own_counts),
    ("secret evidence", "return secret_evidence(check, step, base_dir)", 'return "pass", ""',
     case_verify_secret_evidence),
    ("null end", 'if scan and "end" in step', 'if "end" in step', case_verify_null_end_is_for_the_scan_only),
    ("scan: other head or base", "if any(not sha.startswith(got.lower())", "if False and any(not sha.startswith(got.lower())",
     case_verify_secret_evidence),
    ("scan: other commit or range", "set(re.findall(r\"\\b[0-9a-f]{40}\\b\", text)) - {base, head, tree}:", "False:",
     case_verify_secret_evidence),
    ("scan: one result line", "if len(results) != 1 or", "if", case_verify_secret_evidence),
    ("scan: words against the PASS", "    if against:", "    if False:", case_verify_secret_evidence),
    ("ci env carried", "            answers.append(env)", "            answers.append({'SKIP_UI_BUILD': '1'})",
     case_plan_env_from_ci),
    ("ci env: unknown variable", "            if unknown:", "            if False:", case_plan_unknown_ci_variable),
    ("ci env: unreadable value", "                if not value:", "                value = value or re.match('(1)', '1')\n                if not value:",
     case_plan_unknown_ci_variable),
    ("sandbox flag", '("SKIP_UI_BUILD", "TRUSTY_OKF_REQUIRE_SANDBOX", "CI")', '("SKIP_UI_BUILD", "CI")',
     case_plan_env_from_ci),
    ("row variables", "if k not in listed and", "if", case_verify_row_environment),
    ("RUSTUP_TOOLCHAIN contradiction", '        counts["RUSTUP_TOOLCHAIN"] = named', "        pass",
     case_verify_row_environment),
    ("scan: neutral text", 'SCAN_NEUTRAL.sub(" ", text)', "text", case_verify_scan_wording),
    ("scan: tool line", "    if passes != 1:", "    if False:", case_verify_scan_needs_the_tool_line),
    ("scan: exit code", r'\bexit(s|ed)?( code| status)?[ :=]+[1-9]|', "", case_verify_scan_wording),
    ("red named step", 'if named and is_red(step) and', "if False and", case_verify_red_named_step_decides),
    ("reuse: merged source", 'if source["merged_main"] is not None or', "if False and", case_verify_reuse_source_quality),
    ("reuse: chained source", 'if not source["fresh"] or source["reused_from"] is not None:', "if False:",
     case_verify_reuse_source_quality),
    ("reuse: failing names", 'source["passed"] < 1 or source["failing"]', 'source["passed"] < 1',
     case_verify_reuse_source_quality),
    ("reuse: source not green", 'or source["verdict"] != "GREEN" or', "or", case_verify_reuse_source_quality),
    ("reuse: source tree", 'if source["tree"] != known["tree"]:', "if False:", case_verify_reuse_source_quality),
    ("reuse: tested commit", 'if (step["tested_commit"], step["tested_tree"]) != (source["commit"], source["tree"]):',
     "if False:", case_verify_reuse_source_quality),
    ("reuse: evidence contradicts plan", 'if sorted(asked["crates"]) != sorted(known["crates"]) or',
     "if False and", case_verify_reuse_contradicts_plan),
    ("reuse: no changed path", 'if not known["changed_paths"]:', "if False:", case_verify_reuse_of_an_equal_tree),
    ("reuse: selector lists the crate", 'if crate in known["crates"]:', "if False:", case_verify_reuse_contradicts_plan),
    ("red optional check", 'if c["required"] or c["state"] in ("failed", "unknown")]', 'if c["required"]]',
     case_verify_red_optional_check_decides),
    ("red row", 'if rows.get("verdict") not in (None, "GREEN") and', "if False and", case_verify_contradicting_row),
    ("per-crate failures", "or crate_failures(step)", "", case_verify_contradicting_row),
    ("ci passes required", 'else "ci.yml runs it for every change that is not docs-only"\n',
     'else "ci.yml runs it for every change that is not docs-only"\n    owed = False\n', case_plan_ci_passes_required),
    ("gui relevance", "*([GUI] if gui_runs else [])", "", case_plan_gui_follows_ci_relevance),
    ("other selector in the tree", "    if differ:", "    if False:", case_plan_other_selector_in_tree),
    ("docs exemption in the pr tier only", 'docs_only = tier == "pr" and', "docs_only =", case_plan_docs_only),
    ("hidden files", 'if re.search(r"^(?!H )",', 'if False and re.search(r"^(?!H )",', case_plan_hidden_changes),
    ("fixed git settings", "GIT_CONFIG_COUNT=str(len(GIT_CONFIG))", 'GIT_CONFIG_COUNT="0"', case_plan_ignores_git_config),
    ("reuse: sweeping crate", "if any(p.startswith(dirs) and", "if False and any(p.startswith(dirs) and",
     case_verify_reuse_sweeping_crate),
    ("reuse: evidence", 'if not fresh and not (isinstance(source, dict)', "if False and not (isinstance(source, dict)",
     case_verify_reuse_without_evidence),
    ("release refuses reuse", 'if plan["tier"] == "full":', "if False:", case_verify_release_refuses_reuse),
    ("red proof", 'if step["rc"] != 0 and named else', "if True else", case_verify_proof),
    ("worst result decides", "best = min(live, key=lambda f: order[f[3]], default=None)",
     "best = live[-1] if live else None", case_verify_red_repeat_decides),
    ("unreadable input", 'verdict["state"], verdict["reason"] = "unknown",',
     'verdict["state"], verdict["reason"] = "pass",', case_verify_unreadable),
    ("malformed step", '["unknown"] * bool(bad)', "[]", case_verify_malformed_step),
    ("edited plan", 'or plan.get("plan_id") != digest(plan)', "", case_verify_edited_plan),
    ("plan omits a required check", "    if lacking:", "    if False:", case_verify_plan_without_required_check),
    ("unknown impact", 'if plan["impact"]["state"] == "unknown":', "if False:", case_verify_unreadable),
    ("selector exit code", "    if got.returncode != 0:\n        raise Doubt(f\"the selector exited",
     "    if False:\n        raise Doubt(f\"the selector exited", case_plan_selector_fails),
    ("silent selector", 'if sorted(call_selector(repo, "--files", "--", "Cargo.toml")[0]) != members:', "if False:",
     case_plan_selector_silent),
    ("selector cross-check", "    if lost:", "    if False:", case_plan_selector_contradicts_itself),
    ("clean checkout", 'if git(repo, "status", "--porcelain") or git(', "if False and git(", case_plan_dirty_checkout),
    ("stale lockfile", "if run([*locked, \"--offline\"], repo).returncode != 0 and", "if False and",
     case_plan_stale_lockfile),
    ("head checkout", 'if git(repo, "rev-parse", "HEAD").strip() != head:', "if False:", case_plan_wrong_commits),
    ("ci.yml command", 'if want and want not in job["commands"]:', "if False:", case_plan_ci_command_gone),
    ("wide paths", "wide = [p for p, a in zip(paths, answers) if sorted(a) == members]", "wide = []",
     case_plan_shared_input),
    ("docs-only", 'docs_only = tier == "pr" and docs.stdout.strip() == "docs_only=true"', "docs_only = False", case_plan_docs_only),
    ("release scope", "chosen = members if tier == \"full\" else", "chosen =", case_plan_release),
]


def attempt(work, template, gate, plans, case):
    """`(outcome, message)`: ok, refused (an assertion), or broken (the fixture itself)."""
    try:
        case(Env(work, template, gate, plans))
        return "ok", ""
    except AssertionError as err:
        return "refused", str(err) or "assertion"
    except Exception as err:  # a broken fixture is never a proof that an arm refuses
        return "broken", f"{type(err).__name__}: {err}"


def shared_plans(work, template, gate):
    """One plan per kind of row for the verify cases, from the unchanged gate."""
    env = Env(work, template, gate)
    test = "#[test]\nfn new() {}\n"
    repo, base, head = env.repo({"crates/beta/src/lib.rs": test})
    asked = [("pr", "pr", repo, base, head, []), ("full", "full", repo, base, head, []),
             ("proof", "pr", repo, base, head, ["--proof", base, "new", "cargo test -p beta new"])]
    # Two more rows: a source commit, then a head whose change leaves `beta` alone.
    for name, path in (("reuse", "crates/lonely/src/lib.rs"), ("reuse-docs", "docs/specs/x.md"), ("docs", "")):
        inner = Env(work / name, template, gate)
        if name == "docs":
            asked.append((name, "pr", *inner.repo({"docs/a.md": "b\n"}), []))
            continue
        repo, base, source = inner.repo({"crates/beta/src/lib.rs": test, "crates/trusty-search/tests/a.rs": test,
                                         "crates/trusty-sld-lint/tests/a.rs": test})
        write(repo / path, "// x\n")
        git(repo, "add", "--", path)
        git(repo, "commit", "-q", "-m", "second")
        asked.append((name, "pr", repo, base, git(repo, "rev-parse", "HEAD"), ["--reuse-from", source]))
    with ThreadPoolExecutor() as pool:
        got = list(pool.map(lambda a: env.plan(*a[2:5], a[1], *a[5], name=f"{a[0]}.json"), asked))
    for (name, *_), (code, _, text) in zip(asked, got):
        if code != 0:
            raise RuntimeError(f"shared plan {name}: {text}")
    return {a[0]: g[1] for a, g in zip(asked, got)}


def main():
    started = time.monotonic()
    cases = [v for k, v in sorted(globals().items()) if k.startswith("case_")]
    failures = 0
    with tempfile.TemporaryDirectory(prefix="test-gate-") as temp, ThreadPoolExecutor(8) as pool:
        work = Path(temp).resolve()
        template, gate = work / "template", SCRIPTS / "test_gate.py"
        make_template(template)
        plans = shared_plans(work / "shared", template, gate)
        jobs = [pool.submit(attempt, work / c.__name__, template, gate, plans, c) for c in cases]
        gates = [make_gate(work / f"mutant-{n}/scripts", [(m[1], m[2])]) for n, m in enumerate(MUTANTS)]
        proofs = [pool.submit(attempt, work / f"mutant-{n}/work", template, gates[n], plans, m[3])
                  for n, m in enumerate(MUTANTS)]
        for case, job in zip(cases, jobs):
            outcome, message = job.result()
            failures += outcome != "ok"
            print(f"  {'ok  ' if outcome == 'ok' else 'FAIL'} {case.__name__}{': ' + message if message else ''}")
        for (arm, _, _, case), job in zip(MUTANTS, proofs):
            outcome, message = job.result()
            failures += outcome != "refused"
            print(f"  {'ok  ' if outcome == 'refused' else 'FAIL'} arm disabled: {arm} -> {case.__name__} "
                  f"{'fails: ' + message.splitlines()[0][:110] if outcome == 'refused' else outcome + ' ' + message}")
    print(f"test_gate_selftest: {len(cases)} cases, {len(MUTANTS)} disabled arms, {failures} failed, "
          f"{time.monotonic() - started:.0f}s")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
