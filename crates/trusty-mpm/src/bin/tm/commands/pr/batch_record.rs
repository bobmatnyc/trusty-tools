//! The batch record `tm pr merge` requires before a batch merges (#14782).
//!
//! Why: owner ruling 2026-12-30 — a batch has one record, complete before the
//! merge: the base sha, each member with its head, the combined tested head,
//! the test tier with reused and rerun evidence, load-test results where the
//! tier requires them, and review proof for the combined head. A record in
//! prose cannot be checked, so the record is one JSON block.
//! What: a PR comment by a trusted role holding [`MARKER`] and one fenced
//! `json` block. [`latest`] finds the newest one; [`BatchRecord`] parses it
//! (unknown keys refused, a missing field named); [`BatchRecord::gaps`] names
//! each field that is present but does not hold; [`BatchRecord::render`] is
//! the text the squash commit body carries. The grouping half (`repo`, `base`,
//! `base_sha`, `members`, `excluded`) is the `tm pr queue-check --batch --json`
//! output, copied as it is.
//! Test: `merge_batch_tests.rs` (`pr_14782_record_*`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::critic_verdict::{Comment, Verdict, is_trusted};
use super::queue_batch::is_full_sha;
use super::rollup::{RollupEntry, deciding_runs};

/// The line that marks a comment as a batch record.
pub(crate) const MARKER: &str = "<!-- tm-batch-record v1 -->";

/// The only record version this build reads.
const VERSION: u32 = 1;

/// The tiers whose batches owe load-test results (#14782 open question 4).
///
/// Why: no tier in DOC-98 names a load test yet. The table is empty, so every
/// record writes `load_tests.required = false` with a reason; a ruling that
/// names a tier changes this one constant.
/// Test: `pr_14782_record_refuses_each_missing_field`.
pub(crate) const LOAD_TEST_TIERS: &[u8] = &[];

/// The verdict words a review proof may carry.
const CLEARING_VERDICTS: [(&str, Verdict); 2] =
    [("APPROVE", Verdict::Approve), ("WARN", Verdict::Warn)];

/// One batch record, as the comment's JSON block holds it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BatchRecord {
    pub(crate) version: u32,
    /// `live` when copied from `tm pr queue-check --batch --json`; a replay is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) mode: Option<String>,
    pub(crate) repo: String,
    pub(crate) base: String,
    pub(crate) base_sha: String,
    /// When the GitHub read that grouped the batch was taken (RFC 3339).
    pub(crate) grouped_at: String,
    pub(crate) members: Vec<Member>,
    #[serde(default)]
    pub(crate) excluded: Vec<Excluded>,
    pub(crate) combined_head: String,
    pub(crate) tier: u8,
    pub(crate) evidence: Evidence,
    pub(crate) load_tests: LoadTests,
    pub(crate) review: ReviewProof,
}

/// One member: the PR and the exact head that went into the batch.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Member {
    pub(crate) number: u64,
    pub(crate) head: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) position: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) on_warn: Option<bool>,
}

/// One PR left out, with its written reason.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Excluded {
    pub(crate) number: u64,
    #[serde(default)]
    pub(crate) head: String,
    pub(crate) reason: String,
    #[serde(default)]
    pub(crate) detail: String,
}

/// Which evidence ran again on the combined head and which was reused.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Evidence {
    pub(crate) rerun: Vec<Rerun>,
    #[serde(default)]
    pub(crate) reused: Vec<Reused>,
}

/// A check that ran on the combined head.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rerun {
    pub(crate) check: String,
    pub(crate) head: String,
}

/// A result reused from another commit, with the rule that allows it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reused {
    pub(crate) check: String,
    pub(crate) from: String,
    pub(crate) why: String,
}

/// Load-test results, or the reason none are owed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoadTests {
    pub(crate) required: bool,
    #[serde(default)]
    pub(crate) why: String,
    #[serde(default)]
    pub(crate) results: Vec<LoadResult>,
}

/// One load-test run on the combined head. A host load reading has no run.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoadResult {
    pub(crate) name: String,
    pub(crate) run: String,
    pub(crate) head: String,
    pub(crate) result: String,
}

/// The review that cleared the combined head.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewProof {
    pub(crate) verdict: String,
    pub(crate) head: String,
    pub(crate) comment: String,
}

/// What the record is checked against: the PR as it is now.
pub(crate) struct Live<'a> {
    pub(crate) repo: &'a str,
    pub(crate) base: &'a str,
    pub(crate) rollup: &'a [RollupEntry],
    /// The latest trusted critic verdict pinned to the head.
    pub(crate) verdict_on_head: Option<Verdict>,
}

/// The newest record comment by a trusted role, parsed; `None` when there is none.
///
/// What: a comment counts when its author's role is trusted
/// ([`is_trusted`]) and one of its lines is exactly [`MARKER`]. The newest by
/// `createdAt` wins. Its parse error is the `Err`.
/// Test: `pr_14782_a_record_by_an_untrusted_author_does_not_count`,
/// `pr_14782_a_rollup_without_a_record_refuses`.
pub(crate) fn latest(comments: &[Comment]) -> Option<Result<BatchRecord, String>> {
    let found = comments
        .iter()
        .filter(|c| is_trusted(&c.author_association))
        .filter(|c| c.body.lines().any(|l| l.trim() == MARKER))
        .max_by(|a, b| a.created_at.cmp(&b.created_at))?;
    Some(parse(&found.body))
}

/// Parse the first fenced `json` block after [`MARKER`] in `body`.
///
/// Test: `pr_14782_record_refuses_each_missing_field`.
pub(crate) fn parse(body: &str) -> Result<BatchRecord, String> {
    let after = body
        .find(MARKER)
        .map(|at| &body[at + MARKER.len()..])
        .ok_or("the comment has no record marker")?;
    let start = after
        .find("```json")
        .map(|at| at + "```json".len())
        .ok_or("the record has no ```json block")?;
    let block = &after[start..];
    let end = block.find("```").ok_or("the ```json block never closes")?;
    serde_json::from_str(&block[..end]).map_err(|e| format!("the record does not parse: {e}"))
}

/// Whether a batch of `tier` owes load-test results.
pub(crate) fn load_tests_required(tier: u8) -> bool {
    LOAD_TEST_TIERS.contains(&tier)
}

impl BatchRecord {
    /// Every field that does not hold, one line each; empty when complete.
    ///
    /// Why: a refusal must name what to fix, and a record can miss several.
    /// What: the version, mode, repo, base, every sha, member and exclusion
    /// lists, the tier, the evidence (each rerun check green on the head), the
    /// load-test results against [`load_tests_required`], and the review proof
    /// against the verdict on the head.
    /// Test: `pr_14782_record_refuses_each_missing_field`,
    /// `pr_14782_a_complete_current_record_merges_and_lands_in_the_body`.
    pub(crate) fn gaps(&self, live: &Live<'_>) -> Vec<String> {
        let mut gaps = Vec::new();
        let mut need = |ok: bool, what: String| {
            if !ok {
                gaps.push(what);
            }
        };
        need(
            self.version == VERSION,
            format!("version is {}, not {VERSION}", self.version),
        );
        need(
            self.mode.as_deref().is_none_or(|m| m == "live"),
            "mode is not `live`: a replay is never a base for a merge".to_string(),
        );
        need(
            self.repo.eq_ignore_ascii_case(live.repo),
            format!("repo is `{}`, not `{}`", self.repo, live.repo),
        );
        need(
            self.base == live.base,
            format!("base is `{}`, not `{}`", self.base, live.base),
        );
        need(
            is_full_sha(&self.base_sha),
            "base_sha is not a full sha".to_string(),
        );
        need(
            stamp(&self.grouped_at).is_some(),
            "grouped_at is not an RFC 3339 time".to_string(),
        );
        // #14782 critic H1: a grouping time in the future waives no peer; the
        // lower bound (the base commit) is read with the tip (`batch_stale`).
        need(
            stamp(&self.grouped_at).is_none_or(|t| t <= Utc::now()),
            format!("grouped_at {} is in the future", self.grouped_at.trim()),
        );
        need(!self.members.is_empty(), "members is empty".to_string());
        for m in &self.members {
            need(
                is_full_sha(&m.head),
                format!("member #{} has no full head sha", m.number),
            );
        }
        let mut seen = std::collections::BTreeSet::new();
        for n in self
            .members
            .iter()
            .map(|m| m.number)
            .chain(self.excluded.iter().map(|e| e.number))
        {
            need(seen.insert(n), format!("PR #{n} is listed twice"));
        }
        for e in &self.excluded {
            need(
                !e.reason.trim().is_empty(),
                format!("excluded #{} has no reason", e.number),
            );
        }
        // The head equal to the PR's is a staleness question (`batch_stale`).
        need(
            is_full_sha(&self.combined_head),
            "combined_head is not a full sha".to_string(),
        );
        need(
            (1..=3).contains(&self.tier),
            format!("tier {} is not 1, 2 or 3", self.tier),
        );
        self.evidence_gaps(live, &mut need);
        self.load_gaps(&mut need);
        self.review_gaps(live, &mut need);
        gaps
    }

    fn evidence_gaps(&self, live: &Live<'_>, need: &mut impl FnMut(bool, String)) {
        need(
            !self.evidence.rerun.is_empty(),
            "evidence.rerun is empty".to_string(),
        );
        for r in &self.evidence.rerun {
            need(
                r.head == self.combined_head,
                format!("rerun `{}` is not on the combined head", r.check),
            );
            let runs = deciding_runs(live.rollup, &r.check);
            let green = !runs.is_empty() && runs.iter().all(|e| e.settled() && e.is_success());
            need(
                green,
                format!("rerun `{}` is not green on the head", r.check),
            );
        }
        for r in &self.evidence.reused {
            need(
                is_full_sha(&r.from),
                format!("reused `{}` names no full `from` sha", r.check),
            );
            need(
                !r.why.trim().is_empty(),
                format!("reused `{}` gives no `why`", r.check),
            );
            // #14782 AC9 (critic H3): a member-head result is never reused for
            // the combined head.
            need(
                !self.members.iter().any(|m| m.head == r.from),
                format!(
                    "reused `{}` is from member head {}; a member-head result is never \
                     reused for a combined head",
                    r.check, r.from
                ),
            );
        }
    }

    fn load_gaps(&self, need: &mut impl FnMut(bool, String)) {
        let owed = load_tests_required(self.tier);
        let lt = &self.load_tests;
        need(
            !owed || lt.required,
            format!(
                "tier {} requires load tests, and load_tests.required is false",
                self.tier
            ),
        );
        need(
            lt.required || !lt.why.trim().is_empty(),
            "load_tests.required is false and gives no `why`".to_string(),
        );
        need(
            !lt.required || !lt.results.is_empty(),
            "load_tests.results is empty".to_string(),
        );
        if lt.required {
            for r in &lt.results {
                let run = !r.run.trim().is_empty() && r.head == self.combined_head;
                need(
                    run && r.result == "pass",
                    format!(
                        "load test `{}` names no run on the combined head that passed",
                        r.name
                    ),
                );
            }
        }
    }

    fn review_gaps(&self, live: &Live<'_>, need: &mut impl FnMut(bool, String)) {
        let r = &self.review;
        need(
            r.head == self.combined_head,
            "review.head is not the combined head".to_string(),
        );
        need(
            !r.comment.trim().is_empty(),
            "review.comment is empty".to_string(),
        );
        let stated = CLEARING_VERDICTS
            .iter()
            .find(|(w, _)| *w == r.verdict)
            .map(|(_, v)| *v);
        need(
            stated.is_some() && stated == live.verdict_on_head,
            format!(
                "review.verdict `{}` is not the critic verdict pinned to the head",
                r.verdict
            ),
        );
    }

    /// `grouped_at` as a time, once [`Self::gaps`] accepted it.
    pub(crate) fn grouped(&self) -> Option<DateTime<Utc>> {
        stamp(&self.grouped_at)
    }

    /// Whether PR `n` is a member or excluded with a reason.
    pub(crate) fn covers(&self, n: u64) -> bool {
        self.members.iter().any(|m| m.number == n) || self.excluded.iter().any(|e| e.number == n)
    }

    /// The record as the squash commit body carries it.
    ///
    /// Test: `pr_14782_a_complete_current_record_merges_and_lands_in_the_body`.
    pub(crate) fn render(&self) -> String {
        let json =
            serde_json::to_string_pretty(self).unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"));
        format!("Batch record (#14782):\n\n{MARKER}\n```json\n{json}\n```")
    }
}

/// An RFC 3339 time as UTC.
pub(crate) fn stamp(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw.trim())
        .ok()
        .map(|t| t.with_timezone(&Utc))
}
