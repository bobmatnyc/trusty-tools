//! #12518: per-run cache placement and 1M context-window overrides.
//!
//! Test: this module.

use std::borrow::Cow;
use std::collections::HashMap;

use serde_json::json;
use trusty_common::inference::{CacheControl, ChatMessage, ChatRequest};

use super::pair::shape_request_with;
use super::request_overrides::{
    BEDROCK_1M_BETA_ENV, CACHE_PLACEMENT_ENV, CONTEXT_WINDOW_ENV, DEFAULT_BEDROCK_1M_BETA,
    DroppedMarkers, InvalidOverride, ONE_MILLION_TOKENS,
};
use super::routing::resolve_context_window_with;
use super::{CachePlacement, RequestOverrides};

const ERGO: &str = "bedrock/us.amazon.ergo-1.0";
const OPUS: &str = "bedrock/us.anthropic.claude-opus-5-5";

/// `vars` resolved as the environment.
fn try_resolve(vars: &[(&str, &str)]) -> Result<RequestOverrides, InvalidOverride> {
    let vars: HashMap<String, String> = vars
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    RequestOverrides::from_lookup(|name| vars.get(name).cloned())
}

/// Overrides resolved from valid `vars`.
fn resolved(vars: &[(&str, &str)]) -> RequestOverrides {
    try_resolve(vars).expect("valid overrides")
}

/// Why (#12518): the probe names placements by hand; every spelling must
/// parse to the same placement and a typo must be refused.
/// What: parses each documented form, checks `Display` round-trips, and
/// rejects an unknown token.
/// Test: this test.
#[test]
fn cache_placement_parses_every_spelling_and_rejects_unknown() {
    let none: CachePlacement = "none".parse().expect("none");
    assert!(none.is_none());
    assert_eq!(
        "all".parse::<CachePlacement>().expect("all"),
        CachePlacement::DEFAULT_ON
    );
    let mixed: CachePlacement = " System + TOOLS,user ".parse().expect("a list");
    assert_eq!(
        mixed,
        CachePlacement {
            system: true,
            tools: true,
            messages: false,
            user: true,
        }
    );
    assert_eq!(mixed.to_string(), "system,tools,user");
    assert_eq!(none.to_string(), "none");
    assert!("system,history".parse::<CachePlacement>().is_err());
    // #12518: `all` is OR-ed in, so a token before it survives.
    assert_eq!(
        "user+all".parse::<CachePlacement>().expect("user+all"),
        CachePlacement {
            user: true,
            ..CachePlacement::DEFAULT_ON
        }
    );
}

/// Why (#12518): with nothing set, no request may change.
/// What: an empty environment resolves to the default overrides: no forced
/// placement, no 1M window, the default flag held ready.
/// Test: this test.
#[test]
fn unset_environment_changes_nothing() {
    let unset = resolved(&[]);
    assert_eq!(unset, RequestOverrides::default());
    assert!(!unset.cache_forced());
    assert_eq!(unset.context_window(OPUS), None);
    assert_eq!(unset.bedrock_request_fields(OPUS), None);
    assert_eq!(
        resolve_context_window_with(OPUS, &unset),
        200_000,
        "the table's answer is kept"
    );
}

/// Why (#12518): a typo'd override must fail the run, never run it on the
/// defaults; empty means unset.
/// What: a trailing comma, an unknown token and an unreadable window are
/// errors naming the variable and the value; empty values resolve as unset.
/// Test: this test.
#[test]
fn invalid_values_are_errors_naming_the_variable() {
    for (var, value) in [
        (CACHE_PLACEMENT_ENV, "system,"),
        (CACHE_PLACEMENT_ENV, "everywhere"),
        (CONTEXT_WINDOW_ENV, "1_000_000"),
        (CONTEXT_WINDOW_ENV, "2m"),
    ] {
        let err = try_resolve(&[(var, value)]).expect_err("an unreadable value is an error");
        assert_eq!((err.var, err.value.as_str()), (var, value));
        let message = err.to_string();
        assert!(
            message.contains(var) && message.contains(value),
            "{message}"
        );
    }
    let empty = resolved(&[(CACHE_PLACEMENT_ENV, " "), (CONTEXT_WINDOW_ENV, "")]);
    assert_eq!(empty, RequestOverrides::default());
}

/// Why (#12518): compaction trims against the resolved window; a run on the
/// 1M window must not trim Claude or Ergo early, and must not claim 1M for a
/// model that does not take it.
/// What: with `TCODE_CONTEXT_WINDOW=1m`, Claude and Ergo on Bedrock resolve to
/// 1,000,000; a 128K model and an unknown model keep their table values.
/// Test: this test.
#[test]
fn one_million_window_applies_only_to_1m_models() {
    for value in ["1m", "1M", "1000000"] {
        let one_m = resolved(&[(CONTEXT_WINDOW_ENV, value)]);
        for model in [ERGO, OPUS, "bedrock/us.anthropic.claude-sonnet-4-6"] {
            assert_eq!(
                resolve_context_window_with(model, &one_m),
                ONE_MILLION_TOKENS,
                "{model} with {value}"
            );
        }
        assert_eq!(
            resolve_context_window_with("openai/gpt-4o", &one_m),
            128_000
        );
        assert_eq!(
            resolve_context_window_with("some-vendor/unheard-of-model-v1", &one_m),
            128_000
        );
    }
}

/// Why (#12518): Opus on Bedrock is asked for the 1M window through
/// `anthropic_beta`; Ergo has no such opt-in and must get no field.
/// What: with the window requested, Opus gets the default flag (or the
/// override) and Ergo gets none; an empty flag sends nothing.
/// Test: this test.
#[test]
fn bedrock_1m_flag_is_sent_for_opus_and_not_ergo() {
    let one_m = resolved(&[(CONTEXT_WINDOW_ENV, "1m")]);
    assert_eq!(
        one_m.bedrock_request_fields(OPUS),
        Some(json!({"anthropic_beta": [DEFAULT_BEDROCK_1M_BETA]}))
    );
    assert_eq!(one_m.bedrock_request_fields(ERGO), None);

    let custom = resolved(&[
        (CONTEXT_WINDOW_ENV, "1m"),
        (BEDROCK_1M_BETA_ENV, "context-1m-test"),
    ]);
    assert_eq!(
        custom.bedrock_request_fields(OPUS),
        Some(json!({"anthropic_beta": ["context-1m-test"]}))
    );

    let empty = resolved(&[(CONTEXT_WINDOW_ENV, "1m"), (BEDROCK_1M_BETA_ENV, "")]);
    assert_eq!(empty.bedrock_request_fields(OPUS), None);
    assert_eq!(empty.context_window(OPUS), Some(ONE_MILLION_TOKENS));
}

/// Why (#12518): the pair table strips Ergo's history cache markers before
/// any transport; a forced placement is the probe and must reach Bedrock.
/// What: a marked Ergo request keeps every marker under a forced placement;
/// without one it keeps only the system marker (#12699). Opus keeps both
/// either way.
/// Test: this test.
#[test]
fn forced_placement_survives_pair_shaping() {
    let marked = |model: &str| {
        let mut system = ChatMessage::system("You are the PM.");
        system.cache_control = Some(CacheControl::ephemeral());
        let mut user = ChatMessage::user("go");
        user.cache_control = Some(CacheControl::ephemeral());
        ChatRequest::new(model, vec![system, user])
    };
    let markers = |r: &Cow<'_, ChatRequest>| {
        r.messages
            .iter()
            .map(|m| m.cache_control.is_some())
            .collect::<Vec<_>>()
    };
    let forced = resolved(&[(CACHE_PLACEMENT_ENV, "system")]);
    let unset = RequestOverrides::default();

    let ergo = marked(ERGO);
    assert_eq!(markers(&shape_request_with(&ergo, &forced)), [true, true]);
    // #12699: Ergo's own placement keeps the system marker only.
    assert_eq!(markers(&shape_request_with(&ergo, &unset)), [true, false]);

    let opus = marked(OPUS);
    assert_eq!(markers(&shape_request_with(&opus, &forced)), [true, true]);
    assert_eq!(markers(&shape_request_with(&opus, &unset)), [true, true]);
}

/// Why (#12518): a Stage 1 result must say which overrides it ran under and
/// which forced markers never reached Bedrock.
/// What: the report carries the placement, the window, the flag and the
/// deduplicated dropped markers in order; unforced it reports `null`.
/// Test: this test.
#[test]
fn report_names_settings_and_dropped_markers() {
    let dropped = DroppedMarkers::default();
    dropped.note("tools (floor)");
    dropped.note("system (floor)");
    dropped.note("tools (floor)");
    let forced = resolved(&[(CACHE_PLACEMENT_ENV, "all"), (CONTEXT_WINDOW_ENV, "1m")]);
    assert_eq!(
        forced.report_json(&dropped),
        json!({
            "cache_placement": "system,tools,messages",
            "context_window_1m": true,
            "bedrock_1m_beta": DEFAULT_BEDROCK_1M_BETA,
            "forced_markers_dropped": ["system (floor)", "tools (floor)"],
        })
    );
    let unset = RequestOverrides::default().report_json(&DroppedMarkers::default());
    assert_eq!(unset["cache_placement"], serde_json::Value::Null);
    assert_eq!(unset["forced_markers_dropped"], json!([]));
}
