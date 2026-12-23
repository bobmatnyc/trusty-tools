//! The lifecycle's seam to the outside world: `Ports` and `run` (#12287).
//!
//! Why: `project_lifecycle_ports.py` holds every call that leaves the
//! process behind one object, so tests inject fakes for gh, search, memory,
//! tmux and tm while git stays real.
//! What: the [`Ports`] trait (one method per `Ports.*` of the script), the
//! plain data it returns ([`Row`], [`Index`], [`Ran`]), [`run`] (the
//! script's `run`: a missing binary is 127, a timeout 124, never an
//! exception) and `sha256_file`.
//! Test: `run_reports_a_missing_binary_as_127`, `run_reports_a_timeout_as_124`.

use std::io::Read;
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use super::LifecycleError;
use crate::process::{RunFailure, run_bounded};

/// One tm-registered project: `{name, path, owner, repo}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The registry alias.
    pub name: String,
    /// The checkout, when `project-paths.json` has one.
    pub path: Option<String>,
    /// The GitHub owner of `repo_url`, `None` without a GitHub URL.
    pub owner: Option<String>,
    /// The GitHub repo of `repo_url`.
    pub repo: Option<String>,
}

/// One trusty-search index and the roots it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Index {
    /// The index id.
    pub id: String,
    /// Its roots.
    pub roots: Vec<String>,
}

/// `(returncode, stdout, stderr)` of one child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    /// The exit code; 127 for a missing binary, 124 for a timeout.
    pub code: i32,
    /// Stdout, decoded.
    pub out: String,
    /// Stderr, decoded.
    pub err: String,
}

/// Every call the lifecycle makes outside the process (`Ports` in the script).
///
/// A method returning `Err(String)` is one the script wraps in a
/// `RuntimeError` that the plan reports as a refusal; `Err(LifecycleError)`
/// is an exception that ends the run.
pub trait Ports: Send {
    /// `registered()`: the tm-registered projects.
    fn registered(&self) -> Result<Vec<Row>, LifecycleError>;
    /// `record(alias)`, reduced to the one field the lifecycle reads: the
    /// record's `github.config_dir`, when set.
    fn record_config_dir(&self, alias: &str) -> Result<Option<String>, LifecycleError>;
    /// `tmux_paths()`: every pane's current path. `Err` is the departure
    /// that refuses on an unreadable tmux (see the README).
    fn tmux_paths(&self) -> Result<Vec<String>, String>;
    /// `tm_sessions()`: the tm sessions; `Err` is the RuntimeError text.
    fn tm_sessions(&self) -> Result<Vec<Value>, String>;
    /// `git(root, args)`.
    fn git(&self, root: &str, args: &[&str]) -> Result<Ran, LifecycleError>;
    /// `git_net(root, args, cfg)`: git with the per-owner gh credential helper.
    fn git_net(&self, root: &str, args: &[&str], cfg: Option<&str>) -> Result<Ran, LifecycleError>;
    /// `gh_config_dir(owner, record)`: the record's dir, else the owner's.
    fn gh_config_dir(&self, owner: Option<&str>, record_dir: Option<&str>) -> Option<String>;
    /// `remote_ok(url, label)`.
    fn remote_ok(&self, url: &str, label: &str) -> Option<String> {
        super::ghurl::remote_ok(Some(url), label)
    }
    /// `gh_reach(label, cfg)`: `(true, "")` or `(false, reason)`.
    fn gh_reach(&self, label: &str, cfg: &str) -> Result<(bool, String), LifecycleError>;
    /// `search_indexes()`; `Err` is the text the plan's refusal carries.
    fn search_indexes(&self) -> Result<Vec<Index>, String>;
    /// `search_remove(index_id)`.
    fn search_remove(&self, index_id: &str) -> Result<(bool, String), LifecycleError>;
    /// `pinned_palace(root)`. `Err` is the departure that refuses on an
    /// unreadable pin file (see the README).
    fn pinned_palace(&self, root: &str) -> Result<Option<String>, String>;
    /// `palace_dirs()`. `Err` is the departure that refuses on an
    /// unreadable palaces directory (see the README).
    fn palace_dirs(&self) -> Result<Vec<String>, String>;
    /// `palace_data_dir(name)`.
    fn palace_data_dir(&self, name: &str) -> Option<String>;
    /// `palace_vectors(name)`.
    fn palace_vectors(&self, name: &str) -> Option<i64>;
    /// `memory_version()`.
    fn memory_version(&self) -> Option<String>;
    /// `palace_compact_measure(name)`.
    fn palace_compact_measure(&self, name: &str) -> (bool, String);
    /// `now()`: seconds since the epoch.
    fn now(&self) -> f64;
}

fn decode(bytes: &[u8]) -> String {
    crate::writers::universal_newlines(String::from_utf8_lossy(bytes).into_owned())
}

/// `run(cmd, env=env, timeout=timeout)`.
///
/// `env` replaces the whole environment when given. A missing binary is
/// `(127, "", "<cmd>: not found")`, a timeout `(124, "", "<cmd> <arg>: timed
/// out after <t>s")`.
///
/// # Errors
/// Any other spawn or wait failure, as the `OSError` the script would raise.
pub fn run(
    cmd: &[&str],
    env: Option<&[(String, String)]>,
    timeout_s: u64,
) -> Result<Ran, LifecycleError> {
    let Some((prog, args)) = cmd.split_first() else {
        return Err(LifecycleError::new("IndexError", "list index out of range"));
    };
    let mut c = Command::new(prog);
    c.args(args);
    if let Some(env) = env {
        c.env_clear();
        c.envs(env.iter().map(|(k, v)| (k, v)));
    }
    match run_bounded(c, Duration::from_secs(timeout_s)) {
        Ok(f) => Ok(Ran {
            // A child killed by a signal has no code; Python reports -signal.
            code: f.status.code().unwrap_or_else(|| {
                use std::os::unix::process::ExitStatusExt;
                -f.status.signal().unwrap_or(1)
            }),
            out: decode(&f.stdout),
            err: decode(&f.stderr),
        }),
        Err(RunFailure::Spawn(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(Ran {
            code: 127,
            out: String::new(),
            err: format!("{prog}: not found"),
        }),
        Err(RunFailure::Timeout) => Ok(Ran {
            code: 124,
            out: String::new(),
            err: format!(
                "{}: timed out after {timeout_s}s",
                cmd.iter().take(2).copied().collect::<Vec<_>>().join(" ")
            ),
        }),
        Err(RunFailure::Spawn(e) | RunFailure::Wait(e)) => Err(LifecycleError::os(&e, prog)),
    }
}

/// `sha256_file(path)`.
pub(crate) fn sha256_file(path: &str) -> Result<String, LifecycleError> {
    let mut f = std::fs::File::open(path).map_err(|e| LifecycleError::os(&e, path))?;
    let mut h = crate::sha256::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(|e| LifecycleError::os(&e, path))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.hex())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_reports_a_missing_binary_as_127() {
        let r = run(&["zz-no-such-binary-12287"], None, 5).unwrap();
        assert_eq!(
            (r.code, r.err.as_str()),
            (127, "zz-no-such-binary-12287: not found")
        );
    }

    #[test]
    fn run_reports_a_timeout_as_124() {
        let r = run(&["sleep", "5"], None, 1).unwrap();
        assert_eq!(
            (r.code, r.err.as_str()),
            (124, "sleep 5: timed out after 1s")
        );
    }
}
