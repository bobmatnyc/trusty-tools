//! The assistant's own document search: trusty-search's index of
//! `<home>/okg` and no other (#13620).
//!
//! Why: a walk over the OKG cost 27-111 s per ask on a loaded host, and the
//! owner ruled that documents come from Trusty Search. trusty-code picks an
//! ancestor index when a folder has none, and trusty-search answers any index
//! id a caller passes, so the binding is checked here, on every call.
//! What: [`OkgIndex`] names one index, `assistant-okg-<digest>` of the home
//! path ([`crate::knowledge::protected_index_id`]). Before each call it asks
//! the daemon for that index's root and refuses ([`Refused`], which reads
//! [`NOT_SEARCHED`]) unless the root is this home's OKG and the index serves;
//! no other index is ever tried. A search whose status the daemon refused
//! (a cold-parked index, which only a search reloads) runs anyway, and its
//! hits are kept only when a second status confirms the binding. A search is scoped by `path_prefix`, and a
//! hit outside the OKG, under `_sources/` or `_state/`, or whose file is gone
//! from disk is dropped (one exists check per file). [`OkgIndex::documents`]
//! reads one head per hit file. [`OkgIndex::put`], [`OkgIndex::remove`] and
//! [`OkgIndex::rename`] update the index after the assistant's own writes.
//! An index with 0 chunks over a folder with documents, and an empty reply from
//! an index that gives no count, is [`Refused`] too, never zero hits (#13766).
//! It never walks a folder, but for one case: an index with 0 chunks, up to the
//! first file it would admit.
//! Test: `super::tests::okg_index_tests`.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use trusty_common::search_rpc;

use super::okg_docs::{self, Document, normalize};
use crate::assistants::AssistantHome;
use crate::operations::knowledge_pipeline::indexing;

#[cfg(test)]
pub(crate) mod seam;

/// What a refused search says, in tool results and the reply note.
pub const NOT_SEARCHED: &str = "documents could not be searched";

/// Chunks one search asks for.
pub const TOP_K: usize = 50;

/// How long one daemon call may take.
const RPC_TIMEOUT: Duration = Duration::from_secs(3);

/// trusty-search's query method (a copy: this crate names no search method
/// constant for it; `tools::memory::vector_search` holds the same copy).
const METHOD_QUERY: &str = "search.query";

/// trusty-search's grep over an index's files (`search.grep`).
const METHOD_GREP: &str = "search.grep";

/// Files one [`OkgIndex::grep_files`] lists; more is refused, not cut.
pub const GREP_MAX_FILES: usize = 500;

/// trusty-search's read of one index's settings.
const METHOD_CONFIG_GET: &str = "search.index.config.get";

/// #13766: why an empty reply is not "no matches" when search gave no count.
const COUNT_UNKNOWN: &str = "the state of the document index is unknown, because search did not \
                             say how many documents it holds";

/// trusty-search's per-file write methods.
const METHOD_FILE_PUT: &str = "search.index.file.put";
const METHOD_FILE_REMOVE: &str = "search.index.file.remove";

/// Index states that answer searches: a failed lane or a running reindex
/// still serves the stored corpus.
const SERVING: [&str; 3] = ["ready", "degraded", "indexing"];

/// OKG bookkeeping trees the index excludes; a hit under one is dropped.
const BOOKKEEPING: [&str; 2] = ["_sources", "_state"];

/// A search that was not run, and why.
/// Test: `super::tests::okg_index_tests::an_unreachable_daemon_is_refused_with_no_walk`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("documents could not be searched: {reason}")]
pub struct Refused {
    /// Why, for logs and tool results.
    pub reason: String,
    /// #13766: `reason` is written for the owner and names no local path, so
    /// the reply note repeats it.
    pub for_owner: bool,
}

fn refused(reason: impl std::fmt::Display) -> Refused {
    Refused {
        reason: reason.to_string(),
        for_owner: false,
    }
}

/// [`refused`], with a `reason` the owner is to read.
fn refused_for_owner(reason: impl Into<String>) -> Refused {
    Refused {
        reason: reason.into(),
        for_owner: true,
    }
}

/// One search hit inside the OKG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// The path under the OKG, `/`-separated.
    pub rel: String,
    /// `<okg>/<rel>`, spelled as the home spells its OKG.
    pub path: PathBuf,
    /// The chunk's first line, 1-based; 0 when the daemon gave none.
    pub start_line: usize,
    /// The chunk's `heading` field, when the daemon sends one.
    pub heading: Option<String>,
}

/// What a test counts (#13620): see `seam::Counts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Probe {
    /// One exists check on one hit file.
    Stat,
    /// One head read of one file.
    HeadRead,
}

/// Count `probe` against `okg` in tests; nothing in a release build.
pub(crate) fn note(okg: &Path, probe: Probe) {
    #[cfg(test)]
    seam::note(okg, probe);
    #[cfg(not(test))]
    let _ = (okg, probe);
}

/// One assistant's bound document index.
/// Test: `super::tests::okg_index_tests`.
#[derive(Debug, Clone)]
pub struct OkgIndex {
    okg: PathBuf,
    index_id: String,
}

impl OkgIndex {
    /// The index of the OKG at `okg`, whose parent is the assistant home.
    /// Touches no filesystem and dials nothing.
    pub fn new(okg: impl Into<PathBuf>) -> Self {
        let okg = okg.into();
        let home = okg.parent().unwrap_or(&okg);
        let index_id = crate::knowledge::protected_index_id(home);
        Self { okg, index_id }
    }

    /// The index of `home`'s OKG.
    pub fn for_home(home: &AssistantHome) -> Self {
        Self::new(home.okg_dir())
    }

    /// The bound index id; never taken from a caller or a state file.
    pub fn index_id(&self) -> &str {
        &self.index_id
    }

    /// The OKG folder this index must be rooted at.
    pub fn okg(&self) -> &Path {
        &self.okg
    }

    /// The canonical OKG root, once the daemon confirms the index is this
    /// OKG's and serves.
    ///
    /// Why: trusty-search answers any index id, so a misregistered or
    /// foreign index under this id must not be read (#13620).
    /// What: `search.index.status` for [`Self::index_id`]; its `root_path`
    /// must resolve to the OKG (`indexing::matches`) and its status be one of
    /// [`SERVING`] ([`Self::bound`]). Every other answer, and no answer, is
    /// [`Refused`].
    /// Test: `super::tests::okg_index_tests::a_parent_folder_index_is_refused`,
    /// `super::tests::okg_index_tests::a_wrong_state_file_index_id_is_refused`.
    async fn root(&self) -> Result<PathBuf, Refused> {
        let status = self.status().await.map_err(|(e, _)| e)?;
        self.bound(&status)?;
        std::fs::canonicalize(&self.okg).map_err(refused)
    }

    /// The daemon's `search.index.status` reply for the bound id; on failure
    /// the refusal, and `true` when the daemon answered with an error.
    // #13620 H1: a cold-parked index answers its status with an error that
    // only a search clears, which is not the same as no daemon at all.
    async fn status(&self) -> Result<Value, (Refused, bool)> {
        let id = &self.index_id;
        dial(
            &self.okg,
            search_rpc::METHOD_INDEX_STATUS,
            json!({ "index_id": id }),
        )
        .await
        .map_err(|e| {
            let answered = e.downcast_ref::<search_rpc::SearchRpcError>().is_some();
            (
                refused(format!("the index `{id}` gave no status: {e:#}")),
                answered,
            )
        })
    }

    /// `Ok` when `status` says the index is rooted at this OKG.
    fn owned(&self, status: &Value) -> Result<(), Refused> {
        if indexing::matches(&self.okg, status) {
            return Ok(());
        }
        Err(refused(format!(
            "the index `{}` is not rooted at this assistant's OKG",
            self.index_id
        )))
    }

    /// `Ok` when `status` says the index is this OKG's, is not empty over a
    /// folder with documents, and serves.
    ///
    /// Why: #13766 — an empty index answers every search with zero hits, which
    /// read as "no matches".
    /// What: the count is read before the state, so an empty index that does
    /// not serve is named as empty too. The wording is `indexing::empty_text`.
    /// Test: `super::tests::okg_index_tests::an_empty_index_over_documents_is_never_no_matches`,
    /// `super::tests::okg_index_tests::an_empty_index_over_an_empty_folder_is_no_fault`.
    async fn searchable(&self, status: &Value) -> Result<(), Refused> {
        self.owned(status)?;
        if indexing::chunks(status) == Some(0) {
            let params = json!({ "index_id": self.index_id });
            let config = dial(&self.okg, METHOD_CONFIG_GET, params).await;
            if let Some(text) = indexing::empty_text(&self.okg, &self.index_id, config).await {
                return Err(refused_for_owner(text));
            }
        }
        self.bound(status)
    }

    /// `Ok` when `status` says the index is this OKG's and serves.
    fn bound(&self, status: &Value) -> Result<(), Refused> {
        self.owned(status)?;
        let id = &self.index_id;
        let state = status
            .get("status")
            .or_else(|| status.get("index_status"))
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        if !SERVING.iter().any(|s| s.eq_ignore_ascii_case(state)) {
            return Err(refused(format!("the index `{id}` is {state}")));
        }
        Ok(())
    }

    /// Up to `top_k` hits for `query` from this assistant's own index.
    ///
    /// Why: #13620 — documents come from Trusty Search, bound to this home.
    /// What: an empty query, or a home with no OKG folder, is no hits and
    /// dials nothing. Otherwise the index status, then `search.query` with the
    /// bound id and `path_prefix` set to the OKG root. No daemon, a foreign
    /// root or a state outside [`SERVING`] is [`Refused`] before the search; a
    /// status the daemon refused is checked again after it. #13766: an index
    /// with 0 chunks over documents is [`Refused`] ([`Self::searchable`]), a
    /// parked one once the search loaded it, and so is a reply with no result
    /// from an index that gives no count. Each hit is kept only
    /// when its path lies under the OKG, outside `_sources/` and `_state/`,
    /// and its file exists (one check per file): an index whose watcher is
    /// idle never returns a deleted document.
    /// Test: `super::tests::okg_index_tests::a_deleted_file_still_in_the_index_is_dropped`,
    /// `super::tests::okg_index_tests::a_hit_from_another_folder_is_dropped`,
    /// `super::tests::okg_index_tests::a_parked_index_is_searched_and_reloaded_on_an_ask`,
    /// `super::tests::okg_index_tests::a_parked_index_that_loads_empty_is_never_no_matches`,
    /// `super::tests::okg_index_tests::an_unreadable_count_is_unknown_not_no_matches`.
    pub async fn search(&self, query: &str, top_k: usize) -> Result<Vec<Hit>, Refused> {
        let query = query.trim();
        if query.is_empty() || matches!(self.okg.try_exists(), Ok(false)) {
            return Ok(Vec::new());
        }
        // #13620 H1: a status refusal from a daemon that answered (a parked
        // index) still runs the search, which reloads the index; its hits
        // are kept only once a second status confirms the binding.
        let checked = match self.status().await {
            Ok(status) => {
                self.searchable(&status).await?;
                Some(status)
            }
            Err((_, true)) => None,
            Err((e, false)) => return Err(e),
        };
        let root = std::fs::canonicalize(&self.okg).map_err(refused)?;
        let params = json!({
            "index_id": self.index_id,
            "body": {
                "text": query,
                "top_k": top_k,
                "path_prefix": root.to_string_lossy(),
                "compact": false,
                "expand_graph": false,
            },
        });
        let body = dial(&self.okg, METHOD_QUERY, params)
            .await
            .map_err(|e| refused(format!("the search did not finish: {e:#}")))?;
        let status = match checked {
            Some(status) => status,
            None => {
                let status = self.status().await.map_err(|(e, _)| e)?;
                self.searchable(&status).await?;
                status
            }
        };
        let hits = self.kept(&root, &body, "results")?;
        // #13766: no result means "no matches" only from an index known to hold some.
        let none = body["results"].as_array().is_some_and(Vec::is_empty);
        if none && indexing::chunks(&status).is_none() {
            return Err(refused_for_owner(COUNT_UNKNOWN));
        }
        Ok(hits)
    }

    /// Every OKG file the index holds with a line matching `pattern`, case
    /// folded, whatever its search rank; `glob` narrows it to one basename.
    ///
    /// Why: #13620 H3 — a source label judged against only the top search
    /// hits replaced the label of a real, lower-ranked document.
    /// What: [`Self::root`], then `search.grep` with `files_with_matches`,
    /// kept as [`Self::search`] keeps hits. A truncated reply (more than
    /// [`GREP_MAX_FILES`] files) or one with no `matches` list is [`Refused`],
    /// so a caller never reads a partial list as complete.
    /// Test: `super::tests::source_labels_tests::a_label_naming_a_lower_ranked_document_is_kept`.
    pub async fn grep_files(
        &self,
        pattern: &str,
        glob: Option<&str>,
    ) -> Result<Vec<PathBuf>, Refused> {
        let root = self.root().await?;
        let mut body = json!({
            "pattern": pattern,
            "case_insensitive": true,
            "files_with_matches": true,
            "max_results": GREP_MAX_FILES + 1,
        });
        if let Some(glob) = glob {
            body["glob"] = json!(glob);
        }
        let params = json!({ "index_id": self.index_id, "body": body });
        let reply = dial(&self.okg, METHOD_GREP, params)
            .await
            .map_err(|e| refused(format!("the grep did not finish: {e:#}")))?;
        let many = reply.get("matches").and_then(Value::as_array).map(Vec::len);
        if reply.get("truncated").and_then(Value::as_bool) == Some(true)
            || many.is_some_and(|n| n > GREP_MAX_FILES)
        {
            return Err(refused("more files match than one grep lists"));
        }
        let hits = self.kept(&root, &reply, "matches")?;
        Ok(files(&hits).into_iter().map(|(_, path)| path).collect())
    }

    /// The hits in the `key` list of a daemon reply that lie under the OKG
    /// and exist; [`Refused`] when the reply has no such list.
    /// Test: `super::tests::okg_index_tests::a_reply_with_no_results_list_is_a_search_failure`.
    fn kept(&self, root: &Path, body: &Value, key: &str) -> Result<Vec<Hit>, Refused> {
        // #13620 H2: a reply without a results list is a failed search; read
        // as zero hits it made a by-title lookup say "not found".
        let items = body
            .get(key)
            .and_then(Value::as_array)
            .ok_or_else(|| refused(format!("the reply had no {key} list")))?;
        let mut exists: HashMap<String, bool> = HashMap::new();
        let mut out = Vec::new();
        let mut dropped = 0usize;
        for item in items {
            let raw = item
                .get("file")
                .or_else(|| item.get("path"))
                .and_then(Value::as_str);
            let Some(rel) = raw.and_then(|r| within(&self.okg, root, r)) else {
                dropped += 1;
                continue;
            };
            let path = self.okg.join(&rel);
            // #13620 condition A: one exists check per file, never a walk.
            let here = *exists.entry(rel.clone()).or_insert_with(|| {
                note(&self.okg, Probe::Stat);
                path.is_file()
            });
            if !here {
                dropped += 1;
                continue;
            }
            let heading = item
                .get("heading")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .map(str::to_string);
            let start_line = item
                .get("start_line")
                .and_then(Value::as_u64)
                .map_or(0, |n| usize::try_from(n).unwrap_or(usize::MAX));
            out.push(Hit {
                rel,
                path,
                start_line,
                heading,
            });
        }
        if dropped > 0 {
            tracing::debug!(dropped, index_id = %self.index_id, "ask: search hits outside the OKG or gone from disk dropped");
        }
        Ok(out)
    }

    /// The documents among `hits`, in path order: one head read per file.
    ///
    /// What: [`okg_docs::documents_of`] over [`files`]; a file gone from disk
    /// is dropped. A `heading` the daemon sent for a chunk on line 1 is a
    /// title too, after the head's titles, and makes a document of a file
    /// with no front matter.
    /// Test: `super::tests::okg_index_tests::an_ordinary_ask_and_a_title_ask_walk_nothing`.
    pub fn documents(&self, hits: &[Hit]) -> Vec<Document> {
        let files = files(hits);
        let paths: Vec<PathBuf> = files.iter().map(|(_, p)| p.clone()).collect();
        let (mut docs, _) = okg_docs::documents_of(&self.okg, &paths);
        for (rel, path) in files {
            let headings: Vec<&str> = hits
                .iter()
                .filter(|h| h.rel == rel && h.start_line <= 1)
                .filter_map(|h| h.heading.as_deref())
                .collect();
            if headings.is_empty() {
                continue;
            }
            let at = match docs.iter().position(|d| d.rel == rel) {
                Some(at) => at,
                None => {
                    docs.push(Document {
                        rel,
                        titles: Vec::new(),
                        source: path,
                    });
                    docs.len() - 1
                }
            };
            for heading in headings {
                let titles = &mut docs[at].titles;
                if !titles.iter().any(|t| normalize(t) == normalize(heading)) {
                    titles.push(heading.to_string());
                }
            }
        }
        // A walk's order: path components, so `b/c.md` comes before `b.md`.
        docs.sort_by(|a, b| Path::new(&a.rel).cmp(Path::new(&b.rel)));
        docs
    }

    /// [`Self::search`] for `query`, then [`Self::documents`] off the
    /// async runtime.
    /// Test: `super::tests::okg_index_tests::an_ordinary_ask_and_a_title_ask_walk_nothing`.
    pub async fn documents_for(&self, query: &str) -> Result<Vec<Document>, Refused> {
        let hits = self.search(query, TOP_K).await?;
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.documents(&hits))
            .await
            .map_err(|e| refused(format!("the document read did not finish: {e}")))
    }

    /// The document at the OKG path `rel`: one head read of that one file,
    /// never a walk; `None` for a path outside the OKG, a symlink, or a file
    /// with no title.
    /// Test: `super::tests::save_markdown_tests::a_source_export_copies_the_doc_store_file_not_the_stale_okg_copy`.
    pub fn document_at(&self, rel: &str) -> Option<Document> {
        let rel = within(&self.okg, &self.okg, rel)?;
        let path = self.okg.join(rel);
        if path.symlink_metadata().ok()?.file_type().is_symlink() {
            return None;
        }
        okg_docs::documents_of(&self.okg, &[path])
            .0
            .into_iter()
            .next()
    }

    /// `path` under this OKG, `/`-separated, or `None` outside it.
    fn rel_of(&self, path: &Path) -> Option<String> {
        let root = std::fs::canonicalize(&self.okg).unwrap_or_else(|_| self.okg.clone());
        within(&self.okg, &root, &path.to_string_lossy())
    }

    /// Tell the index the assistant wrote `content` at `path`.
    ///
    /// Why: #13620 — the watcher batches and idles, so the assistant's own
    /// write must be searchable at once.
    /// What: `Ok(false)`, dialling nothing, when `path` is outside the OKG;
    /// else [`Self::root`], then `search.index.file.put` with the bound id
    /// and `{path: <rel>, content}`.
    /// Test: `super::tests::okg_index_tests::a_new_and_a_renamed_document_are_searchable_at_once`.
    pub async fn put(&self, path: &Path, content: &str) -> Result<bool, Refused> {
        let Some(rel) = self.rel_of(path) else {
            return Ok(false);
        };
        self.root().await?;
        let params =
            json!({ "index_id": self.index_id, "body": { "path": rel, "content": content } });
        dial(&self.okg, METHOD_FILE_PUT, params)
            .await
            .map_err(|e| refused(format!("the index did not take `{rel}`: {e:#}")))?;
        Ok(true)
    }

    /// After the assistant wrote `path`: [`Self::put`] its text when it lies
    /// under the OKG; a path outside dials and reads nothing, and a failure
    /// is logged (the watcher catches up).
    /// Test: `super::tests::okg_index_tests::a_save_outside_the_okg_dials_nothing`.
    pub async fn wrote(&self, path: &Path) {
        if self.rel_of(path).is_none() {
            return;
        }
        let put = match tokio::fs::read_to_string(path).await {
            Ok(content) => self.put(path, &content).await.map(drop),
            Err(e) => Err(refused(format!(
                "`{}` could not be read: {e}",
                path.display()
            ))),
        };
        if let Err(e) = put {
            tracing::warn!(error = %e, "ask: index not told of the assistant's write");
        }
    }

    /// Tell the index the assistant deleted `path`; `Ok(false)` outside the
    /// OKG. Test: `super::tests::okg_index_tests::a_new_and_a_renamed_document_are_searchable_at_once`.
    pub async fn remove(&self, path: &Path) -> Result<bool, Refused> {
        let Some(rel) = self.rel_of(path) else {
            return Ok(false);
        };
        self.root().await?;
        let params = json!({ "index_id": self.index_id, "body": { "path": rel } });
        dial(&self.okg, METHOD_FILE_REMOVE, params)
            .await
            .map_err(|e| refused(format!("the index did not drop `{rel}`: {e:#}")))?;
        Ok(true)
    }

    /// Tell the index the assistant moved `from` to `to`, now holding
    /// `content`: [`Self::remove`] then [`Self::put`].
    /// Test: `super::tests::okg_index_tests::a_new_and_a_renamed_document_are_searchable_at_once`.
    pub async fn rename(&self, from: &Path, to: &Path, content: &str) -> Result<bool, Refused> {
        let removed = self.remove(from).await?;
        let put = self.put(to, content).await?;
        Ok(removed || put)
    }
}

/// The distinct files of `hits`, `(rel, path)`, in path order (by
/// component, as a sorted walk visits them).
pub fn files(hits: &[Hit]) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for hit in hits {
        if !out.iter().any(|(rel, _)| *rel == hit.rel) {
            out.push((hit.rel.clone(), hit.path.clone()));
        }
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

/// `raw` as a path under the OKG, `/`-separated: relative with plain parts
/// only, or absolute under `root` (canonical) or `okg` (as spelled). `None`
/// for any other path, the OKG itself, and the bookkeeping trees.
fn within(okg: &Path, root: &Path, raw: &str) -> Option<String> {
    let path = Path::new(raw);
    let rel = if path.is_absolute() {
        path.strip_prefix(root)
            .or_else(|_| path.strip_prefix(okg))
            .ok()?
    } else {
        path
    };
    let parts = rel
        .components()
        .map(|c| match c {
            Component::Normal(p) => p.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<&str>>>()?;
    let first = parts.first()?;
    if BOOKKEEPING.contains(first) {
        return None;
    }
    Some(parts.join("/"))
}

/// One daemon call for the OKG at `okg`: the test seam's backend in tests.
#[cfg(test)]
async fn dial(okg: &Path, method: &str, params: Value) -> anyhow::Result<Value> {
    seam::call(okg, method, params).await
}

/// One daemon call on trusty-search's socket.
#[cfg(not(test))]
async fn dial(_okg: &Path, method: &str, params: Value) -> anyhow::Result<Value> {
    let socket = search_rpc::search_socket()?;
    search_rpc::call_at(&socket, method, params, RPC_TIMEOUT).await
}
