//! Tests for provider + model pairs and the capability table (#12518).

use super::pair::*;
use crate::llm::{CacheControl, ChatMessage, ChatRequest};
use crate::provider::CachePlacement;

/// A one-message request for `model` with a cache marker and temperature 0.
fn request(model: &str, max_tokens: Option<u32>) -> ChatRequest {
    let mut system = ChatMessage::system("sys");
    system.cache_control = Some(CacheControl::ephemeral());
    ChatRequest {
        model: model.to_string(),
        messages: vec![system, ChatMessage::user("hi")],
        temperature: Some(0.0),
        max_tokens,
        tools: None,
        tool_choice: None,
        usage: None,
        response_schema: None,
        stop: None,
    }
}

/// Why: an unknown provider must be a clear error, never a fallback.
/// What: every canonical name and the `ollama` alias parse, case-insensitive;
/// an unknown name errors naming itself and the accepted set; serde agrees.
/// Test: this test.
#[test]
fn provider_names_parse_and_unknown_is_an_error() {
    for (raw, expected) in [
        ("openrouter", RouteProvider::OpenRouter),
        ("Bedrock", RouteProvider::Bedrock),
        ("fireworks", RouteProvider::Fireworks),
        ("together", RouteProvider::Together),
        ("atlascloud", RouteProvider::AtlasCloud),
        ("local", RouteProvider::Local),
        ("ollama", RouteProvider::Local),
    ] {
        assert_eq!(raw.parse::<RouteProvider>(), Ok(expected), "{raw}");
    }
    let err = "azure".parse::<RouteProvider>().expect_err("unknown");
    let text = err.to_string();
    assert!(text.contains("unknown provider `azure`"), "{text}");
    assert!(
        text.contains("bedrock") && text.contains("openrouter"),
        "{text}"
    );

    let from_json: Result<RouteProvider, _> = serde_json::from_str("\"azure\"");
    assert!(from_json.is_err(), "serde must refuse an unknown provider");
    assert_eq!(
        serde_json::to_string(&RouteProvider::AtlasCloud).expect("serializes"),
        "\"atlascloud\""
    );
}

/// Why: with no provider set, behaviour must be unchanged.
/// What: `route_slug(None, m)` is `m` for every slug family.
/// Test: this test.
#[test]
fn route_slug_unset_provider_is_unchanged() {
    for slug in [
        "moonshotai/kimi-k3",
        "bedrock/us.amazon.ergo-1.0",
        "fireworks/accounts/fireworks/models/x",
        "openrouter/auto",
    ] {
        assert_eq!(route_slug(None, slug), slug);
    }
}

/// Why: a set provider must select the backend even for an id with no prefix,
/// or a prefix that would route elsewhere.
/// What: each composed slug routes to the named provider; a slug already
/// routed there is unchanged.
/// Test: this test.
#[test]
fn route_slug_forces_the_named_backend() {
    let cases = [
        (
            RouteProvider::Bedrock,
            "us.moonshotai.kimi-k3",
            "bedrock/us.moonshotai.kimi-k3",
        ),
        (
            RouteProvider::Bedrock,
            "bedrock/us.amazon.ergo-1.0",
            "bedrock/us.amazon.ergo-1.0",
        ),
        (
            RouteProvider::OpenRouter,
            "moonshotai/kimi-k3",
            "moonshotai/kimi-k3",
        ),
        (
            RouteProvider::OpenRouter,
            "fireworks/x/y",
            "openrouter/fireworks/x/y",
        ),
        (
            RouteProvider::Fireworks,
            "accounts/fireworks/models/x",
            "fireworks/accounts/fireworks/models/x",
        ),
        (RouteProvider::Local, "qwen3:30b", "local/qwen3:30b"),
    ];
    for (provider, model, expected) in cases {
        let slug = route_slug(Some(provider), model);
        assert_eq!(slug, expected, "{provider} + {model}");
        assert_eq!(
            routed_provider(&slug),
            provider,
            "{slug} must route to {provider}"
        );
    }
}

/// Why: the forced OpenRouter marker must never corrupt a real
/// `openrouter/*` model id.
/// What: stripped for a remainder that routes elsewhere, kept otherwise.
/// Test: this test.
#[test]
fn forced_openrouter_marker_is_stripped_only_when_forced() {
    assert_eq!(
        strip_forced_openrouter("openrouter/fireworks/x"),
        "fireworks/x"
    );
    assert_eq!(strip_forced_openrouter("openrouter/bedrock/m"), "bedrock/m");
    assert_eq!(
        strip_forced_openrouter("openrouter/auto"),
        "openrouter/auto"
    );
    assert_eq!(strip_forced_openrouter("z-ai/glm-5.3"), "z-ai/glm-5.3");
}

/// Why: routing with no provider is the slug prefix, as before #12518.
/// Test: this test.
#[test]
fn routed_provider_follows_the_slug_prefix() {
    for (slug, expected) in [
        ("bedrock/us.amazon.ergo-1.0", RouteProvider::Bedrock),
        ("fireworks/x", RouteProvider::Fireworks),
        ("together/x", RouteProvider::Together),
        ("atlascloud/openai/x", RouteProvider::AtlasCloud),
        ("ollama/qwen", RouteProvider::Local),
        ("moonshotai/kimi-k3", RouteProvider::OpenRouter),
        ("us.moonshotai.kimi-k3", RouteProvider::OpenRouter),
    ] {
        assert_eq!(routed_provider(slug), expected, "{slug}");
    }
}

/// Why: table rows key on the Bedrock base id, whatever spelling reaches us.
/// Test: this test.
#[test]
fn bedrock_base_id_strips_prefix_arn_and_region() {
    for (slug, expected) in [
        ("bedrock/us.amazon.ergo-1.0", "amazon.ergo-1.0"),
        ("bedrock/amazon.ergo-1.0", "amazon.ergo-1.0"),
        ("bedrock/global.moonshotai.kimi-k3", "moonshotai.kimi-k3"),
        (
            "bedrock/arn:aws:bedrock:us-east-1::foundation-model/qwen.qwen3-coder-next-v1:0",
            "qwen.qwen3-coder-next-v1:0",
        ),
    ] {
        assert_eq!(bedrock_base_id(slug), expected, "{slug}");
    }
}

/// Why: every pair the brief names must be representable and split to the
/// right provider and native id.
/// Test: this test.
#[test]
fn pair_of_splits_every_required_pair() {
    for (slug, provider, native) in [
        (
            "bedrock/us.amazon.ergo-1.0",
            RouteProvider::Bedrock,
            "amazon.ergo-1.0",
        ),
        (
            "bedrock/us.moonshotai.kimi-k3",
            RouteProvider::Bedrock,
            "moonshotai.kimi-k3",
        ),
        (
            "moonshotai/kimi-k3",
            RouteProvider::OpenRouter,
            "moonshotai/kimi-k3",
        ),
        (
            "bedrock/qwen.qwen3-coder-next",
            RouteProvider::Bedrock,
            "qwen.qwen3-coder-next",
        ),
        ("z-ai/glm-5.3", RouteProvider::OpenRouter, "z-ai/glm-5.3"),
    ] {
        assert_eq!(pair_of(slug), (provider, native.to_string()), "{slug}");
    }
}

/// Why: the table must cover caching, temperature, reasoning replay and
/// minimum `max_tokens` for each required pair.
/// What: Ergo caches the system prompt only (#12699), rejects temperature and
/// needs 8192; Kimi K3 is a
/// different row per backend; Qwen3 Coder Next does not replay reasoning.
/// #12703: GLM on Bedrock caches the system prompt only; Kimi K3/K3.1 and
/// Qwen3 Coder Next on Bedrock send no cache marker (Bedrock rejects it) and
/// Kimi sends no temperature; the OpenRouter rows cache nothing and take
/// temperature.
/// Test: this test.
#[test]
fn pair_capabilities_cover_every_required_pair() {
    let ergo = pair_capabilities("bedrock/us.amazon.ergo-1.0");
    assert_eq!(ergo.cache, CachePlacement::SYSTEM);
    assert!(!ergo.temperature);
    assert_eq!(ergo.min_max_tokens, Some(8192));

    for slug in ["moonshotai/kimi-k3", "z-ai/glm-5.3"] {
        let caps = pair_capabilities(slug);
        assert!(caps.temperature && caps.cache.is_none(), "{slug}");
        assert_eq!(caps.min_max_tokens, None, "{slug}");
    }
    for (slug, cache, temperature) in [
        ("bedrock/us.moonshotai.kimi-k3", CachePlacement::NONE, false),
        (
            "bedrock/us.moonshotai.kimi-k3.1",
            CachePlacement::NONE,
            false,
        ),
        ("bedrock/qwen.qwen3-coder-next", CachePlacement::NONE, true),
        ("bedrock/us.zai.glm-5.3", CachePlacement::SYSTEM, true),
    ] {
        let caps = pair_capabilities(slug);
        assert_eq!(caps.cache, cache, "{slug}");
        assert_eq!(caps.temperature, temperature, "{slug}");
        assert_eq!(caps.min_max_tokens, None, "{slug}");
    }
    let qwen = pair_capabilities("bedrock/us.qwen.qwen3-coder-next");
    assert!(!qwen.reasoning_replay);
}

/// Why: a pair with no row must keep its backend's behaviour.
/// What: an Anthropic Bedrock slug and an `anthropic/*` OpenRouter slug keep
/// caching; a plain OpenRouter slug keeps it off.
/// Test: this test.
#[test]
fn unlisted_pairs_keep_backend_defaults() {
    for slug in [
        "bedrock/us.anthropic.claude-sonnet-4-6",
        "anthropic/claude-sonnet-4-5",
    ] {
        assert_eq!(pair_capabilities(slug).cache, CachePlacement::DEFAULT_ON);
    }
    let plain = pair_capabilities("openai/gpt-4o-mini");
    assert!(plain.cache.is_none() && plain.temperature && plain.reasoning_replay);
    assert_eq!(plain.min_max_tokens, None);
}

/// Why: Ergo must be sent max_tokens >= 8192, no temperature, and no cache
/// marker but the system prompt's (#12699), on the first request.
/// What: a 4096 cap is raised; an absent cap is set; a larger one is kept;
/// the system marker stays and a user-turn marker is cleared.
/// Test: this test.
#[test]
fn shape_request_applies_ergo_caps() {
    for (given, expected) in [(Some(4096), 8192), (None, 8192), (Some(16_000), 16_000)] {
        let mut req = request("bedrock/us.amazon.ergo-1.0", given);
        req.messages[1].cache_control = Some(CacheControl::ephemeral());
        let shaped = shape_request(&req);
        assert_eq!(shaped.max_tokens, Some(expected), "{given:?}");
        assert_eq!(shaped.temperature, None);
        let marked: Vec<bool> = shaped
            .messages
            .iter()
            .map(|m| m.cache_control.is_some())
            .collect();
        assert_eq!(marked, vec![true, false], "{given:?}");
    }
}

/// Why: an unlisted pair must be sent exactly what the caller built.
/// Test: this test.
#[test]
fn shape_request_leaves_unlisted_pairs_borrowed() {
    let req = request("bedrock/us.anthropic.claude-sonnet-4-6", Some(1024));
    assert!(matches!(shape_request(&req), std::borrow::Cow::Borrowed(_)));
}
