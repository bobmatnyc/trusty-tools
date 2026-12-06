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
//! assistants root and (when set) ask data directory. [`install`] writes
//! the plist under `<home>/Library/LaunchAgents/` and nothing else; loading
//! it (`launchctl bootstrap`) is the operator's step.
//! Test: `super::tests::agent_tests` — the whole module;
//! `tests/plan_cli.rs` (`install_agent_writes_the_plist_under_home_only`).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use trusty_common::launchd_labels::{canonical_label, sub_label};

/// The console binary the `ta` beside it is preferred to.
const CONSOLE_BIN: &str = "trusty-console";

/// The ask data directory variable the ask daemons share (their sockets).
const DATA_DIR_ENV: &str = "TRUSTY_DATA_DIR_OVERRIDE";

/// The agent's launchd label: the `plan` sub-unit of trusty-assistants.
/// Test: `super::tests::agent_tests::the_label_is_the_assistants_plan_sub_unit`.
pub fn agent_label() -> String {
    sub_label(&canonical_label("trusty-assistants"), "plan")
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

/// What the plist needs to know.
#[derive(Debug, Clone)]
pub struct AgentSpec {
    pub ta: PathBuf,
    pub home: PathBuf,
    pub assistants_root: PathBuf,
    /// The ask daemons' data directory, when the installer's environment set
    /// one; the runner must reach the same sockets.
    pub data_dir: Option<PathBuf>,
}

impl AgentSpec {
    /// The spec from this process's environment, with `ta` already resolved.
    pub fn from_env(ta: PathBuf, home: PathBuf, assistants_root: PathBuf) -> Self {
        let data_dir = std::env::var_os(DATA_DIR_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self {
            ta,
            home,
            assistants_root,
            data_dir,
        }
    }

    /// The plist's path under the home.
    pub fn plist_path(&self) -> PathBuf {
        self.home
            .join("Library/LaunchAgents")
            .join(format!("{}.plist", agent_label()))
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
/// Test: `super::tests::agent_tests::the_plist_runs_ta_plan_run_and_restarts_on_failure`.
pub fn render_plist(spec: &AgentSpec) -> String {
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
    let log = s(&spec.log_path());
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
    <string>plan</string>
    <string>run</string>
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
  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>
"#,
        label = xml(&agent_label()),
        ta = s(&spec.ta),
    )
}

/// Write the plist (through a temp file and a rename) and create the log
/// directory. Loads nothing.
/// Test: `super::tests::agent_tests::install_writes_only_under_the_home`.
pub fn install(spec: &AgentSpec) -> std::io::Result<PathBuf> {
    let path = spec.plist_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if let Some(dir) = spec.log_path().parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("plist.tmp");
    std::fs::write(&tmp, render_plist(spec))?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}
