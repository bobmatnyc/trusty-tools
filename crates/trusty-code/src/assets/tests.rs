//! Tests for the built-in default agents & skills tables, whose texts are
//! read from the running checkout's content (#9013).
//!
//! Why: kept out of `mod.rs` so the include-table file stays thin per the
//! module's own "keep it lean" convention; test/benchmark files get the
//! wider 1500-SLOC cap (see repo `CLAUDE.md` SLOC policy) so the fuller
//! assertions here don't threaten `mod.rs`'s production budget.
//! What: projects every embedded agent `.md` and checks name consistency and
//! field-identity against the behavior the retired TOML fixtures produced
//! (#2897 Slice C); checks every embedded skill name is unique, non-empty,
//! and frontmatter-fenced.
//! Test: this file — self-describing.

use super::*;
use crate::agents::md_loader::{project_embedded_md, project_embedded_md_with_extends};

/// The running checkout's content (#9298), so no test depends on the cwd,
/// HOME or an installed bundle.
fn checkout() -> trusty_agents_common::agent_content::ResolvedContent {
    let root = trusty_common::test_harness::test_repo_root()
        .expect("the running checkout's workspace root");
    trusty_agents_common::agent_content::checkout_content(&root).expect("repo content")
}

/// The `.md` of the `Direct` agent `name`, from the checkout (#9013).
fn direct_md(name: &str) -> String {
    content::direct_agent_from(&checkout(), name)
        .unwrap_or_else(|e| panic!("content carries '{name}': {e}"))
        .unwrap_or_else(|| panic!("'{name}' is not a Direct agent"))
}

/// Every embedded agent `.md` parses (directly for the 3 tcode-native
/// `Direct` agents, via the in-memory extends composer for the 39 roster
/// agents), and its frontmatter `name:` matches the table key it is filed
/// under.
///
/// Why: A typo in either the `.md` frontmatter or the table entry would
/// silently break `agents::load_all_agents`'s embedded-fallback at runtime
/// instead of failing fast in CI. This is also the acceptance test for Slice
/// E3 (#2958): every one of the 42 entries must actually compose (a `Composed`
/// variant that panics here rather than resolving would otherwise only be
/// caught at runtime by `load_embedded_default_agents`'s log-and-skip path).
/// Test: this test.
#[test]
fn default_agents_parse_and_names_match() {
    assert_eq!(
        DEFAULT_AGENTS.len(),
        42,
        "3 tcode defaults (pm, qa-agent, code-reviewer) + the 39 trusty-mpm \
         roster agents (#12707)"
    );
    for agent in DEFAULT_AGENTS {
        let cfg = match agent {
            EmbeddedAgent::Direct { name } => project_embedded_md(name, &direct_md(name))
                .unwrap_or_else(|e| panic!("default agent '{name}' failed to load: {e}")),
            EmbeddedAgent::Composed { name } => project_embedded_md_with_extends(name)
                .unwrap_or_else(|e| panic!("roster agent '{name}' failed to compose: {e}")),
        };
        assert_eq!(
            cfg.agent.name,
            agent.name(),
            "table key must match frontmatter name:"
        );
    }
}

/// Every embedded default agent's `.md`-derived `AgentConfig` is
/// field-identical to what the retired `.toml` fixture produced, for every
/// field the `.md` frontmatter format is able to express.
///
/// Why: this is the acceptance criterion for #2897 Slice C — converting the
/// asset format must not change runtime agent behavior. The expected values
/// below were captured directly from `AgentConfig::from_toml_str` on the
/// retired `engineer.toml`/`qa-agent.toml`/`code-reviewer.toml` fixtures
/// (still visible in this PR's diff) before they were deleted. `llm.temperature`
/// and `runner` are intentionally excluded: trusty-mpm's shared frontmatter
/// grammar has no `temperature:` key and no consumer ever reads
/// `AgentConfig.llm.temperature` (`grep -rn "llm.temperature" crates/trusty-code/src`
/// has no non-test/non-declaration hit), and `runner: None` from the `.md`
/// path is behaviorally identical to the TOML fixtures' explicit
/// `kind = "in_process"` — `RunnerKind::default()` is `InProcess` and no call
/// site distinguishes an absent `[runner]` from an explicit one (see
/// `agents::config`'s `runner_kind_defaults_to_in_process` test). The
/// system-prompt body is compared against `toml_content.trim()`, not the raw
/// TOML string, because `md_loader::extract_body` trims the composed body's
/// surrounding whitespace — including the TOML content's single trailing
/// `\n` — for every `.md` agent, disk or embedded; that trim is an
/// established, pre-existing property of the shared body-extraction path
/// (Slice B), not something this slice introduces.
/// What: one assertion block per default agent, covering `name`, `model`
/// (`None` for all three — neither format set it), `max_tokens`,
/// `tools.allowed` (exact list, `Some(...)` semantics preserved), and
/// `system_prompt.content`.
/// Test: this test.
#[test]
fn default_agents_field_identical_to_retired_toml() {
    // #12707: `engineer` now composes from the shared roster body, so only
    // the two tcode defaults the retired TOML fixtures described remain here.
    let qa_agent = project_embedded_md("qa-agent", &direct_md("qa-agent")).expect("qa-agent loads");
    assert_eq!(qa_agent.agent.name, "qa-agent");
    assert_eq!(qa_agent.agent.model, None);
    assert_eq!(qa_agent.llm.max_tokens, Some(8192));
    assert_eq!(
        qa_agent.tools.and_then(|t| t.allowed),
        Some(vec![
            "read_file".to_string(),
            "grep".to_string(),
            "glob".to_string(),
            "list_dir".to_string(),
            "bash".to_string(),
            "search_code".to_string(),
            "use_skill".to_string(),
            "finish_task".to_string(),
        ])
    );
    let qa_agent_toml_content = "You are a QA sub-agent. Your job is to verify that an implementation actually does what it claims, not to trust the implementer's summary.\n\nRules:\n- Run the project's real test suite and quote the raw output; never summarize a test run in your own words in place of the output.\n- Treat \"0 tests ran\" or a suspiciously small number of skipped/ignored tests as a failure to investigate, not a pass.\n- Test the entry point end-to-end (the binary starts, the CLI runs, the endpoint responds) in addition to unit-level checks.\n- Cover edge cases and error paths, not just the happy path.\n- When you find a bug, report it precisely: the failing command, the actual output, and the expected output. Do not attempt to fix production code yourself — hand findings back to the engineer.\n\nWhen your verification pass is complete, call `finish_task` with a pass/fail verdict and the evidence behind it.\n";
    assert_eq!(qa_agent.system_prompt.content, qa_agent_toml_content.trim());

    let code_reviewer = project_embedded_md("code-reviewer", &direct_md("code-reviewer"))
        .expect("code-reviewer loads");
    assert_eq!(code_reviewer.agent.name, "code-reviewer");
    assert_eq!(code_reviewer.agent.model, None);
    assert_eq!(code_reviewer.llm.max_tokens, Some(8192));
    assert_eq!(
        code_reviewer.tools.and_then(|t| t.allowed),
        Some(vec![
            "read_file".to_string(),
            "grep".to_string(),
            "glob".to_string(),
            "list_dir".to_string(),
            "search_code".to_string(),
            "use_skill".to_string(),
            "finish_task".to_string(),
        ])
    );
    // #14830: the card gained the rust-review `use_skill` rule.
    let code_reviewer_toml_content = "You are an adversarial code-review sub-agent. You review code someone else wrote or changed; you do not write or edit production code yourself.\n\nRules:\n- Read the actual diff/changeset before forming an opinion — do not review from a description alone.\n- Target or diff has `.rs` or a Rust crate `Cargo.toml`: call `use_skill` with `rust-review` first. Otherwise do not.\n- Prioritize correctness bugs, security issues, and data-loss risks over style nits.\n- Only report a finding you are reasonably confident about (roughly 80%+ confidence); note lower-confidence concerns separately as questions, not as findings.\n- Cite the exact file and line for every finding.\n- Give one of three verdicts: APPROVE, WARN (non-blocking issues, safe to merge with follow-up), or BLOCK (must be fixed before merge) — and justify the verdict with the findings that drove it.\n\nWhen your review is complete, call `finish_task` with the verdict and the list of findings.\n";
    assert_eq!(
        code_reviewer.system_prompt.content,
        code_reviewer_toml_content.trim()
    );
}

/// The embedded fallback still fires when the disk `.claude/agents` dir is
/// empty, and yields the full roster in [`DEFAULT_AGENTS`] order with tcode's
/// 3 own defaults first (#2897 Slice C, #12707).
///
/// Why: a fresh project with no `.claude/agents/` must boot with every
/// built-in agent; a composed agent that fails is logged and skipped, so only
/// a count catches it.
/// What: calls `crate::agents::load_all_agents` on a nonexistent directory and
/// asserts the names equal [`DEFAULT_AGENTS`]'s, with no duplicates.
/// Test: this test.
#[test]
fn embedded_fallback_yields_the_full_roster_with_tcode_defaults_first() {
    let agents = crate::agents::load_all_agents(std::path::Path::new("/nonexistent/agents/dir"));
    let names: Vec<&str> = agents.iter().map(|a| a.agent.name.as_str()).collect();

    assert_eq!(names.len(), 42, "3 tcode defaults + 39 roster agents");
    assert_eq!(&names[..3], &["pm", "qa-agent", "code-reviewer"]);
    let expected: Vec<&str> = DEFAULT_AGENTS.iter().map(|a| a.name()).collect();
    assert_eq!(names, expected, "fallback order matches DEFAULT_AGENTS");

    let mut deduped = names.clone();
    deduped.sort_unstable();
    deduped.dedup();
    assert_eq!(deduped.len(), names.len(), "no duplicate agent names");
}

/// The 5 `BASE-*` extends templates are NEVER dispatchable — they must not
/// appear anywhere in `DEFAULT_AGENTS` or the fallback roster it produces.
///
/// Why: #2958's roster decision is explicit that `BASE-AGENT`, `BASE-ENGINEER`,
/// `BASE-OPS`, `BASE-QA`, and `BASE-RESEARCH` are extends-sources ONLY. A
/// `BASE-*` entry leaking into the dispatchable roster would let a caller
/// invoke a template fragment (no concrete role, designed to be composed
/// into a leaf agent, not run standalone) as if it were a real agent.
/// What: asserts none of the 34 `DEFAULT_AGENTS` names matches any of the 5
/// base template names (case-insensitive, since the source table keys them
/// `BASE-QA.md` while `extends:` references use `base-qa`).
/// Test: this test.
#[test]
fn base_templates_are_never_dispatchable() {
    for agent in DEFAULT_AGENTS {
        let lower = agent.name().to_ascii_lowercase();
        assert!(
            !BASE_AGENT_NAMES.contains(&lower.as_str()),
            "BASE template '{}' must never be dispatchable",
            agent.name()
        );
    }
}

/// No two entries in [`DEFAULT_AGENTS`] share a dispatch name.
///
/// Why: a duplicate would shadow one agent's body with another's. #12707
/// replaced tcode's own `engineer` with the shared one, so `engineer` is
/// pinned to one entry.
/// What: dedupes the names and asserts the length is unchanged and
/// `engineer` appears once.
/// Test: this test.
#[test]
fn no_name_collisions_across_the_roster() {
    let names: Vec<&str> = DEFAULT_AGENTS.iter().map(|a| a.name()).collect();
    let mut deduped = names.clone();
    deduped.sort_unstable();
    deduped.dedup();
    assert_eq!(deduped.len(), names.len(), "name collision: {names:?}");
    assert_eq!(names.iter().filter(|&&n| n == "engineer").count(), 1);
}

/// #12707: each roster agent's tcode grant derives from its own `tools:`
/// line, as trusty-mpm's does: `code-critic` cannot write, `qa` can run
/// `bash` (tcode parity A2/A3).
///
/// Why: before #12707 tcode forked `code-critic`, `code-analyzer`, `qa` and
/// `web-qa` read-only (#2958 Slice E4). Composing the shared bodies while
/// ignoring `tools:` (#7683) would hand `code-critic` `write_file`, `edit`
/// and `bash` its card never granted.
/// What: composes both from the checkout's catalog. `code-critic`'s
/// allowlist holds `read_file`, `bash`, `use_skill` and `finish_task` and
/// none of `write_file`, `write_files`, `edit`; `qa`'s holds `bash`. Both
/// stay `Composed`, not a tcode `Direct` copy.
/// Test: this test.
#[test]
fn roster_agents_take_their_grant_from_their_tools_line() {
    let allowed = |name: &str| -> Vec<String> {
        assert!(!content::is_direct(name), "'{name}' must be composed");
        project_embedded_md_with_extends(name)
            .unwrap_or_else(|e| panic!("failed to compose '{name}': {e}"))
            .tools
            .and_then(|t| t.allowed)
            .unwrap_or_else(|| panic!("'{name}' must carry the grant its tools: line declares"))
    };

    let critic = allowed("code-critic");
    for denied in ["write_file", "write_files", "edit"] {
        assert!(
            !critic.iter().any(|t| t == denied),
            "code-critic must not get '{denied}': {critic:?}"
        );
    }
    for granted in ["read_file", "bash", "use_skill", "finish_task"] {
        assert!(
            critic.iter().any(|t| t == granted),
            "code-critic lacks '{granted}': {critic:?}"
        );
    }

    let qa = allowed("qa");
    assert!(qa.iter().any(|t| t == "bash"), "qa must run bash: {qa:?}");
}

/// `research` stays unrestricted (`tools.allowed: None`, every tool) although
/// every other roster agent takes its `tools:` line, per #2958
/// (#12707).
///
/// Why: pins that the named exception survives the roster grant, and that it
/// does not cost `research` its Bedrock Ergo model (#12714).
/// What: composes `research` and asserts `cfg.tools.allowed` is `None` and
/// its resolved model is `bedrock/us.amazon.ergo-1.0`.
/// Test: this test.
#[test]
fn research_remains_unrestricted() {
    let cfg = project_embedded_md_with_extends("research")
        .unwrap_or_else(|e| panic!("failed to compose 'research': {e}"));
    assert_eq!(
        crate::provider::resolve_model(&cfg, None),
        "bedrock/us.amazon.ergo-1.0"
    );
    assert_eq!(
        cfg.tools.and_then(|t| t.allowed),
        None,
        "'research' must remain unrestricted (#2958)"
    );
}

/// Composes roster agent `name`, asserts it resolves to Bedrock Ergo and
/// routes to Bedrock, and that its prompt still holds the shared body.
///
/// Why: a [`ROSTER_MODEL_OVERRIDES`] entry must change the model line only
/// (#12714, #12707).
/// What: `provider::resolve_model` must answer `bedrock/us.amazon.ergo-1.0`;
/// the shared body, rewritten only as the composer rewrites it, must appear in
/// the composed prompt.
/// Test: `research_selects_bedrock_ergo`, `engineer_selects_bedrock_ergo`.
fn assert_composes_on_bedrock_ergo_with_shared_body(name: &str) {
    let cfg = project_embedded_md_with_extends(name)
        .unwrap_or_else(|e| panic!("failed to compose '{name}': {e}"));
    let resolved = crate::provider::resolve_model(&cfg, None);
    assert_eq!(resolved, "bedrock/us.amazon.ergo-1.0", "'{name}' model");
    assert_eq!(
        crate::provider::pair::routed_provider(&resolved),
        crate::provider::RouteProvider::Bedrock
    );
    // A2: the shared body, rewritten only as the composer rewrites it.
    let refs = crate::agents::skill_refs::user_skill_refs_dir();
    let raw = crate::agents::skill_refs::resolve_skill_refs(&card_source(name), &refs);
    let shared = crate::agents::md_loader::extract_body(&raw);
    let shared = trusty_agents_common::agents::rule_marker::strip_rule_markers(&shared);
    assert!(
        cfg.system_prompt.content.contains(shared.trim()),
        "'{name}' must keep the shared body"
    );
}

/// #12714: tcode's `research` role runs on Amazon Ergo on Bedrock.
///
/// Why: Bedrock routes only the full model id, so a short alias would not
/// reach Ergo. #12707 composes `research` from the shared card, whose
/// `model:` is `sonnet`, so the override must survive the move.
/// What: asserts the override entry, then
/// [`assert_composes_on_bedrock_ergo_with_shared_body`].
/// Test: this test.
#[test]
fn research_selects_bedrock_ergo() {
    assert!(ROSTER_MODEL_OVERRIDES.contains(&("research", "bedrock/us.amazon.ergo-1.0")));
    assert_composes_on_bedrock_ergo_with_shared_body("research");
}

/// #12707: tcode's `engineer` role runs on Amazon Ergo on Bedrock.
///
/// Why: the shared `engineer` card declares `sonnet`; tcode moves the role to
/// Ergo through [`ROSTER_MODEL_OVERRIDES`], so removing that entry must go red.
/// What: asserts the override entry, then
/// [`assert_composes_on_bedrock_ergo_with_shared_body`].
/// Test: this test.
#[test]
fn engineer_selects_bedrock_ergo() {
    assert!(ROSTER_MODEL_OVERRIDES.contains(&("engineer", "bedrock/us.amazon.ergo-1.0")));
    assert_composes_on_bedrock_ergo_with_shared_body("engineer");
}

/// #12707: the `qa` roster agent keeps its declared model; only the
/// [`ROSTER_MODEL_OVERRIDES`] agents move to Ergo.
///
/// Why: an override line landing on the wrong agent must go red here.
/// What: resolves `qa` through the embedded tier and asserts its model is
/// `sonnet` and does not resolve to Ergo.
/// Test: this test.
#[test]
fn qa_keeps_its_declared_model() {
    let cfg = resolve_embedded("qa");
    assert_eq!(cfg.agent.model.as_deref(), Some("sonnet"));
    assert!(!crate::provider::resolve_model(&cfg, None).contains("ergo"));
}

/// The PM card's Bedrock model id (#12707).
const PM_BEDROCK_OPUS: &str = "bedrock/us.anthropic.claude-opus-5-5";

/// #12707: the `Direct` `pm` card runs on Opus 5.5 on Bedrock.
///
/// Why: the PM moved from the `sonnet` alias to Bedrock Opus 5.5. Bedrock
/// routes only the full model id, so the card must carry it, never `opus`.
/// What: resolves `pm` through the embedded tier with no override and asserts
/// the exact Bedrock id, its Bedrock route, and that it is not Ergo.
/// Test: this test.
#[test]
fn pm_selects_bedrock_opus_5_5() {
    let cfg = resolve_embedded("pm");
    assert_eq!(cfg.agent.model.as_deref(), Some(PM_BEDROCK_OPUS));
    let resolved = crate::provider::resolve_model(&cfg, None);
    assert_eq!(resolved, PM_BEDROCK_OPUS);
    assert_eq!(
        crate::provider::pair::routed_provider(&resolved),
        crate::provider::RouteProvider::Bedrock
    );
}

/// #12707: the PM on Bedrock gets the Bedrock completion default.
///
/// Why: a card `max_tokens:` wins over
/// `provider::output_limit::default_max_tokens`, so a pinned 8192 cut PM
/// turns off below the 16384 Bedrock default (#12738).
/// What: asserts the card sets no `max_tokens`, and that the resolved cap for
/// the resolved model is at least `BEDROCK_DEFAULT_MAX_TOKENS`.
/// Test: this test.
#[test]
fn pm_gets_the_bedrock_completion_default() {
    let cfg = resolve_embedded("pm");
    assert_eq!(cfg.llm.max_tokens, None, "pm.md must not pin max_tokens");
    let model = crate::provider::resolve_model(&cfg, None);
    let cap = crate::provider::resolve_max_tokens(&cfg, &model);
    assert!(
        cap >= crate::provider::output_limit::BEDROCK_DEFAULT_MAX_TOKENS,
        "pm cap {cap} is below the Bedrock default"
    );
}

/// #12707: an explicit PM model override still wins over the card's Opus.
///
/// Why: `--pm-model`, `TCODE_PM_MODEL` and a project-level `pm.md` must keep
/// working after the card moved to Bedrock.
/// What: asserts the no-override default is the Bedrock Opus id, then that the
/// flag (through `resolve_pm_model_override`), the env var (under the shared
/// env lock), and a disk `pm.md` each resolve to their own model.
/// Test: this test.
#[tokio::test]
async fn pm_model_overrides_win_over_the_card() {
    use crate::provider::{
        PM_MODEL_ENV_VAR, resolve_model, resolve_model_with_override, resolve_pm_model_override,
    };
    let cfg = resolve_embedded("pm");
    // The default each override must displace.
    assert_eq!(resolve_model_with_override(&cfg, None), PM_BEDROCK_OPUS);
    let flag = resolve_pm_model_override(Some("anthropic/claude-haiku-4.5".into()));
    assert_eq!(
        resolve_model_with_override(&cfg, flag.as_deref()),
        "anthropic/claude-haiku-4.5"
    );

    let env = {
        let _guard = crate::provider::TOP_LEVEL_OVERRIDE_ENV_LOCK.lock().await;
        // SAFETY: test-only env mutation; serialized by the lock above.
        unsafe { std::env::set_var(PM_MODEL_ENV_VAR, "moonshotai/kimi-k3") };
        let env = resolve_pm_model_override(None);
        unsafe { std::env::remove_var(PM_MODEL_ENV_VAR) };
        env
    };
    assert_eq!(
        resolve_model_with_override(&cfg, env.as_deref()),
        "moonshotai/kimi-k3"
    );

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("pm.md"),
        "---\nname: pm\nmodel: anthropic/claude-sonnet-5\n---\n\nProject PM.\n",
    )
    .expect("write pm.md");
    let project = crate::agents::resolve_agent(dir.path(), "pm").expect("project pm");
    assert_eq!(resolve_model(&project, None), "anthropic/claude-sonnet-5");
}

/// The four #8129 delivery-workflow agents resolve with the model their
/// shared card declares (#12707: they compose from the shared body).
///
/// Why: the dispatch cost of `documentation` riding on `haiku` is a
/// deliberate choice of the shared card; a projection that dropped `model:`
/// would silently move it.
/// What: resolves each through the embedded tier and asserts its model.
/// Test: this test.
#[test]
fn delivery_workflow_agents_keep_their_declared_models() {
    for (name, model) in [
        ("ticketing", "sonnet"),
        ("version-control", "sonnet"),
        ("local-ops", "sonnet"),
        ("documentation", "haiku"),
    ] {
        let cfg = resolve_embedded(name);
        assert_eq!(cfg.agent.model.as_deref(), Some(model), "'{name}'");
    }
}

/// `pm.md`'s delegation guidance names the four delivery-workflow agents.
///
/// Why: the PM can only dispatch an agent its card names (#8129).
/// What: asserts each name appears in `pm.md`.
/// Test: this test.
#[test]
fn pm_card_names_the_delivery_workflow_agents() {
    let pm_md = direct_md("pm");
    for token in ["ticketing", "version-control", "local-ops", "documentation"] {
        assert!(pm_md.contains(token), "pm.md must name '{token}'");
    }
}

/// `crate::assets::DEFAULT_AGENTS`'s 28 `EmbeddedAgent::Composed` entries
/// every resolve to a real key in the `tm_agent_sources` catalog — no typo'd
/// roster name that would silently degrade to a skipped agent at runtime.
///
/// Why: `load_embedded_default_agents` logs-and-skips a `Composed` entry
/// whose name isn't found in the catalog rather than
/// panicking (see that function's doc) — a typo there would silently shrink
/// the roster below 31 with only a log line as evidence. This test fails
/// loudly in CI instead.
/// What: for every `Composed` entry, asserts its (lowercased) name matches
/// some catalog key with the `.md` suffix stripped.
/// Test: this test.
#[test]
fn every_composed_roster_name_resolves_in_embedded_tm_agent_sources() {
    let source_keys: Vec<String> = test_catalog()
        .iter()
        .map(|(name, _)| name.trim_end_matches(".md").to_ascii_lowercase())
        .collect();

    for agent in DEFAULT_AGENTS {
        if let EmbeddedAgent::Composed { name } = agent {
            assert!(
                source_keys.iter().any(|k| k == name),
                "roster name '{name}' has no matching tm agent catalog key"
            );
        }
    }
}

/// `task::protocol::DEFAULT_TASK_RUN_AGENT_NAME` (the literal `task.run`
/// falls back to when `agent_name` is omitted) resolves against the embedded
/// roster via the SAME resolver the daemon uses (#3437's drift guard).
///
/// Why: #3437's root cause was exactly this pairing silently drifting apart —
/// `task/protocol.rs` defaulted an omitted `agent_name` to `"pm"` while
/// neither disk nor [`DEFAULT_AGENTS`] had a `pm` entry, so every
/// daemon-default (including every GUI-initiated, agent-name-omitting) run
/// failed agent resolution before a single turn executed. Referencing the
/// shared [`crate::task::protocol::DEFAULT_TASK_RUN_AGENT_NAME`] const from
/// both this test and the `task_run` call site (rather than two independent
/// `"pm"` string literals, one here and one there) means a future rename of
/// either side is a compile-time rename, not a silent divergence a test could
/// miss.
/// What: calls `crate::agents::resolve_agent` — the exact function
/// `task::executor::run_and_record`'s `pm_config` resolution uses — with a
/// nonexistent disk dir and `DEFAULT_TASK_RUN_AGENT_NAME`, and asserts it
/// resolves `Ok` to an `AgentConfig` named `"pm"`.
/// Test: this test.
#[test]
fn default_task_run_agent_resolves_against_default_agents() {
    let cfg = crate::agents::resolve_agent(
        std::path::Path::new("/nonexistent/agents/dir"),
        crate::task::protocol::DEFAULT_TASK_RUN_AGENT_NAME,
    )
    .unwrap_or_else(|e| {
        panic!(
            "task.run's default agent_name '{}' must resolve against the embedded \
             roster (disk-then-embedded, `agents::resolve_agent`) — it did not: {e}",
            crate::task::protocol::DEFAULT_TASK_RUN_AGENT_NAME
        )
    });
    assert_eq!(cfg.agent.name, "pm");
}

/// Every embedded default agent's resolved model slug (`agent.model`, when
/// set) is either a real concrete provider slug already, or one of the three
/// short Claude aliases (`opus`/`sonnet`/`haiku`) that
/// `provider::routing::resolve_model` now normalizes to a concrete slug
/// (#3438) — never a bare alias that would reach a provider unnormalized.
///
/// Why: #3438 traced `"API error 400: \"opus is not a valid model ID\""` to a
/// roster agent's bare `model: sonnet`/`opus`/`haiku` frontmatter value (the
/// `claude` CLI's own shorthand, composed for some roster agents from
/// `resource_tier` via `trusty_agents_common::agents::builder::tier_to_model`)
/// reaching `llm::client::OpenAiCompatClient`'s wire request unnormalized.
/// The runtime fix (`provider::routing::normalize_model_alias`, applied
/// inside `resolve_model`) makes every CALL SITE safe; this test is the
/// static acceptance check that every embedded agent's declared model is
/// something that fix actually knows how to handle — an agent with a model
/// string that ISN'T one of the three known aliases and doesn't look like a
/// real `vendor/model` slug would silently mean `normalize_model_alias`
/// leaves an invalid string untouched.
/// What: composes every [`DEFAULT_AGENTS`] entry (same dual-path projection
/// as `default_agents_parse_and_names_match`), and for every agent whose
/// `agent.model` is `Some`, asserts the value is one of the three known
/// aliases OR contains a `/` (the `vendor/model` shape every real slug in
/// this codebase uses — `anthropic/claude-sonnet-4-5`, `openai/gpt-4o-mini`,
/// `bedrock/us.anthropic.claude-sonnet-4-6`, etc.). Also asserts the new
/// `pm` agent specifically resolves through
/// `provider::routing::resolve_model` to a valid concrete slug (not a bare
/// alias) end-to-end, closing the loop #3438 asked for on the agent #3437
/// adds.
/// Test: this test.
#[test]
fn every_embedded_agent_model_normalizes_to_a_valid_slug() {
    const KNOWN_ALIASES: &[&str] = &["opus", "sonnet", "haiku"];

    for agent in DEFAULT_AGENTS {
        let cfg = match agent {
            EmbeddedAgent::Direct { name } => project_embedded_md(name, &direct_md(name))
                .unwrap_or_else(|e| panic!("default agent '{name}' failed to load: {e}")),
            EmbeddedAgent::Composed { name } => project_embedded_md_with_extends(name)
                .unwrap_or_else(|e| panic!("roster agent '{name}' failed to compose: {e}")),
        };
        if let Some(model) = cfg.agent.model.as_deref() {
            let is_known_alias = KNOWN_ALIASES.contains(&model.to_ascii_lowercase().as_str());
            let looks_like_a_real_slug = model.contains('/');
            assert!(
                is_known_alias || looks_like_a_real_slug,
                "embedded agent '{}' has model '{model}', which is neither a known \
                 short alias ({KNOWN_ALIASES:?}) normalize_model_alias maps, nor a \
                 vendor/model-shaped slug — it would reach a provider unnormalized",
                agent.name()
            );
        }
    }

    // The new `pm` agent (#3437) specifically: its declared `model: sonnet`
    // must resolve, end-to-end through `resolve_model`, to a concrete slug —
    // not the bare alias — closing #3438 for the exact agent #3437 adds.
    let pm_cfg = project_embedded_md("pm", &direct_md("pm")).expect("pm loads");
    let resolved = crate::provider::resolve_model(&pm_cfg, None);
    assert!(
        resolved.contains('/'),
        "pm agent's model must resolve to a concrete vendor/model slug, got '{resolved}'"
    );
    assert_ne!(
        resolved, "sonnet",
        "pm's model must not resolve to the bare alias"
    );
}

/// Every embedded skill name is unique and non-empty.
///
/// Why: `skills::discover_skill_metadata` sorts and dedupes by name; a
/// duplicate embedded name would silently shadow another skill.
/// Test: this test.
#[test]
fn default_skills_names_are_unique() {
    assert_eq!(DEFAULT_SKILL_NAMES.len(), 28);
    let mut names: Vec<&str> = DEFAULT_SKILL_NAMES.to_vec();
    let before = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), before, "no duplicate default skill names");
    // #9013: every default skill is present in content, fenced, and named.
    let skills = content::default_skills_from(&checkout()).expect("every default skill");
    // #12707: tcode's own defaults, then the trusty-mpm skills.
    assert_eq!(
        skills.len(),
        DEFAULT_SKILL_NAMES.len() + MPM_SKILL_NAMES.len()
    );
    for skill in &skills {
        assert!(!skill.name.is_empty());
        assert!(
            skill.skill_md.trim_start().starts_with("---"),
            "default skill '{}' must open with a frontmatter fence",
            skill.name
        );
        assert_eq!(
            crate::skills::frontmatter::parse_frontmatter(&skill.skill_md)
                .get("name")
                .map(String::as_str),
            Some(skill.name),
            "default skill '{}' must declare its own name",
            skill.name
        );
    }
}

/// The `tm_agent_sources` catalog ([`shared_tm_agent_files`]; Slice E2,
/// #2958) has exactly 44 entries (5 `BASE-*` templates + the 39 trusty-mpm
/// roster agents, #12707), every key is unique, and every entry's raw content
/// opens with a frontmatter fence.
///
/// Why: `agents::md_loader::project_embedded_md_with_extends` builds an
/// `InMemorySources` map from this table via `build_in_memory_source_map`
/// -- a duplicate key would silently shadow one agent's real content, and a
/// wrong count would mean a roster entry was dropped.
/// What: asserts the length, dedupes the (case-folded, per
/// `InMemorySources::insert`'s own normalisation) keys, and checks every
/// content string opens with `---`.
/// Test: this test.
#[test]
fn embedded_tm_agent_sources_has_44_entries_and_unique_keys() {
    let catalog = test_catalog();
    assert_eq!(catalog.len(), 44);
    assert_eq!(MPM_ROSTER_AGENTS.len(), 39);
    let mut keys: Vec<String> = catalog
        .iter()
        .map(|(name, _)| name.to_lowercase())
        .collect();
    let before = keys.len();
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), before, "no duplicate embedded tm agent keys");
    for (name, content) in &catalog {
        assert!(
            content.trim_start().starts_with("---"),
            "embedded tm agent source '{name}' must open with a frontmatter fence"
        );
    }
}

/// The tm agent catalog over the checkout's `content/agents` (#9011), so no
/// test depends on the cwd, HOME or an installed bundle.
fn test_catalog() -> Vec<(String, String)> {
    content::catalog_from(&checkout()).expect("the checkout carries every shared file")
}

/// #4027 (epic #4021): the ported `ticketing` agent is a real, dispatchable
/// roster entry that resolves through the SAME resolver `tcode run-task
/// <AGENT>` uses — the reachability guarantee trusty-agents' widened
/// cross-product bridge (#4026) depends on.
///
/// Why: the bridge dispatches `run-task ticketing <task>`; if the name did not
/// resolve here, that call would fail at the far end with an unresolved-agent
/// error the bridge cannot distinguish from a real task failure. Asserting
/// resolution through `resolve_agent` (not just table membership) is what makes
/// this an end-to-end reachability pin rather than a table-shape assertion.
/// What: resolves `ticketing` against an EMPTY disk dir so the embedded tier is
/// exercised, and asserts the composed config carries the ticketing persona's
/// own identity (not a fallback to `pm` and not a `NotFound`).
/// Test: this test.
#[test]
fn ticketing_is_dispatchable_for_cross_product_delegation() {
    assert!(
        DEFAULT_AGENTS.iter().any(|a| a.name() == "ticketing"),
        "ticketing must be a dispatchable roster entry"
    );

    let cfg =
        crate::agents::resolve_agent(std::path::Path::new("/nonexistent/agents/dir"), "ticketing")
            .expect("ticketing must resolve via the embedded roster");
    assert_eq!(cfg.agent.name, "ticketing");
    assert_ne!(cfg.agent.name, "pm", "must not silently fall back to pm");
}

/// #12707: each delivery-workflow dispatch name has exactly one body, the
/// shared one: present in the tm agent catalog, never a `Direct` entry.
///
/// Why: two bodies under one name would give different prompts by
/// projection path. #8129 resolved that toward tcode-native bodies; #12707
/// resolved it toward the shared ones.
/// What: asserts each name is in the catalog and is `Composed`.
/// Test: this test.
#[test]
fn delivery_workflow_names_resolve_to_exactly_one_body() {
    for name in ["ticketing", "version-control", "local-ops", "documentation"] {
        let key = format!("{name}.md");
        assert!(
            test_catalog()
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case(&key)),
            "'{key}' must be in the shared catalog"
        );
        assert!(
            DEFAULT_AGENTS
                .iter()
                .any(|a| matches!(a, EmbeddedAgent::Composed { name: n } if *n == name)),
            "'{name}' must be a Composed roster entry"
        );
    }
}

// -- #8287 / #8227: PM routing table and supporting-agent delegability. --

/// A directory path no `.claude/agents/` tier occupies, so
/// [`crate::agents::resolve_agent`] always falls through to the embedded roster.
///
/// Why: `resolve_agent` is disk-first. Pointing it at a real directory would
/// make these tests depend on whatever the developer's checkout happens to hold;
/// pointing it at a path that cannot exist exercises exactly the tier
/// `delegate_to_agent` reaches for a stock session.
/// What: an absolute path under a name no filesystem root uses.
/// Test: used by the tests below.
const NO_DISK_AGENTS_DIR: &str = "/tcode-tests-no-such-agents-dir";

/// Resolve `name` through the same path `delegate_to_agent` uses, or panic.
///
/// Why: a routing target that `resolve_agent` cannot return is not delegable,
/// whatever `DEFAULT_AGENTS` says — the roster table and the resolver are two
/// steps, and only the second one a delegation actually takes.
/// What: calls [`crate::agents::resolve_agent`] against [`NO_DISK_AGENTS_DIR`].
/// Test: used by the tests below.
fn resolve_embedded(name: &str) -> crate::agents::AgentConfig {
    crate::agents::resolve_agent(std::path::Path::new(NO_DISK_AGENTS_DIR), name)
        .unwrap_or_else(|e| panic!("'{name}' is not delegable — resolve_agent failed: {e}"))
}

/// Every backtick-quoted agent-shaped token in `text`, in order.
///
/// Why: the routing block's whole content is agent names, and the test has to
/// range over what the CARD actually says rather than a list transcribed beside
/// it — a name added to the table but not to the roster must fail here.
/// What: keeps the odd-indexed (inside-backtick) spans whose every character is
/// a lowercase ASCII letter or `-`. No roster name carries an underscore, so a
/// tool name (`finish_task`) is excluded by shape, and `ISSUE:`/`PR:` by case.
/// Panics on unbalanced backticks, which would invert inside and outside.
/// Test: `pm_routing_block_names_only_delegable_roster_agents`.
fn backticked_agent_tokens(text: &str) -> Vec<&str> {
    let spans: Vec<&str> = text.split('`').collect();
    assert!(spans.len() % 2 == 1, "unbalanced backticks in: {text:?}");
    spans
        .iter()
        .skip(1)
        .step_by(2)
        .copied()
        .filter(|token| {
            !token.is_empty() && token.chars().all(|c| c.is_ascii_lowercase() || c == '-')
        })
        .collect()
}

/// The raw `.md` source behind a roster dispatch name.
///
/// Why: the #8227 test compares each agent's PROJECTED grant against what its
/// own card declares, so it needs the card bytes — which live in two different
/// tables depending on whether the agent is `Direct` or `Composed`.
/// What: the `Direct` entry's `md` when one exists, else the
/// tm agent catalog entry keyed `<name>.md` (#9011: read from content).
/// Test: `supporting_agents_resolve_with_their_declared_tool_grant`.
fn card_source(name: &str) -> String {
    DEFAULT_AGENTS
        .iter()
        .find_map(|a| match a {
            EmbeddedAgent::Direct { name: n } if *n == name => Some(direct_md(name)),
            _ => None,
        })
        .or_else(|| {
            let key = format!("{name}.md");
            test_catalog()
                .into_iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&key))
                .map(|(_, md)| md)
        })
        .unwrap_or_else(|| panic!("no embedded card source for '{name}'"))
}

/// A scalar frontmatter value from a raw agent card, trimmed.
///
/// Why/What: scans the card's leading `---` fence for `<key>:` and returns the
/// remainder of that line. `None` when the key is absent, which for
/// `tcode_tools:` is itself the declared grant (every tool allowed).
/// Test: `supporting_agents_resolve_with_their_declared_tool_grant`.
fn frontmatter_value(md: &str, key: &str) -> Option<String> {
    let fenced = md.strip_prefix("---\n")?.split_once("\n---")?.0;
    fenced
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{key}:")))
        .map(|value| value.trim().to_string())
}

/// The tool allowlist a card declares, as [`crate::agents::AgentConfig`] would
/// hold it.
///
/// Why/What: parses `tcode_tools: [a, b, c]` into the same `Option<Vec<String>>`
/// shape `cfg.tools.allowed` carries. #12707: with no `tcode_tools:`, the
/// card's `tools:` line, translated with the roster's floor; `None` when the
/// card declares neither.
/// Test: `supporting_agents_resolve_with_their_declared_tool_grant`.
fn declared_tool_grant(md: &str) -> Option<Vec<String>> {
    let list = |raw: String| -> Vec<String> {
        let inner = raw.trim().trim_start_matches('[').trim_end_matches(']');
        inner
            .split(',')
            .map(|tool| tool.trim().to_string())
            .filter(|tool| !tool.is_empty())
            .collect()
    };
    if let Some(raw) = frontmatter_value(md, "tcode_tools") {
        return Some(list(raw));
    }
    let claude = list(frontmatter_value(md, "tools")?);
    let mut meta = trusty_agents_common::agents::metadata::AgentMetadata::default();
    meta.tools = Some(claude);
    let mut cfg =
        project_embedded_md("probe", "---\nname: probe\n---\n\nBody.\n").expect("probe card loads");
    crate::agents::claude_tools::apply_roster_tools_grant(&mut cfg, &meta);
    cfg.tools.and_then(|t| t.allowed)
}

/// `pm.md`'s routing block names `research` -> `engineer` -> `qa-agent` in that
/// order, and every agent it names is delegable (#8287).
///
/// Why: this is #8287's acceptance test. A card that merely CONTAINS the word
/// "research" proves nothing — the defect #8287 describes is that the PM has no
/// basis to dispatch an agent, which needs the name to be (a) present as a
/// routing target inside the routing block, (b) in the order DOC-75 §1 fixes,
/// and (c) resolvable by the same `resolve_agent` call `delegate_to_agent`
/// makes, with a real prompt and a way to report back. Each of those three is a
/// separate way to be wrong, so each is asserted separately. The `bash`
/// assertion on the verification target is what pins `qa-agent` over `qa`:
/// DOC-75 §6 requires real test output in the transcript, and tcode's `qa` fork
/// carries no `bash`.
/// What: extracts the block from `pm.md` via [`pm_routing_block`], asserts every
/// backticked agent-shaped token in it resolves and is delegable, asserts
/// [`PM_ROUTING_ORDER`]'s three names appear in that relative order, and asserts
/// the third one can run commands.
/// Test: this test.
#[test]
fn pm_routing_block_names_only_delegable_roster_agents() {
    let pm_md = direct_md("pm");
    let block = pm_routing_block(&pm_md).unwrap_or_else(|| {
        panic!(
            "pm.md carries no routing block — #8287 requires one delimited by \
             {PM_ROUTING_BLOCK_BEGIN:?} .. {PM_ROUTING_BLOCK_END:?}"
        )
    });

    let named = backticked_agent_tokens(block);
    assert!(
        named.len() >= PM_ROUTING_ORDER.len(),
        "the routing block names too few agents to route a coding task: {named:?}"
    );
    for name in &named {
        assert!(
            DEFAULT_AGENTS.iter().any(|a| a.name() == *name),
            "the routing block names '{name}', which is not in DEFAULT_AGENTS — \
             the PM would emit a delegation that fails agent resolution"
        );
        let cfg = resolve_embedded(name);
        assert!(
            !cfg.system_prompt.content.trim().is_empty(),
            "'{name}' resolves to an empty prompt, so delegating to it is a no-op"
        );
        let allowed = cfg.tools.and_then(|t| t.allowed);
        assert!(
            allowed.as_ref().is_none_or(|tools| tools
                .iter()
                .any(|t| t == crate::tools::FINISH_TASK_TOOL_NAME)),
            "'{name}' cannot call finish_task, so it can never report a result back"
        );
    }

    let position = |target: &str| {
        named
            .iter()
            .position(|name| *name == target)
            .unwrap_or_else(|| {
                panic!("the routing block names no '{target}' delegation target: {named:?}")
            })
    };
    let mut previous = None;
    for target in PM_ROUTING_ORDER {
        let at = position(target);
        if let Some((earlier_name, earlier_at)) = previous {
            assert!(
                earlier_at < at,
                "the routing block must name '{earlier_name}' before '{target}' — \
                 DOC-75 §1 fixes the order research -> engineer -> qa"
            );
        }
        previous = Some((*target, at));
    }

    let verifier = PM_ROUTING_ORDER
        .last()
        .expect("PM_ROUTING_ORDER is never empty");
    let verifier_tools = resolve_embedded(verifier)
        .tools
        .and_then(|t| t.allowed)
        .unwrap_or_else(|| panic!("'{verifier}' declares no explicit tool grant"));
    assert!(
        verifier_tools
            .iter()
            .any(|t| t == crate::tools::BASH_TOOL_NAME),
        "the verification target must be able to RUN the tests DOC-75 §6 wants \
         quoted, so it needs bash: {verifier_tools:?}"
    );
}

/// The PM card stays under DOC-75 §4b's 2x token-budget cap (#8287).
///
/// Why: token budget is a first-class axis for tcode (vision spec), and this
/// card is resident in every delegate-mode turn. #8293 and #8294 both add to it
/// next, so the cap needs a mechanical floor now rather than after the third
/// edit.
/// What: asserts `pm.md`'s length is at most twice [`PM_CARD_BASELINE_BYTES`].
/// Test: this test.
#[test]
fn pm_card_stays_within_the_doc_75_size_cap() {
    let cap = PM_CARD_BASELINE_BYTES * 2;
    // #12707: tcode's own card file; trusty-mpm's PM card appended at load
    // time is measured by the parity plan's W3 check, not this cap.
    let pm_md =
        content::require_file(&checkout(), &content::own_agent_path("pm.md")).expect("pm.md");
    assert!(
        pm_md.len() <= cap,
        "pm.md is {} bytes, over DOC-75 §4b's cap of {cap} (2x the \
         {PM_CARD_BASELINE_BYTES}-byte 2026-09-19 baseline)",
        pm_md.len()
    );
}

/// The PM card instructs no tool a delegate-mode PM registry lacks, and names
/// no harness tcode does not ship (#8287).
///
/// Why: the #4602 class of defect — a prompt naming a tool the run's registry
/// never registered, so the model emits a call that fails validation. #4602
/// closed it for the assembler's own gated sections; the PM card itself was
/// never checked, and the routing block is new prose that could reintroduce it.
/// The `tmux`/`Skill(` checks encode DOC-75 §4b's other half: tcode hosts
/// neither, so wording borrowed from trusty-mpm's PM instructions is a defect
/// here even though it is correct there.
/// What: asserts every backticked `[a-z_]+` token in the card BODY is one of the
/// six tools `task::executor`'s delegating path registers
/// (`executor.rs`'s `pm_registry`, where `pm_prompt_tools` returns `None`), and
/// that the card contains neither `tmux` nor a `Skill(` invocation.
/// Test: this test.
#[test]
fn pm_card_names_no_tool_the_delegate_mode_pm_lacks() {
    let prompt = resolve_embedded("pm").system_prompt.content;
    // #12707: tcode's own card only; the appended trusty-mpm PM card speaks
    // Claude Code and is mapped by `content::MPM_PM_CARD_PREAMBLE` (P6 maps it).
    let body = prompt
        .split_once(content::MPM_PM_CARD_BEGIN)
        .map_or(prompt.as_str(), |(own, _)| own);
    let delegate_mode_tools = [
        crate::tools::DELEGATE_TO_AGENT_TOOL_NAME,
        crate::tools::FINISH_TASK_TOOL_NAME,
        crate::tools::SET_GOAL_TOOL_NAME,
        crate::tools::CLEAR_GOAL_TOOL_NAME,
        crate::tools::USE_SKILL_TOOL_NAME,
        crate::tools::RECALL_SESSION_TOOL_NAME,
    ];

    let spans: Vec<&str> = body.split('`').collect();
    assert!(spans.len() % 2 == 1, "unbalanced backticks in pm.md");
    let mut checked = 0usize;
    for token in spans.iter().skip(1).step_by(2) {
        if token.is_empty() || !token.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
            continue;
        }
        if !token.contains('_') {
            continue; // an agent name, checked by the routing test above
        }
        checked += 1;
        assert!(
            delegate_mode_tools.contains(token),
            "pm.md names `{token}`, which a delegate-mode PM registry does not \
             hold — the model would emit a call that fails validation (#4602)"
        );
    }
    assert!(
        checked > 0,
        "pm.md names no tool at all, so this check proves nothing"
    );
    for absent in ["tmux", "Skill("] {
        assert!(
            !body.contains(absent),
            "pm.md names {absent:?}, which tcode does not ship (DOC-75 §4b)"
        );
    }
}

/// Each of #8227's four supporting agents resolves, carries a real prompt with
/// its card's role, and projects exactly the tool grant its card declares.
///
/// Why: this is #8227's deterministic half. #8129 verified roster PRESENCE only;
/// what the PM's routing table now depends on is that each name resolves through
/// `resolve_agent` and arrives with the grant its author wrote — the #8199 class
/// of defect is precisely a frontmatter key silently dropped on the way through,
/// leaving an agent with a grant nobody chose. Comparing against the card's OWN
/// frontmatter rather than a transcribed list is what makes an edit to either
/// side fail here.
/// What: for `research`, `documentation`, `ticketing` and `version-control`:
/// resolves each, asserts a non-empty prompt, asserts `cfg.agent.role` equals
/// the card's `role:` line, and asserts `cfg.tools.allowed` equals the card's
/// declared grant: `tcode_tools:` when present, else its Claude Code `tools:`
/// line translated as the roster translates it (#12707); `research` none (#2958).
/// Test: this test.
#[test]
fn supporting_agents_resolve_with_their_declared_tool_grant() {
    for name in ["research", "documentation", "ticketing", "version-control"] {
        let card = &card_source(name);
        let cfg = resolve_embedded(name);

        assert!(
            !cfg.system_prompt.content.trim().is_empty(),
            "'{name}' resolves to an empty prompt"
        );
        assert_eq!(
            cfg.agent.role,
            frontmatter_value(card, "role"),
            "'{name}' must arrive carrying the role its card declares"
        );
        // See #2958: research keeps every tool (`research_remains_unrestricted`).
        let declared = if name == "research" {
            None
        } else {
            declared_tool_grant(card)
        };
        assert_eq!(
            cfg.tools.and_then(|t| t.allowed),
            declared,
            "'{name}' projects a tool grant its card did not declare (#8199)"
        );
    }
}

/// #8390 acceptance 4: trusty-code keeps no asset tree of its own. Its agents
/// and skills moved to `content/` with history (#9013), so a Markdown, TOML or
/// JSON file reappearing under `src/` is a second roster.
/// Test: this test.
#[test]
fn the_crate_source_tree_holds_no_asset_files() {
    fn walk(dir: &std::path::Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).expect("read src") {
            let path = entry.expect("entry").path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.') {
                continue;
            }
            if path.is_dir() {
                walk(&path, out);
            } else if !name.ends_with(".rs") {
                out.push(path.display().to_string());
            }
        }
    }
    let src = trusty_common::test_harness::test_repo_root()
        .expect("the running checkout's workspace root")
        .join("crates/trusty-code/src");
    let mut strays = Vec::new();
    walk(&src, &mut strays);
    assert!(
        strays.is_empty(),
        "assets belong in content/ (ADR-0064, #8390), found: {strays:?}"
    );
}
