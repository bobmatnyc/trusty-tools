//! `okg_search`: a read-only text search rooted at one instance's OKG (#11650).
//!
//! Why: the ask engine's registry holds MCP tools plus a search over the
//! instance's own OKG tree, and nothing else. trusty-code's `search_code`
//! picks an ancestor index when the OKG has none, so it is not rooted.
//! What: [`OkgSearchTool`] asks this assistant's own trusty-search index
//! ([`OkgIndex`], #13620) for the files matching the query, then reads those
//! files, in path order, and returns `path:line: text` for each line
//! containing the query, case-insensitively. It never walks a folder; a
//! refused search is an error naming [`okg_index::NOT_SEARCHED`], and no
//! other index is tried. The model passes a query only, never an index id.
//! It reads at most [`MAX_FILES_SCANNED`] files and says when it stopped
//! early; a hit file it could not read is reported, and with no hits that is
//! an error, not "no matches" (#11650); a hit file gone from disk is dropped.
//! It reads only; it never writes or spawns.
//! #12832: a query of several words matches a file holding all of them and,
//! with none, retries with fewer terms (`search`); a matched document's
//! title line names its source file and editor link, and a search with no
//! hit names the closest document titles.
//! #12869: files holding fewer of the terms are kept after those holding
//! the most, while the result has room, and a limit that cuts them says so.
//! A search with no hit lists up to [`MAX_OTHER_SOURCES`] other OKG files,
//! path and first line, under [`OTHER_SOURCES`] (Architect ruling (a)).
//! Test: `super::tests::tools_tests::okg_search_finds_lines_under_the_okg_only`,
//! `super::tests::catch_up_retrieval_tests::a_catch_up_query_keeps_a_file_holding_fewer_terms`,
//! `super::tests::tools_tests::okg_search_rejects_an_empty_query`,
//! `super::tests::tools_tests::okg_search_reports_unreadable_paths`,
//! `super::tests::tools_tests::okg_search_stops_at_the_scan_budget`.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};

use super::okg_docs;
use super::okg_index::{self, OkgIndex};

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

/// #12869: how a result begins when files holding every term come first and
/// files holding fewer follow.
const MIXED_TERMS: &str = "note: not every file below holds all";

/// #12832: how the line naming the closest document titles begins.
pub const CLOSEST_TITLES: &str = "closest document titles:";

/// #12832: most lines one file gives a query of several words.
const MAX_LINES_PER_FILE: usize = 3;

/// Most files one search reads (#11650). The read stops here and says so.
/// Test: `super::tests::tools_tests::okg_search_stops_at_the_scan_budget`.
pub const MAX_FILES_SCANNED: usize = 2_000;

/// Unreadable paths named in a result; the rest are only counted.
const MAX_ERRORS_SHOWN: usize = 5;

/// #12869, Architect ruling (a): most other sources a search with no hit lists.
const MAX_OTHER_SOURCES: usize = 5;

/// #12869: the label over that list; its lines never take the hit shape.
pub const OTHER_SOURCES: &str =
    "nothing matched the query; other sources in this OKG, not search results:";

/// File extensions searched: the OKG tree is markdown.
const EXTENSIONS: &[&str] = &["md", "markdown", "txt"];

/// Search over one instance's OKG directory.
/// Test: `super::tests::tools_tests::okg_search_finds_lines_under_the_okg_only`.
pub struct OkgSearchTool {
    root: PathBuf,
    /// #13620: the one index this tool searches.
    index: OkgIndex,
}

impl OkgSearchTool {
    /// A tool rooted at `okg_dir`, searching that OKG's own index. Touches
    /// no filesystem and dials nothing.
    pub fn new(okg_dir: impl Into<PathBuf>) -> Self {
        let root = okg_dir.into();
        Self {
            index: OkgIndex::new(root.clone()),
            root,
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
                                several words match files holding any of them, those \
                                holding the most first. A matched document's line names its title, \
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
        // #13620: the files come from this assistant's own index, never a walk;
        // `index_id` or any other argument the model sends is not read.
        let hits = self
            .index
            .search(query, okg_index::TOP_K)
            .await
            .map_err(|e| ToolResult::err(format!("okg_search: {e}")))?;
        let files = okg_index::files(&hits);
        let root = self.root.clone();
        let query = query.to_string();
        tokio::task::spawn_blocking(move || search(&root, &files, &query, limit, MAX_FILES_SCANNED))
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
    /// How many hit files could not be read as UTF-8.
    unreadable: usize,
    /// The first few of those, as `path: error`.
    unreadable_shown: Vec<String>,
    /// #12832: a line put before the hits (the fewer-terms retry).
    lead: Option<String>,
    /// #12869: the note that the limit cut files holding fewer terms.
    cut: Option<String>,
    /// #12832: with no hit or a retry, the document titles closest to the query.
    closest: Vec<String>,
    /// #12869: the first [`MAX_OTHER_SOURCES`] files read, as list lines.
    others: Vec<String>,
    /// #13620: the documents among the files read, for the closest titles.
    docs: Vec<okg_docs::Document>,
}

impl Scan {
    fn unreadable(&mut self, what: String) {
        self.unreadable += 1;
        if self.unreadable_shown.len() < MAX_ERRORS_SHOWN {
            self.unreadable_shown.push(what);
        }
    }

    /// The tool result. No hits plus an unreadable path is an error, never
    /// "no matches" (#11650); every other gap is stated in a note. #12869:
    /// no hits lists the other sources read, under [`OTHER_SOURCES`].
    /// Test: `super::tests::catch_up_retrieval_tests::a_zero_hit_query_lists_other_sources_under_a_no_match_label`.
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
            let mut head: Vec<String> = closest_line(&self.closest).into_iter().collect();
            // #12869, Architect ruling (a): sources the model can open instead.
            if !self.others.is_empty() {
                head.push(OTHER_SOURCES.to_string());
                head.extend(self.others);
            }
            notes.splice(1..1, head);
            return ToolResult::ok(notes.join("\n"));
        }
        if let Some(unreadable) = unreadable {
            notes.push(format!("note: {unreadable}"));
        }
        notes.extend(self.cut);
        let mut out: Vec<String> = self.lead.into_iter().collect();
        out.extend(closest_line(&self.closest));
        out.extend(self.hits);
        out.extend(notes);
        ToolResult::ok(out.join("\n"))
    }
}

/// Up to `limit` hits for `query` (already lowercased) over `files`, the
/// search hits `(rel, path)` in path order, reading at most `budget` files.
///
/// Why: #12869, a catch-up query dropped the one file holding a deadline
/// because it held fewer of the query's words than the calendar files.
/// What: a query of one word is matched as before, per line, as a substring.
/// #12832: a query of several words ([`okg_docs::terms`]) matches each file
/// holding any of them, anywhere in it ([`okg_docs::has_term`]): see
/// [`search_terms`]. With no hit, or when no file holds every term, the
/// closest document titles are noted.
/// Test: `super::tests::writing_tests::a_multi_word_catch_up_query_returns_every_record`,
/// `super::tests::writing_tests::a_title_query_matches_the_heading_not_the_line`,
/// `super::tests::writing_tests::a_no_match_lists_the_closest_titles`,
/// `super::tests::catch_up_retrieval_tests::a_catch_up_query_keeps_a_file_holding_fewer_terms`,
/// `super::tests::catch_up_retrieval_tests::a_lower_tier_cut_by_the_limit_is_stated`,
/// `super::tests::catch_up_retrieval_tests::a_query_every_file_holds_whole_is_unchanged`.
fn search(
    root: &Path,
    files: &[(String, PathBuf)],
    query: &str,
    limit: usize,
    budget: usize,
) -> Scan {
    let words = okg_docs::terms(query);
    let mut scan = Scan::default();
    let mut retried = false;
    let sources = okg_docs::Sources::load(root);
    let read = Read {
        root,
        files,
        budget,
        sources: &sources,
    };
    if words.len() < 2 {
        read.each(&mut scan, |scan, rel, text| {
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
        retried = search_terms(&read, &words, limit, &mut scan);
    }
    if scan.hits.is_empty() || retried {
        // #13620: titles of the files read, not of a walk over the OKG.
        scan.closest = okg_docs::closest_titles(query, &scan.docs);
    }
    scan
}

/// The hits for a query of several `words` into `scan`; whether no file held
/// every word (the fewer-terms retry).
///
/// What: every file holding at least one word is kept, ordered by how many
/// it holds, most first, then in path order, up to `limit`
/// files and `limit` hits. A lead names the tiers when not every file shown
/// holds every word ([`FEWER_TERMS`] when none does, else [`MIXED_TERMS`]).
/// Files holding fewer words than the best file, cut by the limit, are
/// counted in a closing note. The read stops once `limit` files hold every
/// word, as before #12869; files after that are not read.
/// Test: `super::tests::catch_up_retrieval_tests::a_catch_up_query_keeps_a_file_holding_fewer_terms`,
/// `super::tests::catch_up_retrieval_tests::a_lower_tier_cut_by_the_limit_is_stated`.
fn search_terms(read: &Read<'_>, words: &[String], limit: usize, scan: &mut Scan) -> bool {
    let all = words.len();
    // #12869: a file holding fewer terms than the best is kept, not cleared;
    // `found` stays sorted by terms held and holds at most `limit` files,
    // since each shown file gives at least one hit.
    let mut found: Vec<(usize, String, Vec<String>)> = Vec::new();
    // Terms held by each matching file the limit left out.
    let mut dropped: Vec<usize> = Vec::new();
    read.each(scan, |_, rel, text| {
        let lower = text.to_lowercase();
        let held: Vec<String> = words
            .iter()
            .filter(|w| okg_docs::has_term(&lower, w))
            .cloned()
            .collect();
        let count = held.len();
        if count == 0 {
            return false;
        }
        if found.len() >= limit && found.last().is_some_and(|f| f.0 >= count) {
            dropped.push(count);
            return false;
        }
        let lines = file_hits(read.root, rel, text, &held, read.sources);
        if lines.is_empty() {
            return false;
        }
        let at = found.partition_point(|f| f.0 >= count);
        found.insert(at, (count, rel.to_string(), lines));
        if found.len() > limit {
            dropped.extend(found.pop().map(|f| f.0));
        }
        found.len() >= limit && found.last().is_some_and(|f| f.0 == all)
    });
    let best = found.first().map_or(0, |f| f.0);
    // (terms held, files shown) per tier, most terms first.
    let mut tiers: Vec<(usize, usize)> = Vec::new();
    for (count, rel, lines) in found {
        let room = limit.saturating_sub(scan.hits.len());
        if room == 0 {
            dropped.push(count);
            continue;
        }
        match tiers.last_mut() {
            Some(tier) if tier.0 == count => tier.1 += 1,
            _ => tiers.push((count, 1)),
        }
        scan.paths.push(rel);
        scan.hits.extend(lines.into_iter().take(room));
    }
    scan.lead = lead(words, best, &tiers);
    let cut = dropped.iter().filter(|&&c| c < best).count();
    if cut > 0 {
        let (files, are) = if cut == 1 {
            ("file holds", "is")
        } else {
            ("files hold", "are")
        };
        scan.cut = Some(format!(
            "note: {cut} more {files} fewer of the terms and {are} not shown: \
             the result limit of {limit} was reached"
        ));
    }
    best > 0 && best < all
}

/// The line before the hits of a query of several `words` whose best file
/// holds `best` of them, given the shown `tiers`; `None` when every shown
/// file holds every word.
fn lead(words: &[String], best: usize, tiers: &[(usize, usize)]) -> Option<String> {
    let all = words.len();
    let list = words.join(", ");
    let named = || {
        let named: Vec<String> = tiers
            .iter()
            .map(|&(held, files)| {
                let files = if files == 1 {
                    "1 file holds".to_string()
                } else {
                    format!("{files} files hold")
                };
                let held = if held == all {
                    format!("all {all}")
                } else {
                    held.to_string()
                };
                format!("{files} {held} of them")
            })
            .collect();
        named.join(", ")
    };
    match tiers {
        [] => None,
        [_] if best == all => None,
        [_] => Some(format!(
            "{FEWER_TERMS} {all} terms ({list}); searched again with fewer terms: \
             each file below holds {best} of them"
        )),
        _ if best == all => Some(format!(
            "{MIXED_TERMS} {all} terms ({list}); most held first: {}",
            named()
        )),
        _ => Some(format!(
            "{FEWER_TERMS} {all} terms ({list}); searched again with fewer terms, \
             most held first: {}",
            named()
        )),
    }
}

/// The line naming `titles`; `None` when there are none.
fn closest_line(titles: &[String]) -> Option<String> {
    let quoted: Vec<String> = titles.iter().map(|t| format!("\"{t}\"")).collect();
    (!quoted.is_empty()).then(|| format!("{CLOSEST_TITLES} {}", quoted.join(", ")))
}

/// The first non-blank line of `text` after any front matter, cut like a
/// hit line; `(empty)` when there is none.
fn first_line(text: &str) -> String {
    let mut lines = text.lines();
    if text.starts_with("---\n") {
        lines.next();
        for line in lines.by_ref() {
            if matches!(line.trim_end(), "---" | "...") {
                break;
            }
        }
    }
    lines
        .find(|l| !l.trim().is_empty())
        .map_or_else(|| "(empty)".to_string(), shown)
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

/// The hit files one search reads.
struct Read<'a> {
    root: &'a Path,
    /// `(rel, path)`, in path order.
    files: &'a [(String, PathBuf)],
    budget: usize,
    sources: &'a okg_docs::Sources,
}

impl Read<'_> {
    /// Read the hit files, at most `budget`, and call `each(scan, relpath,
    /// text)` per file until it returns true. Read errors, oversize files and
    /// the budget are recorded in `scan`; a file gone from disk is dropped
    /// (#13620 condition A). One open per file, no other stat.
    fn each(&self, scan: &mut Scan, mut each: impl FnMut(&mut Scan, &str, &str) -> bool) {
        for (rel, path) in self.files {
            let searched = Path::new(rel)
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| EXTENSIONS.contains(&x));
            if !searched {
                continue;
            }
            // #11650: bound the files read, not only their size and the hits.
            if scan.scanned == self.budget {
                scan.budget_hit = true;
                break;
            }
            let text = match read_text(path) {
                Ok(Some(text)) => text,
                Ok(None) => {
                    scan.oversize += 1;
                    continue;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    scan.scanned += 1;
                    scan.unreadable(format!("{rel}: {e}"));
                    continue;
                }
            };
            scan.scanned += 1;
            if scan.others.len() < MAX_OTHER_SOURCES {
                scan.others
                    .push(format!("- {rel}, first line: {}", first_line(&text)));
            }
            if let Some(head) = okg_docs::parse_head(&text).filter(|h| !h.titles.is_empty()) {
                scan.docs.push(okg_docs::Document {
                    rel: rel.clone(),
                    source: self.sources.source_of(&head, path),
                    titles: head.titles,
                });
            }
            if each(scan, rel, &text) {
                return;
            }
        }
    }
}

/// `path` as UTF-8 text; `None` when it is over [`MAX_FILE_BYTES`]. One
/// open, no separate stat.
fn read_text(path: &Path) -> std::io::Result<Option<String>> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Ok(None);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}
