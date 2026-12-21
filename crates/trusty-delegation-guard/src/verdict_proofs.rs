//! Kani proof that [`DgVerdict::validate`] accepts exactly the records the
//! §4.5 rules allow (#13954). Compiled only under `cfg(kani)`; run on the Linux build host with
//! `scripts/kani_prove.sh`.
//!
//! Why: `validate` decides over a small finite domain, so a bounded model
//! check can cover every combination the unit tests sample.
//! What: one harness builds a [`DgVerdict`] from symbolic choices, calls the
//! production `validate`, and checks the result against [`spec_holds`], a
//! predicate written from the field docs, not copied from `validate`.
//!
//! Domain (exhaustive inside the bound):
//! - `status`: every [`Status`] variant.
//! - `unavailable`: absent, or present with every [`UnavailableReason`].
//! - `verdict`: absent, or every [`Verdict`] variant.
//! - `failure_category`: absent, or every [`FailureCategory`] variant.
//! - `rule_refs`: empty, or one fixed [`RuleRef`].
//! - each of the 4 `model` receipt strings: `""` or `"x"`.
//!
//! Bound and fixed values: `mismatch` is the fixed short string `"r1"`, so the
//! 300-char rule is never violated here; it stays covered by the unit test
//! `status_and_verdict_must_agree`. `event_id`, `dedupe_key`, `prompt_sha256`,
//! `funded_by`, `evidence_needed`, `latency_ms` and `tokens` are fixed valid
//! values; `validate` reads none of them. Every loop runs over concrete data,
//! so the harness needs no unwind bound.
//!
//! Not covered: the `mismatch` length rule, string contents beyond empty or
//! non-empty, more than one `rule_ref`, JSON parsing (`from_json`), and the
//! cross-record checks of `validate_against`.
//!
//! Test: `validate_ok_iff_spec`

use uuid::Uuid;

use crate::error::{DgError, Result};
use crate::hash::Sha256Hex;
use crate::verdict::{
    DgVerdict, FundedBy, MISMATCH_MAX_CHARS, ModelReceipt, RefRole, RefSpan, RuleRef, Status,
    Tokens, Unavailable, Verdict,
};

/// A fixed, well-formed sha256 hex digest.
const FIXED_DIGEST: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// `""` or `"x"`, chosen symbolically.
fn empty_or_x() -> String {
    if kani::any::<bool>() {
        String::from("x")
    } else {
        String::new()
    }
}

/// One fixed citation.
fn fixed_rule_ref() -> RuleRef {
    RuleRef {
        rule_id: String::from("r1"),
        span: RefSpan {
            source_ref: String::from("CLAUDE.md"),
            start: 0,
            len: 1,
        },
        role: RefRole::Violated,
    }
}

/// A [`DgVerdict`] drawn from the domain in the module doc.
fn symbolic_verdict() -> DgVerdict {
    let digest = Sha256Hex::try_from(String::from(FIXED_DIGEST)).expect("fixed digest is valid");
    let unavailable = if kani::any::<bool>() {
        Some(Unavailable {
            reason: kani::any(),
        })
    } else {
        None
    };
    let verdict = if kani::any::<bool>() {
        Some(kani::any::<Verdict>())
    } else {
        None
    };
    let failure_category = if kani::any::<bool>() {
        Some(kani::any())
    } else {
        None
    };
    let rule_refs = if kani::any::<bool>() {
        vec![fixed_rule_ref()]
    } else {
        Vec::new()
    };
    DgVerdict {
        event_id: Uuid::nil(),
        dedupe_key: digest.clone(),
        prompt_sha256: digest,
        model: ModelReceipt {
            alias: empty_or_x(),
            provider: empty_or_x(),
            id: empty_or_x(),
            account: empty_or_x(),
            funded_by: FundedBy::Ours,
        },
        status: kani::any(),
        unavailable,
        verdict,
        rule_refs,
        failure_category,
        mismatch: String::from("r1"),
        evidence_needed: Vec::new(),
        latency_ms: 0,
        tokens: Tokens { input: 0, out: 0 },
    }
}

/// The §4.5 record rules, from the [`DgVerdict`] field docs.
///
/// A record is valid when `mismatch` is at most 300 chars and either
/// (a) `status` is `ok`, `unavailable` is absent, `verdict` is present, all 4
/// receipt strings are non-empty, `allow` carries no `failure_category`, and
/// `revise` cites at least one rule; or (b) `status` is `unavailable`,
/// `unavailable` is present, `verdict` is absent, and the record carries no
/// `rule_refs` and no `failure_category`.
fn spec_holds(v: &DgVerdict) -> bool {
    let m = &v.model;
    let receipt_full =
        !m.alias.is_empty() && !m.provider.is_empty() && !m.id.is_empty() && !m.account.is_empty();
    let allow_clean = v.verdict != Some(Verdict::Allow) || v.failure_category.is_none();
    let revise_cited = v.verdict != Some(Verdict::Revise) || !v.rule_refs.is_empty();
    let ok_record = v.status == Status::Ok
        && v.unavailable.is_none()
        && v.verdict.is_some()
        && receipt_full
        && allow_clean
        && revise_cited;
    let unavailable_record = v.status == Status::Unavailable
        && v.unavailable.is_some()
        && v.verdict.is_none()
        && v.rule_refs.is_empty()
        && v.failure_category.is_none();
    v.mismatch.chars().count() <= MISMATCH_MAX_CHARS && (ok_record || unavailable_record)
}

/// True when `result` is the `MalformedVerdict` rejection named `reason`.
fn rejected_with(result: &Result<()>, reason: &str) -> bool {
    matches!(result, Err(DgError::MalformedVerdict(r)) if *r == reason)
}

/// Why: proves for the whole domain what the three unit tests in `validate`'s
/// doc sample; the build-host comparison decides whether any of them retire (#13954).
/// What: `validate()` is `Ok` exactly when [`spec_holds`]; every `Err` is
/// `MalformedVerdict`; no panic (Kani fails the harness on any panic). Each
/// cover marks an outcome class as reachable.
/// Test: `validate_ok_iff_spec`
#[kani::proof]
fn validate_ok_iff_spec() {
    let v = symbolic_verdict();
    let result = v.validate();
    assert!(
        result.is_ok() == spec_holds(&v),
        "validate() disagrees with the §4.5 specification"
    );
    if let Err(e) = &result {
        assert!(
            matches!(e, DgError::MalformedVerdict(_)),
            "validate() rejected with a non-MalformedVerdict error"
        );
    }

    let ok = result.is_ok();
    kani::cover!(ok && v.verdict == Some(Verdict::Allow), "ok allow");
    kani::cover!(ok && v.verdict == Some(Verdict::Revise), "ok revise");
    kani::cover!(
        ok && v.verdict == Some(Verdict::InsufficientEvidence),
        "ok insufficient_evidence"
    );
    kani::cover!(ok && v.status == Status::Unavailable, "ok unavailable");
    kani::cover!(
        rejected_with(&result, "status, unavailable and verdict disagree"),
        "err status disagree"
    );
    kani::cover!(
        rejected_with(&result, "unavailable verdict carries findings"),
        "err unavailable with findings"
    );
    kani::cover!(
        rejected_with(&result, "ok verdict without full receipt"),
        "err missing receipt"
    );
    kani::cover!(
        rejected_with(&result, "allow with failure_category"),
        "err allow with failure_category"
    );
    kani::cover!(
        rejected_with(&result, "revise without rule_ref"),
        "err revise without rule_ref"
    );
}
