//! The files `tm fleet init` writes into the Architect project (#8436, P4).
//!
//! Why: the Architect profile reads its fleet specifics from "this project's
//! `CLAUDE.md`", runs the deterministic poller and the relay scripts from
//! `scripts/`, keeps its records in `local/` (#9997, superseding ruling C),
//! and runs the Architect-only skills (`tm-fleet-check`, `tm-context-refresh`
//! and, since #9997, the `architect-*` skills its manual indexes; rulings D,
//! E), and reads its instance settings from `local/architect.json` (#10161).
//! Without them a fresh Architect has instructions that point at files
//! that do not exist.
//! What: [`files`] lists each file in write order. The `CLAUDE.md` template
//! and the skills come from an [`ArchitectSeed`] read from content at
//! runtime (#9132, ADR-0064); the scripts, the voice guide and the other
//! templates are still embedded; every file under
//! `src/assets/architect/templates/` is a `template!` row. The canonical
//! copies live in `python/trusty-architect/` and
//! `scripts/check_architect_subproject.sh` fails when a shipped copy drifts.
//! The skills are not in the framework bundle (`core::bundle::ALL`): that
//! bundle deploys to every session's user tier, and these must reach the
//! Architect only. [`deploy`] writes each file when it is absent, and since
//! #10571 replaces one whose bytes are an earlier shipped version
//! (`seed_history.tsv`, see [`refresh`]). A file with any other bytes is
//! someone's edit and is reported skipped, never overwritten; since #11245 the
//! shipped copy is written beside it as `<file>.shipped`. The skills' bytes are the ones every Architect launch also
//! deploys (#9540). The agents are written by [`super::seed_agents`] under
//! the skills' deploy rule (#10161 D3c).
//! Test: `a_first_run_seeds_the_architect_project`,
//! `every_template_asset_is_seeded`, `every_script_asset_is_seeded`,
//! `every_schema_asset_is_seeded`, `every_dashboard_asset_is_seeded`,
//! `an_edited_seed_or_script_is_never_overwritten`,
//! `every_path_a_ported_skill_names_exists_after_init`,
//! `the_relay_scripts_and_the_voice_guide_are_seeded`,
//! `every_script_a_seeded_script_loads_by_path_is_seeded`,
//! `the_architect_config_loader_and_seed_are_seeded`,
//! `a_seed_that_does_not_resolve_writes_nothing`.

use std::path::Path;

use anyhow::{Context, bail};
use trusty_mpm::core::project_skill_tier::architect_seed::{ArchitectSeed, ArchitectSeedError};

use self::plan::Disposition;
use super::Step;

/// One file `tm fleet init` writes, relative to the Architect directory.
pub(crate) struct Seeded<'a> {
    /// Destination below the Architect directory.
    pub(crate) dest: String,
    /// The shipped bytes.
    pub(crate) contents: &'a str,
    /// Whether the file is written with mode `0755`.
    pub(crate) executable: bool,
}

/// The shipped bytes of the compiled-in row seeded at `dest`, if any.
pub(crate) fn embedded_contents(dest: &str) -> Option<&'static str> {
    table::rows()
        .find(|(d, _, _)| *d == dest)
        .map(|&(_, c, _)| c)
}

#[path = "seed_plan.rs"]
pub(crate) mod plan;
#[path = "seed_refresh.rs"]
pub(crate) mod refresh;
#[path = "seed_table.rs"]
mod table;
#[path = "seed_wiring.rs"]
pub(crate) mod wiring;

/// Every file `tm fleet init` writes, in write order.
///
/// Why: #9132 — the template and the skills are read from content, so the
/// table is built from `seed` instead of being a compiled-in constant.
/// What: `CLAUDE.md` from `seed`, then [`table::rows`], then each seed skill at
/// `.claude/skills/<stem>/SKILL.md`.
/// Test: `a_first_run_seeds_the_architect_project`.
pub(crate) fn files(seed: &ArchitectSeed) -> Vec<Seeded<'_>> {
    let template = Seeded {
        dest: "CLAUDE.md".to_owned(),
        contents: &seed.claude_md,
        executable: false,
    };
    // #10571: the table spans seed_table.rs and seed_table_scripts.rs.
    let embedded = table::rows().map(|&(dest, contents, executable)| Seeded {
        dest: dest.to_owned(),
        contents,
        executable,
    });
    // #9540: the skill bytes are the ones the launch deploys.
    let skills = seed.skills.iter().map(|skill| Seeded {
        dest: format!(".claude/skills/{}/SKILL.md", skill.stem),
        contents: &skill.contents,
        executable: false,
    });
    std::iter::once(template)
        .chain(embedded)
        .chain(skills)
        .collect()
}

/// The `WARNING` steps for the seed files `seed` lacks, one per file.
///
/// Why: #12878 — a seed skill or agent missing from the pinned content must
/// not stop `tm fleet init` or `tm fleet relaunch`, yet must not pass
/// silently either. What: one `Skipped` step per
/// [`ArchitectSeed::missing_warnings`] line; none when nothing is missing.
/// Test: `a_missing_seed_skill_warns_and_init_seeds_the_rest_12878`.
pub(crate) fn warning_steps(seed: &ArchitectSeed) -> Vec<Step> {
    seed.missing_warnings()
        .into_iter()
        .map(Step::Skipped)
        .collect()
}

/// [`warning_steps`] for a seed load, or one `WARNING` step naming why the
/// seed could not be read (its error names the file and the content).
///
/// Why: #12878 — a relaunch reuses the seeded `CLAUDE.md`, so even the
/// template missing from content is a warning there, never a stop.
/// Test: `relaunch_warns_on_a_missing_seed_and_still_starts_12878`,
/// `relaunch_warns_on_a_missing_template_and_still_starts_12878`.
pub(crate) fn warnings_of(seed: Result<ArchitectSeed, ArchitectSeedError>) -> Vec<Step> {
    match seed {
        Ok(seed) => warning_steps(&seed),
        Err(err) => vec![Step::Skipped(format!("WARNING {err}"))],
    }
}

/// [`warnings_of`] the local content for `dir`, never fetching; the
/// relaunch's production seed check (#12878).
pub(crate) fn launch_warnings(dir: &Path) -> Vec<Step> {
    warnings_of(ArchitectSeed::resolve_for(
        dir,
        trusty_mpm::core::content_source::Fetch::Never,
    ))
}

/// Directories `tm fleet init` guarantees, created when absent.
// #9997: per-project records live in `local/projects/`; the skills write
// other users' profiles to `local/users/` and briefs to `local/briefs/`.
// #10161: `architect-improvements` keeps its ledger in `local/improvements/`.
// #10161 D3c: the curator, improver and drift-guard agents write run files.
pub(crate) const DIRS: &[&str] = &[
    "local/projects",
    "local/users",
    "local/briefs",
    "local/improvements",
    "local/improvements/runs",
    "local/improver/runs",
    "local/drift-guard/runs",
];

/// Write every [`files`] entry and [`DIRS`] entry under `dir`, then the
/// quiet-session list (`quiet_list::step`, #10861); one step each.
///
/// Why/What: see the module doc. `dir` is the preflight-checked path; `seed`
/// was read before any write, so a missing seed file never leaves a partial
/// project (#9132).
/// Test: `a_first_run_seeds_the_architect_project`,
/// `an_edited_seed_or_script_is_never_overwritten`.
pub(crate) fn deploy(dir: &Path, seed: &ArchitectSeed) -> anyhow::Result<Vec<Step>> {
    deploy_with(dir, seed, &refresh::shipped_before)
}

/// The predicate [`deploy_with`] asks whether live bytes are an earlier shipped copy.
pub(crate) type ShippedBefore<'a> = &'a dyn Fn(&str, &[u8]) -> bool;

/// [`deploy`] with the shipped-history predicate injected (#10571).
///
/// Why: a test needs an earlier shipped copy whose bytes it knows; the real
/// history holds only hashes. What: as [`deploy`], `shipped_before` decides
/// which differing files are refreshed.
/// Test: `a_refresh_updates_an_unedited_earlier_copy`.
pub(crate) fn deploy_with(
    dir: &Path,
    seed: &ArchitectSeed,
    shipped_before: ShippedBefore<'_>,
) -> anyhow::Result<Vec<Step>> {
    deploy_planned(dir, seed, shipped_before, None)
}

/// [`deploy_with`] under the launch deploy's plan ([`plan::Guard`]).
///
/// Why: #12406 — `tm architect up --replace-edited` replaces an edited
/// managed script after the launch deploy kept its bytes, and a file that
/// changed since the plan must not be replaced over a backup of older bytes.
/// What: as [`deploy_with`]; with `guard`, the flag reaches
/// [`plan::of_live`] and a present file is replaced only while its sha is
/// the one the plan kept. Every other caller passes `None`.
/// Test: `an_edited_script_is_replaced_with_the_flag_and_restored_12406`,
/// `an_edited_script_is_kept_without_the_flag_12406`,
/// `a_file_changed_between_plan_and_write_is_left_as_is_12406`.
pub(crate) fn deploy_planned(
    dir: &Path,
    seed: &ArchitectSeed,
    shipped_before: ShippedBefore<'_>,
    guard: Option<&plan::Guard<'_>>,
) -> anyhow::Result<Vec<Step>> {
    let files = files(seed);
    let mut steps = Vec::with_capacity(files.len() + DIRS.len() + 3);
    // #9997: an Architect that still keeps `records/` gets no `local/` rows.
    let records_era = dir.join(super::status::STALE_RECORDS_DIR).is_dir();
    for file in &files {
        if records_era && file.dest.starts_with("local/") {
            continue;
        }
        steps.extend(deploy_file(dir, file, shipped_before, guard)?);
    }
    // #10571: name the prototype commit and content this binary's bundle came from.
    if let Some(line) = files
        .iter()
        .find(|f| f.dest == refresh::PROVENANCE_DEST)
        .and_then(|f| refresh::provenance_line(f.contents))
    {
        steps.push(Step::Unchanged(line));
    }
    for rel in DIRS {
        if records_era {
            continue;
        }
        let path = dir.join(rel);
        steps.push(if path.is_dir() {
            Step::Unchanged(format!("{rel}/"))
        } else {
            std::fs::create_dir_all(&path)
                .with_context(|| format!("cannot create {}", path.display()))?;
            Step::Changed(format!("created {rel}/"))
        });
    }
    if records_era {
        steps.extend(records_era_steps(dir));
    } else {
        // #10861: the quiet list the manual names; created once, never rewritten.
        steps.push(super::quiet_list::step(dir));
    }
    Ok(steps)
}

/// The report lines for a project that still keeps `records/`.
///
/// Why: #9997. A re-init must not seed `local/` beside `records/`; a `local/`
/// left from an earlier run is the owner's to merge, so it is named, not removed.
/// What: one `Skipped` line saying the `local/` templates were not seeded, plus
/// a warning line naming `local/` when it exists. Reads only.
/// Test: `a_reinit_beside_records_writes_no_local_templates`,
/// `a_reinit_warns_about_a_stale_local_beside_records`.
fn records_era_steps(dir: &Path) -> Vec<Step> {
    let mut steps = vec![Step::Skipped(
        "local/ templates: not seeded, because records/ exists".to_owned(),
    )];
    let local = dir.join("local");
    if local.exists() {
        steps.push(Step::Skipped(format!(
            "WARNING stale `local/` directory at {} beside `records/`: move what you keep              into one of them and delete the other yourself (tm deletes nothing)",
            local.display()
        )));
    }
    steps
}

/// Write one file when absent or an unedited earlier shipped copy; never
/// replace bytes that someone edited.
///
/// Why: #10571, an existing install must receive updated scripts it never
/// edited, and keep and report the ones its owner edited.
/// What: equal bytes are unchanged; bytes `shipped_before` lists
/// for this destination are replaced (mode kept for a script); any other
/// bytes are an edit, reported skipped and left as is; absent is written.
/// An instance-owned file ([`refresh::instance_owned`], #10608) that is
/// present is never replaced, even when it is an earlier shipped copy.
/// A kept core script lacking this release's wiring adds a `WARNING` step
/// ([`wiring::kept_copy_warnings`], #11058). With `replace_edited` an
/// edited `scripts/` file is replaced too (#12406); the caller kept it first.
/// Test: `a_refresh_updates_an_unedited_earlier_copy`,
/// `an_edited_script_is_replaced_with_the_flag_and_restored_12406`,
/// `a_file_changed_between_plan_and_write_is_left_as_is_12406`,
/// `a_refresh_keeps_an_edited_copy_and_writes_the_shipped_sibling_11245`,
/// `an_edited_seed_or_script_is_never_overwritten`,
/// `an_edited_poller_without_owner_answer_wiring_is_warned_11058`,
/// `an_upgrade_keeps_instance_files_and_refreshes_framework_files_10608`.
fn deploy_file(
    dir: &Path,
    file: &Seeded<'_>,
    shipped_before: ShippedBefore<'_>,
    guard: Option<&plan::Guard<'_>>,
) -> anyhow::Result<Vec<Step>> {
    let path = dir.join(&file.dest);
    let replace_edited = guard.is_some_and(|g| g.replace_edited);
    let shipped = file.contents.as_bytes();
    // #11368: one decision for this write and the launch deploy's backup plan.
    // #12406: `replace_edited` reaches the same decision the backup plan used.
    let live = std::fs::read(&path).map(|b| {
        let d = plan::of_live(&file.dest, shipped, &b, shipped_before, replace_edited);
        (d, b)
    });
    match live {
        Ok((Disposition::Same, _)) => Ok(vec![Step::Unchanged(file.dest.clone())]),
        // #10608: an upgrade leaves instance-owned files byte-identical.
        Ok((Disposition::InstanceKept, _)) => Ok(vec![Step::Skipped(format!(
            "{}: instance-owned, kept as is on upgrade{}",
            file.dest,
            // #11002: the schedule has a preset diff and a versioned update.
            if file.dest == trusty_mpm::core::il_schedule::REL_PATH {
                "; `tm il config diff` shows preset changes, `tm il config update` applies them"
            } else {
                ""
            }
        ))]),
        // #12406: replace only the bytes the plan kept; a later change stays.
        Ok((Disposition::Replace | Disposition::ReplaceEdited, bytes))
            if guard.is_some_and(|g| g.changed_since(&file.dest, &bytes)) =>
        {
            Ok(vec![Step::Skipped(format!(
                "{}: changed since the plan; left as is",
                file.dest
            ))])
        }
        Ok((Disposition::Replace, _)) => {
            if let Some(steps) = publish(&path, file, shipped_before)? {
                return Ok(steps);
            }
            Ok(vec![Step::Changed(format!(
                "updated {} (an unedited earlier shipped copy)",
                file.dest
            ))])
        }
        // #12406: only `--replace-edited` gets here, after the bytes were kept.
        Ok((Disposition::ReplaceEdited, _)) => {
            write_seed(&path, file)?;
            Ok(vec![Step::Changed(format!(
                "replaced the edited {} (--replace-edited); its bytes are kept for \
                 `tm architect restore`",
                file.dest
            ))])
        }
        Ok((Disposition::Edited, bytes)) => {
            // #11245: keep the edit, and write the new shipped copy beside it.
            let sibling = write_shipped_sibling(dir, file)?;
            let mut steps = vec![Step::Skipped(format!(
                "{}: differs from the shipped copy (edited), so it is left as is; \
                 custom copy kept, not refreshed; the shipped copy is at {sibling}",
                file.dest
            ))];
            // #11058: a kept core script can silently disable a refreshed sibling.
            steps.extend(wiring::kept_copy_warnings(&file.dest, &bytes));
            Ok(steps)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if let Some(steps) = publish(&path, file, shipped_before)? {
                return Ok(steps);
            }
            Ok(vec![Step::Changed(format!("wrote {}", file.dest))])
        }
        Err(err) if err.kind() == std::io::ErrorKind::IsADirectory => {
            bail!(
                "{} is a directory, not the file tm fleet init writes",
                path.display()
            )
        }
        Err(err) => Err(err).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// Suffix of the sibling that holds the shipped copy of a kept, edited file.
pub(crate) const SHIPPED_SUFFIX: &str = ".shipped";

/// Why: an edited Architect file is kept, so a release change to it would be
/// lost silently (#11245).
/// What: writes the current shipped bytes to `<dest>.shipped` beside the kept
/// file (never executable, so it cannot run in place of the script) and
/// returns that relative path. Rewrites it only when its bytes differ.
/// Test: `a_refresh_keeps_an_edited_copy_and_writes_the_shipped_sibling_11245`.
fn write_shipped_sibling(dir: &Path, file: &Seeded<'_>) -> anyhow::Result<String> {
    let rel = format!("{}{SHIPPED_SUFFIX}", file.dest);
    let path = dir.join(&rel);
    if std::fs::read(&path).ok().as_deref() != Some(file.contents.as_bytes()) {
        trusty_common::atomic_file::write_atomic(&path, file.contents.as_bytes())
            .with_context(|| format!("cannot write {}", path.display()))?;
    }
    Ok(rel)
}

/// Write `file`, deciding again under the schedule lock for the IL schedule.
///
/// Why: #11001 — `tm il config` writes `local/il-schedule.json` under
/// `core::il_schedule`'s sidecar lock. An unlocked write after its publish
/// would drop an enrollment and report nothing.
/// What: any other destination: [`write_seed`], `None`. The schedule: under
/// `with_exclusive_lock` it is read again; absent or `shipped_before` writes
/// and returns `None`; the shipped bytes are `Unchanged`; any other bytes are
/// kept and `Skipped`. A lock failure is an error and writes nothing.
/// Test: `an_il_schedule_enrolled_mid_init_is_kept_11001`.
fn publish(
    path: &Path,
    file: &Seeded<'_>,
    shipped_before: ShippedBefore<'_>,
) -> anyhow::Result<Option<Vec<Step>>> {
    if file.dest != trusty_mpm::core::il_schedule::REL_PATH {
        write_seed(path, file)?;
        return Ok(None);
    }
    #[cfg(test)]
    hook::run();
    trusty_common::file_lock::with_exclusive_lock(path, || match std::fs::read(path) {
        Ok(bytes) if bytes == file.contents.as_bytes() => {
            Ok(Some(vec![Step::Unchanged(file.dest.clone())]))
        }
        Ok(bytes) if !shipped_before(&file.dest, &bytes) => Ok(Some(vec![Step::Skipped(format!(
            "{}: changed by `tm il config` during init, kept as is",
            file.dest
        ))])),
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            Err(err).with_context(|| format!("cannot read {}", path.display()))
        }
        _ => write_seed(path, file).map(|()| None),
    })
    .with_context(|| format!("cannot lock {}", path.display()))?
}

/// Write `file`'s shipped bytes to `path` atomically; mode `0755` for a script.
fn write_seed(path: &Path, file: &Seeded<'_>) -> anyhow::Result<()> {
    trusty_common::atomic_file::write_atomic(path, file.contents.as_bytes())
        .with_context(|| format!("cannot write {}", path.display()))?;
    if file.executable {
        make_executable(path)?;
    }
    Ok(())
}

/// Set mode `0755` on a script tm just wrote.
#[cfg(unix)]
fn make_executable(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .with_context(|| format!("cannot make {} executable", path.display()))
}

/// No mode bits to set off Unix.
#[cfg(not(unix))]
fn make_executable(_path: &Path) -> anyhow::Result<()> {
    Ok(())
}

/// Test seam between the unlocked read and the locked write of [`publish`].
#[cfg(test)]
pub(crate) mod hook {
    use std::cell::RefCell;

    thread_local! {
        static BEFORE_LOCK: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
    }

    /// Run `f` once, at the next schedule publish on this thread.
    pub(crate) fn set(f: impl FnOnce() + 'static) {
        BEFORE_LOCK.with(|h| *h.borrow_mut() = Some(Box::new(f)));
    }

    /// Run and clear the pending hook, if any.
    pub(super) fn run() {
        if let Some(f) = BEFORE_LOCK.with(|h| h.borrow_mut().take()) {
            f();
        }
    }
}
