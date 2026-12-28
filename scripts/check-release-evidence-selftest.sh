#!/usr/bin/env bash
#
# check-release-evidence-selftest.sh — fixtures for check-release-evidence.sh,
# and the wiring of release.yml and content-release.yml around it (#14243).
#
# Why: both workflows run only at a real release, so a hole in the stop would be
#   seen first as a published version without evidence.
# What: part 1 runs the script in a real git checkout with a local origin and a
#   stub `gh` that serves canned API bodies: green, absent, red, pending, for
#   another commit, API error, bad JSON, missing gh, cap hit, dry run and every
#   tag state. Part 2 parses both workflows and asserts that no building or
#   publishing job can run unless the evidence job succeeded. Part 3 breaks each
#   wiring rule in a copy and requires part 2 to go red.
# Usage: bash scripts/check-release-evidence-selftest.sh [--workflows <dir>]
#   --workflows judges another checkout's workflows, which shows part 2 failing
#   on the files before #14243.
# Test: this IS the test; ci.yml's `check8-decision` job runs it.
# Needs: git, python3, ruby (its YAML parser; both CI images and macOS have it).

set -uo pipefail

SCRIPTS="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORKFLOWS="${SCRIPTS}/../.github/workflows"
if [ "${1:-}" = "--workflows" ]; then WORKFLOWS="$2"; fi
WORK="$(mktemp -d "${TMPDIR:-/tmp}/release-evidence-selftest.XXXXXX")"
trap 'rm -rf "${WORK}"' EXIT

FAILURES=0
CASES=0
ok() { CASES=$((CASES + 1)); printf '  ok   %s\n' "$1"; }
bad() {
  CASES=$((CASES + 1))
  FAILURES=$((FAILURES + 1))
  printf '  FAIL %s\n' "$1"
  printf '%s\n' "$2" | sed 's/^/         /'
}

# --- part 1: the script ------------------------------------------------------
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
R="${WORK}/repo"
git init -q --bare "${WORK}/origin.git"
git init -q "$R"
git -C "$R" remote add origin "${WORK}/origin.git"
git -C "$R" commit -q --allow-empty -m one
OTHER="$(git -C "$R" rev-parse HEAD)"
git -C "$R" commit -q --allow-empty -m two
HEAD_SHA="$(git -C "$R" rev-parse HEAD)"
git -C "$R" tag demo-v1.0.0
git -C "$R" tag -a -m x demo-v1.0.1
git -C "$R" tag demo-v0.9.0 "$OTHER"
git -C "$R" tag -a -m x demo-v0.9.1 "$OTHER"
git -C "$R" push -q origin --tags

mkdir -p "${WORK}/bin"
cat > "${WORK}/bin/gh" <<'STUB'
#!/usr/bin/env bash
# Stub `gh api repos/<o>/<r>/<path>`: serves ${FIX}/<key>, else fails.
path="${2#repos/*/*/}"
case "$path" in
  actions/workflows/pre-publish.yml/runs\?head_sha=*) key=by-sha ;;
  actions/workflows/pre-publish.yml/runs\?*) key=recent ;;
  actions/runs/*/jobs*) key="${path#actions/runs/}"; key="jobs-${key%%/*}" ;;
  check-runs/*/annotations) key="${path#check-runs/}"; key="ann-${key%%/*}" ;;
  *) key=unknown ;;
esac
cat "${FIX}/${key}" 2>/dev/null || exit 1
STUB
chmod +x "${WORK}/bin/gh"

# run <id> <status> <conclusion JSON> — one run row, dated after any commit.
run() { printf '{"id":%s,"created_at":"2999-01-01T00:00:00Z","status":"%s","conclusion":%s,"html_url":"https://gh/run/%s"}' "$1" "$2" "$3" "$1"; }
list() { printf '{"workflow_runs":[%s]}' "$2" > "${FIX}/$1"; }
# gated <run-id> <sha> — that run's own report of the commit it gated.
gated() {
  printf '{"jobs":[{"id":%s1,"name":"Resolve target commit","conclusion":"success","run_attempt":1}]}' "$1" > "${FIX}/jobs-$1"
  printf '[{"title":"Pre-publish gate target","message":"Verified commit %s"}]' "$2" > "${FIX}/ann-${1}1"
}
new_case() { FIX="${WORK}/fix-$1"; mkdir -p "$FIX"; list by-sha ""; list recent ""; }

# expect <label> <exit> <text>... — every text must be in the output.
expect() {
  local label="$1" want="$2" out rc=0 text
  shift 2
  out="$(cd "$R" && PATH="${USE_PATH:-${WORK}/bin:${PATH}}" FIX="$FIX" TAG="${TAG-demo-v1.0.0}" \
    DRY_RUN="${DRY-false}" "${SCRIPTS}/check-release-evidence.sh" 2>&1)" || rc=$?
  if [ "$rc" -ne "$want" ]; then bad "${label}: exit ${rc}, wanted ${want}" "$out"; return; fi
  for text in "$@"; do
    case "$out" in *"$text"*) ;; *) bad "${label}: no '${text}'" "$out"; return ;; esac
  done
  ok "${label} (exit ${rc})"
}
STOP="Nothing is built or published."

echo "check-release-evidence.sh"
new_case green
list by-sha "$(run 1 completed '"success"')"; gated 1 "$HEAD_SHA"
expect "green run for this commit passes" 0 "has green pre-publish evidence" "$HEAD_SHA"
TAG=demo-v1.0.1 expect "an annotated tag is peeled to its commit" 0 "has green pre-publish evidence"
# The tag push starts its own run in the same second; it must not hide the green one.
list by-sha "$(run 2 in_progress null),$(run 1 completed '"success"')"; gated 2 "$HEAD_SHA"
expect "a pending second run does not hide the green one" 0 "has green pre-publish evidence"

echo "check-release-evidence.sh: the tag"
TAG=demo-v0.9.0 expect "tag at another commit" 1 "points to ${OTHER}, but this run builds ${HEAD_SHA}" "$STOP"
TAG=demo-v0.9.1 expect "annotated tag at another commit" 1 "points to ${OTHER}" "$STOP"
TAG=demo-v9.9.9 expect "tag that does not exist" 1 "does not exist on origin" "$HEAD_SHA" "$STOP"
TAG='' expect "no tag given" 1 "No release tag" "$STOP"
git -C "$R" remote set-url origin "${WORK}/absent.git"
expect "tag unreadable" 1 "cannot be read" "$HEAD_SHA" "$STOP"
git -C "$R" remote set-url origin "${WORK}/origin.git"

echo "check-release-evidence.sh: the evidence"
new_case absent
expect "no run at all" 1 "NO 'Pre-publish gate' run gated ${HEAD_SHA}" "Commit ${HEAD_SHA}" "$STOP"
new_case other
list by-sha "$(run 1 completed '"success"')"; gated 1 "$OTHER"
expect "green run for another commit" 1 "NO 'Pre-publish gate' run gated ${HEAD_SHA}" "$STOP"
new_case red
list by-sha "$(run 1 completed '"failure"')"; gated 1 "$HEAD_SHA"
expect "red run" 1 "completed/failure" "Commit ${HEAD_SHA}" "$STOP"
new_case pending
list by-sha "$(run 1 in_progress null)"; gated 1 "$HEAD_SHA"
expect "pending run fails, no wait" 1 "in_progress/<none>" "$STOP"

echo "check-release-evidence.sh: evidence cannot be read"
export PREFLIGHT_GATE_UNVERIFIED="any reason"
new_case api-error; rm "${FIX}/by-sha"
expect "run list API error" 1 "API could not be read" "waiver is not available yet" "Commit ${HEAD_SHA}" "$STOP"
new_case bad-json; echo '<html>' > "${FIX}/by-sha"
expect "run list is not JSON" 1 "API could not be read" "$STOP"
new_case no-jobs
list by-sha "$(run 1 completed '"success"')"
expect "job list API error" 1 "could not be read back" "$STOP"
new_case no-annotation
list by-sha "$(run 1 completed '"success"')"; gated 1 "$HEAD_SHA"; echo '{}' > "${FIX}/ann-11"
expect "the gated commit is unreadable" 1 "could not be read back" "$STOP"
new_case cap
rows=""
for i in $(seq 100 140); do rows="${rows:+${rows},}$(run "$i" completed '"success"')"; gated "$i" "$OTHER"; done
list recent "$rows"
expect "scan cap hit" 1 "40-run cap" "$STOP"
new_case no-gh
mkdir -p "${WORK}/nogh"
for tool in bash env dirname git awk python3 grep; do ln -s "$(command -v "$tool")" "${WORK}/nogh/${tool}"; done
USE_PATH="${WORK}/nogh" expect "gh is missing" 1 "'gh' CLI is not installed" "$STOP"
unset PREFLIGHT_GATE_UNVERIFIED

echo "check-release-evidence.sh: dry run"
new_case dry
DRY=true TAG=demo-v9.9.9 expect "a dry run needs no tag and no evidence" 0 "nothing is published"
DRY='' expect "an empty dry_run is a real release" 1 "$STOP"
DRY=yes expect "an unknown dry_run is a real release" 1 "$STOP"

# --- part 2: the wiring ------------------------------------------------------
cat > "${WORK}/wiring.py" <<'PY'
"""Judge release.json and content.json in argv[1]; print one line per broken rule."""
import json, pathlib, re, sys

root = pathlib.Path(sys.argv[1])
errors = []
# What makes a job a publishing job, whatever it is called.
PUBLISH = re.compile(r"action-gh-release|publish-prerelease\.sh publish|gh release (create|upload|edit)|git push|cargo publish")
STATUS = re.compile(r"\b(always|cancelled|failure|success)\s*\(")


def rule(good, text):
    if not good:
        errors.append(text)


def needs(job):
    n = job.get("needs", [])
    return [n] if isinstance(n, str) else n


def commands(step):
    """The action a step uses and its script without comment lines."""
    lines = [l for l in step.get("run", "").splitlines() if not l.lstrip().startswith("#")]
    return "\n".join([step.get("uses", ""), *lines])


def condition(job):
    return re.sub(r"^\$\{\{(.*)\}\}$", r"\1", " ".join(str(job.get("if", "")).split())).strip()


def requires_success(job, evidence):
    """`needs.<evidence>.result == 'success'` is one term of a pure && chain."""
    cond = condition(job)
    return "||" not in cond and f"needs.{evidence}.result == 'success'" in [t.strip() for t in cond.split("&&")]


def evidence_job(name, job, script, env, allowed_if):
    rule(condition(job) == allowed_if, f"{name}: job if is '{condition(job)}', not '{allowed_if}'")
    rule("continue-on-error" not in job, f"{name}: has continue-on-error")
    steps = job.get("steps", [])
    for s in steps:
        rule("if" not in s and "continue-on-error" not in s, f"{name}: a step has if or continue-on-error")
        rule("ref" not in s.get("with", {}), f"{name}: checks out another ref than the build")
    runs = [s for s in steps if "run" in s]
    rule(len(runs) == 1 and runs[0]["run"].strip() == script, f"{name}: does not run exactly {script}")
    for key, value in env.items():
        rule(runs and runs[0].get("env", {}).get(key) == value, f"{name}: {key} is not {value}")


def check(name, evidence, script, env, allowed_if, permissions, gated):
    jobs = json.loads((root / name).read_text())["jobs"]
    if evidence not in jobs:
        errors.append(f"{name}: no {evidence} job")
        jobs[evidence] = {}
    evidence_job(f"{name} {evidence}", jobs[evidence], script, env, allowed_if)
    rule(jobs[evidence].get("permissions") == permissions, f"{name} {evidence}: permissions are not {permissions}")
    publishing = [j for j, job in jobs.items() if any(PUBLISH.search(commands(s)) for s in job.get("steps", []))]
    rule(publishing, f"{name}: no publishing job found, so nothing was checked")
    for j in sorted(set(publishing) | set(gated)):
        if j not in jobs:
            errors.append(f"{name}: job {j} is gone; update this selftest")
            continue
        rule(evidence in needs(jobs[j]), f"{name} {j}: does not need {evidence}")
        # Without a status function GitHub adds success() over `needs`. With one,
        # or in a publishing job, the result must be named.
        if j in publishing or STATUS.search(condition(jobs[j])):
            rule(requires_success(jobs[j], evidence), f"{name} {j}: if does not require {evidence} success")
        for s in jobs[j].get("steps", []):
            own = "checkout" in s.get("uses", "") and "repository" not in s.get("with", {})
            rule(not (own and "ref" in s.get("with", {})), f"{name} {j}: checks out a ref the evidence did not cover")
    return jobs


jobs = check("release.json", "release-evidence", "./scripts/check-release-evidence.sh",
             {"TAG": "${{ needs.setup.outputs.tag }}", "DRY_RUN": "${{ needs.setup.outputs.dry_run }}",
              "GH_TOKEN": "${{ github.token }}"},
             "", {"contents": "read", "actions": "read", "checks": "read"},
             ["build", "publish-dry-run", "release", "homebrew-bump"])
for j in ("release", "homebrew-bump"):
    rule("needs.setup.outputs.dry_run != 'true'" in condition(jobs[j]).split(" && "), f"release.json {j}: a dry run publishes")

jobs = check("content.json", "evidence", "./scripts/check-ci-parity.sh",
             {"SHA": "${{ github.sha }}", "REQUIRE_WHOLE_RUN": "true", "GH_TOKEN": "${{ github.token }}"},
             "!inputs.dry_run", {"contents": "read", "actions": "read"}, ["release"])
rule("!inputs.dry_run" in condition(jobs["release"]).split(" && "), "content.json release: a dry run publishes")
rule("package" in needs(jobs["release"]), "content.json release: does not need package")
rule("if" not in jobs["package"] and "continue-on-error" not in jobs["package"], "content.json package: can be skipped")
for cmd in ("check_content.py tree", "check_content.py leaks"):
    hits = [s for s in jobs["package"]["steps"] if cmd in s.get("run", "")]
    rule(hits and all("if" not in s and "continue-on-error" not in s for s in hits), f"content.json package: no unconditional {cmd}")
print("\n".join(errors))
sys.exit(1 if errors else 0)
PY

# to_json <workflow dir> <out dir>
to_json() {
  mkdir -p "$2"
  ruby -ryaml -rjson -e 'puts JSON.generate(YAML.load(File.read(ARGV[0])))' "$1/release.yml" > "$2/release.json" \
    && ruby -ryaml -rjson -e 'puts JSON.generate(YAML.load(File.read(ARGV[0])))' "$1/content-release.yml" > "$2/content.json"
}

echo "workflow wiring"
if ! to_json "$WORKFLOWS" "${WORK}/wf"; then
  bad "the workflows cannot be parsed" "ruby is missing, or the YAML is not valid"
elif out="$(python3 "${WORK}/wiring.py" "${WORK}/wf" 2>&1)"; then
  ok "no building or publishing job runs without the evidence job's success"
else
  bad "a job can build or publish without evidence" "$out"
fi

# --- part 3: each rule must be able to fail ----------------------------------
# mutate <label> <expected text> <python statement over r and c>
mutate() {
  local out rc=0
  python3 - "${WORK}/wf" "${WORK}/mut" "$3" <<'PY' || { bad "$1: the mutation did not apply" ""; return; }
import json, os, sys
src, dst, code = sys.argv[1:4]
r, c = (json.load(open(f"{src}/{n}.json")) for n in ("release", "content"))
before = json.dumps([r, c])
exec(code, {"r": r["jobs"], "c": c["jobs"]})
assert json.dumps([r, c]) != before
os.makedirs(dst, exist_ok=True)
for n, d in (("release", r), ("content", c)):
    json.dump(d, open(f"{dst}/{n}.json", "w"))
PY
  out="$(python3 "${WORK}/wiring.py" "${WORK}/mut" 2>&1)" || rc=$?
  case "${rc}:${out}" in
    1:*"$2"*) ok "broken wiring is caught: $1" ;;
    *) bad "broken wiring is NOT caught: $1 (exit ${rc})" "$out" ;;
  esac
}
if [ "$FAILURES" -eq 0 ]; then
  echo "workflow wiring: mutations"
  for job in build publish-dry-run release homebrew-bump; do
    mutate "release.yml ${job} drops the need" "${job}: does not need release-evidence" "r['${job}']['needs'].remove('release-evidence')"
  done
  mutate "release drops the result term" "release: if does not require" "r['release']['if'] = r['release']['if'].replace(\"needs.release-evidence.result == 'success' &&\", '')"
  mutate "release adds an || branch" "release: if does not require" "r['release']['if'] += ' || always()'"
  mutate "build gains always()" "build: if does not require" "r['build']['if'] = 'always()'"
  mutate "the evidence job gains an if" "job if is" "r['release-evidence']['if'] = \"needs.setup.outputs.dry_run != 'true'\""
  mutate "the evidence job continues on error" "has continue-on-error" "r['release-evidence']['continue-on-error'] = True"
  mutate "the evidence step continues on error" "a step has if or continue-on-error" "r['release-evidence']['steps'][-1]['continue-on-error'] = True"
  mutate "the evidence job may write" "permissions are not" "r['release-evidence']['permissions']['contents'] = 'write'"
  mutate "the build checks out another ref" "checks out a ref" "[s for s in r['build']['steps'] if 'checkout' in s.get('uses', '')][0].setdefault('with', {})['ref'] = 'main'"
  mutate "a new publishing job has no evidence" "sneaky: does not need" "r['sneaky'] = {'steps': [{'run': 'gh release create x'}]}"
  mutate "content release drops the need" "release: does not need evidence" "c['release']['needs'] = ['package']"
  mutate "content release drops the result term" "release: if does not require" "c['release']['if'] = '!inputs.dry_run'"
  mutate "content evidence accepts a partial run" "REQUIRE_WHOLE_RUN is not true" "c['evidence']['steps'][-1]['env'].pop('REQUIRE_WHOLE_RUN')"
  mutate "content evidence reads another commit" "SHA is not" "c['evidence']['steps'][-1]['env']['SHA'] = 'x'"
  mutate "content leak gate is removed" "no unconditional check_content.py leaks" "c['package']['steps'] = [s for s in c['package']['steps'] if 'leaks' not in s.get('run', '')]"
  mutate "content tree gate is conditional" "no unconditional check_content.py tree" "[s for s in c['package']['steps'] if 'check_content.py tree' in s.get('run', '')][0]['if'] = 'false'"
fi

echo
if [ "$FAILURES" -gt 0 ]; then
  echo "check-release-evidence-selftest: ${FAILURES} of ${CASES} case(s) FAILED"
  exit 1
fi
echo "check-release-evidence-selftest: all ${CASES} cases passed"
