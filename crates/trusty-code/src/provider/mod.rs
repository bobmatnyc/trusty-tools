//! Provider abstraction and per-agent model routing.
//!
//! Why: trusty-code routes each agent to its own model, which may live behind
//! different backends (OpenRouter today, AWS Bedrock later). The agent loop must
//! not branch on the backend; it depends on the [`Provider`] trait and asks a
//! factory for the right implementation given a model slug. This module is that
//! seam (#1021) and the precedence resolver for which slug to use.
//! What: Re-exports the [`Provider`] trait and [`ToolChoice`] enum, the five
//! concrete providers ([`OpenRouterProvider`], [`BedrockProvider`],
//! [`FireworksProvider`], [`TogetherProvider`], [`AtlasCloudProvider`]), the
//! [`provider_for`] factory, the [`resolve_model`] precedence function plus
//! its [`DEFAULT_MODEL`] constant, the [`resolve_max_tokens`] precedence
//! function plus its [`DEFAULT_MAX_TOKENS`] constant, and (#2207) the
//! [`resolve_deadline_secs`] precedence function plus its
//! [`DEFAULT_RUN_DEADLINE_SECS`] constant and [`RUN_DEADLINE_ENV_VAR`] name,
//! and (#2308) the [`resolve_context_window`] precedence function plus its
//! [`DEFAULT_CONTEXT_WINDOW`] constant. (#8030/#8128) The per-run top-level
//! overrides live here too: [`resolve_pm_model_override`] +
//! [`resolve_model_with_override`] with [`PM_MODEL_ENV_VAR`], and
//! [`resolve_max_turns`] with [`MAX_TURNS_ENV_VAR`]. (#12518) [`crate::provider::pair`] holds
//! the explicit provider beside a model and the per-pair capability table.
//! Test: submodule `tests` in each file; routing/adapter coverage in
//! `routing.rs` and `adapter.rs`.
//!
//! [`Provider`]: crate::provider::Provider
//! [`ToolChoice`]: crate::provider::ToolChoice
//! [`OpenRouterProvider`]: crate::provider::OpenRouterProvider
//! [`BedrockProvider`]: crate::provider::BedrockProvider
//! [`FireworksProvider`]: crate::provider::FireworksProvider
//! [`TogetherProvider`]: crate::provider::TogetherProvider
//! [`AtlasCloudProvider`]: crate::provider::AtlasCloudProvider
//! [`provider_for`]: crate::provider::provider_for
//! [`resolve_model`]: crate::provider::resolve_model
//! [`DEFAULT_MODEL`]: crate::provider::DEFAULT_MODEL
//! [`resolve_max_tokens`]: crate::provider::resolve_max_tokens
//! [`DEFAULT_MAX_TOKENS`]: crate::provider::DEFAULT_MAX_TOKENS
//! [`resolve_deadline_secs`]: crate::provider::resolve_deadline_secs
//! [`DEFAULT_RUN_DEADLINE_SECS`]: crate::provider::DEFAULT_RUN_DEADLINE_SECS
//! [`RUN_DEADLINE_ENV_VAR`]: crate::provider::RUN_DEADLINE_ENV_VAR
//! [`resolve_context_window`]: crate::provider::resolve_context_window
//! [`DEFAULT_CONTEXT_WINDOW`]: crate::provider::DEFAULT_CONTEXT_WINDOW
//! [`resolve_pm_model_override`]: crate::provider::resolve_pm_model_override
//! [`resolve_model_with_override`]: crate::provider::resolve_model_with_override
//! [`PM_MODEL_ENV_VAR`]: crate::provider::PM_MODEL_ENV_VAR
//! [`resolve_max_turns`]: crate::provider::resolve_max_turns
//! [`MAX_TURNS_ENV_VAR`]: crate::provider::MAX_TURNS_ENV_VAR

mod adapter;
mod atlascloud;
mod bedrock;
mod fireworks;
pub mod model_selection;
mod openrouter;
// #12738: per-route output-token limits for an agent turn.
pub mod output_limit;
// #12518: provider + model pairs and their capability table.
pub mod pair;
#[cfg(test)]
mod pair_tests;
// #12518: per-run cache placement and 1M context-window overrides.
pub mod request_overrides;
#[cfg(test)]
mod request_overrides_tests;
mod routing;
mod together;
mod traits;

pub use adapter::provider_for;
pub use atlascloud::AtlasCloudProvider;
pub use bedrock::BedrockProvider;
pub use fireworks::FireworksProvider;
// #12707: the run-task/tui model flags, shared.
pub use model_selection::{ENGINEER_MODEL_ENV_VAR, ModelSelection};
pub use openrouter::OpenRouterProvider;
pub use pair::{
    PairCapabilities, RouteProvider, UnknownProvider, pair_capabilities, route_slug, shape_request,
};
pub use request_overrides::{CachePlacement, RequestOverrides};
pub use routing::{
    DEFAULT_CONTEXT_WINDOW, DEFAULT_MAX_TOKENS, DEFAULT_MODEL, DEFAULT_RUN_DEADLINE_SECS,
    MAX_TURNS_ENV_VAR, PM_MODEL_ENV_VAR, RUN_DEADLINE_ENV_VAR, resolve_context_window,
    resolve_deadline_secs, resolve_max_tokens, resolve_max_turns, resolve_model,
    resolve_model_with_override, resolve_pinned_route, resolve_pm_model_override,
    resolve_routed_model,
};
// #12707: assets tests set `TCODE_PM_MODEL` under the same lock.
#[cfg(test)]
pub(crate) use routing::TOP_LEVEL_OVERRIDE_ENV_LOCK;
// #13775: the meter shows an unlisted window as unknown.
pub(crate) use routing::known_context_window;
pub use together::TogetherProvider;
pub use traits::{Provider, ToolChoice};
