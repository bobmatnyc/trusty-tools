//! trusty-code's own instructional content, read at runtime (ADR-0064, #9013).
//!
//! Why: ADR-0064 makes agents and skills runtime-only content. A published
//! crate cannot `include_str!` a file outside its own directory, and a content
//! fix must not need a crate release. So tcode's own agents and skill catalog
//! live in the root `content/` tree and are read through the same resolver
//! trusty-mpm uses: a trusty-tools checkout above the cwd, else the
//! sha256-pinned bundle `tm content update` installed.
//! What: [`resolve_for_process`] picks the source. [`catalog_from`] builds the
//! tm agent catalog (the shared roster), [`AgentSources`] adds tcode's 3
//! `Direct` agents (`pm` with trusty-mpm's PM card appended, #12707), and
//! [`default_skills_from`] / [`default_skill_from`] read the default skill
//! catalog plus the trusty-mpm skills the shared bodies invoke. Every absent or
//! empty file is an [`AgentContentError`] naming the remedy; nothing here
//! answers with a partial set.
//! Test: `assets::content::tests::absent_own_agent_fails_closed_naming_the_file`,
//! `assets::content::tests::absent_default_skill_fails_closed_naming_the_file`,
//! `no_content_run_task_fails_closed_naming_the_remedy` (`tests/no_content_e2e.rs`).
//!
//! # Spec References
//! - ADR-0064 decision 5: `docs/adr/0064-instructional-content-tracked-separately-from-code.md`

use trusty_agents_common::agent_content::{
    AgentContentError, AgentRoster, ContentError, DevOverride, ResolvedContent, describe_source,
    resolve_content,
};

use super::{
    DEFAULT_AGENTS, DEFAULT_SKILL_NAMES, EmbeddedAgent, MPM_SKILL_NAMES, ROSTER_MODEL_OVERRIDES,
    shared_tm_agent_files,
};

/// Bundle directory of tcode's own agents: the 3 `Direct` defaults (#12707).
/// Nested under `agents/`, so the shared roster (`AgentRoster`, top-level
/// files only) never lists them.
pub const TCODE_AGENTS_DIR: &str = "agents/trusty-code";

/// Bundle directory of tcode's default skill catalog, one `<name>/SKILL.md`
/// each. Under `instructions/`, beside the Architect's own skills, so
/// trusty-mpm's `skills/` deploy never ships them.
pub const TCODE_SKILLS_DIR: &str = "instructions/trusty-code/skills";

/// Resolves instructional content for this process.
///
/// What: the trusty-tools checkout above the cwd (ADR-0064 dev override),
/// else the installed bundle; never fetches.
pub fn resolve_for_process() -> Result<ResolvedContent, AgentContentError> {
    let dev = std::env::current_dir().map_or(DevOverride::Off, DevOverride::DetectFrom);
    resolve_content(dev)
}

/// Reads the file at bundle path `path`, which must exist and hold text.
///
/// Why: an absent or empty default must fail the load, naming the file, so a
/// content release that lacks it is never served as "no such agent".
/// What: `Missing` for an absent file, `Invalid` for an empty one, the
/// resolver's own error otherwise.
/// Test: `assets::content::tests::absent_own_agent_fails_closed_naming_the_file`.
pub fn require_file(content: &ResolvedContent, path: &str) -> Result<String, AgentContentError> {
    let origin = || describe_source(content.source());
    match content.read_to_string(path) {
        Ok(body) if body.trim().is_empty() => Err(AgentContentError::Invalid {
            origin: origin(),
            path: path.to_owned(),
            reason: "the file is empty".to_owned(),
        }),
        Ok(body) => Ok(body),
        Err(ContentError::NotFound { .. }) => Err(AgentContentError::Missing {
            origin: origin(),
            path: path.to_owned(),
        }),
        Err(e) => Err(e.into()),
    }
}

/// The bundle path of tcode's own agent file `file` (`pm.md`).
pub fn own_agent_path(file: &str) -> String {
    format!("{TCODE_AGENTS_DIR}/{file}")
}

/// The tm agent catalog the extends-composer resolves against: every
/// [`shared_tm_agent_files`] entry from the shared roster (44 entries).
///
/// Why: `agents::md_loader` and the roster deploy need one batch of
/// `(file name, markdown)` pairs. #12707: no tcode fork shadows a shared
/// file any more, so each roster agent composes from the body trusty-mpm runs.
/// What: any absent file is an error, so a partial catalog never composes.
/// A [`ROSTER_MODEL_OVERRIDES`] agent's front matter gets tcode's model
/// (#12714); its body is the shared body, unchanged.
/// Test: `assets::tests::embedded_tm_agent_sources_has_44_entries_and_unique_keys`,
/// `assets::tests::research_selects_bedrock_ergo`,
/// `assets::tests::engineer_selects_bedrock_ergo`.
pub fn catalog_from(content: &ResolvedContent) -> Result<Vec<(String, String)>, AgentContentError> {
    let roster = AgentRoster::load(content)?;
    shared_tm_agent_files()
        .into_iter()
        .map(|file| {
            let mut md = roster.require(&file)?.to_owned();
            let stem = file.trim_end_matches(".md");
            // #12714, #12707: an overridden agent's model line changes, its body does not.
            if let Some((_, model)) = ROSTER_MODEL_OVERRIDES.iter().find(|(n, _)| *n == stem) {
                md = with_model(&md, model).map_err(|reason| AgentContentError::Invalid {
                    origin: describe_source(content.source()),
                    path: format!("agents/{file}"),
                    reason,
                })?;
            }
            Ok((file, md))
        })
        .collect()
}

/// `md` with its front matter's `model:` line set to `model` (#12714).
///
/// Why: the model override must reach every path the catalog feeds, the
/// embedded roster and the deployed roster, without forking the body.
/// What: replaces the first unindented `model:` line inside the leading
/// `---` block, or inserts one before its closing fence; every other byte is
/// kept. `Err` when `md` has no closed front matter.
/// Test: `assets::content::tests::model_override_replaces_or_inserts_the_model_line`,
/// `assets::content::tests::model_override_refuses_a_card_without_front_matter`.
pub(crate) fn with_model(md: &str, model: &str) -> Result<String, String> {
    let mut lines = md.split_inclusive('\n');
    let Some(first) = lines.next().filter(|l| l.trim() == "---") else {
        return Err("no front matter to carry the model override".to_owned());
    };
    let mut out = String::with_capacity(md.len() + model.len());
    out.push_str(first);
    let mut set = false;
    let mut closed = false;
    for line in lines {
        if !closed && line.trim() == "---" {
            if !set {
                out.push_str(&format!("model: {model}\n"));
                set = true;
            }
            closed = true;
        } else if !closed && !set && line.starts_with("model:") {
            out.push_str(&format!("model: {model}\n"));
            set = true;
            continue;
        }
        out.push_str(line);
    }
    if !closed {
        return Err("unterminated front matter".to_owned());
    }
    Ok(out)
}

/// The `.md` of the [`EmbeddedAgent::Direct`] agent `name`, or `Ok(None)` when
/// `name` is not one.
///
/// Why: a single-agent resolution reads one file, not the whole roster.
/// Test: `assets::content::tests::absent_own_agent_fails_closed_naming_the_file`.
pub fn direct_agent_from(
    content: &ResolvedContent,
    name: &str,
) -> Result<Option<String>, AgentContentError> {
    if !is_direct(name) {
        return Ok(None);
    }
    direct_body_from(content, name).map(Some)
}

/// [`direct_agent_from`] over the content resolved for this process.
pub fn load_direct_agent(name: &str) -> Result<Option<String>, AgentContentError> {
    if !is_direct(name) {
        return Ok(None);
    }
    direct_agent_from(&resolve_for_process()?, name)
}

/// Whether `name` is an [`EmbeddedAgent::Direct`] entry of [`DEFAULT_AGENTS`].
pub fn is_direct(name: &str) -> bool {
    DEFAULT_AGENTS
        .iter()
        .any(|a| matches!(a, EmbeddedAgent::Direct { name: n } if *n == name))
}

/// The `Direct` agent whose card carries trusty-mpm's PM card (#12707).
pub const PM_AGENT_NAME: &str = "pm";

/// The line opening trusty-mpm's PM card inside `pm`'s prompt (#12707).
///
/// Why: the card is Claude Code text (`Agent(...)`, `Skill(...)`) appended to
/// tcode's own card; a test of tcode's own card reads only the text before
/// this marker. P6 maps the Claude Code vocabulary and may retire it.
/// Test: `assets::parity_tests::pm_card_carries_the_mpm_circuit_breakers`.
pub const MPM_PM_CARD_BEGIN: &str = "<!-- mpm-pm-card:begin -->";

/// The note between [`MPM_PM_CARD_BEGIN`] and the card: how tcode spells the
/// Claude Code calls the card names. P6 replaces this mapping (#12707).
pub const MPM_PM_CARD_PREAMBLE: &str = "trusty-mpm's PM card follows. It is written for \
Claude Code: where it dispatches an agent, call `delegate_to_agent`; where it loads a skill \
by name, call `use_skill` with that name. Where it and the rules above disagree, the rules \
above win.";

/// The PM instruction manifest trusty-mpm composes its PM prompt from.
pub const PM_PACKAGE_PATH: &str = "instructions/pm-instruction-package.json";

/// trusty-mpm's default output style, the file `tm` deploys as
/// `~/.claude/output-styles/trusty-mpm.md` (#12707, parity AC14).
pub const MPM_OUTPUT_STYLE_PATH: &str = "instructions/output-styles/trusty-mpm.md";

/// The line opening trusty-mpm's output style inside `pm`'s prompt (#12707).
pub const MPM_OUTPUT_STYLE_BEGIN: &str = "<!-- mpm-output-style:begin -->";

/// The body of the `Direct` agent `name`: its own file, and for `pm` that
/// file followed by [`MPM_PM_CARD_BEGIN`], [`MPM_PM_CARD_PREAMBLE`],
/// [`mpm_pm_card_from`], [`MPM_OUTPUT_STYLE_BEGIN`] and
/// [`mpm_output_style_from`].
fn direct_body_from(content: &ResolvedContent, name: &str) -> Result<String, AgentContentError> {
    let own = require_file(content, &own_agent_path(&format!("{name}.md")))?;
    if name != PM_AGENT_NAME {
        return Ok(own);
    }
    // #12707 (parity A4): the PM runs trusty-mpm's PM card, read from content.
    let card = mpm_pm_card_from(content)?;
    // #12707 (parity AC14): and trusty-mpm's output style, after the card.
    let style = mpm_output_style_from(content)?;
    Ok(format!(
        "{}\n\n{MPM_PM_CARD_BEGIN}\n{MPM_PM_CARD_PREAMBLE}\n\n{card}\n\n\
         {MPM_OUTPUT_STYLE_BEGIN}\n{style}\n",
        own.trim_end()
    ))
}

/// The body of trusty-mpm's output style, read from [`MPM_OUTPUT_STYLE_PATH`]
/// (#12707, parity AC14).
///
/// Why: a trusty-mpm PM session runs with this style in its system prompt;
/// tcode's PM must too. Reading the content file `tm` deploys keeps one
/// source; ADR-0064 rules out `include_str!` of a file outside the crate.
/// What: the file without its frontmatter, trimmed, as Claude Code injects
/// it. An absent or empty file is an error, and so is an opening `---` fence
/// with no closing one (#12707), which would put the frontmatter keys in the
/// prompt.
/// Test: `assets::parity_tests::pm_prompt_carries_the_mpm_output_style_once`,
/// `assets::content::tests::unterminated_output_style_frontmatter_fails_closed`.
pub fn mpm_output_style_from(content: &ResolvedContent) -> Result<String, AgentContentError> {
    let raw = require_file(content, MPM_OUTPUT_STYLE_PATH)?;
    let body = crate::skills::frontmatter::strip_frontmatter(&raw);
    // #12707: `strip_frontmatter` answers the whole input for an unterminated
    // fence; its other callers rely on that, so the check lives here.
    if raw.trim_start().starts_with("---") && body.len() == raw.len() {
        return Err(AgentContentError::Invalid {
            origin: describe_source(content.source()),
            path: MPM_OUTPUT_STYLE_PATH.to_owned(),
            reason: "the frontmatter has no closing `---` fence".to_owned(),
        });
    }
    Ok(body.trim().to_owned())
}

/// trusty-mpm's PM card, composed from [`PM_PACKAGE_PATH`] (#12707, parity A4).
///
/// Why: tcode's PM must hold the rules trusty-mpm's PM holds (circuit
/// breakers, QA gate, delegation rules). Reading the manifest trusty-mpm
/// composes from keeps one source; the composer itself lives in trusty-mpm,
/// which tcode does not depend on, so this is the subset tcode can build.
/// What: every `text` and `file` block in manifest order, each trimmed and
/// joined by its `join_before` (`rule` = `\n\n---\n\n`, else `\n\n`), the
/// first block with no join. `generated` blocks (agent roster, stack profile,
/// project addendum) are skipped: tcode lists its roster itself. A manifest
/// that does not parse, or a block naming an absent file, is an error.
/// Test: `assets::parity_tests::pm_card_carries_the_mpm_circuit_breakers`,
/// `assets::parity_tests::pm_card_holds_every_authored_section_file`.
pub fn mpm_pm_card_from(content: &ResolvedContent) -> Result<String, AgentContentError> {
    let invalid = |reason: String| AgentContentError::Invalid {
        origin: describe_source(content.source()),
        path: PM_PACKAGE_PATH.to_owned(),
        reason,
    };
    let manifest: serde_json::Value =
        serde_json::from_str(&require_file(content, PM_PACKAGE_PATH)?)
            .map_err(|e| invalid(e.to_string()))?;
    let blocks = manifest["blocks"]
        .as_array()
        .ok_or_else(|| invalid("no `blocks` array".to_owned()))?;
    let mut card = String::new();
    for block in blocks {
        let body = &block["body"];
        let text = match body["kind"].as_str() {
            Some("text") => body["text"].as_str().map(str::to_owned),
            Some("file") => match body["path"].as_str() {
                Some(path) => Some(require_file(content, &format!("instructions/{path}"))?),
                None => None,
            },
            Some("generated") => continue,
            _ => None,
        }
        .ok_or_else(|| invalid(format!("unreadable block body: {body}")))?;
        if !card.is_empty() {
            card.push_str(match block["join_before"].as_str() {
                Some("rule") => "\n\n---\n\n",
                _ => "\n\n",
            });
        }
        card.push_str(text.trim());
    }
    Ok(card)
}

/// Every text the built-in roster needs, read from one resolved source.
///
/// Why: a batch caller (the fallback loader, the roster deploy) resolves
/// content once and fails as a whole when any file is absent.
/// What: the [`catalog_from`] catalog plus one body per
/// [`EmbeddedAgent::Direct`], in [`DEFAULT_AGENTS`] order.
/// Test: `assets::tests::default_agents_parse_and_names_match`.
#[derive(Debug, Clone)]
pub struct AgentSources {
    catalog: Vec<(String, String)>,
    direct: Vec<(&'static str, String)>,
}

impl AgentSources {
    /// Reads every roster text from `content`.
    ///
    /// # Errors
    /// The first absent, empty or unreadable file, as an [`AgentContentError`].
    pub fn from_content(content: &ResolvedContent) -> Result<Self, AgentContentError> {
        let catalog = catalog_from(content)?;
        let mut direct = Vec::new();
        for agent in DEFAULT_AGENTS {
            if let EmbeddedAgent::Direct { name } = agent {
                direct.push((*name, direct_body_from(content, name)?));
            }
        }
        Ok(Self { catalog, direct })
    }

    /// [`AgentSources::from_content`] over [`resolve_for_process`].
    pub fn load() -> Result<Self, AgentContentError> {
        Self::from_content(&resolve_for_process()?)
    }

    /// The tm agent catalog (see [`catalog_from`]).
    pub fn catalog(&self) -> &[(String, String)] {
        &self.catalog
    }

    /// The `.md` of the `Direct` agent `name`, if it is one.
    pub fn direct(&self, name: &str) -> Option<&str> {
        self.direct
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, md)| md.as_str())
    }

    /// Every `(name, md)` `Direct` pair, in [`DEFAULT_AGENTS`] order.
    pub fn directs(&self) -> impl Iterator<Item = (&'static str, &str)> + '_ {
        self.direct.iter().map(|(n, md)| (*n, md.as_str()))
    }
}

/// One default skill: its catalog name and raw `SKILL.md` source.
///
/// What: `name` is a [`DEFAULT_SKILL_NAMES`] or [`MPM_SKILL_NAMES`] entry;
/// `skill_md` is the file text (frontmatter fence + Markdown body).
#[derive(Debug, Clone)]
pub struct DefaultSkill {
    /// Catalog name, matching the frontmatter `name:` inside `skill_md`.
    pub name: &'static str,
    /// Raw `SKILL.md` source.
    pub skill_md: String,
}

/// Bundle directory of trusty-mpm's skills, one `<name>.md` entry point each.
pub const MPM_SKILLS_DIR: &str = "skills";

/// The bundle path of default skill `name`'s `SKILL.md`: tcode's own tree for
/// a [`DEFAULT_SKILL_NAMES`] entry, else trusty-mpm's `skills/<name>.md`
/// (#12707).
pub fn skill_path(name: &str) -> String {
    if MPM_SKILL_NAMES.contains(&name) {
        return format!("{MPM_SKILLS_DIR}/{name}.md");
    }
    format!("{TCODE_SKILLS_DIR}/{name}/SKILL.md")
}

/// Whether `name` is a built-in skill: tcode's own or a trusty-mpm one.
pub fn is_default_skill(name: &str) -> bool {
    DEFAULT_SKILL_NAMES.contains(&name) || MPM_SKILL_NAMES.contains(&name)
}

/// Every [`DEFAULT_SKILL_NAMES`] skill, then every [`MPM_SKILL_NAMES`] skill
/// (#12707), read from `content`.
///
/// # Errors
/// The first absent, empty or unreadable `SKILL.md`.
/// Test: `assets::tests::default_skills_names_are_unique`,
/// `assets::content::tests::absent_default_skill_fails_closed_naming_the_file`.
pub fn default_skills_from(
    content: &ResolvedContent,
) -> Result<Vec<DefaultSkill>, AgentContentError> {
    DEFAULT_SKILL_NAMES
        .iter()
        .chain(MPM_SKILL_NAMES)
        .map(|name| {
            Ok(DefaultSkill {
                name,
                skill_md: require_file(content, &skill_path(name))?,
            })
        })
        .collect()
}

/// [`default_skills_from`] over [`resolve_for_process`].
pub fn load_default_skills() -> Result<Vec<DefaultSkill>, AgentContentError> {
    default_skills_from(&resolve_for_process()?)
}

/// The `SKILL.md` of default skill `name`, or `Ok(None)` when `name` is not a
/// default skill. Resolves content only for a default name.
pub fn default_skill_from(
    content: &ResolvedContent,
    name: &str,
) -> Result<Option<String>, AgentContentError> {
    if !is_default_skill(name) {
        return Ok(None);
    }
    require_file(content, &skill_path(name)).map(Some)
}

/// [`default_skill_from`] over [`resolve_for_process`].
pub fn load_default_skill(name: &str) -> Result<Option<String>, AgentContentError> {
    if !is_default_skill(name) {
        return Ok(None);
    }
    default_skill_from(&resolve_for_process()?, name)
}

#[cfg(test)]
#[path = "content_tests.rs"]
mod tests;
