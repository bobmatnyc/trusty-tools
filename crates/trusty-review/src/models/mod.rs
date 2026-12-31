//! Core data models for trusty-review.
//!
//! Why: defines the shared data shapes used by all pipeline stages and
//! stored in the review log.  Keeping them in a dedicated module ensures
//! a single authoritative definition and prevents type drift between the
//! pipeline, the LLM provider layer, and the store.
//! What: exposes `Verdict`, `Effort`, `Severity`, `VerifyOutcome`, `Finding`
//! (FixSuggestion), and `ReviewResult` — all serde-serialisable.
//! Test: `verdict_serde_roundtrip`, `review_result_serde_roundtrip`,
//! `finding_confidence_clamping`, and `finding_source_citation_roundtrip`
//! in this module.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub mod anchor; // #10762
// #9192: the optional-context ledger `run_review_with` returns.
pub mod context_source;
pub mod repo_skills; // #11899
pub mod severity; // #9310
pub mod status;
pub mod verdict_status; // #9310
pub use anchor::{AnchorSide, SubjectType, UnanchoredFinding, UnanchoredReason};
pub use context_source::{ContextItemRecord, ContextSourceRecord, SourceState};
pub use repo_skills::{LoadedSkill, RepoSkillsRecord, SkipKind, SkippedSkill};
pub use severity::Severity;
pub use status::ReviewStatus;
pub use verdict_status::VerdictStatus;

use crate::config::constants::REVIEW_VERSION;

// ─── Verdict ──────────────────────────────────────────────────────────────────

/// Review verdict tier aligned to the code-review board grades.
///
/// Why: the pipeline maps LLM output to one of these tiers to drive the
/// GitHub review action (approve vs request-changes vs block) and the
/// notification payload.  Using the same string tokens as the calibration
/// board enables clean round-trips through JSON without any conversion.
/// What: serialises to EXACT board strings — `"APPROVE"`, `"APPROVE*"`,
/// `"REQUEST_CHANGES"`, `"BLOCK"`, `"UNKNOWN"`.  Deserialises the same.
/// Display prints the same strings.
///
/// # Fail-safe policy (fail-CLOSED since #1241)
/// When the pipeline encounters a genuine parse/transport error or a truncated
/// model response, the fail-safe default is `Unknown` (fail-CLOSED).  Ticket
/// #1241 supersedes spec REV-130's original fail-OPEN `Approve`: a silent APPROVE
/// on unparseable/truncated output posts a green check for a review that never
/// happened, which is a safety hole.  `Unknown` surfaces a clear "could not
/// review" state and is never treated as a merge-approval downstream.  The model
/// *itself* also emits `Unknown` when it judges the diff too truncated to assess,
/// so the board can distinguish "clean review" from "could not assess".
///
/// Test: `verdict_serde_roundtrip`, `verdict_display`,
/// `verdict_unknown_round_trip`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Verdict {
    /// No significant concerns; the reviewer is satisfied.
    Approve,
    /// Approve with non-blocking advisory notes (a concern worth noting, but
    /// not blocking). Board grade: `APPROVE*`.
    #[serde(rename = "APPROVE*")]
    ApproveWithReservations,
    /// Reviewer requests at least one real correctness/logic change before merge.
    RequestChanges,
    /// Critical issue — build-breaking, data-corrupting, or auth-bypassing.
    /// Must not merge without explicit bypass.
    Block,
    /// The diff was too truncated or contained insufficient context for the
    /// model to assess.  Not a clean APPROVE — the reviewer could not form an
    /// opinion.  Board grade: `UNKNOWN`.
    Unknown,
}

impl Verdict {
    /// Ordinal severity for this verdict (higher = more severe).
    ///
    /// Why: the grade-derivation (`grade.rs`) and verification re-derivation
    /// (`verify.rs`) paths both need a total order over verdicts to compute the
    /// stricter-of / less-severe-of two verdicts.  Before #1357 each module
    /// carried its OWN private `verdict_ord` with an identical mapping — two
    /// copies of the same ordinal table is a maintenance hazard (drift between
    /// them would silently corrupt the floor/ceiling logic).  Centralising the
    /// mapping here makes `Verdict` the single source of truth.
    /// What: returns `APPROVE=0 < APPROVE*=1 < REQUEST_CHANGES=2 < BLOCK=3`.
    /// `Unknown=4` is a terminal state (the diff was unassessable); callers
    /// short-circuit it before any ordinal comparison, so it never participates
    /// in normal flow — the value is defined only so the match is exhaustive.
    /// Test: `verdict_ordinal_is_monotonic` in this module; exercised
    /// transitively by `grade.rs::stricter_of` and `verify.rs::verdict_min`.
    pub fn ordinal(&self) -> u8 {
        match self {
            Verdict::Approve => 0,
            Verdict::ApproveWithReservations => 1,
            Verdict::RequestChanges => 2,
            Verdict::Block => 3,
            Verdict::Unknown => 4,
        }
    }
}

impl std::fmt::Display for Verdict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Verdict::Approve => write!(f, "APPROVE"),
            Verdict::ApproveWithReservations => write!(f, "APPROVE*"),
            Verdict::RequestChanges => write!(f, "REQUEST_CHANGES"),
            Verdict::Block => write!(f, "BLOCK"),
            Verdict::Unknown => write!(f, "UNKNOWN"),
        }
    }
}

// ─── Effort ───────────────────────────────────────────────────────────────────

/// Estimated remediation effort for a finding.
///
/// Why: only Low/Medium findings are eligible for tracker-issue filing
/// (spec §07 REV-605, source-analysis §2.3).
/// What: serialised as lowercase.
/// Test: `effort_serde_roundtrip`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    /// Small change, typically under an hour.
    Low,
    /// Moderate change, typically a few hours.
    Medium,
    /// Large refactoring or cross-cutting change.
    High,
}

impl Effort {
    /// Returns `true` if this effort level is eligible for tracker-issue filing.
    ///
    /// Why: spec REV-605 restricts issue filing to Low/Medium; High efforts
    /// are noted in the review but not filed as issues automatically.
    /// What: returns `true` for `Low` and `Medium`.
    /// Test: `effort_issue_eligibility`.
    pub fn is_issue_eligible(&self) -> bool {
        matches!(self, Effort::Low | Effort::Medium)
    }
}

impl std::fmt::Display for Effort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Effort::Low => write!(f, "low"),
            Effort::Medium => write!(f, "medium"),
            Effort::High => write!(f, "high"),
        }
    }
}

// ─── Verification outcome ─────────────────────────────────────────────────────

/// Outcome of the per-finding verification round.
///
/// Why: the pipeline needs to distinguish "verified true", "refuted by LLM",
/// "refuted because of error", etc., to compute the correct verdict and emit
/// the right alarm (spec §07 REV-606, source-analysis §12.1).
/// What: `ErrorRefuted` carries the error class string so config/lifecycle
/// failures are distinguishable in logs.  As of #1876 it also covers transient
/// verifier errors (rate limit, transport, upstream 5xx) — NOT just
/// config/lifecycle failures — because both are "unable to verify", a
/// structurally different outcome from a clean model REFUTED (see
/// `pipeline::verify::verify_one`).  Only config/lifecycle errors also emit the
/// `verification_model_error` alarm signal; transient errors are expected
/// operational noise and do not alarm.
/// Test: `verify_outcome_serde_roundtrip`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyOutcome {
    /// Verifier LLM confirmed the finding is real.
    Confirmed,
    /// Verifier LLM refuted the finding.
    Refuted,
    /// Verifier call failed with a config/lifecycle error (see spec REV-340) or
    /// a transient error (rate limit / transport / upstream 5xx, #1876). The
    /// finding is excluded from the verdict floor like a refutation, but
    /// `rederive_verdict` treats it as "unable to verify" rather than a clean
    /// model REFUTED — it preserves `primary_verdict` instead of collapsing the
    /// review to APPROVE. Only config/lifecycle errors also emit the
    /// `verification_model_error` alarm.
    ErrorRefuted {
        /// Human-readable error class (e.g. `"ModelNotFound"`, `"AccessDenied"`,
        /// `"Transport"`, `"RateLimited"`, `"Upstream"`).
        error_class: String,
    },
    /// Verifier call failed due to truncation / context-length overrun.
    TruncationRefuted,
    /// The finding was below the verification confidence threshold; not sent
    /// to the verifier.
    Skipped,
    /// The finding makes a claim NOTHING in this pipeline can verify, so it was
    /// deliberately never sent to the verifier and may never be marked
    /// `Confirmed` (#4081).
    ///
    /// Why: `Confirmed` is the trust signal consumers read to decide a finding
    /// is real. A package-registry assertion ("version X does not exist", "X is
    /// deprecated") rests on the model's training-cutoff recollection, and the
    /// verifier is the SAME kind of oracle — asking it launders a stale
    /// recollection into a confirmation. Recording the un-verifiability
    /// explicitly is honest where `Skipped` (which means "below the confidence
    /// threshold") would be a lie about why the verifier was not consulted.
    /// What: set by `pipeline::claim_grounding::demote_ungrounded_registry_claims`
    /// BEFORE the verification round; `verify::select_candidates` skips any
    /// finding whose outcome is already decided, so it can never be overwritten
    /// with `Confirmed`. Unlike the refutation variants it is NOT excluded from
    /// the verdict floor — the finding survives as an advisory note (it is the
    /// demotion of `effort`/`confidence`/`code_provable` that keeps it from
    /// escalating), because "we could not check this" is not "this is false".
    Unverifiable {
        /// Human-readable reason the claim is unverifiable (e.g.
        /// `"package-registry version claim; no registry lookup performed"`).
        reason: String,
    },
}

impl VerifyOutcome {
    /// The caveat a reader is owed when a finding carrying this outcome is
    /// shown to them, or `None` when the finding stands unqualified (#5312).
    ///
    /// Why: every surface that renders a finding to a human — the summary
    /// banner (#5316), the inline PR comment (#5312) — needs the same answer to
    /// "does the pipeline stand behind this claim?", and each surface that
    /// answered it locally got it wrong once. #4212 keyed the earlier fix on the
    /// claim's *subject*, which covered only the subjects already burned; the
    /// recurrence on the inline surface is what that costs. Keying on the
    /// finding's own recorded epistemic outcome is subject-agnostic, and living
    /// on the outcome itself means a new renderer asks the finding rather than
    /// reimplementing the judgment.
    /// What: exhaustive match — deliberately no `_` arm, so a new
    /// `VerifyOutcome` variant cannot render as an unqualified claim by
    /// default; the compiler forces the decision here. `Refuted` is the only
    /// disproof; the two error variants mean "unable to verify" (#726, #1876)
    /// and say so rather than claiming the finding is wrong. `Confirmed` and
    /// `Skipped` return `None` — `Skipped` means the finding never cleared the
    /// candidate-confidence floor, the same state as the `verified: None`
    /// majority, and marking it would mark nearly every finding.
    /// Test: `caveat_refuted_is_a_disproof`,
    /// `caveat_error_refuted_is_unable_to_verify`,
    /// `caveat_confirmed_and_skipped_are_unqualified`.
    pub(crate) fn reader_caveat(&self) -> Option<String> {
        match self {
            Self::Confirmed | Self::Skipped => None,
            Self::Refuted => Some(
                "the verifier examined this claim and REFUTED it — it does not support the \
                 verdict and is not a merge blocker."
                    .to_string(),
            ),
            Self::ErrorRefuted { error_class } => Some(format!(
                "the verifier could not be reached ({error_class}), so this claim is \
                 UNVERIFIED — it was not disproved, and it was not confirmed either."
            )),
            Self::TruncationRefuted => Some(
                "the verifier's response was truncated, so this claim is UNVERIFIED — it was \
                 not disproved, and it was not confirmed either."
                    .to_string(),
            ),
            Self::Unverifiable { reason } => {
                Some(format!("this claim was never verified — {reason}"))
            }
        }
    }

    /// Does this outcome mean nothing ever rendered a judgment on the finding?
    ///
    /// Why (#4459): a consumer deciding whether to trust a review needs one
    /// number for "how much of this went unchecked", and every surface that
    /// answered it locally answered it differently. Counting is what makes the
    /// unable-to-verify case visible instead of silent — a review where the
    /// verifier was unreachable for most findings must not read the same as one
    /// where it examined them all.
    /// What: exhaustive match, no `_` arm, so a new variant forces the decision
    /// here. True for the three unreachable/unchecked outcomes; false for
    /// `Confirmed`, `Refuted` (the verifier DID judge), and `Skipped` (below the
    /// candidate floor — never a question that was asked).
    /// Test: `is_unverified_covers_every_unable_to_verify_outcome`.
    pub fn is_unverified(&self) -> bool {
        match self {
            Self::Confirmed | Self::Refuted | Self::Skipped => false,
            Self::ErrorRefuted { .. } | Self::TruncationRefuted | Self::Unverifiable { .. } => true,
        }
    }
}

// ─── Finding category ──────────────────────────────────────────────────────────

/// The axis a finding speaks to: code correctness vs. intent/method conformance.
///
/// Why: the intent/method-conformance back gate (DOC-15, `SPEC-CONFORMANCE-02`,
/// #1359) adds a second, distinct *kind* of finding — one that flags a diff
/// **contradicting an explicit method the ticket/spec stated**, separate from a
/// correctness bug.  The two must be distinguishable so the verdict floor can
/// treat them differently: a conformance divergence caps at `REQUEST_CHANGES`
/// and NEVER drives `BLOCK` (BLOCK is reserved for correctness/safety), whereas a
/// correctness finding floors normally.  Threading a category through the finding
/// model is the minimal way to carry that distinction from the LLM JSON all the
/// way to `grade::severity_floor`.
/// What: a four-variant enum serialised kebab-case (`"correctness"` /
/// `"method-conformance"` / `"test-coverage"` / `"style"`).  It is
/// `#[serde(default)]` (→ `Correctness`) wherever it appears so pre-#1359
/// fixtures and LLM responses that omit `category` still deserialise unchanged
/// (back-compat — every legacy finding is a correctness finding).  The
/// `TestCoverage` variant was added in #1418, `Style` in #3474.
///
/// `#[non_exhaustive]` (#3474): adding `Style` was already a breaking change for
/// an exhaustive public enum, so the marker is applied in the same bump — every
/// future category is then additive for downstream matchers.  Matches WITHIN
/// this crate stay exhaustive, so a new variant still has to be routed through
/// `grade::severity_floor` deliberately.
/// Test: `finding_category_serde_roundtrip`,
/// `finding_defaults_category_correctness`, and the parser/grade tests that
/// assert the conformance cap and the #3474 style ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum FindingCategory {
    /// A correctness / logic / safety finding (the default, legacy behaviour).
    #[default]
    Correctness,
    /// An intent/method-conformance divergence: the diff contradicts an explicit
    /// method the ticket or spec prescribed (`SPEC-CONFORMANCE-02`, M5).
    MethodConformance,
    /// An unmet test-plan / acceptance-criteria item: the diff lacks evidence of
    /// test coverage for an AC item from the linked ticket or PR test-plan section
    /// (#1418).  Informational — see [`FindingCategory::is_informational`]; it
    /// never drives BLOCK or REQUEST_CHANGES alone (#7036).
    TestCoverage,
    /// A style / preference / taste nit: naming, formatting, idiom choice, or an
    /// "I would have written it differently" observation with no correctness,
    /// safety or conformance consequence (#3474).  Purely informational — see
    /// [`FindingCategory::is_informational`]; a batch of nothing but these can
    /// never yield REQUEST_CHANGES or BLOCK.
    Style,
}

impl FindingCategory {
    /// Return `true` when findings in this category are informational only.
    ///
    /// Why: before #3474 an untagged style nit landed in the `Correctness`
    /// default and could drive a blocking verdict — the "a nit moved the grade"
    /// failure pattern.  Naming the predicate once keeps
    /// `grade::derive_verdict_with` (the verdict ceiling) and
    /// `github::inline::render_finding_comment` (the reader-facing label) from
    /// disagreeing about which categories are advisory.
    /// What: returns `true` for [`FindingCategory::Style`] and
    /// [`FindingCategory::TestCoverage`].  #7036 added `TestCoverage`: its own
    /// doc comment had claimed since #1418 that a coverage gap never drives
    /// BLOCK or REQUEST_CHANGES alone, but `grade::severity_floor` ran it
    /// through the uncapped correctness floor, so the code contradicted the
    /// contract.  A missing test is a request for more evidence, not evidence of
    /// a defect — it belongs beside `Style` on the advisory side.
    /// Test: `advisory_categories_are_informational`,
    /// `only_style_findings_never_block`, `only_test_coverage_findings_never_block`.
    #[must_use]
    pub fn is_informational(self) -> bool {
        // #7036: TestCoverage joins Style — the doc contract already said it is advisory.
        matches!(self, FindingCategory::Style | FindingCategory::TestCoverage)
    }
}

// ─── Finding ──────────────────────────────────────────────────────────────────

/// Sentinel `Finding::file` value used when the LLM omits a file (a genuinely
/// general, non-file-scoped observation).
///
/// Why: `citation_check::enforce_citation_integrity` (#4042) requires every
/// finding's `file` to resolve against the diff — but a finding with no
/// specific file at all is a legitimate shape, not a fabrication, and must not
/// be dropped for "not resolving" a path it never claimed. Naming the sentinel
/// once (rather than repeating the `"unknown"` literal in `parser.rs` and
/// `citation_check.rs`) keeps the two call sites from drifting apart.
/// What: the literal string `parser::convert_llm_finding` substitutes when the
/// LLM's `file` field is empty.
/// Test: `parse_finding_missing_file_defaults_to_unknown` (parser_tests.rs),
/// `unknown_file_sentinel_is_exempt_from_path_check` (citation_check_tests.rs).
pub const UNKNOWN_FILE_PLACEHOLDER: &str = "unknown";

/// A single code-review finding / fix suggestion.
///
/// Why: the pipeline extracts findings from the LLM review body and attaches
/// metadata (confidence, effort, file location) so downstream stages (issue
/// filing, verification) can process them uniformly.
/// What: a direct port of `FixSuggestion` from spec §07 REV-602.  The
/// `verified` and `issue_eligible` fields are transient pipeline state; they
/// are serialised for the review log but not required on deserialisation.
/// `#[non_exhaustive]` (#9310): build one with `Finding::new`.
/// Test: `finding_confidence_clamping`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Finding {
    /// Changed file path this finding refers to.
    pub file: String,
    /// Optional line number within the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// Finding type / category (e.g. `"security"`, `"logic-error"`).
    pub kind: String,
    /// Human-readable description of the issue.
    pub description: String,
    /// Brief "what goes wrong if unaddressed" — the failure mechanism (#1416).
    ///
    /// Why: a finding that states the failure consequence (not just the issue) is
    /// far more actionable — it tells the author *why it matters* and helps them
    /// prioritise.  Kept as its own field so the renderer can place it distinctly
    /// (a `_Why it matters:_` line) rather than burying it in the description.
    /// `#[serde(default)]` (empty string) keeps every pre-#1416 finding parsing.
    #[serde(default)]
    pub consequence: String,
    /// Proposed fix or remediation suggestion (prose).
    pub suggestion: String,
    /// Exact replacement code for a committable GitHub `suggestion` block (#1415).
    ///
    /// Why: a one-click-appliable GitHub ```suggestion block must contain the
    /// *exact* replacement lines for the anchored location — not prose.  Keeping
    /// it in a dedicated field (separate from the prose `suggestion`) lets the
    /// renderer emit a committable block only when the model provides concrete
    /// replacement code, and degrade to prose otherwise.  `#[serde(default)]` +
    /// skip-if-none keeps every pre-#1415 finding deserialising with `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_replacement: Option<String>,
    /// Confidence score in `[0.0, 1.0]`.  Clamped at construction time.
    pub confidence: f32,
    /// Estimated remediation effort.
    pub effort: Effort,
    /// How serious the finding is (#9310).
    ///
    /// The reviewer's own value until `finalize_review` stamps the final one,
    /// which never exceeds what the final `effort` allows; a missing reviewer
    /// value is derived from `effort`. `None` only on a record written before
    /// #9310, which still deserializes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<Severity>,
    /// Which axis this finding speaks to (correctness vs. method-conformance).
    ///
    /// Why: the back gate (#1359) caps `MethodConformance` findings at
    /// `REQUEST_CHANGES` in the verdict floor.  `#[serde(default)]` keeps every
    /// pre-#1359 serialised finding deserialising as `Correctness`.
    #[serde(default)]
    pub category: FindingCategory,
    /// Exact spec/ticket/test-plan source grounding this finding (#1419).
    ///
    /// Why: citing the precise source (e.g. `"IMPL-2026-05-009 WP-9"`,
    /// `"PRD §4.2"`) makes a finding authoritative — it demonstrates a
    /// prescribed intent was violated, not just an LLM inference.  The LLM
    /// populates this when the context snippet it used carries a source label
    /// (see `prompt_templates.rs`).  `None` when the finding rests on general
    /// code reasoning rather than a cited spec/ticket snippet.
    /// `#[serde(default, skip_serializing_if)]` keeps every pre-#1419 finding
    /// deserialising unchanged (backward-compatible `None` default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_citation: Option<String>,
    /// Whether this finding is a core algorithmic-correctness bug provable from
    /// the diff itself — as opposed to speculation about external
    /// framework/library/platform behavior (#PR84 grading-calibration fix).
    ///
    /// Why: RULE 1 of the #PR84 fix — a finding may carry `high`/`critical`
    /// effort (i.e. drive the deterministic BLOCK floor) ONLY if it is either
    /// backed by a `source_citation` OR is a core algorithmic-correctness issue
    /// argued from the code under review (a logic/data/security bug provable from
    /// the diff).  This flag carries the latter signal from the LLM JSON to
    /// `grade::correctness_floor`.  It defaults to `false` (FAIL-CLOSED): an
    /// un-flagged, un-cited High finding is treated as advisory (capped at the
    /// Medium tier) and can never force BLOCK — closing the PR #84 hole where a
    /// single FALSE, non-citable framework claim self-tagged `effort: high` and
    /// hard-clamped the verdict to BLOCK.  `#[serde(default)]` keeps every
    /// pre-#PR84 serialised finding — and any model/provider that omits it —
    /// deserialising as `false`.
    #[serde(default)]
    pub code_provable: bool,
    /// #10782: code copied verbatim from `file` at `line`, the quote the
    /// line-citation gate places the finding on.
    ///
    /// Why: the quote used to be a convention inside `body`, so a "confirm X"
    /// note with nothing to quote reached the gate and was withheld there.
    /// What: set by the reviewer's `quoted_snippet` field, or, for a reviewer
    /// that omits it, from the first code the body quotes
    /// (`quote_admission::admit_quoted_findings`); a finding with neither is
    /// withheld before the gate. Absent from the JSON when `None`.
    /// Test: `a_finding_without_a_quote_is_withheld_before_the_gate`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quoted_snippet: Option<String>,
    // ── Transient pipeline state ──────────────────────────────────────────
    /// Verification outcome; `None` before the verification round.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified: Option<VerifyOutcome>,
    /// Whether this finding is eligible for tracker-issue filing.
    #[serde(default)]
    pub issue_eligible: bool,
    /// #8905: set when the citation gate moved `line` to the line that holds
    /// the code the finding quotes or names; `None` when the cited line held it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation_correction: Option<CitationCorrection>,
    /// #8949: set when the citation gate verified some of the code this finding
    /// quotes but not all of it. The finding is advisory only: it cannot drive
    /// the verdict and is posted in the review body, never inline.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub citation_partial: bool,
}

/// A finding a gate withheld, kept for the review record (#8949, #4044).
///
/// Why: a withheld finding left no trace outside a log line, so a drop could
/// not be audited as a true or a false positive after the fact.
/// What: the finding as the gate saw it, the reason it was dropped (the
/// reason names the gate, e.g. `#4044 self-negated …`, `#4042 citation: …`,
/// `unverifiable`), and the quoted fragment that failed to match when that
/// was the cause.
/// Test: `a_dropped_finding_names_its_missing_snippet`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WithheldFinding {
    /// The finding the gate dropped.
    pub finding: Finding,
    /// Why the gate dropped it, naming the gate.
    pub reason: String,
    /// The quoted fragment that is not in the cited file, when that was the cause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing_fragment: Option<String>,
}

/// A line correction the citation gate applied to a finding (#8905).
///
/// Why: a re-anchored finding is posted at a line the model did not emit, so
/// the move is recorded on the finding itself, not only in the log.
/// What: `from_line` is the line the model cited (`None` when it cited none);
/// `to_line` is the line the gate verified holds the quoted or named code.
/// Test: `a_finding_cited_twelve_lines_off_is_reanchored`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CitationCorrection {
    /// The line the model cited.
    pub from_line: Option<u32>,
    /// The line the gate moved the citation to (a new-side line number).
    pub to_line: u32,
    /// The code sits on a line the change REMOVES; `to_line` is the new-side
    /// position of that deletion (#8905 row 2).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed_code: bool,
}

impl Finding {
    /// Construct a finding, clamping `confidence` to `[0.0, 1.0]`.
    ///
    /// Why: spec REV-607 requires clamping rather than erroring to defend
    /// against malformed LLM JSON.
    /// What: any out-of-range value is silently clamped.
    /// Test: `finding_confidence_clamping`.
    pub fn new(
        file: impl Into<String>,
        kind: impl Into<String>,
        description: impl Into<String>,
        suggestion: impl Into<String>,
        confidence: f32,
        effort: Effort,
    ) -> Self {
        Self {
            file: file.into(),
            line: None,
            kind: kind.into(),
            description: description.into(),
            consequence: String::new(),
            suggestion: suggestion.into(),
            suggested_replacement: None,
            confidence: confidence.clamp(0.0, 1.0),
            effort,
            severity: None, // #9310: stamped at `finalize_review`
            category: FindingCategory::Correctness,
            source_citation: None,
            code_provable: false,
            quoted_snippet: None, // #10782
            verified: None,
            issue_eligible: false,
            citation_correction: None,
            citation_partial: false,
        }
    }

    /// Set this finding's category, returning the finding for chaining.
    ///
    /// Why: `Finding::new` defaults to `Correctness` so every existing call site
    /// is unchanged; the back-gate parser (#1359) needs to override the category
    /// for an LLM-emitted `method-conformance` finding without a new constructor
    /// arity.  A small builder keeps construction ergonomic and the default safe.
    /// What: overwrites `self.category` and returns `self`.
    /// Test: `finding_with_category_sets_method_conformance`.
    #[must_use]
    pub fn with_category(mut self, category: FindingCategory) -> Self {
        self.category = category;
        self
    }
}

// ─── InlineCommentOut ───────────────────────────────────────────────────────────

/// A serialisable inline review comment anchored to a PR diff line (#1414).
///
/// Why: the runner builds the inline-comment set from the findings + diff, and it
/// must be carried on the `ReviewResult` so (a) the live poster can attach it to
/// the GitHub review and (b) the dry-run / MCP response can preview exactly what
/// would be posted.  It is a flat, owned projection (no borrows, serde-friendly)
/// distinct from the posting-layer's internal `InlineComment` type.
/// What: `path` + `line` + `side` are the anchor; `body` is the rendered
/// markdown. #10762: `finding_index` names the finding (see
/// [`anchor`]), and `severity` and `category` copy it. Every #10762 field
/// defaults on deserialize, so a 0.39 entry still parses.
/// Test: `inline_comment_out_serde_roundtrip`,
/// `inline_entry_carries_severity_source_finding_index`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineCommentOut {
    /// Changed file path (new side), e.g. `src/db.rs`.
    pub path: String,
    /// Line number the comment anchors to, on `side`; 0 for a file-level anchor.
    pub line: u32,
    /// First line of a multi-line anchor; `None` for a single line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    /// Diff side the anchor addresses; `LEFT` for a deleted line (#10762).
    #[serde(default)]
    pub side: AnchorSide,
    /// `file` for a file-level anchor; `None` for a line anchor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_type: Option<SubjectType>,
    /// The finding's severity, as `finalize_review` stamps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<Severity>,
    /// The finding's category.
    #[serde(default)]
    pub category: FindingCategory,
    /// Index of the finding in `findings`.
    #[serde(default)]
    pub finding_index: usize,
    /// Rendered inline-comment markdown body.
    pub body: String,
}

// ─── ReviewResult ─────────────────────────────────────────────────────────────

/// The complete output of a PR review pass.
///
/// Why: every piece of review output is captured in one struct so it can be
/// serialised to the review log, compared between models, and diffed across
/// pipeline versions.
/// What: a subset of spec §07 REV-600 fields covering the MVP verdict loop.
/// The full field set (JIRA/Confluence context, multi-pass tokens, etc.)
/// will be added in later stages.
/// `#[non_exhaustive]` (#9310): build one with `ReviewResult::new`.
/// Test: `review_result_serde_roundtrip`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ReviewResult {
    // ── PR identity ───────────────────────────────────────────────────────
    /// GitHub organisation.
    pub owner: String,
    /// GitHub repository name.
    pub repo: String,
    /// PR number.
    pub pr_number: u64,
    /// PR title.
    pub pr_title: String,
    /// GitHub PR URL.
    pub pr_url: String,

    // ── Review output ─────────────────────────────────────────────────────
    /// Full LLM review markdown.
    pub review_body: String,
    /// Normalised verdict.
    pub verdict: Verdict,
    /// Letter grade (e.g. "B+", "F"); `None` only for legacy pre-#732 results.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grade: Option<String>,
    /// Extracted findings.
    pub findings: Vec<Finding>,
    /// Authoritative integer count of `findings`, mirroring `findings.len()`
    /// (#1877).
    ///
    /// Why: a downstream shadow-eval consumer reported implausible counts like
    /// 5120/4794 for a "findings count" on ordinary PRs — a markdown-string
    /// character count masquerading as a findings count, most likely because the
    /// consumer computed `len()` over a serialised text blob (e.g. `review_body`
    /// or the full MCP `content[0].text` envelope) instead of parsing the
    /// structured `findings` array.  Exposing the count as its own typed integer
    /// field removes any need for a consumer to derive it, so this specific class
    /// of bug (deriving a count from the wrong field/type) cannot recur.
    /// `#[serde(default)]` keeps every pre-#1877 serialised result (e.g.
    /// persisted `DedupStore` records) deserialising with `0` rather than
    /// failing.
    /// What: kept in sync with `findings.len()` at the two canonical pipeline
    /// exit points — `abort_dry` (early-abort paths) and `finalize_review`
    /// (completed paths, unified + map-reduce) — so every `ReviewResult` a
    /// caller observes carries the correct count regardless of exit path.
    /// Test: `review_result_serde_roundtrip`, `findings_count_matches_len_on_abort`,
    /// `findings_count_matches_len_on_completed_review` (runner_tests.rs).
    #[serde(default)]
    pub findings_count: usize,
    /// How many findings nothing ever rendered a judgment on (#4459).
    ///
    /// Why: the verifier can fail on most of a review's findings while the
    /// review still reads clean — that is exactly what #4459 reports, and a
    /// consumer had no way to see it short of walking `findings` and matching on
    /// `verified` variants. One integer says how much of this review went
    /// unchecked, so a consumer can hold a review whose safety net was down
    /// instead of trusting or discarding it blindly.
    /// What: the posted findings whose `verified` outcome answers true to
    /// `VerifyOutcome::is_unverified` (unreachable verifier, truncated
    /// response, or a claim the pipeline declined to check), plus
    /// `withheld_unverified_count` — the findings #8904 withheld because the
    /// verifier could not judge them or the call cap left them unsent. Synced at
    /// the same two canonical exit points as `findings_count`.
    /// `#[serde(default)]` keeps pre-#4459 serialised results deserialising
    /// with `0`.
    /// Test: `unverified_count_matches_the_unverified_findings` (post_tests),
    /// `run_review_partial_verifier_outage_reports_the_withheld_count`.
    #[serde(default)]
    pub unverified_count: usize,
    /// How many findings the verifier round withheld unjudged (#8904).
    ///
    /// Why: a withheld finding leaves `findings`, so counting `findings` alone
    /// reads 0 during a verifier outage.
    /// What: `VerifyReport::unjudged + over_cap + unverifiable` (#4044), set by
    /// `verify_posted::gate_then_verify`; `unverified_count` includes it.
    /// Test: `run_review_unjudged_finding_is_counted_as_withheld_unverified`.
    #[serde(default)]
    pub withheld_unverified_count: usize,
    /// Every finding any gate withheld, with its reason, so the review record
    /// can be audited. Never posted. Written by the hygiene and grounding passes
    /// (#4044 self-negated, #4042 citation, #1873 absence claim), the
    /// map-reduce dedup and cap, the #8905 citation gate (#8949), and the
    /// verifier round (refuted, unjudged, over-cap, unverifiable), and every
    /// finding when no round ran ("no verifier") — owner rulings of 2026-09-30.
    /// Test: `run_review_records_self_negated_findings_as_withheld`,
    /// `run_review_mapreduce_records_hygiene_withholds`,
    /// `gate_posted_findings_records_the_withheld_finding`,
    /// `run_review_records_a_refuted_finding_as_withheld`,
    /// `run_review_withholds_an_unverifiable_finding`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub withheld_findings: Vec<WithheldFinding>,
    /// How many findings any gate withheld: `withheld_findings.len()` (#9188).
    ///
    /// Why: a typed total, so a caller need not count an array to learn that
    /// a review with no findings withheld some rather than found none.
    /// What: synced at the same two exit points as `findings_count`. Absent
    /// from the JSON when zero, so a review that withheld nothing serializes
    /// as it did before #9188.
    /// Test: `a_withheld_review_reports_typed_withheld_counts`,
    /// `a_review_with_nothing_withheld_serializes_as_before`.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub withheld_count: usize,
    /// `withheld_count` split by reason class (#9188), e.g. `refuted`,
    /// `line_citation`, `citation_integrity`, `no_verifier`; see
    /// `pipeline::withheld_contract::reason_class`. Absent when empty.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub withheld_by_reason: BTreeMap<String, usize>,
    /// What kind of outcome `verdict` reports (#9310): `parsed`,
    /// `parse_failed`, `no_reviewer_output`, `all_withheld` or
    /// `suppressed_reject`; see [`VerdictStatus`].
    ///
    /// Why: UNKNOWN used to mean both "no judgment" and "a suppressed
    /// rejection", and AQ-7t keeps an all-withheld APPROVE as APPROVE, so the
    /// verdict alone cannot tell a caller what happened; this field reaches
    /// `run --json`, the MCP envelope and the PR comment heading alike.
    /// What: set on every exit path — `abort_dry` (`no_reviewer_output`
    /// unless already set) and `finalize_review` (`parsed` unless a stage set
    /// another). `None` only on a record written before #9188 or a result
    /// built by hand and never finalized.
    /// Test: `a_clean_review_reads_parsed_approve`,
    /// `an_unparsed_reply_reads_parse_failed`,
    /// `no_reviewer_reply_reads_no_reviewer_output`,
    /// `run_review_all_withheld_approve_stays_approve_and_exits_zero`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict_status: Option<VerdictStatus>,
    /// Per-line inline review comments that were (or, in dry-run, would be)
    /// posted to the PR diff (#1414).
    ///
    /// Why: when posting findings as inline per-line comments, the dry-run /MCP
    /// response must show the exact set of would-be inline comments so a caller
    /// can preview what live mode would attach to the diff.  Storing them on the
    /// result is the single source of truth for both the live POST and the
    /// dry-run preview.  `#[serde(default)]` keeps every pre-#1414 serialised
    /// result deserialising with an empty list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inline_comments: Vec<InlineCommentOut>,
    /// Every finding with no inline anchor, and why (#10762).
    ///
    /// Why: with `inline_comments`, this accounts for every entry of
    /// `findings` and `withheld_findings`, so a consumer need not re-derive
    /// the anchoring.
    /// What: written by `attach_inline_comments`; each finding index appears
    /// in exactly one of the two lists. Absent from the JSON when empty.
    /// Test: `partition_invariant_with_fixture`,
    /// `result_without_unanchored_field_still_deserializes`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unanchored: Vec<UnanchoredFinding>,
    /// #10782: the reviewer's "confirm / check / verify X" notes, which quote
    /// no code and so are not findings.
    ///
    /// Why: emitted as findings, they were withheld by the line-citation gate
    /// and turned an APPROVE into `all_withheld`.
    /// What: copied from the reply's `questions` array, blanks dropped. No
    /// gate, grade or verdict reads it. Absent from the JSON when empty.
    /// Test: `parse_questions_are_kept_apart_from_findings`,
    /// `run_review_questions_never_shape_the_verdict`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<String>,
    /// #10782: an APPROVE with no surviving finding whose every withhold is
    /// `no_quote_pregate`.
    ///
    /// Why: Architect ruling 09:02Z counts pregate drops apart from gate
    /// withholds. Such a review is `parsed`, not `all_withheld`, and this
    /// flag names it without a caller re-deriving the rule.
    /// What: set by `withheld_contract::sync_withheld_counts`. The pregate
    /// count is `withheld_by_reason["no_quote_pregate"]`; the gate count is
    /// `withheld_count` minus it. Absent from the JSON when false.
    /// Test: `run_review_pregate_only_approve_is_parsed_not_all_withheld`,
    /// `run_review_mixed_pregate_and_gate_withholds_are_all_withheld`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub pregate_only_approve: bool,
    /// Indices (into `findings`) of the findings that were placed inline (#1414).
    ///
    /// Why: the summary body must render exactly the findings that did NOT land
    /// inline.  Deriving that set by matching `(file, line)` against
    /// `inline_comments` is lossy — two distinct findings at the same anchor
    /// collide and one is silently omitted from *both* the inline set and the
    /// summary (data loss).  Carrying the authoritative inline index set from the
    /// `InlinePlan` lets the renderer partition by finding identity, so no finding
    /// is ever dropped.  `#[serde(default)]` + skip-if-empty keeps pre-existing
    /// serialised results deserialising unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inline_finding_indices: Vec<usize>,
    /// Count of low-severity nits suppressed past the inline cap (#1420).
    ///
    /// Why: the nit-volume cap rolls overflow nits into one summary line rather
    /// than spamming inline comments; the count must reach the body renderer (and
    /// the dry-run / MCP response) so the suppression is acknowledged, not silent.
    /// `#[serde(default)]` + skip-if-zero keeps pre-#1420 results unchanged.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub suppressed_nits: usize,
    /// True when a zero-findings APPROVE was flagged as a suspiciously
    /// "shallow" clean review (#1877): a large diff reviewed with far fewer
    /// output tokens than its size would plausibly require for a substantive
    /// pass.
    ///
    /// Why: `pricerator#637` returned A+/0-findings in 2.6s for $0.011 on a
    /// 300+-line PR — a real (non-error, non-dedup-short-circuit) LLM call that
    /// nonetheless looks too cheap/fast to have substantively reviewed the diff.
    /// Silently crowning that A+ masks the signal from downstream consumers
    /// (shadow-eval, dashboards, humans) who would otherwise treat it as a
    /// confidently-reviewed clean pass. Flagging it — and capping the grade at
    /// `B-` (see `letter_grade::cap_shallow_review_grade`) — makes the
    /// uncertainty visible without touching the genuinely fail-CLOSED paths
    /// (LLM/transport error, truncated output, oversized diff — all correctly
    /// UNKNOWN already).
    /// What: set via `letter_grade::is_shallow_clean_review` in the unified
    /// runner path, using `verdict`, `findings.is_empty()`, the rendered diff
    /// length, and `output_tokens`. `#[serde(default)]` keeps pre-#1877 results
    /// deserialising to `false`. NOT yet wired into the map-reduce path — see
    /// the NOTE in `runner_mapreduce::fold_reduced_into_result` — because that
    /// path does not currently aggregate per-chunk token telemetry onto the
    /// result, so this always stays `false` for map-reduce reviews today.
    /// Test: `shallow_clean_review_flags_large_diff_low_tokens`,
    /// `shallow_clean_review_false_for_small_diff` (letter_grade.rs),
    /// `run_review_flags_shallow_clean_review_on_large_diff` (runner_tests.rs).
    #[serde(default, skip_serializing_if = "is_false")]
    pub shallow_clean_review: bool,
    /// #14133: every file a map-reduce review left wholly or partly unread
    /// because it was past the call or character limit, sorted.
    ///
    /// Why: such a review is `Degraded` but not failed, so `error` stays unset
    /// and a caller that reads only the JSON needs the names here. Deleted,
    /// renamed and binary files are never listed.
    /// What: set by `runner_mapreduce`. Absent from the JSON when empty.
    /// Test: `mapreduce_files_past_the_call_limit_make_the_review_partial`,
    /// `mapreduce_deleted_and_binary_files_alone_are_not_a_gap`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub over_limit_files: Vec<String>,
    /// #11899: the repo-named review skills this review asked for — the
    /// loaded names with their sha256, and each skipped name with its reason.
    /// `None` (absent from the JSON) when the review asked for no skill.
    /// Test: `loads_skill_and_records_name_and_hash`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_skills: Option<RepoSkillsRecord>,

    // ── Telemetry ─────────────────────────────────────────────────────────
    /// Model id used for the main reviewer call.
    pub model: String,
    /// Input token count for the reviewer call.
    pub input_tokens: u32,
    /// Output token count for the reviewer call.
    pub output_tokens: u32,
    /// #13849: prompt-cache read tokens, summed like `input_tokens`. Omitted
    /// from the JSON when 0 so results with no cache use serialise as before.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub cache_read_input_tokens: u32,
    /// #13849: prompt-cache write tokens, summed like `input_tokens`. Omitted
    /// from the JSON when 0.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub cache_write_input_tokens: u32,
    /// Estimated USD cost of the counted calls: the single-pass reviewer reply
    /// or, in a map-reduce review, every per-file reply plus the synthesis
    /// reply. A reply that cannot be parsed still counts. Verifier calls and
    /// calls that end in an error are not counted.
    ///
    /// Why: #13849 — an unknown model used to report `0.0`, a cost that read as
    /// measured. What: `None` (JSON `null`) when a counted reply is unpriced;
    /// `Some(0.0)` when no reviewer call succeeded. Set it through
    /// [`ReviewResult::set_cost_estimate`] so `cost_unpriced` agrees.
    /// Test: `unknown_bedrock_model_reports_null_cost_through_review_result`,
    /// `empty_dry_run_still_reports_zero_cost_and_priced`.
    pub cost_estimate_usd: Option<f64>,
    /// #13849: `true` when `cost_estimate_usd` is `None` because a call could
    /// not be priced. Omitted from the JSON when `false`, like the other flags.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cost_unpriced: bool,
    /// Wall-clock latency of the reviewer call in milliseconds.
    pub latency_ms: u64,

    // ── Pipeline flags ────────────────────────────────────────────────────
    /// Run status — `Completed` (authoritative), `Skipped` (required context
    /// dep down; no verdict), or `Degraded` (opted-in context-free, #590; or
    /// some changed code was not reviewed, #14133).
    #[serde(default)]
    pub status: ReviewStatus,
    /// `true` when `status == Skipped` because a REQUIRED context dependency
    /// (trusty-search / trusty-analyze) was genuinely unreachable — as opposed
    /// to some hypothetical future POLICY-driven skip (e.g. an empty diff, a
    /// dedup short-circuit) that carries no infra outage.
    ///
    /// Why: the search-unreachable semantics fix (#590 follow-up) requires the
    /// MCP layer to make an infra outage IMPOSSIBLE to mistake for a normal
    /// tool result — `mcp::tools::wrap_result` sets `isError: true` and a
    /// `mcp_status: "infrastructure_unavailable"` sentinel ONLY when this flag
    /// is set, never for a policy skip.  Two producers set
    /// `ReviewStatus::Skipped` today and both are genuine infra faults, so this
    /// is always `true` alongside `Skipped` — but keeping it a distinct,
    /// explicitly-set field (rather than inferring "Skipped implies infra-down")
    /// future-proofs against a policy-skip producer being added later without
    /// silently becoming loud too.
    /// What: set to `true` in the `GateOutcome::Skip` branch of
    /// `pipeline::runner::run_review`, and in the `UnknownIndexError` branch of
    /// its context-gathering step (#6687 — the configured trusty-search index
    /// does not exist, so every retrieval 404s); `false` everywhere else
    /// (including the dedup short-circuit, which never sets
    /// `status = Skipped` at all).
    /// `#[serde(default)]` keeps every pre-existing serialised result
    /// deserialising as `false`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub infra_unavailable: bool,
    /// #14413: `true` when this run did not review because a finished review of
    /// the same head commit exists.
    ///
    /// Why: the webhook drain accepts such a delivery, and `error` is text for a
    /// person. A run blocked by an unfinished review leaves this `false`.
    /// What: set by the runner's dedup claim step. Omitted from the JSON when
    /// `false`.
    /// Test: `drain_ignores_a_duplicate_of_a_finished_review`,
    /// `drain_retries_a_duplicate_of_an_unfinished_review`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub duplicate_of_finished: bool,
    /// True if this is a dry run (no GitHub comment posted).
    pub dry_run: bool,
    /// True if the review comment was posted to GitHub.
    pub posted: bool,
    /// ISO-8601 timestamp of the review.
    pub timestamp: String,
    /// Non-None if the pipeline encountered an error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,

    // ── Dedup ─────────────────────────────────────────────────────────────
    /// Head commit SHA; used as the dedup key.
    pub head_sha: String,

    // ── Versioning ────────────────────────────────────────────────────────
    /// Pipeline version string (e.g. `"tr-0.1"`).
    pub review_version: String,
}

impl ReviewResult {
    /// Stamp this result as "skipped because a context dependency failed".
    ///
    /// Why: two call sites in `pipeline::runner::run_review` produce this exact
    /// state — the required-context gate's `Skip`, and #6687's missing search
    /// index — and the five fields must be set together or the MCP layer's
    /// loudness contract breaks. `infra_unavailable` is what makes
    /// `mcp::tools::wrap_result` emit `isError: true`; a call site that set
    /// `status` and forgot the flag would publish a silent skip.
    /// What: sets `status = Skipped`, `infra_unavailable = true`,
    /// `verdict = Unknown`, `error = Some(reason)`, and `dry_run = true` so the
    /// result is never posted. The caller still returns through the abort path
    /// that releases the dedup claim.
    /// Test: `review_result_infra_skip_sets_every_loudness_field`.
    pub fn mark_infra_skip(&mut self, reason: String) {
        self.status = ReviewStatus::Skipped;
        self.infra_unavailable = true;
        self.verdict = Verdict::Unknown;
        self.error = Some(reason);
        self.dry_run = true;
    }

    /// Construct a `ReviewResult` skeleton with sensible defaults.
    ///
    /// Why: most fields are filled in by pipeline stages; a builder avoids
    /// long constructor signatures and eases struct evolution.
    /// What: sets `review_version`, `dry_run = true`, `posted = false`, timestamps.
    /// Test: `review_result_serde_roundtrip`.
    pub fn new(
        owner: impl Into<String>,
        repo: impl Into<String>,
        pr_number: u64,
        pr_title: impl Into<String>,
        pr_url: impl Into<String>,
    ) -> Self {
        Self {
            owner: owner.into(),
            repo: repo.into(),
            pr_number,
            pr_title: pr_title.into(),
            pr_url: pr_url.into(),
            review_body: String::new(),
            verdict: Verdict::Unknown,
            grade: None,
            findings: Vec::new(),
            findings_count: 0,
            unverified_count: 0,
            withheld_unverified_count: 0,
            withheld_findings: Vec::new(),
            withheld_count: 0,
            withheld_by_reason: BTreeMap::new(),
            verdict_status: None,
            inline_comments: Vec::new(),
            unanchored: Vec::new(),
            questions: Vec::new(),       // #10782
            pregate_only_approve: false, // #10782
            inline_finding_indices: Vec::new(),
            suppressed_nits: 0,
            shallow_clean_review: false,
            over_limit_files: Vec::new(), // #14133
            repo_skills: None,            // #11899
            model: String::new(),
            input_tokens: 0,
            output_tokens: 0,
            cache_read_input_tokens: 0,
            cache_write_input_tokens: 0,
            // #13849: no model call made yet, so the cost is a measured zero.
            cost_estimate_usd: Some(0.0),
            cost_unpriced: false,
            latency_ms: 0,
            status: ReviewStatus::Completed,
            infra_unavailable: false,
            duplicate_of_finished: false,
            dry_run: true,
            posted: false,
            timestamp: chrono_now(),
            error: None,
            head_sha: String::new(),
            review_version: REVIEW_VERSION.to_string(),
        }
    }

    /// Copy telemetry fields from an `LlmResponse` onto this result.
    ///
    /// Why: the pipeline applies response fields after a successful LLM call.
    /// What: copies model, tokens (cache tokens included), cost, latency, and
    /// the raw review body text.
    /// Test: `unknown_bedrock_model_reports_null_cost_through_review_result`.
    pub fn apply_llm_response(&mut self, resp: &crate::llm::LlmResponse) {
        self.model = resp.model.clone();
        self.input_tokens = resp.input_tokens;
        self.output_tokens = resp.output_tokens;
        self.cache_read_input_tokens = resp.cache_read_input_tokens;
        self.cache_write_input_tokens = resp.cache_write_input_tokens;
        self.set_cost_estimate(resp.cost_usd);
        self.latency_ms = resp.latency_ms;
        self.review_body = resp.text.clone();
    }

    /// Set the cost estimate and keep `cost_unpriced` in step with it (#13849).
    ///
    /// What: `cost_estimate_usd = cost`; `cost_unpriced = cost.is_none()`.
    /// Test: `aggregate_with_one_unpriced_call_is_unpriced`.
    pub fn set_cost_estimate(&mut self, cost: Option<f64>) {
        self.cost_estimate_usd = cost;
        self.cost_unpriced = cost.is_none();
    }
}

/// Serde skip-predicate: true when a `usize` is zero (#1420).
///
/// Why: `#[serde(skip_serializing_if)]` needs a path to a predicate; this keeps
/// `suppressed_nits: 0` out of serialised results so pre-#1420 logs are unchanged.
/// What: returns `*n == 0`.
/// Test: covered transitively by `review_result_serde_roundtrip`.
fn is_zero_usize(n: &usize) -> bool {
    *n == 0
}

/// Serde skip-predicate: true when a `u32` is zero (#13849).
fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

/// Serde skip-predicate: true when a `bool` is `false` (#1877).
///
/// Why: `#[serde(skip_serializing_if)]` needs a path to a predicate; this keeps
/// `shallow_clean_review: false` out of serialised results (the common case) so
/// existing consumers/logs are unaffected unless the flag actually fires.
/// What: returns `!*b`.
/// Test: covered transitively by `review_result_serde_roundtrip`.
fn is_false(b: &bool) -> bool {
    !*b
}

/// Return a simple ISO-8601 UTC timestamp without depending on chrono.
///
/// Why: we want `ReviewResult` to have a timestamp but don't want to add
/// `chrono` as an unconditional dep just for Stage 1.  This helper uses the
/// system clock and formats a basic ISO-8601 string.
/// What: formats as `YYYY-MM-DDTHH:MM:SSZ` using `std::time::SystemTime`.
/// Test: `timestamp_format_is_iso8601`.
fn chrono_now() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    // Convert epoch seconds to date-time components.
    let s = secs % 60;
    let m = (secs / 60) % 60;
    let h = (secs / 3600) % 24;
    let days = secs / 86400;
    // Simplified Gregorian calendar for the year 2000+ range.
    let (year, month, day) = epoch_days_to_ymd(days);
    format!("{year:04}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}Z")
}

/// Convert days since Unix epoch to (year, month, day).
fn epoch_days_to_ymd(days: u64) -> (u64, u64, u64) {
    // Reference: https://en.wikipedia.org/wiki/Julian_day (simplified)
    let z = days + 719468;
    let era = z / 146097;
    let doe = z % 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

// ─── Unit tests ───────────────────────────────────────────────────────────────
// Tests extracted to tests.rs to keep this file under the 500-line cap (#1877).

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
