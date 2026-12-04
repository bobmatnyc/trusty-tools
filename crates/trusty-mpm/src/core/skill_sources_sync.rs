//! Clone or refresh git skill sources into the user tier (#10184).
//!
//! Why: the session deploy already carries `~/.trusty-mpm/skills/` into every
//! session, so a source only has to land its skills there, owned and recorded.
//! What: [`sync_sources`] runs every configured source in registration order
//! under the user tier's ledger lock: validate, clone or fetch through
//! [`GitBackend`], copy each `<stem>/SKILL.md` directory with a provenance
//! marker, record it in the tier's `.trusty-mpm-skills-manifest.json`, and
//! save the per-source state. [`refresh_at_prep`] is the non-fatal session-prep
//! entry point.
//! Test: `skill_sources_tests.rs`, and
//! `ensure_managed_config_dir_deploys_a_git_sourced_skill` in
//! `managed_config_tests.rs`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::core::paths::FrameworkPaths;
use crate::core::skill_manifest::{SkillManifest, SkillManifestEntry, with_skill_manifest_lock};
use crate::core::skill_sources::{
    PROVENANCE_FILE, Result, SOURCES_DIR, SkillSourceError, SkillSourceSpec, SourceState,
    is_safe_stem, load_sources, load_state, resolve_skills_root, save_state,
};
use crate::provisioner::workspace::{GitBackend, RealGitBackend};

/// Session prep re-attempts a source only after this many minutes.
pub const PREP_REFRESH_MINUTES: i64 = 60;
/// Deepest directory level copied inside one skill.
const MAX_COPY_DEPTH: usize = 8;

/// What one source's sync did this run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceOutcome {
    /// Source name.
    pub name: String,
    /// `false` when the source was not due and was left alone.
    pub attempted: bool,
    /// The error when the attempt failed; nothing was recorded for it.
    pub error: Option<String>,
    /// Skills copied into the user tier.
    pub copied: Vec<String>,
    /// `(skill, winning source)` pairs lost to an earlier-registered source.
    pub shadowed: Vec<(String, String)>,
    /// Skills skipped because an operator-authored skill holds the name.
    pub skipped_operator: Vec<String>,
}

/// Provenance marker contents, written as JSON into each copied skill.
#[derive(Debug, Serialize)]
struct Provenance<'a> {
    source: &'a str,
    url: &'a str,
    git_ref: Option<&'a str>,
    path: Option<&'a str>,
    commit: Option<&'a str>,
    synced_at: String,
}

/// Sync every source configured in `<root>/config.toml` into `user_skills`.
///
/// Why: one engine serves `tm skills sync`, `tm skills source add` and
/// session prep, so the ownership and clash rules cannot drift between them.
/// What: in registration order, a source is attempted when `due_minutes` is
/// `None` or its last attempt is older than that. An attempted source that
/// fails (invalid value, git error, escape) records only `last_attempt` and
/// `last_error`; its earlier skills keep their claim. A skill already claimed
/// by an earlier source is shadowed, never written. A skill whose name an
/// operator-authored skill holds (no provenance marker) is skipped.
/// Test: `sync_copies_skills_and_records_them`,
/// `a_failed_sync_does_not_advance_state`,
/// `an_operator_skill_is_never_overwritten`,
/// `first_registered_source_wins_a_clash`, `sync_via_a_local_bare_repo`.
pub fn sync_sources(
    root: &Path,
    user_skills: &Path,
    git: &dyn GitBackend,
    now: DateTime<Utc>,
    due_minutes: Option<i64>,
) -> Result<Vec<SourceOutcome>> {
    let specs = load_sources(root)?;
    if specs.is_empty() {
        return Ok(Vec::new());
    }
    std::fs::create_dir_all(user_skills)?;
    with_skill_manifest_lock(user_skills, || {
        sync_locked(root, user_skills, git, now, due_minutes, &specs)
    })
}

fn sync_locked(
    root: &Path,
    user_skills: &Path,
    git: &dyn GitBackend,
    now: DateTime<Utc>,
    due_minutes: Option<i64>,
    specs: &[SkillSourceSpec],
) -> Result<Vec<SourceOutcome>> {
    let mut state = load_state(root)?;
    let base = SkillManifest::load(user_skills)?;
    let mut manifest = base.clone();
    let mut claims: HashMap<String, String> = HashMap::new();
    let mut outcomes = Vec::new();
    let stamp = now.to_rfc3339();
    for spec in specs {
        let prior = state.sources.get(&spec.name).cloned().unwrap_or_default();
        let mut outcome = SourceOutcome {
            name: spec.name.clone(),
            ..SourceOutcome::default()
        };
        if !is_due(&prior, now, due_minutes) {
            claim_prior(&mut claims, &prior, &spec.name);
            outcomes.push(outcome);
            continue;
        }
        outcome.attempted = true;
        let entry = state.sources.entry(spec.name.clone()).or_default();
        entry.last_attempt = Some(stamp.clone());
        match fetch_source(root, git, spec) {
            Err(err) => {
                tracing::warn!(source = %spec.name, "skill source sync failed (non-fatal): {err}");
                entry.last_error = Some(err.to_string());
                outcome.error = Some(err.to_string());
                claim_prior(&mut claims, &prior, &spec.name);
            }
            Ok((skills, commit)) => {
                let ctx = Ctx {
                    spec,
                    commit: commit.as_deref(),
                    stamp: &stamp,
                };
                for (stem, src) in skills {
                    if let Some(winner) = claims.get(&stem) {
                        tracing::warn!(skill = %stem, loser = %spec.name, winner = %winner,
                            "skill name clash between sources; the first-registered source wins");
                        outcome.shadowed.push((stem, winner.clone()));
                        continue;
                    }
                    claims.insert(stem.clone(), spec.name.clone());
                    match install_skill(user_skills, &root.join(SOURCES_DIR), &stem, &src, &ctx) {
                        Ok(Some(checksum)) => {
                            manifest.managed.insert(
                                stem.clone(),
                                SkillManifestEntry {
                                    checksum,
                                    deployed_at: stamp.clone(),
                                },
                            );
                            outcome.copied.push(stem);
                        }
                        Ok(None) => {
                            tracing::warn!(skill = %stem, source = %spec.name,
                                "an operator-authored skill holds this name; the sourced copy is skipped");
                            outcome.skipped_operator.push(stem);
                        }
                        Err(err) => tracing::warn!(skill = %stem, source = %spec.name,
                            "could not copy sourced skill (non-fatal): {err}"),
                    }
                }
                *entry = SourceState {
                    url: spec.url.clone(),
                    last_attempt: Some(stamp.clone()),
                    last_success: Some(stamp.clone()),
                    commit,
                    last_error: None,
                    skills: outcome.copied.clone(),
                    shadowed: outcome.shadowed.clone(),
                    skipped_operator: outcome.skipped_operator.clone(),
                };
            }
        }
        outcomes.push(outcome);
    }
    if manifest != base {
        let _ = manifest.save_merging(user_skills, &base)?;
    }
    save_state(root, &state)?;
    Ok(outcomes)
}

fn is_due(prior: &SourceState, now: DateTime<Utc>, due_minutes: Option<i64>) -> bool {
    let Some(minutes) = due_minutes else {
        return true;
    };
    prior
        .last_attempt
        .as_deref()
        .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
        .is_none_or(|t| now.signed_duration_since(t).num_minutes() >= minutes)
}

fn claim_prior(claims: &mut HashMap<String, String>, prior: &SourceState, name: &str) {
    for stem in &prior.skills {
        claims
            .entry(stem.clone())
            .or_insert_with(|| name.to_owned());
    }
}

/// A discovered skill: its stem and its directory inside the clone.
pub type FoundSkill = (String, PathBuf);

/// Clone or refresh one source and list its skills; makes no user-tier write.
///
/// What: validates first, so a refused value never reaches git. An existing
/// clone whose `origin` differs from `url` is re-cloned.
/// Test: `validation_rejects_before_any_git_call`.
fn fetch_source(
    root: &Path,
    git: &dyn GitBackend,
    spec: &SkillSourceSpec,
) -> Result<(Vec<FoundSkill>, Option<String>)> {
    spec.validate()?;
    let clones = root.join(SOURCES_DIR);
    std::fs::create_dir_all(&clones)?;
    let clone = clones.join(&spec.name);
    let git_err =
        |e: crate::provisioner::workspace::ProvisionError| SkillSourceError::Git(e.to_string());
    let same_origin =
        git.is_git_repo(&clone) && git.remote_url(&clone).is_ok_and(|u| u.trim() == spec.url);
    if same_origin {
        git.fetch_and_reset(&clone, spec.git_ref.as_deref().unwrap_or("HEAD"))
            .map_err(git_err)?;
    } else {
        if std::fs::symlink_metadata(&clone).is_ok() {
            std::fs::remove_dir_all(&clone)?;
        }
        git.clone_repo(&spec.url, spec.git_ref.as_deref().unwrap_or(""), &clone)
            .map_err(git_err)?;
    }
    let skills_root = resolve_skills_root(&clone, spec.path.as_deref())?;
    let commit = git.head_commit(&clone).ok();
    Ok((discover_skills(&skills_root)?, commit))
}

/// List `<stem>/SKILL.md` directories, never following a symlink.
///
/// Test: `discover_skips_unsafe_and_symlinked_entries`.
pub fn discover_skills(dir: &Path) -> Result<Vec<FoundSkill>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        // `DirEntry::file_type` does not follow symlinks.
        if !entry.file_type()?.is_dir() || !is_safe_stem(&name) {
            continue;
        }
        let skill_md = std::fs::symlink_metadata(entry.path().join("SKILL.md"));
        if skill_md.is_ok_and(|m| m.is_file()) {
            out.push((name, entry.path()));
        }
    }
    out.sort();
    Ok(out)
}

struct Ctx<'a> {
    spec: &'a SkillSourceSpec,
    commit: Option<&'a str>,
    stamp: &'a str,
}

/// Copy one skill into the user tier; `Ok(None)` when the operator owns it.
///
/// What: a name held by a flat `<stem>.md`, a symlink, or a directory with no
/// provenance marker belongs to the operator and is left untouched. Otherwise
/// the skill is staged, marked, and swapped in. Returns the `SKILL.md`
/// checksum.
/// Test: `an_operator_skill_is_never_overwritten`.
fn install_skill(
    user_skills: &Path,
    staging_root: &Path,
    stem: &str,
    src: &Path,
    ctx: &Ctx<'_>,
) -> Result<Option<String>> {
    if std::fs::symlink_metadata(user_skills.join(format!("{stem}.md"))).is_ok() {
        return Ok(None);
    }
    let target = user_skills.join(stem);
    let replace = match std::fs::symlink_metadata(&target) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
        Ok(meta) => {
            let marked =
                std::fs::symlink_metadata(target.join(PROVENANCE_FILE)).is_ok_and(|m| m.is_file());
            if !meta.is_dir() || !marked {
                return Ok(None);
            }
            true
        }
    };
    let staging = staging_root.join(".staging");
    std::fs::create_dir_all(&staging)?;
    let fresh = staging.join(stem);
    let old = staging.join(format!("{stem}.old"));
    for leftover in [&fresh, &old] {
        if std::fs::symlink_metadata(leftover).is_ok() {
            std::fs::remove_dir_all(leftover)?;
        }
    }
    copy_tree(src, &fresh, 0)?;
    let provenance = Provenance {
        source: &ctx.spec.name,
        url: &ctx.spec.url,
        git_ref: ctx.spec.git_ref.as_deref(),
        path: ctx.spec.path.as_deref(),
        commit: ctx.commit,
        synced_at: ctx.stamp.to_owned(),
    };
    let json = serde_json::to_string_pretty(&provenance)
        .map_err(|e| SkillSourceError::Config(e.to_string()))?;
    std::fs::write(fresh.join(PROVENANCE_FILE), json)?;
    let body = std::fs::read_to_string(fresh.join("SKILL.md"))?;
    if replace {
        std::fs::rename(&target, &old)?;
    }
    std::fs::rename(&fresh, &target)?;
    if replace {
        std::fs::remove_dir_all(&old)?;
    }
    Ok(Some(trusty_agents_common::agents::manifest::checksum(
        &body,
    )))
}

/// Copy regular files and directories; skip symlinks and hidden entries.
fn copy_tree(src: &Path, dst: &Path, depth: usize) -> Result<()> {
    if depth > MAX_COPY_DEPTH {
        return Ok(());
    }
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &dst.join(&name), depth + 1)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), dst.join(&name))?;
        }
    }
    Ok(())
}

/// The git backend sync uses outside tests.
///
/// What: [`RealGitBackend`] with terminal prompts off, so a missing credential
/// fails instead of hanging session prep, and only the allowed transports on.
pub fn source_git_backend() -> RealGitBackend {
    let env = [
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_ALLOW_PROTOCOL", "https:ssh:file"),
    ];
    RealGitBackend::new(crate::core::git_identity::GitIdentity {
        env: env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        ..Default::default()
    })
}

/// Refresh due sources during session prep; never fails the prep.
///
/// Why: acceptance criterion 2 — a session sees sourced skills without a
/// manual sync, and a network or git failure must not block the spawn.
/// What: [`sync_sources`] with [`PREP_REFRESH_MINUTES`]; every error is a
/// warning.
/// Test: `ensure_managed_config_dir_deploys_a_git_sourced_skill`,
/// `a_failing_source_does_not_block_managed_config_prep`.
pub fn refresh_at_prep(fw: &FrameworkPaths) {
    let git = source_git_backend();
    if let Err(err) = sync_sources(
        &fw.root,
        &fw.user_skills,
        &git,
        Utc::now(),
        Some(PREP_REFRESH_MINUTES),
    ) {
        tracing::warn!("skill sources: refresh skipped (non-fatal): {err}");
    }
}
