"""The verdict of the test gate, scripts/test_gate.py (#14204).

Why: a missing, stale or red result must never read as a pass (DOC-98 section 9).
What: matches each step of a results file to the checks of a plan and judges it.
Test: scripts/test_gate_selftest.sh
"""

import hashlib
import json
import re
from datetime import datetime
from pathlib import Path

from gate_common import PLAN_SCHEMA, SHA, Doubt, digest, parse_command, toolchain_ok, warnings_of

VERDICT_SCHEMA = "test-gate-verdict/1"
RESULTS_SCHEMA = re.compile(r"(^|-)row-results/[01](-[a-z]+)?$")
EXITS = {"pass": 0, "failed": 1, "missing": 3, "stale": 4, "unknown": 5}
# Crates whose tests scan the real tree (DOC-98 section 3).
SWEEPS = {"trusty-search": ("crates/",), "trusty-sld-lint": ("crates/", "docs/specs/")}
# Words of a scan report that contradict a PASS.
SCAN_RED = re.compile(r"\bfail|\berr(or)?\b|\bfatal\b|\bnot[ _]run\b|\bred\b|(?<!no )\bleaks found"
                      r"|\bexit(s|ed)?( code| status)?[ :=]+[1-9]|result=(?!ok\b)"
                      r"|\b[1-9]\d* (hits? on|leaks?)\b|\bnames [1-9]", re.I)
# Read before that search: the worktree path of the tool, and phrases that report zero failures.
SCAN_NEUTRAL = re.compile(r"^worktree \S+|(?<![\d.,])0 failed\b|\bno (errors?|failures?) found\b", re.M | re.I)
PRIORITY = ("unknown", "failed", "stale", "missing")


def need(step, key, kinds):
    value = step.get(key)
    if not isinstance(value, kinds) or isinstance(value, bool) and bool not in (
            kinds if isinstance(kinds, tuple) else (kinds,)) or value == "":
        raise Doubt(f"field {key} is absent or malformed")
    return value


def moment(step, key):
    try:
        return datetime.fromisoformat(need(step, key, str).replace("Z", "+00:00"))
    except ValueError:
        raise Doubt(f"field {key} is not a time")


def read_step(step):
    """Validate the fields every step owes and return the ones derived from them."""
    if not isinstance(step, dict):
        raise Doubt("a step is not an object")
    named, form = parse_command(need(step, "command", str))
    scan = step.get("kind") == "secret-scan"
    toolchain = None if scan and step.get("toolchain") is None else need(step, "toolchain", str)
    if named not in (None, toolchain):
        raise Doubt("the command and the toolchain field name two toolchains")
    need(step, "rc", int)
    for key in ("tested_commit", "tested_tree"):
        if not SHA.fullmatch(need(step, key, str)):
            raise Doubt(f"field {key} is not a full sha")
    if "merged_main" not in step:
        raise Doubt("field merged_main is absent")
    need(step, "env", dict)
    need(step, "log_out", str)
    for key in ("passed", "failed", "ignored"):
        if step.get(key) is not None and need(step, key, int) < 0:
            raise Doubt(f"field {key} is negative")
    if not all(isinstance(n, str) for n in need(step, "failing", list)):
        raise Doubt("field failing holds a non-name")
    crate_failures(step)
    start = moment(step, "start")
    # A scan report has only a start time; its duration is then unknown.
    end = start if scan and "end" in step and step["end"] is None else moment(step, "end")
    try:
        seconds = (end - start).total_seconds()
    except TypeError:
        raise Doubt("start and end differ in time zone form")
    if seconds < 0:
        raise Doubt("the step ends before it starts")
    fresh, source = need(step, "fresh", bool), step.get("reused_from")
    if fresh != (source is None):
        raise Doubt("fresh and reused_from disagree")
    if not fresh and not (isinstance(source, dict) and source.get("row") and source.get("log")):
        raise Doubt("reused_from names no source row and log path")
    return {"form": form, "seconds": None if step["end"] is None else seconds}


def covers(check, step, form):
    """The rule under which this step's command stands for the check, or None."""
    if check["kind"] == "secret-scan":
        return "scan-evidence" if step.get("kind") == "secret-scan" else None
    if parse_command(check["command"])[1] == form:
        return "same-command"
    for other in check["accepts"]:
        if parse_command(other["command"])[1] == form:
            return other["rule"]
    return None


def wanted_toolchain(check, rule):
    return next((a["toolchain"] for a in check["accepts"] if a["rule"] == rule), check["toolchain"])


def compared(plan, result):
    """The variables of a check or result that count, plus any listed one with a value that does.

    An empty CI is an unset CI: ci.yml clears it so the run matches a host. A
    `+toolchain` in the command outranks RUSTUP_TOOLCHAIN, as rustup does it.
    """
    env, listed = result["env"], plan["inputs"]["env_not_compared"]
    counts = {k: v for k, v in env.items() if k not in listed and (k, v) != ("CI", "")}
    if str(env.get("RUSTC_WRAPPER") or "sccache").split("/")[-1] != "sccache":
        counts["RUSTC_WRAPPER"] = env["RUSTC_WRAPPER"]
    named, ran = env.get("RUSTUP_TOOLCHAIN"), result["toolchain"]
    if named and not parse_command(result["command"])[0] and named != ran and not str(named).startswith(f"{ran}-"):
        counts["RUSTUP_TOOLCHAIN"] = named
    return counts


def stale_reason(plan, check, step, rule):
    """Why this result does not describe the planned commit, tree, toolchain and environment."""
    if not step["fresh"]:
        return stale_reuse(plan, check, step)
    if step["tested_tree"] != check["tree"]:
        merged = f" (merged with main {step['merged_main']})" if step["merged_main"] else ""
        return f"ran on another tree{merged}; plan that merge commit to use it"
    if step["tested_commit"] != check["commit"]:
        return "ran on another commit with the same tree"
    want = wanted_toolchain(check, rule)
    if check["kind"] != "secret-scan":
        if not toolchain_ok(want, plan["inputs"]["stable_minimum"], step["toolchain"]):
            return f"ran on toolchain {step['toolchain']}, the check needs {want}"
        if compared(plan, step) != compared(plan, check):
            return "ran with another environment"
    lock = step.get("lockfile_sha256")
    if lock is not None and lock != plan["inputs"]["lockfile_sha256"]:
        return "ran with another Cargo.lock"
    return None


def stale_reuse(plan, check, step):
    """Check the evidence of DOC-98 section 3. The caller decided the reuse; this only refuses."""
    if plan["tier"] == "full":
        return "the full tier accepts no reused result"
    crate, source = check["crate"], step["reused_from"]
    if check["kind"] != "test" or not crate:
        return "DOC-98 section 3 allows reuse of crate test results only"
    if step.get("tree") != plan["tree"] or step.get("commit") != plan["head"]:
        return "the reuse was decided for another commit"
    for key, kind in (("commit", str), ("tree", str), ("command", str), ("toolchain", str), ("env", dict),
                      ("host", str), ("rc", int), ("passed", int), ("failed", int), ("failing", list),
                      ("verdict", str), ("fresh", bool), ("selector", dict), ("changed_paths", list)):
        need(source, key, kind)
    if "merged_main" not in source or "reused_from" not in source:
        raise Doubt("the reuse evidence does not say whether the source was merged or itself reused")
    if source["merged_main"] is not None or step["merged_main"] is not None:
        return "the source ran merged with a newer main"
    if not source["fresh"] or source["reused_from"] is not None:
        return "the source result is itself reused"
    if source["rc"] != 0 or source["failed"] != 0 or source["passed"] < 1 or source["failing"] \
            or source["verdict"] != "GREEN" or any(source[k] != step.get(k) for k in ("rc", "passed", "failed")):
        return "the source result is not a complete pass, or its counts differ from the step"
    if parse_command(source["command"])[1] != parse_command(step["command"])[1]:
        return "the source ran another command"
    if source["toolchain"] != step["toolchain"] or not toolchain_ok(
            check["toolchain"], plan["inputs"]["stable_minimum"], source["toolchain"]):
        return "the source ran another toolchain"
    if not compared(plan, source) == compared(plan, step) == compared(plan, check) or source["host"] != step.get("host"):
        return "the source ran on another host or environment"
    return reuse_scope(plan, crate, step, source)


def reuse_scope(plan, crate, step, source):
    """Compare the evidence with what the plan computed for the source commit itself."""
    known = plan["reuse_sources"].get(source["commit"])
    if known is None:
        return "the plan does not know the source commit; plan with --reuse-from"
    if source["tree"] != known["tree"]:
        return "the source tree is not the tree of its commit"
    if (step["tested_commit"], step["tested_tree"]) != (source["commit"], source["tree"]):
        return "tested_commit and tested_tree do not name the source run"
    asked = source["selector"]
    if asked.get("range") != f"{source['commit']}..{plan['head']}" or asked.get("rc") != 0 \
            or not isinstance(asked.get("stderr"), str) or warnings_of(asked["stderr"]) or not isinstance(asked.get("crates"), list):
        raise Doubt("the selector evidence of a reused result is incomplete")
    if sorted(asked["crates"]) != sorted(known["crates"]) or sorted(source["changed_paths"]) != known["changed_paths"]:
        return "the evidence contradicts the plan's own selector or changed paths"
    if not known["changed_paths"]:
        return "no changed path between the source and the head, so the selector gives no answer"
    if crate in known["crates"]:
        return "the selector lists the crate for the change since the source"
    dirs = SWEEPS.get(crate, ())
    if any(p.startswith(dirs) and not p.startswith(f"crates/{crate}/") for p in known["changed_paths"]):
        return "the tests of this crate read sources that changed since the source"
    return None


def crate_failures(step):
    """Crates that a step's own `per_crate` counts report as failing."""
    counts = step.get("per_crate") or {}
    if not isinstance(counts, dict) or not all(isinstance(c, dict) for c in counts.values()):
        raise Doubt("field per_crate is malformed")
    return sorted(name for name, c in counts.items() if c.get("failed") != 0 or c.get("failing"))


def is_red(step):
    return bool(step["rc"] != 0 or step.get("failed") or step["failing"] or crate_failures(step)
                or step.get("verdict") not in (None, "GREEN"))


def judge(check, step, base_dir, rule):
    """State of one result that describes the planned inputs."""
    passed, failed = step.get("passed"), step.get("failed")
    if check["kind"] == "proof-red":
        named = any(n == check["scope"] or n.endswith("::" + check["scope"]) for n in step["failing"])
        return ("pass", "the test failed before the fix") if step["rc"] != 0 and named else (
            "failed", "the named test did not fail on the red commit")
    if is_red(step):
        return "failed", f"exit {step['rc']}, {failed} failed, {len(crate_failures(step))} crate(s) with failures"
    if check["kind"] == "secret-scan":
        return secret_evidence(check, step, base_dir)
    if check["kind"] in ("test", "proof-green"):
        if passed is None or failed is None or step.get("ignored") is None:
            raise Doubt("a test result carries no counts")
        if check["expects_tests"] and passed == 0:
            return "failed", "no test ran where tests are expected"
    if rule == "leaf-crate-in-workspace" and check["kind"] == "test":
        part = (step.get("per_crate") or {}).get(check["crate"])
        if not isinstance(part, dict) or not part.get("passed") or part.get("failed") != 0:
            return "missing", "the workspace run reports no passing tests of this crate"
    return "pass", ""


def secret_evidence(check, step, base_dir):
    """Judge the scan's own report: right file, right range, and it says PASS."""
    base, head = check["scope"].split("..")
    try:
        data = (base_dir / step["log_out"]).read_bytes()
    except OSError:
        return "missing", "the evidence file of the secret scan cannot be read"
    if step.get("sha256") != hashlib.sha256(data).hexdigest():
        return "missing", "the evidence file does not have the sha256 the step names"
    return scan_text(data.decode("utf-8", "replace"), base, head, check["tree"])


def scan_text(text, base, head, tree):
    """One PASS, no word against it, and no other commit than the planned ones."""
    ranges = re.findall(r"^range: ([0-9a-f]{10,40})\.\.([0-9a-f]{40})\s*$", text, re.M)
    if len(ranges) != 1 or not base.startswith(ranges[0][0]) or ranges[0][1] != head:
        return "missing", "the evidence file does not name the planned base and head"
    for name, sha in (("base", base), ("head", head)):
        if any(not sha.startswith(got.lower()) for got in re.findall(
                rf"\b{name}\b(?: commit| sha)?[:=\s]+([0-9a-f]{{7,40}})\b", text, re.I)):
            return "failed", f"the evidence file names another {name} commit"
    if any(not (base.startswith(a) and head.startswith(b)) for a, b in re.findall(
            r"\b([0-9a-f]{7,40})\.{2,3}([0-9a-f]{7,40})\b", text)) or \
            set(re.findall(r"\b[0-9a-f]{40}\b", text)) - {base, head, tree}:
        return "failed", "the evidence file names another commit or range"
    results = re.findall(r"^[^\S\n]*result[^\S\n]*:[^\S\n]*(.*)$", text, re.M | re.I)
    if not results:
        return "missing", "the evidence file has no result line"
    if len(results) != 1 or not re.match(r"PASS\b", results[0]):
        return "failed", "the evidence file does not say PASS exactly once"
    against = SCAN_RED.search(SCAN_NEUTRAL.sub(" ", text))
    if against:
        return "failed", f"the evidence file contradicts its PASS: {against.group(0)!r}"
    passes = len(re.findall(r"^PASS:", text, re.M))
    if passes != 1:
        return ("failed" if passes else "missing"), f"the evidence file has {passes} `PASS:` lines of the tool, not one"
    return "pass", ""


def load(path, what):
    try:
        value = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError) as err:
        raise Doubt(f"the {what} file is unreadable: {type(err).__name__}")
    if not isinstance(value, dict):
        raise Doubt(f"the {what} file holds no object")
    return value


def check_plan(plan):
    if plan.get("schema") != PLAN_SCHEMA or plan.get("plan_id") != digest(plan):
        raise Doubt("the plan has another schema or was changed after it was written")
    if plan["impact"]["state"] == "unknown":
        raise Doubt(f"the plan could not decide the impact: {plan['impact']['reason']}")
    exempt = plan["tier"] == "pr" and plan["impact"]["docs_only"]
    owed = {"secret-scan"} | (set() if exempt else {"fmt", "clippy", "msrv"}) | ({"test:workspace"} if plan["tier"] == "full" else set())
    lacking = sorted(owed - {c["id"] for c in plan["checks"] if c["required"]})
    if lacking:
        raise Doubt(f"the plan omits required checks: {lacking}")


def build_verdict(plan_path, results_path):
    verdict = {"schema": VERDICT_SCHEMA, "checks": [], "extra_steps": []}
    try:
        plan = load(plan_path, "plan")
        check_plan(plan)
        verdict.update({k: plan[k] for k in ("plan_id", "tier", "base", "head", "tree", "impact", "proofs_declared")})
        rows = load(results_path, "results")
        steps = rows.get("steps")
        if not RESULTS_SCHEMA.search(str(rows.get("schema"))) or not isinstance(steps, list) or not steps:
            raise Doubt("the results file has another schema or no steps")
        fill_verdict(verdict, plan, rows, steps, Path(results_path).resolve().parent)
    except (Doubt, LookupError, TypeError, AttributeError) as err:
        verdict["state"], verdict["reason"] = "unknown", str(err) or type(err).__name__
    verdict["exit"] = EXITS[verdict["state"]]
    return verdict


def fill_verdict(verdict, plan, rows, steps, base_dir):
    read, used, bad = [], set(), []
    for n, step in enumerate(steps):
        name = step.get("step") if isinstance(step, dict) else None
        try:
            read.append((n, {"host": rows.get("host"), **step}, read_step(step)))
        except (Doubt, TypeError) as err:
            bad.append(f"step {name or n}: {err}")
    for check in plan["checks"]:
        found = []
        for n, step, facts in read:
            rule = covers(check, step, facts["form"])
            named = step.get("check") == check["id"]
            if named and is_red(step) and step["tested_tree"] == check["tree"] and check["kind"] != "proof-red":
                found.append((n, step, facts, "failed", "a red step on the planned tree names this check", rule))
            elif not rule and named:
                found.append((n, step, facts, "stale", "ran another command or other features", None))
            elif rule:
                try:
                    why = stale_reason(plan, check, step, rule)
                    state, why = ("stale", why) if why else judge(check, step, base_dir, rule)
                except Doubt as err:
                    state, why = "unknown", str(err)
                found.append((n, step, facts, state, why, rule))
        # Every result on the planned inputs counts, and the worst one decides. One
        # that does not count for this check is an extra step next to them, for
        # example a second toolchain.
        live = [f for f in found if f[3] not in ("stale", "missing")] or found
        order = {s: i for i, s in enumerate((*PRIORITY, "pass"))}
        best = min(live, key=lambda f: order[f[3]], default=None)
        used.update(f[0] for f in live)
        entry = {k: check[k] for k in ("id", "kind", "required", "scope", "reason", "command")}
        entry["state"], entry["why"] = (best[3], best[4]) if best else ("missing", "no result")
        if best:
            step, facts = best[1], best[2]
            entry.update({"accepted_by": best[5], "source": "fresh" if step["fresh"] else "reused",
                          "source_row": None if step["fresh"] else step["reused_from"]["row"],
                          "step": step.get("step"), "toolchain": step["toolchain"], "start": step["start"],
                          "end": step["end"], "seconds": facts["seconds"], "exit_code": step["rc"],
                          "build_s": step.get("build_s"), "test_run_s": step.get("test_run_s"),
                          "passed": step.get("passed"), "failed": step.get("failed"),
                          "ignored": step.get("ignored"), "failing": step["failing"], "log": step["log_out"]})
        elif check["kind"] == "test" and any(
                f["form"][:2] == ("cargo", "test") and ("--workspace", "") in f["form"][2] for _, _, f in read):
            entry["why"] = "a workspace test run is not accepted: it unifies features across crates"
        verdict["checks"].append(entry)
    verdict["extra_steps"] = [
        {"step": s.get("step"), "command": s["command"], "toolchain": s["toolchain"], "exit_code": s["rc"],
         "seconds": f["seconds"], "failing": s["failing"],
         "red": is_red(s)}
        for n, s, f in read if n not in used]
    # An optional check may be absent or stale, never red or unreadable.
    deciding = [c for c in verdict["checks"] if c["required"] or c["state"] in ("failed", "unknown")]
    notes = bad + [f"{c['id']}: {c['state']}" for c in deciding if c["state"] != "pass"]
    states = [c["state"] for c in deciding] + ["unknown"] * bool(bad)
    if rows.get("verdict") not in (None, "GREEN") and not any(is_red(s) for _, s, _ in read):
        notes.append(f"the row says {rows['verdict']} and none of its steps does")
        states.append("failed")
    verdict["state"] = next((s for s in PRIORITY if s in states), "pass")
    verdict["reason"] = ", ".join(notes)
    verdict["seconds_fresh"] = sum(f["seconds"] or 0 for n, s, f in read if n in used and s["fresh"])
    verdict["seconds_reused"] = sum(f["seconds"] or 0 for n, s, f in read if n in used and not s["fresh"])
