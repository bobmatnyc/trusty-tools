//! The macOS launchd agent that keeps `ta plan run` alive (#12836).
//!
//! Why: on the Mac the runner must survive logouts and crashes without the
//! Architect scheduler. A per-user LaunchAgent in
//! `~/Library/LaunchAgents`, like the ta-app and ta-chat agents, does that.
//! What: [`agent_label`] derives `com.trusty.assistants.plan` from the
//! launchd label registry. [`resolve_ta`] finds the `ta` to run: the one
//! next to the console binary (`trusty-console`) on `PATH` first, then the
//! first `ta` on `PATH`. [`render_plist`] writes `ta plan run` with
//! `RunAtLoad`, `KeepAlive` on a failed exit, and the home, `PATH`,
//! assistants root and (when set) ask data directory, which
//! [`choose_root`] (#13141) and [`choose_data_dir`] take from the live ask
//! agents' plists ([`ask_agent_roots`], [`ask_agent_data_dirs`]). #12797:
//! the installer's `TRUSTY_MPM_SOCKET`, when set, is written too; the tc
//! socket has no variable of its own and follows the data directory and
//! `HOME`. [`install`] writes
//! the plist under `<home>/Library/LaunchAgents/` and nothing else, and keeps
//! the variables of the file it replaces that it does not own (#13389,
//! `super::agent_env`); loading it is `super::load` (#13141), run by `install-agent --load`.
//! Test: `super::tests::agent_tests` — the whole module;
//! `tests/plan_cli.rs` (`install_agent_writes_the_plist_under_home_only`).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use trusty_common::launchd_labels::{canonical_label, sub_label};
use trusty_common::launchd_secrets::is_credential_env_key;

pub use super::agent_env::InstallError;
use super::agent_env::{Existing, KeptVar, kept_xml, read_existing, shown};

/// The console binary the `ta` beside it is preferred to.
const CONSOLE_BIN: &str = "trusty-console";

/// The ask data directory variable the ask daemons share (their sockets).
pub(crate) const DATA_DIR_ENV: &str = "TRUSTY_DATA_DIR_OVERRIDE";

/// The agent's launchd label: the `plan` sub-unit of trusty-assistants.
/// Test: `super::tests::agent_tests::the_label_is_the_assistants_plan_sub_unit`.
pub fn agent_label() -> String {
    Unit::Plan.label()
}

/// Which long-lived `ta` service a plist runs.
///
/// Why: #12951 — the Assistant Runner's LaunchAgent is written by the same
/// code as the plan runner's, so both keep `RunAtLoad`, `KeepAlive` on a
/// failed exit and the data dir the live ask agents use.
/// Test: `super::tests::agent_tests::runner_plist_restarts_on_failed_exit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// `ta plan run`, label `<assistants>.plan`.
    Plan,
    /// `ta runner run`, label `<assistants>.runner`.
    Runner,
}

impl Unit {
    /// The unit's launchd label, a sub-unit of trusty-assistants.
    pub fn label(self) -> String {
        let sub = match self {
            Self::Plan => "plan",
            Self::Runner => "runner",
        };
        sub_label(&canonical_label("trusty-assistants"), sub)
    }

    /// The `ta` verb and sub-verb the plist runs.
    fn args(self) -> [&'static str; 2] {
        match self {
            Self::Plan => ["plan", "run"],
            Self::Runner => ["runner", "run"],
        }
    }
}

/// Whether `path` is a regular file someone may execute.
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The `ta` the agent runs.
///
/// What: over the directories of `path` (a `PATH` value), the first that
/// holds both `trusty-console` and an executable `ta` wins; else the first
/// executable `ta`. `None` when there is none.
/// Test: `super::tests::agent_tests::ta_next_to_the_console_wins_over_path_order`.
pub fn resolve_ta(path: Option<&OsStr>) -> Option<PathBuf> {
    let dirs: Vec<PathBuf> = path
        .map(|p| std::env::split_paths(p).collect())
        .unwrap_or_default();
    dirs.iter()
        .find(|d| d.join(CONSOLE_BIN).is_file() && is_executable(&d.join("ta")))
        .or_else(|| dirs.iter().find(|d| is_executable(&d.join("ta"))))
        .map(|d| d.join("ta"))
}

/// The live ask agents' label prefix: `<assistants>.ask`.
fn ask_prefix() -> String {
    sub_label(&canonical_label("trusty-assistants"), "ask")
}

/// Every ask agent plist under `<home>/Library/LaunchAgents`, with the data
/// dir it sets (`None`: the platform default), sorted by path.
///
/// Why: #12836 critic fix 3 — the runner must reach the same daemon
/// sockets as the live ask agents, so their plists are the source of truth.
/// What: the files named `<ask prefix>.<id>.plist`; a missing directory is
/// no agents.
/// Test: `tests/plan_runner.rs` (`install_agent_takes_the_live_ask_agents_data_dir`).
pub fn ask_agent_data_dirs(home: &Path) -> std::io::Result<Vec<(PathBuf, Option<PathBuf>)>> {
    ask_agent_env(home, DATA_DIR_ENV)
}

/// Every ask agent plist with the `TA_ASSISTANTS_DIR` it sets (`None`: the
/// default root), sorted by path.
/// Test: `tests/plan_runner.rs` (`install_agent_takes_the_live_ask_agents_root`).
pub fn ask_agent_roots(home: &Path) -> std::io::Result<Vec<(PathBuf, Option<PathBuf>)>> {
    // #13141: the runner must read the plan stores the ask daemons use.
    ask_agent_env(home, crate::assistants::ASSISTANTS_DIR_ENV)
}

/// Every ask agent plist with the path its `EnvironmentVariables` sets for
/// `key`, sorted by path; a missing directory is no agents.
fn ask_agent_env(home: &Path, key: &str) -> std::io::Result<Vec<(PathBuf, Option<PathBuf>)>> {
    let dir = home.join("Library/LaunchAgents");
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let prefix = format!("{}.", ask_prefix());
    let mut found = Vec::new();
    for entry in entries {
        let path = entry?.path();
        let name = path.file_name().and_then(OsStr::to_str).unwrap_or("");
        if name.starts_with(&prefix) && name.ends_with(".plist") {
            let body = std::fs::read_to_string(&path)?;
            found.push((path, plist_string(&body, key).map(PathBuf::from)));
        }
    }
    found.sort();
    Ok(found)
}

/// The `<string>` that follows `<key>{key}</key>` in a plist body, unescaped.
fn plist_string(body: &str, key: &str) -> Option<String> {
    let after = body.split_once(&format!("<key>{key}</key>"))?.1;
    let value = after.trim_start().strip_prefix("<string>")?;
    let raw = value.split_once("</string>")?.0;
    let text = raw
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    Some(text).filter(|t| !t.is_empty())
}

/// The data dir the runner's plist sets.
///
/// What: the chosen dir is `flag`, else `env` (the installer's own
/// `TRUSTY_DATA_DIR_OVERRIDE`). When live ask agents exist they must agree,
/// and a chosen dir must equal theirs; with none chosen, theirs is used.
/// With no live agents the chosen dir (or the default) stands. `Err` names
/// the conflict.
/// Test: `tests/plan_runner.rs` (`install_agent_refuses_ask_agents_that_disagree`).
pub fn choose_data_dir(
    flag: Option<&Path>,
    env: Option<PathBuf>,
    live: &[(PathBuf, Option<PathBuf>)],
) -> Result<Option<PathBuf>, String> {
    if let Some(dir) = flag
        && !dir.is_absolute()
    {
        return Err(format!(
            "--data-dir {} is not an absolute path",
            dir.display()
        ));
    }
    choose_agreed("data dir", flag.map(Path::to_path_buf).or(env), live)
}

/// The assistants root the runner's plist sets (#13141).
///
/// What: as [`choose_data_dir`] with no flag: `env` is the installer's own
/// explicit `TA_ASSISTANTS_DIR`. `Ok(None)` means use the default root.
/// Test: `tests/plan_runner.rs` (`install_agent_takes_the_live_ask_agents_root`).
pub fn choose_root(
    env: Option<PathBuf>,
    live: &[(PathBuf, Option<PathBuf>)],
) -> Result<Option<PathBuf>, String> {
    choose_agreed("assistants root (TA_ASSISTANTS_DIR)", env, live)
}

/// The value the live ask agents agree on for `what`, checked against
/// `chosen`; `Err` names the conflict.
fn choose_agreed(
    what: &str,
    chosen: Option<PathBuf>,
    live: &[(PathBuf, Option<PathBuf>)],
) -> Result<Option<PathBuf>, String> {
    let shown = |d: &Option<PathBuf>| {
        d.as_ref()
            .map_or("the default".to_string(), |p| p.display().to_string())
    };
    let mut dirs: Vec<&Option<PathBuf>> = live.iter().map(|(_, d)| d).collect();
    dirs.sort();
    dirs.dedup();
    if dirs.len() > 1 {
        let each: Vec<String> = live
            .iter()
            .map(|(p, d)| format!("{} uses {}", p.display(), shown(d)))
            .collect();
        return Err(format!(
            "the ask agents disagree on the {what}: {}",
            each.join("; ")
        ));
    }
    match dirs.first() {
        Some(&theirs) if chosen.is_some() && chosen != *theirs => Err(format!(
            "{what} {} differs from the live ask agents' {what} ({})",
            shown(&chosen),
            shown(theirs)
        )),
        Some(&theirs) => Ok(theirs.clone()),
        None => Ok(chosen),
    }
}

/// What the plist needs to know.
#[derive(Debug, Clone)]
pub struct AgentSpec {
    pub ta: PathBuf,
    pub home: PathBuf,
    pub assistants_root: PathBuf,
    /// The ask daemons' data directory, when the installer's environment set
    /// one; the runner must reach the same sockets.
    pub data_dir: Option<PathBuf>,
    /// #12797: the tm daemon socket, when the installer's environment set
    /// `TRUSTY_MPM_SOCKET`; `tm serve --stdio` reads it.
    pub tm_socket: Option<PathBuf>,
}

impl AgentSpec {
    /// The plist's path under the home.
    pub fn plist_path(&self) -> PathBuf {
        self.plist_path_of(Unit::Plan)
    }

    /// `unit`'s plist path under the home.
    pub fn plist_path_of(&self, unit: Unit) -> PathBuf {
        self.home
            .join("Library/LaunchAgents")
            .join(format!("{}.plist", unit.label()))
    }

    /// The runner's log file under the home.
    pub fn log_path(&self) -> PathBuf {
        self.home
            .join("Library/Logs/trusty-assistants/plan-run.log")
    }
}

/// Escape `text` for a plist `<string>`.
fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// The agent's plist.
/// Test: `super::tests::agent_tests::the_plist_runs_ta_plan_run_and_restarts_on_failure`,
/// `super::tests::agent_tests::the_plist_carries_the_tm_socket_only_when_set`.
pub fn render_plist(spec: &AgentSpec) -> String {
    render_unit_plist(spec, Unit::Plan)
}

/// `unit`'s plist.
///
/// What: as [`render_plist`], running `ta <unit args>` under `unit`'s
/// label. #12951: the Runner's plist names no log file; its lines go to
/// each instance's existing log, so launchd discards its stdout and stderr.
/// Test: `super::tests::agent_tests::runner_plist_restarts_on_failed_exit`.
pub fn render_unit_plist(spec: &AgentSpec, unit: Unit) -> String {
    render_with(spec, unit, "")
}

/// [`render_unit_plist`] with the `kept` environment lines after the
/// installer's own. A key written here belongs in `agent_env::OWNED_ENV`.
fn render_with(spec: &AgentSpec, unit: Unit, kept: &str) -> String {
    let s = |p: &Path| xml(&p.to_string_lossy());
    let ta_dir = spec.ta.parent().map(s).unwrap_or_default();
    let mut env = format!(
        "    <key>HOME</key><string>{}</string>\n    <key>PATH</key><string>{ta_dir}:/usr/bin:/bin</string>\n    <key>TA_ASSISTANTS_DIR</key><string>{}</string>\n",
        s(&spec.home),
        s(&spec.assistants_root)
    );
    if let Some(dir) = &spec.data_dir {
        env.push_str(&format!(
            "    <key>{DATA_DIR_ENV}</key><string>{}</string>\n",
            s(dir)
        ));
    }
    // #12797: the tm socket the installer named; the tc socket follows the
    // data dir above, or `HOME`.
    if let Some(socket) = &spec.tm_socket {
        env.push_str(&format!(
            "    <key>{}</key><string>{}</string>\n",
            trusty_common::mpm_rpc::TRUSTY_MPM_SOCKET_ENV,
            s(socket)
        ));
    }
    // #13389: the variables the installer does not own.
    env.push_str(kept);
    let logs = match unit {
        Unit::Plan => {
            let log = s(&spec.log_path());
            format!(
                "  <key>StandardOutPath</key>\n  <string>{log}</string>\n  <key>StandardErrorPath</key>\n  <string>{log}</string>\n"
            )
        }
        Unit::Runner => String::new(),
    };
    let [verb, sub] = unit.args();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{ta}</string>
    <string>{verb}</string>
    <string>{sub}</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
{env}  </dict>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>ProcessType</key>
  <string>Background</string>
  <key>ExitTimeOut</key>
  <integer>30</integer>
{logs}</dict>
</plist>
"#,
        label = xml(&unit.label()),
        ta = s(&spec.ta),
    )
}

/// `unit`'s plist, ready to write over the file it was checked against.
///
/// Why: #13389 — an install must read the old file before it writes or
/// loads anything, and the load stamp must be of the body that is written.
/// What: made by [`prepare_unit`]. Not `Debug`: the body can hold a secret.
pub(crate) struct PreparedPlist {
    path: PathBuf,
    body: String,
    kept: Vec<KeptVar>,
    /// The mode to write, from the replaced file (see [`Existing`]); `None`
    /// when there is no file.
    mode: Option<u32>,
}

/// Read `unit`'s existing plist and render its replacement; writes nothing.
///
/// What: the body carries every variable of the old file that the installer
/// does not own. An old file that cannot be read, parsed or carried over is
/// an error naming the file.
/// Test: `super::tests::agent_env_tests::a_reinstall_keeps_an_added_variable`,
/// `super::tests::agent_env_tests::a_file_that_cannot_be_carried_over_stops_the_install`.
pub(crate) fn prepare_unit(spec: &AgentSpec, unit: Unit) -> Result<PreparedPlist, InstallError> {
    let path = spec.plist_path_of(unit);
    let (kept, mode) = match read_existing(&path)? {
        Some(Existing { kept, mode }) => (kept, Some(mode)),
        None => (Vec::new(), None),
    };
    Ok(PreparedPlist {
        body: render_with(spec, unit, &kept_xml(&kept, true)),
        path,
        kept,
        mode,
    })
}

impl PreparedPlist {
    /// The body [`Self::write`] writes. It can hold a secret: do not print it.
    pub(crate) fn body(&self) -> &str {
        &self.body
    }

    /// The plist for a dry run: each kept value is a placeholder.
    /// Test: `kept_names_are_printed_and_values_are_not` (`tests/plan_runner.rs`).
    pub(crate) fn printable(&self, spec: &AgentSpec, unit: Unit) -> String {
        render_with(spec, unit, &kept_xml(&self.kept, false))
    }

    /// The line that names the kept variables, without their values; `None`
    /// when there are none.
    /// Test: `kept_names_are_printed_and_values_are_not` (`tests/plan_runner.rs`).
    pub(crate) fn kept_line(&self) -> Option<String> {
        let names: Vec<String> = self.kept.iter().map(|var| shown(&var.name)).collect();
        (!names.is_empty()).then(|| {
            format!(
                "kept environment variables from the existing file: {}",
                names.join(", ")
            )
        })
    }

    /// One warning, without the value, per kept variable whose name says it
    /// is a credential.
    /// Why: #8236 — a launch agent file is no place for a secret. The value
    /// is still kept: dropping it could stop the job, and the repair removes
    /// it only after storing a copy.
    /// Test: `a_kept_credential_is_warned_about_by_name` (`tests/plan_runner.rs`).
    pub(crate) fn credential_warnings(&self) -> Vec<String> {
        self.kept
            .iter()
            .filter(|var| is_credential_env_key(&var.name))
            .map(|var| {
                format!(
                    "warning: {} looks like a credential, and a launch agent file is not a safe \
                     place for one; it was kept. To move it out: tm doctor --fix-launchd-secrets",
                    shown(&var.name)
                )
            })
            .collect()
    }

    /// Write the body through a temp file and a rename, creating the
    /// directory. The replaced file's mode is kept, less write for group and
    /// others, so a private file with a secret in it stays private.
    /// Test: `super::tests::agent_env_tests::a_kept_mode_is_never_writable_for_group_or_others`,
    /// `super::tests::agent_env_tests::the_mode_is_kept_and_no_temp_file_is_left`.
    pub(crate) fn write(&self) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("plist.tmp");
        // A leftover is removed, not opened: it could be a link elsewhere.
        match std::fs::remove_file(&tmp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let written = self
            .write_new(&tmp)
            .and_then(|()| std::fs::rename(&tmp, &self.path));
        if written.is_err() {
            // The body can hold a secret; the first error is the one to report.
            let _ = std::fs::remove_file(&tmp);
        }
        written
    }

    /// Create `tmp` with the body and the replaced file's mode.
    fn write_new(&self, tmp: &Path) -> std::io::Result<()> {
        use std::io::Write as _;
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(self.mode.unwrap_or(0o666))
            .open(tmp)?;
        if let Some(mode) = self.mode {
            // The umask may have taken bits the old file had.
            file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
        file.write_all(self.body.as_bytes())
    }
}

/// Write the plist (through a temp file and a rename) and create the log
/// directory. Loads nothing.
/// Test: `super::tests::agent_tests::install_writes_only_under_the_home`.
pub fn install(spec: &AgentSpec) -> Result<PathBuf, InstallError> {
    install_unit(spec, Unit::Plan)
}

/// [`install`] for `unit`; the Runner creates no log directory (#12951).
/// #13389: variables the installer does not own stay, and an existing file
/// that cannot be carried over is left as it is.
/// Test: `super::tests::agent_tests::runner_plist_restarts_on_failed_exit`,
/// `super::tests::agent_env_tests::a_reinstall_keeps_an_added_variable`.
pub fn install_unit(spec: &AgentSpec, unit: Unit) -> Result<PathBuf, InstallError> {
    install_prepared(spec, unit, &prepare_unit(spec, unit)?)
}

/// Write `prepared`, [`prepare_unit`]'s result for the same `spec` and `unit`.
/// Test: `super::tests::agent_tests::install_writes_only_under_the_home`.
pub(crate) fn install_prepared(
    spec: &AgentSpec,
    unit: Unit,
    prepared: &PreparedPlist,
) -> Result<PathBuf, InstallError> {
    if unit == Unit::Plan
        && let Some(dir) = spec.log_path().parent()
    {
        std::fs::create_dir_all(dir)?;
    }
    prepared.write()?;
    Ok(prepared.path.clone())
}
