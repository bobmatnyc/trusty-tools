//! Built-in default agents & skills for trusty-code (#2895), read from
//! instructional content at runtime since #9013.
//!
//! Why: A fresh project has no `.claude/agents/` or `.claude/skills/` yet, so
//! `tcode` would otherwise start with zero agents and zero skills. These tables
//! name the defaults; their texts live in the content tree (ADR-0064) and
//! [`content`] reads them through the shared resolver. Disk agents in
//! `.claude/agents/` override a default of the same name; disk skills add to the
//! default catalog (#12707). No content means no defaults, under one error
//! naming `tm content update` / `tm content install --from`.
//! What: [`DEFAULT_AGENTS`] — the dispatchable roster. Since #12707 (tcode
//! parity P1) it is every trusty-mpm roster agent in `content/agents/` (39,
//! composed through their `extends:` chain against [`shared_tm_agent_files`],
//! so each body is the shared file's body) plus tcode's 3 own `Direct` agents
//! (`pm`, `qa-agent`, `code-reviewer`). The tcode forks and the tcode-native
//! `engineer`/`ticketing`/`version-control`/`local-ops`/`documentation` bodies
//! are gone: one body per agent, the one trusty-mpm runs. A composed roster
//! agent takes the grant its own Claude Code `tools:` line declares,
//! translated by `agents::claude_tools::apply_roster_tools_grant`: `qa` and
//! `code-critic` can run `bash`, `code-critic` cannot write.
//! `pm` also carries trusty-mpm's PM card, appended by
//! [`content::direct_agent_from`].
//! [`DEFAULT_SKILL_NAMES`] — tcode's own skill catalog under
//! `content/instructions/trusty-code/skills/`; [`MPM_SKILL_NAMES`] — the
//! trusty-mpm skills the shared bodies invoke by name, read from
//! `content/skills/<name>.md` (#12707).
//!
//! The 10 files under `content/agents/trusty-code/` this binary no longer reads
//! (5 forks, 5 tcode-native bodies) stay until a tcode release that reads only
//! the shared bodies has shipped: an installed older tcode reads the same
//! content and fails closed without them. `scripts/check_agent_assets.sh`
//! still guards that directory. The `research` fork's one difference that
//! still matters, its Bedrock Ergo model (#12714), is
//! [`ROSTER_MODEL_OVERRIDES`], which also moves `engineer` to Ergo (#12707).
//!
//! Test: `assets::tests::*`, `assets::parity_tests::*` (#12707: the roster,
//! byte-equal bodies, the PM card and the skill catalog).
//!
//! [`DEFAULT_AGENTS`]: crate::assets::DEFAULT_AGENTS
//! [`shared_tm_agent_files`]: crate::assets::shared_tm_agent_files
//! [`content`]: crate::assets::content
//! [`content::direct_agent_from`]: crate::assets::content::direct_agent_from
//! [`DEFAULT_SKILL_NAMES`]: crate::assets::DEFAULT_SKILL_NAMES
//! [`MPM_SKILL_NAMES`]: crate::assets::MPM_SKILL_NAMES
//! [`ROSTER_MODEL_OVERRIDES`]: crate::assets::ROSTER_MODEL_OVERRIDES

/// One built-in default agent: either self-contained (tcode's own 3
/// defaults, no `extends:` chain) or a roster agent whose `extends:` chain is
/// resolved at load time against the tm agent catalog (Slice E3, #2958).
///
/// Why: `agents::mod`'s embedded-fallback needs a single ordered table
/// ([`DEFAULT_AGENTS`]) covering both projection strategies tcode's embedded
/// agents need: tcode's own 3 defaults are flat `.md` strings with no
/// inheritance (projected via `agents::md_loader::project_embedded_md`); the
/// 39 tm roster agents inherit from `BASE-*` templates and must be composed
/// in-memory (`agents::md_loader::project_embedded_md_with_extends`) before
/// projection. One enum keeps both variants in the same ordered slice rather
/// than two parallel tables that could silently drift out of sync in count
/// or ordering.
/// What: both variants carry only the dispatch name (#9013). A
/// [`EmbeddedAgent::Direct`] body is `content/agents/trusty-code/<name>.md`,
/// read by [`content::AgentSources`]; a [`EmbeddedAgent::Composed`] body is
/// composed from the catalog [`content::AgentSources::catalog`] holds.
/// [`EmbeddedAgent::name`] reads the name back out of either variant.
/// Test: `assets::tests::default_agents_parse_and_names_match`.
#[derive(Debug, Clone, Copy)]
pub enum EmbeddedAgent {
    /// A self-contained agent, no `extends:` chain; its `.md` is read from
    /// content (#9013) and projected via `agents::md_loader::project_embedded_md`.
    Direct {
        /// Dispatch key, matching the frontmatter `name:` inside the `.md`
        /// and its file stem.
        name: &'static str,
    },
    /// A roster agent resolved via `agents::md_loader::project_embedded_md_with_extends`
    /// against the tm agent catalog at load time.
    Composed {
        /// Dispatch key, and the lookup key into the catalog (after its own
        /// case-folding).
        name: &'static str,
    },
}

impl EmbeddedAgent {
    /// The dispatch key, regardless of variant.
    ///
    /// Why: callers (the embedded-fallback loader, tests) usually only need
    /// the name and would otherwise have to `match` on the variant just to
    /// read one shared field.
    /// What: returns `name` from either `Direct` or `Composed`.
    /// Test: `assets::tests::default_agents_parse_and_names_match`.
    pub fn name(&self) -> &'static str {
        match self {
            EmbeddedAgent::Direct { name } => name,
            EmbeddedAgent::Composed { name } => name,
        }
    }
}

/// Opening marker of `pm.md`'s contiguous agent-routing block (#8287).
///
/// Why: DOC-75 §4b row 3 ([#8293](https://github.com/bobmatnyc/trusty-tools/issues/8293))
/// will lift the routing table out of this crate into one shared source neither
/// product crate owns, behind a drift check. A marked, contiguous block is what
/// makes that a move rather than a rewrite, and it is also the span the routing
/// tests parse — so the lift boundary and the test boundary can never disagree.
/// What: the exact Markdown-comment line opening the block. Matched literally,
/// with no trailing prose on the marker line, so [`pm_routing_block`] needs no
/// line-scanning heuristic.
/// Test: `assets::tests::pm_routing_block_names_only_delegable_roster_agents`.
pub const PM_ROUTING_BLOCK_BEGIN: &str = "<!-- pm-routing-table:begin -->";

/// Closing marker of `pm.md`'s routing block.
///
/// Why/What/Test: as [`PM_ROUTING_BLOCK_BEGIN`].
pub const PM_ROUTING_BLOCK_END: &str = "<!-- pm-routing-table:end -->";

/// The delegation targets a delegate-mode coding task passes through, in order
/// (#8287).
///
/// Why: DOC-75 §1's delegate run is "research, then engineer, then qa" — the
/// ORDER is the behaviour, not just the membership, so it is declared here
/// rather than re-read from the card's prose by each test. `qa-agent` because
/// DOC-75 §6 requires real test output in the transcript; #12707 gave the
/// shared `qa` `bash` too, but the routing order is unchanged.
/// What: three roster names, each an [`EmbeddedAgent`] entry in
/// [`DEFAULT_AGENTS`], in the order the card's routing block must name them.
/// Test: `assets::tests::pm_routing_block_names_only_delegable_roster_agents`.
pub const PM_ROUTING_ORDER: &[&str] = &["research", "engineer", "qa-agent"];

/// `pm.md`'s size before #8287 added the routing block, in bytes.
///
/// Why: DOC-75 §4b caps tcode's resident PM prompt at 2x its 2026-09-19 size —
/// token budget is a first-class axis for tcode. A hardcoded baseline is what
/// lets a test enforce that cap; deriving it from `PM_MD.len()` would make the
/// assertion vacuous.
/// What: `wc -c` of `crates/trusty-code/src/assets/agents/pm.md` at commit
/// `3473119`, the tip of `main` when #8287 landed.
/// Test: `assets::tests::pm_card_stays_within_the_doc_75_size_cap`.
pub const PM_CARD_BASELINE_BYTES: usize = 2863;

/// The routing block's inner text, or `None` when the markers are absent.
///
/// Why: two callers need the same span — the routing tests, and
/// [#8293](https://github.com/bobmatnyc/trusty-tools/issues/8293)'s shared-source
/// lift, which has to read the block out of whichever card it is migrating.
/// Returning `None` rather than the whole prompt is deliberate: a card that
/// lost its markers must fail the routing test, not silently pass by matching
/// agent names elsewhere in the body.
/// What: the text between [`PM_ROUTING_BLOCK_BEGIN`] and
/// [`PM_ROUTING_BLOCK_END`], exclusive of both markers, trimmed. `None` when
/// either marker is missing or they appear out of order.
/// Test: `assets::tests::pm_routing_block_names_only_delegable_roster_agents`,
/// `prompt::tests::delegate_mode_prompt_carries_the_routing_table`.
pub fn pm_routing_block(card: &str) -> Option<&str> {
    let after_begin = card.split_once(PM_ROUTING_BLOCK_BEGIN)?.1;
    Some(after_begin.split_once(PM_ROUTING_BLOCK_END)?.0.trim())
}

/// trusty-mpm's 39 dispatchable roster agents: every `content/agents/*.md`
/// that is not a `BASE-*` template (#12707, tcode parity A1).
///
/// Why: tcode's roster must be trusty-mpm's roster, so a brief written for one
/// harness names agents the other has. One list feeds both
/// [`DEFAULT_AGENTS`]'s composed half and [`shared_tm_agent_files`].
/// What: names, sorted. Each composes through its `extends:` chain.
/// Test: `assets::parity_tests::roster_names_every_shared_agent_file`.
pub const MPM_ROSTER_AGENTS: &[&str] = &[
    "api-qa",
    "code-analyzer",
    "code-critic",
    "dart-engineer",
    "data-designer",
    "data-engineer",
    "documentation",
    "dotnet-engineer",
    "elixir-engineer",
    "engineer",
    "gcp-ops",
    "golang-engineer",
    "java-engineer",
    "javascript-engineer",
    "local-ops",
    "memory-manager",
    "mpm-agent-manager",
    "mpm-skills-manager",
    "nextjs-engineer",
    "phoenix-engineer",
    "php-engineer",
    "prompt-engineer",
    "python-engineer",
    "qa",
    "react-engineer",
    "refactoring-engineer",
    "research",
    "ruby-engineer",
    "rust-engineer",
    "secrets-manager",
    "security",
    "svelte-engineer",
    "tauri-engineer",
    "ticketing",
    "typescript-engineer",
    "vercel-ops",
    "version-control",
    "web-qa",
    "web-ui-engineer",
];

/// The dispatchable default roster: tcode's 3 own `Direct` agents, then the
/// 39 [`MPM_ROSTER_AGENTS`], composed (#12707).
///
/// Why: gives `agents::load_all_agents`'s embedded-fallback branch and
/// `agents.list` one ordered table. `pm` is the default agent of
/// `task::protocol::task_run` (#3437). The 5 `BASE-*` templates are never
/// entries: they are extends-sources only.
/// What: `pm` (orchestrator; its card carries trusty-mpm's PM card, see
/// [`content::direct_agent_from`]), `qa-agent` (verification with `bash`, the
/// PM routing table's test runner) and `code-reviewer` (read-only review),
/// then every roster agent as [`EmbeddedAgent::Composed`], alphabetical.
/// Test: `assets::tests::default_agents_parse_and_names_match`,
/// `assets::tests::base_templates_are_never_dispatchable`,
/// `assets::parity_tests::roster_names_every_shared_agent_file`.
pub const DEFAULT_AGENTS: &[EmbeddedAgent] = &{
    const DIRECT: [&str; 3] = ["pm", "qa-agent", "code-reviewer"];
    let mut out = [EmbeddedAgent::Direct { name: "" }; DIRECT.len() + MPM_ROSTER_AGENTS.len()];
    let mut i = 0;
    while i < DIRECT.len() {
        out[i] = EmbeddedAgent::Direct { name: DIRECT[i] };
        i += 1;
    }
    let mut j = 0;
    while j < MPM_ROSTER_AGENTS.len() {
        // #12707: every shared roster agent, composed from its shared body.
        out[DIRECT.len() + j] = EmbeddedAgent::Composed {
            name: MPM_ROSTER_AGENTS[j],
        };
        j += 1;
    }
    out
};

/// The 5 `BASE-*` extends-template names — composition bases only, never
/// meant to be dispatched directly (issue #3465 follow-up).
///
/// Why: single source of truth for "is this name a composition base"
/// (`agents::protocol::is_base_agent`, `assets::tests::
/// base_templates_are_never_dispatchable`). Matched case-insensitively against
/// a lowercased candidate — the file is `BASE-QA.md`, the `extends:` value
/// `base-qa`.
/// Test: `assets::tests::base_templates_are_never_dispatchable`,
/// `agents::protocol::tests::list_excludes_base_agents_but_resolve_agent_still_finds_them`.
pub const BASE_AGENT_NAMES: &[&str] = &[
    "base-agent",
    "base-engineer",
    "base-ops",
    "base-qa",
    "base-research",
];

/// The 5 `BASE-*` template files the roster's `extends:` chains resolve to.
const BASE_AGENT_FILES: &[&str] = &[
    "BASE-AGENT.md",
    "BASE-ENGINEER.md",
    "BASE-OPS.md",
    "BASE-QA.md",
    "BASE-RESEARCH.md",
];

/// The 44 shared agent files tcode composes from: the 5 `BASE-*` templates
/// plus one `<name>.md` per [`MPM_ROSTER_AGENTS`] entry (#9011, #12707).
///
/// Why: these texts are instructional content (ADR-0064), read at runtime from
/// the same source trusty-mpm reads. Keyed by file name, which
/// `InMemorySources::insert` lowercases and strips, so `extends: base-qa`
/// resolves with no extra work.
/// What: file names, derived from the two lists so they cannot disagree.
/// Test: `assets::tests::embedded_tm_agent_sources_has_44_entries_and_unique_keys`.
pub fn shared_tm_agent_files() -> Vec<String> {
    BASE_AGENT_FILES
        .iter()
        .map(|f| (*f).to_owned())
        .chain(MPM_ROSTER_AGENTS.iter().map(|n| format!("{n}.md")))
        .collect()
}

/// Roster agents whose tcode model differs from the shared card's, as
/// `(name, model)` (#12714, #12707).
///
/// Why: tcode's `research` (#12714) and `engineer` (#12707) roles run on
/// Amazon Ergo on Bedrock. Bedrock routes only the full model id, so a short
/// alias would not reach Ergo. #12707 retired the tcode forks that carried
/// model lines, so the model is set here and the body stays the shared body.
/// What: [`content::catalog_from`] rewrites each named card's `model:` line.
/// Test: `assets::tests::research_selects_bedrock_ergo`,
/// `assets::tests::engineer_selects_bedrock_ergo`,
/// `assets::tests::qa_keeps_its_declared_model`.
pub const ROSTER_MODEL_OVERRIDES: &[(&str, &str)] = &[
    ("research", "bedrock/us.amazon.ergo-1.0"),
    // #12707: tcode's engineer role runs on Bedrock Ergo.
    ("engineer", "bedrock/us.amazon.ergo-1.0"),
];

/// [`content::AgentSources::catalog`] over the content resolved for this
/// process: the trusty-tools checkout above the cwd, else the installed
/// content bundle. Every failure names `tm content update` or
/// `tm content install --from`.
pub fn load_tm_agent_sources()
-> Result<Vec<(String, String)>, trusty_agents_common::agent_content::AgentContentError> {
    content::catalog_from(&content::resolve_for_process()?)
}

/// tcode's default skill catalog, by name (#9013: the texts live in
/// `content/instructions/trusty-code/skills/<name>/SKILL.md`).
///
/// Why: gives `skills::discover_skill_metadata`'s fallback branch a fixed,
/// ordered list of the skills content must supply when the disk
/// `.claude/skills/` directory is empty or absent; a listed skill the content
/// lacks is an error, never a shorter catalog.
/// What: 28 names, sorted; [`content::default_skills_from`] reads them.
/// Test: `assets::tests::default_skills_names_are_unique`.
pub const DEFAULT_SKILL_NAMES: &[&str] = &[
    "api-design-patterns",
    "api-documentation",
    "artifacts-builder",
    "brainstorming",
    "code-production-process",
    "code-review-standards",
    "condition-based-waiting",
    "contract-driven-testing",
    "database-migration",
    "documentation-style",
    "env-manager",
    "git-workflow",
    "internal-comms",
    "json-data-handling",
    "model-context-builder",
    "requesting-code-review",
    "root-cause-tracing",
    "security-scanning",
    "software-patterns",
    "systematic-debugging",
    "test-driven-development",
    "test-quality-inspector",
    "testing-anti-patterns",
    "verification-before-completion",
    "web-performance-optimization",
    "webapp-testing",
    "writing-plans",
    "xlsx",
];

/// trusty-mpm skills the shared agent bodies and the PM card invoke by name
/// (`Skill(skill="<name>")`), read from `content/skills/<name>.md` (#12707,
/// tcode parity S1 and S3).
///
/// Why: since #12707 tcode runs trusty-mpm's agent bodies and PM card, which
/// load these skills by name; a name missing from the catalog is a
/// `use_skill` call that fails. Read from the one file trusty-mpm deploys, not
/// copied.
/// What: names, sorted. `git-workflow` is in [`DEFAULT_SKILL_NAMES`] already
/// and is not repeated. A skill a project ships on disk (`cargo-publish` in
/// trusty-tools) is not listed: the disk catalog adds it.
/// Test: `assets::parity_tests::every_skill_a_shared_body_invokes_resolves`,
/// `assets::parity_tests::skill_catalog_carries_the_mpm_workflow_skills`.
pub const MPM_SKILL_NAMES: &[&str] = &[
    // #14830: the `code-reviewer` card loads it for a Rust review.
    "rust-review",
    "tm-capabilities",
    "tm-circuit-breaker",
    "tm-cli-operations",
    "tm-delegation-patterns",
    // #14047: the PM card's Design-First section loads it.
    "tm-epic",
    "tm-git-file-tracking",
    // #12707: the shared bodies load it as `Skill(skill="tm-prose-style")`.
    "tm-prose-style",
    "tm-session-management",
    "tm-ticketing",
    "tm-tool-usage-guide",
    "tm-verification-protocols",
    "tm-workflow",
];

pub mod content;

// -- Tests --------------------------------------------------------------------
// Split into `tests.rs` (not inlined) to keep this include-table file thin;
// see `tests.rs` module docs.

#[cfg(test)]
mod tests;

#[cfg(test)]
mod parity_tests;

// #14830: the shared rust-review skill reaches tcode by use_skill and pointer.
#[cfg(test)]
mod rust_review_tests;
