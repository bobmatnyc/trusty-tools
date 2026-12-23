#!/usr/bin/env bash
#
# publish-prerelease-selftest.sh — fixtures for the release job's publish steps
# in release.yml and for scripts/publish-prerelease.sh (#13797).
#
# Why: those steps run only on a real tag, and a wrong order there leaves an
#   immutable release without files. This runs them with no tag and no network.
# What: reads the `release` job's steps out of the workflow file and runs them in
#   order against a stub `gh` that keeps releases in a JSON file and, like
#   GitHub, refuses uploads to a published release and prints the error body of a
#   404 on stdout. The softprops step is imitated from its v2 source
#   (src/github.ts createRelease: draft = prerelease ? input_draft : true).
# Usage: bash scripts/publish-prerelease-selftest.sh [--workflow <path>]
#   --workflow runs the same cases against another release.yml, which shows that
#   they can fail: the file before #13797 fails every pre-release case but one.
# Test: this IS the test; ci.yml's `changes` job runs it.

set -euo pipefail
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORKFLOW="${REPO_ROOT}/.github/workflows/release.yml"
if [ "${1:-}" = "--workflow" ]; then WORKFLOW="$(cd "$(dirname "$2")" && pwd)/$(basename "$2")"; fi
WORK="$(mktemp -d "${TMPDIR:-/tmp}/publish-prerelease-selftest.XXXXXX")"
trap 'rm -rf "${WORK}"' EXIT
mkdir -p "${WORK}/bin"

cat > "${WORK}/bin/gh" <<'PY'
#!/usr/bin/env python3
"""Stub `gh api`: releases live in $FAKE_STATE; $FAKE_FAULT names one fault."""
import hashlib, json, os, re, subprocess, sys

args = sys.argv[1:]
assert args.pop(0) == "api", "stub knows only `gh api`"
method, body_file, include, slurp, paginate, jq, path = "GET", None, False, False, False, None, None
while args:
    a = args.pop(0)
    if a == "--method": method = args.pop(0)
    elif a == "--input": body_file = args.pop(0)
    elif a == "--header": args.pop(0)
    elif a == "--jq": jq = args.pop(0)
    elif a == "--include": include = True
    elif a == "--slurp": slurp = True
    elif a == "--paginate": paginate = True
    else: path = a

fault = os.environ.get("FAKE_FAULT", "")
db = json.load(open(os.environ["FAKE_STATE"]))
rels = db["releases"]
short = re.sub(r"^(https://uploads\.example/)?repos/o/r/", "", path)
db["log"].append(f"{method} {short}")


# Page 1 of the release list: other tags only, one published and one draft. The
# releases of the tag under test are on page 2, so they need --paginate.
OTHERS = [{"id": 1, "tag_name": "demo-v2.0.0-rc.1", "draft": False, "prerelease": True, "assets": []},
          {"id": 2, "tag_name": "demo-v2.0.0-rc.20", "draft": True, "prerelease": True, "assets": []}]


def answer(status, value, pages=None):
    json.dump(db, open(os.environ["FAKE_STATE"], "w"))
    text = value if isinstance(value, str) else json.dumps((pages or [value]) if slurp and status < 300 else value)
    # Like gh: --jq filters a success only; an error body is printed as it is.
    if jq and status < 300:
        text = subprocess.run(["jq", "-r", jq], input=text, text=True, stdout=subprocess.PIPE).stdout.rstrip("\n")
    print((f"HTTP/2.0 {status} X\r\nContent-Type: application/json\r\n\r\n" if include else "") + text)
    if status >= 300:
        print(f"gh: error (HTTP {status})", file=sys.stderr)
        sys.exit(1)
    sys.exit(0)


def by_id(n):
    return next((r for r in rels if r["id"] == int(n)), None)


m = None
if short.startswith("git/ref/tags/"):
    answer(404 if fault == "no-tag" else 200, {"ref": "x"})
if short.startswith("releases/tags/"):
    if fault == "lookup-500": answer(500, {"message": "Server Error"})
    if fault == "lookup-403": answer(403, {"message": "API rate limit exceeded"})
    if fault == "lookup-down": sys.exit("error connecting to api.github.com")
    if fault == "lookup-no-assets": answer(200, {"message": "ok"})
    if fault == "lookup-garbage": answer(200, "<html>")
    hit = next((r for r in rels if r["tag_name"] == short[14:] and not r["draft"]), None)
    answer(200, hit) if hit else answer(404, {"message": "Not Found", "status": "404"})
if short.startswith("releases?"):
    if fault == "list-500": answer(500, {"message": "Server Error"})
    answer(200, OTHERS, [OTHERS, rels] if paginate else [OTHERS])
if short == "releases" and method == "POST":
    if fault == "create-500": answer(500, {"message": "Server Error"})
    new = {**json.load(open(body_file)), "id": 100 + len(rels), "assets": []}
    new["upload_url"] = f"https://uploads.example/repos/o/r/releases/{new['id']}/assets{{?name,label}}"
    rels.append(new)
    answer(201, new)
m = re.fullmatch(r"releases/(\d+)/assets\?name=(.+)", short)
if m:
    rel, name = by_id(m[1]), m[2]
    if not rel["draft"]: answer(422, {"message": "Cannot upload assets to an immutable release."})
    if any(a["name"] == name for a in rel["assets"]): answer(422, {"message": "already_exists"})
    if fault == "upload-fails" and len(rel["assets"]) == 2: answer(502, {"message": "Bad Gateway"})
    data = open(body_file, "rb").read()
    asset = {"id": int(m[1]) * 100 + len(db["log"]), "name": name, "size": len(data),
             "digest": "sha256:" + hashlib.sha256(data).hexdigest(), "state": "uploaded"}
    if len(rel["assets"]) == 1:
        if fault == "upload-lost": answer(201, asset)
        if fault == "upload-short": asset["size"] -= 1
        if fault == "upload-starter": asset["state"] = "starter"
        if fault == "upload-corrupt": asset["digest"] = "sha256:0"
    rel["assets"].append(asset)
    answer(201, asset)
m = re.fullmatch(r"releases/(\d+)/assets\?per_page=100", short)
if m:
    if fault == "assets-500" and by_id(m[1])["assets"]: answer(500, {"message": "Server Error"})
    if fault == "assets-garbage" and by_id(m[1])["assets"]: answer(200, "<html>")
    answer(200, by_id(m[1])["assets"])
m = re.fullmatch(r"releases/assets/(\d+)", short)
if m and method == "DELETE":
    for r in rels: r["assets"] = [a for a in r["assets"] if a["id"] != int(m[1])]
    answer(204, "")
m = re.fullmatch(r"releases/(\d+)", short)
if m:
    rel = by_id(m[1])
    if method == "PATCH":
        if fault == "publish-500": answer(500, {"message": "Server Error"})
        rel.update(json.load(open(body_file)))
        if fault == "publish-timeout": answer(504, {"message": "Timeout"})
    answer(200, rel)
sys.exit(f"stub: unhandled {method} {path}")
PY
chmod +x "${WORK}/bin/gh"

cat > "${WORK}/run.py" <<'PY'
"""Run the release job's steps and judge the release state they leave."""
import glob, json, os, pathlib, re, shutil, subprocess, sys

workflow, root, work = sys.argv[1:4]
TARGETS = ["aarch64-apple-darwin", "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]


def load_steps():
    text = open(workflow).read()
    job = re.search(r"^  release:\n(.*?)^  homebrew-bump:", text, re.S | re.M)[1]
    steps = []
    for chunk in re.split(r"^      - ", job.split("\n    steps:\n", 1)[1], flags=re.M)[1:]:
        # 8 spaces: a step key. 10: a with/env key or a script line.
        step, key = {}, None
        for line in ("        " + chunk).split("\n"):
            head = re.match(r"        ([\w-]+): ?(.*)$", line)
            if head:
                key = head[1]
                step[key] = "" if head[2] in ("|", "") else head[2].split(" # ")[0]
            elif key and (line.startswith("          ") or not line.strip()):
                step[key] += line[10:] + "\n"
        steps.append(step)
    return steps


STEPS = load_steps()
SKIP = {"Checkout repository", "Download all build artifacts",
        "Generate release notes (CHANGELOG section)", "Prepend site link to release notes"}


def pairs(block):
    return dict(re.findall(r"^([\w-]+): (?!\|$)(.+)$", block or "", re.M))


def run_job(version, fault="", releases=(), mutate=None, previous=None, check_only=False):
    """Run the job once, or up to its first step that calls gh; return (exit, output, state, directory)."""
    box = pathlib.Path(work, "box")
    shutil.rmtree(box, ignore_errors=True)
    (box / "release-assets").mkdir(parents=True)
    os.symlink(os.path.join(root, "scripts"), box / "scripts")
    (box / "RELEASE_NOTES.md").write_text('notes "quoted"\nline 2\n')
    for t in TARGETS:
        for ext in ("tar.gz", "tar.gz.sha256"):
            (box / f"release-assets/demo-{version}-{t}.{ext}").write_text(f"{t} {ext} content\n")
    if mutate: mutate(box / "release-assets")
    state = box / "state.json"
    state.write_text(json.dumps({"releases": previous or list(releases), "log": []}))
    values = {
        "needs.setup.outputs.crate": "demo", "needs.setup.outputs.version": version,
        "needs.setup.outputs.tag": f"demo-v{version}", "github.repository": "o/r",
        "github.token": "fake-token",
        # The audit job's rule: only a missing required leg (the first two) fails it.
        "needs.release-completeness-audit.result": "success" if all(
            (box / f"release-assets/demo-{version}-{t}.tar.gz").exists() for t in TARGETS[:2]) else "failure",
        "needs.setup.outputs.matrix": json.dumps({"include": [
            {"crate": "demo", "version": version, "asset_suffix": t, "best_effort": t == TARGETS[2]} for t in TARGETS]}),
    }
    expand = lambda s: re.sub(r"\$\{\{ *(.+?) *\}\}", lambda m: values[m[1]], s)
    base = {**os.environ, "PATH": f"{work}/bin:{os.environ['PATH']}", "FAKE_STATE": str(state), "FAKE_FAULT": fault}
    out = ""

    def sh(argv, env=base):
        nonlocal out
        done = subprocess.run(argv, cwd=box, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        out += done.stdout
        return done

    def softprops(inputs):
        pre = expand(inputs["prerelease"]) == "true"
        payload = {"tag_name": expand(inputs["tag_name"]), "prerelease": pre,
                   "draft": inputs.get("draft") == "true" if pre else True}
        (box / "p.json").write_text(json.dumps(payload))
        made = sh(["gh", "api", "--method", "POST", "repos/o/r/releases", "--input", "p.json"])
        if made.returncode: return 1
        rid = json.loads(made.stdout)["id"]
        for f in sorted(glob.glob(str(box / "release-assets/*"))):
            url = f"https://uploads.example/repos/o/r/releases/{rid}/assets?name={os.path.basename(f)}"
            if sh(["gh", "api", "--method", "POST", url, "--input", f]).returncode: return 1
        if inputs.get("draft") == "true": return 0
        (box / "p.json").write_text('{"draft": false}')
        return sh(["gh", "api", "--method", "PATCH", f"repos/o/r/releases/{rid}", "--input", "p.json"]).returncode

    code = 0
    for step in STEPS:
        if step["name"] in SKIP: continue
        if "if" in step:
            terms = [re.fullmatch(r"(\S+) (==|!=) '(.*)'", t).groups() for t in step["if"].split(" && ")]
            if not all((values[left] == right) == (op == "==") for left, op, right in terms): continue
        out += f"--- {step['name']}\n"
        if "uses" in step:
            assert step["uses"].startswith("softprops/action-gh-release@"), step["uses"]
            code = softprops(pairs(step["with"]))
        else:
            output = box / "output"
            output.write_text("")
            env = {**base, "GITHUB_OUTPUT": str(output)}
            env.update({k: expand(v).strip('"') if k != "MATRIX" else expand(v) for k, v in pairs(step.get("env")).items()})
            code = sh(["bash", "-e", "-c", expand(step["run"])], env).returncode
            for k, v in re.findall(r"^(\w+)=(.*)$", output.read_text(), re.M):
                values[f"steps.{step.get('id')}.outputs.{k}"] = v
        if code or (check_only and "GH_TOKEN" in step.get("env", "")): break
    return code, out, json.loads(state.read_text())


failed = []


def case(name, ok, out, state):
    print(("ok   " if ok else "FAIL ") + name)
    if not ok:
        failed.append(name)
        rel = [{k: r.get(k) for k in ("id", "draft", "prerelease")} | {"files": len(r["assets"])} for r in state["releases"]]
        print("     releases left: " + json.dumps(rel))
        print("".join(f"     {l[:200]}\n" for l in out.splitlines()[-4:]), end="")


WRITES = ("POST", "PATCH", "DELETE")
RC = "2.0.0-rc.2"
quiet = lambda s: not [l for l in s["log"] if l.startswith(WRITES)]
whole = lambda r: len(r["assets"]) == 6 and all(a["state"] == "uploaded" for a in r["assets"])

code, out, st = run_job(RC, check_only=True)
case("check step: a 404 means no release yet, not a file count",
     code == 0 and "No published release" in out and "Not Found" not in out, out, st)
code, out, st = run_job(RC, "lookup-500", check_only=True)
case("check step: an API error fails the step", code != 0, out, st)

code, out, st = run_job(RC)
r = st["releases"]
case("a pre-release is published with all files, prerelease, not latest",
     code == 0 and len(r) == 1 and not r[0]["draft"] and r[0]["prerelease"] and whole(r[0])
     and r[0].get("make_latest") == "false" and r[0].get("body") == 'notes "quoted"\nline 2\n', out, st)
order = [l.split()[0] + (" file" if "assets?name" in l else "") for l in st["log"] if l.startswith(WRITES)]
case("the order is: create, 6 uploads, publish",
     code == 0 and order == ["POST"] + ["POST file"] * 6 + ["PATCH"], out, st)
case("no token in the output", "fake-token" not in out, out, st)

# Every one of these must end red with exactly one draft.
for fault in ("upload-fails", "upload-lost", "upload-short", "upload-starter", "upload-corrupt",
              "assets-500", "assets-garbage", "publish-500"):
    code, out, st = run_job(RC, fault)
    r = st["releases"]
    case(f"{fault}: red job, one draft", code != 0 and len(r) == 1 and r[0]["draft"], out, st)
    if len(r) == 1 and r[0]["draft"]:
        code, out, st = run_job(RC, previous=r)
        r2 = st["releases"]
        case(f"{fault}: the rerun completes the same release",
             code == 0 and [x["id"] for x in r2] == [r[0]["id"]] and not r2[0]["draft"] and whole(r2[0]), out, st)

code, out, st = run_job(RC, "publish-timeout")
case("a publish call that timed out but worked is green",
     code == 0 and not st["releases"][0]["draft"] and whole(st["releases"][0]), out, st)

# Every one of these must end red before any write.
release = lambda n, draft: {"id": n, "tag_name": f"demo-v{RC}", "draft": draft, "prerelease": True, "assets": [],
                            "upload_url": f"https://uploads.example/repos/o/r/releases/{n}/assets{{?name}}"}
darwin = f"demo-{RC}-{TARGETS[0]}.tar.gz"
arm = f"demo-{RC}-{TARGETS[2]}.tar.gz"
for name, kw, want in [
    ("the release lookup answers 500", dict(fault="lookup-500"), "HTTP '500'"),
    ("the file count is not a number", dict(fault="lookup-garbage"), "not a number"),
    ("the release list answers 500", dict(fault="list-500"), "Cannot list releases"),
    ("the tag does not exist", dict(fault="no-tag"), "cannot be read"),
    ("a release is published, 0 files", dict(releases=[release(5, False)]), "already published with 0 file"),
    ("a release is published, 1 file", dict(releases=[{**release(5, False), "assets": [{"id": 1, "name": darwin}]}]), "already published with 1 file"),
    ("two drafts exist", dict(releases=[release(5, True), release(6, True)]), "2 drafts exist"),
    ("a file outside the matrix was built", dict(mutate=lambda d: (d / "x.tar.gz").write_text("x")), "not in the build matrix: x.tar.gz"),
]:
    code, out, st = run_job(RC, **kw)
    case(f"{name}: red, nothing written", code != 0 and quiet(st) and want in out, out, st)

code, out, st = run_job(RC, releases=[{**release(5, True), "assets": [
    {"id": 1, "name": "foreign.txt", "size": 1, "digest": None, "state": "uploaded"}]}])
case("a foreign file in the draft: red, stays a draft",
     code != 0 and [x["draft"] for x in st["releases"]] == [True] and "unexpected file: foreign.txt" in out, out, st)

# A missing file: red, every missing name in the error, the built files in one
# draft, and a rerun with the file built completes that same draft.
drop = lambda *names: lambda d: [(d / n).unlink() for n in names]
every = [f"demo-{RC}-{t}.{ext}" for t in TARGETS for ext in ("tar.gz", "tar.gz.sha256")]
for name, gone in [
    ("a best-effort leg was not built", [arm, arm + ".sha256"]),
    ("a required leg was not built", [f"demo-{RC}-{TARGETS[1]}.tar.gz", f"demo-{RC}-{TARGETS[1]}.tar.gz.sha256"]),
    ("the macOS leg was not built", [darwin, darwin + ".sha256"]),
    ("only one checksum is missing", [arm + ".sha256"]),
    ("no leg was built", every),
]:
    code, out, st = run_job(RC, mutate=drop(*gone))
    r = st["releases"]
    error = next((l for l in out.splitlines() if l.startswith("::error::")), "")
    drafted = len(r) == 1 and r[0]["draft"] and sorted(a["name"] for a in r[0]["assets"]) == sorted(set(every) - set(gone))
    case(f"{name}: red, the built files are in one draft", code != 0 and drafted, out, st)
    case(f"{name}: the error names exactly the missing files and the rerun",
         [w for w in re.findall(r"demo-\S+?\.tar\.gz(?:\.sha256)?", error)] == sorted(gone)
         and "a rerun of the failed job continues from it" in error, out, st)
    if not drafted:
        case(f"{name}: the rerun completes the same draft (no draft to continue)", False, out, st)
        continue
    code, out, still = run_job(RC, previous=json.loads(json.dumps(r)), mutate=drop(*gone))
    case(f"{name}: a rerun that still misses it is red and keeps the same draft",
         code != 0 and [(x["id"], x["draft"]) for x in still["releases"]] == [(r[0]["id"], True)] and quiet(still), out, still)
    code, out, st = run_job(RC, previous=r)
    r2 = st["releases"]
    case(f"{name}: the rerun completes the same draft",
         code == 0 and [x["id"] for x in r2] == [r[0]["id"]] and not r2[0]["draft"] and whole(r2[0])
         and out.count("Already uploaded: ") == 6 - len(gone), out, st)

# The stable check, run as the workflow runs it.
stable = lambda files, immutable: {"id": 5, "tag_name": "demo-v2.0.0", "draft": False, "prerelease": False,
                                   "immutable": immutable, "assets": [{"id": n, "name": f"f{n}"} for n in range(files)]}
for fault, want in [("lookup-500", "HTTP '500'"), ("lookup-403", "HTTP '403'"), ("lookup-down", "HTTP 'none'"),
                    ("lookup-garbage", "file count is unknown"), ("lookup-no-assets", "file count is unknown")]:
    code, out, st = run_job("2.0.0", fault)
    case(f"stable, {fault}: red, nothing written, clear error",
         code != 0 and quiet(st) and "::error::" in out and want in out, out, st)
for name, rel, red, want in [
    ("404", [], False, "No existing release"),
    ("3 files", [stable(3, True)], False, "already has 3 asset(s)"),
    ("0 files, immutable", [stable(0, True)], True, "is IMMUTABLE"),
    ("0 files, not immutable", [stable(0, False)], False, "NOT immutable"),
]:
    code, out, st = run_job("2.0.0", releases=rel, check_only=True)
    case(f"stable, {name}: the check {'stops' if red else 'continues'}", (code != 0) == red and want in out, out, st)
for leg in TARGETS[:2]:
    code, out, st = run_job("2.0.0", mutate=drop(f"demo-2.0.0-{leg}.tar.gz"))
    case(f"stable, {leg} was not built: red, nothing written", code != 0 and quiet(st), out, st)

code, out, st = run_job("2.0.0")
r = st["releases"]
case("a stable version still uses the action's own draft-first path",
     code == 0 and len(r) == 1 and not r[0]["draft"] and not r[0]["prerelease"] and whole(r[0])
     and "--- Create / update GitHub Release and upload assets" in out and "pre-release" not in out, out, st)

# Concurrency (#13797): evaluate the groups of the workflow and of its release
# job for pairs of runs. GitHub lets one run per group proceed at a time.
def locks(ref, run_id, tag, dry="false", event="workflow_dispatch"):
    """Return [(group, may cancel)] that a run with these values takes."""
    values = {"github.ref": ref, "github.run_id": run_id, "needs.setup.outputs.tag": tag,
              "needs.setup.outputs.dry_run": dry,
              "github.event_name": event}
    text = open(workflow).read()
    job = re.search(r"^  release:\n(.*?)^    steps:", text, re.S | re.M)[1]
    found = []
    for body, pad in [(text, ""), (job, "    ")]:
        block = re.search(rf"^{pad}concurrency:\n((?:{pad}  .*\n)+)", body, re.M)
        if not block: continue
        keys = dict(re.findall(r"^ +([\w-]+): (.+)$", block[1], re.M))

        def value(m):
            code = re.sub(r"[a-z]\w*(?:\.\w+)+", lambda n: repr(values[n[0]]), m[1])
            return str(eval(code.replace("&&", " and ").replace("||", " or ")))
        found.append((re.sub(r"\$\{\{ *(.+?) *\}\}", value, keys["group"]),
                      keys.get("cancel-in-progress", "false") != "false"))
    return found


waits = lambda a, b: bool({l[0] for l in a} & {l[0] for l in b})
cancels = lambda later, running: any(l[1] and l[0] in {r[0] for r in running} for l in later)
TAG = f"demo-v{RC}"
pushed = locks(f"refs/tags/{TAG}", "1", TAG, event="push")
manual = locks("refs/heads/main", "2", TAG)
other = locks("refs/heads/main", "3", "other-v1.0.0")
dry = locks("refs/heads/main", "4", TAG, "true")
empty = locks("refs/heads/main", "5", "")
manual_at_tag = locks(f"refs/tags/{TAG}", "12", TAG)  # dispatched with the tag as its ref
for name, ok in [
    ("a tag push and a manual run for one tag share a group", waits(pushed, manual)),
    ("two manual runs for one tag from different refs share a group", waits(manual, locks("refs/heads/x", "6", TAG))),
    ("a second push of one tag cancels the older run", cancels(locks(f"refs/tags/{TAG}", "8", TAG, event="push"), pushed)),
    ("pushes of two tags neither cancel nor wait", not waits(pushed, locks("refs/tags/other-v1.0.0", "9", "other-v1.0.0", event="push"))),
    ("a tag push and a manual run never cancel each other, dry or not",
     not any(cancels(a, b) or cancels(b, a) for a in [pushed] for b in (manual, manual_at_tag, other, dry, empty))),
    ("manual runs never cancel each other, dry or not",
     not any(cancels(a, b) for a in (manual, other, dry, empty)
             for b in (locks("refs/heads/main", "10", TAG), locks("refs/heads/main", "11", TAG, "true")))),
    ("a run for another tag does not wait", not waits(manual, other)),
    ("a dry run and a publish do not wait for each other", not waits(manual, dry)),
    ("runs with an empty tag do not wait", not waits(empty, locks("refs/heads/main", "7", "")) and not waits(empty, manual)),
]:
    case(f"concurrency: {name}", ok, f"pushed={pushed}\nmanual={manual}\nother={other}\ndry={dry}\n", {"releases": []})

_, _, first = run_job(RC)
before = json.dumps(first["releases"])
code, out, st = run_job(RC, previous=first["releases"])
case("the run that waited finds the published release and stops",
     code != 0 and quiet(st) and json.dumps(st["releases"]) == before and "already published with 6 file(s)" in out, out, st)

print(f"publish-prerelease-selftest: {len(failed)} failed" if failed else "publish-prerelease-selftest: ok")
sys.exit(1 if failed else 0)
PY

python3 "${WORK}/run.py" "${WORKFLOW}" "${REPO_ROOT}" "${WORK}"
