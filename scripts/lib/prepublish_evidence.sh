# shellcheck shell=bash
#
# prepublish_evidence.sh — did a green `Pre-publish gate` run examine this exact
# commit? Sourced, never run.
#
# Why: a publish on a laptop and a publish from release.yml need the same
#   answer, so the decision lives once (#14243).
# What: prepublish_evidence <sha> returns 0 for a green run that gated <sha> and
#   whose gate definition is trusted (gate_run_trust).
#   Absent, red, pending, for another commit and unreadable all return 1.
#   Callers: preflight-publish.sh CHECK 8, check-release-evidence.sh.
# Test: scripts/preflight-check8-selftest.sh,
#   scripts/check-release-evidence-selftest.sh.
#
# Delegated to `gh` rather than curl because the Actions API needs
# authentication and `gh` already holds the credential CHECK 2 just validated.
#
# THE DEFECT THIS SHAPE EXISTS TO PREVENT (#5755). This check used to ask the
# Actions API for runs whose `head_sha` is HEAD. `head_sha` is the dispatched
# ref's tip AT DISPATCH TIME, which since #5741 is no longer the commit a run
# gated: the `sha` input tells `resolve-sha` to check out an older commit, and
# every other job follows it. Measured on run 31874835425 — `head_sha`
# 3f39b79f, commit actually examined 020c139d. Keying on `head_sha` is
# therefore wrong in BOTH directions at once. It credits HEAD with a green run
# that examined some other commit, and it hides the run that did examine HEAD
# because that run's `head_sha` is a later tip.
#
# The first direction is the one that ships a bad release, and it is the same
# class as CHECK 6: a green result attributed to a commit nobody looked at is
# how `tga-v2.17.0` went out mis-tagged with every gate green.
#
# WHAT IT ASKS INSTEAD. Every `resolve-sha` job emits
# `::notice title=Pre-publish gate target::Verified commit <sha>` carrying the
# commit it resolved and verified — on both of its arms, so every run is
# attributable. That notice is readable as a check-run annotation. So this
# check enumerates recent runs, asks each one which commit IT says it gated,
# and counts only the runs that answer HEAD.
#
# IT STILL FAILS CLOSED, and the failing states stay DIFFERENT FACTS reported
# differently. No run attributable to HEAD is [FAIL] "never ran". A run
# attributable to HEAD that concluded anything but success — including one
# still in progress — is [FAIL] "red gate". A run whose `resolve-sha` job
# SUCCEEDED but whose target could not be read is neither: it is the absence
# of an answer, and it routes to gate_unverified. A run whose `resolve-sha`
# job did not succeed gated no commit at all and is ignored outright rather
# than counted as evidence in either direction.
#
# THERE IS NO OVERRIDE (#14243). An unreadable state stops every caller.
GATE_REPO="bobmatnyc/trusty-tools"

# How far back to look, and how many runs to open. The window is anchored to
# HEAD's own commit date because a run cannot have gated a commit that did not
# yet exist; two days of slack covers clock skew and a release that sits over a
# weekend. The cap bounds the API cost — each candidate costs two calls — and
# binding it is reported, never silently swallowed.
GATE_SCAN_DAYS=2
GATE_SCAN_CAP=40

# The display name of the job that resolves and reports the gated commit. It is
# the `name:` in pre-publish.yml, because that is what the jobs API returns —
# the YAML key `resolve-sha` never appears there.
GATE_JOB_NAME="Resolve target commit"

# How many earlier attempts the #6113 walk below will open. A run rerun more
# than a handful of times does not happen, and an unbounded walk would let one
# pathological run spend the whole API budget. Binding the cap yields
# UNREADABLE, never a green.
GATE_ATTEMPT_SCAN_CAP=5

# ---------------------------------------------------------------------------
# gate_api <path> — one authenticated read of the Actions API under
# repos/${GATE_REPO}, printing the raw JSON body. Nonzero exit means the read
# failed and callers route that to UNREADABLE.
#
# Split out from its callers so preflight-check8-selftest.sh can put captured
# API bodies in its place. The attempt walk below is the part #6113 got wrong,
# and a partially-rerun run is not something a test can conjure against the
# live API on demand.
# ---------------------------------------------------------------------------
gate_api() {
  gh api "repos/${GATE_REPO}/$1" 2>/dev/null
}

# ---------------------------------------------------------------------------
# gate_pick_job — stdin: a jobs-API body. Prints "<id>|<conclusion>|<attempt>"
# for the first job named GATE_JOB_NAME.
#
# Exit 0 found, 1 this body has no such job, 3 the body could not be read as a
# jobs list. Three exits because they are three different facts: no job means
# the run never gated anything, an unreadable body means nothing is known, and
# collapsing the second into the first would report an API error as evidence.
# ---------------------------------------------------------------------------
gate_pick_job() {
  python3 -c '
import json, sys
name = sys.argv[1]
try:
    jobs = json.load(sys.stdin)["jobs"]
    if not isinstance(jobs, list):
        raise ValueError("jobs is not a list")
except Exception:
    sys.exit(3)
for j in jobs:
    if isinstance(j, dict) and j.get("name") == name:
        print("%s|%s|%s" % (j.get("id") or "", j.get("conclusion") or "", j.get("run_attempt") or 1))
        sys.exit(0)
sys.exit(1)
' "$GATE_JOB_NAME" 2>/dev/null
}

# ---------------------------------------------------------------------------
# gate_annotation_sha — stdin: a check-run annotations body. Prints the 40-hex
# commit the "Pre-publish gate target" notice names.
#
# Exit 0 printed, 1 this body carries no such notice, 3 unreadable. Exit 1 is
# the #6113 state: a job copy carried over by a partial rerun answers `[]`.
# ---------------------------------------------------------------------------
gate_annotation_sha() {
  python3 -c '
import json, re, sys
try:
    anns = json.load(sys.stdin)
    if not isinstance(anns, list):
        raise ValueError("annotations is not a list")
except Exception:
    sys.exit(3)
for a in anns:
    if isinstance(a, dict) and a.get("title") == "Pre-publish gate target":
        m = re.match(r"^Verified commit ([0-9a-fA-F]{40})$", (a.get("message") or "").strip())
        if m:
            print(m.group(1))
            sys.exit(0)
sys.exit(1)
' 2>/dev/null
}

# ---------------------------------------------------------------------------
# gate_attempt_target <run-id> <attempt> — which commit did ONE attempt of this
# run report gating? An empty <attempt> reads the run's default (latest)
# attempt, which is the only view the jobs API serves without an attempt path.
#
# Prints "<verdict>|<attempt-number>". <verdict> carries gate_run_target's
# vocabulary below; <attempt-number> is the `run_attempt` the jobs API reported
# for that job, and is empty when nothing could be read.
# ---------------------------------------------------------------------------
gate_attempt_target() {
  local run_id="$1" attempt="${2:-}" path body row job_id concl at sha prc=0

  if [ -n "$attempt" ]; then
    path="actions/runs/${run_id}/attempts/${attempt}/jobs?per_page=100"
  else
    path="actions/runs/${run_id}/jobs?per_page=100"
  fi

  body="$(gate_api "$path")" || { printf 'UNREADABLE|\n'; return 0; }

  row="$(printf '%s' "$body" | gate_pick_job)" || prc=$?
  case "$prc" in
    0) : ;;
    1) printf 'NOGATE|\n'; return 0 ;;
    *) printf 'UNREADABLE|\n'; return 0 ;;
  esac

  IFS='|' read -r job_id concl at <<< "$row"

  if [ "$concl" != "success" ] || [ -z "$job_id" ]; then
    printf 'NOGATE|%s\n' "$at"
    return 0
  fi

  body="$(gate_api "check-runs/${job_id}/annotations")" \
    || { printf 'UNREADABLE|%s\n' "$at"; return 0; }

  sha="$(printf '%s' "$body" | gate_annotation_sha)" \
    || { printf 'UNREADABLE|%s\n' "$at"; return 0; }

  if [ -z "$sha" ]; then printf 'UNREADABLE|%s\n' "$at"; return 0; fi
  printf '%s|%s\n' "$sha" "$at"
}

# ---------------------------------------------------------------------------
# gate_run_target <run-id> — which commit did this run ACTUALLY gate?
#
# Prints exactly one of:
#   <40-hex sha>  the run's own resolve-sha job reported this commit
#   NOGATE        the resolve-sha job is absent or did not succeed, so this run
#                 never got as far as choosing a commit. Not evidence.
#   UNREADABLE    resolve-sha SUCCEEDED but its target could not be read.
#                 An answer that could not be obtained, which is not a green one.
#
# IT READS EARLIER ATTEMPTS WHEN THE LATEST ONE ANSWERS NOTHING (#6113). After
# `gh run rerun <id> --failed`, the jobs API's default-attempt view returns a
# CARRIED-OVER COPY of every job that was not re-executed: a fresh job id,
# `conclusion: success`, and zero annotations. Measured on run 32355453111,
# publishing trusty-audit 0.7.0 — attempt-1 job 96383547325 carries
# "Verified commit e0dfd8d7b…", and its attempt-2 copy 96395891848 carries
# `[]`. The commit that run gated is recorded only on the earlier attempt, so
# this asks that attempt rather than reporting a genuinely green gate as
# unreadable.
#
# THE WALK STILL FAILS CLOSED, in both of its own directions. Nothing found
# across the scanned attempts stays UNREADABLE. Two attempts that name
# DIFFERENT commits also come back UNREADABLE: attempts of one run share its
# `sha` input and must resolve the same commit, so a disagreement means this is
# reading something other than what it thinks, and an answer that cannot be
# trusted is not a green one.
# ---------------------------------------------------------------------------
gate_run_target() {
  local run_id="$1" res verdict attempt seen a found="" conflict=0 scanned=0

  res="$(gate_attempt_target "$run_id" "")"
  verdict="${res%%|*}"
  attempt="${res#*|}"

  # A sha or NOGATE is this run's own answer, and the latest attempt is the one
  # entitled to give it. Only the absence of an answer reaches the walk.
  if [ "$verdict" != "UNREADABLE" ]; then printf '%s\n' "$verdict"; return 0; fi

  # No attempt number means the jobs list itself could not be read, so there is
  # no earlier attempt to address.
  case "$attempt" in
    ''|*[!0-9]*) printf 'UNREADABLE\n'; return 0 ;;
  esac

  a=$((attempt - 1))
  while [ "$a" -ge 1 ] && [ "$scanned" -lt "$GATE_ATTEMPT_SCAN_CAP" ]; do
    scanned=$((scanned + 1))
    res="$(gate_attempt_target "$run_id" "$a")"
    seen="${res%%|*}"
    a=$((a - 1))
    case "$seen" in
      NOGATE|UNREADABLE) continue ;;
    esac
    if [ -z "$found" ]; then
      found="$seen"
    elif [ "$found" != "$seen" ]; then
      conflict=1
    fi
  done

  if [ "$conflict" -ne 0 ] || [ -z "$found" ]; then printf 'UNREADABLE\n'; return 0; fi
  printf '%s\n' "$found"
}

# ---------------------------------------------------------------------------
# gate_decide <head-sha> <scan-was-capped> — turn the attributed-run table on
# stdin into a publish decision. Returns 0 to permit, 1 to stop.
#
# Separated from prepublish_evidence for the same reason semver_decide is:
# the decision is the part that was wrong, and exercising it against the real
# API needs a release-shaped history nobody can conjure on demand. Split out, it
# is driven over captured API output by scripts/preflight-check8-selftest.sh —
# including the verbatim run-31874835425 attribution this function exists
# because of.
#
# Input is one PIPE-separated line per candidate run:
#     <target>|<status>|<conclusion>|<html_url>
# where <target> is gate_run_target's output for that run.
#
# PIPE, NOT TAB, and this is load-free but not arbitrary: tab is IFS whitespace,
# so `read` collapses a RUN of tabs into one delimiter and an empty field
# silently vanishes. A queued or in-progress run has an empty `conclusion`, so
# with a tab delimiter its html_url shifted left into $concl and $url came back
# empty — measured on run 31878535281, which printed `in_progress/<the url>`.
# A non-whitespace delimiter preserves empty fields. No field can contain `|`:
# targets are hex or a keyword, statuses and conclusions are a fixed vocabulary,
# and a GitHub run URL has no pipe in it.
#
# THE INVARIANT: a [PASS] means a run said, in its own output, that it gated
# THIS commit — and no count of runs that merely mention it can substitute.
# ---------------------------------------------------------------------------
gate_decide() {
  local head="$1" capped="${2:-0}"
  local target status concl url
  local green=0 other=0 unreadable=0 attributed=0 matched=""

  # `|| [ -n "$target" ]` so a final row with no trailing newline is still
  # processed: read returns nonzero at EOF even when it filled the variables,
  # and silently dropping the last run would drop the newest one — the run the
  # operator just dispatched.
  while IFS='|' read -r target status concl url || [ -n "$target" ]; do
    [ -n "$target" ] || continue
    case "$target" in
      NOGATE) continue ;;
      UNREADABLE) unreadable=$((unreadable + 1)); continue ;;
    esac
    attributed=$((attributed + 1))
    [ "$target" = "$head" ] || continue
    matched="${matched}       ${status}/${concl:-<none>}  ${url}"$'\n'
    if [ "$status" = "completed" ] && [ "$concl" = "success" ]; then
      green=$((green + 1))
    else
      other=$((other + 1))
    fi
  done

  if [ "$green" -ge 1 ]; then
    echo "[PASS] prepublish-gate: ${green} green 'Pre-publish gate' run(s) gated ${head}." >&2
    echo "       Attributed by each run's own resolve-sha report, not by head_sha" >&2
    echo "       (#5755) — so a green run that examined a different commit cannot" >&2
    echo "       be counted here." >&2
    return 0
  fi

  if [ "$other" -ge 1 ]; then
    echo "[FAIL] prepublish-gate: 'Pre-publish gate' HAS run against ${head}, but NO" >&2
    echo "       run that gated it concluded 'success':" >&2
    printf '%s' "$matched" >&2
    echo "       Publishing over a red release gate is the CHECK 5 mistake in a new" >&2
    echo "       place: the gate ran, said no, and the upload happened anyway." >&2
    echo "       Fix what it found and re-run it. A still-running gate is not a" >&2
    echo "       green one — wait for it." >&2
    return 1
  fi

  if [ "$unreadable" -ge 1 ]; then
    gate_unverified "${unreadable} 'Pre-publish gate' run(s) had a target commit or a gate definition that could not be read back, so whether any of them gated ${head} is unknown"
    return $?
  fi

  if [ "$capped" != "0" ]; then
    gate_unverified "the scan stopped at its ${GATE_SCAN_CAP}-run cap before attributing every recent run, so 'no run gated ${head}' is a limit of the search, not a finding"
    return $?
  fi

  echo "[FAIL] prepublish-gate: NO 'Pre-publish gate' run gated ${head}." >&2
  echo "       ${attributed} recent run(s) were attributed to a commit; none named" >&2
  echo "       this one. The broken-link, cargo-audit, cargo-deny, ignored-test and" >&2
  echo "       contract gates have never executed against this tree. That is not the" >&2
  echo "       same as them passing, and this script will not treat it as such." >&2
  echo "       Remedy — dispatch it AT THIS COMMIT and wait for it:" >&2
  echo "         gh workflow run pre-publish.yml --ref <branch> -f sha=${head}" >&2
  echo "       The explicit -f sha is what pins the run to this commit even after" >&2
  echo "       main moves underneath it; without it the run gates whatever the ref" >&2
  echo "       tip happens to be when the job starts." >&2
  return 1
}

# ---------------------------------------------------------------------------
# gate_list_runs <query-prefix> [<max-pages>] — the pre-publish.yml runs
# matching the query, one
# "<id>|<created>|<status>|<conclusion>|<url>|<event>|<head_sha>|<head repo>"
# line each, newest first. <query-prefix> is empty or ends in `&`. A missing
# field is empty, and gate_run_trust stops on it.
#
# Reads up to <max-pages> pages (default GATE_LIST_PAGE_CAP), stopping at the
# first short page (#9626). A failed or unparseable page exits nonzero, and so
# does a full last page under the default — a partial list is not an answer.
# ---------------------------------------------------------------------------
GATE_LIST_PAGE_CAP=10
gate_list_runs() {
  local query="$1" max="${2:-}" page=1 body rows n
  while [ "$page" -le "${max:-$GATE_LIST_PAGE_CAP}" ]; do
    body="$(gate_api "actions/workflows/pre-publish.yml/runs?${query}per_page=100&page=${page}")" || return 1
    rows="$(printf '%s' "$body" | python3 -c '
import json, sys
try:
    runs = json.load(sys.stdin)["workflow_runs"]
    assert isinstance(runs, list)
except Exception:
    sys.exit(3)
for r in runs:
    print("|".join([str(r["id"]), r.get("created_at") or "", r.get("status") or "", r.get("conclusion") or "", r.get("html_url") or "",
        r.get("event") or "", r.get("head_sha") or "", (r.get("head_repository") or {}).get("full_name") or ""]))
' 2>/dev/null)" || return 1
    [ -z "$rows" ] || printf '%s\n' "$rows"
    n="$(printf '%s' "$rows" | grep -c '|' || true)"
    [ "$n" -ge 100 ] || return 0
    page=$((page + 1))
  done
  # An explicit page budget is the caller's own bound; the default one is not.
  [ -n "$max" ]
}

# ---------------------------------------------------------------------------
# gate_sha_at <path> <key>... — read one API path and print the 40-hex SHA at
# the nested key. Nonzero when the read fails or no such SHA is there.
# ---------------------------------------------------------------------------
gate_sha_at() {
  local body
  body="$(gate_api "$1")" || return 1
  shift
  printf '%s' "$body" | python3 -c '
import json, re, sys
try:
    value = json.load(sys.stdin)
    for key in sys.argv[1:]:
        value = value[key]
    assert re.fullmatch("[0-9a-f]{40}", value)
except Exception:
    sys.exit(3)
print(value)
' "$@" 2>/dev/null
}

# ---------------------------------------------------------------------------
# gate_run_trust <gated-sha> <event> <head-sha> <head-repo> — may this run count?
#
# Why: a branch can stub the gates in its own pre-publish.yml and gate a release
#   commit through the `sha` input; that run is green and proves nothing (#14243).
# What: prints TRUSTED, "UNTRUSTED|<reason>" or "UNREADABLE|<reason>". The event
#   must be push or workflow_dispatch and the head repository this one. GitHub
#   runs the workflow file of <head-sha>, so that file must be the same blob as
#   at the gated commit, or <head-sha> must be on main's history. Main is read
#   as refs/heads/main: a tag can carry the name `main` too.
#   The file is the whole definition: every job but resolve-sha checks out the
#   gated commit, and none uses a local action or a reusable workflow.
#   check-release-evidence-selftest.sh holds that.
# Test: scripts/check-release-evidence-selftest.sh.
# ---------------------------------------------------------------------------
GATE_WORKFLOW_PATH=".github/workflows/pre-publish.yml"
gate_run_trust() {
  local gated="$1" event="$2" head="$3" repo="$4" ran want main base
  if [ -z "$event" ] || [ -z "$repo" ] || ! [[ "$head" =~ ^[0-9a-f]{40}$ ]]; then
    printf 'UNREADABLE|its event, head commit or head repository is missing\n'; return 0
  fi
  case "$event" in
    push|workflow_dispatch) ;;
    *) printf 'UNTRUSTED|its event is %s, not push or workflow_dispatch\n' "$event"; return 0 ;;
  esac
  if [ "$repo" != "$GATE_REPO" ]; then
    printf 'UNTRUSTED|its head repository is %s, not %s\n' "$repo" "$GATE_REPO"; return 0
  fi

  if ! ran="$(gate_sha_at "contents/${GATE_WORKFLOW_PATH}?ref=${head}" sha)" \
    || ! want="$(gate_sha_at "contents/${GATE_WORKFLOW_PATH}?ref=${gated}" sha)"; then
    printf 'UNREADABLE|%s cannot be read at %s and %s\n' "$GATE_WORKFLOW_PATH" "$head" "$gated"; return 0
  fi
  if [ "$ran" = "$want" ]; then printf 'TRUSTED\n'; return 0; fi

  if ! main="$(gate_sha_at "git/ref/heads/main" object sha)" \
    || ! base="$(gate_sha_at "compare/${head}...${main}?per_page=1" merge_base_commit sha)"; then
    printf 'UNREADABLE|whether %s is on main cannot be read\n' "$head"; return 0
  fi
  if [ "$base" = "$head" ]; then printf 'TRUSTED\n'; return 0; fi
  printf 'UNTRUSTED|its commit %s is not on main, and its %s differs from the one at the gated commit\n' \
    "$head" "$GATE_WORKFLOW_PATH"
}

# ---------------------------------------------------------------------------
# gate_row <gated-sha> <id> <status> <conclusion> <url> <event> <head-sha> <repo>
# — this run's gate_decide row. Trust is asked only of a run that says it gated
# this commit. An untrusted run becomes NOGATE, so it neither passes nor blocks;
# a note on stderr names it and the reason.
# ---------------------------------------------------------------------------
gate_row() {
  local sha="$1" target trust
  target="$(gate_run_target "$2")"
  if [ "$target" = "$sha" ]; then
    trust="$(gate_run_trust "$sha" "$6" "$7" "$8")"
    case "$trust" in
      TRUSTED) ;;
      UNTRUSTED\|*)
        target=NOGATE
        echo "[NOTE] prepublish-gate: run ${5:-$2} is ignored as evidence: ${trust#*|}." >&2 ;;
      *)
        target=UNREADABLE
        echo "[NOTE] prepublish-gate: run ${5:-$2} cannot be trusted or ruled out: ${trust#*|}." >&2 ;;
    esac
  fi
  printf '%s|%s|%s|%s\n' "$target" "$3" "$4" "$5"
}

# ---------------------------------------------------------------------------
# prepublish_evidence <40-hex-sha> — 0 when a green pre-publish run gated that
# commit; 1, with a [FAIL] line on stderr, in every other case (#14243).
# ---------------------------------------------------------------------------
prepublish_evidence() {
  local sha="$1" runs="" prio="" cutoff head_date table="" capped=0 examined=0 rc=0
  local run_id created status concl url event head_sha repo row

  if ! command -v gh >/dev/null 2>&1; then
    gate_unverified "the 'gh' CLI is not installed, so the gate's status could not be read"
    return $?
  fi

  if ! [[ "$sha" =~ ^[0-9a-f]{40}$ ]]; then
    gate_unverified "'${sha}' is not a full commit SHA, so no run can be matched to it"
    return $?
  fi

  # #9626: the runs whose head_sha is HEAD go first and are exempt from the
  # cap. On a release day the newest runs are tag runs for OTHER commits, and
  # the green run for HEAD fell past GATE_SCAN_CAP. head_sha only orders the
  # scan; attribution still comes from each run's resolve-sha report (#5755).
  # `|| rc=$?` rather than a bare call: a network failure must reach the
  # unverified path below, not abort the script under `set -e`.
  prio="$(gate_list_runs "head_sha=${sha}&")" || rc=$?
  # The window scan keeps its one newest page; GATE_SCAN_CAP bounds it anyway.
  [ "$rc" -ne 0 ] || runs="$(gate_list_runs "" 1)" || rc=$?

  if [ "$rc" -ne 0 ]; then
    gate_unverified "the GitHub Actions API could not be read (exit ${rc})"
    return $?
  fi

  while IFS='|' read -r run_id created status concl url event head_sha repo; do
    [ -n "$run_id" ] || continue
    row="$(gate_row "$sha" "$run_id" "$status" "$concl" "$url" "$event" "$head_sha" "$repo")"
    table="${table}${row}"$'\n'
    if [ "$row" = "${sha}|completed|success|${url}" ]; then
      gate_decide "$sha" 0 <<< "$table"
      return $?
    fi
  done <<< "$prio"

  # A run cannot have gated a commit that did not exist when it started, so
  # anchor the window to HEAD's own date. An unparseable date yields an empty
  # cutoff, which disables the filter — scanning too much is the safe failure.
  head_date="$(TZ=UTC0 git show -s --format=%cd --date=format-local:%Y-%m-%dT%H:%M:%SZ "$sha" 2>/dev/null || echo "")"
  cutoff="$(python3 -c '
import datetime, sys
d = datetime.datetime.fromisoformat(sys.argv[1].replace("Z", "+00:00"))
print((d - datetime.timedelta(days=int(sys.argv[2]))).strftime("%Y-%m-%dT%H:%M:%SZ"))
' "$head_date" "$GATE_SCAN_DAYS" 2>/dev/null || echo "")"

  while IFS='|' read -r run_id created status concl url event head_sha repo; do
    [ -n "$run_id" ] || continue
    if [ -n "$cutoff" ] && [[ "$created" < "$cutoff" ]]; then continue; fi
    # Already attributed in the head_sha pass above.
    case $'\n'"$prio" in *$'\n'"${run_id}|"*) continue ;; esac
    if [ "$examined" -ge "$GATE_SCAN_CAP" ]; then capped=1; break; fi
    examined=$((examined + 1))
    row="$(gate_row "$sha" "$run_id" "$status" "$concl" "$url" "$event" "$head_sha" "$repo")"
    table="${table}${row}"$'\n'
    # Newest-first from the API, so the run just dispatched is normally the
    # first one opened. Stop there rather than paying two API calls per run for
    # a verdict that cannot change.
    if [ "$row" = "${sha}|completed|success|${url}" ]; then
      break
    fi
  done <<< "$runs"

  gate_decide "$sha" "$capped" <<< "$table"
}

# gate_unverified <why> — the gate's status could not be READ (no gh, no
# network, a bad body, a scan cap). Always stops. #14243: free text in
# PREFLIGHT_GATE_UNVERIFIED used to pass here; no owner-waiver method exists yet.
gate_unverified() {
  local why="$1"
  echo "[FAIL] prepublish-gate: could not determine whether the release gate passed —" >&2
  echo "       ${why}." >&2
  echo "       An answer this check could not obtain is not a green one, and there is" >&2
  echo "       no bypass. An owner waiver is not available yet (#14243). Restore the" >&2
  echo "       read, then run this again." >&2
  if [ -n "${PREFLIGHT_GATE_UNVERIFIED+x}" ]; then
    echo "       PREFLIGHT_GATE_UNVERIFIED is ignored: its text is not a waiver." >&2
  fi
  return 1
}
