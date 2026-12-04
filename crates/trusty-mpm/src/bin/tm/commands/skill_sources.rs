//! `tm skills source add|list|remove` and `tm skills sync` (#10184).
//!
//! Why: the operator-facing half of git skill sources; the engine lives in
//! `trusty_mpm::core::skill_sources{,_sync}`.
//! What: [`run`] edits `~/.trusty-mpm/config.toml` and runs a forced sync. A
//! sync failure prints a warning and still exits 0: the registration stands
//! and session prep retries it.
//! Test: `default_name_is_the_repo_name`; the engine is covered in
//! `core/skill_sources_tests.rs`.

use chrono::Utc;
use trusty_mpm::core::paths::FrameworkPaths;
use trusty_mpm::core::skill_sources::{
    SkillSourceSpec, add_source, load_sources, load_state, redact_url, remove_source,
};
use trusty_mpm::core::skill_sources_sync::{SourceOutcome, source_git_backend, sync_sources};

use crate::cli::{SkillSourceAction, SkillsAction};

/// Run one `tm skills` action against the default tm root.
///
/// # Errors
///
/// An invalid or duplicate source, or an unreadable `config.toml`.
pub(crate) fn run(action: SkillsAction) -> anyhow::Result<()> {
    let fw = FrameworkPaths::default();
    match action {
        SkillsAction::Sync => sync(&fw),
        SkillsAction::Source { action } => match action {
            SkillSourceAction::Add {
                repo_url: url,
                name,
                git_ref,
                path,
            } => {
                let spec = SkillSourceSpec {
                    name: name.unwrap_or_else(|| default_name(&url)),
                    url,
                    git_ref,
                    path,
                    unknown_keys: Vec::new(),
                };
                add_source(&fw.root, &spec)?;
                println!("registered skill source `{}`", spec.name);
                sync(&fw)
            }
            SkillSourceAction::List => list(&fw),
            SkillSourceAction::Remove { name } => {
                if remove_source(&fw.root, &name)? {
                    println!(
                        "removed skill source `{name}`; its copies in {} stay until deleted",
                        fw.user_skills.display()
                    );
                } else {
                    println!("no skill source named `{name}`");
                }
                Ok(())
            }
        },
    }
}

/// Derive a source name from the last URL segment, without `.git`.
///
/// Test: `default_name_is_the_repo_name`.
pub(crate) fn default_name(url: &str) -> String {
    let last = url
        .trim_end_matches('/')
        .rsplit(['/', ':'])
        .next()
        .unwrap_or_default();
    last.strip_suffix(".git").unwrap_or(last).to_owned()
}

fn sync(fw: &FrameworkPaths) -> anyhow::Result<()> {
    let git = source_git_backend();
    match sync_sources(&fw.root, &fw.user_skills, &git, Utc::now(), None) {
        Ok(outcomes) if outcomes.is_empty() => println!("no skill sources configured"),
        Ok(outcomes) => outcomes.iter().for_each(print_outcome),
        Err(err) => eprintln!("warning: skill source sync failed: {err}"),
    }
    Ok(())
}

fn print_outcome(o: &SourceOutcome) {
    match &o.error {
        Some(err) => eprintln!("warning: `{}` did not sync: {err}", o.name),
        None => println!("`{}`: {} skill(s) copied", o.name, o.copied.len()),
    }
    for (skill, winner) in &o.shadowed {
        eprintln!(
            "warning: `{}` skill `{skill}` lost to earlier source `{winner}`",
            o.name
        );
    }
    for skill in &o.skipped_operator {
        eprintln!(
            "warning: `{}` skill `{skill}` skipped: an operator-authored skill holds the name",
            o.name
        );
    }
}

fn list(fw: &FrameworkPaths) -> anyhow::Result<()> {
    let specs = load_sources(&fw.root)?;
    let state = load_state(&fw.root)?;
    if specs.is_empty() {
        println!("no skill sources configured");
    }
    for spec in specs {
        let src = state.sources.get(&spec.name);
        let synced = src
            .and_then(|s| s.last_success.clone())
            .unwrap_or_else(|| "never".to_owned());
        let count = src.map_or(0, |s| s.skills.len());
        println!(
            "{}\t{}\tref={}\tpath={}\tsynced={synced}\tskills={count}",
            spec.name,
            redact_url(&spec.url), // #10184: never print a credential.
            spec.git_ref.as_deref().unwrap_or("-"),
            spec.path.as_deref().unwrap_or("-"),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::default_name;

    #[test]
    fn default_name_is_the_repo_name() {
        assert_eq!(
            default_name("https://example.com/org/team-skills.git"),
            "team-skills"
        );
        assert_eq!(default_name("git@example.com:org/skills"), "skills");
        assert_eq!(default_name("file:///srv/mirror/skills/"), "skills");
    }
}
