//! In-process agent runner — drives a sub-agent's own loop without a subprocess.
//!
//! Why: The model-comparison harness (issue #1029) must run a delegated
//! sub-agent *inside the same process* as the PM, so a single run is cheap,
//! fully observable, and free of IPC/process-spawn flakiness. The PM's
//! `delegate_to_agent` tool calls an `AgentRunner`; this is the production
//! implementation of that seam — for each call it loads the sub-agent's config,
//! builds the sub-agent's gated tool registry, resolves its model and assembled
//! system prompt, and drives an `AgentLoop` to completion, returning the
//! sub-agent's `AgentOutput` (including its accrued token usage) back to the PM.
//! What: `InProcessAgentRunner` implements `AgentRunner`. It holds an
//! `Arc<dyn InferenceAdapter>` (shared with the PM so usage rolls up onto one
//! transcript), an `Arc<dyn RegistryFactory>` (the DI seam for how a sub-agent's
//! tools are assembled — fs/bash scoped to the working dir, plus a nested
//! delegate), the agents config directory, optional project `CLAUDE.md` context,
//! and an `InProcessRunnerConfig` (default turn/timeout budget). `RunnerKind`'s
//! default is `InProcess` (config.rs), making this the real default backend.
//! Test: `runner::tests` — stubbed-PM delegation, return-to-PM `AgentOutput`,
//! `tools.allowed` enforcement, and usage roll-up — all offline via a scripted
//! `InferenceAdapter` mock.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use anyhow::Result;
use async_trait::async_trait;

use crate::agent_loop::{AgentLoop, AgentLoopConfig, ToolEventSink};
use crate::agents::AgentConfig;
use crate::llm::InferenceAdapter;
use crate::mode::HarnessMode;
use crate::prompt::assemble_system_prompt_for_mode;
use crate::provider::{resolve_context_window, resolve_max_tokens, resolve_model};
use crate::runner::coder::{CoderHarness, delegate_agent_id};
use crate::runner::error::RunnerError;
use crate::tools::{AgentOutput, AgentRunner, RunContext, ToolRegistry};

/// Builds the tool registry a sub-agent is allowed to use for one invocation.
///
/// Why: How a sub-agent's tools are wired (fs/bash scoped to the run's working
/// directory, a nested `delegate_to_agent`, search providers, …) is an
/// orchestration concern that varies by deployment and must not be hard-coded
/// into the runner. Injecting a factory keeps the runner policy-free and lets
/// the orchestrator (#1030) and tests supply exactly the registry they want.
/// What: `build` receives the resolved `AgentConfig` and the per-call
/// `RunContext` and returns the *full* registry of tools available to that
/// agent before allowlist gating; the runner then applies `tools.allowed`.
/// Test: `runner::tests` use a closure-backed factory; production wiring lives
/// in the orchestrator / `tm meta` layer.
#[async_trait]
pub trait RegistryFactory: Send + Sync {
    /// Build the (ungated) tool registry for `agent` under `ctx`.
    ///
    /// Why: The factory owns tool construction; the runner owns gating. Keeping
    /// them separate means a single factory serves every agent and the runner
    /// applies each agent's own `tools.allowed` uniformly.
    /// What: Returns an `Arc<ToolRegistry>` containing all tools the deployment
    /// offers this agent; the runner narrows it to `tools.allowed`.
    /// Test: Closure-backed impl in `runner::tests`.
    async fn build(&self, agent: &AgentConfig, ctx: &RunContext) -> Arc<ToolRegistry>;
}

/// Blanket impl so a plain async closure can serve as a `RegistryFactory`.
///
/// Why: Most call sites (and every test) want to supply registry assembly as a
/// one-line closure rather than declaring a named type; this keeps wiring terse.
/// What: Any `Fn(&AgentConfig, &RunContext) -> Fut` returning a future of
/// `Arc<ToolRegistry>` implements `RegistryFactory`.
/// Test: `runner::tests::delegate_runs_engineer_loop` constructs the runner from
/// a closure.
#[async_trait]
impl<F, Fut> RegistryFactory for F
where
    F: Fn(AgentConfig, RunContext) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Arc<ToolRegistry>> + Send,
{
    async fn build(&self, agent: &AgentConfig, ctx: &RunContext) -> Arc<ToolRegistry> {
        self(agent.clone(), ctx.clone()).await
    }
}

/// Static tuning for an in-process runner's default loop budget.
///
/// Why: The turn cap and timeout are the dials a deployment most often varies;
/// grouping them keeps the runner constructor stable. Per-call `RunContext`
/// overrides still take precedence over these defaults.
/// What: `max_turns` and `timeout_secs` seed each invocation's `AgentLoopConfig`
/// unless `RunContext.max_turns_override` overrides the turn cap.
/// Test: `runner::tests::run_context_overrides_max_turns`.
#[derive(Debug, Clone)]
pub struct InProcessRunnerConfig {
    /// Default maximum LLM round-trips per sub-agent run.
    pub max_turns: u32,
    /// Default wall-clock budget per sub-agent run, in seconds.
    pub timeout_secs: u64,
}

impl Default for InProcessRunnerConfig {
    /// Generous-but-bounded defaults for a delegated sub-agent's own loop.
    ///
    /// Why: (bake-off L1 diagnosis) The former default of 8 turns was tuned for
    /// a toy/single-file task; a realistic multi-file package build (reading
    /// several existing files, writing/editing several more, running the
    /// project's own tests before finishing per the strengthened finish-gate
    /// convention) routinely needs more than 8 LLM round-trips. Exhausting the
    /// cap mid-task forces a `TurnCapExceeded` abort, which historically
    /// triggered a destructive PM re-delegation that discarded correct partial
    /// work and rebuilt a simpler (sometimes incomplete) solution from scratch
    /// — see `tools::delegate::redelegation_hint`, the companion fix that makes
    /// re-delegation reuse-aware regardless of this budget. 40 turns is
    /// deliberately generous: the tradeoff is a higher worst-case cost/latency
    /// ceiling per delegation in exchange for comfortably fitting a real
    /// package-sized task without truncation. Still fully overridable per call
    /// via `RunContext.max_turns_override` (`run_pipeline`) or per-runner via
    /// `with_config`/`InProcessRunnerConfig::default().max_turns = N`.
    /// What: 40 turns, 120s timeout.
    /// Test: `runner::tests::config_default_is_sane`,
    /// `runner::tests::default_max_turns_is_generous`.
    fn default() -> Self {
        Self {
            max_turns: 40,
            timeout_secs: 120,
        }
    }
}

/// Runs a delegated sub-agent in-process by driving its own `AgentLoop`.
///
/// Why: This is the concrete `AgentRunner` the PM's `delegate_to_agent` tool
/// dispatches to in the M1 harness. Running in-process (vs. subprocess) keeps a
/// comparison run a single, observable process and lets the sub-agent's token
/// usage accrue onto the same shared client the PM uses, so the orchestrator can
/// roll engineer cost up into the PM's transcript (#1030).
/// What: Holds the shared LLM client, a `RegistryFactory`, the agents config
/// directory, optional project context, and the default loop budget. For each
/// `run`, it loads `<config_dir>/<agent_name>.md`, asks the factory for the
/// agent's tools, gates them by `tools.allowed`, resolves the model and
/// assembled system prompt, then runs an `AgentLoop` and returns its output.
/// Test: `runner::tests::*` cover the full delegation path offline.
pub struct InProcessAgentRunner {
    llm: Arc<dyn InferenceAdapter>,
    registry_factory: Arc<dyn RegistryFactory>,
    config_dir: PathBuf,
    project_context: Option<String>,
    config: InProcessRunnerConfig,
    /// #2056: propagated to every sub-agent `AgentLoop` this runner drives, so
    /// a delegated sub-agent's tool activity is observable to the same sink
    /// the delegating (PM) loop uses. `None` (the default) matches the
    /// pre-#2056 behaviour exactly.
    sink: Option<Arc<dyn ToolEventSink>>,
    /// #2056: propagated to every sub-agent `AgentLoop`, so cancelling the
    /// PM's run also stops any in-flight delegated sub-agent loop.
    cancel: Option<Arc<AtomicBool>>,
    /// #2059: the resolved `HarnessMode` for the delegating (PM) run,
    /// propagated to every sub-agent `AgentLoop` this runner drives so a
    /// delegated sub-agent's prompt/tool-schema assembly uses the SAME mode
    /// as its delegator. Defaults to `HarnessMode::default()`, matching
    /// pre-#2059 behaviour exactly (both modes are functionally identical
    /// in M1 regardless).
    mode: HarnessMode,
    /// #2069: the rendered, metadata-only skill catalog
    /// (`skills::format_skill_catalog`) threaded into every sub-agent prompt
    /// this runner assembles, in `HarnessMode::DailyDriver` only (the mode
    /// arm ignores it entirely in `Parity` — see
    /// `assemble_system_prompt_for_mode`'s docs). `None` until
    /// `with_skills_catalog` is called, matching pre-#2069 behaviour exactly.
    skills_catalog: Option<String>,
    /// (#7948) The session-scoped half of the permission gate. A gate is
    /// minted per delegation in `run_pipeline` from the DELEGATED agent's own
    /// config. `None` means no gate, exactly as before #7948.
    permissions: Option<crate::permissions::PermissionContext>,
    /// (#8206) The directory this runner's delegated agents' fs/bash tools are
    /// scoped to — the bound project root, or the run's scratch root when
    /// projectless. Read only by the verify-before-finish gate, which must not
    /// refuse a finish over a test suite that demonstrably is not there.
    /// `None` (the default) means no project is bound, which makes the gate's
    /// refusal arm unreachable — see `verify_gate::default_finish_gate`.
    work_root: Option<PathBuf>,
    /// (#8158) Wraps `llm` per delegation with the delegated agent's name, so
    /// a recorder labels each turn with the agent that actually ran it. `None`
    /// drives every delegation through `llm` unchanged.
    agent_llm: Option<AgentLlmFn>,
    /// (#14138) The harness every delegated agent runs under in place of the
    /// factory's tools, its prompt and `mode`. `None` runs delegates as before.
    coder: Option<Arc<dyn CoderHarness>>,
}

/// Builds the adapter one delegation runs on, given the shared adapter and
/// the delegated agent's name (#8158).
pub type AgentLlmFn =
    Arc<dyn Fn(Arc<dyn InferenceAdapter>, &str) -> Arc<dyn InferenceAdapter> + Send + Sync>;

impl InProcessAgentRunner {
    /// Construct a runner from its collaborators.
    ///
    /// Why: Constructor injection keeps the runner testable — production passes a
    /// real `LlmClient` and a real registry factory; tests pass a scripted mock
    /// client and a closure factory.
    /// What: Stores the shared client, the registry factory, the agents config
    /// directory, and a default `InProcessRunnerConfig`. Project context is
    /// `None` until `with_project_context` is called.
    /// Test: `runner::tests::delegate_runs_engineer_loop`.
    pub fn new(
        llm: Arc<dyn InferenceAdapter>,
        registry_factory: Arc<dyn RegistryFactory>,
        config_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            llm,
            registry_factory,
            config_dir: config_dir.into(),
            project_context: None,
            config: InProcessRunnerConfig::default(),
            sink: None,
            cancel: None,
            mode: HarnessMode::default(),
            skills_catalog: None,
            permissions: None,
            work_root: None,
            agent_llm: None,
            coder: None,
        }
    }

    /// Run every delegated agent under `harness` (#14138).
    ///
    /// Why: a normal-mode PM delegates to a micro coder; the PM's own tools and
    /// mode stay as they are.
    /// What: builder-style setter. A harness that refuses an agent fails that
    /// delegation with [`RunnerError::CoderRefused`] before any model call.
    /// Test: `runner::coder_tests::a_refused_harness_fails_the_delegation_and_builds_no_tools`,
    /// `task::micro_delegate_tests::a_pm_delegates_to_a_micro_coder_with_bash_only`.
    pub(crate) fn with_coder_harness(mut self, harness: Arc<dyn CoderHarness>) -> Self {
        self.coder = Some(harness);
        self
    }

    /// Wrap the shared adapter per delegation with the delegated agent's name.
    ///
    /// Why (#8158): `run_task` and `task::executor` recorded every delegated
    /// turn under one role fixed at construction, so a `rust-engineer`
    /// delegation was reported as `python-engineer`.
    /// What: `run_pipeline` calls `wrap(llm, agent_name)` once per delegation
    /// and drives that delegation's loop on the result.
    /// Test: `run_task::tests::delegated_turns_carry_the_delegated_agents_role`,
    /// `task::executor::tests::delegated_turns_carry_the_delegated_agents_role`.
    pub fn with_agent_llm(mut self, wrap: AgentLlmFn) -> Self {
        self.agent_llm = Some(wrap);
        self
    }

    /// Attach the session-scoped permission context every delegated sub-agent
    /// loop this runner drives is gated by (#7948).
    ///
    /// Why: this is the one production construction site for a delegated
    /// sub-agent's `AgentLoop` (`run_task` and `task::executor` both delegate
    /// through it), so wiring the context here gates every delegation.
    /// What: builder-style setter. The gate itself is minted per delegation
    /// in `run_pipeline`, because its map comes from the delegated agent.
    /// Test: `agent_loop::tests::permission_gate::deny_never_dispatches`.
    pub fn with_permissions(mut self, ctx: crate::permissions::PermissionContext) -> Self {
        self.permissions = Some(ctx);
        self
    }

    /// Attach a [`ToolEventSink`] every delegated sub-agent loop this runner
    /// drives will notify around its own tool dispatches (#2056).
    ///
    /// Why: Makes a delegated sub-agent's tool activity observable to the
    /// same sink the delegating loop uses, without the delegate tool or the
    /// PM loop needing to know about it.
    /// What: Builder-style setter; returns `self` for chaining.
    /// Test: `runner::tests::sink_reaches_delegated_loop`.
    pub fn with_tool_event_sink(mut self, sink: Arc<dyn ToolEventSink>) -> Self {
        self.sink = Some(sink);
        self
    }

    /// Attach a cancellation flag every delegated sub-agent loop this runner
    /// drives will check (#2056).
    ///
    /// Why: Cancelling the delegating (PM) run must also stop an in-flight
    /// delegated sub-agent loop, not just the PM's own turns.
    /// What: Builder-style setter; returns `self` for chaining.
    /// Test: `runner::tests::cancel_flag_reaches_delegated_loop`.
    pub fn with_cancel_flag(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.cancel = Some(cancel);
        self
    }

    /// Set the resolved `HarnessMode` every sub-agent `AgentLoop` this runner
    /// drives will use (#2059).
    ///
    /// Why: a delegated sub-agent's prompt/tool-schema assembly must use the
    /// SAME resolved mode as its delegator — a daily-driver PM run should not
    /// silently delegate to a parity-mode engineer, or vice versa.
    /// What: Builder-style setter; returns `self` for chaining.
    /// Test: `runner::tests::with_mode_completes_a_delegated_run_in_both_modes`.
    pub fn with_mode(mut self, mode: HarnessMode) -> Self {
        self.mode = mode;
        self
    }

    /// Attach project `CLAUDE.md` context injected into every assembled prompt.
    ///
    /// Why: The parity prompt assembler (#1032) merges verbatim project context
    /// as a fixed section; threading it here means every sub-agent the runner
    /// drives sees the same project rules the PM does.
    /// What: Stores `context` to pass to `assemble_system_prompt`.
    /// Test: `runner::tests::project_context_reaches_prompt` (via the system
    /// prompt captured by the scripted client).
    pub fn with_project_context(mut self, context: impl Into<String>) -> Self {
        self.project_context = Some(context.into());
        self
    }

    /// Attach the rendered skill catalog (#2069) injected into every
    /// `HarnessMode::DailyDriver` prompt this runner assembles.
    ///
    /// Why: A delegated sub-agent should see the same cheap, metadata-only
    /// skill catalog the delegating PM does, without the runner needing to
    /// know how the catalog was discovered (the caller renders it via
    /// `skills::format_skill_catalog` and passes the result straight
    /// through).
    /// What: Builder-style setter; returns `self` for chaining. Ignored
    /// entirely by `HarnessMode::Parity` at prompt-assembly time.
    /// Test: `runner::tests::skills_catalog_reaches_daily_driver_prompt`,
    /// `runner::tests::skills_catalog_ignored_in_parity`.
    pub fn with_skills_catalog(mut self, catalog: impl Into<String>) -> Self {
        self.skills_catalog = Some(catalog.into());
        self
    }

    /// Bind the work root the verify-before-finish gate probes for a
    /// detectable test suite (#8206).
    ///
    /// Why: Without it the gate refused a `finish_task` on an empty
    /// projectless scratch root, where no test command could ever have run —
    /// the live #8206 transcript wedged on exactly that refusal.
    /// What: The SAME directory the caller scoped this runner's fs/bash tools
    /// to. Unset leaves the gate's refusal arm unreachable.
    /// Test: `runner::tests::work_root_reaches_the_finish_gate`.
    pub fn with_work_root(mut self, work_root: impl Into<PathBuf>) -> Self {
        self.work_root = Some(work_root.into());
        self
    }

    /// Override the default loop budget (turn cap + timeout).
    ///
    /// Why: Deployments and tests may want a tighter or looser default than the
    /// built-in 40 turns / 120s.
    /// What: Replaces `self.config`.
    /// Test: `runner::tests::run_context_overrides_max_turns` sets a config then
    /// overrides it per-call.
    pub fn with_config(mut self, config: InProcessRunnerConfig) -> Self {
        self.config = config;
        self
    }

    /// Override only the wall-clock timeout of the default loop budget (#2207).
    ///
    /// Why: `run_task`/`task::executor` resolve a single run-wide deadline
    /// (`crate::provider::resolve_deadline_secs`) that must apply to the
    /// delegated engineer's loop as well as the delegating PM's own — but
    /// they have no reason to touch `max_turns`. A dedicated setter avoids
    /// forcing every call site to reconstruct a whole `InProcessRunnerConfig`
    /// (and risk silently resetting `max_turns` to its default) just to
    /// change one field.
    /// What: Builder-style setter; returns `self` for chaining. Leaves
    /// `self.config.max_turns` untouched.
    /// Test: `runner::tests::with_timeout_secs_overrides_only_timeout`.
    pub fn with_timeout_secs(mut self, timeout_secs: u64) -> Self {
        self.config.timeout_secs = timeout_secs;
        self
    }

    /// Load the agent config for `agent_name` from the config directory,
    /// falling back to the embedded default roster when no disk config
    /// exists (#3046).
    ///
    /// Why: Each delegation targets a named agent; its model, prompt, and
    /// `tools.allowed` come from `<config_dir>/<agent_name>.md` (#2897 Slice
    /// D — `.toml` is no longer a loadable source) when present, or from
    /// `crate::assets::DEFAULT_AGENTS` when it is not — every delegated
    /// sub-agent run goes through this method, so it is the load-bearing
    /// site for making the 31-agent embedded roster actually dispatchable
    /// from a real run (the gap #3046 closes). Distinguishing "no such
    /// config anywhere" (`UnknownAgent`) from "a config exists but is
    /// unparseable" (`ConfigLoad`) gives the caller actionable errors; this
    /// method's own typed-error contract is preserved unchanged by mapping
    /// [`crate::agents::resolve_agent`]'s shared `ResolveAgentError` onto
    /// these SAME two `RunnerError` variants.
    /// What: Delegates the disk-then-embedded precedence entirely to
    /// [`crate::agents::resolve_agent`], then maps
    /// `ResolveAgentError::NotFound` -> `RunnerError::UnknownAgent` and
    /// `ResolveAgentError::Load` -> `RunnerError::ConfigLoad`.
    /// Test: `runner::tests::unknown_agent_errors`,
    /// `runner::tests::delegate_runs_engineer_loop`,
    /// `runner::tests::embedded_restricted_agent_dispatch_preserves_tools_allowed`.
    fn load_agent(&self, agent_name: &str) -> Result<AgentConfig, RunnerError> {
        crate::agents::resolve_agent(&self.config_dir, agent_name).map_err(|e| match e {
            crate::agents::ResolveAgentError::NotFound { name, dir, .. } => {
                RunnerError::UnknownAgent { name, dir }
            }
            crate::agents::ResolveAgentError::Load { name, source } => {
                RunnerError::ConfigLoad { name, source }
            }
        })
    }

    /// Resolve the gated registry, model, and assembled prompt, then run the loop.
    ///
    /// Why: Factoring the per-call pipeline out of the trait methods lets both
    /// `run` and `run_with_context` share one implementation; the only
    /// difference between them is the `RunContext` they pass in.
    /// What: Loads the agent config, builds and gates its registry (honouring
    /// `tools.allowed`), resolves the model (`RunContext` > agent > default) and
    /// turn cap (`RunContext.max_turns_override` > runner default), assembles the
    /// system prompt (BASE + agent prompt + project context), runs the
    /// `AgentLoop` — attaching (#2279) `verify_gate::default_finish_gate` so a
    /// premature `finish_task` gets a recoverable retry rather than
    /// terminating the loop — and maps any loop error to `RunnerError::Loop`.
    /// (#14138) With a coder harness, its prompt, tools and mode replace the
    /// factory's; its refusal is `RunnerError::CoderRefused`.
    /// Test: `runner::tests::*`, `runner::tests::a_delegator_cannot_delegate_to_its_own_card`.
    async fn run_pipeline(
        &self,
        agent_name: &str,
        task: &str,
        ctx: &RunContext,
    ) -> Result<AgentOutput, RunnerError> {
        let agent = self.load_agent(agent_name)?;

        // #8288/#8206: a delegator never runs its own card as a sub-agent. The
        // gate lock would leave it no `bash` while `finish_task` still expects
        // one (a wedge to the turn cap). Names compare without regard to case
        // (a case-insensitive filesystem loads `pm.md` for "PM"), on both the
        // requested slug and the card's own name.
        if let Some(delegator) = self
            .permissions
            .as_ref()
            .and_then(|p| p.delegator.as_deref())
            && (delegator.eq_ignore_ascii_case(agent_name)
                || delegator.eq_ignore_ascii_case(&agent.agent.name))
        {
            return Err(RunnerError::SelfDelegation {
                name: agent_name.to_string(),
            });
        }

        // #14138: a coder harness replaces the factory's tools, the prompt and
        // the mode. Its refusal ends the delegation here: no fallback.
        let coder_mode = self.coder.as_ref().map(|harness| harness.mode());
        let coder =
            match &self.coder {
                Some(harness) => Some(harness.prepare(&agent).await.map_err(|reason| {
                    RunnerError::CoderRefused {
                        name: agent_name.to_string(),
                        mode: harness.mode().as_str(),
                        reason,
                    }
                })?),
                None => None,
            };
        let mode = coder_mode.unwrap_or(self.mode);
        let (registry, coder_prompt, drop_file) = match coder {
            Some(run) => (Arc::new(run.tools), Some(run.prompt), run.drop_file),
            // Build the agent's full tool set, then gate it by `tools.allowed`.
            // #8031: via the shared helper `--no-delegate` also calls, so a
            // single-agent run and a delegated one can never assemble the set
            // differently.
            None => (
                agent_registry(self.registry_factory.as_ref(), &agent, ctx).await,
                None,
                None,
            ),
        };
        // #8206: read BEFORE the registry moves into the loop below. An agent
        // whose `tools.allowed` gated `bash` out cannot run any test command,
        // so its verify-before-finish gate must never refuse it for not having.
        let registry_has_bash = registry.contains(crate::tools::BASH_TOOL_NAME);

        // Resolve the model and the per-call turn cap (RunContext wins).
        let model = resolve_model(&agent, Some(ctx));
        let max_turns = ctx.max_turns_override.unwrap_or(self.config.max_turns);
        // #run_task-maxtokens-bug: the delegated agent's own `[llm].max_tokens`
        // must reach its loop — previously this was dropped entirely and every
        // sub-agent turn was silently capped at the agent-loop default.
        // #12738: per-route default; Bedrock turns get an agent-turn limit.
        let max_tokens = resolve_max_tokens(&agent, &model);

        // #2308: derive the compaction threshold from this agent's ACTUAL
        // resolved context window rather than the flat, model-blind
        // `CompactionConfig::default()` — see that impl's doc for the root
        // cause (a 6_000-token threshold is ~3% of a real 200K-token Bedrock
        // Claude Sonnet window).
        let compaction =
            crate::agent_loop::CompactionConfig::for_context_window(resolve_context_window(&model));

        let loop_config = AgentLoopConfig {
            max_turns,
            timeout_secs: self.config.timeout_secs,
            model,
            max_tokens,
            mode,
            compaction,
            // #2346: cadence stays disabled for the delegated sub-agent's own
            // loop — the epic scopes cadence to the PM transcript only
            // (`task::executor::run_and_record`'s persistent-session path);
            // delegated engineer loops stay bounded/ephemeral per-delegation.
            cadence: None,
            // #3902: no test-only override for this production call site —
            // falls back to `telemetry::default_data_dir()` exactly as
            // before this field existed.
            telemetry_data_dir: None,
        };

        // Assemble the mode-branched system prompt (BASE + agent prompt +
        // project ctx) — see `assemble_system_prompt_for_mode`'s docs (#2059).
        // Fallback guidance (the #1023 per-tier seam) is not wired here yet.
        // `skills_catalog` (#2069) is appended only in `HarnessMode::DailyDriver`.
        // #4602: gated on THIS delegation's registry, so an agent narrowed by
        // `tools.allowed` is never told to call a tool the gate removed.
        let system = coder_prompt.unwrap_or_else(|| {
            assemble_system_prompt_for_mode(
                self.mode,
                &agent,
                self.project_context.as_deref(),
                None,
                self.skills_catalog.as_deref(),
                Some(registry.as_ref()),
            )
        });

        // (DOC-39 AC-13.1/13.2) Mint a fresh, per-spawn stable id for THIS
        // delegation. Why here specifically: `run_pipeline` is the ONE
        // production call site that constructs a delegated sub-agent's
        // `AgentLoop` — both `run_task` and `task::executor` delegate through
        // this runner (see the struct's own docs) — and it runs exactly once
        // per `delegate_to_agent` invocation, i.e. once per spawn. `agent_name`
        // alone (e.g. `"python-engineer"`) cannot distinguish two
        // concurrently-delegated sub-agents of the same kind; this UUID v4 is
        // the correlation key a UI must key on instead — see
        // `AgentLoop::with_agent_id`'s docs.
        // #14138: a coder's mode leads the id, see `delegate_agent_id`.
        let agent_id = delegate_agent_id(coder_mode);

        // #8158: this delegation's adapter, labelled with its own agent.
        let llm = match &self.agent_llm {
            Some(wrap) => wrap(Arc::clone(&self.llm), agent_name),
            None => Arc::clone(&self.llm),
        };
        let mut agent_loop = AgentLoop::new(loop_config, llm, registry)
            .with_drop_file(drop_file)
            // #2279: every sub-agent this runner drives gets the default
            // verify-before-finish gate — its own `bash` calls land in its
            // own `Transcript`, so no external state is needed. This is the
            // ONE production construction site for every delegated
            // sub-agent loop (both `run_task` and `task::executor` delegate
            // through this runner), so wiring it here covers both entry
            // points without duplicating the attachment at each call site.
            // #8206: the gate additionally needs this delegation's own
            // registry (does it even have `bash`?) and the bound work root
            // (is there a test suite to detect?) — both resolved right here,
            // so a refusal is only ever raised where the agent could comply.
            .with_finish_gate(crate::verify_gate::default_finish_gate(
                crate::verify_gate::VerifyGateContext::new(
                    self.work_root.clone(),
                    registry_has_bash,
                ),
            ))
            // #2682: the complement to the verify gate above — suppress a
            // redundant full-suite re-run once the suite has passed and nothing
            // has changed since, so the engineer stops burning turns on
            // repeated "one final run to confirm" passes. Same single
            // construction site, so both `run_task` and `task::executor`
            // delegations get it.
            .with_redundant_run_suppression()
            // (UI Phase 1) Attribute this sub-agent's tool events to itself.
            // This is the ONE production construction site for every delegated
            // sub-agent loop (both `run_task` and `task::executor` delegate
            // through this runner), and the sink it shares with the PM below is
            // the same `Arc` — so this call is what makes a delegated
            // engineer's tool calls distinguishable from the PM's.
            .with_agent(agent_name)
            // (DOC-39 AC-13) Attribute this SPAWN's tool events with the fresh
            // id minted above — the missing half of the UI Phase-1 attribution
            // that let two same-named concurrent delegations collide.
            .with_agent_id(agent_id.clone());
        if let Some(sink) = &self.sink {
            agent_loop = agent_loop.with_tool_event_sink(Arc::clone(sink));
        }
        if let Some(cancel) = &self.cancel {
            agent_loop = agent_loop.with_cancel_flag(Arc::clone(cancel));
        }
        // #7948: minted from the DELEGATED agent's own config, so a sub-agent's
        // `permissions:` block governs its own calls, not its delegator's.
        if let Some(ctx) = &self.permissions {
            agent_loop = agent_loop.with_permission_gate(Arc::new(
                ctx.gate_for(Arc::new(agent.clone()), agent_id.clone()),
            ));
        }

        // #7940: bracket the sub-agent's loop with the delegation-lifecycle
        // hooks. Here specifically for the same reason `agent_id` is minted
        // here: this is the ONE production site that runs exactly once per
        // `delegate_to_agent` dispatch, so a spawn can never be reported
        // twice or without the id its tool/message events carry.
        if let Some(sink) = &self.sink {
            sink.agent_spawned(agent_name, &agent_id, task).await;
        }
        let outcome = agent_loop
            .run(&system, task)
            .await
            .map_err(|source| RunnerError::Loop {
                name: agent_name.to_string(),
                source,
            });
        if let Some(sink) = &self.sink {
            match &outcome {
                Ok(_) => sink.agent_done(agent_name, &agent_id, "success").await,
                Err(e) => {
                    sink.agent_failed(agent_name, &agent_id, &e.to_string())
                        .await
                }
            }
        }
        outcome
    }
}

/// The tool registry one agent may actually use for one invocation.
///
/// Why (#8031): this is the ONE definition of "the tcode tools an agent gets" —
/// build the factory's full set for that agent, then narrow it by the agent's
/// own `tools.allowed`. `run_pipeline` uses it for a delegated sub-agent, and
/// `--no-delegate` uses it to give the TOP-LEVEL agent the identical set,
/// through the identical gate. Two independent copies of those two steps would
/// let a single-agent run drift into a wider tool surface than a delegated run
/// of the same agent.
/// What: `factory.build(agent, ctx)` then [`gate_registry`]. The run-time
/// `permissions:` map is a separate, later gate the caller attaches to the
/// `AgentLoop` (`PermissionContext::gate_for`) — this decides only what the
/// model is ever SHOWN.
/// Test: `runner::tests::tools_allowed_is_enforced`,
/// `task::executor::tests::no_delegate_run_respects_the_agents_tools_allowlist`.
pub(crate) async fn agent_registry(
    factory: &dyn RegistryFactory,
    agent: &AgentConfig,
    ctx: &RunContext,
) -> Arc<ToolRegistry> {
    let full = factory.build(agent, ctx).await;
    gate_registry(&full, agent)
}

/// Narrow a full registry to the agent's `tools.allowed`, if any.
///
/// Why: The agent loop dispatches with no per-call allowlist, so the enforcement
/// point for `tools.allowed` (issue #1029) is handing the loop a registry that
/// only contains the permitted tools. An absent (`None`) allowlist means "all
/// tools the factory built are permitted".
/// What: If `tools.allowed` is `Some(list)`, returns `Arc::new(full.gated(list))`;
/// otherwise returns the full registry unchanged (cheap `Arc` clone).
/// Test: `runner::tests::tools_allowed_is_enforced`,
/// `runner::tests::no_allowlist_permits_all`.
fn gate_registry(full: &Arc<ToolRegistry>, agent: &AgentConfig) -> Arc<ToolRegistry> {
    match agent.tools.as_ref().and_then(|t| t.allowed.as_ref()) {
        Some(allowed) => Arc::new(full.gated(allowed)),
        None => Arc::clone(full),
    }
}

#[async_trait]
impl AgentRunner for InProcessAgentRunner {
    /// Run `task` against the named agent with default per-call context.
    ///
    /// Why: The simplest entry point the delegate tool calls; no overrides.
    /// What: Delegates to `run_pipeline` with a default `RunContext`, converting
    /// `RunnerError` into the trait's `anyhow::Error`.
    /// Test: `runner::tests::delegate_runs_engineer_loop`.
    async fn run(&self, agent_name: &str, task: &str) -> Result<AgentOutput> {
        let ctx = RunContext::default();
        Ok(self.run_pipeline(agent_name, task, &ctx).await?)
    }

    /// Run `task` against the named agent honouring per-call `ctx` overrides.
    ///
    /// Why: The orchestrator may pin a model, working directory, or turn cap for
    /// a single delegation; `RunContext` carries those without global state.
    /// What: Delegates to `run_pipeline` with the supplied `ctx`.
    /// Test: `runner::tests::run_context_overrides_max_turns`,
    /// `runner::tests::run_context_overrides_model`.
    async fn run_with_context(
        &self,
        agent_name: &str,
        task: &str,
        ctx: &RunContext,
    ) -> Result<AgentOutput> {
        Ok(self.run_pipeline(agent_name, task, ctx).await?)
    }
}

/// Convenience: discover whether an agent config exists for `name` under
/// `dir`, on disk, in the embedded default roster (#3046), OR as a plugin
/// agent (issue #3539/#3547).
///
/// Why: Callers (e.g. `tools::delegate::DelegateToAgentTool::execute`'s
/// pre-flight gate) sometimes need to pre-check an agent name without
/// constructing a runner; exposing the same disk-then-embedded(-then-plugin)
/// rule [`crate::agents::resolve_agent`] uses keeps the two in lockstep — a
/// pre-flight check that only saw disk would reject a real embedded roster
/// name (e.g. `rust-engineer`) — or, as of #3539, a real plugin agent —
/// before the runner ever got a chance to resolve it. Before this fix, a
/// namespaced `<plugin>:<name>` always failed here (neither join matched),
/// so `delegate_to_agent`'s pre-flight gate rejected every plugin agent as
/// "unknown" even though `resolve_agent` could resolve it — plugin agents
/// were listed but never actually dispatchable (code-critic PR #3547
/// review, HIGH 4).
/// What: a namespaced `name` (containing `:`) is routed to
/// `plugins::agents::find_plugin_agent_config` — gated first by
/// `plugins::is_valid_namespaced_name` (the traversal guard; also
/// redundantly enforced inside `find_plugin_agent_config` itself, issue
/// #3547 HIGH 3) and by recovering a project root from `dir` via
/// `plugins::project_root_two_levels_up`. `true` iff that resolves to
/// `Some(Ok(_))` — a plugin agent must actually load cleanly, NOT merely be
/// found-but-broken, to pass this gate. This is DELIBERATELY stricter than
/// the plain-name path below (a bare existence check, not a parseability
/// one): `find_plugin_agent_config` can return `Some(Err(_))` for a
/// SECURITY rejection (a symlinked `.md` file escaping `agents_dir` —
/// issue #3547 CRITICAL 5, CWE-59), and that must fail this pre-flight gate
/// outright rather than let `delegate_to_agent` proceed to invoke the
/// runner on a name that can never actually resolve (code-critic PR #3547
/// re-review — `Some(Err(_))` counting as "exists" let a symlink-rejected
/// name slip past the pre-flight gate; the real `InProcessAgentRunner`
/// would still refuse it one layer later via `resolve_agent`, so content
/// never reached an LLM prompt either way, but the gate's whole purpose is
/// to fail fast with a clear "unknown agent" error before ever attempting
/// dispatch). Otherwise, unchanged: `true` iff `<dir>/<name>.md` exists
/// (#2897 Slice D — `.toml` is no longer a loadable source) OR `name`
/// matches an entry in `crate::assets::DEFAULT_AGENTS`.
/// Test: `runner::tests::agent_config_exists_detects_present_and_absent`,
/// `runner::tests::agent_config_exists_detects_embedded_default`,
/// `runner::tests::agent_config_exists_detects_plugin_agent`,
/// `runner::tests::agent_config_exists_rejects_plugin_traversal_name`,
/// `runner::tests::agent_config_exists_rejects_symlinked_plugin_agent`.
pub fn agent_config_exists(dir: &Path, name: &str) -> bool {
    // #12707: the delegate gate accepts what `resolve_agent` resolves.
    agent_config_exists_with_user_tier(
        dir,
        &crate::agents::user_tier::process_user_agent_dirs(),
        name,
    )
}

/// [`agent_config_exists`] with the user-tier agent directories passed in
/// (#12707), so a user-tier-only agent passes the `delegate_to_agent` gate.
///
/// Test: `runner::tests::agent_config_exists_accepts_a_user_tier_only_agent`.
pub fn agent_config_exists_with_user_tier(dir: &Path, user_dirs: &[PathBuf], name: &str) -> bool {
    if let Some((plugin, local)) = name.split_once(':') {
        if !crate::plugins::is_valid_namespaced_name(name) {
            return false;
        }
        return crate::plugins::project_root_two_levels_up(dir)
            .and_then(|root| crate::plugins::agents::find_plugin_agent_config(&root, plugin, local))
            .is_some_and(|r| r.is_ok());
    }
    dir.join(format!("{name}.md")).exists()
        || crate::agents::user_tier::resolve_user_agent(user_dirs, name).is_some()
        || crate::assets::DEFAULT_AGENTS
            .iter()
            .any(|a| a.name() == name)
}
