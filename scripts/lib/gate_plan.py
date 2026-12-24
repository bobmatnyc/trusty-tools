"""The plan of the test gate, scripts/test_gate.py (#14204).

Why: one place turns a change into the checks it owes (DOC-98 section 9).
What: calls the crate selector, reads ci.yml of the tree under test, runs no check.
Test: scripts/test_gate_selftest.sh
"""

import hashlib
import json
import os
import re
import subprocess
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from gate_common import GUI, PLAN_SCHEMA, SHA, Doubt, digest

SCRIPTS = Path(__file__).resolve().parent.parent
SELECTOR_FILES = ("select-test-crates.sh", "ci-crate-relevance.sh",
                  "detect-docs-only.sh", "lib/source_class.sh")
GATE_FILES = ("test_gate.py", "lib/gate_common.py", "lib/gate_plan.py", "lib/gate_verify.py")
CI_YML = ".github/workflows/ci.yml"
COMMON = "trusty-common"
LANES = "./scripts/test_trusty_common_lanes.sh"
ENV = {"SKIP_UI_BUILD": "1"}
GIT_CONFIG = (("color.ui", "false"), ("color.diff", "false"), ("color.grep", "false"),
              ("status.showUntrackedFiles", "all"), ("core.fsmonitor", "false"), ("core.excludesFile", os.devnull),
              ("core.attributesFile", os.devnull), ("diff.noprefix", "false"), ("diff.mnemonicPrefix", "false"),
              ("diff.srcPrefix", "a/"), ("diff.dstPrefix", "b/"), 
              ("diff.algorithm", "myers"), ("diff.interHunkContext", "0"), ("diff.ignoreSubmodules", "none"),
              ("grep.column", "false"), ("grep.fullName", "false"), ("grep.fallbackToNoIndex", "false"))
TEST_ATTR = r"#\[([a-z_]+::)*test"


def run(args, cwd, stdin=None):
    """Run a helper with fixed git settings and none of the caller's GIT_* variables."""
    drop = ("GITHUB_OUTPUT", "GITHUB_STEP_SUMMARY", "DOCS_ONLY_BASE", "CRATE_RELEVANCE_BASE", "CDPATH")
    env = {k: v for k, v in os.environ.items() if k not in drop and not k.startswith("GIT_")}
    env.update(LC_ALL="C", GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
               GIT_CONFIG_COUNT=str(len(GIT_CONFIG)))
    for n, (key, value) in enumerate(GIT_CONFIG):  # these outrank the repository's own config
        env[f"GIT_CONFIG_KEY_{n}"], env[f"GIT_CONFIG_VALUE_{n}"] = key, value
    return subprocess.run([str(a) for a in args], cwd=str(cwd), env=env, input=stdin,
                          stdin=subprocess.DEVNULL if stdin is None else None,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          encoding="utf-8", errors="surrogateescape")


def git(repo, *args):
    got = run(["git", "-C", repo, *args], repo)
    if got.returncode != 0:
        raise Doubt(f"git {args[0]} failed: {got.stderr.strip().splitlines()[-1:]}")
    return got.stdout


def ci_jobs(text):
    """Toolchain and one-line cargo commands of each ci.yml job.

    A cargo command in a multi-line `run: |` block of a job this gate reads
    would be invisible here, so `ci_job` treats it as doubt.
    """
    jobs, job, in_jobs = {}, None, False
    for line in text.splitlines():
        if re.match(r"\S", line) and not line.startswith("#"):
            in_jobs = line.startswith("jobs:")
        found = re.match(r"  ([A-Za-z0-9_-]+):\s*$", line)
        if in_jobs and found:
            job = jobs.setdefault(found.group(1), {"toolchain": None, "commands": [], "block": False})
        if job is None or line.lstrip().startswith("#"):
            continue
        found = re.search(r"uses: dtolnay/rust-toolchain@(\S+)", line)
        if found:
            job["toolchain"] = found.group(1)
        found = re.match(r"\s+run: ((?:cargo|bash scripts/check_\S+) .+?)\s*$", line)
        if found:
            job["commands"].append(found.group(1))
        elif re.match(r"\s+cargo \S", line):
            job["block"] = True
    return jobs


def ci_job(jobs, name, want=None, multi=False):
    """One job; `want` is the main command it must still hold, word for word."""
    job = jobs.get(name)
    if not job or not job["toolchain"]:
        raise Doubt(f"ci.yml: job {name} has no pinned toolchain line")
    if not multi and job["block"]:
        raise Doubt(f"ci.yml: job {name} runs cargo in a multi-line step the gate cannot read")
    if want and want not in job["commands"]:
        raise Doubt(f"ci.yml: job {name} no longer runs `{want}`")
    return job


def call_selector(repo, *args):
    got = run(["bash", SCRIPTS / "select-test-crates.sh", *args], repo)
    if got.returncode != 0:
        raise Doubt(f"the selector exited {got.returncode}")
    return got.stdout.split("\n")[:-1], got.stderr.strip()


def select(repo, base, head, paths, members):
    """The selector's answer for the range, and which of `paths` select each crate.

    The selector prints only names. Asking it about one path at a time names
    the cause without a second copy of its rules. The root manifest must select
    every member: a selector that prints nothing at all fails that question.
    """
    crates, warnings = call_selector(repo, "--range", f"{base}..{head}")
    if sorted(call_selector(repo, "--files", "--", "Cargo.toml")[0]) != members:
        raise Doubt("the selector does not select every crate for the root Cargo.toml")
    stray = sorted(set(crates) - set(members))
    if stray:
        raise Doubt(f"the selector named crates outside the workspace: {stray}")
    with ThreadPoolExecutor(max_workers=8) as pool:
        answers = list(pool.map(lambda p: call_selector(repo, "--files", "--", p)[0], paths))
    causes = {}
    for path, answer in zip(paths, answers):
        for crate in answer:
            causes.setdefault(crate, []).append(path)
    lost = sorted(set(causes) - set(crates))
    if lost:
        raise Doubt(f"the selector omits crates it selects for a single path: {lost}")
    wide = [p for p, a in zip(paths, answers) if sorted(a) == members]
    return crates, warnings, wide, causes


def same_selector(repo, head):
    """Hold when the tree under test carries other selection rules than this checkout."""
    differ = []
    for name in SELECTOR_FILES:
        mine = git(repo, "hash-object", "--no-filters", "--", str(SCRIPTS / name)).strip()
        theirs = run(["git", "-C", repo, "rev-parse", "-q", "--verify", f"{head}:scripts/{name}"], repo).stdout.strip()
        if mine != theirs:
            differ.append(f"scripts/{name}")
    if differ:
        raise Doubt("the tree under test has other selector files than the gate: " + ", ".join(differ)
                    + "; run the gate from a checkout with the same files")


def reuse_source(repo, source, head, members):
    """What the selector says about the change since a commit whose results may be reused."""
    paths = sorted(git(repo, "diff", "--name-only", "--no-renames", "-z", source, head).split("\0")[:-1])
    return {"tree": git(repo, "rev-parse", f"{source}^{{tree}}").strip(), "changed_paths": paths,
            "crates": select(repo, source, head, [], members)[0]}


def crate_args(repo, paths):
    """Per crate the `-p` arguments of the selector's --cargo-args mode."""
    text = " ".join(call_selector(repo, "--cargo-args", "--files", "--", *paths)[0])
    found = {}
    for part in re.split(r"(?:^| )(?=-p )", text):
        if part.strip():
            found[part.split()[1]] = part.strip()
    return found


def sample(paths, limit=3):
    more = len(paths) - limit
    return ", ".join(paths[:limit]) + (f" and {more} more" if more > 0 else "")


def workspace(repo):
    # The selector's own metadata call would rewrite a lockfile that is out of date.
    locked = ["cargo", "metadata", "--locked", "--format-version", "1"]
    if run([*locked, "--offline"], repo).returncode != 0 and run(locked, repo).returncode != 0:
        raise Doubt("cargo metadata --locked failed: Cargo.lock is out of date or cannot be resolved")
    got = run(["cargo", "metadata", "--no-deps", "--format-version", "1", "--offline"], repo)
    if got.returncode != 0:
        raise Doubt("cargo metadata failed")
    data = json.loads(got.stdout)
    dirs = {str(Path(p["manifest_path"]).parent): p["name"] for p in data["packages"]}
    deps = [d for p in data["packages"] for d in p["dependencies"] if d.get("path")]
    root = data["workspace_root"]
    virtual = root not in dirs
    return {
        "dirs": {name: os.path.relpath(d, root) for d, name in dirs.items()},
        # `cargo fmt` at a virtual root formats every member; `--all` adds local
        # path dependencies. The two are equal when each of those is a member.
        "fmt_root_is_all": virtual and all(os.path.normpath(d["path"]) in dirs for d in deps),
        # No member depends on the GUI crate, so nothing can switch its features.
        "gui_is_leaf": GUI in dirs.values() and all(d["name"] != GUI for d in deps),
    }


def build_plan(repo, base, head, tier, proofs, sources=()):
    """Every field is a function of the two commits, the tier and the scripts here."""
    plan = {"schema": PLAN_SCHEMA, "tier": tier, "base": base, "head": head, "checks": [],
            "selector": {"script": "scripts/select-test-crates.sh",
                         "sha256": {f: file_sha(SCRIPTS / f) for f in (*SELECTOR_FILES, *GATE_FILES)}}}
    try:
        fill_plan(plan, Path(repo).resolve(), base, head, tier, proofs, sources)
    except (Doubt, OSError, ValueError, LookupError) as err:
        plan["impact"] = {"state": "unknown", "reason": str(err) or type(err).__name__}
        plan["checks"] = []
    plan["plan_id"] = digest(plan)
    return plan


def file_sha(path):
    try:
        return hashlib.sha256(path.read_bytes()).hexdigest()
    except OSError:
        return "absent"


def fill_plan(plan, repo, base, head, tier, proofs, sources):
    for name, sha in (("base", base), ("head", head), *(("reuse source", s) for s in sources)):
        if not SHA.fullmatch(sha):
            raise Doubt(f"{name} is not a full commit sha")
        git(repo, "cat-file", "-e", f"{sha}^{{commit}}")
    if run(["git", "-C", repo, "merge-base", "--is-ancestor", base, head], repo).returncode != 0:
        raise Doubt("base is not an ancestor of head; pass their merge base")

    def pristine():
        if run(["git", "-C", repo, "config", "--get", "diff.external"], repo).stdout.strip():
            raise Doubt("the repository config sets diff.external, which changes what the selector reads")
        if git(repo, "rev-parse", "HEAD").strip() != head:
            raise Doubt("the checkout is not at the head commit")
        # ls-files reads the committed .gitignore files only, so .git/info/exclude hides nothing.
        if git(repo, "status", "--porcelain") or git(
                repo, "ls-files", "--others", "--exclude-per-directory=.gitignore"):
            raise Doubt("the checkout is not clean")
        if re.search(r"^(?!H )", git(repo, "ls-files", "-v").rstrip("\n"), re.M):
            raise Doubt("the index hides files from git status (assume-unchanged or skip-worktree)")
    pristine()
    if Path(git(repo, "rev-parse", "--show-toplevel").strip()).resolve() != repo:
        raise Doubt("the repository path is not the top of a checkout")
    plan["tree"] = git(repo, "rev-parse", f"{head}^{{tree}}").strip()
    status = git(repo, "diff", "--name-status", "--no-renames", "-z", base, head).split("\0")[:-1]
    changes = sorted(zip(status[1::2], status[::2]))
    paths = [p for p, _ in changes]
    if any("\n" in p for p in paths):
        raise Doubt("a changed path holds a newline")
    plan["changed_paths"] = paths
    same_selector(repo, head)

    space = workspace(repo)
    members = sorted(space["dirs"])
    docs = run(["bash", SCRIPTS / "detect-docs-only.sh"], repo,
               "".join(f"{s}\t{p}\n" for p, s in changes))
    if docs.returncode != 0 or docs.stdout.strip() not in ("docs_only=true", "docs_only=false"):
        raise Doubt("detect-docs-only.sh gave no answer")
    # ci.yml exempts a docs-only pull request; a combined or full row has no exemption.
    docs_only = tier == "pr" and docs.stdout.strip() == "docs_only=true"
    # The cause of each selection matters only where the selection decides.
    probe = [] if tier == "full" or docs_only else paths
    crates, warnings, wide, causes = select(repo, base, head, probe, members)
    all_args = crate_args(repo, ["Cargo.toml"])
    selector = plan["selector"]
    selector.update({
        "range": f"{base}..{head}", "crates": crates, "warnings": warnings.splitlines()})
    plan["reuse_sources"] = {} if tier == "full" else {
        s: reuse_source(repo, s, head, members) for s in sorted({base, *sources})}
    relevant = run(["bash", SCRIPTS / "ci-crate-relevance.sh", GUI], repo, "\0".join(paths) + "\0")
    gui_runs = GUI in members and relevant.stdout.strip() != "false"
    if tier == "full":
        impact = ("wide", "the full tier tests the whole workspace in a fresh run", [])
    elif docs_only:
        impact = ("none", "docs-only change (scripts/detect-docs-only.sh): no crate tests, "
                  "and no cargo step required, DOC-98 section 4.2", [])
    elif sorted(crates) == members:
        why = f"the selector failed open: {warnings}" if warnings else (
            f"{len(wide)} changed path(s) select every crate" if wide
            else "the changed paths together select every crate")
        impact = ("wide", why, wide)
    elif crates:
        impact = ("selected", "changed crates, all their dependents and declared readers", [])
    else:
        impact = ("none", "the selector maps no changed path to a crate", [])
    plan["impact"] = {"state": impact[0], "reason": impact[1], "wide_paths": impact[2],
                      "docs_only": docs_only,
                      "selected_not_tested": crates if docs_only else []}

    text = git(repo, "show", f"{head}:{CI_YML}")
    jobs = ci_jobs(text)
    fmt = ci_job(jobs, "fmt", "cargo fmt --all --check")
    clippy_main = f"cargo clippy --workspace --all-targets --exclude {GUI} -- -D warnings"
    clippy = ci_job(jobs, "clippy", clippy_main)
    msrv_main = f"cargo check --workspace --exclude {GUI}"
    msrv = ci_job(jobs, "msrv", msrv_main)
    gui_clippy = f"cargo clippy -p {GUI} --all-targets -- -D warnings"
    gui_test = f"cargo test -p {GUI}"
    gui = ci_job(jobs, "code-gui", gui_clippy)
    tests = ci_job(jobs, "affected-test", multi=True)["toolchain"]
    if gui_test not in gui["commands"]:
        raise Doubt(f"ci.yml: job code-gui no longer runs `{gui_test}`")
    plan["inputs"] = {
        "lockfile_sha256": file_sha(repo / "Cargo.lock"),
        "toolchains": {"fmt": fmt["toolchain"], "clippy": clippy["toolchain"],
                       "msrv": msrv["toolchain"], "test": tests, GUI: gui["toolchain"]},
        "stable_minimum": clippy["toolchain"], "env": ENV,
        "stale_when": ["tested commit", "tested tree (holds Cargo.lock)", "command and its features",
                       "toolchain", "environment"],
    }

    def add(cid, kind, command, toolchain, scope, reason, required=True, accepts=(), **extra):
        plan["checks"].append({
            "id": cid, "kind": kind, "command": command, "toolchain": toolchain, "scope": scope,
            "reason": reason, "required": required, "env": {} if kind == "secret-scan" else ENV,
            "accepts": [dict(zip(("rule", "command", "toolchain"), a)) for a in accepts],
            "expects_tests": False, "commit": head, "tree": plan["tree"], "crate": None, **extra})

    every = "every tier requires it (DOC-98 section 1)"
    scan_why, owed = every, not docs_only
    if docs_only:
        every = "docs-only pull request: ci.yml skips this cargo step"
    add("fmt", "fmt", "cargo fmt --all --check", fmt["toolchain"], "workspace", every, owed,
        accepts=[("fmt-at-virtual-root", "cargo fmt --check", fmt["toolchain"])]
        if space["fmt_root_is_all"] else [])
    whole_clippy = "cargo clippy --workspace --all-targets -- -D warnings"
    add("clippy", "clippy", clippy_main, clippy["toolchain"], f"workspace without {GUI}", every, owed,
        accepts=[("wider-package-set", whole_clippy, clippy["toolchain"])])
    add("msrv", "msrv", msrv_main, msrv["toolchain"], f"workspace without {GUI}", every, owed,
        accepts=[("wider-package-set", "cargo check --workspace", msrv["toolchain"])])
    add("secret-scan", "secret-scan",
        f"gitleaks git --no-banner --redact --log-opts={base}..{head} .", "none",
        f"{base}..{head}", scan_why)
    note = every if docs_only else "ci.yml runs it for every change that is not docs-only"
    for kind, job, main in (("clippy", clippy, clippy_main), ("msrv", msrv, msrv_main)):
        for command in job["commands"]:
            if command != main:
                add(f"{kind}:{' '.join(command.split()[2:])}", kind, command, job["toolchain"],
                    "one crate", note, owed)

    chosen = members if tier == "full" else [] if docs_only else sorted({*crates, *([GUI] if gui_runs else [])})
    whole_test = "cargo test --workspace --no-fail-fast"
    if tier == "full":
        add("test:workspace", "test", f"cargo test --workspace --exclude {GUI} --no-fail-fast", tests,
            f"workspace without {GUI}", impact[1], expects_tests=True,
            accepts=[("wider-package-set", whole_test, tests)])
    for crate in chosen:
        why = impact[1] if tier == "full" else f"selected by {sample(causes[crate])}" if crate in causes \
            else "selected from the diff itself (added lines, deleted script or fail-open)"
        if crate == GUI:
            if crate not in crates and tier != "full":
                why = "ci.yml runs job code-gui: " + relevant.stderr.strip().split(f"{GUI} -> true ")[-1].strip("()")
            why += "; needs WebKit2GTK and a stub UI dist, see job code-gui"
            leaf = space["gui_is_leaf"]
            add(f"clippy:{GUI}", "clippy", gui_clippy, gui["toolchain"], crate, why, crate=crate,
                accepts=[("leaf-crate-in-workspace", whole_clippy, clippy["toolchain"])] if leaf else [])
            add(f"test:{GUI}", "test", gui_test, gui["toolchain"], crate, why, crate=crate, expects_tests=True,
                accepts=[("reports-every-failure", f"{gui_test} --no-fail-fast", gui["toolchain"])]
                + ([("leaf-crate-in-workspace", whole_test, tests)] if leaf and tier == "full" else []))
        elif tier != "full":
            if crate not in all_args:
                raise Doubt(f"the selector gives no cargo arguments for {crate}")
            has = run(["git", "-C", repo, "grep", "-qE", TEST_ATTR, head, "--",
                       f"{space['dirs'][crate]}/*.rs"], repo).returncode
            if has > 1:
                raise Doubt(f"cannot count the tests of {crate}")
            add(f"test:{crate}", "test", f"cargo test {all_args[crate]} --no-fail-fast", tests, crate,
                why, crate=crate, expects_tests=has == 0)
    if COMMON in chosen:
        add(f"test:{COMMON}:lanes", "test", LANES, tests, COMMON,
            "ci.yml runs the coverage lanes when the crate is selected and in every full run",
            crate=COMMON, expects_tests=True)
    passes = sorted(set(re.findall(
        r"^ +(?:run: )?cargo nextest run --profile ci (-p (\S+) .*?--features ([\w,-]+).*?)(?: \|\| rc=\$\?)?$",
        text, re.M)))
    if not passes:
        raise Doubt("ci.yml: no feature pass found")
    for args, crate, features in passes:
        if crate in chosen:
            add(f"test:{crate}:{features}", "test", f"cargo test {args}", tests, crate,
                "ci.yml runs this feature pass when the crate is selected", crate=crate, expects_tests=True)
    for n, (red, test, command) in enumerate(proofs, 1):
        red = git(repo, "rev-parse", "--verify", f"{red}^{{commit}}").strip()
        red_tree = git(repo, "rev-parse", f"{red}^{{tree}}").strip()
        if red_tree == plan["tree"]:
            raise Doubt("the red commit of a proof has the tree of the head commit")
        why = "declared red-then-green proof"
        add(f"proof:{n}:red", "proof-red", command, tests, test, why, commit=red, tree=red_tree)
        add(f"proof:{n}:green", "proof-green", command, tests, test, why, expects_tests=True)
    plan["proofs_declared"] = len(proofs)
    ids = [c["id"] for c in plan["checks"]]
    if len(ids) != len(set(ids)):
        raise Doubt("two checks share one id")
    pristine()
