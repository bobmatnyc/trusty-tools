//! Unit tests for the model-connector gate (#13701).
//!
//! Why: review must stay off until the user configures a connector, and a
//! configured one must work with no second opt-in.
//! What: drives `resolve_connector` / `require_connector` with mocked inputs
//! and a factory that panics (or counts) when reached, and `RoleModels` with a
//! mocked `RoleEnv`.
//! Test: this is the test module.

use super::connector::{
    BEDROCK_OPT_IN_ENV, Connector, ConnectorInputs, GateRefusal, NOT_CONFIGURED_MESSAGE,
    NotConfigured, refuse_bedrock_routes, require_connector, resolve_connector, status_report,
};
use super::{FileModels, Provider, RoleCliOverrides, RoleConfigOverride, RoleEnv, RoleModels};

/// AC1: no key, no explicit Bedrock → `None`, and the factory never runs.
#[test]
fn no_key_and_no_explicit_bedrock_resolves_none() {
    let inputs = ConnectorInputs::default();
    assert_eq!(resolve_connector(&inputs), None);
    // Blank keys are unset, and an explicit OpenRouter without a key is not a
    // connector either.
    let blank = ConnectorInputs {
        openrouter_api_key: "   ",
        fireworks_api_key: "",
        explicit_provider: Some(Provider::OpenRouter),
    };
    assert_eq!(resolve_connector(&blank), None);
    let fireworks_no_key = ConnectorInputs {
        explicit_provider: Some(Provider::Fireworks),
        ..ConnectorInputs::default()
    };
    assert_eq!(resolve_connector(&fireworks_no_key), None);
}

/// The `(role, model, provider)` triples `require_runnable` checks.
fn role_triples(roles: &RoleModels) -> [(&'static str, &str, &Provider); 3] {
    [
        ("reviewer", &roles.reviewer),
        ("verifier", &roles.verifier),
        ("summarizer", &roles.summarizer),
    ]
    .map(|(label, role)| (label, role.model.as_str(), &role.provider))
}

/// #13701: an explicit Fireworks selection with its key is a connector. Every
/// role's provider is Fireworks, but with no model named the built-in ids
/// route to Bedrock, so the run is refused; with a Fireworks model named for
/// every role, every role runs on Fireworks.
#[test]
fn explicit_fireworks_with_its_key_is_the_connector_for_every_role() {
    let inputs = ConnectorInputs {
        fireworks_api_key: "fw-13701",
        explicit_provider: Some(Provider::Fireworks),
        ..ConnectorInputs::default()
    };
    assert_eq!(resolve_connector(&inputs), Some(Connector::Fireworks));
    let file = FileModels {
        reviewer: Some(RoleConfigOverride {
            provider: Some("fireworks".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let env = RoleEnv {
        fireworks_key_present: true,
        ..Default::default()
    };
    let roles = RoleModels::resolve(None, &env, Some(&file));
    for role in [&roles.reviewer, &roles.verifier, &roles.summarizer] {
        assert_eq!(role.provider, Provider::Fireworks);
    }
    assert!(
        refuse_bedrock_routes(Connector::Fireworks, role_triples(&roles)).is_err(),
        "built-in ids route to Bedrock and must refuse"
    );

    let fireworks_id = "accounts/fireworks/models/llama-v3p1-70b-instruct";
    let named = RoleEnv {
        reviewer_model: Some(fireworks_id.to_string()),
        verifier_model: Some(fireworks_id.to_string()),
        summarizer_model: Some(fireworks_id.to_string()),
        ..env
    };
    let roles = RoleModels::resolve(None, &named, Some(&file));
    assert_eq!(
        refuse_bedrock_routes(Connector::Fireworks, role_triples(&roles)),
        Ok(())
    );
    for (name, model, provider) in role_triples(&roles) {
        let (ran_on, _) = crate::llm::resolve_provider_and_model(model, provider)
            .unwrap_or_else(|e| panic!("{name}: resolution failed: {e}"));
        assert_eq!(ran_on, Provider::Fireworks, "{name}");
    }
}

/// #13701: `[models.reviewer] provider = "fireworks"` with its key and no role
/// model is refused, so no role runs on a provider its connector did not choose.
///
/// Why: the role layer pairs Fireworks with the Bedrock built-in ids, because
/// no tier maps to Fireworks, and `resolve_provider_and_model` routes each
/// `us.` id to Bedrock by shape. Running them there would be the ambient-AWS
/// fallback #13701 forbids.
/// What: pins the role-layer pair, the Bedrock routing, and the refusal that
/// names all three roles with their ids.
#[test]
fn per_role_fireworks_config_refuses_every_role_routed_to_bedrock() {
    use crate::llm::models::{
        DEFAULT_REVIEWER_MODEL, DEFAULT_SUMMARIZER_MODEL, DEFAULT_VERIFIER_MODEL,
    };
    let file = FileModels {
        reviewer: Some(RoleConfigOverride {
            provider: Some("fireworks".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let env = RoleEnv {
        fireworks_key_present: true,
        ..Default::default()
    };
    let roles = RoleModels::resolve(None, &env, Some(&file));
    for (name, role, model) in [
        ("reviewer", &roles.reviewer, DEFAULT_REVIEWER_MODEL),
        ("verifier", &roles.verifier, DEFAULT_VERIFIER_MODEL),
        ("summarizer", &roles.summarizer, DEFAULT_SUMMARIZER_MODEL),
    ] {
        // Role layer: the connector's provider, the built-in Bedrock id.
        assert_eq!(
            (&role.provider, role.model.as_str()),
            (&Provider::Fireworks, model),
            "{name}: role-layer pair"
        );
        // Execution layer: the id's own shape would route it to Bedrock.
        let (ran_on, _) = crate::llm::resolve_provider_and_model(&role.model, &role.provider)
            .unwrap_or_else(|e| panic!("{name}: resolution failed: {e}"));
        assert_eq!(ran_on, Provider::Bedrock, "{name}: the pair it would build");
    }
    // Run layer: the gate refuses every role whose id routes to Bedrock.
    let refusal = refuse_bedrock_routes(Connector::Fireworks, role_triples(&roles))
        .expect_err("a Fireworks connector must not run roles on Bedrock");
    let GateRefusal::BedrockNotChosen { connector, routed } = &refusal else {
        panic!("wrong refusal: {refusal:?}");
    };
    assert_eq!(*connector, Connector::Fireworks);
    let want: Vec<(String, String)> = [
        ("reviewer", DEFAULT_REVIEWER_MODEL),
        ("verifier", DEFAULT_VERIFIER_MODEL),
        ("summarizer", DEFAULT_SUMMARIZER_MODEL),
    ]
    .map(|(r, m)| (r.to_string(), m.to_string()))
    .to_vec();
    assert_eq!(routed, &want);
    let text = refusal.to_string();
    for needle in [
        "trusty-review is off",
        "Fireworks (FIREWORKS_API_KEY)",
        "TRUSTY_REVIEW_REVIEWER_MODEL",
        "TRUSTY_REVIEW_PROVIDER=bedrock",
        DEFAULT_VERIFIER_MODEL,
    ] {
        assert!(text.contains(needle), "missing {needle:?} in:\n{text}");
    }
}

/// #13701: the Bedrock opt-in still runs on Bedrock, and a role whose own
/// layer names `bedrock` under another connector is that role's choice.
#[test]
fn explicit_bedrock_role_under_another_connector_is_allowed() {
    // `TRUSTY_REVIEW_PROVIDER=bedrock`: the Bedrock connector, built-in ids.
    let env = RoleEnv {
        provider: Some("bedrock".to_string()),
        fireworks_key_present: true,
        ..Default::default()
    };
    let roles = RoleModels::from_env(&env);
    assert_eq!(
        refuse_bedrock_routes(Connector::Bedrock, role_triples(&roles)),
        Ok(())
    );
    // OpenRouter decides first; only the verifier names Bedrock.
    let file = FileModels {
        reviewer: Some(RoleConfigOverride {
            provider: Some("openrouter".to_string()),
            ..Default::default()
        }),
        verifier: Some(RoleConfigOverride {
            provider: Some("bedrock".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let env = RoleEnv {
        openrouter_key_present: true,
        ..Default::default()
    };
    let roles = RoleModels::resolve(None, &env, Some(&file));
    assert_eq!(roles.verifier.provider, Provider::Bedrock);
    assert_eq!(
        refuse_bedrock_routes(Connector::OpenRouter, role_triples(&roles)),
        Ok(())
    );
}

/// HIGH-2 (#13701): with only an OpenRouter key and one role set explicitly,
/// no role lands on the placeholder Bedrock.
#[test]
fn openrouter_connector_keeps_every_role_off_bedrock() {
    let file = FileModels {
        reviewer: Some(RoleConfigOverride {
            provider: Some("openrouter".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let env = RoleEnv {
        openrouter_key_present: true,
        ..Default::default()
    };
    let roles = RoleModels::resolve(None, &env, Some(&file));
    for (name, role) in [
        ("reviewer", &roles.reviewer),
        ("verifier", &roles.verifier),
        ("summarizer", &roles.summarizer),
    ] {
        assert_eq!(role.provider, Provider::OpenRouter, "{name}");
    }
}

/// HIGH-2 (#13701): an explicit Bedrock on one role moves the other roles
/// only because it makes Bedrock the connector; an explicit OpenRouter on a
/// higher layer keeps the connector OpenRouter and the other roles with it.
#[test]
fn explicit_bedrock_on_one_role_moves_others_only_as_the_connector() {
    let verifier_bedrock = FileModels {
        verifier: Some(RoleConfigOverride {
            provider: Some("bedrock".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    // Bedrock is the connector: every role defaults to it.
    let roles = RoleModels::resolve(None, &RoleEnv::default(), Some(&verifier_bedrock));
    assert_eq!(roles.reviewer.provider, Provider::Bedrock);
    assert_eq!(roles.summarizer.provider, Provider::Bedrock);

    // `--provider openrouter` with the key: the connector is OpenRouter and
    // the CLI layer outranks the verifier's file-layer Bedrock.
    let cli = RoleCliOverrides {
        provider: Some("openrouter".to_string()),
        ..Default::default()
    };
    let env = RoleEnv {
        openrouter_key_present: true,
        ..Default::default()
    };
    let roles = RoleModels::resolve(Some(&cli), &env, Some(&verifier_bedrock));
    assert_eq!(roles.explicit_provider, Some(Provider::OpenRouter));
    for role in [&roles.reviewer, &roles.verifier, &roles.summarizer] {
        assert_ne!(role.provider, Provider::Bedrock);
    }
}

/// AC1: the provider factory is never reached without a connector.
#[test]
fn factory_is_never_called_without_a_connector() {
    // Roles from an empty env: the built-in defaults, no explicit provider.
    let roles = RoleModels::from_env(&RoleEnv::default());
    let inputs = ConnectorInputs {
        openrouter_api_key: "",
        fireworks_api_key: "",
        explicit_provider: roles.explicit_provider.clone(),
    };
    let outcome: Result<(), NotConfigured> = require_connector(&inputs, |c| {
        panic!("provider factory reached with no connector configured: {c:?}")
    });
    assert_eq!(outcome, Err(NotConfigured));
    assert_eq!(NotConfigured.to_string(), NOT_CONFIGURED_MESSAGE);
}

/// AC4: an OpenRouter key alone turns review on, on OpenRouter.
#[test]
fn openrouter_key_resolves_openrouter() {
    let inputs = ConnectorInputs {
        openrouter_api_key: "sk-or-v1-13701",
        ..ConnectorInputs::default()
    };
    assert_eq!(resolve_connector(&inputs), Some(Connector::OpenRouter));
}

/// AC4: an explicit `bedrock` selection turns review on with no key.
#[test]
fn explicit_bedrock_resolves_bedrock() {
    let inputs = ConnectorInputs {
        explicit_provider: Some(Provider::Bedrock),
        ..ConnectorInputs::default()
    };
    assert_eq!(resolve_connector(&inputs), Some(Connector::Bedrock));
    // Explicit Bedrock wins over a present OpenRouter key.
    let both = ConnectorInputs {
        openrouter_api_key: "sk-or-v1-13701",
        fireworks_api_key: "",
        explicit_provider: Some(Provider::Bedrock),
    };
    assert_eq!(resolve_connector(&both), Some(Connector::Bedrock));
}

/// AC4: each connector kind reaches the factory with its own provider.
#[test]
fn factory_is_reached_for_each_connector_kind() {
    let cases = [
        (
            ConnectorInputs {
                openrouter_api_key: "sk-or-v1-13701",
                ..ConnectorInputs::default()
            },
            Provider::OpenRouter,
        ),
        (
            ConnectorInputs {
                explicit_provider: Some(Provider::Bedrock),
                ..ConnectorInputs::default()
            },
            Provider::Bedrock,
        ),
    ];
    for (inputs, want) in cases {
        let mut calls = 0_u32;
        let got = require_connector(&inputs, |c| {
            calls += 1;
            c.provider()
        });
        assert_eq!(got, Ok(want.clone()), "inputs {inputs:?}");
        assert_eq!(calls, 1, "factory must be reached once for {want}");
    }
}

/// AC4: with only the key set, every role defaults to OpenRouter, not the
/// ambient-AWS Bedrock default.
#[test]
fn role_models_default_to_openrouter_when_only_the_key_is_set() {
    let env = RoleEnv {
        openrouter_key_present: true,
        ..Default::default()
    };
    let roles = RoleModels::from_env(&env);
    assert_eq!(roles.reviewer.provider, Provider::OpenRouter);
    assert_eq!(roles.verifier.provider, Provider::OpenRouter);
    assert_eq!(roles.summarizer.provider, Provider::OpenRouter);
    assert_eq!(roles.explicit_provider, None);
    // #13701: the tier defaults run on OpenRouter, so the gate passes.
    assert_eq!(
        refuse_bedrock_routes(Connector::OpenRouter, role_triples(&roles)),
        Ok(())
    );
    for (name, model, provider) in role_triples(&roles) {
        let (ran_on, _) = crate::llm::resolve_provider_and_model(model, provider)
            .unwrap_or_else(|e| panic!("{name}: resolution failed: {e}"));
        assert_eq!(ran_on, Provider::OpenRouter, "{name}");
    }
}

/// The explicit provider is recorded from env, CLI and config file layers.
#[test]
fn explicit_provider_is_recorded_from_every_explicit_layer() {
    let env = RoleEnv {
        provider: Some("bedrock".to_string()),
        ..Default::default()
    };
    assert_eq!(
        RoleModels::from_env(&env).explicit_provider,
        Some(Provider::Bedrock)
    );

    let cli = RoleCliOverrides {
        provider: Some("bedrock".to_string()),
        ..Default::default()
    };
    let roles = RoleModels::resolve(Some(&cli), &RoleEnv::default(), None);
    assert_eq!(roles.explicit_provider, Some(Provider::Bedrock));

    let file = FileModels {
        verifier: Some(RoleConfigOverride {
            provider: Some("bedrock".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let roles = RoleModels::resolve(None, &RoleEnv::default(), Some(&file));
    assert_eq!(roles.explicit_provider, Some(Provider::Bedrock));

    // An unparsable value is not an opt-in.
    let typo = RoleEnv {
        provider: Some("bedrok".to_string()),
        ..Default::default()
    };
    assert_eq!(RoleModels::from_env(&typo).explicit_provider, None);
}

/// `run --provider bedrock` is an explicit opt-in the env config cannot see.
#[test]
fn cli_provider_bedrock_is_an_explicit_opt_in() {
    let roles = RoleModels::from_env(&RoleEnv::default());
    let inputs_without = ConnectorInputs {
        explicit_provider: roles.explicit_provider.clone(),
        ..ConnectorInputs::default()
    };
    assert_eq!(resolve_connector(&inputs_without), None);
    let cli = "bedrock".parse::<Provider>().ok();
    let inputs_with = ConnectorInputs {
        explicit_provider: cli.or(roles.explicit_provider),
        ..ConnectorInputs::default()
    };
    assert_eq!(resolve_connector(&inputs_with), Some(Connector::Bedrock));
}

/// AC2: the status text names both ways to configure, or the connector.
#[test]
fn status_names_the_connector_or_both_ways_to_configure() {
    let off = status_report(None);
    assert!(off.contains("OPENROUTER_API_KEY"), "{off}");
    assert!(
        off.contains(&format!("{BEDROCK_OPT_IN_ENV}=bedrock")),
        "{off}"
    );
    assert!(off.contains("Ambient AWS credentials"), "{off}");
    let on = status_report(Some(Connector::Bedrock));
    assert!(on.contains("AWS Bedrock"), "{on}");
    assert!(!on.contains("is off"), "{on}");
}

/// AC1: ambient AWS variables do not make a connector.
///
/// Test: unkeyed `#[serial_test::serial]` plus `CredentialSandbox` (#9123),
/// which restores the environment on drop; no network.
#[test]
#[serial_test::serial]
fn ambient_aws_credentials_do_not_count() {
    let mut sandbox = trusty_common::credentials::test_sandbox::CredentialSandbox::enter();
    sandbox.set("AWS_ACCESS_KEY_ID", "AKIA13701EXAMPLE");
    sandbox.set("AWS_SECRET_ACCESS_KEY", "secret-13701");
    sandbox.set("AWS_PROFILE", "default");
    sandbox.remove("OPENROUTER_API_KEY");
    sandbox.remove("TRUSTY_REVIEW_PROVIDER");
    let missing = std::path::Path::new("/nonexistent/trusty-review-13701/config.toml");
    let config = super::ReviewConfig::from_env_and_file(Some(missing), None);
    drop(sandbox);
    assert_eq!(config.connector(), None);
    assert!(config.require_connector(None).is_err());
    assert_eq!(
        config.require_connector(Some("bedrock")),
        Ok(Connector::Bedrock)
    );
}
