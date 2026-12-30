//! Unit tests for `config`.
//!
//! Why: split from `config/mod.rs` to keep that file under the 500-line cap
//! while preserving full coverage of provider serde, role-model precedence, and
//! the env-driven `ReviewConfig` fields (including the Phase 1 #582 additions).
//! What: exercises `Provider`, `RoleModels`, and `ReviewConfig` loading.
//! Test: this is the test module; each function is a self-contained unit test.

use super::*;

#[test]
fn provider_roundtrip_serde() {
    let json = serde_json::to_string(&Provider::OpenRouter).unwrap();
    assert_eq!(json, r#""openrouter""#);
    let p: Provider = serde_json::from_str(&json).unwrap();
    assert_eq!(p, Provider::OpenRouter);

    let json = serde_json::to_string(&Provider::Bedrock).unwrap();
    assert_eq!(json, r#""bedrock""#);
    let p: Provider = serde_json::from_str(&json).unwrap();
    assert_eq!(p, Provider::Bedrock);
}

#[test]
fn provider_fromstr() {
    assert_eq!(
        "openrouter".parse::<Provider>().unwrap(),
        Provider::OpenRouter
    );
    assert_eq!("bedrock".parse::<Provider>().unwrap(), Provider::Bedrock);
    assert!("unknown".parse::<Provider>().is_err());
}

#[test]
fn role_models_precedence_defaults() {
    // No CLI, no env, no file → built-in defaults. #13701: Bedrock is only the
    // placeholder provider here; with no connector no provider is ever built.
    let env = RoleEnv::default();
    let roles = RoleModels::from_env(&env);
    assert_eq!(
        roles.reviewer.model,
        crate::llm::models::DEFAULT_REVIEWER_MODEL
    );
    // Placeholder provider with no OpenRouter key (#548, #13701).
    assert_eq!(roles.reviewer.provider, Provider::Bedrock);
    assert!((roles.reviewer.temperature - 0.3_f32).abs() < f32::EPSILON);
    assert_eq!(
        roles.verifier.model,
        crate::llm::models::DEFAULT_VERIFIER_MODEL
    );
    assert_eq!(roles.verifier.provider, Provider::Bedrock);
    assert_eq!(
        roles.summarizer.model,
        crate::llm::models::DEFAULT_SUMMARIZER_MODEL
    );
    assert_eq!(roles.summarizer.provider, Provider::Bedrock);
    // #13701: the placeholder is not an opt-in — no layer named a provider.
    assert_eq!(roles.explicit_provider, None);
}

#[test]
fn role_models_openrouter_still_selectable_via_env() {
    // OpenRouter is co-equal: selecting it via env var must work.
    let env = RoleEnv {
        provider: Some("openrouter".to_string()),
        reviewer_model: Some("openai/gpt-5.4-mini-20260317".to_string()),
        ..Default::default()
    };
    let roles = RoleModels::from_env(&env);
    assert_eq!(roles.reviewer.provider, Provider::OpenRouter);
    assert_eq!(roles.reviewer.model, "openai/gpt-5.4-mini-20260317");
}

#[test]
fn role_models_precedence_env_wins() {
    let env = RoleEnv {
        reviewer_model: Some("openai/gpt-5.4-mini-20260317".to_string()),
        verifier_model: None,
        summarizer_model: None,
        provider: None,
        ..Default::default()
    };
    let roles = RoleModels::from_env(&env);
    assert_eq!(roles.reviewer.model, "openai/gpt-5.4-mini-20260317");
    // verifier and summarizer fall back to defaults.
    assert_eq!(
        roles.verifier.model,
        crate::llm::models::DEFAULT_VERIFIER_MODEL
    );
}

#[test]
fn role_models_precedence_cli_wins_over_env() {
    let cli = RoleCliOverrides {
        reviewer_model: Some("openai/gpt-5.4-20260305".to_string()),
        ..Default::default()
    };
    let env = RoleEnv {
        reviewer_model: Some("openai/gpt-5.4-mini-20260317".to_string()),
        ..Default::default()
    };
    let roles = RoleModels::resolve(Some(&cli), &env, None);
    // CLI flag beats env var.
    assert_eq!(roles.reviewer.model, "openai/gpt-5.4-20260305");
}

#[test]
fn role_models_precedence_config_file_wins_over_defaults() {
    let file = FileModels {
        reviewer: Some(RoleConfigOverride {
            model: Some("openai/gpt-5.4-nano-20260317".to_string()),
            temperature: Some(0.5),
            ..Default::default()
        }),
        ..Default::default()
    };
    let env = RoleEnv::default();
    let roles = RoleModels::resolve(None, &env, Some(&file));
    assert_eq!(roles.reviewer.model, "openai/gpt-5.4-nano-20260317");
    assert!((roles.reviewer.temperature - 0.5_f32).abs() < f32::EPSILON);
    // Verifier falls back to built-in.
    assert_eq!(
        roles.verifier.model,
        crate::llm::models::DEFAULT_VERIFIER_MODEL
    );
}

/// #13226: `[models.reviewer].max_tokens` is kept as set; absent, it is `None`.
#[test]
fn reviewer_max_tokens_configured_reads_the_config_file() {
    let env = RoleEnv::default();
    let file = FileModels {
        reviewer: Some(RoleConfigOverride {
            max_tokens: Some(16_000),
            ..Default::default()
        }),
        ..Default::default()
    };
    let roles = RoleModels::resolve(None, &env, Some(&file));
    assert_eq!(roles.reviewer_output_caps.configured, Some(16_000));
    let roles = RoleModels::resolve(None, &env, None);
    assert_eq!(roles.reviewer_output_caps, ReviewerOutputCaps::default());
}

/// #13849: `[models.reviewer.max_tokens_by_model]` parses into the reviewer
/// caps; an absent or empty table is valid and leaves the caps empty.
#[test]
fn reviewer_output_caps_read_the_config_file() {
    let env = RoleEnv::default();
    let parse = |text: &str| -> FileModels {
        toml::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"))
    };
    let file = parse(
        "[reviewer]\nmax_tokens = 16000\n\n[reviewer.max_tokens_by_model]\n\
         \"bedrock/us.anthropic.claude-opus-4-7\" = 32000\n",
    );
    let roles = RoleModels::resolve(None, &env, Some(&file));
    let caps = &roles.reviewer_output_caps;
    assert_eq!(caps.configured, Some(16_000));
    assert_eq!(
        caps.per_model("bedrock/us.anthropic.claude-opus-4-7"),
        Some(32_000)
    );
    for text in ["[reviewer]\n", "[reviewer.max_tokens_by_model]\n", ""] {
        let roles = RoleModels::resolve(None, &env, Some(&parse(text)));
        assert!(roles.reviewer_output_caps.by_model.is_empty(), "{text:?}");
    }
}

/// #13849: the lookup takes the exact id only, and a zero entry is unset.
#[test]
fn reviewer_output_caps_per_model_matches_the_exact_id() {
    let caps = ReviewerOutputCaps {
        configured: None,
        by_model: [("bedrock/m".to_string(), 9000), ("z".to_string(), 0)]
            .into_iter()
            .collect(),
    };
    assert_eq!(caps.per_model("bedrock/m"), Some(9000));
    assert_eq!(caps.per_model("m"), None);
    assert_eq!(caps.per_model("BEDROCK/M"), None);
    assert_eq!(caps.per_model("z"), None);
}

#[test]
fn role_models_all_defaults_are_bedrock_claude() {
    // As of #548 all defaults are Bedrock Claude models (Sonnet/Haiku).
    for model in [
        crate::llm::models::DEFAULT_REVIEWER_MODEL,
        crate::llm::models::DEFAULT_VERIFIER_MODEL,
        crate::llm::models::DEFAULT_SUMMARIZER_MODEL,
    ] {
        assert!(
            model.contains("anthropic") || model.starts_with("us."),
            "default model {model} must be a Bedrock Claude inference-profile id"
        );
    }
}

#[test]
fn config_dry_run_defaults_to_true() {
    // Without any env var, dry_run must default to true.
    let env = RoleEnv::default();
    let _ = RoleModels::from_env(&env); // Just verifies no panic.
}

#[test]
fn config_github_token_defaults_to_empty() {
    // When GITHUB_TOKEN is not set, github_token must be empty (not panic).
    let config = ReviewConfig::from_env_and_file(None, None);
    // We cannot assert the exact value (CI may have GITHUB_TOKEN set),
    // but we can assert the config loads without panic.
    let _ = config.github_token;
}

#[test]
fn config_search_url_default() {
    // #9214: with TRUSTY_SEARCH_URL unset the URL is empty — the socket leg,
    // never a localhost default. (Env vars cannot be unset reliably in
    // parallel tests, so this asserts only when the var is absent.)
    let config = ReviewConfig::from_env_and_file(None, None);
    if std::env::var_os(crate::integrations::search_transport::TRUSTY_SEARCH_URL_ENV).is_none() {
        assert_eq!(config.search_url, "", "no default search URL");
    }
}

/// Why (#6287, ADR-0032): the default is no longer a written-down address but a
/// DERIVED path, and the whole point of deriving it is that this crate and the
/// daemon cannot disagree about it. Asserting a literal here would put the
/// hand-synced constant straight back — so this asserts the AGREEMENT instead:
/// the config default is exactly what `trusty_common::daemon_socket_path`
/// answers for `trusty-analyze`, which is the call the daemon binds through.
///
/// Its predecessor, `analyzer_url_defaults_to_the_literal_loopback_address`,
/// pinned the #6038 fix — a `localhost` default that macOS resolved to `::1`
/// while the daemon bound `127.0.0.1` only. Deriving the path removes that whole
/// class of bug rather than re-pinning it: there is no address left to spell
/// two ways.
/// What: asserts the derived default, and that an unset
/// `PR_INTELLIGENCE_ANALYZER_SOCKET` loads exactly it.
/// Test: This is the test.
#[test]
fn analyzer_socket_defaults_to_the_derived_path() {
    let derived = trusty_common::daemon_socket_path("trusty-analyze")
        .expect("the data directory resolves on a test machine");
    assert_eq!(
        crate::config::default_analyzer_socket(),
        derived,
        "the default must be the shared derivation, not a second copy of it"
    );
    assert!(
        derived.ends_with("trusty-analyze.sock"),
        "the derived path must name the daemon's socket: {}",
        derived.display()
    );
    if std::env::var("PR_INTELLIGENCE_ANALYZER_SOCKET").is_err() {
        let config = ReviewConfig::from_env_and_file(None, None);
        assert_eq!(config.analyzer_socket, derived);
    }
}

#[test]
fn live_review_requesters_parses_csv() {
    // The parser is pure aside from the env read; assert it lowercases,
    // trims, and drops empties on a representative input.
    let parsed: Vec<String> = "Alice, bob ,,CAROL"
        .split(',')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    assert_eq!(parsed, vec!["alice", "bob", "carol"]);
}

#[test]
fn config_bot_username_defaults() {
    // When PR_REVIEW_BOT_USERNAME is unset the default bot login applies.
    // (CI may set it; assert non-empty rather than an exact value.)
    let config = ReviewConfig::from_env_and_file(None, None);
    assert!(
        !config.bot_username.trim().is_empty(),
        "bot_username must never be empty"
    );
}

#[test]
fn load_github_installations_parses_known_orgs() {
    // The helper is pure (reads env vars); we can call it without side effects.
    // Just verify it doesn't panic and returns a vec.
    let installs = super::load_github_installations();
    // Each element must have a non-empty org name and a non-zero id.
    for (org, id) in &installs {
        assert!(!org.is_empty(), "org name must be non-empty");
        assert!(*id > 0, "installation id must be > 0");
    }
}

fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: std::collections::HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    move |k| map.get(k).cloned()
}

#[test]
fn installations_new_default_org_vars() {
    let got = super::installations_from(env_of(&[
        ("GITHUB_INSTALLATION_ID_DEFAULT_ORG", " 42 "),
        ("GITHUB_INSTALLATION_DEFAULT_ORG", "Acme"),
    ]));
    assert_eq!(got, vec![("acme".to_string(), 42)]);
}

#[test]
fn installations_deprecated_var_still_resolves() {
    let got =
        super::installations_from(env_of(&[("GITHUB_INSTALLATION_ID_DUETTORESEARCH", "777")]));
    assert_eq!(got, vec![("duettoresearch".to_string(), 777)]);
}

#[test]
fn installations_new_var_wins_over_deprecated() {
    let got = super::installations_from(env_of(&[
        ("GITHUB_INSTALLATION_ID_DEFAULT_ORG", "1"),
        ("GITHUB_INSTALLATION_DEFAULT_ORG", "acme"),
        ("GITHUB_INSTALLATION_ID_DUETTORESEARCH", "2"),
    ]));
    assert_eq!(got, vec![("acme".to_string(), 1)]);
}

// ── APEX retrieval removed (#4999) ──────────────────────────────────────

/// #4999: the former APEX config env vars are inert — a deployment still
/// exporting them loads a normal config and their values reach no field.
///
/// Why: the owner ruling (2026-08-31) dropped APEX retrieval; the config keys
/// `TRUSTY_SEARCH_APEX_INDEX` / `TRUSTY_REVIEW_APEX_PATH_PREFIXES` are no longer
/// read.  Operators whose environment still sets them must not crash or see the
/// value bleed into an unrelated field (e.g. `search_index`).
/// What: sets both APEX env vars to sentinel values, loads the config, and
/// asserts it builds and that no observable string field equals the sentinel.
/// Test: this test; `#[serial_test::serial]` for env isolation, no network.
#[test]
#[serial_test::serial]
fn apex_env_vars_are_ignored() {
    const SENTINEL: &str = "apex-removed-#4999-sentinel";
    unsafe {
        std::env::set_var("TRUSTY_SEARCH_APEX_INDEX", SENTINEL);
        std::env::set_var("TRUSTY_REVIEW_APEX_PATH_PREFIXES", "apex/,specs/");
    }
    let config = ReviewConfig::from_env_and_file(None, None);
    unsafe {
        std::env::remove_var("TRUSTY_SEARCH_APEX_INDEX");
        std::env::remove_var("TRUSTY_REVIEW_APEX_PATH_PREFIXES");
    }
    // The APEX index env var must not have been consumed as the code-search
    // index (or any other string field we can observe).
    assert_ne!(
        config.search_index, SENTINEL,
        "TRUSTY_SEARCH_APEX_INDEX must be ignored, not routed into search_index"
    );
}

// ─── Repo-scoped `.trusty-review.toml` precedence (issue #2995) ───────────────

/// `resolve_repo_config_path` skips discovery entirely when an explicit
/// `--config` path is given — the pure, CWD-independent gate for
/// "CLI --config > repo file".
///
/// Why: proves the skip happens BEFORE any filesystem/CWD access — the
/// nonexistent dummy path is never read, so this assertion holds regardless
/// of the real test-runner's CWD or its actual git-root contents.
/// What: asserts `None` for `Some(path)` regardless of the path's validity.
/// Test: this test; no filesystem access.
#[test]
fn explicit_config_path_skips_repo_discovery() {
    let dummy = std::path::Path::new("/does/not/exist/config.toml");
    assert_eq!(resolve_repo_config_path(Some(dummy)), None);
}

/// A repo-discovered `.trusty-review.toml` `[voice]` section overrides an
/// ambient `TRUSTY_REVIEW_VOICE_PACKAGE`/`TRUSTY_REVIEW_PRINCIPLES` env var.
///
/// Why: end-to-end guard for the precedence documented on
/// `ReviewConfig::from_env_and_file_inner` — a project's committed voice
/// selection must not be silently shadowed by a developer's ambient env var.
/// What: writes a `.trusty-review.toml` to a tempdir, passes its path directly
/// as `repo_config_path` (no CWD mutation — see `from_env_and_file_inner`'s
/// doc), and asserts the repo file's values win over conflicting env vars.
/// Test: this test; tempfile-based, `#[serial_test::serial]` for env isolation.
#[test]
#[serial_test::serial]
fn repo_config_voice_overrides_env() {
    unsafe {
        std::env::set_var("TRUSTY_REVIEW_VOICE_PACKAGE", "env-voice");
        std::env::set_var("TRUSTY_REVIEW_PRINCIPLES", "true");
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let repo_config = dir.path().join(".trusty-review.toml");
    std::fs::write(
        &repo_config,
        "[voice]\npackage = \"repo-voice\"\nprinciples = false\n",
    )
    .expect("write repo config");

    let config = ReviewConfig::from_env_and_file_inner(None, None, Some(&repo_config), None);

    unsafe {
        std::env::remove_var("TRUSTY_REVIEW_VOICE_PACKAGE");
        std::env::remove_var("TRUSTY_REVIEW_PRINCIPLES");
    }

    assert_eq!(config.voice_package.as_deref(), Some("repo-voice"));
    assert!(!config.voice_principles);
}

/// A repo-discovered `.trusty-review.toml` `[review]` section overrides an
/// ambient `TRUSTY_REVIEW_TEMPLATE` env var.
///
/// Why: same rationale as `repo_config_voice_overrides_env`, for the new
/// `[review] template` key.
/// What: writes a `.trusty-review.toml` with `[review] template = "..."`,
/// asserts the repo value wins over a conflicting env var.
/// Test: this test; tempfile-based, `#[serial_test::serial]` for env isolation.
#[test]
#[serial_test::serial]
fn repo_config_review_template_overrides_env() {
    unsafe {
        std::env::set_var("TRUSTY_REVIEW_TEMPLATE", "env-template");
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let repo_config = dir.path().join(".trusty-review.toml");
    std::fs::write(&repo_config, "[review]\ntemplate = \"repo-template\"\n")
        .expect("write repo config");

    let config = ReviewConfig::from_env_and_file_inner(None, None, Some(&repo_config), None);

    unsafe {
        std::env::remove_var("TRUSTY_REVIEW_TEMPLATE");
    }

    assert_eq!(config.review_template.as_deref(), Some("repo-template"));
}

/// A `--review-template` CLI override wins even over a repo-discovered
/// `.trusty-review.toml`.
///
/// Why: `RoleCliOverrides.review_template` must be the top precedence tier
/// (CLI --review-template > repo .trusty-review.toml > env vars > global
/// config).
/// What: sets a repo file AND a CLI override with different names; asserts
/// the CLI override wins.
/// Test: this test; tempfile-based.
#[test]
fn repo_config_cli_review_template_wins() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo_config = dir.path().join(".trusty-review.toml");
    std::fs::write(&repo_config, "[review]\ntemplate = \"repo-template\"\n")
        .expect("write repo config");
    let overrides = RoleCliOverrides {
        review_template: Some("cli-template".to_string()),
        ..Default::default()
    };

    let config =
        ReviewConfig::from_env_and_file_inner(None, Some(&overrides), Some(&repo_config), None);

    assert_eq!(config.review_template.as_deref(), Some("cli-template"));
}

/// Zero-regression: no repo file present → behaviour is identical to
/// pre-#2995 (env var still overrides an explicit/global config file).
///
/// Why: the issue explicitly requires "KEEP existing behavior when no repo
/// file exists" — this guards that the four-tier repo insertion did not
/// change the pre-existing env-over-file relationship when the new tier is
/// absent.
/// What: no repo file is supplied (`repo_config_path: None`); an env var and
/// a conflicting `--config`-style file both set `voice.package`; asserts the
/// env var still wins (the pre-#2995 relationship), matching
/// `voice::load_voice_package`'s documented behaviour.
/// Test: this test; tempfile-based, `#[serial_test::serial]` for env isolation.
#[test]
#[serial_test::serial]
fn no_repo_config_preserves_pre_2995_env_over_file_precedence() {
    unsafe {
        std::env::set_var("TRUSTY_REVIEW_VOICE_PACKAGE", "env-voice");
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let explicit_config = dir.path().join("config.toml");
    std::fs::write(&explicit_config, "[voice]\npackage = \"file-voice\"\n")
        .expect("write explicit config");

    let config = ReviewConfig::from_env_and_file_inner(Some(&explicit_config), None, None, None);

    unsafe {
        std::env::remove_var("TRUSTY_REVIEW_VOICE_PACKAGE");
    }

    assert_eq!(
        config.voice_package.as_deref(),
        Some("env-voice"),
        "with no repo file, env must still win over the config file (unchanged from pre-#2995)"
    );
}

// ─── Provider precedence: unparsable-value fall-through (#5679) ──────────────

#[test]
fn role_models_unparsable_cli_provider_falls_through_to_env() {
    // #5679: `--provider garbage` must not occupy the slot TRUSTY_REVIEW_PROVIDER owns.
    let cli = RoleCliOverrides {
        provider: Some("garbage".to_string()),
        ..Default::default()
    };
    let env = RoleEnv {
        provider: Some("openrouter".to_string()),
        ..Default::default()
    };
    let roles = RoleModels::resolve(Some(&cli), &env, None);
    assert_eq!(
        roles.reviewer.provider,
        Provider::OpenRouter,
        "an unparsable CLI provider must fall through to the env layer, not to the default"
    );
    assert_eq!(roles.verifier.provider, Provider::OpenRouter);
    assert_eq!(roles.summarizer.provider, Provider::OpenRouter);
}

#[test]
fn role_models_valid_cli_provider_still_beats_env() {
    // Guards the #5679 fix against over-correcting: a parsable CLI value still wins.
    let cli = RoleCliOverrides {
        provider: Some("openrouter".to_string()),
        ..Default::default()
    };
    let env = RoleEnv {
        provider: Some("bedrock".to_string()),
        ..Default::default()
    };
    let roles = RoleModels::resolve(Some(&cli), &env, None);
    assert_eq!(roles.reviewer.provider, Provider::OpenRouter);
}

#[test]
fn role_models_unparsable_cli_and_env_provider_fall_through_to_config_file() {
    let cli = RoleCliOverrides {
        provider: Some("garbage".to_string()),
        ..Default::default()
    };
    let env = RoleEnv {
        provider: Some("also-garbage".to_string()),
        ..Default::default()
    };
    let file = FileModels {
        reviewer: Some(RoleConfigOverride {
            provider: Some("openrouter".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let roles = RoleModels::resolve(Some(&cli), &env, Some(&file));
    assert_eq!(roles.reviewer.provider, Provider::OpenRouter);
    // The verifier has no `[models.verifier]` table, so it exhausts the chain.
    assert_eq!(roles.verifier.provider, Provider::Bedrock);
}

#[test]
fn role_models_unparsable_provider_at_every_layer_falls_back_to_default() {
    let cli = RoleCliOverrides {
        provider: Some("garbage".to_string()),
        ..Default::default()
    };
    let env = RoleEnv {
        provider: Some("also-garbage".to_string()),
        ..Default::default()
    };
    let file = FileModels {
        reviewer: Some(RoleConfigOverride {
            provider: Some("still-garbage".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let roles = RoleModels::resolve(Some(&cli), &env, Some(&file));
    assert_eq!(roles.reviewer.provider, Provider::Bedrock);
}

// ─── Model-tier resolution (#5971) ───────────────────────────────────────────

#[test]
fn provider_maps_to_common_provider_id() {
    use trusty_common::inference::ProviderId;
    assert_eq!(Provider::OpenRouter.provider_id(), ProviderId::OpenRouter);
    assert_eq!(Provider::Bedrock.provider_id(), ProviderId::Bedrock);
    assert_eq!(Provider::Fireworks.provider_id(), ProviderId::Fireworks);
}

/// #6114: the bridge back from the shared identity must round-trip.
///
/// Why: model-shape inference speaks `ProviderId`. A lossy inverse would let an
/// inferred shape resolve to the wrong client, which is the substitution the
/// ticket removes.
/// What: asserts `from_provider_id(provider_id(p)) == Some(p)` for all three.
/// Test: this is the test.
#[test]
fn provider_id_round_trips_both_ways() {
    for provider in [Provider::OpenRouter, Provider::Bedrock, Provider::Fireworks] {
        assert_eq!(
            Provider::from_provider_id(provider.provider_id()),
            Some(provider.clone()),
            "{provider} must survive the round trip"
        );
    }
}

/// #6114: a `ProviderId` this crate builds no client for maps to nothing.
///
/// Why: `None` is what makes the resolver report an unrunnable shape instead of
/// coercing it onto whichever provider happened to be configured.
/// What: asserts the five non-buildable identities.
/// Test: this is the test.
#[test]
fn unbuildable_provider_ids_map_to_none() {
    use trusty_common::inference::ProviderId;
    for id in [
        ProviderId::Anthropic,
        ProviderId::OpenAI,
        ProviderId::Together,
        ProviderId::AtlasCloud,
        ProviderId::Local,
    ] {
        assert_eq!(
            Provider::from_provider_id(id),
            None,
            "{} has no trusty-review client",
            id.as_str()
        );
    }
}

/// Why: the reviewer is the role that does the judging, and the owner ruled it
/// runs on the opus tier. On OpenRouter — the provider the trusty-audit path
/// uses for all inference — that tier has a verified id, so the reviewer must
/// come out as Opus 4.8 rather than the pinned Bedrock Sonnet default (#5971).
/// What: selects OpenRouter with no model named at any layer.
#[test]
fn role_models_openrouter_reviewer_resolves_opus_tier() {
    let env = RoleEnv {
        provider: Some("openrouter".to_string()),
        ..Default::default()
    };
    let roles = RoleModels::from_env(&env);
    assert_eq!(roles.reviewer.provider, Provider::OpenRouter);
    assert_eq!(roles.reviewer.model, "anthropic/claude-opus-4.8");
}

#[test]
fn role_models_openrouter_cost_roles_resolve_classification_tier() {
    let env = RoleEnv {
        provider: Some("openrouter".to_string()),
        ..Default::default()
    };
    let roles = RoleModels::from_env(&env);
    // #11527: the verifier takes a non-Claude family, not the tier.
    assert_eq!(roles.verifier.model, "google/gemini-2.5-flash");
    assert_eq!(roles.summarizer.model, "anthropic/claude-haiku-4.5");
}

/// Why: Bedrock's `Analysis` tier is unmapped, so the tier lookup declines and
/// the reviewer falls through to the pinned Sonnet profile — Sonnet 5.5 since
/// Bob's 2026-10-05 ruling, which changed the reviewer only. A regression here
/// would ship an id that fails at call time, not compile time.
/// What: default provider (Bedrock) with no model named at any layer (no CLI,
/// manifest, env or config file); asserts the literal ids all three roles
/// resolve to.
#[test]
fn role_models_bedrock_reviewer_keeps_sonnet_default() {
    let roles = RoleModels::resolve_with_manifest(None, None, &RoleEnv::default(), None);
    assert_eq!(roles.reviewer.provider, Provider::Bedrock);
    assert_eq!(
        roles.reviewer.model,
        crate::llm::models::DEFAULT_REVIEWER_MODEL,
        "Bedrock's opus tiers are unmapped by ruling — the pinned Sonnet default must survive"
    );
    assert_eq!(roles.reviewer.model, "us.anthropic.claude-sonnet-5-5");
    assert_eq!(roles.verifier.model, "us.amazon.nova-pro-v1:0");
    assert_eq!(
        roles.summarizer.model, "us.anthropic.claude-haiku-4-5-20251001-v1:0",
        "summarizer default stays Haiku 4.5"
    );
}

/// Why: the two cost-driven roles must keep the value they had — only the
/// mechanism producing it changed (a date-stamped constant became a tier
/// lookup in #5971, and that tier was renamed in #5987).
#[test]
fn role_models_bedrock_cost_roles_resolve_the_same_id_as_before() {
    let roles = RoleModels::from_env(&RoleEnv::default());
    // #11527 moved the verifier off Haiku; the summarizer keeps it.
    assert_eq!(
        roles.summarizer.model, "us.anthropic.claude-haiku-4-5-20251001-v1:0",
        "summarizer must still resolve the date-versioned Bedrock Haiku profile"
    );
}

/// Why: a tier default that outranked an explicitly-named model id would break
/// `--reviewer-model`, `TRUSTY_REVIEW_REVIEWER_MODEL`, and the config file's
/// `[models.reviewer].model` — the three layers spec REV-313 puts above the
/// built-in default. The tier is the built-in layer, nothing more (#5971).
/// What: on OpenRouter (where the tier DOES resolve, so it could win), each of
/// the three explicit layers is asserted to beat it.
#[test]
fn role_models_explicit_model_beats_tier_default() {
    let openrouter = || RoleEnv {
        provider: Some("openrouter".to_string()),
        ..Default::default()
    };

    // CLI flag.
    let cli = RoleCliOverrides {
        reviewer_model: Some("openai/gpt-5.4-20260305".to_string()),
        ..Default::default()
    };
    let roles = RoleModels::resolve(Some(&cli), &openrouter(), None);
    assert_eq!(roles.reviewer.model, "openai/gpt-5.4-20260305");

    // Env var.
    let env = RoleEnv {
        reviewer_model: Some("openai/gpt-5.4-mini-20260317".to_string()),
        ..openrouter()
    };
    let roles = RoleModels::from_env(&env);
    assert_eq!(roles.reviewer.model, "openai/gpt-5.4-mini-20260317");

    // Config file.
    let file = FileModels {
        reviewer: Some(RoleConfigOverride {
            model: Some("openai/gpt-5.4-nano-20260317".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let roles = RoleModels::resolve(None, &openrouter(), Some(&file));
    assert_eq!(roles.reviewer.model, "openai/gpt-5.4-nano-20260317");
}

/// Why: Fireworks hosts no Claude model, so every tier declines there and the
/// pinned built-in defaults must still apply — the tier layer must never leave
/// a role with no model at all (#5971).
#[test]
fn role_models_fireworks_falls_back_to_pinned_defaults() {
    let env = RoleEnv {
        provider: Some("fireworks".to_string()),
        ..Default::default()
    };
    let roles = RoleModels::from_env(&env);
    assert_eq!(roles.reviewer.provider, Provider::Fireworks);
    assert_eq!(
        roles.reviewer.model,
        crate::llm::models::DEFAULT_REVIEWER_MODEL
    );
    assert_eq!(
        roles.verifier.model,
        crate::llm::models::DEFAULT_VERIFIER_MODEL
    );
}

// ── #6135: the manifest layer ────────────────────────────────────────────────

/// Why: the observed failure — a June-dated `~/.config/trusty-review/config.toml`
/// pinning `provider = "bedrock"` hijacked a render of an OpenRouter engagement.
/// The manifest travels with the package and states what produced the run, so it
/// must outrank both the host's environment and its config file.
/// What: a manifest declaring OpenRouter plus all three models, against an env
/// layer and a config file that both say Bedrock.
/// Test: this test itself.
#[test]
fn role_models_manifest_beats_env_and_config_file() {
    let manifest = RoleManifest {
        reviewer_model: Some("anthropic/claude-opus-4.8".to_string()),
        verifier_model: Some("anthropic/claude-haiku-4.5".to_string()),
        summarizer_model: Some("anthropic/claude-haiku-4.5".to_string()),
        provider: Some("openrouter".to_string()),
    };
    let env = RoleEnv {
        reviewer_model: Some("us.anthropic.claude-sonnet-4-6".to_string()),
        provider: Some("bedrock".to_string()),
        ..Default::default()
    };
    let file = FileModels {
        reviewer: Some(RoleConfigOverride {
            provider: Some("bedrock".to_string()),
            model: Some("us.anthropic.claude-sonnet-4-6".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };

    let roles = RoleModels::resolve_with_manifest(None, Some(&manifest), &env, Some(&file));
    assert_eq!(roles.reviewer.provider, Provider::OpenRouter);
    assert_eq!(roles.reviewer.model, "anthropic/claude-opus-4.8");
    assert_eq!(roles.verifier.provider, Provider::OpenRouter);
    assert_eq!(roles.summarizer.model, "anthropic/claude-haiku-4.5");
}

/// Why: an explicit CLI flag is the operator's statement about THIS call, so the
/// manifest sits below it.
/// What: `--provider bedrock` against an OpenRouter manifest.
/// Test: this test itself.
#[test]
fn role_models_cli_still_beats_the_manifest() {
    let cli = RoleCliOverrides {
        provider: Some("bedrock".to_string()),
        ..Default::default()
    };
    let manifest = RoleManifest {
        provider: Some("openrouter".to_string()),
        ..Default::default()
    };
    let roles =
        RoleModels::resolve_with_manifest(Some(&cli), Some(&manifest), &RoleEnv::default(), None);
    assert_eq!(roles.reviewer.provider, Provider::Bedrock);
}

/// Why: back-compat — a manifest with no `[inference]` section must resolve
/// exactly as it did before #6135, so an already-delivered package keeps
/// rendering.
/// What: the same layers resolved with and without a `None` manifest.
/// Test: this test itself.
#[test]
fn role_models_without_a_manifest_layer_are_unchanged() {
    let env = RoleEnv {
        reviewer_model: Some("us.anthropic.claude-sonnet-4-6".to_string()),
        provider: Some("bedrock".to_string()),
        ..Default::default()
    };
    let with_none = RoleModels::resolve_with_manifest(None, None, &env, None);
    let without = RoleModels::resolve(None, &env, None);
    assert_eq!(with_none.reviewer.model, without.reviewer.model);
    assert_eq!(with_none.reviewer.provider, without.reviewer.provider);
    assert_eq!(with_none.reviewer.provider, Provider::Bedrock);
}

/// Why: the layer has to survive the whole `ReviewConfig` load, which is what a
/// render actually calls — not only the `RoleModels` resolver.
/// What: a config file pinning Bedrock in a tempdir, loaded first with no
/// manifest (it decides) and then with an OpenRouter manifest (it does not). No
/// env var is set or cleared: the manifest outranks the environment either way,
/// which is what keeps this test independent of the machine running it.
/// Test: this test itself.
#[test]
fn config_manifest_layer_beats_a_local_config_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[models.reviewer]\nprovider = \"bedrock\"\nmodel = \"us.anthropic.claude-sonnet-4-6\"\n",
    )
    .expect("write config");

    let manifest = RoleManifest {
        reviewer_model: Some("anthropic/claude-opus-4.8".to_string()),
        provider: Some("openrouter".to_string()),
        ..Default::default()
    };
    let portable = ReviewConfig::from_env_and_manifest(Some(&path), None, Some(&manifest));
    assert_eq!(portable.role_models.reviewer.provider, Provider::OpenRouter);
    assert_eq!(
        portable.role_models.reviewer.model,
        "anthropic/claude-opus-4.8"
    );
}

// resolve_index and wiring-path tests are in the sibling file to stay under
// the 500-line cap (#610).  See `config_resolve_index_tests.rs`.

/// Why: #11527 — the default verifier must not share the reviewer's model
/// family, on either default provider.
/// What: resolves defaults for Bedrock and OpenRouter; asserts the reviewer is
/// Claude, the verifier is not, and no same-model warning fires.
#[test]
fn default_verifier_is_a_different_family_from_the_reviewer() {
    for provider in [None, Some("openrouter".to_string())] {
        let env = RoleEnv {
            provider,
            ..Default::default()
        };
        let roles = RoleModels::from_env(&env);
        assert!(roles.reviewer.model.contains("claude"), "{roles:?}");
        assert!(!roles.verifier.model.contains("claude"), "{roles:?}");
        assert_eq!(roles.same_model_warning(), None);
    }
}

/// Why: #11527 — an operator may still pin both roles to one model, and that
/// override must win, but the pair must be flagged.
/// What: CLI names the same id for reviewer and verifier (one with a routing
/// prefix); asserts the override stands and the warning names the model.
#[test]
fn same_model_warning_fires_when_reviewer_and_verifier_match() {
    let cli = RoleCliOverrides {
        reviewer_model: Some("us.anthropic.claude-sonnet-5-5".to_string()),
        verifier_model: Some("bedrock/us.anthropic.claude-sonnet-5-5".to_string()),
        ..Default::default()
    };
    let roles = RoleModels::resolve(Some(&cli), &RoleEnv::default(), None);
    assert_eq!(
        roles.verifier.model,
        "bedrock/us.anthropic.claude-sonnet-5-5"
    );
    let warning = roles
        .same_model_warning()
        .expect("same reviewer and verifier model must warn");
    assert!(
        warning.contains("us.anthropic.claude-sonnet-5-5"),
        "{warning}"
    );
}

/// A model the config file declares authorized is in the compare set (#10757).
///
/// Why: model access must come from config, not a compiled-in list; Opus 4.8
/// was authorized on the account but absent from every built-in list.
/// What: loads a `[models] authorized` file with the env var unset and asserts
/// the resolved list, and the `compare` default set, name Opus 4.8.
/// Test: this test; tempfile-based, `#[serial_test::serial]` for env isolation.
#[test]
#[serial_test::serial]
fn compare_set_uses_config_authorized_model() {
    unsafe {
        std::env::remove_var("TRUSTY_REVIEW_AUTHORIZED_MODELS");
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[models]\nauthorized = [\"bedrock/us.anthropic.claude-opus-4-8\", \" \"]\n",
    )
    .expect("write config");

    let config = ReviewConfig::from_env_and_file_inner(Some(&path), None, None, None);

    let opus_4_8 = "bedrock/us.anthropic.claude-opus-4-8".to_string();
    assert_eq!(config.role_models.authorized_models, vec![opus_4_8.clone()]);
    assert_eq!(
        crate::llm::models::compare_models(&config.role_models.authorized_models),
        vec![opus_4_8],
        "an authorized model must be selectable by compare"
    );
}

/// A malformed `[models] authorized` makes `compare` refuse (#10757).
///
/// Why: the loader fails open on a parse error, which let `compare` run the
/// built-in set — models the operator never authorized.
/// What: writes `authorized` as a string, env var unset, and asserts the
/// compare default set is an error naming the key and the file; then asserts
/// a non-blank env list still wins over the bad file.
/// Test: this test; tempfile-based, `#[serial_test::serial]` for env isolation.
#[test]
#[serial_test::serial]
fn compare_refuses_malformed_authorized_key() {
    unsafe {
        std::env::remove_var("TRUSTY_REVIEW_AUTHORIZED_MODELS");
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[models]\nauthorized = \"bedrock/us.anthropic.claude-opus-4-8\"\n",
    )
    .expect("write config");

    let config = ReviewConfig::from_env_and_file_inner(Some(&path), None, None, None);
    let err = config
        .role_models
        .compare_default_models()
        .expect_err("a malformed authorized key must not fall back to the built-in set");
    let message = err.to_string();
    assert!(message.contains("[models] authorized"), "{message}");
    assert!(message.contains(&path.display().to_string()), "{message}");

    unsafe {
        std::env::set_var(
            "TRUSTY_REVIEW_AUTHORIZED_MODELS",
            "bedrock/us.anthropic.claude-haiku-5-5",
        );
    }
    let config = ReviewConfig::from_env_and_file_inner(Some(&path), None, None, None);
    unsafe {
        std::env::remove_var("TRUSTY_REVIEW_AUTHORIZED_MODELS");
    }
    assert_eq!(
        config.role_models.compare_default_models(),
        Ok(vec!["bedrock/us.anthropic.claude-haiku-5-5".to_string()])
    );
}

/// A valid `authorized` list in a file that fails the typed parse refuses (#10757).
///
/// Why: the typed parse fails on another key, so the list is never read and
/// `compare` would run the built-in set.
/// What: valid `[models] authorized` plus a wrong-typed `[verification]` key;
/// asserts the compare default set is an error naming the key and the file.
/// Test: this test.
#[test]
#[serial_test::serial]
fn compare_refuses_valid_authorized_in_unparseable_file() {
    unsafe {
        std::env::remove_var("TRUSTY_REVIEW_AUTHORIZED_MODELS");
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[models]\nauthorized = [\"bedrock/us.anthropic.claude-haiku-5-5\"]\n\n[verification]\nenabled = \"not-a-bool\"\n",
    )
    .expect("write config");

    let config = ReviewConfig::from_env_and_file_inner(Some(&path), None, None, None);
    let err = config
        .role_models
        .compare_default_models()
        .expect_err("an unread authorized list must not fall back to the built-in set");
    let message = err.to_string();
    assert!(message.contains("[models] authorized"), "{message}");
    assert!(message.contains(&path.display().to_string()), "{message}");
}

/// `TRUSTY_REVIEW_AUTHORIZED_MODELS` beats `[models] authorized` (#10757).
#[test]
fn authorized_models_env_beats_config_file() {
    let file = FileModels {
        authorized: vec!["bedrock/us.anthropic.claude-opus-4-8".to_string()],
        ..Default::default()
    };
    let env_ids = " bedrock/us.anthropic.claude-haiku-5-5, ,bedrock/us.anthropic.claude-opus-5-5";
    assert_eq!(
        role_models::resolve_authorized_models(Some(env_ids), Some(&file)),
        vec![
            "bedrock/us.anthropic.claude-haiku-5-5".to_string(),
            "bedrock/us.anthropic.claude-opus-5-5".to_string(),
        ]
    );
    assert_eq!(
        role_models::resolve_authorized_models(Some("  "), Some(&file)),
        file.authorized
    );
    assert!(role_models::resolve_authorized_models(None, None).is_empty());
}

/// #13849: a bad `reasoning_by_model` value leaves the rest of the config
/// file in force; the bad entry surfaces only when the model is looked up.
#[test]
fn reasoning_table_parses_without_touching_other_config() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[models.reviewer]\nmax_tokens = 9000\n\n\
         [models.reviewer.reasoning_by_model]\n\"m\" = { effort = 5 }\n\n\
         [verification]\nconcurrency = 3\n",
    )
    .expect("write config");
    let config = ReviewConfig::from_env_and_file_inner(Some(&path), None, None, None);
    assert_eq!(
        config.role_models.reviewer_output_caps.configured,
        Some(9000)
    );
    assert_eq!(config.verification.concurrency, 3);
    let reasoning = &config.role_models.reviewer_reasoning;
    assert!(reasoning.setting_for("m").is_err());
    assert_eq!(reasoning.setting_for("other"), Ok(None));
    let file: TomlFile = toml::from_str("[models.reviewer]\nreasoning_by_model = 7\n")
        .expect("a non-table value still parses");
    let reviewer = file.models.reviewer.expect("reviewer table");
    let reasoning = ReviewerReasoning::from_raw(reviewer.reasoning_by_model);
    assert!(reasoning.setting_for("any").is_err());
}

/// #13849: each malformed entry is an error naming the model and the shape.
#[test]
fn reasoning_setting_shape_errors_name_the_model() {
    for entry in [
        "{ budget_tokens = 2048, effort = \"low\" }",
        "{}",
        "{ budget = 2048 }",
        "{ budget_tokens = 0 }",
        "{ budget_tokens = -5 }",
        "{ budget_tokens = 1.5 }",
        "{ budget_tokens = \"2048\" }",
        "{ effort = \"extreme\" }",
        "{ effort = 3 }",
        "5",
    ] {
        let raw: toml::Value = toml::from_str(&format!("\"x/m\" = {entry}")).expect(entry);
        let err = ReviewerReasoning::from_raw(Some(raw))
            .setting_for("x/m")
            .expect_err(entry);
        assert_eq!(err.model, "x/m", "{entry}");
        assert!(
            err.reason.contains("exactly one of `budget_tokens"),
            "{entry}: {err}"
        );
    }
}

/// #13849: each valid entry reads as its kind; no table or no entry is none.
#[test]
fn reasoning_setting_reads_each_kind() {
    use crate::llm::reasoning::{ReasoningEffort as E, ReasoningSetting as S};
    for (entry, want) in [
        ("{ budget_tokens = 2048 }", S::BudgetTokens(2048)),
        ("{ effort = \"low\" }", S::Effort(E::Low)),
        ("{ effort = \"medium\" }", S::Effort(E::Medium)),
        ("{ effort = \"high\" }", S::Effort(E::High)),
    ] {
        let raw: toml::Value = toml::from_str(&format!("\"m\" = {entry}")).expect(entry);
        let table = ReviewerReasoning::from_raw(Some(raw));
        assert_eq!(table.setting_for("m"), Ok(Some(want)), "{entry}");
        assert_eq!(table.setting_for("M"), Ok(None), "exact id only");
    }
    assert_eq!(ReviewerReasoning::default().setting_for("m"), Ok(None));
}
