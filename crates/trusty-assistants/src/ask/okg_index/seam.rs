//! The test seam of [`super::OkgIndex`] (#13620): which daemon an OKG's
//! calls reach in a test, a fake daemon over a temp OKG, and per-OKG counts.
//!
//! Why: no test may reach the operator's trusty-search daemon, and the
//! counts must be per test, so everything is keyed by the OKG path a test's
//! temp home spells. An OKG with no binding gets [`Backend::Live`], so a
//! test that only writes files into its temp OKG searches them as before.
//! What: [`bind`] a [`Backend`]; [`call`] answers [`super::dial`]; [`note`]
//! and the daemon calls feed [`counts`]. The fake indexes `md`, `markdown`
//! and `txt` files outside `_sources/` and `_state/`, ranks files holding
//! more query terms first, then by path, and gives one chunk per file. Its
//! `search.grep` (#13620 H3) answers each file with a matching line once,
//! filtered by a `glob` that names a basename, up to `max_results`.
//! Test: `crate::ask::tests::okg_index_tests`.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use anyhow::{anyhow, bail};
use serde_json::{Value, json};

use super::{OkgIndex, Probe};
use crate::ask::okg_docs;

/// A daemon answer function for [`Backend::Custom`].
pub(crate) type Answer = Arc<dyn Fn(&str, &Value) -> Result<Value, String> + Send + Sync>;

/// What one OKG's index calls reach.
#[derive(Clone)]
pub(crate) enum Backend {
    /// The fake daemon over the OKG's files as they are on disk now.
    Live,
    /// The fake daemon over a fixed set of OKG paths, changed only by
    /// `file.put` and `file.remove`: an index whose watcher is idle.
    Snapshot(Arc<Mutex<BTreeSet<String>>>),
    /// A daemon with nothing listening.
    Unreachable,
    /// A real socket (a `crate::uds_mock` daemon).
    Socket(PathBuf),
    /// Any answer function.
    Custom(Answer),
}

/// What production code did against one OKG.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Counts {
    /// `search.query` calls.
    pub queries: usize,
    /// `search.index.status` calls.
    pub statuses: usize,
    /// Exists checks on hit files.
    pub stats: usize,
    /// Head reads of files.
    pub head_reads: usize,
    /// `search.index.file.put` calls.
    pub puts: usize,
    /// `search.index.file.remove` calls.
    pub removes: usize,
    /// `search.grep` calls.
    pub greps: usize,
}

static BACKENDS: LazyLock<Mutex<HashMap<PathBuf, Backend>>> = LazyLock::new(Mutex::default);
static COUNTS: LazyLock<Mutex<HashMap<PathBuf, Counts>>> = LazyLock::new(Mutex::default);

/// Route `okg`'s index calls to `backend` for the rest of the test process.
pub(crate) fn bind(okg: &Path, backend: Backend) {
    BACKENDS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(okg.to_path_buf(), backend);
}

/// A [`Backend::Snapshot`] of the files under `okg` now, bound to it; the
/// set is returned so a test can read what the index holds.
pub(crate) fn bind_snapshot(okg: &Path) -> Arc<Mutex<BTreeSet<String>>> {
    let set: BTreeSet<String> = indexed(okg).into_iter().collect();
    let set = Arc::new(Mutex::new(set));
    bind(okg, Backend::Snapshot(set.clone()));
    set
}

/// The counts for `okg` so far.
pub(crate) fn counts(okg: &Path) -> Counts {
    COUNTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(okg)
        .copied()
        .unwrap_or_default()
}

/// Zero the counts for `okg`.
pub(crate) fn reset(okg: &Path) {
    COUNTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(okg);
}

fn bump(okg: &Path, f: impl FnOnce(&mut Counts)) {
    let mut counts = COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
    f(counts.entry(okg.to_path_buf()).or_default());
}

/// Count one filesystem probe against `okg`.
pub(crate) fn note(okg: &Path, probe: Probe) {
    bump(okg, |c| match probe {
        Probe::Stat => c.stats += 1,
        Probe::HeadRead => c.head_reads += 1,
    });
}

/// Answer one index call for `okg` through its [`Backend`].
pub(crate) async fn call(okg: &Path, method: &str, params: Value) -> anyhow::Result<Value> {
    bump(okg, |c| match method {
        "search.query" => c.queries += 1,
        "search.index.status" => c.statuses += 1,
        "search.index.file.put" => c.puts += 1,
        "search.index.file.remove" => c.removes += 1,
        "search.grep" => c.greps += 1,
        _ => {}
    });
    let backend = BACKENDS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(okg)
        .cloned()
        .unwrap_or(Backend::Live);
    match backend {
        Backend::Unreachable => bail!("no trusty-search daemon answers (test)"),
        Backend::Socket(socket) => {
            trusty_common::search_rpc::call_at(&socket, method, params, super::RPC_TIMEOUT).await
        }
        Backend::Custom(answer) => answer(method, &params).map_err(|e| anyhow!(e)),
        Backend::Live => fake(okg, None, method, &params),
        Backend::Snapshot(set) => fake(okg, Some(&*set), method, &params),
    }
}

/// The fake daemon: one index, this OKG's own id, rooted at `okg`.
fn fake(
    okg: &Path,
    snapshot: Option<&Mutex<BTreeSet<String>>>,
    method: &str,
    params: &Value,
) -> anyhow::Result<Value> {
    let id = OkgIndex::new(okg).index_id().to_string();
    if params["index_id"].as_str() != Some(id.as_str()) {
        bail!("index not found: {}", params["index_id"]);
    }
    let body = &params["body"];
    let held = |set: &Mutex<BTreeSet<String>>| {
        set.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .cloned()
            .collect::<Vec<String>>()
    };
    match method {
        "search.index.status" => {
            let files = snapshot.map_or_else(|| indexed(okg), held);
            Ok(json!({ "root_path": okg, "status": "ready", "chunk_count": files.len() }))
        }
        "search.index.config.get" => Ok(json!({ "extensions": ["md"] })),
        "search.query" => {
            let text = body["text"].as_str().unwrap_or_default();
            let top_k = body["top_k"].as_u64().map_or(10, |k| k as usize);
            let files = snapshot.map_or_else(|| indexed(okg), held);
            Ok(json!({ "results": ranked(okg, &files, text, top_k) }))
        }
        "search.grep" => {
            let files = snapshot.map_or_else(|| indexed(okg), held);
            grep(okg, &files, body)
        }
        "search.index.file.put" | "search.index.file.remove" => {
            let rel = body["path"].as_str().unwrap_or_default().to_string();
            if let Some(set) = snapshot {
                let mut set = set.lock().unwrap_or_else(PoisonError::into_inner);
                if method.ends_with("put") {
                    set.insert(rel);
                } else {
                    set.remove(&rel);
                }
            }
            Ok(json!({ "ok": true }))
        }
        other => bail!("the fake index has no method {other}"),
    }
}

/// The fake `search.grep`: one match per file of `files` with a line that
/// `pattern` matches, in path order, up to `max_results`.
fn grep(okg: &Path, files: &[String], body: &Value) -> anyhow::Result<Value> {
    let pattern = body["pattern"].as_str().unwrap_or_default();
    let re = regex::RegexBuilder::new(pattern)
        .case_insensitive(body["case_insensitive"].as_bool().unwrap_or(false))
        .build()?;
    let glob = body["glob"].as_str();
    let max = body["max_results"].as_u64().map_or(100, |m| m as usize);
    let mut matches = Vec::new();
    for rel in files {
        let name = Path::new(rel).file_name().and_then(|n| n.to_str());
        if glob.is_some_and(|g| Some(g) != name) {
            continue;
        }
        let text = std::fs::read(okg.join(rel))
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        if let Some(at) = text.lines().position(|l| re.is_match(l)) {
            matches.push(json!({ "file": rel, "line": at + 1, "column": 1, "text": "" }));
        }
        if matches.len() >= max {
            break;
        }
    }
    let truncated = matches.len() >= max;
    Ok(json!({ "total": matches.len(), "truncated": truncated, "matches": matches }))
}

/// Up to `top_k` chunks over `files`: those holding more of `text`'s terms
/// first, then by path; files holding none follow, as a semantic lane does.
fn ranked(okg: &Path, files: &[String], text: &str, top_k: usize) -> Vec<Value> {
    let terms = okg_docs::terms(text);
    let mut scored: Vec<(usize, &String, String)> = files
        .iter()
        .map(|rel| {
            let body = std::fs::read(okg.join(rel))
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            let lower = body.to_lowercase();
            let held = terms.iter().filter(|t| lower.contains(t.as_str())).count();
            (held, rel, body)
        })
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| Path::new(a.1).cmp(Path::new(b.1)))
    });
    scored
        .into_iter()
        .take(top_k)
        .map(|(held, rel, body)| {
            json!({
                "file": rel,
                "path": rel,
                "start_line": 1,
                "end_line": body.lines().count().max(1),
                "content": body,
                "score": held,
            })
        })
        .collect()
}

/// The OKG paths the fake indexes now, sorted (a test-side listing).
pub(crate) fn indexed(okg: &Path) -> Vec<String> {
    okg_files(okg)
        .iter()
        .map(|p| okg_docs::rel_path(okg, p))
        .collect()
}

/// Every file the fake indexes under `okg`, sorted: for tests that build
/// what a search would return without a daemon.
pub(crate) fn okg_files(okg: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = walkdir::WalkDir::new(okg)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .filter(|p| {
            let ext = p.extension().and_then(|x| x.to_str());
            let first = p
                .strip_prefix(okg)
                .ok()
                .and_then(|r| r.components().next())
                .and_then(|c| c.as_os_str().to_str());
            ext.is_some_and(|x| ["md", "markdown", "txt"].contains(&x))
                && !first.is_some_and(|f| f == "_sources" || f == "_state")
        })
        .collect();
    out.sort();
    out
}
