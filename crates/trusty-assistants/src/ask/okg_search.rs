//! `okg_search`: a read-only text search rooted at one instance's OKG (#11650).
//!
//! Why: the ask engine's registry holds MCP tools plus a search over the
//! instance's own OKG tree, and nothing else. trusty-code's `search_code`
//! picks an ancestor index when the OKG has none, so it is not rooted.
//! What: [`OkgSearchTool`] walks `<home>/okg` without following symlinks and
//! returns `path:line: text` for each line containing the query,
//! case-insensitively. It reads at most [`MAX_FILES_SCANNED`] files and says
//! when it stopped early; a path it could not walk or read is reported, and
//! with no hits that is an error, not "no matches" (#11650). It reads only;
//! it never writes, spawns or connects.
//! #12832: a query of several words matches a file holding all of them and,
//! with none, retries with fewer terms (`search`); a matched document's
//! title line names its source file and editor link, and a search with no
//! hit names the closest document titles.
//! Test: `super::tests::tools_tests::okg_search_finds_lines_under_the_okg_only`,
//! `super::tests::tools_tests::okg_search_rejects_an_empty_query`,
//! `super::tests::tools_tests::okg_search_reports_unreadable_paths`,
//! `super::tests::tools_tests::okg_search_stops_at_the_scan_budget`.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};

use super::okg_docs;

/// The tool's registered name.
pub const OKG_SEARCH_TOOL_NAME: &str = "okg_search";

/// Matches returned when the model does not ask for a number.
const DEFAULT_MAX_RESULTS: usize = 20;

/// Hard cap on returned matches.
const MAX_RESULTS: usize = 50;

/// Files over this size are skipped.
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// Characters kept from one matching line.
const MAX_LINE_CHARS: usize = 300;

/// How a result with no hit begins.
pub const NO_MATCHES: &str = "no matches in this assistant's OKG";

/// #12832: how a result retried with fewer terms begins.
pub const FEWER_TERMS: &str = "note: no file holds all";

/// #12832: how the line naming the closest document titles begins.
pub const CLOSEST_TITLES: &str = "closest document titles:";

/// #12832: most lines one file gives a query of several words.
const MAX_LINES_PER_FILE: usize = 3;

/// Most files one search reads (#11650). The walk stops here and says so.
/// Test: `super::tests::tools_tests::okg_search_stops_at_the_scan_budget`.
pub const MAX_FILES_SCANNED: usize = 2_000;

/// Unreadable paths named in a result; the rest are only counted.
const MAX_ERRORS_SHOWN: usize = 5;

/// File extensions searched: the OKG tree is markdown.
const EXTENSIONS: &[&str] = &["md", "markdown", "txt"];

/// Search over one instance's OKG directory.
/// Test: `super::tests::tools_tests::okg_search_finds_lines_under_the_okg_only`.
pub struct OkgSearchTool {
    root: PathBuf,
}

impl OkgSearchTool {
    /// A tool rooted at `okg_dir`. Touches no filesystem.
    pub fn new(okg_dir: impl Into<PathBuf>) -> Self {
        Self {
            root: okg_dir.into(),
        }
    }
}

#[async_trait]
impl ToolExecutor for OkgSearchTool {
    fn name(&self) -> &str {
        OKG_SEARCH_TOOL_NAME
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": OKG_SEARCH_TOOL_NAME,
                "description": "Search this assistant's own knowledge graph (OKG), \
                                case-insensitively. One word matches lines holding it; \
                                several words match files holding all of them, else the \
                                most of them. A matched document's line names its title, \
                                source file and editor link. Read-only.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Text to look for." },
                        "max_results": {
                            "type": "integer",
                            "description": "Most matches to return (default 20, at most 50)."
                        }
                    },
                    "required": ["query"]
                }
            }
        })
    }

    /// Why: #12832, Architect ruling (c): a UAT log must show whether a
    /// search returned a source.
    /// What: runs the search, then logs one debug line per call with the
    /// query, the limit, the raw arguments, the hit count and the OKG paths
    /// the hits came from; never a line's text.
    /// Test: `super::tests::writing_tests::an_okg_search_logs_its_arguments_and_returned_paths`.
    async fn execute(&self, args: Value) -> ToolResult {
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_lowercase();
        let limit = args
            .get("max_results")
            .and_then(Value::as_u64)
            .map_or(DEFAULT_MAX_RESULTS, |n| (n as usize).clamp(1, MAX_RESULTS));
        let scan = self.scan(&query, limit).await;
        let (hits, paths) = scan
            .as_ref()
            .map_or((0, &[][..]), |s| (s.hits.len(), &s.paths[..]));
        tracing::debug!(query = ?query, limit, args = %args, hits, paths = ?paths, "ask: okg_search");
        scan.map_or_else(|err| err, Scan::into_result)
    }
}

impl OkgSearchTool {
    /// The search for `query` (already lowercased), or the error result.
    async fn scan(&self, query: &str, limit: usize) -> Result<Scan, ToolResult> {
        if query.is_empty() {
            return Err(ToolResult::err("okg_search needs a non-empty `query`"));
        }
        if !self.root.is_dir() {
            return Err(ToolResult::err(format!(
                "this assistant's OKG directory `{}` does not exist",
                self.root.display()
            )));
        }
        let root = self.root.clone();
        let query = query.to_string();
        tokio::task::spawn_blocking(move || search(&root, &query, limit, MAX_FILES_SCANNED))
            .await
            .map_err(|e| ToolResult::err(format!("okg_search failed: {e}")))
    }
}

/// What one search found, and what it could not look at.
/// Test: `super::tests::tools_tests::okg_search_reports_unreadable_paths`,
/// `super::tests::tools_tests::okg_search_stops_at_the_scan_budget`.
#[derive(Debug, Default)]
struct Scan {
    /// `relpath:line: text` matches.
    hits: Vec<String>,
    /// #12832: the relpath of each file `hits` came from, in order.
    paths: Vec<String>,
    /// Files read.
    scanned: usize,
    /// The file budget ran out with files left unread.
    budget_hit: bool,
    /// Files skipped for being over [`MAX_FILE_BYTES`].
    oversize: usize,
    /// How many paths could not be walked, statted or read as UTF-8.
    unreadable: usize,
    /// The first few of those, as `path: error`.
    unreadable_shown: Vec<String>,
    /// #12832: a line put before the hits (the fewer-terms retry).
    lead: Option<String>,
    /// #12832: with no hit or a retry, the document titles closest to the query.
    closest: Vec<String>,
}

impl Scan {
    fn unreadable(&mut self, what: String) {
        self.unreadable += 1;
        if self.unreadable_shown.len() < MAX_ERRORS_SHOWN {
            self.unreadable_shown.push(what);
        }
    }

    /// The tool result. No hits plus an unreadable path is an error, never
    /// "no matches" (#11650); every other gap is stated in a note.
    fn into_result(self) -> ToolResult {
        let mut notes = Vec::new();
        if self.budget_hit {
            notes.push(format!(
                "note: the search stopped after {} files (the scan budget); \
                 files after that were not searched",
                self.scanned
            ));
        }
        if self.oversize > 0 {
            notes.push(format!(
                "note: {} files over {} bytes were not searched",
                self.oversize, MAX_FILE_BYTES
            ));
        }
        let unreadable = (self.unreadable > 0).then(|| {
            format!(
                "{} paths in this assistant's OKG could not be read: {}",
                self.unreadable,
                self.unreadable_shown.join("; ")
            )
        });
        if self.hits.is_empty() {
            if let Some(unreadable) = unreadable {
                notes.insert(0, format!("okg_search found no matches, but {unreadable}"));
                return ToolResult::err(notes.join("\n"));
            }
            notes.insert(0, NO_MATCHES.to_string());
            // #12832: a reply naming no match can name the nearest titles.
            if let Some(line) = closest_line(&self.closest) {
                notes.insert(1, line);
            }
            return ToolResult::ok(notes.join("\n"));
        }
        if let Some(unreadable) = unreadable {
            notes.push(format!("note: {unreadable}"));
        }
        let mut out: Vec<String> = self.lead.into_iter().collect();
        out.extend(closest_line(&self.closest));
        out.extend(self.hits);
        out.extend(notes);
        ToolResult::ok(out.join("\n"))
    }
}

/// Up to `limit` hits for `query` (already lowercased), reading at most
/// `budget` files.
///
/// What: a query of one word is matched as before, per line, as a substring.
/// #12832: a query of several words ([`okg_docs::terms`]) matches a file
/// holding all of them, anywhere in it ([`okg_docs::has_term`]); with no such
/// file, the files holding the most of them are returned, after a lead line
/// saying the search was retried with fewer terms. Each file gives up to
/// [`MAX_LINES_PER_FILE`] lines, most terms first, and a document whose
/// title holds those terms gets a line naming its source file and editor
/// link. With no hit, or after a retry, the closest document titles are noted.
/// Test: `super::tests::writing_tests::a_multi_word_catch_up_query_returns_every_record`,
/// `super::tests::writing_tests::a_title_query_matches_the_heading_not_the_line`,
/// `super::tests::writing_tests::a_no_match_lists_the_closest_titles`.
fn search(root: &Path, query: &str, limit: usize, budget: usize) -> Scan {
    let words = okg_docs::terms(query);
    let mut scan = Scan::default();
    if words.len() < 2 {
        walk(root, budget, &mut scan, |scan, rel, text| {
            for (n, line) in text.lines().enumerate() {
                if line.to_lowercase().contains(query) {
                    if scan.paths.last().map(String::as_str) != Some(rel) {
                        scan.paths.push(rel.to_string());
                    }
                    scan.hits.push(format!("{rel}:{}: {}", n + 1, shown(line)));
                    if scan.hits.len() >= limit {
                        return true;
                    }
                }
            }
            false
        });
    } else {
        let sources = okg_docs::Sources::load(root);
        let mut best = 0;
        let mut found: Vec<(String, Vec<String>)> = Vec::new();
        walk(root, budget, &mut scan, |_, rel, text| {
            let lower = text.to_lowercase();
            let held: Vec<String> = words
                .iter()
                .filter(|w| okg_docs::has_term(&lower, w))
                .cloned()
                .collect();
            if held.is_empty() || held.len() < best {
                return false;
            }
            if held.len() > best {
                best = held.len();
                found.clear();
            }
            found.push((rel.to_string(), file_hits(root, rel, text, &held, &sources)));
            best == words.len() && found.len() >= limit
        });
        if best > 0 && best < words.len() {
            scan.lead = Some(format!(
                "{FEWER_TERMS} {} terms ({}); searched again with fewer terms: \
                 each file below holds {best} of them",
                words.len(),
                words.join(", ")
            ));
        }
        for (rel, lines) in found {
            let room = limit.saturating_sub(scan.hits.len());
            if room == 0 {
                break;
            }
            if !lines.is_empty() {
                scan.paths.push(rel);
                scan.hits.extend(lines.into_iter().take(room));
            }
        }
    }
    if scan.hits.is_empty() || scan.lead.is_some() {
        scan.closest = okg_docs::closest_titles(query, &okg_docs::documents(root, budget));
    }
    scan
}

/// The line naming `titles`; `None` when there are none.
fn closest_line(titles: &[String]) -> Option<String> {
    let quoted: Vec<String> = titles.iter().map(|t| format!("\"{t}\"")).collect();
    (!quoted.is_empty()).then(|| format!("{CLOSEST_TITLES} {}", quoted.join(", ")))
}

/// One matching line, trimmed and cut to [`MAX_LINE_CHARS`].
fn shown(line: &str) -> String {
    line.trim().chars().take(MAX_LINE_CHARS).collect()
}

/// The result lines for one file holding the terms `held`: its document line
/// when a title holds them all, then its best [`MAX_LINES_PER_FILE`] lines
/// in file order.
fn file_hits(
    root: &Path,
    rel: &str,
    text: &str,
    held: &[String],
    sources: &okg_docs::Sources,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(head) = okg_docs::parse_head(text) {
        let doc = okg_docs::Document {
            rel: rel.to_string(),
            source: sources.source_of(&head, &root.join(rel)),
            titles: head.titles,
        };
        if let Some(title) = doc.title_with(held) {
            out.push(format!(
                "{rel}: document \"{title}\", source file {}, editor link {}",
                doc.source.display(),
                okg_docs::editor_link(&doc.source)
            ));
        }
    }
    let mut lines: Vec<(usize, usize, &str)> = text
        .lines()
        .enumerate()
        .filter_map(|(n, line)| {
            let lower = line.to_lowercase();
            let score = held
                .iter()
                .filter(|w| okg_docs::has_term(&lower, w))
                .count();
            (score > 0).then_some((score, n, line))
        })
        .collect();
    lines.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    lines.truncate(MAX_LINES_PER_FILE);
    lines.sort_by_key(|l| l.1);
    out.extend(
        lines
            .into_iter()
            .map(|(_, n, line)| format!("{rel}:{}: {}", n + 1, shown(line))),
    );
    out
}

/// Walk the searched files under `root`, reading at most `budget`, and call
/// `each(scan, relpath, text)` per file until it returns true. Walk, stat and
/// read errors, oversize files and the budget are recorded in `scan`.
fn walk(
    root: &Path,
    budget: usize,
    scan: &mut Scan,
    mut each: impl FnMut(&mut Scan, &str, &str) -> bool,
) {
    let rel = |path: &Path| okg_docs::rel_path(root, path);
    for entry in walkdir::WalkDir::new(root)
        .follow_links(false)
        .sort_by_file_name()
    {
        // #11650: a walk error is reported, not read as "no matches".
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                let path = e.path().map_or_else(|| "?".to_string(), rel);
                scan.unreadable(format!("{path}: {e}"));
                continue;
            }
        };
        let searched = entry.file_type().is_file()
            && entry
                .path()
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| EXTENSIONS.contains(&x));
        if !searched {
            continue;
        }
        let path = entry.path();
        match entry.metadata() {
            Ok(m) if m.len() > MAX_FILE_BYTES => {
                scan.oversize += 1;
                continue;
            }
            Ok(_) => {}
            Err(e) => {
                scan.unreadable(format!("{}: {e}", rel(path)));
                continue;
            }
        }
        // #11650: bound the files read, not only their size and the hits.
        if scan.scanned == budget {
            scan.budget_hit = true;
            break;
        }
        scan.scanned += 1;
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) => {
                scan.unreadable(format!("{}: {e}", rel(path)));
                continue;
            }
        };
        if each(scan, &rel(path), &text) {
            return;
        }
    }
}
