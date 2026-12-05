//! The per-run model selection shared by `tcode run-task` and `tcode tui`
//! (#12707).
//!
//! Why: `run-task` had `--pm-model`, `--engineer-model` and the two provider
//! flags, but a TUI session sent `task.run` with none of them, so its PM ran
//! the card default. One clap struct, flattened into both subcommands, keeps
//! the flag names, help text and env tiers identical.
//! What: [`ModelSelection`] (the four flags), [`ModelSelection::resolve_env`]
//! (the `TCODE_PM_MODEL` / `TCODE_ENGINEER_MODEL` tiers, read in the client
//! process) and [`ModelSelection::insert_task_run_params`] (the `task.run`
//! keys, set only when a value is present).
//! Test: `provider::model_selection::tests::*`; the clap surface in
//! `main_tests.rs`; the TUI wire shape in `tui_client::engine_tests`.

use serde_json::{Map, Value};

use super::RouteProvider;

/// Environment variable overriding the delegated engineer's model (#1035).
///
/// Why: the env tier `--engineer-model`'s help names; one constant for every
/// reader (`cli::legacy_run_task`, [`ModelSelection::resolve_env`]).
pub const ENGINEER_MODEL_ENV_VAR: &str = "TCODE_ENGINEER_MODEL";

/// Model and provider choice for one run, as the CLI flags give it.
///
/// Why/What/Test: see the module docs. `None` everywhere is the pre-#12707
/// TUI behaviour: the daemon uses each agent card's own model.
#[derive(Debug, Clone, Default, PartialEq, Eq, clap::Args)]
pub struct ModelSelection {
    /// Override the python-engineer's model for this run only (#1035).
    /// Falls back to the `TCODE_ENGINEER_MODEL` env var, then the agent
    /// config's own model.
    #[arg(long, value_name = "SLUG")]
    pub engineer_model: Option<String>,

    /// Override the TOP-LEVEL agent's own model for this run only
    /// (#8030) — the half `--engineer-model` never covered. Falls back to
    /// `TCODE_PM_MODEL`, then the agent's front-matter `model:`, then the
    /// built-in default. Accepts the short `opus`/`sonnet`/`haiku`
    /// aliases.
    #[arg(long, value_name = "SLUG")]
    pub pm_model: Option<String>,

    /// Backend for `--pm-model` (or the agent's own model): openrouter,
    /// bedrock, fireworks, together, atlascloud, local (#12518). Unset
    /// routes by the slug prefix. Unknown names are rejected.
    #[arg(long, value_name = "PROVIDER")]
    pub pm_provider: Option<RouteProvider>,

    /// Backend for `--engineer-model` (or the engineer's own model), as
    /// `--pm-provider` (#12518).
    #[arg(long, value_name = "PROVIDER")]
    pub engineer_provider: Option<RouteProvider>,
}

impl ModelSelection {
    /// Apply the env tiers below each model flag.
    ///
    /// Why: the daemon is long-lived and its environment is not this
    /// invocation's, so the client reads `TCODE_PM_MODEL` (#8030) and
    /// `TCODE_ENGINEER_MODEL` (#1035) and sends the result explicitly.
    /// What: a non-blank flag wins, else the non-blank env value, else
    /// `None`. Providers have no env tier and pass through.
    /// Test: `provider::model_selection::tests::flag_wins_over_env_and_blank_is_absent`.
    #[must_use]
    pub fn resolve_env(self) -> Self {
        self.resolve_with(|name| std::env::var(name).ok())
    }

    /// [`Self::resolve_env`] with an injected env lookup, so tests never
    /// mutate the process environment.
    fn resolve_with(self, env: impl Fn(&str) -> Option<String>) -> Self {
        let tier = |flag: Option<String>, var: &str| {
            flag.filter(|s| !s.trim().is_empty())
                .or_else(|| env(var).filter(|s| !s.trim().is_empty()))
        };
        Self {
            pm_model: tier(self.pm_model, super::PM_MODEL_ENV_VAR),
            engineer_model: tier(self.engineer_model, ENGINEER_MODEL_ENV_VAR),
            ..self
        }
    }

    /// Write the set values into a `task.run` params object.
    ///
    /// Why: an unset value must leave `task.run` exactly as before, so the
    /// key is omitted rather than sent as `null`.
    /// What: `pm_model`, `pm_provider`, and the engineer pair under the wire
    /// names `task.run` already uses (`model_override`, `provider_override`).
    /// Test: `provider::model_selection::tests::task_run_params_carry_set_values_only`.
    pub fn insert_task_run_params(&self, params: &mut Map<String, Value>) {
        let mut put = |key: &str, value: Option<Value>| {
            if let Some(value) = value {
                params.insert(key.to_string(), value);
            }
        };
        put("pm_model", self.pm_model.clone().map(Value::String));
        put(
            "model_override",
            self.engineer_model.clone().map(Value::String),
        );
        put("pm_provider", self.pm_provider.map(provider_value));
        put(
            "provider_override",
            self.engineer_provider.map(provider_value),
        );
    }
}

/// A provider's wire name, the same string its `Serialize` impl writes.
fn provider_value(provider: RouteProvider) -> Value {
    Value::String(provider.as_str().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: the TUI and run-task share these tiers; a regression here
    /// silently drops the operator's model choice.
    /// What: flag beats env, env fills a missing flag, a blank value is absent.
    /// Test: this test.
    #[test]
    fn flag_wins_over_env_and_blank_is_absent() {
        let env = |name: &str| match name {
            "TCODE_PM_MODEL" => Some("env-pm".to_string()),
            "TCODE_ENGINEER_MODEL" => Some("  ".to_string()),
            _ => None,
        };
        let flagged = ModelSelection {
            pm_model: Some("flag-pm".into()),
            ..Default::default()
        }
        .resolve_with(env);
        assert_eq!(flagged.pm_model.as_deref(), Some("flag-pm"));
        assert_eq!(flagged.engineer_model, None, "blank env is absent");

        let from_env = ModelSelection::default().resolve_with(env);
        assert_eq!(from_env.pm_model.as_deref(), Some("env-pm"));
    }

    /// Why: an unset selection must leave `task.run` unchanged.
    /// What: set values land under the wire names; unset ones are omitted.
    /// Test: this test.
    #[test]
    fn task_run_params_carry_set_values_only() {
        let mut params = Map::new();
        ModelSelection::default().insert_task_run_params(&mut params);
        assert!(params.is_empty(), "unset selection adds no key: {params:?}");

        ModelSelection {
            pm_model: Some("opus".into()),
            engineer_model: Some("sonnet".into()),
            pm_provider: Some(RouteProvider::Bedrock),
            engineer_provider: None,
        }
        .insert_task_run_params(&mut params);
        assert_eq!(params["pm_model"], "opus");
        assert_eq!(params["model_override"], "sonnet");
        assert_eq!(params["pm_provider"], "bedrock");
        assert!(!params.contains_key("provider_override"));
    }
}
