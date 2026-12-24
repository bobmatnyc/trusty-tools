//! Model-connector gate: trusty-review is off until the user configures one.
//!
//! Why: #13701 — every role used to default to Bedrock, which reaches AWS
//! through the ambient credential chain (env, `~/.aws`, IMDS, SSO). A host
//! that never asked for review could still send code to a model. The owner
//! ruling is that review stays off until the user adds their own connector.
//! What: [`resolve_connector`] maps the user's explicit settings to a
//! [`Connector`] or `None`; [`require_connector`] runs a provider factory only
//! when one resolves; [`status_report`] is the text `status`, `run`,
//! `compare`, `webhook-listen`, `report` and the MCP tools print. Two connectors count:
//! a non-empty `OPENROUTER_API_KEY`, and an explicit Bedrock selection
//! (`TRUSTY_REVIEW_PROVIDER=bedrock`, or the same `provider` key at the
//! `--provider` / manifest / `[models.*].provider` layers). Ambient AWS
//! credentials alone never count. [`ReviewConfig::require_runnable`] also
//! refuses a role whose model id would run on Bedrock under another connector.
//! Test: `config::connector_tests`.

use std::future::Future;

use super::{Provider, ReviewConfig};

/// The canonical setting that opts in to AWS Bedrock (#13701).
pub const BEDROCK_OPT_IN_ENV: &str = "TRUSTY_REVIEW_PROVIDER";

/// Text printed when no connector is configured (#13701).
///
/// Why: one string, so the CLI gate, `status` and the MCP tools say the same
/// thing and a test can pin all of them to it.
pub const NOT_CONFIGURED_MESSAGE: &str = "trusty-review is off: no model connector is \
configured, so no review runs and no model provider is called.\n\
Configure one of:\n  \
- OpenRouter: export OPENROUTER_API_KEY=<key>   (keys: https://openrouter.ai/keys)\n  \
- AWS Bedrock: export TRUSTY_REVIEW_PROVIDER=bedrock   (or provider = \"bedrock\" under \
[models.reviewer] in a file passed with --config), with AWS credentials for that account\n\
Ambient AWS credentials alone do not turn review on. Check with: trusty-review status";

/// A model connector the user configured explicitly (#13701).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connector {
    /// `OPENROUTER_API_KEY` is set and non-blank.
    OpenRouter,
    /// The user selected `bedrock` explicitly.
    Bedrock,
    /// The user selected `fireworks` explicitly and `FIREWORKS_API_KEY` is set.
    Fireworks,
}

impl Connector {
    /// The provider backend this connector selects.
    pub fn provider(self) -> Provider {
        match self {
            Connector::OpenRouter => Provider::OpenRouter,
            Connector::Bedrock => Provider::Bedrock,
            Connector::Fireworks => Provider::Fireworks,
        }
    }
}

impl std::fmt::Display for Connector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Connector::OpenRouter => write!(f, "OpenRouter (OPENROUTER_API_KEY)"),
            Connector::Bedrock => write!(f, "AWS Bedrock ({BEDROCK_OPT_IN_ENV}=bedrock)"),
            Connector::Fireworks => write!(f, "Fireworks (FIREWORKS_API_KEY)"),
        }
    }
}

/// The user's settings that connector resolution reads (#13701).
///
/// Why: resolution must be testable with a mocked environment, so it takes
/// values rather than reading `std::env`.
#[derive(Debug, Clone, Default)]
pub struct ConnectorInputs<'a> {
    /// `OPENROUTER_API_KEY`; blank means unset.
    pub openrouter_api_key: &'a str,
    /// `FIREWORKS_API_KEY`; blank means unset.
    pub fireworks_api_key: &'a str,
    /// The first parseable provider an explicit layer named, if any.
    pub explicit_provider: Option<Provider>,
}

/// No connector is configured (#13701). Displays [`NOT_CONFIGURED_MESSAGE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotConfigured;

impl std::fmt::Display for NotConfigured {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(NOT_CONFIGURED_MESSAGE)
    }
}

impl std::error::Error for NotConfigured {}

/// Why a reviewing command refuses to start (#13701).
///
/// Why: a configured connector is not enough — a role whose model id routes
/// to Bedrock would still run there on ambient AWS credentials.
/// What: [`NotConfigured`], or the `(label, model id)` pairs that would run
/// on Bedrock under `connector`. Both render as "trusty-review is off: ...".
/// Test: `connector_tests::per_role_fireworks_config_refuses_every_role_routed_to_bedrock`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GateRefusal {
    /// No connector is configured.
    #[error(transparent)]
    NotConfigured(#[from] NotConfigured),
    /// A role would run on Bedrock, which `connector` did not choose.
    #[error("{}", bedrock_refusal_message(*connector, routed))]
    BedrockNotChosen {
        /// The configured connector, never [`Connector::Bedrock`].
        connector: Connector,
        /// `(role, model id)` for each refused role.
        routed: Vec<(String, String)>,
    },
}

/// The refusal text for roles that would run on Bedrock (#13701).
fn bedrock_refusal_message(connector: Connector, routed: &[(String, String)]) -> String {
    let roles: String = routed
        .iter()
        .map(|(role, model)| format!("  - {role}: {model}\n"))
        .collect();
    format!(
        "trusty-review is off: the model connector is {connector}, but these roles \
would run on AWS Bedrock, which that connector did not choose:\n{roles}\
No review runs and no model provider is called.\nTo proceed, do one of:\n  \
- name a model the connector serves for each role listed: TRUSTY_REVIEW_REVIEWER_MODEL, \
TRUSTY_REVIEW_VERIFIER_MODEL, TRUSTY_REVIEW_SUMMARIZER_MODEL (or model under \
[models.<role>] in a file passed with --config)\n  \
- opt in to AWS Bedrock: export {BEDROCK_OPT_IN_ENV}=bedrock, with AWS credentials for \
that account\nAmbient AWS credentials alone do not turn Bedrock on. Check with: \
trusty-review status"
    )
}

/// Refuse every `(label, model id, provider)` that would run on Bedrock under
/// a connector that is not Bedrock (#13701).
///
/// Why: `llm::resolve_model` routes a Bedrock-shaped id (`us.…`, `bedrock/…`)
/// to Bedrock before the role's provider is used, so a Fireworks or
/// OpenRouter connector could still send code to AWS.
/// What: with the Bedrock connector, `Ok`. Otherwise each id is resolved as
/// `build_provider` would; one that lands on Bedrock while its own provider
/// is not `bedrock` is refused. A provider of `bedrock` there was named
/// explicitly, because a non-Bedrock connector never defaults a role to it.
/// Test: `connector_tests::per_role_fireworks_config_refuses_every_role_routed_to_bedrock`,
/// `connector_tests::explicit_bedrock_role_under_another_connector_is_allowed`.
pub fn refuse_bedrock_routes<'a>(
    connector: Connector,
    asked: impl IntoIterator<Item = (&'a str, &'a str, &'a Provider)>,
) -> Result<(), GateRefusal> {
    if connector == Connector::Bedrock {
        return Ok(());
    }
    let routed: Vec<(String, String)> = asked
        .into_iter()
        // #13701: a role's own explicit `bedrock` is its choice, not a fallback.
        .filter(|(_, _, provider)| **provider != Provider::Bedrock)
        .filter(|(_, model, provider)| {
            crate::llm::resolve_model(model, provider)
                .is_ok_and(|resolved| resolved.provider == Provider::Bedrock)
        })
        .map(|(label, model, _)| (label.to_string(), model.to_string()))
        .collect();
    if routed.is_empty() {
        Ok(())
    } else {
        Err(GateRefusal::BedrockNotChosen { connector, routed })
    }
}

/// Resolve the user's model connector, or `None`.
///
/// Why: #13701 — review runs only on a connector the user configured.
/// What: an explicit `bedrock` selection is the Bedrock connector; an explicit
/// `fireworks` with its key is the Fireworks connector; otherwise a non-blank
/// OpenRouter key is the OpenRouter connector. No AWS variable, profile or
/// instance role is read here.
/// Test: `connector_tests::no_key_and_no_explicit_bedrock_resolves_none`,
/// `connector_tests::openrouter_key_resolves_openrouter`,
/// `connector_tests::explicit_bedrock_resolves_bedrock`.
pub fn resolve_connector(inputs: &ConnectorInputs<'_>) -> Option<Connector> {
    connector_from(
        inputs.explicit_provider.as_ref(),
        !inputs.openrouter_api_key.trim().is_empty(),
        !inputs.fireworks_api_key.trim().is_empty(),
    )
}

/// The connector rule on its two facts, shared with role resolution (#13701).
///
/// What: `Bedrock` when the explicit provider is `bedrock`; `Fireworks` when
/// it is `fireworks` and that key is present; else `OpenRouter` when its key is
/// present; else `None`.
/// Test: `connector_tests::no_key_and_no_explicit_bedrock_resolves_none`,
/// `connector_tests::explicit_bedrock_resolves_bedrock`.
pub fn connector_from(
    explicit_provider: Option<&Provider>,
    openrouter_key_present: bool,
    fireworks_key_present: bool,
) -> Option<Connector> {
    match explicit_provider {
        Some(Provider::Bedrock) => Some(Connector::Bedrock),
        Some(Provider::Fireworks) if fireworks_key_present => Some(Connector::Fireworks),
        _ => openrouter_key_present.then_some(Connector::OpenRouter),
    }
}

/// Run `build` only when a connector resolves (#13701).
///
/// Why: the gate must sit before any provider is built, so no code path can
/// reach a model when the user configured nothing.
/// What: `Ok(build(connector))` when one resolves; `Err(NotConfigured)`
/// without calling `build` otherwise.
/// Test: `connector_tests::factory_is_never_called_without_a_connector`,
/// `connector_tests::factory_is_reached_for_each_connector_kind`.
pub fn require_connector<T>(
    inputs: &ConnectorInputs<'_>,
    build: impl FnOnce(Connector) -> T,
) -> Result<T, NotConfigured> {
    resolve_connector(inputs).map(build).ok_or(NotConfigured)
}

/// Run the async `build` only when `config` has a connector (#13701).
///
/// Why: the MCP stdio server builds its state (providers and the verifier
/// liveness call) in the background; with no connector that build, and so
/// the liveness model call, must not run.
/// What: the [`ReviewConfig::require_runnable`] refusal as text, without
/// calling `build`, when it refuses; otherwise `build(config, connector)`,
/// with its error rendered as `{e:#}`.
/// Test: `mcp::tests::unconfigured_server_makes_zero_provider_requests`,
/// `mcp::tests::fireworks_connector_with_default_roles_builds_no_provider`.
pub async fn build_if_configured<T, F, Fut>(config: ReviewConfig, build: F) -> Result<T, String>
where
    F: FnOnce(ReviewConfig, Connector) -> Fut,
    Fut: Future<Output = anyhow::Result<T>>,
{
    // #13701: a role that would run on Bedrock under another connector refuses too.
    let connector = config.require_runnable(None).map_err(|e| e.to_string())?;
    build(config, connector).await.map_err(|e| format!("{e:#}"))
}

/// The status text for `connector` (#13701).
///
/// Why: `trusty-review status` and the refusal of `run` / `compare` /
/// `webhook-listen` must name the same two ways to configure review.
/// What: the configured connector, or [`NOT_CONFIGURED_MESSAGE`].
/// Test: `connector_tests::status_names_the_connector_or_both_ways_to_configure`.
pub fn status_report(connector: Option<Connector>) -> String {
    match connector {
        Some(c) => format!("trusty-review is on: model connector {c}."),
        None => NOT_CONFIGURED_MESSAGE.to_string(),
    }
}

impl ReviewConfig {
    /// The connector inputs of this config, with an optional `--provider`.
    ///
    /// What: `cli_provider` (when it parses) outranks the provider the config
    /// chain recorded as explicit (`RoleModels::explicit_provider`).
    pub fn connector_inputs(&self, cli_provider: Option<&str>) -> ConnectorInputs<'_> {
        let cli = cli_provider.and_then(|s| s.parse::<Provider>().ok());
        ConnectorInputs {
            openrouter_api_key: &self.openrouter_api_key,
            fireworks_api_key: &self.fireworks_api_key,
            explicit_provider: cli.or_else(|| self.role_models.explicit_provider.clone()),
        }
    }

    /// The configured connector, or `None` (#13701).
    pub fn connector(&self) -> Option<Connector> {
        resolve_connector(&self.connector_inputs(None))
    }

    /// The configured connector with `--provider` applied, or `NotConfigured`.
    ///
    /// Why: `run` and `compare` accept `--provider bedrock`, which is an
    /// explicit opt-in the env-only config does not see.
    /// Test: `connector_tests::cli_provider_bedrock_is_an_explicit_opt_in`.
    pub fn require_connector(
        &self,
        cli_provider: Option<&str>,
    ) -> Result<Connector, NotConfigured> {
        resolve_connector(&self.connector_inputs(cli_provider)).ok_or(NotConfigured)
    }

    /// [`Self::require_connector`], then refuse any role that would run on
    /// Bedrock under another connector (#13701).
    ///
    /// Why: every reviewing surface calls this one gate, so `run`, `report`,
    /// `serve --stdio` and embedded hosts refuse the same configs.
    /// What: the connector, or [`GateRefusal`] from [`refuse_bedrock_routes`]
    /// over the reviewer, verifier and summarizer roles.
    /// Test: `connector_tests::per_role_fireworks_config_refuses_every_role_routed_to_bedrock`,
    /// `mcp::tests::fireworks_connector_with_default_roles_builds_no_provider`.
    pub fn require_runnable(&self, cli_provider: Option<&str>) -> Result<Connector, GateRefusal> {
        let connector = self.require_connector(cli_provider)?;
        let roles = &self.role_models;
        refuse_bedrock_routes(
            connector,
            [
                ("reviewer", &roles.reviewer),
                ("verifier", &roles.verifier),
                ("summarizer", &roles.summarizer),
            ]
            .map(|(label, role)| (label, role.model.as_str(), &role.provider)),
        )?;
        Ok(connector)
    }
}
