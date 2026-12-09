//! `dashboard_cancel.py`: `POST /api/build/cancel` after its request guard.
//!
//! Why: the owner cancels a queued or running GitHub Actions run from the
//! Build view.
//! What: [`decide`] checks the body (`repo` owner/name, a numeric `id`), finds
//! the run among the Build view's CI items, refuses a finished one (409) or an
//! unknown one (404), calls the cancel, and returns the reply and the audit
//! row; [`audit`] appends that row to `<inbox>/build-cancels.jsonl`;
//! [`gh_cancel`] runs `gh run cancel <id> -R <repo>` with the owner's gh
//! config directory ([`GhDirs`]) and no token variable.
//! Edges outside this slice: the request guard and body read
//! (`dashboard_secrets.refusal`, `_body`) and the Build view lookup
//! (`dashboard_build.build`, W3d2) stay with their callers.
//! Known gap: an exception's `repr` in a detail line is approximated.
//! Test: `build_cancel_matches_python_goldens`, `gh_dirs_pick_the_owner_dir`.
// #12284: the W2d build port. See #12277 for the gh directory table.

use std::io::Write as _;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::{PyValue, dict, g, s_or_empty, st, str_or};
use crate::process::{RunFailure, run_bounded};
use crate::pystr::strip;
use crate::pyval::{dumps, py_str};

/// The audit log's file name under the inbox.
pub(crate) const LOG: &str = "build-cancels.jsonl";

/// The gh config directory for each repo owner. See #12277.
///
/// Why: the script picks one of two hard-coded directories by owner name;
/// both are rig facts, so they come from configuration.
/// What: [`GhDirs::for_repo`] lower-cases the repo's owner and returns its
/// directory, else `default`. `dashboard_build.py` uses the same rule.
/// Test: `gh_dirs_pick_the_owner_dir`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GhDirs {
    /// The directory for an owner with no entry.
    pub default: String,
    /// `(owner, directory)`; the owner is matched without case.
    pub by_owner: Vec<(String, String)>,
}

impl GhDirs {
    /// The gh config directory for `repo` (`owner/name`).
    pub fn for_repo(&self, repo: &str) -> &str {
        let owner = repo.split('/').next().unwrap_or("").to_lowercase();
        self.by_owner
            .iter()
            .find(|(o, _)| o.to_lowercase() == owner)
            .map_or(self.default.as_str(), |(_, d)| d.as_str())
    }
}

/// `re.match(pat + "$")`: `$` also matches before one final newline.
fn full(s: &str, ok: impl Fn(&str) -> bool) -> bool {
    ok(s.strip_suffix('\n').unwrap_or(s))
}

fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
}

/// `REPO_RE`: `^[A-Za-z0-9][A-Za-z0-9._-]*/[A-Za-z0-9._-]+$`.
pub(crate) fn repo_ok(s: &str) -> bool {
    full(s, |s| {
        let Some((o, n)) = s.split_once('/') else {
            return false;
        };
        o.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
            && o.chars().all(name_char)
            && !n.is_empty()
            && n.chars().all(name_char)
    })
}

/// `ID_RE`: `^[0-9]{1,20}$`.
pub(crate) fn id_ok(s: &str) -> bool {
    full(s, |s| {
        (1..=20).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
    })
}

/// `find_run(items, repo, run_id)`: the CI item for `(repo, id)`.
pub(crate) fn find_run<'a>(items: &'a [PyValue], repo: &str, run_id: &str) -> Option<&'a PyValue> {
    items.iter().find(|i| {
        s_or_empty(g(i, "kind")) == "ci"
            && s_or_empty(g(i, "repo")) == repo
            && py_str(g(i, "id")) == run_id
    })
}

/// `who(headers)`: the tailnet login, else `local:<Origin>`.
pub(crate) fn who(header: impl Fn(&str) -> Option<String>) -> String {
    header("Tailscale-User-Login")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            format!(
                "local:{}",
                header("Origin")
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "?".to_owned())
            )
        })
}

/// The reply to a cancel request and the audit row to append, if any.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Decision {
    pub(crate) status: u16,
    pub(crate) payload: PyValue,
    pub(crate) audit: Option<PyValue>,
}

fn err(status: u16, code: &str, msg: &str, audit: Option<PyValue>) -> Decision {
    Decision {
        status,
        payload: dict(vec![("error", st(msg)), ("code", st(code))]),
        audit,
    }
}

/// The handler's steps after the guard: validate, look up, cancel.
///
/// `lookup` is the Build view's items; `cancel` is [`gh_cancel`] or a fake;
/// `ts` and `who_` fill the audit row. #12302: a failed lookup is `Err`,
/// returned before any audit row is made, so it is never logged as `refused`.
pub(crate) fn decide(
    body: &PyValue,
    lookup: impl FnOnce() -> Result<Vec<PyValue>, String>,
    cancel: impl FnOnce(&str, &str) -> (bool, String),
    ts: &str,
    who_: &str,
) -> Result<Decision, String> {
    let repo = str_or(g(body, "repo"), "");
    let run_id = str_or(g(body, "id"), "");
    if !repo_ok(&repo) || !id_ok(&run_id) {
        return Ok(err(
            400,
            "bad_request",
            "repo (owner/name) and a numeric run id are required",
            None,
        ));
    }
    let items = lookup()?;
    let row = |result: &str, detail: &str| {
        dict(vec![
            ("ts", st(ts)),
            ("who", st(who_)),
            ("repo", st(&repo)),
            ("id", st(&run_id)),
            ("result", st(result)),
            ("detail", st(detail)),
        ])
    };
    let Some(item) = find_run(&items, &repo, &run_id) else {
        let a = row("refused", "no such run in the Build view");
        return Ok(err(
            404,
            "not_found",
            "no such run in the Build view",
            Some(a),
        ));
    };
    let status = g(item, "status");
    if !matches!(s_or_empty(status), "queued" | "running") {
        let a = row("refused", &format!("status {}", py_str(status)));
        let msg = format!(
            "run is {}; only queued or running runs can be cancelled",
            py_str(status)
        );
        return Ok(err(409, "conflict", &msg, Some(a)));
    }
    let (ok, detail) = cancel(&repo, &run_id);
    let a = row(if ok { "cancelled" } else { "failed" }, &detail);
    if !ok {
        return Ok(err(
            502,
            "cancel_failed",
            &format!("gh run cancel failed: {detail}"),
            Some(a),
        ));
    }
    let payload = dict(vec![
        ("ok", PyValue::Bool(true)),
        ("repo", st(&repo)),
        ("id", st(&run_id)),
        ("detail", st(&detail)),
    ]);
    Ok(Decision {
        status: 200,
        payload,
        audit: Some(a),
    })
}

/// `audit(inbox, row)`: append one JSON line to `<inbox>/build-cancels.jsonl`.
///
/// Why: the log is the record of who cancelled what; the script printed a
/// failed append and replied as if it had been written (#12284 fail-closed).
/// What: a torn last line (no final newline) is terminated first, so the
/// row starts a line of its own; then the row and its newline.
/// Test: `cancel_reply_fails_closed_when_the_audit_log_is_unwritable`,
/// `cancel_audit_terminates_a_torn_tail`.
///
/// # Errors
/// The directory, open, read or write failure, with the log's path.
pub(crate) fn audit(inbox: &Path, row: &PyValue) -> Result<(), String> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let path = inbox.join(LOG);
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(inbox)?;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&path)?;
        let mut line = String::new();
        if f.seek(SeekFrom::End(0))? > 0 {
            let mut last = [0u8; 1];
            f.seek(SeekFrom::End(-1))?;
            f.read_exact(&mut last)?;
            if last[0] != b'\n' {
                line.push('\n'); // #12284: terminate a torn tail
            }
        }
        line.push_str(&dumps(row, None, true));
        line.push('\n');
        f.write_all(line.as_bytes())?;
        f.flush()
    };
    write().map_err(|e| format!("{}: {e}", path.display()))
}

/// The child environment: `env` without the token variables, plus the
/// owner's `GH_CONFIG_DIR`.
///
/// Why: `gh run cancel` must act as the owner's gh login, never a token
/// inherited from the server's environment.
/// What: drops `GH_TOKEN`, `GITHUB_TOKEN` and any `GH_CONFIG_DIR` from `env`
/// and appends `GH_CONFIG_DIR` for the repo's owner. #12284: `env` is passed
/// in (the caller gives the process env) so the rule is testable.
/// Test: `gh_env_drops_the_tokens_and_sets_the_owner_config_dir`.
pub(crate) fn gh_env(
    repo: &str,
    dirs: &GhDirs,
    env: impl IntoIterator<Item = (String, String)>,
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = env
        .into_iter()
        .filter(|(k, _)| k != "GH_TOKEN" && k != "GITHUB_TOKEN" && k != "GH_CONFIG_DIR")
        .collect();
    env.push(("GH_CONFIG_DIR".to_owned(), dirs.for_repo(repo).to_owned()));
    env
}

/// `gh_cancel(repo, run_id)`: `(ok, detail)` of `gh run cancel`, 30 s bound.
pub fn gh_cancel(repo: &str, run_id: &str, dirs: &GhDirs) -> (bool, String) {
    let mut cmd = Command::new("gh");
    cmd.args(["run", "cancel", run_id, "-R", repo]).env_clear();
    cmd.envs(gh_env(repo, dirs, std::env::vars()));
    match run_bounded(cmd, Duration::from_secs(30)) {
        Ok(done) => {
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&done.stdout),
                String::from_utf8_lossy(&done.stderr)
            );
            let out: String = strip(&text).chars().take(200).collect();
            let rc = done.status.code().unwrap_or(-1);
            let detail = if out.is_empty() {
                format!("gh exit {rc}")
            } else {
                out
            };
            (rc == 0, detail)
        }
        Err(RunFailure::Spawn(e) | RunFailure::Wait(e)) => {
            (false, format!("{e:?}").chars().take(160).collect())
        }
        Err(RunFailure::Timeout) => (
            false,
            format!("TimeoutExpired(['gh', 'run', 'cancel', '{run_id}', '-R', '{repo}'], 30)")
                .chars()
                .take(160)
                .collect(),
        ),
    }
}
