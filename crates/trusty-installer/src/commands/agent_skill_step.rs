//! `tctl install`: deploy tm's agents and skills once its content is fetched
//! (#12488).
//!
//! Why: the install tail ran only `tm content update`, so after a fresh
//! `tctl install` the tm-managed agent and skill tiers were empty and `tm
//! doctor` failed its agents, skills, skill_source and deployment rows, each
//! naming `tm install` as the fix.
//! What: runs the just-placed `tm install` (by its resolved path, never a PATH
//! lookup) through the content step's [`CommandRunner`] seam. That verb is tm's
//! own deploy path, so tctl copies no file itself. `tm install` reads the
//! content `tm content update` fetched, so a failed content step skips the run
//! and reports the step failed, naming [`REMEDY`]. A failure flips the exit
//! code and never rolls back a binary. The child runs with [`DEPLOY_ENV`], so
//! tm skips its browser/computer MCP auto-setup (a `cargo install` source
//! build); the tail prints [`browser_opt_in_line`] instead.
//! #12488: [`check_tm_deployment`] then runs `tm validate`, the engine behind
//! `tm doctor`'s `deployment` row, and returns a deployment finding.
//! #12893: on a gap it runs `tm validate --repair` once and names, read back
//! from disk, each settings file the repair wrote; a passing repair whose
//! write lies outside the checked locations is clean and names no file.
//! Test: `agent_skill_step_tests.rs`, and the report folding in
//! `install_tests.rs`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::content_step::{
    last_line, tm_beside, CommandRunner, ContentStepOutcome, RunOutput, MPM_CRATE,
};
use super::deployment_record::{DriftFinding, DriftKind};
use super::progress_ui::narrator;

/// The command an operator runs when the deploy step fails or was skipped.
pub const REMEDY: &str = "tm install";

/// The arguments the step passes to `tm`.
pub const DEPLOY_ARGS: [&str; 1] = ["install"];

/// The label every report line of this step carries.
pub const LABEL: &str = "agents and skills";

/// The arguments of tm's own deployment check (#12488).
pub const VALIDATE_ARGS: [&str; 1] = ["validate"];

/// The repair tm's deployment check and `tm doctor`'s `deployment` row name.
pub const VALIDATE_REMEDY: &str = "tm validate --repair";

/// The Claude Code settings key whose absence #12893's repair closes.
const OUTPUT_STYLE_KEY: &str = "outputStyle";

/// The variable that makes `tm install` skip its MCP auto-setup (tm's
/// `auto_setup::run_and_print`; documented in
/// `docs/reference/environment-variables.md`).
pub const SKIP_MCP_AUTO_SETUP_ENV: &str = "TM_SKIP_MCP_AUTO_SETUP";

/// The child environment the deploy runs with (#12488): a prebuilt install
/// never carries tm's `cargo install trusty-browser` source build.
pub const DEPLOY_ENV: [(&str, &str); 1] = [(SKIP_MCP_AUTO_SETUP_ENV, "1")];

/// #13504: the `tm install` arguments that build the browser; a bare
/// `tm install` no longer does (tm's `auto_setup::OPT_IN_FLAG`).
pub const BROWSER_OPT_IN_ARGS: [&str; 2] = ["install", "--install-mcp-servers"];

/// The command `--dry-run` reports for `selected` crates, or `None` when
/// trusty-mpm is not among them.
///
/// Test: `dry_run_reports_the_agent_skill_deploy_without_running_it_12488`.
pub fn dry_run_command<'a>(
    mut selected: impl Iterator<Item = &'a str>,
    install_dir: &Path,
) -> Option<String> {
    selected
        .any(|name| name == MPM_CRATE)
        .then(|| command_line(&install_dir.join("tm")))
}

/// Runs `tm install` when trusty-mpm is among `placed`, after the content step.
///
/// Why: see the module doc; the subprocess is the just-placed binary so a
/// stale `tm` earlier on PATH cannot answer for it.
/// What: `None` when trusty-mpm was not placed. When `content` failed, returns
/// a failed outcome without running anything: `tm install` would fail on the
/// same missing content, and the operator needs the next command. Otherwise
/// runs `tm install` through `runner` and narrates the result. Never panics; a
/// runner that cannot start the program is a failed outcome like any other.
/// Test: `install_deploys_agents_and_skills_after_tm_lands_12488`,
/// `a_failed_agent_skill_deploy_keeps_the_install_and_exits_non_zero_12488`,
/// `a_failed_content_step_skips_the_deploy_and_names_tm_install_12488`,
/// `a_deploy_past_its_deadline_names_tm_install_12488`.
pub fn run_after_content(
    placed: &[(String, PathBuf)],
    content: Option<&ContentStepOutcome>,
    runner: &dyn CommandRunner,
    json: bool,
) -> Option<ContentStepOutcome> {
    let (_, placed_mpm) = placed.iter().find(|(name, _)| name == MPM_CRATE)?;
    let tm = tm_beside(placed_mpm);
    let command = command_line(&tm);
    let failed = |why: String| ContentStepOutcome {
        ok: false,
        command: command.clone(),
        detail: format!(
            "{why}; the binaries are installed, but tm has no agents or skills \
             deployed — run `{REMEDY}`"
        ),
    };
    let narr = narrator(json);
    let outcome = if content.is_some_and(|c| !c.ok) {
        failed("not run, because a content step failed (see the content line)".to_owned())
    } else {
        let _ = narr.info(&format!("deploying tm's {LABEL}: {command}"));
        // #12488: the skip variable reaches this child only.
        match runner.run_env(&tm, &DEPLOY_ARGS, &DEPLOY_ENV) {
            Ok(out) if out.success => ContentStepOutcome {
                ok: true,
                command: command.clone(),
                detail: last_line(&out.stdout).unwrap_or("deployed").to_owned(),
            },
            Ok(out) => {
                let code = out
                    .code
                    .map_or_else(|| "a signal".to_owned(), |c| format!("code {c}"));
                let why = last_line(&out.stderr)
                    .or_else(|| last_line(&out.stdout))
                    .unwrap_or("no output");
                failed(format!("`{command}` exited with {code}: {why}"))
            }
            // #12488: a deadline kill is not a failure to start.
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                failed(format!("`{command}` {e}"))
            }
            Err(e) => failed(format!("could not run `{command}`: {e}")),
        }
    };
    if outcome.ok {
        let _ = narr.info(&format!("{LABEL}: {}", outcome.detail));
        let _ = narr.info(&browser_opt_in_line(&tm));
    } else {
        let _ = narr.error(&format!("{LABEL}: {}", outcome.detail));
    }
    Some(outcome)
}

/// What tm's deployment check came to, and what its repair wrote (#12893).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TmDeploymentCheck {
    /// The gap the check, or the repair, left; `None` is a pass.
    pub finding: Option<DriftFinding>,
    /// One line per settings file the repair wrote, read back from disk.
    pub wrote: Vec<String>,
    /// #12893: set when the repair passed but no checked location changed; it
    /// says the write is outside them, names them, and claims no write.
    pub not_read_back: Option<String>,
}

/// tm's own deployment check after the deploy, and its repair (#12488, #12893).
///
/// Why: after a fresh-HOME install the tail printed `deployment: clean` (tctl's
/// binary audit) while `tm doctor`'s `deployment` row failed on `no
/// outputStyle`. `tm validate` runs the same `validate_workspace` engine as
/// that row, so tctl asks tm rather than copying the check. #12893: the owner
/// ruled that the installer runs `tm validate --repair` itself and prints what
/// it wrote; that repair is the installer's only settings write.
/// What: no finding when trusty-mpm was not placed, or the check passed. A
/// deploy that did not succeed is a [`DriftKind::TmDeploymentUnverified`]
/// finding naming [`REMEDY`]; the check is not run over a tier the deploy did
/// not fill. Otherwise runs `<tm> validate` in `dir`, tctl's working directory.
/// Exit 1 with a known `dir` runs `repair_gap` once; with none it is
/// [`DriftKind::TmDeploymentIncomplete`]. Any other failure to answer is
/// [`DriftKind::TmDeploymentUnverified`]. Each finding names
/// [`VALIDATE_REMEDY`] and the exact [`repair_command`] for `dir`.
/// Test: `a_real_tm_deployment_gap_is_never_reported_clean_12488`,
/// `an_unchecked_tm_deployment_is_never_reported_clean_12488`,
/// `a_fresh_home_tm_deployment_keeps_the_install_clean_12488`,
/// `a_deployment_gap_runs_the_repair_once_and_names_what_it_wrote_12893`,
/// `a_repair_written_outside_the_checked_locations_is_a_clean_install_12893`,
/// `a_repair_that_fails_or_leaves_the_gap_is_never_reported_clean_12893`.
pub fn check_tm_deployment(
    placed: &[(String, PathBuf)],
    deploy: Option<&ContentStepOutcome>,
    runner: &dyn CommandRunner,
    json: bool,
    dir: Option<&Path>,
) -> TmDeploymentCheck {
    let Some((_, placed_mpm)) = placed.iter().find(|(name, _)| name == MPM_CRATE) else {
        return TmDeploymentCheck::default();
    };
    let failed = |kind: DriftKind, detail: String| TmDeploymentCheck {
        finding: Some(DriftFinding {
            member: MPM_CRATE.to_owned(),
            kind,
            detail,
        }),
        ..TmDeploymentCheck::default()
    };
    // #12488 Fail-Open Check: a skipped check is never a pass.
    if !deploy.is_some_and(|d| d.ok) {
        return failed(
            DriftKind::TmDeploymentUnverified,
            format!(
                "tm's deployment check was not run, because the {LABEL} deploy did not \
                 succeed; run `{REMEDY}`, then `{VALIDATE_REMEDY}`"
            ),
        );
    }
    let tm = tm_beside(placed_mpm);
    let command = format!("{} {}", tm.display(), VALIDATE_ARGS.join(" "));
    let narr = narrator(json);
    let _ = narr.info(&format!("checking tm's deployment: {command}"));
    let remedy = match dir {
        Some(dir) => format!(
            "`{VALIDATE_REMEDY}` for {}: `{}`",
            dir.display(),
            repair_command(&tm, dir)
        ),
        None => format!("`{VALIDATE_REMEDY}` in the directory you ran tctl from"),
    };
    let checked = match runner.run(&tm, &VALIDATE_ARGS) {
        Ok(out) if out.success => TmDeploymentCheck::default(),
        // #12893: the owner's ruling — run tm's own repair once, then re-check.
        Ok(out) if out.code == Some(1) => match dir {
            Some(dir) => repair_gap(&tm, dir, &command, &out, runner, &remedy, json),
            None => failed(
                DriftKind::TmDeploymentIncomplete,
                format!(
                    "`{command}` found the deployment incomplete: {}; tctl could not read \
                     its working directory, so it ran no repair; run {remedy}",
                    gaps(&out)
                ),
            ),
        },
        Ok(out) => failed(
            DriftKind::TmDeploymentUnverified,
            format!(
                "`{command}` exited with {}: {}; run {remedy}",
                exit_text(&out),
                gaps(&out)
            ),
        ),
        Err(e) => failed(
            DriftKind::TmDeploymentUnverified,
            format!("could not run `{command}`: {e}; run {remedy}"),
        ),
    };
    match &checked.finding {
        Some(f) => {
            let _ = narr.error(&format!("tm deployment check: {}", f.detail));
        }
        None => {
            let _ = narr.info("tm deployment check: complete");
        }
    }
    checked
}

/// Runs `tm validate --path <dir> --repair` once and judges it (#12893).
///
/// Why: a fresh Linux install ended exit 2 on `no outputStyle`, a gap tm's own
/// repair closes; the owner ruled that the installer runs it and prints what it
/// wrote, from what happened, never from what tm is expected to do.
/// What: snapshots [`readback_files`], runs the repair, snapshots again, and
/// names each file whose bytes changed with the `outputStyle` it now holds. A
/// pass needs two: the repair exited 0 and a second `<tm> validate` exited 0.
/// A pass with no checked file changed returns `not_read_back` instead of
/// `wrote` lines: tm writes under its harness root, which in a git checkout
/// is not `dir`. Anything else is [`DriftKind::TmDeploymentIncomplete`] naming
/// the first check's gaps, what the repair left, any write it found, and
/// `remedy`, even when a checked file changed. Fail-Open Check: only the pass
/// arm returns `wrote` lines, and only the lines it read back.
/// Test: `a_deployment_gap_runs_the_repair_once_and_names_what_it_wrote_12893`,
/// `a_repair_written_outside_the_checked_locations_is_a_clean_install_12893`,
/// `a_repair_that_fails_or_leaves_the_gap_is_never_reported_clean_12893`,
/// `a_repair_whose_write_leaves_the_gap_is_never_reported_clean_12893`,
/// `a_real_tm_deployment_gap_is_never_reported_clean_12488`.
fn repair_gap(
    tm: &Path,
    dir: &Path,
    command: &str,
    first: &RunOutput,
    runner: &dyn CommandRunner,
    remedy: &str,
    json: bool,
) -> TmDeploymentCheck {
    let repair = repair_command(tm, dir);
    let narr = narrator(json);
    let _ = narr.info(&format!(
        "tm deployment check found: {}; running the repair: {repair}",
        gaps(first)
    ));
    let before = snapshot(dir);
    let ran = match dir.to_str() {
        Some(path) => runner.run(tm, &["validate", "--path", path, "--repair"]),
        None => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the directory is not valid UTF-8",
        )),
    };
    let wrote = written(&before, &snapshot(dir));
    let left = match ran {
        Err(e) => format!("could not run `{repair}`: {e}, so the gaps stand"),
        Ok(out) if !out.success => format!(
            "`{repair}` exited with {} and left: {}",
            exit_text(&out),
            gaps(&out)
        ),
        Ok(_) => match runner.run(tm, &VALIDATE_ARGS) {
            // #12893: repair exit 0 plus re-check exit 0 is clean whether or not
            // the read-back found the write; a write not read back is not named.
            Ok(again) if again.success => {
                let scope = readback_scope(dir);
                let not_read_back = if wrote.is_empty() {
                    let line = format!(
                        "`{repair}` succeeded and `{command}` now passes; the file it \
                         wrote is outside the checked locations ({scope}), so it is not named"
                    );
                    let _ = narr.info(&line);
                    Some(line)
                } else {
                    for line in &wrote {
                        let _ = narr.info(line);
                    }
                    let _ = narr.info(&format!(
                        "read back from {scope} (other files the repair may write were not checked)"
                    ));
                    None
                };
                return TmDeploymentCheck {
                    finding: None,
                    wrote,
                    not_read_back,
                };
            }
            Ok(again) => format!(
                "`{repair}` exited 0, but `{command}` still reports: {}",
                gaps(&again)
            ),
            Err(e) => format!("`{repair}` exited 0, but `{command}` could not run again: {e}"),
        },
    };
    let found = if wrote.is_empty() {
        "no write was found".to_owned()
    } else {
        format!("the read-back found: {}", wrote.join("; "))
    };
    TmDeploymentCheck {
        finding: Some(DriftFinding {
            member: MPM_CRATE.to_owned(),
            kind: DriftKind::TmDeploymentIncomplete,
            detail: format!(
                "`{command}` found the deployment incomplete: {}; {left}; {found}; run {remedy}",
                gaps(first)
            ),
        }),
        ..TmDeploymentCheck::default()
    }
}

/// The files the repair's writes are read back from (#12893): `dir`'s
/// `.claude/settings.json` and `settings.local.json`, where tm's check reads
/// `outputStyle`, and each `.json` under `dir/.trusty-mpm/launch-settings/`.
fn readback_files(dir: &Path) -> Vec<PathBuf> {
    let claude = dir.join(".claude");
    let mut files = vec![
        claude.join("settings.json"),
        claude.join("settings.local.json"),
    ];
    if let Ok(entries) = std::fs::read_dir(dir.join(".trusty-mpm").join("launch-settings")) {
        files.extend(
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|p| p.extension().is_some_and(|ext| ext == "json")),
        );
    }
    files
}

/// [`readback_files`] as prose: the three locations the read-back checks.
fn readback_scope(dir: &Path) -> String {
    let claude = dir.join(".claude");
    format!(
        "{}, {} and {}",
        claude.join("settings.json").display(),
        claude.join("settings.local.json").display(),
        dir.join(".trusty-mpm").join("launch-settings").display()
    )
}

/// Each readable [`readback_files`] entry and its bytes.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    readback_files(dir)
        .into_iter()
        .filter_map(|path| std::fs::read(&path).ok().map(|bytes| (path, bytes)))
        .collect()
}

/// One line per file in `after` that is new or changed since `before`, naming
/// the `outputStyle` it holds at the top level or under `settings`.
fn written(before: &BTreeMap<PathBuf, Vec<u8>>, after: &BTreeMap<PathBuf, Vec<u8>>) -> Vec<String> {
    after
        .iter()
        .filter(|(path, bytes)| before.get(*path) != Some(*bytes))
        .map(|(path, bytes)| {
            let style = serde_json::from_slice::<serde_json::Value>(bytes)
                .ok()
                .and_then(|v| {
                    v.get(OUTPUT_STYLE_KEY)
                        .or_else(|| v.get("settings").and_then(|s| s.get(OUTPUT_STYLE_KEY)))
                        .cloned()
                });
            match style {
                Some(value) => format!(
                    "tm validate --repair wrote {OUTPUT_STYLE_KEY} {value} to {}",
                    path.display()
                ),
                None => format!(
                    "tm validate --repair wrote {} (it holds no {OUTPUT_STYLE_KEY})",
                    path.display()
                ),
            }
        })
        .collect()
}

/// `code <n>`, or `a signal` when the child was killed by one.
fn exit_text(out: &RunOutput) -> String {
    out.code
        .map_or_else(|| "a signal".to_owned(), |c| format!("code {c}"))
}

/// The repair the installer runs and prints after a failed check (#12893).
///
/// Why: the check runs `tm validate` in tctl's working directory, so a bare
/// `tm validate --repair` run from another shell or directory repairs the
/// wrong workspace, or runs a different `tm` from PATH.
/// What: the placed `tm`, then `validate --path <dir> --repair`; each path is
/// one shell word, single-quoted when it holds anything but safe characters.
/// Test: `the_printed_repair_quotes_a_path_with_a_space_and_a_quote_12893`.
pub(crate) fn repair_command(tm: &Path, dir: &Path) -> String {
    format!(
        "{} validate --path {} --repair",
        shell_word(&tm.display().to_string()),
        shell_word(&dir.display().to_string())
    )
}

/// `word` as one POSIX shell word: bare when every character is safe, else
/// single-quoted with each `'` written as `'\''`.
fn shell_word(word: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "/._-+=:@%,".contains(c);
    if !word.is_empty() && word.chars().all(safe) {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// The `  - <gap>` lines `tm validate` printed, joined; else its last line.
fn gaps(out: &RunOutput) -> String {
    let listed: Vec<&str> = out
        .stdout
        .lines()
        .filter_map(|l| l.trim_start().strip_prefix("- "))
        .collect();
    if listed.is_empty() {
        last_line(&out.stderr)
            .or_else(|| last_line(&out.stdout))
            .unwrap_or("no output")
            .to_owned()
    } else {
        listed.join("; ")
    }
}

/// `TM_SKIP_MCP_AUTO_SETUP=1 <tm> install`, as reported.
fn command_line(tm: &Path) -> String {
    let env: Vec<String> = DEPLOY_ENV.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!(
        "{} {} {}",
        env.join(" "),
        tm.display(),
        DEPLOY_ARGS.join(" ")
    )
}

/// The one tail line naming the browser MCP as a separate opt-in (#12488).
///
/// Why: the deploy skips tm's MCP auto-setup, so the operator needs the
/// command that runs it.
/// What: names `<tm> install --install-mcp-servers` with the skip variable
/// unset — the tm entry point whose auto-setup registers the browser MCP
/// (#13504). #13675: tctl places trusty-browser itself, so the opt-in builds
/// from source only when that binary is absent.
/// Test: `the_browser_opt_in_line_names_tm_install_12488`,
/// `the_browser_opt_in_line_names_the_install_mcp_servers_flag_13504`,
/// `the_browser_opt_in_line_says_tctl_places_the_binary_13675`,
/// `the_browser_opt_in_line_claims_nothing_about_an_existing_entry_14847`.
pub fn browser_opt_in_line(tm: &Path) -> String {
    // #13675: tctl installs trusty-browser now; tm only builds it when absent.
    // #14847: an entry from an earlier run stays, so this never says "not set up".
    format!(
        "browser MCP: not changed (a separate opt-in that registers the trusty-browser MCP \
         server tctl installs, and builds it from source only when it is absent); \
         to connect it, run `{} {}`",
        tm.display(),
        // #13504: a bare `tm install` builds nothing.
        BROWSER_OPT_IN_ARGS.join(" ")
    )
}

#[cfg(test)]
#[path = "agent_skill_step_tests.rs"]
mod tests;
