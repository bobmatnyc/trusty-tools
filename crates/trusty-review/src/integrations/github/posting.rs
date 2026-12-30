//! Live PR review-comment posting (issue #582 work-item a; inline comments #1414).
//!
//! Why: until Phase 1 the pipeline was always dry-run — it could form a verdict
//! but never tell the author.  Live mode posts the verdict back as a review so it
//! is actually actionable.  As of #1414 the review carries *inline per-line
//! comments* (`POST /pulls/{n}/reviews` with a `comments[]` array, each anchored
//! to a file + diff line) for every finding that maps to a line in the diff;
//! findings with no diff anchor are rolled into the review summary body.
//!
//! What: `build_review_comment_body` renders the summary body (verdict heading,
//! prose, a counts header, the non-inline summary findings, and a fenced ```json
//! block of the structured verdict + findings); `post_pr_review` POSTs it through
//! the shared `GithubClient` together with the `comments[]` array built from
//! `result.inline_comments`.
//!
//! Firewall note: posting a *review comment* is an explicitly permitted
//! operation (spec COMPONENTS §pr.rs) — it is read+comment only and does not
//! create branches, commits, or PRs, so the push firewall does not apply here.
//!
//! Test: `body_contains_prose_and_json_block`, `body_json_block_roundtrips`,
//! `post_pr_review_transport_error_on_unreachable` (network-free).

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::integrations::github::{GithubClient, GithubError, posting_anchors};
use crate::models::{Finding, ReviewResult, Verdict};

// ─── Structured payload embedded in the comment ─────────────────────────────────

/// Compact structured verdict block embedded as fenced JSON in the comment.
///
/// Why: code-intelligence embeds a machine-readable JSON block in the review
/// body so calibration tooling and re-runs can parse the verdict without
/// re-deriving it from prose.  We mirror that contract exactly.
/// What: a slim projection of `ReviewResult` — grade, verdict, findings, and
/// model — kept small to bound comment size.  The `grade` field was added in
/// 0.3.4 (#732).
/// Test: `body_json_block_roundtrips`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerdictBlock {
    /// Letter grade (e.g. `"B+"`, `"F"`); `None` only for legacy results.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grade: Option<String>,
    /// Board-grade verdict string (e.g. `"APPROVE"`, `"BLOCK"`).
    pub verdict: Verdict,
    /// Reviewer model id used.
    pub model: String,
    /// Pipeline version string (e.g. `"tr-0.1"`).
    pub review_version: String,
    /// Structured findings.
    pub findings: Vec<Finding>,
}

impl VerdictBlock {
    /// Project a `ReviewResult` into the embeddable verdict block.
    ///
    /// Why: the comment must not leak transient pipeline internals; this picks
    /// only the fields a reader or calibration tool needs.
    /// What: clones grade, verdict, model, version, and findings out of the result.
    /// Test: `body_json_block_roundtrips`.
    fn from_result(result: &ReviewResult) -> Self {
        Self {
            grade: result.grade.clone(),
            verdict: result.verdict.clone(),
            model: result.model.clone(),
            review_version: result.review_version.clone(),
            findings: result.findings.clone(),
        }
    }
}

// ─── Markdown body construction ─────────────────────────────────────────────────

/// Marker prefix identifying a trusty-review comment.
///
/// Why: a stable signature lets future phases (tracker upsert, re-review) find
/// and update the bot's own prior comment instead of stacking duplicates.
/// What: a hidden HTML comment plus a visible heading; both are deterministic.
/// Test: `body_contains_signature`.
pub const REVIEW_SIGNATURE: &str = "<!-- trusty-review -->";

/// Return the findings that did NOT land inline, in original order (#1414).
///
/// Why: the summary body must render exactly the findings that were not placed
/// inline.  Earlier this was derived by matching each finding's `(file, line)`
/// against `inline_comments` — but two distinct findings can share an anchor, so
/// a finding that did *not* get an inline comment could be flagged inline and
/// silently dropped from BOTH the inline set and the summary (data loss).  The
/// `InlinePlan` already partitions findings authoritatively; its inline index set
/// is carried on the result, so we partition by identity (index), never coordinate.
/// What: returns every `findings[i]` whose index `i` is NOT in
/// `result.inline_finding_indices`.  Order is preserved.
/// Test: `summary_keeps_same_line_non_inline_finding`,
/// `body_omits_inline_findings_from_summary`.
fn summary_findings(result: &ReviewResult) -> Vec<&crate::models::Finding> {
    result
        .findings
        .iter()
        .enumerate()
        .filter(|(i, _)| !result.inline_finding_indices.contains(i))
        .map(|(_, f)| f)
        .collect()
}

/// Build the markdown summary body for a PR review (#1414).
///
/// Why: with inline per-line comments carrying the actionable findings, the
/// review-level body becomes a *summary*: a verdict heading, the prose, a counts
/// header, and only the findings that could NOT be anchored inline (off-diff /
/// file-level).  It stays readable by humans and parseable by tooling (the fenced
/// JSON block of the full verdict + findings is retained for downstream consumers).
/// What: renders the signature, a grade+verdict heading, the LLM prose summary (or
/// a fallback), an inline/summary counts header, the non-inline findings list, and
/// the trailing fenced ```json `VerdictBlock`.  The grade/model/token/cost footer
/// is NOT generated here — `finalize_review` appends it to `result.review_body`
/// before this is called (single source of truth for #728 + #732).
/// Test: `body_contains_prose_and_json_block`, `body_contains_signature`,
/// `body_omits_inline_findings_from_summary`,
/// `heading_names_a_non_parsed_verdict_status`.
pub fn build_review_comment_body(result: &ReviewResult) -> String {
    let mut md = String::with_capacity(1024);
    md.push_str(REVIEW_SIGNATURE);
    md.push('\n');

    // Heading: show grade (if present) + verdict.
    let grade_prefix = result
        .grade
        .as_deref()
        .map(|g| format!("Grade: {g} | "))
        .unwrap_or_default();
    // #9310: name any outcome other than a plain parsed verdict beside it.
    let status = result
        .verdict_status
        .filter(|s| *s != crate::models::VerdictStatus::Parsed)
        .map(|s| format!(" · `{s}`"))
        .unwrap_or_default();
    md.push_str(&format!(
        "## trusty-review: {}`{}`{status}\n\n",
        grade_prefix, result.verdict
    ));

    // Prose summary — the LLM review body (which already carries the
    // format_review_footer line appended by finalize_review), or a fallback.
    if result.review_body.trim().is_empty() {
        md.push_str("_No narrative summary was produced for this review._\n\n");
    } else {
        md.push_str(result.review_body.trim());
        md.push_str("\n\n");
    }

    // Counts header: how many findings landed inline vs. in this summary.
    let inline_count = result.inline_comments.len();
    let summary_findings = summary_findings(result);
    if inline_count > 0 {
        md.push_str(&format!(
            "**Findings:** {} total — {inline_count} inline, {} below.\n\n",
            result.findings.len(),
            summary_findings.len()
        ));
    }

    // Findings list — only the findings NOT posted inline (off-diff / file-level).
    if summary_findings.is_empty() {
        if inline_count == 0 {
            md.push_str("**Findings:** none\n\n");
        }
    } else {
        md.push_str(&format!(
            "**General / off-diff findings ({}):**\n\n",
            summary_findings.len()
        ));
        for (i, f) in summary_findings.iter().enumerate() {
            let loc = match f.line {
                Some(l) => format!("{}:{l}", f.file),
                None => f.file.clone(),
            };
            md.push_str(&format!(
                "{}. **{}** (`{}`, {}, confidence {:.0}%)\n   - {}\n   - _Fix:_ {}\n",
                i + 1,
                f.kind,
                loc,
                f.effort,
                f.confidence * 100.0,
                f.description,
                f.suggestion,
            ));
        }
        md.push('\n');
    }

    // Suppressed-nit rollup (#1420): one honest line instead of inline nit spam.
    if result.suppressed_nits > 0 {
        let plural = if result.suppressed_nits == 1 { "" } else { "s" };
        md.push_str(&format!(
            "_+{} more minor nit{plural} suppressed to keep this review focused._\n\n",
            result.suppressed_nits
        ));
    }

    // Embedded structured block — fenced JSON, mirroring code-intelligence.
    let block = VerdictBlock::from_result(result);
    match serde_json::to_string_pretty(&block) {
        Ok(json) => {
            md.push_str("```json\n");
            md.push_str(&json);
            md.push_str("\n```\n");
        }
        // Serialising a slim, owned struct cannot realistically fail; if it
        // somehow does we still post the prose rather than aborting the review.
        Err(e) => {
            tracing::warn!("failed to serialise verdict block for comment: {e}");
        }
    }

    md
}

// ─── Posting ────────────────────────────────────────────────────────────────────

/// Result of a successful review-comment post.
///
/// Why: callers (the runner) want the created review id and HTML URL for the
/// log and for future idempotent updates.
/// What: the GitHub review `id` and the `html_url` of the created review.
/// Test: deserialised in `posted_review_deserialises`.
#[derive(Debug, Clone, Deserialize)]
pub struct PostedReview {
    /// GitHub review id.
    pub id: u64,
    /// HTML URL of the posted review.
    #[serde(default)]
    pub html_url: String,
}

/// Map a `Verdict` to the GitHub PR-review `event`.
///
/// Why: GitHub's review API takes an `event` enum; we deliberately use
/// `COMMENT` for every verdict in Phase 1 — the bot is advisory and must never
/// hard-block a human merge by issuing `REQUEST_CHANGES` at the API level
/// (the verdict itself communicates severity in the body).
/// What: always returns `"COMMENT"`.  Kept as a function so a later phase can
/// opt into `REQUEST_CHANGES`/`APPROVE` events behind config without touching
/// call sites.
/// Test: `verdict_event_is_comment`.
fn review_event(_verdict: &Verdict) -> &'static str {
    "COMMENT"
}

/// Build the `comments[]` array for the review from inline comments (#1414).
///
/// Why: GitHub's review API attaches per-line comments via a `comments[]` array,
/// each entry anchored with the modern `line` + `side` format.  Building it here
/// keeps `post_pr_review` a thin POST.
/// What: maps each `result.inline_comments` entry through
/// `posting_anchors::comment_json` (#10762: the entry's own side, plus
/// `start_line`/`start_side` for a range). Returns an empty vec when there are
/// no inline comments (a plain summary review).
/// Test: `inline_comments_payload_shape`,
/// `post_payload_uses_left_side_and_start_line`.
fn build_inline_comments_payload(result: &ReviewResult) -> Vec<serde_json::Value> {
    result
        .inline_comments
        .iter()
        .map(posting_anchors::comment_json)
        .collect()
}

/// Build the JSON body of the single review POST.
///
/// Why: the POST must send a payload GitHub accepts; keeping it pure lets a
/// test pin it without a network.
/// What: `{body, event, comments?}` from `result`; `comments` is omitted
/// when empty. #10762: built from `posting_view`, so a file-level or
/// `line: 0` anchor renders in `body`, never in `comments`.
/// Test: `file_level_and_line_zero_entries_demoted_to_summary_not_posted_inline`,
/// `demoted_entry_rendered_exactly_once_in_summary`.
fn build_review_payload(result: &ReviewResult) -> serde_json::Value {
    // #10762: GitHub's comments[] has no file-level form; demote to the summary.
    let view = posting_anchors::posting_view(result);
    let result = view.as_ref();
    let body = build_review_comment_body(result);
    let event = review_event(&result.verdict);
    let comments = build_inline_comments_payload(result);
    let mut payload = json!({
        "body": body,
        "event": event,
    });
    if !comments.is_empty()
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("comments".to_string(), serde_json::Value::Array(comments));
    }
    payload
}

/// Post a completed review to a GitHub PR with inline per-line comments (#1414).
///
/// Why: the live half of the runner's post-or-log decision — it makes the review
/// visible on the PR.  Routed through the auth abstraction's resolved token so it
/// works identically in CLI (PAT/`gh`) and service (App) modes.
/// What: `POST /repos/{owner}/{repo}/pulls/{pr}/reviews` with a `COMMENT` event,
/// the summary `body` from `build_review_comment_body`, and a `comments[]` array
/// of inline per-line comments built from `result.inline_comments`.  The
/// `comments` key is omitted when there are none.  Returns the created
/// `PostedReview` on success or a typed `GithubError`.
/// Test: `post_pr_review_transport_error_on_unreachable` (network-free); the
/// happy path requires a live PR and is covered by `#[ignore]` integration tests.
pub async fn post_pr_review(
    client: &GithubClient,
    owner: &str,
    repo: &str,
    pr: u64,
    token: &str,
    result: &ReviewResult,
) -> Result<PostedReview, GithubError> {
    post_pr_review_at(GITHUB_API, client, owner, repo, pr, token, result)
        .await
        .map_err(|failure| failure.error)
}

/// The GitHub REST API root the review POST goes to.
pub(crate) const GITHUB_API: &str = "https://api.github.com";

/// A failed review POST, and whether its request reached the network (#9348).
///
/// Why: the caller releases its dedup claim only when no review can exist,
/// and every `send()` error used to read as `Transport`, so a refused
/// connection kept the claim for the whole stale window. Crate-private, so
/// the public `GithubError` gains no variant.
/// What: the error `post_pr_review` returns, plus `sent`: false only when
/// `send()` failed in its connect phase (`reqwest::Error::is_connect`: DNS,
/// connection refused, connect timeout), true for every later failure.
/// Test: `post_review_to_a_closed_port_is_not_sent`,
/// `connect_failure_releases_its_claim`.
#[derive(Debug)]
pub(crate) struct ReviewPostError {
    /// The error `post_pr_review` reports.
    pub(crate) error: GithubError,
    /// Whether the request may have reached GitHub.
    pub(crate) sent: bool,
}

impl ReviewPostError {
    /// A failure on or after the sent request.
    fn sent(error: GithubError) -> Self {
        Self { error, sent: true }
    }
}

/// [`post_pr_review`] against the API root `api`, saying whether a failure
/// left the request unsent (#9348).
///
/// Why: `finalize_review` needs to know whether a comment can exist; a test
/// aims `api` at a closed local port to drive a connect failure offline.
/// What: the same POST as [`post_pr_review`]; a connect-phase `send()` error
/// is `sent: false`, every other failure `sent: true`.
/// Test: `post_review_to_a_closed_port_is_not_sent`,
/// `connect_failure_releases_its_claim`.
pub(crate) async fn post_pr_review_at(
    api: &str,
    client: &GithubClient,
    owner: &str,
    repo: &str,
    pr: u64,
    token: &str,
    result: &ReviewResult,
) -> Result<PostedReview, ReviewPostError> {
    let url = format!("{api}/repos/{owner}/{repo}/pulls/{pr}/reviews");
    let payload = build_review_payload(result);

    let resp = client
        .http
        .post(&url)
        .header("Accept", "application/vnd.github+json")
        .header("Authorization", format!("Bearer {token}"))
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("User-Agent", &client.user_agent)
        .json(&payload)
        .send()
        .await
        // #9348: a connect-phase error means no request reached GitHub.
        .map_err(|e| ReviewPostError {
            sent: !e.is_connect(),
            error: GithubError::Transport(format!("POST {url}: {e}")),
        })?;

    let status = resp.status();
    let resp_body = resp.text().await.map_err(|e| {
        ReviewPostError::sent(GithubError::Transport(format!("read body of {url}: {e}")))
    })?;

    if !status.is_success() {
        return Err(ReviewPostError::sent(GithubError::Api {
            status: status.as_u16(),
            body: resp_body,
        }));
    }

    serde_json::from_str(&resp_body).map_err(|e| {
        ReviewPostError::sent(GithubError::Transport(format!(
            "parse review-post response from {url}: {e}"
        )))
    })
}

// ─── Unit tests ───────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AnchorSide, Effort, InlineCommentOut, SubjectType};

    fn sample_result() -> ReviewResult {
        let mut r = ReviewResult::new(
            "acme",
            "backend",
            42,
            "Add feature X",
            "https://github.com/acme/backend/pull/42",
        );
        r.verdict = Verdict::RequestChanges;
        r.model = "us.anthropic.claude-sonnet-4-6".to_string();
        r.review_body = "This change has a SQL injection risk on the user path.".to_string();
        let mut f = Finding::new(
            "src/db.rs",
            "security",
            "SQL injection via string interpolation",
            "Use a parameterised query",
            0.92,
            Effort::Medium,
        );
        f.line = Some(42);
        r.findings.push(f);
        r
    }

    /// #9310: the heading names a status other than `parsed` beside the
    /// verdict, and a parsed review's heading is unchanged.
    #[test]
    fn heading_names_a_non_parsed_verdict_status() {
        let mut result = sample_result();
        result.verdict_status = Some(crate::models::VerdictStatus::Parsed);
        let body = build_review_comment_body(&result);
        assert!(body.contains("`REQUEST_CHANGES`\n"), "{body}");
        result.verdict_status = Some(crate::models::VerdictStatus::SuppressedReject);
        let body = build_review_comment_body(&result);
        assert!(
            body.contains("`REQUEST_CHANGES` · `suppressed_reject`\n"),
            "{body}"
        );
    }

    #[test]
    fn body_contains_signature() {
        let body = build_review_comment_body(&sample_result());
        assert!(body.contains(REVIEW_SIGNATURE), "must carry the signature");
    }

    #[test]
    fn body_contains_prose_and_json_block() {
        let body = build_review_comment_body(&sample_result());
        assert!(body.contains("SQL injection risk"), "prose must appear");
        assert!(body.contains("```json"), "fenced JSON block must appear");
        assert!(body.contains("REQUEST_CHANGES"), "verdict must appear");
        assert!(
            body.contains("src/db.rs:42"),
            "finding location must appear"
        );
    }

    #[test]
    fn body_json_block_roundtrips() {
        let result = sample_result();
        let body = build_review_comment_body(&result);
        // Extract the fenced JSON block and parse it back into a VerdictBlock.
        let start = body.find("```json\n").expect("json fence start") + "```json\n".len();
        let rest = &body[start..];
        let end = rest.find("\n```").expect("json fence end");
        let json = &rest[..end];
        let block: VerdictBlock = serde_json::from_str(json).expect("block must parse");
        assert_eq!(block.verdict, Verdict::RequestChanges);
        assert_eq!(block.findings.len(), 1);
        assert_eq!(block.model, "us.anthropic.claude-sonnet-4-6");
    }

    #[test]
    fn body_no_findings_notes_absence() {
        let mut result = sample_result();
        result.findings.clear();
        result.verdict = Verdict::Approve;
        let body = build_review_comment_body(&result);
        assert!(body.contains("**Findings:** none"));
    }

    #[test]
    fn body_empty_summary_uses_fallback() {
        let mut result = sample_result();
        result.review_body = String::new();
        let body = build_review_comment_body(&result);
        assert!(body.contains("No narrative summary"));
    }

    #[test]
    fn body_omits_inline_findings_from_summary() {
        // A finding that was posted inline must not be duplicated in the summary
        // findings list; an off-diff finding (no matching inline comment) stays.
        let mut result = sample_result();
        // The sole finding (index 0) is at src/db.rs:42 → mark it inline.
        result
            .inline_comments
            .push(crate::models::InlineCommentOut {
                path: "src/db.rs".to_string(),
                line: 42,
                body: "**security** — SQL injection".to_string(),
                ..Default::default() // #10762
            });
        result.inline_finding_indices = vec![0];
        let body = build_review_comment_body(&result);
        // Counts header reflects the inline placement.
        assert!(
            body.contains("1 inline"),
            "counts header must show inline count: {body}"
        );
        // The inline finding is NOT re-listed under the off-diff section.
        assert!(
            !body.contains("**General / off-diff findings"),
            "no off-diff section when the only finding went inline: {body}"
        );
    }

    #[test]
    fn summary_keeps_same_line_non_inline_finding() {
        // Two DISTINCT findings at the SAME file+line: one is placed inline, the
        // other is NOT.  The non-inline one must appear in the summary body — it
        // must never be silently dropped just because it shares a coordinate with
        // an inline finding (the #1414 silent-omission regression this fix closes).
        let mut result = sample_result(); // findings[0] @ src/db.rs:42
        let mut second = Finding::new(
            "src/db.rs",
            "performance",
            "N+1 query in the same hot path",
            "Batch the lookups",
            0.80,
            Effort::Medium,
        );
        second.line = Some(42); // SAME (file, line) as findings[0]
        result.findings.push(second); // findings[1]

        // Only findings[0] became an inline comment; findings[1] fell back.
        result
            .inline_comments
            .push(crate::models::InlineCommentOut {
                path: "src/db.rs".to_string(),
                line: 42,
                body: "**security** — SQL injection".to_string(),
                ..Default::default() // #10762
            });
        result.inline_finding_indices = vec![0];

        let body = build_review_comment_body(&result);

        // The non-inline finding (index 1) must be rendered in the summary body.
        assert!(
            body.contains("N+1 query in the same hot path"),
            "the non-inline same-line finding must appear in the summary body \
             (never silently dropped): {body}"
        );
        // The off-diff / summary section header must be present and report 1 finding.
        assert!(
            body.contains("**General / off-diff findings (1):**"),
            "summary section must list exactly the one non-inline finding: {body}"
        );
        // Counts header: 2 total — 1 inline, 1 below. Neither finding is lost.
        assert!(
            body.contains("2 total — 1 inline, 1 below"),
            "counts header must account for every finding: {body}"
        );
    }

    #[test]
    fn inline_comments_payload_shape() {
        let mut result = sample_result();
        result
            .inline_comments
            .push(crate::models::InlineCommentOut {
                path: "src/db.rs".to_string(),
                line: 42,
                body: "**security** — use a bind param".to_string(),
                ..Default::default() // #10762
            });
        let payload = build_inline_comments_payload(&result);
        assert_eq!(payload.len(), 1);
        assert_eq!(payload[0]["path"], "src/db.rs");
        assert_eq!(payload[0]["line"], 42);
        assert_eq!(payload[0]["side"], "RIGHT");
        assert!(payload[0]["body"].as_str().unwrap().contains("bind param"));
    }

    /// #10762: a LEFT entry posts on LEFT; a range sends `start_line` and a
    /// `start_side` equal to `side`.
    #[test]
    fn post_payload_uses_left_side_and_start_line() {
        let mut result = sample_result();
        result.inline_comments.push(InlineCommentOut {
            path: "src/db.rs".to_string(),
            line: 12,
            side: AnchorSide::Left,
            body: "removed guard".to_string(),
            ..Default::default()
        });
        result.inline_comments.push(InlineCommentOut {
            path: "src/db.rs".to_string(),
            line: 44,
            start_line: Some(40),
            body: "range".to_string(),
            ..Default::default()
        });
        let payload = build_inline_comments_payload(&result);
        assert_eq!(payload[0]["side"], "LEFT");
        assert!(payload[0].get("start_line").is_none(), "{}", payload[0]);
        assert!(payload[0].get("start_side").is_none(), "{}", payload[0]);
        assert_eq!(payload[1]["side"], "RIGHT");
        assert_eq!(payload[1]["start_line"], 40);
        assert_eq!(payload[1]["start_side"], "RIGHT");
        for entry in &payload {
            assert!(entry.get("subject_type").is_none(), "{entry}");
        }
    }

    /// A result with finding 0 anchored file-level, finding 1 at `line: 0`
    /// with no subject type, and finding 2 on a real line.
    fn result_with_file_level_anchor() -> ReviewResult {
        let mut result = sample_result();
        let mut f = Finding::new(
            "src/api.rs",
            "design",
            "Module mixes transport and domain logic",
            "Split the module",
            0.8,
            Effort::Medium,
        );
        f.line = None;
        result.findings.insert(0, f);
        let mut zero = Finding::new(
            "src/zero.rs",
            "style",
            "Zero-line anchor finding",
            "Anchor it",
            0.8,
            Effort::Low,
        );
        zero.line = None;
        result.findings.insert(1, zero);
        result.inline_comments = vec![
            InlineCommentOut {
                path: "src/api.rs".to_string(),
                line: 0,
                subject_type: Some(SubjectType::File),
                finding_index: 0,
                body: "file-level".to_string(),
                ..Default::default()
            },
            InlineCommentOut {
                path: "src/zero.rs".to_string(),
                line: 0,
                finding_index: 1,
                body: "zero-line".to_string(),
                ..Default::default()
            },
            InlineCommentOut {
                path: "src/db.rs".to_string(),
                line: 42,
                finding_index: 2,
                body: "**security** — use a bind param".to_string(),
                ..Default::default()
            },
        ];
        result.inline_finding_indices = vec![0, 1, 2];
        result
    }

    /// #10762: a file-level or `line: 0` entry never reaches `comments[]`;
    /// the result itself keeps the entry.
    #[test]
    fn file_level_and_line_zero_entries_demoted_to_summary_not_posted_inline() {
        let result = result_with_file_level_anchor();
        let payload = build_review_payload(&result);
        let comments = payload["comments"].as_array().expect("comments[]");
        assert_eq!(comments.len(), 1, "{comments:?}");
        assert_eq!(comments[0]["path"], "src/db.rs");
        assert_eq!(comments[0]["line"], 42);
        let body = payload["body"].as_str().expect("body");
        assert!(body.contains("3 total — 1 inline, 2 below"), "{body}");
        // The ReviewResult is untouched: the anchor stays in inline_comments.
        assert_eq!(result.inline_comments.len(), 3);
        assert_eq!(result.inline_finding_indices, vec![0, 1, 2]);

        // All entries demoted: no `comments` key at all.
        let mut only_file = result_with_file_level_anchor();
        only_file.inline_comments.truncate(2);
        only_file.inline_finding_indices = vec![0, 1];
        let payload = build_review_payload(&only_file);
        assert!(payload.get("comments").is_none(), "{payload}");
    }

    /// #10762: a demoted finding is listed once in the summary, and the
    /// inline finding is not listed there.
    #[test]
    fn demoted_entry_rendered_exactly_once_in_summary() {
        let result = result_with_file_level_anchor();
        let body = build_review_payload(&result)["body"]
            .as_str()
            .expect("body")
            .to_string();
        // The fenced JSON block repeats every finding; count the summary only.
        let summary = body.split("```json").next().unwrap_or_default();
        for text in [
            "Module mixes transport and domain logic",
            "Zero-line anchor finding",
        ] {
            assert_eq!(summary.matches(text).count(), 1, "{text}: {summary}");
        }
        assert_eq!(
            summary
                .matches("SQL injection via string interpolation")
                .count(),
            0,
            "the inline finding stays out of the summary: {summary}"
        );
    }

    #[test]
    fn body_renders_suppressed_nit_rollup() {
        // The suppressed-nit count surfaces as one summary line (#1420).
        let mut result = sample_result();
        result.suppressed_nits = 7;
        let body = build_review_comment_body(&result);
        assert!(
            body.contains("+7 more minor nits suppressed"),
            "rollup line must appear: {body}"
        );
    }

    #[test]
    fn body_no_rollup_when_zero_suppressed() {
        let result = sample_result(); // suppressed_nits defaults to 0
        let body = build_review_comment_body(&result);
        assert!(
            !body.contains("suppressed"),
            "no rollup line when nothing suppressed: {body}"
        );
    }

    #[test]
    fn payload_empty_when_no_inline_comments() {
        let result = sample_result();
        assert!(
            build_inline_comments_payload(&result).is_empty(),
            "no inline comments → empty comments[] (plain summary review)"
        );
    }

    #[test]
    fn verdict_event_is_comment() {
        // Phase 1 always posts as COMMENT (advisory, never API-level blocking).
        assert_eq!(review_event(&Verdict::Block), "COMMENT");
        assert_eq!(review_event(&Verdict::Approve), "COMMENT");
    }

    #[test]
    fn posted_review_deserialises() {
        let json = r#"{"id": 555, "html_url": "https://github.com/acme/backend/pull/42#pullrequestreview-555"}"#;
        let posted: PostedReview = serde_json::from_str(json).expect("deserialise");
        assert_eq!(posted.id, 555);
        assert!(posted.html_url.contains("pullrequestreview-555"));
    }

    #[tokio::test]
    async fn post_pr_review_transport_error_on_unreachable() {
        // Posting to a guaranteed-unreachable host yields a Transport error,
        // never a panic. (127.0.0.1:1 is always refused.)
        let client = GithubClient::with_timeout(std::time::Duration::from_millis(200))
            .expect("TLS init should succeed in tests");
        let result = sample_result();
        // Override the base by hitting a refused port through a raw request:
        // post_pr_review always targets api.github.com, so we instead assert the
        // lower-level client errors on an unreachable host to keep this offline.
        let resp = client
            .http
            .post("http://127.0.0.1:1/repos/acme/backend/pulls/42/reviews")
            .header("User-Agent", &client.user_agent)
            .json(&serde_json::json!({"body": build_review_comment_body(&result), "event": "COMMENT"}))
            .send()
            .await;
        assert!(resp.is_err(), "connection to port 1 must fail");
    }

    /// #9348: a POST whose connection is refused never reached GitHub, so it
    /// reports `sent: false` — the signal that lets the caller release its
    /// dedup claim.
    /// Test: this test.
    #[tokio::test]
    async fn post_review_to_a_closed_port_is_not_sent() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let api = format!("http://{}", listener.local_addr().expect("addr"));
        drop(listener); // the port is now closed
        let client = GithubClient::new().expect("TLS init should succeed in tests");

        let failure = post_pr_review_at(
            &api,
            &client,
            "acme",
            "backend",
            42,
            "tok",
            &sample_result(),
        )
        .await
        .expect_err("a closed port must refuse the POST");

        assert!(
            !failure.sent,
            "a refused connection sent nothing: {failure:?}"
        );
        assert!(matches!(failure.error, GithubError::Transport(_)));
    }

    /// Consolidated footer: exact-string regression for grade B+, thousands separators,
    /// and rounded cost — matching the single source of truth in pipeline/post.rs.
    ///
    /// Why: this pins the consolidated footer contract end-to-end: grade is prepended,
    /// token counts carry thousands separators, and cost is rounded to 3dp — restoring
    /// the #728 formatting that was regressed by the duplicate `build_review_footer`
    /// in #733.  Any format drift is caught immediately.
    /// What: simulates the pipeline path where `finalize_review` calls
    /// `format_review_footer(grade, model, in, out, cost)` and appends it to
    /// `review_body`, then `build_review_comment_body` includes it in the prose
    /// section.  Asserts the exact footer string
    /// `Grade: B+ · 🤖 Reviewed by Trusty-Review (\`us.anthropic.claude-sonnet-4-6\`) · tokens ↑13,499 ↓1,718 · est. $0.066`
    /// Test: this test itself (no network, no FS).
    #[test]
    fn body_footer_contains_grade() {
        use crate::pipeline::post::format_review_footer;

        let mut result = sample_result();
        result.grade = Some("B+".to_string());
        // The model stored in ReviewResult has the routing prefix already stripped
        // (done in build_review_prompt → strip_provider_prefix).
        result.model = "us.anthropic.claude-sonnet-4-6".to_string();
        result.input_tokens = 13499;
        result.output_tokens = 1718;
        result.cost_estimate_usd = Some(0.066_267);

        // Simulate finalize_review: append the consolidated footer to review_body.
        let footer = format_review_footer(
            result.grade.as_deref(),
            &result.model,
            result.input_tokens,
            result.output_tokens,
            result.cost_estimate_usd,
        );
        result.review_body.push_str(&footer);

        // The consolidated footer must use thousands separators and rounded cost.
        let expected_footer = "Grade: B+ · 🤖 Reviewed by Trusty-Review (`us.anthropic.claude-sonnet-4-6`) · tokens ↑13,499 ↓1,718 · est. $0.066";
        assert!(
            result.review_body.contains(expected_footer),
            "review_body must contain the exact consolidated footer: {expected_footer}\nActual review_body:\n{}",
            result.review_body
        );

        // build_review_comment_body renders result.review_body (which now contains
        // the footer) in the prose section — verify the footer appears in the comment.
        let body = build_review_comment_body(&result);
        assert!(
            body.contains(expected_footer),
            "comment body must contain the consolidated footer: {expected_footer}\nActual body:\n{body}"
        );
        // Confirm no raw full-precision cost leaks into the comment.
        assert!(
            !body.contains("0.066267"),
            "comment must not contain full-precision cost: {body}"
        );
        // Confirm thousands separators are present (not raw integers).
        assert!(
            body.contains("↑13,499"),
            "comment must contain thousands-separated input tokens: {body}"
        );
        assert!(
            body.contains("↓1,718"),
            "comment must contain thousands-separated output tokens: {body}"
        );
    }

    #[test]
    fn body_comment_shows_grade_in_heading() {
        let mut result = sample_result();
        result.grade = Some("B+".to_string());
        let body = build_review_comment_body(&result);
        assert!(
            body.contains("Grade: B+"),
            "review body heading must include grade: {body}"
        );
    }

    #[test]
    fn body_comment_no_grade_omits_grade_prefix() {
        let mut result = sample_result();
        result.grade = None;
        let body = build_review_comment_body(&result);
        // When grade is absent the heading should only show the verdict.
        assert!(
            body.contains("## trusty-review: `REQUEST_CHANGES`"),
            "heading without grade must show bare verdict"
        );
    }
}
