//! Per-run model and provider pins for delegated agents (#1035, #12518).
//!
//! Why: the daemon path (`task::executor`) and the in-process path
//! (`run_task`) each held a copy of the model-pinning decorator. #12518 adds a
//! provider beside the engineer model: with a model, the pair is pinned on
//! every delegation as before; with a provider alone, each delegate keeps its
//! OWN model and only the backend changes (a qa agent on Haiku stays on
//! Haiku).
//! What: [`pin_delegates`] picks the decorator. [`ModelPinningRunner`] sets
//! one model on every delegation; [`ProviderRoutingRunner`] routes each
//! delegate's own model to the provider, and fails the delegation when that
//! agent does not load.
//! Test: `run_task::pinning::tests::*`, `run_task::tests::engineer_model_swap_routes_engineer`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;

use crate::agents::AgentConfig;
use crate::provider::{RouteProvider, resolve_routed_model};
use crate::tools::{AgentOutput, AgentRunner, RunContext};

/// Wrap `runner` with the per-run engineer pin, if any.
///
/// What: `model` set pins `model` routed to `provider` (alias-normalised, as
/// `resolve_routed_model` does) on every delegation; `model` unset and
/// `provider` set routes each delegate's own model; neither returns `runner`.
/// With no provider the pinned string is `model` verbatim (pre-#12518).
/// Test: `run_task::pinning::tests::provider_alone_keeps_each_delegates_own_model`,
/// `run_task::pinning::tests::model_and_provider_pin_one_routed_model`.
pub(crate) fn pin_delegates(
    runner: Arc<dyn AgentRunner>,
    agents_dir: &Path,
    model: Option<&str>,
    provider: Option<RouteProvider>,
) -> Arc<dyn AgentRunner> {
    match (model, provider) {
        (Some(model), None) => Arc::new(ModelPinningRunner {
            inner: runner,
            model: model.to_string(),
        }),
        (Some(model), Some(_)) => Arc::new(ModelPinningRunner {
            inner: runner,
            model: resolve_routed_model(&AgentConfig::default(), Some(model), provider),
        }),
        (None, Some(provider)) => Arc::new(ProviderRoutingRunner {
            inner: runner,
            agents_dir: agents_dir.to_path_buf(),
            provider,
        }),
        (None, None) => runner,
    }
}

/// An `AgentRunner` decorator that pins a fixed model for every delegation.
///
/// Why: `DelegateToAgentTool::execute` calls `runner.run` with a default
/// `RunContext`, so a per-run model cannot be threaded through the tool.
/// What: both `run` and `run_with_context` set `ctx.model` before delegating.
/// Test: `run_task::tests::engineer_model_swap_routes_engineer`.
pub(crate) struct ModelPinningRunner {
    pub(crate) inner: Arc<dyn AgentRunner>,
    pub(crate) model: String,
}

#[async_trait]
impl AgentRunner for ModelPinningRunner {
    async fn run(&self, agent_name: &str, task: &str) -> Result<AgentOutput> {
        self.run_with_context(agent_name, task, &RunContext::default())
            .await
    }

    async fn run_with_context(
        &self,
        agent_name: &str,
        task: &str,
        ctx: &RunContext,
    ) -> Result<AgentOutput> {
        let mut ctx = ctx.clone();
        ctx.model = Some(self.model.clone());
        self.inner.run_with_context(agent_name, task, &ctx).await
    }
}

/// An `AgentRunner` decorator that sends each delegate's own model to one
/// provider (#12518).
///
/// What: a delegation already carrying `ctx.model` gets that model routed;
/// otherwise the delegate is loaded from `agents_dir` and its own model is
/// routed. A delegate that does not load fails the delegation.
/// Test: `run_task::pinning::tests::provider_alone_keeps_each_delegates_own_model`,
/// `run_task::pinning::tests::provider_alone_fails_a_delegate_that_does_not_load`.
struct ProviderRoutingRunner {
    inner: Arc<dyn AgentRunner>,
    agents_dir: PathBuf,
    provider: RouteProvider,
}

#[async_trait]
impl AgentRunner for ProviderRoutingRunner {
    async fn run(&self, agent_name: &str, task: &str) -> Result<AgentOutput> {
        self.run_with_context(agent_name, task, &RunContext::default())
            .await
    }

    async fn run_with_context(
        &self,
        agent_name: &str,
        task: &str,
        ctx: &RunContext,
    ) -> Result<AgentOutput> {
        let routed = match ctx.model.as_deref() {
            Some(model) => {
                resolve_routed_model(&AgentConfig::default(), Some(model), Some(self.provider))
            }
            None => {
                let config = crate::agents::resolve_agent(&self.agents_dir, agent_name)?;
                resolve_routed_model(&config, None, Some(self.provider))
            }
        };
        let mut ctx = ctx.clone();
        ctx.model = Some(routed);
        self.inner.run_with_context(agent_name, task, &ctx).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// Records the model each delegation was given.
    #[derive(Default)]
    struct Recorder(Mutex<Vec<(String, Option<String>)>>);

    #[async_trait]
    impl AgentRunner for Recorder {
        async fn run(&self, agent_name: &str, task: &str) -> Result<AgentOutput> {
            self.run_with_context(agent_name, task, &RunContext::default())
                .await
        }

        async fn run_with_context(
            &self,
            agent_name: &str,
            _task: &str,
            ctx: &RunContext,
        ) -> Result<AgentOutput> {
            self.0
                .lock()
                .expect("recorder")
                .push((agent_name.to_string(), ctx.model.clone()));
            Ok(AgentOutput::from_content(""))
        }
    }

    fn agents() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        for (name, model) in [
            ("python-engineer", "us.anthropic.claude-sonnet-4-6"),
            ("qa-agent", "us.anthropic.claude-haiku-4-5"),
        ] {
            std::fs::write(
                dir.path().join(format!("{name}.md")),
                format!("---\nname: {name}\nmodel: {model}\n---\n\nBody.\n"),
            )
            .expect("write agent");
        }
        dir
    }

    /// Why (#12518): a provider alone must change only the backend; it
    /// pinned the engineer's model onto every delegate before.
    /// What: with `--engineer-provider bedrock` and no model, the engineer
    /// and the qa agent each reach Bedrock on their OWN model.
    /// Test: this test.
    #[tokio::test]
    async fn provider_alone_keeps_each_delegates_own_model() {
        let dir = agents();
        let recorder = Arc::new(Recorder::default());
        let runner = pin_delegates(
            recorder.clone(),
            dir.path(),
            None,
            Some(RouteProvider::Bedrock),
        );
        runner.run("python-engineer", "t").await.expect("engineer");
        runner.run("qa-agent", "t").await.expect("qa");
        let seen = recorder.0.lock().expect("recorder").clone();
        assert_eq!(
            seen,
            vec![
                (
                    "python-engineer".to_string(),
                    Some("bedrock/us.anthropic.claude-sonnet-4-6".to_string())
                ),
                (
                    "qa-agent".to_string(),
                    Some("bedrock/us.anthropic.claude-haiku-4-5".to_string())
                ),
            ]
        );
    }

    /// Why (#12518): a delegate that does not load must fail, not run on a
    /// default model.
    /// Test: this test.
    #[tokio::test]
    async fn provider_alone_fails_a_delegate_that_does_not_load() {
        let dir = agents();
        let recorder = Arc::new(Recorder::default());
        let runner = pin_delegates(
            recorder.clone(),
            dir.path(),
            None,
            Some(RouteProvider::Bedrock),
        );
        assert!(runner.run("no-such-agent-12518", "t").await.is_err());
        assert!(recorder.0.lock().expect("recorder").is_empty());
    }

    /// Why (#12518): a model with a provider is one pin for every delegate,
    /// and no provider keeps the pre-#12518 verbatim pin.
    /// Test: this test.
    #[tokio::test]
    async fn model_and_provider_pin_one_routed_model() {
        let dir = agents();
        let recorder = Arc::new(Recorder::default());
        let routed = pin_delegates(
            recorder.clone(),
            dir.path(),
            Some("us.moonshotai.kimi-k3"),
            Some(RouteProvider::Bedrock),
        );
        routed.run("qa-agent", "t").await.expect("qa");
        let verbatim = pin_delegates(recorder.clone(), dir.path(), Some("opus"), None);
        verbatim.run("qa-agent", "t").await.expect("qa");
        let models: Vec<_> = recorder
            .0
            .lock()
            .expect("recorder")
            .iter()
            .map(|(_, m)| m.clone())
            .collect();
        assert_eq!(
            models,
            vec![
                Some("bedrock/us.moonshotai.kimi-k3".to_string()),
                Some("opus".to_string())
            ]
        );
    }
}
