//! The Build view's reads for [`LiveViews`]: `dashboard_build.build`'s input
//! assembly (`GET /api/build`) and the cancel route's lookup.
//!
//! Why: [`crate::build::build_json`] and the refresh pool are ported, but the
//! reads that feed them (the alert, runner-job and MCP log tails, the IL
//! actions, the worktree branches) were not, so the route answered 404
//! (#12717 PR3a-2).
//! What: [`BuildView`] reads `inbox/alerts.jsonl` and
//! `inbox/mcp-messages.jsonl` (last 4 MiB), the rig's runner job log (last
//! 1 MiB), the IL act records of the last 7 days as `- <ts> <who>: <what>`
//! bullets, and each job line's worktree branch (from `.git/HEAD`, else a
//! bounded `git rev-parse`, cached per path as `_branch_cache` is), then
//! answers [`build_with_refresh`] over the live repos. `build` adds
//! `build_context.read`; the lookup is `build(now, 7)["items"]` with no context.
//! Departure (fail closed, #12717 ruling): a log that exists but cannot be
//! read, or an unreadable IL log, is an error (the route's 500) where the
//! script read it as no lines. An act record without `ts` is skipped and the
//! other actions still render; the script's `KeyError` dropped every action
//! line, so the Rust side keeps more, never less (#12717 ruling, 15:16Z).
//! Test: `build_view_matches_the_python_golden`,
//! `build_items_match_the_python_golden`,
//! `build_view_unreadable_log_is_a_500`,
//! `build_view_unreadable_il_log_is_a_500`,
//! `build_view_skips_an_act_without_ts` (tests/dashboard_live_views_pr3a2.rs),
//! and the unit tests in `build_inputs_tests.rs`.
// #12717: PR3a-2, the Build view's input assembly.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use super::{LiveError, LiveViews};
use crate::build::refresh::{CmdOut, GhRunner, RefreshPool, RefreshRig, build_with_refresh};
use crate::build::{BuildError, BuildRig};
use crate::dashboard::Format;
use crate::dashboard::serve::{ServeError, ServeOptions};
use crate::il::Json;
use crate::pyjson_load::{PyInt, PyValue};

/// `tail_lines`' default bound (`4 << 20`).
pub const TAIL_BYTES: u64 = 4 << 20;
/// The gate runner log's bound (`tail_lines(<runner log>, 1 << 20)`).
pub const JOBS_TAIL_BYTES: u64 = 1 << 20;
/// `build_lookup`: `build(time.time(), 7, ...)`.
pub const LOOKUP_DAYS: i64 = 7;
/// `il_action_lines(7)`, in seconds.
const ACTION_WINDOW_S: f64 = 7.0 * 86400.0;
/// Bytes of a `.git` file or a `HEAD` read for its first line.
const HEAD_BYTES: u64 = 4096;

/// A bounded command runner: tmux for the live repos, git for a branch.
pub type RunFn = Arc<dyn Fn(&[String]) -> Result<CmdOut, String> + Send + Sync>;

/// The Build view's rig and runners; no field has a default.
/// [`super::LiveSources::from_checkout`] fills it from `local/architect.json`
/// and `local/rig.json`.
#[derive(Clone)]
pub struct BuildSources {
    /// The owner label and the gate host's names.
    pub rig: BuildRig,
    /// The priority repos and the gh config directories.
    pub refresh: RefreshRig,
    /// The runner job log (`runner_jobs_log`); `None` reads no job lines.
    pub jobs_log: Option<PathBuf>,
    /// gh, bounded per call.
    pub gh: Arc<dyn GhRunner>,
    /// tmux and git, bounded per call.
    pub run: RunFn,
}

/// Why a Build view input could not be read.
#[derive(Debug, thiserror::Error)]
pub enum BuildInputError {
    /// A log exists but could not be read.
    #[error("cannot read {}: {source}", path.display())]
    Read {
        /// The file.
        path: PathBuf,
        /// The read error.
        #[source]
        source: std::io::Error,
    },
    /// The IL ledger could not be located.
    #[error("IL actions: {0}")]
    Ledger(String),
    /// The ported view refused its input.
    #[error(transparent)]
    Build(#[from] BuildError),
}

/// The Build view's state: the refresh pool and the branch cache live as
/// long as the server, as the script's module globals did.
pub(super) struct BuildView {
    src: BuildSources,
    pool: RefreshPool,
    branches: Mutex<HashMap<String, Option<String>>>,
    cache_dir: Option<PathBuf>,
    store_root: String,
    format: Format,
}

impl BuildView {
    /// The view over `src`, with the store and cache directory `opts` names.
    ///
    /// # Errors
    /// The store format is not `dir` or `jsonl`.
    pub(super) fn new(
        src: BuildSources,
        opts: &ServeOptions,
        clock: Arc<dyn crate::Clock + Send + Sync>,
    ) -> Result<Self, LiveError> {
        let format = opts
            .store_format
            .parse::<Format>()
            .map_err(|e| ServeError::Store(e.to_string()))?;
        let pool = RefreshPool::new(src.refresh.clone(), Arc::clone(&src.gh), clock);
        Ok(Self {
            src,
            pool,
            branches: Mutex::new(HashMap::new()),
            cache_dir: opts.viz_cache_dir.clone(),
            store_root: opts.store_root.to_string_lossy().into_owned(),
            format,
        })
    }

    /// `build(time.time(), days, cache_dir=..., context=build_context.read(...))`.
    pub(super) fn build(&self, v: &LiveViews, days: i64) -> Result<String, BuildInputError> {
        let metas = crate::dashboard::views::il::discover(&v.il_inputs())
            .into_iter()
            .map(|m| (m.session, m.state_path))
            .collect();
        let context = crate::build::context_json(&self.store_root, self.format, Ok(metas));
        let context =
            crate::pyjson_load::loads(&context).map_err(|e| BuildError::Json(e.py_str()))?;
        self.answer(v, days, context)
    }

    /// `build(time.time(), 7, cache_dir=...)["items"]` as a JSON list.
    pub(super) fn items(&self, v: &LiveViews) -> Result<String, BuildInputError> {
        let out = self.answer(v, LOOKUP_DAYS, PyValue::Null)?;
        let out = crate::pyjson_load::loads(&out).map_err(|e| BuildError::Json(e.py_str()))?;
        let items = crate::pyval::get(&out, "items").ok_or(BuildError::Field("items"))?;
        Ok(crate::pyval::dumps(items, None, true))
    }

    /// The view's answer for `days` with `context` (`null` for none).
    fn answer(
        &self,
        v: &LiveViews,
        days: i64,
        context: PyValue,
    ) -> Result<String, BuildInputError> {
        let now = v.now();
        let input = self.input(v, now, days, context)?;
        let repos = self.pool.live_repos(&*self.src.run, Some(now));
        let cache = self.cache_dir.as_deref();
        Ok(build_with_refresh(
            &input,
            &self.src.rig,
            &self.pool,
            &repos,
            cache,
        )?)
    }

    /// `build_json`'s input without `rows` and `meta` (the pool adds them).
    fn input(
        &self,
        v: &LiveViews,
        now: f64,
        days: i64,
        context: PyValue,
    ) -> Result<String, BuildInputError> {
        let alerts = tail_lines(&v.inbox.join("alerts.jsonl"), TAIL_BYTES)?;
        let jobs = match &self.src.jobs_log {
            Some(p) => tail_lines(p, JOBS_TAIL_BYTES)?,
            None => Vec::new(),
        };
        let mcp = tail_lines(&v.inbox.join("mcp-messages.jsonl"), TAIL_BYTES)?;
        let actions = action_lines(&actions_where(&v.src), now)?;
        let branches = self.branches(&jobs);
        let strs = |l: Vec<String>| PyValue::List(l.into_iter().map(PyValue::Str).collect());
        let pairs = vec![
            ("now", PyValue::Float(now)),
            ("days", PyValue::Int(PyInt::Small(days))),
            ("alert_lines", strs(alerts)),
            ("job_lines", strs(jobs)),
            ("branches", branches),
            ("mcp_lines", strs(mcp)),
            ("action_lines", strs(actions)),
            ("context", context),
        ];
        let dict = PyValue::Dict(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect());
        Ok(crate::pyval::dumps(&dict, None, false))
    }

    /// `{path: worktree_branch(path)}` for every job line's `path=`.
    fn branches(&self, jobs: &[String]) -> PyValue {
        let mut cache = self.branches.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut seen, mut out) = (HashSet::new(), Vec::new());
        for path in jobs.iter().filter_map(|ln| job_path(ln.as_str())) {
            if !seen.insert(path.clone()) {
                continue;
            }
            let b = cache
                .entry(path.clone())
                .or_insert_with(|| worktree_branch(&path, &*self.src.run))
                .clone();
            out.push((path, b.map_or(PyValue::Null, PyValue::Str)));
        }
        PyValue::Dict(out)
    }
}

/// Why: the script's `tail_lines(path, limit)`: the last `limit` bytes of a
/// log, so a large log never loads whole.
/// What: the tail decoded as UTF-8 with replacement and split as
/// `str.splitlines`; a missing file (or a missing parent) is no lines.
/// Test: `tail_lines_reads_only_the_last_bytes`, `tail_lines_missing_file_is_empty`,
/// `tail_lines_unreadable_file_is_an_error`.
///
/// # Errors
/// [`BuildInputError::Read`] for any other open, seek or read error (the
/// script returned no lines; #12717 fail closed).
pub(crate) fn tail_lines(path: &Path, limit: u64) -> Result<Vec<String>, BuildInputError> {
    let err = |source| BuildInputError::Read {
        path: path.to_path_buf(),
        source,
    };
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if absent(&e) => return Ok(Vec::new()),
        Err(e) => return Err(err(e)),
    };
    let size = f.seek(SeekFrom::End(0)).map_err(err)?;
    f.seek(SeekFrom::Start(size.saturating_sub(limit)))
        .map_err(err)?;
    let mut buf = Vec::new();
    f.take(limit).read_to_end(&mut buf).map_err(err)?;
    let text = String::from_utf8_lossy(&buf);
    Ok(crate::pystr::splitlines(&text)
        .into_iter()
        .map(str::to_owned)
        .collect())
}

/// A missing file or a path through a non-directory: the script's empty log.
fn absent(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

/// The ledger `il_action_lines` reads: `ILIO_PROJECT`, else the Architect's IL.
fn actions_where(src: &super::LiveSources) -> crate::il::Where {
    let env = |k: &str| (src.env)(k).filter(|v| !v.is_empty());
    crate::il::Where {
        project: env("ILIO_PROJECT").map_or_else(|| src.architect_il.clone(), PathBuf::from),
        session: None,
        state_dir: env("DATG_STATE_DIR").map(PathBuf::from),
        env_session: env("DATG_SESSION"),
        tmux_pane: env("TMUX_PANE"),
    }
}

/// `str(v)` of an act field as `%s` prints a string; other values as JSON.
fn act_text(v: Option<&Json>) -> String {
    match v {
        None => String::new(),
        Some(Json::Str(s)) => s.clone(),
        Some(other) => other.dump(),
    }
}

/// Why: the pipeline's events include the Architect's own actions
/// (`il_action_lines(7)`).
/// What: the act records of the last 7 days, oldest first, as
/// `- <ts> <who>: <what>`. A record without `ts` is skipped (#12717 ruling:
/// one malformed record must not blank the view).
/// Test: `build_view_matches_the_python_golden`,
/// `build_view_unreadable_il_log_is_a_500`, `build_view_skips_an_act_without_ts`,
/// `action_lines_skip_an_act_without_ts`.
///
/// # Errors
/// An IL log that exists but cannot be read (the script read it as no
/// lines; #12717 fail closed).
fn action_lines(w: &crate::il::Where, now: f64) -> Result<Vec<String>, BuildInputError> {
    let paths = crate::il::resolve(w).map_err(|e| BuildInputError::Ledger(e.to_string()))?;
    let mut errors = Vec::new();
    let acts = crate::il::act::read_acts_checked(
        &paths,
        Some(ACTION_WINDOW_S),
        None,
        None,
        now,
        &mut errors,
    );
    if let Some((path, source)) = errors.into_iter().next() {
        return Err(BuildInputError::Read { path, source });
    }
    // #12717: a record without `ts` is skipped, not a 500 (ruling 15:16Z).
    Ok(acts
        .iter()
        .filter_map(|r| {
            let ts = r.get("ts")?;
            Some(format!(
                "- {} {}: {}",
                act_text(Some(ts)),
                act_text(r.get("who")),
                act_text(r.get("what"))
            ))
        })
        .collect())
}

/// A job line's `path=` (before ` args=`), when not empty.
pub(crate) fn job_path(line: &str) -> Option<String> {
    let head = line.split_once(" args=").map_or(line, |(h, _)| h);
    crate::build::kv_fields(head)
        .into_iter()
        .find(|(k, _)| k == "path")
        .map(|(_, v)| v)
        .filter(|v| !v.is_empty())
}

/// The first line of a small file, stripped; `None` when unreadable or not UTF-8.
fn first_line(p: &Path) -> Option<String> {
    let mut buf = Vec::new();
    std::fs::File::open(p)
        .ok()?
        .take(HEAD_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    let end = buf
        .iter()
        .position(|b| *b == b'\n' || *b == b'\r')
        .unwrap_or(buf.len());
    let line = std::str::from_utf8(&buf[..end]).ok()?;
    Some(crate::pystr::strip(line).to_owned())
}

/// Why: 186 worktree paths cost 186 `git` spawns; the branch is read from
/// files where the layout is plain (`_head_branch`).
/// What: `(true, branch)` for a named branch, `(true, None)` for a detached
/// HEAD or a missing path, `(false, None)` when the caller must ask git.
/// Test: `head_branch_reads_plain_and_linked_layouts`.
pub(crate) fn head_branch(path: &Path) -> (bool, Option<String>) {
    if !path.is_dir() {
        return (true, None);
    }
    let mut dot = path.join(".git");
    if dot.is_file() {
        let Some(rest) =
            first_line(&dot).and_then(|f| f.strip_prefix("gitdir: ").map(str::to_owned))
        else {
            return (false, None);
        };
        dot = path.join(rest);
    }
    let Some(head) = first_line(&dot.join("HEAD")) else {
        return (false, None);
    };
    if let Some(b) = head.strip_prefix("ref: refs/heads/") {
        return (true, (!b.is_empty()).then(|| b.to_owned()));
    }
    let hex = (40..=64).contains(&head.len())
        && head.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));
    (hex, None)
}

/// `worktree_branch(path)`: [`head_branch`], else `git rev-parse
/// --abbrev-ref HEAD` through `run` (bounded); `None` when git fails.
pub(crate) fn worktree_branch(
    path: &str,
    run: &dyn Fn(&[String]) -> Result<CmdOut, String>,
) -> Option<String> {
    let (known, b) = head_branch(Path::new(path));
    if known {
        return b;
    }
    let argv = ["git", "-C", path, "rev-parse", "--abbrev-ref", "HEAD"].map(str::to_owned);
    let out = run(&argv).ok().filter(|o| o.code == 0)?;
    let s = crate::pystr::strip(&out.stdout);
    (!s.is_empty() && s != "HEAD").then(|| s.to_owned())
}

#[cfg(test)]
#[path = "build_inputs_tests.rs"]
mod tests;
