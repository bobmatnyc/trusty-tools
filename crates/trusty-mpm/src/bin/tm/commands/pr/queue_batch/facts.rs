//! The GitHub facts `tm pr queue-check --batch` judges (#14240).
//!
//! Why: a payload that is short or lacks a field must stop the command. The
//! shared readers default a missing field, which is right for one PR's stop
//! reason and wrong for a batch list.
//! What: [`read`] takes one `gh pr view`, requires every field, and compares
//! the entry counts and head with a second read, so a truncated list or a push
//! between the two is an error. The checks are asked for by commit sha
//! ([`read_checks`]), so they cannot belong to another commit. [`from_payload`]
//! runs the same checks over recorded facts. [`judge`] turns the facts into the
//! exclusions that depend on this PR alone.
//! Test: `facts_*` and `reason_*` in `tests.rs`.

use std::collections::BTreeMap;

use anyhow::{Context as _, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

use super::super::critic_verdict::{self, Verdict, VerdictView};
use super::super::queue_check::is_hold_label;
use super::super::rollup::{RollupEntry, deciding_runs};
use super::super::{GhRunner, argv, rung_label};
use super::input::{Entry, is_full_sha};
use super::select::{Candidate, Exclusion, Reason};

/// Every field [`read`] requests, and requires in the answer.
const FIELDS: &str = "number,state,headRefOid,baseRefName,labels,reviewDecision,mergeCommit,\
                      comments,reviews";

/// The completeness read: the list sizes and the head they belong to.
const COUNTS: &str = "query($owner:String!,$name:String!,$number:Int!){repository(owner:$owner,\
name:$name){pullRequest(number:$number){headRefOid labels{totalCount} comments{totalCount} \
reviews{totalCount}}}}";

/// One page of the checks of one commit, in the shape `gh pr view` gives them.
const CHECKS: &str = "query($owner:String!,$name:String!,$oid:GitObjectID!,$after:String){\
repository(owner:$owner,name:$name){object(oid:$oid){... on Commit{oid statusCheckRollup{\
contexts(first:100,after:$after){totalCount pageInfo{hasNextPage endCursor} nodes{__typename \
... on CheckRun{name status conclusion startedAt completedAt} \
... on StatusContext{context state startedAt:createdAt}}}}}}}}";

#[derive(Debug, Deserialize)]
struct Label {
    name: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct Oid {
    pub(super) oid: String,
}

/// The `gh pr view` payload, after [`parse_view`] proved every key present.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct View {
    number: u64,
    state: String,
    head_ref_oid: String,
    base_ref_name: String,
    labels: Vec<Label>,
    review_decision: Option<String>,
    merge_commit: Option<Oid>,
    // `gh` renders an empty list as `null` for some of these; the counts decide.
    comments: Option<Vec<Value>>,
    reviews: Option<Vec<Value>>,
}

/// The facts of one PR, complete.
#[derive(Debug)]
pub(super) struct Facts {
    state: String,
    live_head: String,
    base: String,
    labels: Vec<String>,
    changes_requested: bool,
    /// The landing commit, when the PR is merged.
    pub(super) merge_commit: Option<String>,
    /// The runs on `live_head`; empty when it has none.
    rollup: Vec<RollupEntry>,
    critic: VerdictView,
}

/// A GraphQL `totalCount` at `path`.
fn count(v: &Value, path: &str) -> anyhow::Result<usize> {
    let n = v.pointer(path).and_then(Value::as_u64);
    let n = n.with_context(|| format!("the count read has no `{path}`"))?;
    Ok(usize::try_from(n)?)
}

/// `v[key]` as a non-empty string.
fn text<'a>(v: &'a Value, key: &str) -> anyhow::Result<&'a str> {
    let s = v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty());
    s.with_context(|| format!("an entry has no `{key}`: the read is incomplete"))
}

/// Read every fact about PR `n`.
///
/// # Errors
///
/// A failed `gh` call, a missing field, a list shorter or longer than GitHub's
/// own count, or a head that moved between the two reads.
///
/// Test: `facts_a_failed_read_is_an_error`, `facts_a_missing_field_is_an_error`,
/// `facts_a_truncated_list_is_an_error`, `facts_a_head_that_moves_is_an_error`,
/// `facts_checks_come_from_the_scanned_commit`.
pub(super) fn read<R: GhRunner>(gh: &R, slug: &str, n: u64) -> anyhow::Result<Facts> {
    let num = n.to_string();
    let a = argv(&["pr", "view", &num, "--repo", slug, "--json", FIELDS]);
    let view = serde_json::from_str(&gh.run(&a)?.stdout_ok(&a)?)
        .context("cannot parse the `gh pr view` JSON")?;
    let view = parse_view(n, view)?;

    let (owner, name) = slug
        .split_once('/')
        .with_context(|| format!("`{slug}` is not <owner/repo>"))?;
    let counts = graphql(gh, COUNTS, owner, name, &["-F", &format!("number={n}")])?;
    let pr = counts
        .pointer("/data/repository/pullRequest")
        .context("the count read names no pull request")?;
    ensure!(
        text(pr, "headRefOid")? == view.head_ref_oid,
        "the head moved while it was read; run the command again"
    );
    let rollup = read_checks(gh, owner, name, &view.head_ref_oid)?;
    let len = |list: &Option<Vec<Value>>| list.as_ref().map_or(0, Vec::len);
    for (what, got, want) in [
        (
            "labels",
            view.labels.len(),
            count(pr, "/labels/totalCount")?,
        ),
        (
            "comments",
            len(&view.comments),
            count(pr, "/comments/totalCount")?,
        ),
        (
            "reviews",
            len(&view.reviews),
            count(pr, "/reviews/totalCount")?,
        ),
    ] {
        ensure!(
            got == want,
            "read {got} of {want} {what}: the read is incomplete"
        );
    }
    assemble(view, rollup)
}

/// The facts of PR `n` from a recorded payload: `view` as `gh pr view` gives
/// it, and the checks of its head.
///
/// # Errors
///
/// Every error [`read`] finds in a payload.
///
/// Test: `replay_selects_like_the_live_run`.
pub(super) fn from_payload(n: u64, view: Value, checks: Vec<Value>) -> anyhow::Result<Facts> {
    assemble(parse_view(n, view)?, parse_checks(checks)?)
}

/// Check every entry of a view and turn it into [`Facts`].
fn assemble(view: View, rollup: Vec<RollupEntry>) -> anyhow::Result<Facts> {
    let comments = view.comments.unwrap_or_default();
    let mut reviews = view.reviews.unwrap_or_default();
    for c in &comments {
        ensure!(
            c.get("body").is_some_and(Value::is_string),
            "a comment has no `body`"
        );
        text(c, "authorAssociation")?;
        text(c, "createdAt")?;
    }
    // A PENDING review is the caller's own unsubmitted draft.
    reviews.retain(|r| r.get("state").and_then(Value::as_str) != Some("PENDING"));
    for r in &reviews {
        ensure!(
            r.get("body").is_some_and(Value::is_string),
            "a review has no `body`"
        );
        ensure!(r.get("commit").is_some(), "a review has no `commit`");
        text(r, "authorAssociation")?;
        text(r, "submittedAt")?;
        text(r, "state")?;
    }
    let decision = view.review_decision.as_deref().unwrap_or_default();
    ensure!(
        matches!(
            decision,
            "" | "APPROVED" | "CHANGES_REQUESTED" | "REVIEW_REQUIRED"
        ),
        "unknown reviewDecision `{decision}`"
    );
    Ok(Facts {
        changes_requested: decision == "CHANGES_REQUESTED" || open_change_request(&reviews),
        critic: serde_json::from_value(json!({
            "headRefOid": view.head_ref_oid, "comments": comments, "reviews": reviews,
        }))?,
        rollup,
        merge_commit: landing_commit(&view.state, view.merge_commit)?,
        state: view.state,
        live_head: view.head_ref_oid,
        base: view.base_ref_name,
        labels: view.labels.into_iter().map(|l| l.name).collect(),
    })
}

/// Run one GraphQL query against `owner/name`, with `vars` as extra flags.
fn graphql<R: GhRunner>(
    gh: &R,
    query: &str,
    owner: &str,
    name: &str,
    vars: &[&str],
) -> anyhow::Result<Value> {
    let (query, owner, name) = (
        format!("query={query}"),
        format!("owner={owner}"),
        format!("name={name}"),
    );
    let mut parts = vec!["api", "graphql", "-f", &query, "-f", &owner, "-f", &name];
    parts.extend(vars);
    let a = argv(&parts);
    let v: Value = serde_json::from_str(&gh.run(&a)?.stdout_ok(&a)?)
        .context("cannot parse a GraphQL answer")?;
    ensure!(v.get("errors").is_none(), "a GraphQL answer reports errors");
    Ok(v)
}

/// Every check on commit `oid`, asked for by that sha.
///
/// Why (#14240): `gh pr view` lists the checks of whichever commit is last at
/// that moment and does not name it, so a push during the read could let an
/// older commit's green checks count.
/// What: pages through the commit's own rollup. Each page must name `oid`, and
/// the entries must add up to GitHub's count.
/// Test: `facts_checks_come_from_the_scanned_commit`,
/// `facts_a_truncated_list_is_an_error`, `facts_reads_every_page_of_checks`.
fn read_checks<R: GhRunner>(
    gh: &R,
    owner: &str,
    name: &str,
    oid: &str,
) -> anyhow::Result<Vec<RollupEntry>> {
    let mut found: Vec<Value> = Vec::new();
    let mut after = String::new();
    loop {
        let sha = format!("oid={oid}");
        let cursor = format!("after={after}");
        let mut vars = vec!["-f", &sha];
        if !after.is_empty() {
            vars.extend(["-f", &cursor]);
        }
        let page = graphql(gh, CHECKS, owner, name, &vars)?;
        let commit = page
            .pointer("/data/repository/object")
            .context("the checks read names no commit")?;
        ensure!(
            text(commit, "oid")? == oid,
            "the checks read answered another commit than {oid}"
        );
        let contexts = match commit.get("statusCheckRollup") {
            // A commit no check has registered on yet.
            Some(Value::Null) if found.is_empty() => break,
            Some(r) => r.get("contexts").context("the checks read is cut short")?,
            None => bail!("the checks read has no `statusCheckRollup`"),
        };
        let nodes = contexts.get("nodes").and_then(Value::as_array);
        let nodes = nodes.context("the checks read has no `nodes`")?;
        found.extend(nodes.iter().cloned());
        let more = contexts.pointer("/pageInfo/hasNextPage");
        let more = more.and_then(Value::as_bool);
        if more.context("the checks read has no `hasNextPage`")? {
            ensure!(!nodes.is_empty(), "the checks read gave an empty page");
            after = text(&contexts["pageInfo"], "endCursor")?.to_string();
            continue;
        }
        let (got, want) = (found.len(), count(contexts, "/totalCount")?);
        ensure!(
            got == want,
            "read {got} of {want} checks: the read is incomplete"
        );
        break;
    }
    parse_checks(found)
}

/// Parse a list of checks, refusing an entry that lacks a needed field.
fn parse_checks(found: Vec<Value>) -> anyhow::Result<Vec<RollupEntry>> {
    for c in &found {
        // An unfinished run has an empty `conclusion`, so only its key is required.
        match text(c, "__typename")? {
            "CheckRun" => {
                text(c, "name")?;
                text(c, "status")?;
                ensure!(
                    c.get("conclusion").is_some(),
                    "a check run has no `conclusion`"
                );
            }
            "StatusContext" => {
                text(c, "context")?;
                text(c, "state")?;
            }
            other => bail!("unknown check type `{other}`"),
        }
    }
    Ok(serde_json::from_value(Value::Array(found))?)
}

/// Parse the view of PR `n`, refusing one that lacks any requested key.
fn parse_view(n: u64, v: Value) -> anyhow::Result<View> {
    for f in FIELDS.split(',') {
        ensure!(v.get(f).is_some(), "`gh pr view` returned no `{f}`");
    }
    let view: View = serde_json::from_value(v).context("cannot parse the `gh pr view` JSON")?;
    ensure!(
        view.number == n,
        "`gh pr view {n}` answered #{}",
        view.number
    );
    ensure!(
        is_full_sha(&view.head_ref_oid),
        "`gh pr view` reported no full head sha"
    );
    ensure!(
        matches!(view.state.as_str(), "OPEN" | "CLOSED" | "MERGED"),
        "unknown PR state `{}`",
        view.state
    );
    Ok(view)
}

/// The full landing sha of a merged PR; `None` for any other state.
pub(super) fn landing_commit(state: &str, commit: Option<Oid>) -> anyhow::Result<Option<String>> {
    if state != "MERGED" {
        return Ok(None);
    }
    let oid = commit.map(|c| c.oid).filter(|o| is_full_sha(o));
    Ok(Some(oid.context("a merged PR names no merge commit")?))
}

/// Whether any reviewer's latest decision is CHANGES_REQUESTED.
///
/// Why: GitHub leaves `reviewDecision` empty on a base branch that requires no
/// review, as here, so the reviews themselves decide too. #14240: whatever the
/// reviewer's role is; only a verdict needs a trusted author.
/// Test: `reason_changes_requested`,
/// `reason_changes_requested_by_any_reviewer`.
fn open_change_request(reviews: &[Value]) -> bool {
    let get = |r: &Value, p: &str| {
        let s = r.pointer(p).and_then(Value::as_str);
        s.unwrap_or_default().to_string()
    };
    let mut latest: BTreeMap<String, (String, bool)> = BTreeMap::new();
    for r in reviews {
        let state = get(r, "/state");
        if !matches!(
            state.as_str(),
            "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED"
        ) {
            continue;
        }
        let at = get(r, "/submittedAt");
        // A deleted account has no login; one such review never clears another.
        let mut who = get(r, "/author/login");
        if who.is_empty() {
            who = format!("review {}", get(r, "/id"));
        }
        let slot = latest.entry(who).or_default();
        if at >= slot.0 {
            *slot = (at, state == "CHANGES_REQUESTED");
        }
    }
    latest.values().any(|(_, open)| *open)
}

/// The landing commit of a merge-after PR that is not in the input file.
///
/// Test: `order_merge_after_a_pr_on_main`, `facts_a_failed_read_is_an_error`.
pub(super) fn read_landing<R: GhRunner>(
    gh: &R,
    slug: &str,
    n: u64,
) -> anyhow::Result<Option<String>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Landing {
        state: String,
        merge_commit: Option<Oid>,
    }
    let num = n.to_string();
    let a = argv(&[
        "pr",
        "view",
        &num,
        "--repo",
        slug,
        "--json",
        "state,mergeCommit",
    ]);
    let l: Landing = serde_json::from_str(&gh.run(&a)?.stdout_ok(&a)?)?;
    landing_commit(&l.state, l.merge_commit)
}

/// The tip of `base` on GitHub.
pub(super) fn base_tip<R: GhRunner>(gh: &R, slug: &str, base: &str) -> anyhow::Result<String> {
    let path = format!("repos/{slug}/git/ref/heads/{base}");
    let a = argv(&["api", &path, "--jq", ".object.sha"]);
    let sha = gh.run(&a)?.stdout_ok(&a)?.trim().to_string();
    ensure!(is_full_sha(&sha), "GitHub gave no full sha for `{base}`");
    Ok(sha)
}

impl Facts {
    /// Whether the verdict at the head is a WARN, which only `no_open_high` in
    /// the input file admits (#14240).
    ///
    /// Test: `run_shows_an_admission_on_a_warn`.
    pub(super) fn on_warn(&self) -> bool {
        critic_verdict::latest_on_head(&self.critic) == Some(Verdict::Warn)
    }
}

/// Judge one PR on its own facts, at the scanned sha.
///
/// What: every reason that holds, in table order; [`Candidate::new`] keeps the
/// first one before and the first one after the merge-after row. A PR whose
/// live head is not the scanned sha gets that reason alone, since the other
/// facts describe another commit.
///
/// # Errors
///
/// An open PR on another base branch: its required checks were not read.
///
/// Test: `reason_*`, `the_first_reason_in_the_table_wins`.
pub(super) fn judge(
    entry: &Entry,
    facts: &Facts,
    required: &[String],
    base: &str,
) -> anyhow::Result<Candidate> {
    let mut found = Vec::new();
    let mut add = |reason, detail: String| found.push(Exclusion::new(reason, &detail));
    if facts.state != "OPEN" {
        add(Reason::NotPushed, format!("the PR is {}", facts.state));
        return Ok(Candidate::new(entry, found));
    }
    ensure!(
        facts.base == base,
        "the PR targets `{}`, not `{base}`",
        facts.base
    );
    if facts.live_head != entry.head {
        add(
            Reason::NotPushed,
            format!("the live head is {}, not the scanned sha", facts.live_head),
        );
        return Ok(Candidate::new(entry, found));
    }
    if let Some(l) = facts.labels.iter().find(|l| is_hold_label(l)) {
        add(Reason::HoldLabel, format!("label `{l}`"));
    }
    if facts.changes_requested {
        add(
            Reason::ChangesRequested,
            "a review requests changes".to_string(),
        );
    }
    let refusal = critic_verdict::assess(&facts.critic).refusal;
    match (refusal, critic_verdict::latest_on_head(&facts.critic)) {
        (Some(refusal), _) => add(Reason::CriticBlock, refusal),
        (None, Some(Verdict::Approve)) => {}
        (None, Some(Verdict::Warn)) if entry.no_open_high => {}
        (None, Some(Verdict::Warn)) => add(
            Reason::CriticBlock,
            "WARN, and the input file does not say that no HIGH is open".to_string(),
        ),
        (None, Some(Verdict::Block)) => add(Reason::CriticBlock, "BLOCK at this sha".to_string()),
        (None, None) => add(
            Reason::NoVerdict,
            "no code-critic verdict at this sha".to_string(),
        ),
    }
    match rung_label::recorded(facts.labels.iter().map(String::as_str)) {
        Ok(Some(_)) => {}
        Ok(None) => add(Reason::NoRung, "no rung:N label".to_string()),
        Err(why) => add(Reason::NoRung, why),
    }
    let (mut red, mut pending, mut missing) = (Vec::new(), Vec::new(), Vec::new());
    for context in required {
        let runs = deciding_runs(&facts.rollup, context);
        if runs.is_empty() {
            missing.push(context.as_str());
        } else if runs.iter().any(|r| r.settled() && !r.is_success()) {
            red.push(context.as_str());
        } else if runs.iter().any(|r| r.is_unfinished()) {
            pending.push(context.as_str());
        }
    }
    for (reason, names) in [
        (Reason::Red, red),
        (Reason::Pending, pending),
        (Reason::Missing, missing),
    ] {
        if !names.is_empty() {
            add(reason, names.join(", "));
        }
    }
    if let Some(reason) = entry.exclude {
        add(reason, "set by hand in the input file".to_string());
    }
    Ok(Candidate::new(entry, found))
}
