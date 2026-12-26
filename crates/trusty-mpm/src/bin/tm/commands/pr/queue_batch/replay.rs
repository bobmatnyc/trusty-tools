//! The recorded facts `--replay` reads instead of GitHub (#14240).
//!
//! Why: a past round can only be selected again from what held at that time;
//! GitHub shows today's facts. Some of the old ones are on no record, and a
//! guess must never read like a record.
//! What: JSON; `--help` documents it. Every fact names its `source`, or says
//! what it is `assumed` from; the assumed ones reach the output. [`parse`]
//! gives the same [`Round`] the live read gives, and everything after it is
//! shared. [`require_live`] keeps a replay from ever being built.
//! Test: `replay_*` in `tests.rs`.

use std::collections::BTreeMap;

use anyhow::{Context as _, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::facts::{self, Oid};
use super::input::{Entry, is_full_sha};
use super::{Mode, Round};

/// Printed with every replay, in both outputs.
pub(super) const WARNING: &str = "a replay of recorded facts is never a base for a build, and an \
                                  assumed fact proves no PR eligible";

// #14240: the words GitHub defines for each field. The selection skips a word
// it does not know, so an unknown one here is an error.
const PR_STATES: &[&str] = &["OPEN", "CLOSED", "MERGED"];
const DECISIONS: &[&str] = &["", "APPROVED", "CHANGES_REQUESTED", "REVIEW_REQUIRED"];
const REVIEW_STATES: &[&str] = &[
    "APPROVED",
    "CHANGES_REQUESTED",
    "COMMENTED",
    "DISMISSED",
    "PENDING",
];
const ROLES: &[&str] = &[
    "COLLABORATOR",
    "CONTRIBUTOR",
    "FIRST_TIMER",
    "FIRST_TIME_CONTRIBUTOR",
    "MANNEQUIN",
    "MEMBER",
    "NONE",
    "OWNER",
];
const RUN_STATUSES: &[&str] = &[
    "COMPLETED",
    "IN_PROGRESS",
    "PENDING",
    "QUEUED",
    "REQUESTED",
    "WAITING",
];
/// Empty until the run is `COMPLETED`; [`pr_facts`] checks that the two agree.
const CONCLUSIONS: &[&str] = &[
    "",
    "ACTION_REQUIRED",
    "CANCELLED",
    "FAILURE",
    "NEUTRAL",
    "SKIPPED",
    "STALE",
    "STARTUP_FAILURE",
    "SUCCESS",
    "TIMED_OUT",
];
const CONTEXT_STATES: &[&str] = &["ERROR", "EXPECTED", "FAILURE", "PENDING", "SUCCESS"];

/// Refuse a `word` that is none of the `accepted` ones, naming them.
///
/// Test: `replay_refuses_an_unknown_word_in_every_closed_field`.
fn known(field: &str, word: &str, accepted: &[&str]) -> anyhow::Result<()> {
    let list: Vec<String> = accepted.iter().map(|a| format!("`{a}`")).collect();
    ensure!(
        accepted.contains(&word),
        "`{field}` is `{word}`, not one of {}",
        list.join(", ")
    );
    Ok(())
}

/// One fact and where it comes from: exactly one of `source` and `assumed`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fact<T> {
    value: T,
    source: Option<String>,
    assumed: Option<String>,
}

/// A fact that is on no record, as the output names it.
#[derive(Debug, Serialize)]
pub(super) struct Assumed {
    /// The PR; `None` for a fact of the whole round.
    pub(super) number: Option<u64>,
    pub(super) fact: &'static str,
    pub(super) why: String,
}

/// The whole facts file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    base_sha: Fact<String>,
    required_checks: Fact<Vec<String>>,
    prs: Vec<Pr>,
    /// The merge-after PRs that are not in the batch file.
    #[serde(default)]
    landings: Vec<Landing>,
}

/// The facts [`facts::read`] reads for one PR.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pr {
    number: u64,
    state: Fact<String>,
    head: Fact<String>,
    base: Fact<String>,
    labels: Fact<Vec<String>>,
    review_decision: Fact<String>,
    comments: Fact<Vec<Comment>>,
    reviews: Fact<Vec<Review>>,
    checks: Fact<Vec<Check>>,
    /// Given when, and only when, the state is `MERGED`.
    merge_commit: Option<Fact<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Landing {
    number: u64,
    state: Fact<String>,
    merge_commit: Option<Fact<String>>,
}

// The lists below carry the names of `gh pr view --json`, minus unused fields.

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Comment {
    author_association: String,
    created_at: String,
    url: String,
    body: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Review {
    id: String,
    author: Author,
    author_association: String,
    submitted_at: String,
    state: String,
    commit: Commit,
    body: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Author {
    login: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Commit {
    oid: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(
    tag = "__typename",
    deny_unknown_fields,
    rename_all_fields = "camelCase"
)]
enum Check {
    #[serde(rename = "CheckRun")]
    Run {
        name: String,
        status: String,
        /// Empty, like `completed_at`, until the run is `COMPLETED`.
        conclusion: String,
        started_at: String,
        completed_at: String,
    },
    #[serde(rename = "StatusContext")]
    Status {
        context: String,
        state: String,
        started_at: String,
    },
    /// Any other `__typename`; [`pr_facts`] refuses it and names the PR.
    #[serde(other)]
    Unknown,
}

/// Takes the values out of the facts and keeps the assumed ones.
struct Ledger(Vec<Assumed>);

impl Ledger {
    fn take<T>(
        &mut self,
        number: Option<u64>,
        name: &'static str,
        fact: Fact<T>,
    ) -> anyhow::Result<T> {
        match (fact.source, fact.assumed) {
            (Some(source), None) if !source.trim().is_empty() => {}
            (None, Some(why)) if !why.trim().is_empty() => self.0.push(Assumed {
                number,
                fact: name,
                // The text output is one line per fact.
                why: why.split_whitespace().collect::<Vec<_>>().join(" "),
            }),
            _ => bail!("`{name}` needs exactly one of `source` and `assumed`, not an empty one"),
        }
        Ok(fact.value)
    }

    /// The landing commit of a PR in `state`; one without the other is refused.
    fn landing(
        &mut self,
        number: u64,
        state: &str,
        commit: Option<Fact<String>>,
    ) -> anyhow::Result<Option<String>> {
        known("state", state, PR_STATES)?;
        ensure!(
            (state == "MERGED") == commit.is_some(),
            "`merge_commit` goes with the state MERGED, and this state is `{state}`"
        );
        commit
            .map(|c| self.take(Some(number), "merge_commit", c))
            .transpose()
    }
}

/// Parse the facts of the round `entries` describes.
///
/// # Errors
///
/// A file that does not parse, an unknown or missing field, a fact with no
/// provenance, a PR too many or too few, or a head other than the scanned one.
///
/// Test: `replay_refuses_every_malformed_facts_file`,
/// `replay_accepts_the_help_example`.
pub(super) fn parse(text: &str, entries: &BTreeMap<u64, Entry>) -> anyhow::Result<Round> {
    let file: File = serde_json::from_str(text)?;
    let mut ledger = Ledger(Vec::new());
    let base_sha = ledger.take(None, "base_sha", file.base_sha)?;
    ensure!(
        is_full_sha(&base_sha),
        "`base_sha` is not a full 40-character lowercase sha"
    );
    let required = ledger.take(None, "required_checks", file.required_checks)?;
    ensure!(
        !required.is_empty() && required.iter().all(|c| !c.trim().is_empty()),
        "`required_checks` is empty or names an empty check"
    );
    let mut prs = BTreeMap::new();
    for pr in file.prs {
        let n = pr.number;
        let entry = entries.get(&n);
        let entry = entry.with_context(|| format!("PR #{n} is not in the batch file"))?;
        let read = pr_facts(pr, entry, &mut ledger).with_context(|| format!("PR #{n}"))?;
        ensure!(prs.insert(n, read).is_none(), "PR #{n} is listed twice");
    }
    if let Some(n) = entries.keys().find(|n| !prs.contains_key(n)) {
        bail!("the file holds no facts of PR #{n}");
    }
    let wanted = super::outside_targets(entries);
    let mut landings = BTreeMap::new();
    for l in file.landings {
        let n = l.number;
        ensure!(
            wanted.contains(&n),
            "landing #{n}: no PR merges after it, or it is in the batch file"
        );
        let state = ledger.take(Some(n), "state", l.state)?;
        let commit = ledger.landing(n, &state, l.merge_commit);
        let commit = commit.with_context(|| format!("landing #{n}"))?;
        let commit = facts::landing_commit(&state, commit.map(|oid| Oid { oid }))
            .with_context(|| format!("landing #{n}"))?;
        ensure!(
            landings.insert(n, commit).is_none(),
            "landing #{n} is listed twice"
        );
    }
    if let Some(n) = wanted.iter().find(|n| !landings.contains_key(n)) {
        bail!("`landings` does not hold the merge-after PR #{n}");
    }
    Ok(Round {
        base_sha,
        required,
        prs,
        landings,
        assumed: Some(ledger.0),
    })
}

/// One PR through [`facts::from_payload`], the checks the live read runs.
fn pr_facts(pr: Pr, entry: &Entry, ledger: &mut Ledger) -> anyhow::Result<facts::Facts> {
    let n = Some(pr.number);
    let head = ledger.take(n, "head", pr.head)?;
    ensure!(
        head == entry.head,
        "the recorded head {head} is not the head {} of the batch file",
        entry.head
    );
    let state = ledger.take(n, "state", pr.state)?;
    let merge_commit = ledger.landing(pr.number, &state, pr.merge_commit)?;
    let labels = ledger.take(n, "labels", pr.labels)?;
    let checks = ledger.take(n, "checks", pr.checks)?;
    for c in &checks {
        let started = match c {
            Check::Unknown => {
                bail!("the `__typename` of a check is not one of `CheckRun`, `StatusContext`")
            }
            Check::Status {
                context,
                state,
                started_at,
            } => {
                known("checks.state", state, CONTEXT_STATES)
                    .with_context(|| format!("check `{context}`"))?;
                started_at
            }
            Check::Run {
                name,
                status,
                conclusion,
                started_at,
                completed_at,
            } => {
                known("checks.status", status, RUN_STATUSES)
                    .and_then(|()| known("checks.conclusion", conclusion, CONCLUSIONS))
                    .with_context(|| format!("check `{name}`"))?;
                let done = status == "COMPLETED";
                ensure!(
                    done != conclusion.is_empty() && done != completed_at.is_empty(),
                    "check `{name}`: `conclusion` and `completedAt` go with the status COMPLETED"
                );
                started_at
            }
        };
        // The times decide between two runs of one check.
        ensure!(!started.is_empty(), "a check has an empty `startedAt`");
    }
    let reviews = ledger.take(n, "reviews", pr.reviews)?;
    // An unnamed review could clear another reviewer's change request.
    ensure!(
        reviews.iter().all(|r| !r.id.is_empty()),
        "a review has an empty `id`"
    );
    for r in &reviews {
        known("reviews.state", &r.state, REVIEW_STATES)?;
        known("reviews.authorAssociation", &r.author_association, ROLES)?;
    }
    let comments = ledger.take(n, "comments", pr.comments)?;
    for c in &comments {
        known("comments.authorAssociation", &c.author_association, ROLES)?;
    }
    let decision = ledger.take(n, "review_decision", pr.review_decision)?;
    known("review_decision", &decision, DECISIONS)?;
    let view = json!({
        "number": pr.number,
        "state": state,
        "headRefOid": head,
        "baseRefName": ledger.take(n, "base", pr.base)?,
        "labels": labels.iter().map(|l| json!({"name": l})).collect::<Vec<_>>(),
        "reviewDecision": decision,
        "mergeCommit": merge_commit.map(|oid| json!({"oid": oid})),
        "comments": comments,
        "reviews": reviews,
    });
    let checks = checks.iter().map(serde_json::to_value);
    facts::from_payload(pr.number, view, checks.collect::<Result<_, _>>()?)
}

/// Refuse a `--json` output that is marked as a replay or not marked at all.
///
/// Why: a replay describes a past round, so building it would land old commits
/// on old, partly assumed facts.
/// What: `output` must parse as one JSON object whose `mode` is `live` and that
/// has no `replay` part, so the text output never passes. It reads the mark
/// only: not whether the members are there, nor whether the command wrote the
/// file, nor whether GitHub still agrees. The build checks those itself.
///
/// # Errors
///
/// A replay, or a text that is not one JSON object with a `mode`.
///
/// Test: `replay_output_is_refused_for_a_build_and_live_is_accepted`.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "#14240: the batch build script calls it")
)]
pub(crate) fn require_live(output: &str) -> anyhow::Result<()> {
    #[derive(Deserialize)]
    struct Mark {
        mode: Mode,
        replay: Option<serde::de::IgnoredAny>,
    }
    let mark: Mark = serde_json::from_str(output)
        .context("not a whole `tm pr queue-check --batch --json` output")?;
    ensure!(
        mark.mode == Mode::Live && mark.replay.is_none(),
        "this batch is a replay of recorded facts; it must not be built"
    );
    Ok(())
}
