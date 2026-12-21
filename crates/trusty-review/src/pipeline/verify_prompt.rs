//! Verification-round prompt construction (Phase 2, #583).
//!
//! Why: the per-finding verification pass needs a strict, single-purpose prompt
//! that asks the verifier LLM for a binary CONFIRMED / REFUTED judgment on one
//! finding at a time, mirroring the code-intelligence verifier protocol.  Keeping
//! the prompt text and its forced-output schema in their own module keeps
//! `verify.rs` focused on orchestration and keeps every file under the 500-line
//! cap.
//!
//! What: exposes `build_verify_request` (assembles the `LlmRequest` for one
//! finding, forcing structured `{judgment, reason}` output via the same
//! `response_schema` mechanism the reviewer pass uses) and `VERIFY_SCHEMA_NAME`.
//! The system prompt encodes the truncation/hallucination guard: if the finding
//! references a file or line absent from the diff/context, the verifier MUST
//! answer REFUTED.
//!
//! Test: `verify_request_contains_finding`, `verify_request_forces_schema`,
//! `verify_schema_enumerates_judgments` in `verify_prompt_tests.rs`.

use crate::{
    llm::{ChatMessage, LlmRequest, ResponseSchema, strip_provider_prefix},
    models::Finding,
    pipeline::verify_security::{
        SECURITY_REACHABILITY_QUESTION, SECURITY_VERIFY_MAX_TOKENS, is_security_finding,
        security_verify_response_schema,
    },
};

// ─── Constants ──────────────────────────────────────────────────────────────────

/// Temperature for the verifier role.
///
/// Why: the verifier must be decisive but not pinned to a single deterministic
/// token across paraphrases; the role default (spec REV-310) is 1.0.  The
/// caller passes the resolved role temperature, so this is only the fallback.
/// What: matches the verifier `RoleConfig` default temperature (1.0).
pub(crate) const VERIFY_TEMPERATURE: f32 = 1.0;

/// Maximum output tokens for a verification call.
///
/// Why: the response is a single judgment plus a short reason; a tight cap keeps
/// latency and cost low (verifier calls are high-volume).  128 is the minimum
/// that reliably fits `{"judgment":"CONFIRMED","reason":"..."}` plus any provider
/// framing overhead — the previous value of 64 caused Bedrock to truncate the
/// response mid-JSON, making it unparseable and forcing a conservative
/// TruncationRefuted outcome on every call (#726).
/// What: 128 tokens is ample for the forced-schema JSON object.
pub(crate) const VERIFY_MAX_TOKENS: u32 = 128;

/// Name used for the verifier's forced-output tool / json_schema.
///
/// Why: the Bedrock tool-use and OpenRouter json_schema paths both key off this
/// identifier; it must be a valid identifier and stable across calls.
/// What: a fixed snake_case string distinct from the reviewer's `review_output`.
pub const VERIFY_SCHEMA_NAME: &str = "verification_judgment";

// ─── System prompt ──────────────────────────────────────────────────────────────

/// Return the verifier system prompt.
///
/// Why: the verifier is a *fact-checker*, not a re-reviewer — its sole job is to
/// confirm or refute the specific finding it is handed.  The previous prompt
/// contained a "default to REFUTED / when in doubt REFUTE" instruction that
/// caused 100% refutation rates when combined with a 16-token truncation bug
/// (#726).  The replacement uses a symmetric, evidence-weighing rule so the
/// model decides on the actual evidence rather than a biased prior.  The
/// truncation/hallucination hard rule (REFUTE anything referencing a file/line
/// absent from the diff) is preserved verbatim — that guard is legitimate.
/// What: returns a static string instructing the model to emit exactly one of
/// CONFIRMED / REFUTED / UNVERIFIABLE with a one-line reason, weighing the
/// evidence in the diff symmetrically.
///
/// #5309 added the third judgment. With only CONFIRMED and REFUTED available the
/// verifier had to pick one even for a claim the diff cannot settle — and it
/// picked CONFIRMED on a finding whose own text said "the diff does not show
/// their signatures, so this cannot be confirmed from the diff alone", producing
/// a false BLOCK. UNVERIFIABLE lets it record "the evidence needed is not here",
/// which `verify_one` maps to `VerifyOutcome::Unverifiable` — visible to the
/// author, never a confirmation, never a blocker.
/// Test: `verify_system_prompt_mentions_refuted_guard`,
/// `verify_system_prompt_offers_unverifiable_judgment`.
pub fn verifier_system_prompt() -> &'static str {
    r#"You are a strict code-review fact-checker. You are given the unified diff of a
pull request and ONE finding another reviewer raised about that diff. Your only
job is to decide whether the finding is a real, defensible issue grounded in the
diff shown.

## Judgment (MANDATORY — pick exactly one)
- CONFIRMED — the finding is real: the cited problem is actually present in the
  diff, the failure path is plausible, and a reasonable engineer would agree it
  needs attention.
- REFUTED — the finding is NOT defensible: it is speculative, incorrect,
  contradicted by the diff, or cannot be located in the diff at all.
- UNVERIFIABLE — the finding may or may not be real, but the evidence needed to
  settle it is NOT in the diff you were given: it rests on a declaration,
  signature, caller, or configuration outside the diff, or the finding's own text
  says it could not be confirmed from the diff. Answer UNVERIFIABLE rather than
  guessing CONFIRMED. Confirming a claim you could not check is the worst
  outcome available to you — it tells the reader something checked it when
  nothing did.

## Hard rule (truncation / hallucination guard)
If the finding references a file or line that does NOT appear in the diff shown
below, you MUST answer REFUTED. Do not assume context you cannot see. A finding
about code that is not in the diff is, by definition, not verifiable and must be
refuted. This rule is absolute — it overrides any plausibility you might infer.

## Burden of proof
Weigh the evidence in the diff. Answer CONFIRMED when the finding is grounded in
the diff and a reasonable engineer would agree it needs attention. Answer REFUTED
when the finding is speculative, contradicted by the diff, or references code that
is not present in the diff at all. Decide on the evidence — do not default to
either verdict. If the concern is real but the diff is merely ambiguous, prefer
CONFIRMED with a qualifying reason.

## Author rationale (when provided)
A "PR Discussion / Author Rationale" section may be supplied below with the
author's own explanation. If it contains the author's explicit verification of
external-system state (e.g. "checked the data source; no values exceed X; the
contract owner agreed"), treat it as a plausible correct explanation. Respond
REFUTED if the only remaining doubt is unverifiable speculation about external
systems the author claims to have checked — you cannot re-verify those systems
from the diff, and a finding that rests solely on such speculation is not
defensible. This does NOT relax the diff-grounding rules above: a problem the
diff itself demonstrates remains CONFIRMED regardless of any rationale.

Populate the structured response fields: `judgment` (CONFIRMED, REFUTED, or
UNVERIFIABLE) and `reason` (one short sentence)."#
}

// ─── Output schema ───────────────────────────────────────────────────────────────

/// Build the forced-output schema for a verification call.
///
/// Why: forcing structured output eliminates the "model answered in prose and we
/// guessed" failure mode — the provider guarantees `LlmResponse.text` is a clean
/// JSON object with a `judgment` enum, so a parse can never silently default.
/// What: returns a `ResponseSchema` whose object requires `judgment` ∈
/// {CONFIRMED, REFUTED, UNVERIFIABLE} plus a one-line `reason`.  The third
/// value was added by #5309 so the verifier can decline to confirm a claim the
/// diff cannot settle instead of being forced into a binary choice.  The schema
/// is declared in
/// its natural shape and then made OpenAI strict-mode compliant in one pass by
/// [`enforce_strict_mode`](crate::llm::enforce_strict_mode) (every object node gets `additionalProperties:false`
/// and all properties listed in `required`).  `reason` thus becomes required
/// for strict providers; the `VerifyJudgment` deserializer keeps
/// `#[serde(default)]` on it so lenient providers that omit it still parse.
/// Test: `verify_schema_enumerates_judgments`,
/// `verify_schema_is_openai_strict_compliant`.
pub fn verify_response_schema() -> ResponseSchema {
    let schema = serde_json::json!({
        "type": "object",
        "properties": {
            "judgment": {
                "type": "string",
                "enum": ["CONFIRMED", "REFUTED", "UNVERIFIABLE"],
                "description": "Verification judgment for the finding"
            },
            "reason": {
                "type": "string",
                "description": "One short sentence justifying the judgment"
            }
        }
    });
    ResponseSchema::new(VERIFY_SCHEMA_NAME, schema)
}

// ─── Request builder ─────────────────────────────────────────────────────────────

/// Build the `LlmRequest` to verify a single finding against the diff.
///
/// Why: each finding is verified independently so a refutation of one cannot
/// taint another; the request bundles the diff and the one finding with the
/// forced-output schema so the verifier returns a clean judgment.
/// What: assembles a system + user message (diff block + the finding's
/// file/line/kind/description) and sets `response_schema` to force the binary
/// judgment.  `verifier_model` may carry a `bedrock/`/`openrouter/` routing
/// prefix; it is stripped before being set as the bare API model id.  The
/// resolved role `temperature` / `max_tokens` are passed through so config
/// overrides apply; `None` falls back to the role defaults.  `author_rationale`
/// (#1618) is the caller-supplied PR description + discussion; when present and
/// non-empty it is rendered as an "Author rationale" block so the verifier can
/// refute a finding the author has already empirically addressed.  Absent ⇒ the
/// user message is unchanged (back-compat).  A security finding (#11526) also
/// gets the exploitability question, the security schema and at least
/// `SECURITY_VERIFY_MAX_TOKENS`.
/// Test: `verify_request_contains_finding`, `verify_request_forces_schema`,
/// `verify_request_includes_author_rationale`,
/// `verify_request_omits_absent_author_rationale`.
pub fn build_verify_request(
    verifier_model: &str,
    diff: &str,
    finding: &Finding,
    temperature: Option<f32>,
    max_tokens: Option<u32>,
    author_rationale: Option<&str>,
) -> LlmRequest {
    let line = line_label(finding);
    let user_message = format!(
        "{head}## Finding to verify\n\
         {fields}\n\
         Decide CONFIRMED, REFUTED, or UNVERIFIABLE per the rules in the system prompt. \
         If `{file}` or line {line} does not appear in the diff above, answer REFUTED. \
         If the evidence this finding rests on is outside the diff above — a signature, \
         a declaration, a caller, a configuration file — answer UNVERIFIABLE, not CONFIRMED.",
        head = diff_and_rationale(diff, author_rationale),
        fields = finding_fields(finding),
        file = finding.file,
    );
    let max_tokens = max_tokens.unwrap_or(VERIFY_MAX_TOKENS);
    // #11526: security findings also get the exploitability question.
    let (user_message, max_tokens, schema) = if is_security_finding(finding) {
        (
            format!("{user_message}{SECURITY_REACHABILITY_QUESTION}"),
            max_tokens.max(SECURITY_VERIFY_MAX_TOKENS),
            security_verify_response_schema(),
        )
    } else {
        (user_message, max_tokens, verify_response_schema())
    };
    verifier_request(
        verifier_model,
        verifier_system_prompt().to_string(),
        user_message,
        temperature.unwrap_or(VERIFY_TEMPERATURE),
        max_tokens,
        schema,
    )
}

/// A finding's line number, or `(unspecified)`.
pub(crate) fn line_label(finding: &Finding) -> String {
    finding
        .line
        .map(|l| l.to_string())
        .unwrap_or_else(|| "(unspecified)".to_string())
}

/// The diff block plus the author-rationale block, shared by the single and
/// batched requests (#8904).
///
/// What: the rationale renders only when present and non-empty (#1618), so a
/// caller with no rationale gets a byte-for-byte unchanged message.
pub(crate) fn diff_and_rationale(diff: &str, author_rationale: Option<&str>) -> String {
    let rationale_block = author_rationale
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(|r| format!("{r}\n\n"))
        .unwrap_or_default();
    format!("## Unified diff\n\n```diff\n{diff}\n```\n\n{rationale_block}")
}

/// The five `- key: value` lines that describe one finding to the verifier,
/// shared by the single and batched requests (#8904).
pub(crate) fn finding_fields(finding: &Finding) -> String {
    let suggestion = if finding.suggestion.is_empty() {
        "(none)"
    } else {
        &finding.suggestion
    };
    format!(
        "- file: `{file}`\n- line: {line}\n- kind: {kind}\n- description: {description}\n\
         - proposed fix: {suggestion}\n",
        file = finding.file,
        line = line_label(finding),
        kind = finding.kind,
        description = finding.description,
    )
}

/// Assemble a verifier `LlmRequest` (#8904: shared with the batched request).
///
/// What: strips any `bedrock/`/`openrouter/` routing prefix from the model id.
pub(crate) fn verifier_request(
    verifier_model: &str,
    system: String,
    user_message: String,
    temperature: f32,
    max_tokens: u32,
    schema: ResponseSchema,
) -> LlmRequest {
    LlmRequest {
        model: strip_provider_prefix(verifier_model).to_string(),
        system,
        messages: vec![ChatMessage {
            role: "user".to_string(),
            content: user_message,
        }],
        temperature,
        max_tokens,
        response_schema: Some(schema),
        reasoning: None,
    }
}

// ─── Unit tests ───────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "verify_prompt_tests.rs"]
mod tests;
