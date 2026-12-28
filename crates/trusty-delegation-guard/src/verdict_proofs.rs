//! Kani proof that [`DgVerdict::validate`] accepts exactly the records the
//! §4.5 rules allow and rejects every other record with the reason the rules
//! predict (#13954). Compiled only under `cfg(kani)`; run on the Linux build
//! host with `scripts/kani_prove.sh`.
//!
//! Why: `validate` decides over a small finite domain, so a bounded model
//! check can cover every combination the unit tests sample.
//! What: one harness builds a [`DgVerdict`] from symbolic choices, calls the
//! production `validate`, and checks the result against [`spec_reason`], an
//! ordered rule list written from the field docs, not copied from `validate`.
//! The asserted mapping: `validate()` is `Ok(())` when `spec_reason` is
//! `None`, and `Err(DgError::MalformedVerdict(r))` with `r` equal to
//! `spec_reason`'s `Some(r)` otherwise. [`spec_holds`], a separate predicate,
//! must agree with `spec_reason` on which records are valid.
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
//! 300-char rule is never violated here. `event_id`, `dedupe_key`,
//! `prompt_sha256`, `funded_by`, `evidence_needed`, `latency_ms` and `tokens`
//! are fixed valid values; `validate` reads none of them. Loops are unwound at
//! most 70 times. The longest loop with a fixed count runs 64 times, over the
//! digest. Comparing two reason strings and dropping `rule_refs` have a length
//! that Kani treats as symbolic, so they need the bound. Kani fails the proof
//! when a loop can run past it.
//!
//! Faults (`scripts/kani_prove.sh --faulty=all`): without the `Revise` rule only
//! the `Ok`/`Err` assertion fails, because Kani ends a path at its first failed
//! assertion; with two reasons swapped only the reason assertion fails.
//!
//! Unit tests of `validate`, and what the proof covers by behaviour
//! (`crates/trusty-delegation-guard/tests/verdict_schema.rs`):
//! - `allow_with_failure_category_is_rejected`: covered, with the reason.
//! - `revise_without_rule_ref_is_rejected`: covered, both the `Ok` and
//!   the rejection with its reason.
//! - `status_and_verdict_must_agree`: covered for its first four
//!   cases, with reasons the test itself does not check; not its last case,
//!   `mismatch` over 300 chars.
//! - `verdict_round_trips_through_json`: only its `validate` `Ok` path;
//!   the JSON round trip is not covered.
//! - `unknown_verdict_key_is_rejected`: not covered; it fails in the
//!   parser, before `validate` runs.
//!
//! Not covered: the `mismatch` length rule, string contents beyond empty or
//! non-empty, more than one `rule_ref`, JSON parsing (`from_json`), and the
//! cross-record checks of `validate_against`
//! (`verdict_citing_foreign_rule_is_rejected`).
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

/// The rejection reason the §4.5 rules predict for `v`, or `None` when `v`
/// is valid.
///
/// Why: the proof must pin each rejection to its reason, so a swapped reason
/// string in `validate` fails it (#13954).
/// What: an ordered rule list; the first broken rule names the reason. The
/// order is `validate`'s current check precedence, taken as an assumption;
/// each rule's content comes from the field docs cited: `mismatch` length
/// (`mismatch` doc), status agreement (`unavailable` and `verdict` docs),
/// findings on an unavailable record (`Status::Unavailable` doc: no verdict),
/// the receipt (`ModelReceipt` doc: recorded on every verdict),
/// then `allow` with a `failure_category` (`failure_category` doc) and
/// `revise` with no citation
/// (`Verdict::Revise` doc: a cited rule is violated). Rules after the
/// agreement rule only apply once the record agrees, so each guards on
/// `status` alone.
/// Test: `validate_ok_iff_spec`
fn spec_reason(v: &DgVerdict) -> Option<&'static str> {
    let m = &v.model;
    let receipt_full =
        !m.alias.is_empty() && !m.provider.is_empty() && !m.id.is_empty() && !m.account.is_empty();
    let is_ok = v.status == Status::Ok;
    let agrees = v.unavailable.is_some() != is_ok && v.verdict.is_some() == is_ok;
    let has_findings = !v.rule_refs.is_empty() || v.failure_category.is_some();
    let rules: [(bool, &'static str); 6] = [
        (
            v.mismatch.chars().count() > MISMATCH_MAX_CHARS,
            "mismatch over 300 chars",
        ),
        (!agrees, "status, unavailable and verdict disagree"),
        (
            !is_ok && has_findings,
            "unavailable verdict carries findings",
        ),
        (is_ok && !receipt_full, "ok verdict without full receipt"),
        (
            is_ok && v.verdict == Some(Verdict::Allow) && v.failure_category.is_some(),
            "allow with failure_category",
        ),
        (
            is_ok && v.verdict == Some(Verdict::Revise) && v.rule_refs.is_empty(),
            "revise without rule_ref",
        ),
    ];
    rules
        .iter()
        .find(|(broken, _)| *broken)
        .map(|(_, reason)| *reason)
}

/// True when `result` is the `MalformedVerdict` rejection named `reason`.
fn rejected_with(result: &Result<()>, reason: &str) -> bool {
    matches!(result, Err(DgError::MalformedVerdict(r)) if *r == reason)
}

/// Why: proves for the whole domain what the `validate` unit tests sample,
/// reason strings included; the build-host comparison decides whether any of
/// them retire (#13954).
/// What: `validate()` equals the result [`spec_reason`] predicts, `Ok(())` or
/// `MalformedVerdict` with that exact reason; `Ok` exactly when
/// [`spec_holds`]; the two specs agree; no panic (Kani fails the harness on
/// any panic). Each cover marks an outcome class as reachable.
/// Test: `validate_ok_iff_spec`
#[kani::proof]
#[kani::unwind(70)]
fn validate_ok_iff_spec() {
    let v = symbolic_verdict();
    let result = v.validate();
    let predicted = spec_reason(&v);
    assert!(
        spec_holds(&v) == predicted.is_none(),
        "spec_reason and spec_holds disagree"
    );
    assert!(
        result.is_ok() == spec_holds(&v),
        "validate() Ok/Err disagrees with the §4.5 specification"
    );
    let expected = match predicted {
        None => Ok(()),
        Some(reason) => Err(DgError::MalformedVerdict(reason)),
    };
    assert!(
        result == expected,
        "validate() rejection reason differs from spec_reason"
    );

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
