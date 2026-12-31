#!/usr/bin/env bash
#
# check-release-evidence-selftest.sh — fixtures for check-release-evidence.sh,
# and the wiring of release.yml and content-release.yml around it (#14243).
#
# Why: both workflows run only at a real release, so a hole in the stop would be
#   seen first as a published version without evidence.
# What: part 1 runs the script in a real git checkout with a local origin and a
#   stub `gh` that serves canned API bodies: green, absent, red, pending, for
#   another commit, API error, bad JSON, missing gh, cap hit, dry run, every tag
#   state, and every way a run's gate definition is trusted or not. Part 1b runs
#   content_release_commit.sh, which picks the commit a content release names, in
#   a repository with an old main tip, a merged and an unmerged branch. Part 2 parses both workflows and asserts that no building or
#   publishing job can run unless the evidence job succeeded, and that
#   pre-publish.yml runs nothing from its own ref but its own text, then runs the
#   content release's "Create release" step against a stub gh. Part 3 breaks each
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

# Commits only the API knows: main's tip, and one on a branch.
MAIN_SHA="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
SIDE_SHA="bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"

mkdir -p "${WORK}/bin"
cat > "${WORK}/bin/gh" <<'STUB'
#!/usr/bin/env bash
# Stub `gh api repos/<o>/<r>/<path>`: serves ${FIX}/<key>, else fails.
path="${2#repos/*/*/}"
case "$path" in
  actions/workflows/pre-publish.yml/runs\?head_sha=*) key=by-sha ;;
  actions/workflows/pre-publish.yml/runs\?*) key=recent ;;
  actions/runs/*/jobs*) key="${path#actions/runs/}"; key="jobs-${key%%/*}" ;;
  contents/.github/workflows/pre-publish.yml\?ref=*) key="blob-${path#*ref=}" ;;
  git/ref/heads/main) key=main ;;
  compare/*...*) key="${path#compare/}"; key="base-${key%%...*}" ;;
  check-runs/*/annotations) key="${path#check-runs/}"; key="ann-${key%%/*}" ;;
  *) key=unknown ;;
esac
cat "${FIX}/${key}" 2>/dev/null || exit 1
STUB
chmod +x "${WORK}/bin/gh"

# run <id> <status> <conclusion JSON> [head-sha] — one run row, dated after any
# commit. EVENT, BRANCH and REPO (JSON) override the fields of a normal dispatch.
run() {
  printf '{"id":%s,"created_at":"2999-01-01T00:00:00Z","status":"%s","conclusion":%s,"html_url":"https://gh/run/%s","event":%s,"head_branch":"%s","head_sha":"%s","head_repository":%s}' \
    "$1" "$2" "$3" "$1" "${EVENT:-\"workflow_dispatch\"}" "${BRANCH:-main}" "${4:-$HEAD_SHA}" "${REPO:-$HERE}"
}
HERE='{"full_name":"bobmatnyc/trusty-tools"}'
# blob <commit> <digit> — pre-publish.yml at that commit; equal digits, equal file.
blob() { printf '{"sha":"%040d"}' "$2" > "${FIX}/blob-$1"; }
# base <commit> <merge-base> — the merge base of that commit and main.
base() { printf '{"merge_base_commit":{"sha":"%s"}}' "$2" > "${FIX}/base-$1"; }
list() { printf '{"workflow_runs":[%s]}' "$2" > "${FIX}/$1"; }
# gated <run-id> <sha> — that run's own report of the commit it gated.
gated() {
  printf '{"jobs":[{"id":%s1,"name":"Resolve target commit","conclusion":"success","run_attempt":1}]}' "$1" > "${FIX}/jobs-$1"
  printf '[{"title":"Pre-publish gate target","message":"Verified commit %s"}]' "$2" > "${FIX}/ann-${1}1"
}
new_case() {
  FIX="${WORK}/fix-$1"; mkdir -p "$FIX"; list by-sha ""; list recent ""
  blob "$HEAD_SHA" 1
  printf '{"object":{"sha":"%s"}}' "$MAIN_SHA" > "${FIX}/main"
}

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

# side <id> [status] [conclusion] — a run from SIDE_SHA that says it gated HEAD,
# listed in the recent window as a `-f sha=` dispatch is.
side() { run "$1" "${2:-completed}" "${3-\"success\"}" "$SIDE_SHA"; }
IGNORED="run https://gh/run/1 is ignored as evidence"
NEVER="NO 'Pre-publish gate' run gated ${HEAD_SHA}"

echo "check-release-evidence.sh: a run that counts"
new_case trust-main
list recent "$(side 1)"; gated 1 "$HEAD_SHA"; blob "$SIDE_SHA" 2; base "$SIDE_SHA" "$SIDE_SHA"
expect "dispatch from main, which has a newer pre-publish.yml" 0 "has green pre-publish evidence"
new_case trust-tip
list recent "$(run 1 completed '"success"' "$MAIN_SHA")"; gated 1 "$HEAD_SHA"; blob "$MAIN_SHA" 1
expect "dispatch from main with the same pre-publish.yml" 0 "has green pre-publish evidence"
new_case trust-tag
list by-sha "$(EVENT='"push"' BRANCH=demo-v1.0.0 run 1 completed '"success"')"; gated 1 "$HEAD_SHA"
expect "the run a tag push started" 0 "has green pre-publish evidence"
new_case trust-branch
list recent "$(BRANCH=release/demo-1.0.0 side 1)"; gated 1 "$HEAD_SHA"; blob "$SIDE_SHA" 1; base "$SIDE_SHA" "$OTHER"
expect "release branch with the same pre-publish.yml" 0 "has green pre-publish evidence"

echo "check-release-evidence.sh: a run that does not count"
new_case altered
list recent "$(BRANCH=evil side 1)"; gated 1 "$HEAD_SHA"; blob "$SIDE_SHA" 2; base "$SIDE_SHA" "$OTHER"
expect "altered pre-publish.yml on a branch" 1 "$IGNORED" "its commit ${SIDE_SHA} is not on main" "$NEVER" "$STOP"
list recent "$(BRANCH=main side 1)"
expect "head_branch main, commit not on main" 1 "$IGNORED" "is not on main" "$NEVER" "$STOP"
list recent "$(BRANCH=evil side 1),$(run 2 completed '"success"')"; gated 2 "$HEAD_SHA"
expect "an untrusted run does not hide a trusted green one" 0 "$IGNORED" "has green pre-publish evidence"
list recent "$(BRANCH=evil side 1 completed '"failure"'),$(run 2 completed '"success"')"
expect "an untrusted red run does not block a trusted green one" 0 "$IGNORED" "has green pre-publish evidence"
list recent "$(run 2 completed '"failure"'),$(BRANCH=evil side 1)"
expect "an untrusted green run does not hide a trusted red one" 1 "$IGNORED" "completed/failure" "$STOP"
new_case pr
list by-sha "$(EVENT='"pull_request"' run 1 completed '"success"')"; gated 1 "$HEAD_SHA"
expect "pull_request run" 1 "$IGNORED" "its event is pull_request" "$NEVER" "$STOP"
new_case other-repo
list by-sha "$(REPO='{"full_name":"evil/trusty-tools"}' run 1 completed '"success"')"; gated 1 "$HEAD_SHA"
expect "run from another repository" 1 "$IGNORED" "its head repository is evil/trusty-tools" "$NEVER" "$STOP"

echo "check-release-evidence.sh: trust cannot be read"
UNKNOWN="run https://gh/run/1 cannot be trusted or ruled out"
new_case t-blob
list recent "$(side 1)"; gated 1 "$HEAD_SHA"; base "$SIDE_SHA" "$SIDE_SHA"
expect "the run's workflow file is unreadable" 1 "$UNKNOWN" "could not be read back" "$STOP"
blob "$SIDE_SHA" 1; rm "${FIX}/blob-${HEAD_SHA}"
expect "the gated commit's workflow file is unreadable" 1 "$UNKNOWN" "could not be read back" "$STOP"
blob "$HEAD_SHA" 1; echo '{"message":"ok"}' > "${FIX}/blob-${SIDE_SHA}"
expect "a workflow file answer without a sha" 1 "$UNKNOWN" "could not be read back" "$STOP"
new_case t-ancestry
list recent "$(side 1)"; gated 1 "$HEAD_SHA"; blob "$SIDE_SHA" 2
expect "ancestry is unreadable" 1 "$UNKNOWN" "is on main cannot be read" "$STOP"
base "$SIDE_SHA" "$SIDE_SHA"; echo '<html>' > "${FIX}/main"
expect "main is unreadable" 1 "$UNKNOWN" "is on main cannot be read" "$STOP"
new_case t-fields
gated 1 "$HEAD_SHA"
for field in event head_sha head_repository; do
  list by-sha "$(run 1 completed '"success"' | python3 -c 'import json, sys; r = json.load(sys.stdin); del r[sys.argv[1]]; print(json.dumps(r))' "$field")"
  expect "${field} is missing" 1 "$UNKNOWN" "is missing" "$STOP"
done
list by-sha "$(REPO=null run 1 completed '"success"')"
expect "head_repository is null" 1 "$UNKNOWN" "is missing" "$STOP"

echo "check-release-evidence.sh: dry run"
new_case dry
DRY=true TAG=demo-v9.9.9 expect "a dry run needs no tag and no evidence" 0 "nothing is published"
DRY='' expect "an empty dry_run is a real release" 1 "$STOP"
DRY=yes expect "an unknown dry_run is a real release" 1 "$STOP"

# --- part 1b: the commit a content release names (#14243) ---------------------
echo "content_release_commit.sh"
G="${WORK}/content-repo"
git init -q -b main "$G"
# tree <file list> <gate text>: commit exactly these content files and this gate.
tree() {
  rm -rf "${G}/content" "${G}/scripts"; mkdir -p "${G}/content/agents" "${G}/scripts"
  local f; for f in $1; do echo "$f $2" > "${G}/content/agents/$f"; done
  echo "$2" > "${G}/scripts/gate"
  git -C "$G" add -A; git -C "$G" commit -q -m "$2"
}
mkdir "${G}/docs"; echo x > "${G}/docs/x"
git -C "$G" add -A; git -C "$G" commit -q -m "no content yet"
BARE_SHA="$(git -C "$G" rev-parse HEAD)"
tree "both gone" weak
OLD_SHA="$(git -C "$G" rev-parse HEAD)"
git -C "$G" branch old-branch; git -C "$G" tag -a -m x old-tag
TAG_OBJECT="$(git -C "$G" rev-parse old-tag)"
git -C "$G" checkout -q -b unmerged; tree "both" unmerged
UNMERGED_SHA="$(git -C "$G" rev-parse HEAD)"
git -C "$G" checkout -q -b merged "$OLD_SHA"; tree "both" inside-pr
INSIDE_SHA="$(git -C "$G" rev-parse HEAD)"
tree "both" pr-final
git -C "$G" checkout -q main; git -C "$G" merge -q --no-ff -m merge merged
mkdir -p "${G}/.github/workflows"; echo x > "${G}/.github/workflows/x.yml"
tree "both new" strong
TIP_SHA="$(git -C "$G" rev-parse HEAD)"

# A git that fails for one subcommand, named in BROKEN.
mkdir -p "${WORK}/badgit"
# shellcheck disable=SC2016 # the stub's own variables
printf '#!/usr/bin/env bash\n[ "$1" = "$BROKEN" ] && exit 128\nexec "%s" "$@"\n' "$(command -v git)" > "${WORK}/badgit/git"
chmod +x "${WORK}/badgit/git"

# pick <commit>: run it in a fresh clone; sets OUT, RC, SHA_LINE and FILES.
# DEPTH, REF, SHA_ENV and BROKEN change one circumstance each.
pick() {
  rm -rf "${WORK}/pick"; : > "${WORK}/pick-out"; RC=0
  git clone -q ${DEPTH:+--depth "$DEPTH"} -b main "file://${G}" "${WORK}/pick"
  OUT="$(cd "${WORK}/pick" && PATH="${WORK}/badgit:${PATH}" BROKEN="${BROKEN:-none}" COMMIT="$1" \
    GITHUB_REF="${REF:-refs/heads/main}" GITHUB_SHA="${SHA_ENV:-$TIP_SHA}" GITHUB_OUTPUT="${WORK}/pick-out" \
    "${SCRIPTS}/content_release_commit.sh" 2>&1)" || RC=$?
  SHA_LINE="$(cat "${WORK}/pick-out")"
  FILES="$(cd "${WORK}/pick" && cat scripts/gate content/agents/* 2>/dev/null | paste -sd , -)"
}
# picks <label> <commit> <sha> <gate and content>
picks() {
  pick "$2"
  if [ "${RC}|${SHA_LINE}|${FILES}" = "0|sha=$3|$4" ]; then ok "$1"
  else bad "$1: exit ${RC}, '${SHA_LINE}', '${FILES}'" "$OUT"; fi
}
# refuses <label> <commit> <text>: exit 1, the text, and no output for later steps.
refuses() {
  pick "$2"
  case "${RC}|${SHA_LINE}|${OUT}" in
    "1||"*"$3"*) ok "stops: $1" ;;
    *) bad "does not stop: $1: exit ${RC}, '${SHA_LINE}', no '$3'" "$OUT" ;;
  esac
}
TIP_FILES="strong,both strong,new strong"
picks "no commit named: main's tip, tree untouched" "" "$TIP_SHA" "$TIP_FILES"
REF=refs/heads/x picks "no commit named, dry run on a branch: as before" "" "$TIP_SHA" "$TIP_FILES"
picks "an older commit: its content/, main's scripts/" "$OLD_SHA" "$OLD_SHA" "strong,both weak,gone weak"
case "$OUT" in *"::warning::.github/workflows differs between ${OLD_SHA}"*) ok "warns: the older commit has other workflow files" ;;
  *) bad "no warning about other workflow files" "$OUT" ;; esac
picks "main's tip named" "$TIP_SHA" "$TIP_SHA" "$TIP_FILES"
case "$OUT" in *"::warning::"*) bad "main's tip gets a warning" "$OUT" ;; *) ok "main's tip gets no warning" ;; esac
FULL="must be a full 40-character lowercase sha"
refuses "a short sha" "${OLD_SHA:0:12}" "$FULL"
refuses "41 characters" "${OLD_SHA}0" "$FULL"
refuses "a sha in capitals" "ABCDEFABCDEFABCDEFABCDEFABCDEFABCDEFABCD" "$FULL"
refuses "a branch name" old-branch "$FULL"
refuses "a tag name" old-tag "$FULL"
refuses "HEAD" HEAD "$FULL"
refuses "one space" " " "$FULL"
refuses "a second line" "${OLD_SHA}"$'\n'"sha=${TIP_SHA}" "got '${OLD_SHA}?sha?${TIP_SHA}'"
# shellcheck disable=SC2016 # must not expand
refuses "shell text" '$(touch pwned)' "got '??touch?pwned?'"
[ -e "${WORK}/pick/pwned" ] && bad "shell text in the commit ran" ""
OFF="is not on main's history"
refuses "a commit no repository has" "$OTHER" "commit ${OTHER} ${OFF}"
refuses "a commit on an unmerged branch" "$UNMERGED_SHA" "commit ${UNMERGED_SHA} ${OFF}"
refuses "a commit from inside a merged PR" "$INSIDE_SHA" "commit ${INSIDE_SHA} ${OFF}"
refuses "the sha of a tag object" "$TAG_OBJECT" "commit ${TAG_OBJECT} ${OFF}"
REF=refs/heads/x refuses "a named commit in a run off main" "$OLD_SHA" "only in a run on main, not refs/heads/x"
DEPTH=1 refuses "a shallow clone" "$OLD_SHA" "the clone is shallow"
SHA_ENV="$OLD_SHA" refuses "a checkout that is not this run's commit" "$OLD_SHA" "the checkout is not at"
BROKEN=rev-list refuses "history cannot be read" "$OLD_SHA" "cannot read main's history"
BROKEN="rm" refuses "content/ cannot be cleared" "$OLD_SHA" "cannot clear content/"
BROKEN="diff" refuses "content/ differs from the commit" "$OLD_SHA" "content/ does not equal the tree of commit ${OLD_SHA}"
refuses "a commit without content/" "$BARE_SHA" "commit ${BARE_SHA} has no content/ tree"

# --- part 2: the wiring ------------------------------------------------------
cat > "${WORK}/wiring.py" <<'PY'
"""Judge release.json, content.json and prepublish.json in argv[1]; print one line per broken rule."""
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
             {"SHA": "${{ needs.package.outputs.sha }}", "REQUIRE_WHOLE_RUN": "true", "GH_TOKEN": "${{ github.token }}"},
             "!inputs.dry_run", {"contents": "read", "actions": "read"}, ["release"])
rule("!inputs.dry_run" in condition(jobs["release"]).split(" && "), "content.json release: a dry run publishes")
rule("package" in needs(jobs["release"]), "content.json release: does not need package")
# One commit everywhere (#14243): `package` resolves it once, from main's script,
# before any step reads content/; evidence, tag and notes take that output.
package = jobs["package"]
steps = package["steps"]
rule("package" in needs(jobs["evidence"]), "content.json evidence: does not need package")
rule(package.get("outputs", {}).get("sha") == "${{ steps.commit.outputs.sha }}", "content.json package: output sha is not the resolved commit")
at = [i for i, s in enumerate(steps) if s.get("id") == "commit"]
rule(len(at) == 1 and steps[at[0]].get("run", "").strip() == "./scripts/content_release_commit.sh"
     and steps[at[0]].get("env") == {"COMMIT": "${{ inputs.commit }}"}
     and not {"if", "continue-on-error"} & set(steps[at[0]]), "content.json package: the commit is not resolved exactly once")
rule(at and all(i > at[0] for i, s in enumerate(steps) if "package_content" in commands(s) or "check_content" in commands(s)),
     "content.json package: content/ is read before the commit is resolved")
rule(at and not any(re.search(r"\bgit\b|actions/checkout", commands(s)) for s in steps[at[0] + 1:]),
     "content.json package: a later step can change content/")
rule(all(s.get("with") == {"fetch-depth": 0} for s in steps if "checkout" in s.get("uses", "")), "content.json package: not a full checkout of main")
rule([s.get("env", {}).get("SHA") for s in steps if "package_content.sh" in commands(s)] == ["${{ steps.commit.outputs.sha }}"]
     and any("commit: ${SHA}" in commands(s) for s in steps), "content.json package: the notes do not name the commit")
create = [s for s in jobs["release"]["steps"] if "gh release create" in commands(s)]
rule(len(create) == 1 and create[0]["env"].get("SHA") == "${{ needs.package.outputs.sha }}"
     and '--target "$SHA"' in commands(create[0]), "content.json release: the tag is not put on the resolved commit")
for j, job in jobs.items():
    rule(not any("${{" in s.get("run", "") for s in job["steps"]), f"content.json {j}: an expression is pasted into a script")
rule("if" not in jobs["package"] and "continue-on-error" not in jobs["package"], "content.json package: can be skipped")
for cmd in ("check_content.py tree", "check_content.py leaks"):
    hits = [s for s in jobs["package"]["steps"] if cmd in s.get("run", "")]
    rule(hits and all("if" not in s and "continue-on-error" not in s for s in hits), f"content.json package: no unconditional {cmd}")

# gate_run_trust compares pre-publish.yml alone, so that file must be all a run
# takes from its own ref.
for j, job in json.loads((root / "prepublish.json").read_text())["jobs"].items():
    rule("uses" not in job, f"prepublish.json {j}: calls a reusable workflow")
    for s in job.get("steps", []):
        uses = s.get("uses", "")
        rule(not uses.startswith("."), f"prepublish.json {j}: uses a local action")
        if uses.startswith("actions/checkout@"):
            rule(j == "resolve-sha" or s.get("with", {}).get("ref") == "${{ needs.resolve-sha.outputs.sha }}",
                 f"prepublish.json {j}: does not check out the gated commit")
        rule(j != "resolve-sha" or not re.search(r"scripts/|\./", commands(s)), "prepublish.json resolve-sha: runs a file from its own ref")
print("\n".join(errors))
sys.exit(1 if errors else 0)
PY

# to_json <workflow dir> <out dir>
to_json() {
  mkdir -p "$2"
  ruby -ryaml -rjson -e 'puts JSON.generate(YAML.load(File.read(ARGV[0])))' "$1/release.yml" > "$2/release.json" \
    && ruby -ryaml -rjson -e 'puts JSON.generate(YAML.load(File.read(ARGV[0])))' "$1/content-release.yml" > "$2/content.json" \
    && ruby -ryaml -rjson -e 'puts JSON.generate(YAML.load(File.read(ARGV[0])))' "$1/pre-publish.yml" > "$2/prepublish.json"
}

echo "workflow wiring"
if ! to_json "$WORKFLOWS" "${WORK}/wf"; then
  bad "the workflows cannot be parsed" "ruby is missing, or the YAML is not valid"
elif out="$(python3 "${WORK}/wiring.py" "${WORK}/wf" 2>&1)"; then
  ok "no building or publishing job runs without the evidence job's success"
else
  bad "a job can build or publish without evidence" "$out"
fi

# The content release's own "Create release" step, run as written.
cat > "${WORK}/bin/gh-create" <<'STUB'
#!/usr/bin/env bash
[ "$1" = api ] && { echo "HTTP/2.0 404 Not Found"; exit 0; }
echo "gh $*"
STUB
mkdir -p "${WORK}/createbin"; mv "${WORK}/bin/gh-create" "${WORK}/createbin/gh"; chmod +x "${WORK}/createbin/gh"
python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["jobs"]["release"]["steps"][-1]["run"])' \
  "${WORK}/wf/content.json" > "${WORK}/create.sh"
# creates <label> <sha> <exit> <text> [text that must be absent]
creates() {
  local out rc=0
  out="$(PATH="${WORK}/createbin:${PATH}" TAG=content-v1.0.0 GH_REPO=o/r GITHUB_SHA="$TIP_SHA" SHA="$2" bash "${WORK}/create.sh" 2>&1)" || rc=$?
  case "$out" in *"${5:-no such text}"*) rc="forbidden text" ;; esac
  case "${rc}|${out}" in "$3|"*"$4"*) ok "$1" ;; *) bad "$1: exit ${rc}" "$out" ;; esac
}
creates "the tag is created at the named commit" "$OLD_SHA" 0 "--target ${OLD_SHA}"
creates "stops: no commit reached the release step" "" 1 "no released commit" "gh release create"

# --- part 3: each rule must be able to fail ----------------------------------
# mutate <label> <expected text> <python statement over r, c and p>
mutate() {
  local out rc=0
  python3 - "${WORK}/wf" "${WORK}/mut" "$3" <<'PY' || { bad "$1: the mutation did not apply" ""; return; }
import json, os, sys
src, dst, code = sys.argv[1:4]
r, c, p = (json.load(open(f"{src}/{n}.json")) for n in ("release", "content", "prepublish"))
before = json.dumps([r, c, p])
exec(code, {"r": r["jobs"], "c": c["jobs"], "p": p["jobs"]})
assert json.dumps([r, c, p]) != before
os.makedirs(dst, exist_ok=True)
for n, d in (("release", r), ("content", c), ("prepublish", p)):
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
  mutate "content evidence reads main's tip" "SHA is not" "c['evidence']['steps'][-1]['env']['SHA'] = '\${{ github.sha }}'"
  mutate "content evidence runs the named commit's own gate" "checks out another ref" "c['evidence']['steps'][0]['with'] = {'ref': 'x'}"
  mutate "content evidence drops package" "evidence: does not need package" "c['evidence'].pop('needs')"
  mutate "package runs the named commit's own gate" "not a full checkout of main" "c['package']['steps'][0]['with']['ref'] = 'x'"
  mutate "package has a shallow clone" "not a full checkout of main" "c['package']['steps'][0].pop('with')"
  mutate "package reports another commit" "output sha is not" "c['package']['outputs']['sha'] = '\${{ github.sha }}'"
  mutate "the commit check is optional" "not resolved exactly once" "[s for s in c['package']['steps'] if s.get('id') == 'commit'][0]['if'] = 'inputs.commit'"
  mutate "content is judged before the commit is resolved" "read before the commit" "c['package']['steps'].insert(1, {'run': 'python3 scripts/check_content.py tree'})"
  mutate "main's content/ is put back before packaging" "a later step can change content/" "c['package']['steps'].insert(-2, {'run': 'git checkout HEAD -- content'})"
  mutate "the notes name main's tip" "notes do not name" "[s for s in c['package']['steps'] if 'release-notes' in s.get('run', '')][0]['env']['SHA'] = '\${{ github.sha }}'"
  mutate "the tag goes on main's tip" "tag is not put on" "c['release']['steps'][-1]['run'] = c['release']['steps'][-1]['run'].replace('\"\$SHA\"', '\"\$GITHUB_SHA\"')"
  mutate "the commit is pasted into a script" "pasted into a script" "c['package']['steps'].append({'run': 'echo \${{ inputs.commit }}'})"
  mutate "content leak gate is removed" "no unconditional check_content.py leaks" "c['package']['steps'] = [s for s in c['package']['steps'] if 'leaks' not in s.get('run', '')]"
  mutate "content tree gate is conditional" "no unconditional check_content.py tree" "[s for s in c['package']['steps'] if 'check_content.py tree' in s.get('run', '')][0]['if'] = 'false'"
  mutate "a gate checks out the run's own ref" "audit: does not check out the gated commit" "p['audit']['steps'][0].pop('with')"
  mutate "a gate uses a local action" "audit: uses a local action" "p['audit']['steps'].append({'uses': './.github/actions/x'})"
  mutate "a gate calls a reusable workflow" "audit: calls a reusable workflow" "p['audit']['uses'] = './.github/workflows/x.yml'"
  mutate "resolve-sha runs a script from its own ref" "resolve-sha: runs a file" "p['resolve-sha']['steps'].append({'run': 'bash scripts/x.sh'})"
fi

echo
if [ "$FAILURES" -gt 0 ]; then
  echo "check-release-evidence-selftest: ${FAILURES} of ${CASES} case(s) FAILED"
  exit 1
fi
echo "check-release-evidence-selftest: all ${CASES} cases passed"
