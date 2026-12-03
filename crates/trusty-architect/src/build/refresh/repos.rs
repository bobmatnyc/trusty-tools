//! `discover_repos` and `live_repos`: which repos the Build view shows.
//!
//! Why: pipelines only for what the harness runs: the GitHub remotes of the
//! working directories of live `tm-*` tmux sessions (`live_repos`);
//! `discover_repos` lists the checkouts under a projects root.
//! What: `REMOTE` (`github[\w.-]*[:/]([\w.-]+)/([\w.-]+?)(?:\.git)?\s*$`) is
//! written by hand. tmux and git are reached only through the caller's run
//! closure ([`system_run`] in production).
//! Test: `refresh_matches_python_goldens` (cases `live_repos`, `discover_repos`).

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::MAX_REPOS;
use super::gh::os_error_repr;
use super::pool::RefreshPool;
use crate::pystr::{is_space, is_word, splitlines, strip};

/// A finished command: exit code and output text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdOut {
    /// The exit code (`-1` when killed by a signal).
    pub code: i32,
    /// stdout.
    pub stdout: String,
    /// stderr.
    pub stderr: String,
}

/// Runs `argv` with a 5 s bound, stdin closed; `Err` is the failure's `repr`.
///
/// # Errors
/// The process could not start, or the bound passed.
pub fn system_run(argv: &[String]) -> Result<CmdOut, String> {
    let (prog, args) = argv
        .split_first()
        .ok_or_else(|| "IndexError('empty argv')".to_owned())?;
    let mut cmd = Command::new(prog);
    cmd.args(args);
    match crate::process::run_bounded(cmd, Duration::from_secs(5)) {
        Ok(done) => Ok(CmdOut {
            code: done.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&done.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&done.stderr).into_owned(),
        }),
        Err(crate::process::RunFailure::Timeout) => Err(format!("TimeoutExpired({argv:?}, 5)")),
        Err(crate::process::RunFailure::Spawn(e) | crate::process::RunFailure::Wait(e)) => {
            Err(os_error_repr(&e))
        }
    }
}

fn name_char(c: char) -> bool {
    is_word(c) || c == '.' || c == '-'
}

/// `REMOTE.search(s)`: `(owner, name)` of a GitHub remote URL.
pub(crate) fn remote(s: &str) -> Option<(String, String)> {
    let t: Vec<char> = s.chars().collect();
    let pat: Vec<char> = "github".chars().collect();
    (0..t.len()).find_map(|i| {
        if !t[i..].starts_with(&pat) {
            return None;
        }
        let mut j = i + pat.len();
        while j < t.len() && name_char(t[j]) {
            j += 1;
        }
        if !matches!(t.get(j), Some(':' | '/')) {
            return None;
        }
        let o0 = j + 1;
        let mut o1 = o0;
        while o1 < t.len() && name_char(t[o1]) {
            o1 += 1;
        }
        if o1 == o0 || t.get(o1) != Some(&'/') {
            return None;
        }
        let n0 = o1 + 1;
        let mut n1 = n0;
        while n1 < t.len() && name_char(t[n1]) {
            n1 += 1;
        }
        if n1 == n0 || !t[n1..].iter().all(|c| is_space(*c)) {
            return None;
        }
        let word: String = t[n0..n1].iter().collect();
        let name = match word.strip_suffix(".git") {
            Some(n) if !n.is_empty() => n.to_owned(),
            _ => word,
        };
        Some((t[o0..o1].iter().collect(), name))
    })
}

fn ordered(found: BTreeSet<String>, priority: &[String], all_priority: bool) -> Vec<String> {
    let mut out: Vec<String> = priority
        .iter()
        .filter(|p| all_priority || found.contains(*p))
        .cloned()
        .collect();
    out.extend(found.into_iter().filter(|r| !priority.contains(r)));
    out.truncate(MAX_REPOS);
    out
}

/// `discover_repos(root)`: the priority repos, then the sorted GitHub
/// remotes of `<root>/<owner>/<name>/.git/config`; `[]` when `root` cannot be listed.
///
/// Why: the repo list when no tmux session names one.
/// Test: `refresh_matches_python_goldens` (case `discover_repos`).
pub fn discover_repos(root: &Path, priority: &[String]) -> Vec<String> {
    let Ok(owners) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut found = BTreeSet::new();
    for owner in owners.flatten() {
        let Ok(names) = std::fs::read_dir(owner.path()) else {
            continue;
        };
        for name in names.flatten() {
            let Ok(bytes) = std::fs::read(name.path().join(".git").join("config")) else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes)
                .replace("\r\n", "\n")
                .replace('\r', "\n");
            for ln in text.split('\n') {
                let ln = strip(ln);
                if let Some((o, n)) = ln.starts_with("url").then(|| remote(ln)).flatten() {
                    found.insert(format!("{o}/{n}"));
                }
            }
        }
    }
    ordered(found, priority, true)
}

impl RefreshPool {
    /// `live_repos(run, now)`: `owner/repo` of every working directory of a
    /// live `tm-*` tmux session, reused for [`super::LIVE_TTL`] seconds.
    ///
    /// Why: see the module doc.
    /// What: when tmux cannot be asked the last good list is kept (an empty
    /// list is never reused); a path whose git fails is skipped.
    /// Test: `refresh_matches_python_goldens` (case `live_repos`).
    pub fn live_repos(
        &self,
        run: &dyn Fn(&[String]) -> Result<CmdOut, String>,
        now: Option<f64>,
    ) -> Vec<String> {
        let now = now.unwrap_or_else(|| self.0.now());
        let last = {
            let st = self.0.lock();
            if !st.live.is_empty() && now - st.live_at < super::LIVE_TTL {
                return st.live.clone();
            }
            st.live.clone()
        };
        let tmux: Vec<String> = [
            "tmux",
            "list-panes",
            "-a",
            "-F",
            "#{session_name}\t#{pane_current_path}",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        let out = match run(&tmux) {
            Err(e) => {
                tracing::warn!(target: "build", "live_repos tmux failed: {e}");
                return last;
            }
            Ok(o) if o.code != 0 => {
                let why: String = strip(&o.stderr).chars().take(120).collect();
                tracing::warn!(target: "build", "live_repos tmux exit {}: {why}", o.code);
                return last;
            }
            Ok(o) => o.stdout,
        };
        let paths: BTreeSet<&str> = splitlines(&out)
            .into_iter()
            .filter(|ln| ln.starts_with("tm-"))
            .filter_map(|ln| ln.split_once('\t').map(|(_, p)| p))
            .filter(|p| !p.is_empty())
            .collect();
        let mut found = BTreeSet::new();
        for path in paths {
            let git = ["git", "-C", path, "remote", "get-url", "origin"].map(str::to_owned);
            let Ok(g) = run(&git) else { continue };
            if let Some((o, n)) = (g.code == 0).then(|| remote(strip(&g.stdout))).flatten() {
                found.insert(format!("{o}/{n}"));
            }
        }
        let repos = ordered(found, &self.0.rig.priority, false);
        let mut st = self.0.lock();
        st.live_at = now;
        st.live.clone_from(&repos);
        repos
    }
}
