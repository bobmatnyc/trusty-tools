//! Doc-store scanner — a directory of text files into [`SourceItem`]s.
//!
//! Why: the doc-store fetcher is pure filesystem work, so it belongs in this
//! deterministic crate rather than behind a network client. Its idempotency key
//! is a real content hash (path alone cannot detect an edit, and mtime lies
//! across checkouts and syncs), so an unchanged file skips and an edited file
//! re-ingests. Binary files must degrade gracefully — a PDF or a JPEG in the
//! corpus is a normal occurrence, not a run-ending error.
//!
//! What: [`scan`] walks the directory in sorted order, filters by extension,
//! rejects non-UTF-8 content as binary, hashes the bytes, and splits oversized
//! documents into deterministic part-items so no single entity becomes
//! unreadable. Every item carries its relative path as the ledger key, so the
//! scan is reproducible on any machine. An item's name is its path minus the
//! extension; #12453: when files share that stem's slug, each keeps its
//! extension instead (see [`name_bases`], SPEC-OKF-01 §2.9).
//!
//! [`scan_excluding`] adds an operator exclude list (#12453): a basename
//! glob that names a directory prunes it without descending; one that names a
//! file skips it. [`scan`] is `scan_excluding` with no list, so its callers
//! see the walk they always saw.
//!
//! #12719: a dot-directory or dotfile below the root is pruned the same way,
//! before the walk enters it; the root itself is never pruned.
//!
//! #12832: a Markdown file's own front matter becomes the item's front
//! matter, and its `title` the item title (see [`file_doc`]).
//!
//! Test: `scan_is_deterministic_and_hashes_content`, `binary_files_are_skipped`,
//! `a_front_matter_title_becomes_the_item_title`,
//! `edit_changes_the_fingerprint`, `large_file_chunks_deterministically`,
//! `excluded_dirs_are_pruned_and_globs_skip_files`,
//! `an_empty_exclude_list_scans_like_scan`, `a_bad_exclude_pattern_is_refused`,
//! `a_dot_directory_below_the_root_is_never_entered`,
//! `dot_pruning_keeps_the_ingested_set`, `a_dot_named_root_is_still_walked`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use globset::GlobSet;
use serde::Serialize;
use serde_yaml::{Mapping, Value};
use sha2::{Digest, Sha256};
use walkdir::{DirEntry, WalkDir};

use crate::OkfError;
use crate::build::ingest::SourceItem;
use crate::build::policy::DocStorePolicy;
use crate::bundle::paths::io_err;
use crate::extract::MARKDOWN_EXTENSIONS;
use crate::format::concept::slugify;
use crate::format::frontmatter;
use crate::format::raw::split_raw;

/// Extensions treated as text when a source names none.
pub const DEFAULT_EXTENSIONS: &[&str] = &[
    "md", "markdown", "mdx", "txt", "text", "rst", "org", "adoc", "csv", "tsv", "json", "yaml",
    "yml", "toml", "ini", "log", "html", "htm", "tex",
];

/// Characters per entity before a document is split into parts.
pub const DEFAULT_CHUNK_CHARS: usize = 20_000;

/// Hard ceiling on a single file read, so one pathological file cannot exhaust
/// memory during a bulk walk.
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// What a doc-store walk found, including everything it declined to ingest.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ScanOutcome {
    /// Items ready for the ingest engine, in deterministic path order.
    #[serde(skip)]
    pub items: Vec<SourceItem>,
    /// Files present but not text (binary, or undecodable), relative paths.
    pub skipped_binary: Vec<String>,
    /// Files whose extension is not in the accepted set.
    pub skipped_extension: usize,
    /// Files that could not be read at all, with the reason.
    pub errors: Vec<String>,
    /// #12746: the same files as `errors`, each named by its relative path
    /// and a reason kind, never its content.
    pub unreadable: Vec<UnreadableFile>,
    /// #12453: files whose name matched an exclude pattern.
    pub excluded_files: usize,
    /// #12453: directories whose name matched an exclude pattern; none of
    /// their contents was walked.
    pub excluded_dirs: usize,
}

/// One file a doc-store walk could not read (#12746).
///
/// Why: an unreadable count alone left the operator unable to find the
/// file; the free-text `errors` entry carries an absolute path.
/// What: the path relative to the scanned root, and a reason kind:
/// `too_large` (over the scan's byte limit), `permission_denied` or
/// `io_error`.
/// Test: `an_unreadable_file_is_named_with_its_reason_kind`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnreadableFile {
    /// The file's path relative to the scanned root.
    pub path: String,
    /// `too_large`, `permission_denied` or `io_error`.
    pub reason: String,
}

/// Walk a doc-store directory into [`SourceItem`]s.
///
/// Why/What: see the module doc. `extensions` empty means [`DEFAULT_EXTENSIONS`].
///
/// `policy` is the READ-side confinement gate and is applied HERE, at the point
/// the filesystem is actually touched, rather than only at the tool boundary —
/// so a `registry.toml` row that was hand-edited (or written before the policy
/// existed) to point at `~/.ssh` is still refused on every later run.
/// Test: the tests in this module, plus `policy::tests`.
pub fn scan(
    dir: &Path,
    extensions: &[String],
    recursive: bool,
    chunk_chars: usize,
    policy: &DocStorePolicy,
) -> Result<ScanOutcome, OkfError> {
    scan_excluding(dir, extensions, recursive, chunk_chars, policy, &[])
}

/// [`scan`] with an operator exclude list (#12453).
///
/// Why: a real document root carries vendored trees (`node_modules`,
/// `site-packages`, `__pycache__`) and generated text (`requirements*.txt`)
/// that would flood the graph with noise; walking them only to drop each file
/// is also the slow part of a large root.
/// What: each pattern is a glob over one path component's NAME, never a path
/// (a `/` is refused). A matching directory is pruned before the walk enters
/// it and counted in `excluded_dirs`; a matching file is counted in
/// `excluded_files`. The root itself is never matched. An empty list is
/// exactly [`scan`]. An invalid pattern is an [`OkfError::Parse`] before any
/// read. #12719: any other entry below the root whose name starts with '.'
/// is pruned uncounted, so the walk never enters a dot-directory.
/// Test: `excluded_dirs_are_pruned_and_globs_skip_files`,
/// `an_empty_exclude_list_scans_like_scan`, `a_bad_exclude_pattern_is_refused`,
/// `a_dot_directory_below_the_root_is_never_entered`,
/// `dot_pruning_keeps_the_ingested_set`, `a_dot_named_root_is_still_walked`.
pub fn scan_excluding(
    dir: &Path,
    extensions: &[String],
    recursive: bool,
    chunk_chars: usize,
    policy: &DocStorePolicy,
    exclude: &[String],
) -> Result<ScanOutcome, OkfError> {
    let exclude = exclude_set(exclude)?;
    // Walk the RESOLVED path the policy returned, never the caller's spelling.
    let dir = &policy.permit(dir)?;
    let accepted: Vec<String> = if extensions.is_empty() {
        DEFAULT_EXTENSIONS.iter().map(|e| e.to_string()).collect()
    } else {
        extensions
            .iter()
            .map(|e| e.trim_start_matches('.').to_lowercase())
            .collect()
    };
    let chunk_chars = chunk_chars.max(1_000);

    let mut outcome = ScanOutcome::default();
    // #12453: every text file is read before any is named, so a stem that
    // two files share is known when their items are built.
    let mut texts: Vec<(String, String, String, Option<String>)> = Vec::new();
    // `follow_links(false)` is WalkDir's default, but it is pinned here because
    // it is LOAD-BEARING for confinement: `DocStorePolicy` authorises the root,
    // and this is what stops a symlink INSIDE that root from walking the scan
    // back out to `~/.ssh` or `/etc`. A refactor that flipped it would silently
    // reopen the hole the policy exists to close.
    let walker = WalkDir::new(dir)
        .follow_links(false)
        .max_depth(if recursive { usize::MAX } else { 1 })
        .sort_by_file_name();

    let (mut excluded_files, mut excluded_dirs) = (0usize, 0usize);
    let keep = |entry: &DirEntry| {
        if entry.depth() == 0 {
            return true;
        }
        if let Some(set) = exclude.as_ref()
            && set.is_match(Path::new(entry.file_name()))
        {
            if entry.file_type().is_dir() {
                excluded_dirs += 1;
            } else {
                excluded_files += 1;
            }
            return false;
        }
        // #12719: prune dot-directories (and dotfiles) here so the walk
        // never enters them; the per-file rule below only filtered after.
        !entry.file_name().to_string_lossy().starts_with('.')
    };
    for entry in walker.into_iter().filter_entry(keep).filter_map(Result::ok) {
        let path = entry.path();
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(rel) = path.strip_prefix(dir) else {
            continue;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        // Dotfiles and dot-directories are tooling, not corpus. #12719: `keep`
        // already pruned them; this stays as a guard on the relative path.
        if rel.starts_with('.') || rel.contains("/.") {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        if !accepted.iter().any(|a| a == &ext) {
            outcome.skipped_extension += 1;
            continue;
        }

        match read_text(path) {
            Ok(Some((text, fingerprint))) => {
                let timestamp = modified_iso(path);
                texts.push((rel, text, fingerprint, timestamp));
            }
            Ok(None) => outcome.skipped_binary.push(rel),
            Err((reason, e)) => {
                outcome.errors.push(format!("{rel}: {e}"));
                // #12746: name the file and its reason kind for the operator.
                outcome.unreadable.push(UnreadableFile {
                    path: rel,
                    reason: reason.to_string(),
                });
            }
        }
    }
    // #12453: a stem another file shares keeps its extension (§2.9).
    let rels: Vec<&str> = texts.iter().map(|t| t.0.as_str()).collect();
    let bases = name_bases(&rels);
    for ((rel, text, fingerprint, timestamp), base) in texts.iter().zip(&bases) {
        // #12832: a Markdown file's own front matter is the item's, not body text.
        let doc = file_doc(rel, base, text);
        outcome.items.extend(chunk_items(
            rel,
            base,
            &doc,
            fingerprint,
            timestamp.as_deref(),
            chunk_chars,
        ));
    }
    outcome.excluded_files = excluded_files;
    outcome.excluded_dirs = excluded_dirs;
    Ok(outcome)
}

/// Check an exclude list the way [`scan_excluding`] will, before any write.
///
/// Why (#12453): a caller that registers a source before scanning refuses a
/// bad pattern before the registry changes.
/// Test: `a_bad_exclude_pattern_is_refused`.
pub fn validate_excludes(patterns: &[String]) -> Result<(), OkfError> {
    exclude_set(patterns).map(|_| ())
}

/// The compiled exclude list, or `None` when it is empty.
///
/// Why: a pattern is matched against one name, so a `/` in it could never
/// match and would silently exclude nothing; refusing it says so.
/// Test: `a_bad_exclude_pattern_is_refused`.
fn exclude_set(patterns: &[String]) -> Result<Option<GlobSet>, OkfError> {
    if patterns.is_empty() {
        return Ok(None);
    }
    if let Some(bad) = patterns
        .iter()
        .find(|p| p.trim().is_empty() || p.contains('/') || p.contains('\\'))
    {
        return Err(OkfError::Parse {
            path: std::path::PathBuf::from(bad),
            line: None,
            message: "an exclude pattern matches one file or directory name; \
                      it must be non-empty and hold no path separator"
                .to_string(),
        });
    }
    crate::import::glob_set(patterns).map(Some)
}

/// A read failure: its [`UnreadableFile::reason`] kind and the error.
type ReadFailure = (&'static str, OkfError);

/// The reason kind of an I/O error (#12746).
fn io_kind(e: &std::io::Error) -> &'static str {
    match e.kind() {
        std::io::ErrorKind::PermissionDenied => "permission_denied",
        _ => "io_error",
    }
}

/// Read a file as UTF-8 text plus its content hash, or `None` when binary.
fn read_text(path: &Path) -> Result<Option<(String, String)>, ReadFailure> {
    let failed = |e: std::io::Error| (io_kind(&e), io_err(path, e));
    let len = std::fs::metadata(path).map_err(failed)?.len();
    if len > MAX_FILE_BYTES {
        let e = std::io::Error::other(format!(
            "file is {len} bytes, over the {MAX_FILE_BYTES}-byte scan limit"
        ));
        return Err(("too_large", io_err(path, e)));
    }
    let bytes = std::fs::read(path).map_err(failed)?;
    // A NUL byte is the classic binary tell and catches UTF-16 too, which would
    // otherwise decode as text-with-nulls and produce an unreadable entity.
    if bytes.contains(&0) {
        return Ok(None);
    }
    let Ok(text) = String::from_utf8(bytes.clone()) else {
        return Ok(None);
    };
    let fingerprint = format!("sha256:{:x}", Sha256::digest(&bytes));
    Ok(Some((text, fingerprint)))
}

/// Split one document into deterministic part-items.
///
/// Why: a 200 KB export as a single entity is unreadable and unusable for
/// retrieval, but chunking must not break idempotency — so every chunk carries
/// the WHOLE file's hash as its fingerprint (any edit re-ingests every part) and
/// a positional item id (`<rel>#<n>`) so parts dedupe independently and a file
/// that shrinks leaves its surplus parts detectable as vanished.
/// What: splits on blank lines at the chunk boundary, falling back to a hard cut
/// when a single paragraph exceeds the budget. `stem` is the name the items
/// derive from (see [`name_bases`]); `doc` gives the text, title and front
/// matter (see [`file_doc`]).
/// Test: `large_file_chunks_deterministically`.
fn chunk_items(
    rel: &str,
    stem: &str,
    doc: &FileDoc<'_>,
    fingerprint: &str,
    timestamp: Option<&str>,
    chunk_chars: usize,
) -> Vec<SourceItem> {
    let chunks = split_chunks(doc.body, chunk_chars);
    let total = chunks.len();

    chunks
        .into_iter()
        .enumerate()
        .map(|(i, body)| {
            let (item_id, name, title) = if total == 1 {
                (rel.to_string(), stem.to_string(), doc.title.clone())
            } else {
                (
                    format!("{rel}#{i}"),
                    format!("{stem} part {}", i + 1),
                    format!("{} (part {} of {total})", doc.title, i + 1),
                )
            };
            let mut fields = BTreeMap::new();
            fields.insert("source_path".to_string(), rel.to_string());
            if total > 1 {
                fields.insert("part".to_string(), format!("{} of {total}", i + 1));
            }
            SourceItem {
                item_id,
                fingerprint: fingerprint.to_string(),
                name,
                title,
                timestamp: timestamp.map(str::to_string),
                body,
                fields,
                // #12832: the file's own front matter, as import splits it (§2.14).
                frontmatter: doc.fields.clone(),
                // A content hash is a real change signal, so never volatile.
                volatile: false,
            }
        })
        .collect()
}

/// One file's text with its own front matter split out (#12832).
struct FileDoc<'a> {
    /// What the items carry: the text after the file's own front matter,
    /// byte for byte, or the whole text.
    body: &'a str,
    /// The item title: the front matter `title`, else the name base.
    title: String,
    /// The file's own front matter, `title` removed when it became the title.
    fields: Mapping,
}

/// Split a Markdown file's own front matter from its text (#12832).
///
/// Why: the scan kept a file's front matter in the body, so the stored
/// concept nested a second front-matter block and took the file stem as its
/// title; a by-title lookup for the front matter `title` found nothing.
/// What: for an `md`, `markdown` or `mdx` file whose leading `---` block
/// parses as a YAML mapping ([`split_raw`], [`frontmatter::parse`]), the body
/// is every byte after the closing fence; a non-empty string `title`, trimmed,
/// is the title; every other key stays as the item's front matter, which the
/// engine checks (§2.13.1). Any other file, or a block that does not parse,
/// keeps its whole text and `base` as title, as before. The title order is
/// import's (§2.14): front matter `title`, then the file name. A `#` heading
/// stays in the body, where the title lookup already reads it.
/// Test: `a_front_matter_title_becomes_the_item_title`,
/// `a_file_without_front_matter_keeps_its_stem_title`,
/// `front_matter_handling_leaves_the_body_unchanged`.
fn file_doc<'a>(rel: &str, base: &str, text: &'a str) -> FileDoc<'a> {
    let plain = || FileDoc {
        body: text,
        title: base.to_string(),
        fields: Mapping::new(),
    };
    let ext = rel
        .rsplit_once('.')
        .map_or(String::new(), |(_, e)| e.to_lowercase());
    if !MARKDOWN_EXTENSIONS.contains(&ext.as_str()) {
        return plain();
    }
    let Some((end, inner)) = split_raw(text) else {
        return plain();
    };
    let Ok(Value::Mapping(mut fields)) = frontmatter::parse(&text[inner]) else {
        return plain();
    };
    let title = match fields.remove(Value::String("title".into())) {
        Some(Value::String(t)) if !t.trim().is_empty() => t.trim().to_string(),
        Some(other) => {
            // Not a usable title: kept, and quarantined by the engine.
            fields.insert(Value::String("title".into()), other);
            base.to_string()
        }
        None => base.to_string(),
    };
    FileDoc {
        body: &text[end..],
        title,
        fields,
    }
}

/// A relative path minus its extension.
fn stem(rel: &str) -> &str {
    rel.rsplit_once('.').map(|(s, _)| s).unwrap_or(rel)
}

/// The base name each file's items derive from, one per `rels` entry (#12453).
///
/// Why: `notes.md` and `notes.txt` slug to one concept path, and §2.9 refuses
/// every item of a colliding group, so both files were dropped from the
/// store. Keeping the extension in the name of such files only (`notes.md` →
/// `notes-md`) separates them and leaves every other file's path as it was,
/// so an existing store moves nothing. That kept name can equal the bare slug
/// of a third file (`notes-md.txt`), which ingested before; the third file
/// keeps its name and the extension-kept one yields.
/// What: a file whose stem slug no other file shares keeps its stem; those
/// slugs are reserved. Every other file takes its full path; while that slugs
/// to a reserved name, the extension is appended once more (`notes.md` →
/// `notes-md-md`). The result depends on the set of paths only, never on walk
/// order. A ledger record still pins the path an item was first written to
/// (§2.13). A collision this does not resolve (`a b.md`, `a-b.md`) is still
/// refused by the ingest engine.
/// Test: `same_stem_files_of_different_extensions_all_ingest_once`,
/// `an_extension_kept_name_yields_to_a_bare_slug_it_equals`,
/// `an_existing_concept_keeps_its_path_when_a_same_stem_file_arrives`,
/// `a_collision_the_extension_cannot_resolve_is_still_refused`.
fn name_bases(rels: &[&str]) -> Vec<String> {
    let bare: Vec<String> = rels.iter().map(|r| slugify(stem(r))).collect();
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    for slug in &bare {
        *count.entry(slug.as_str()).or_default() += 1;
    }
    let reserved: BTreeSet<&str> = count
        .iter()
        .filter(|(_, n)| **n == 1)
        .map(|(slug, _)| *slug)
        .collect();
    rels.iter()
        .zip(&bare)
        .map(|(rel, slug)| {
            if reserved.contains(slug.as_str()) {
                return stem(rel).to_string();
            }
            let mut base = rel.to_string();
            // #12453: each step lengthens the slug unless the extension has
            // no alphanumeric character, so the bound only stops that case.
            if let Some((_, ext)) = rel.rsplit_once('.') {
                for _ in 0..=reserved.len() {
                    if !reserved.contains(slugify(&base).as_str()) {
                        break;
                    }
                    base = format!("{base}.{ext}");
                }
            }
            base
        })
        .collect()
}

/// Cut `text` into chunks of at most `budget` chars, preferring blank-line breaks.
fn split_chunks(text: &str, budget: usize) -> Vec<String> {
    if text.chars().count() <= budget {
        return vec![text.to_string()];
    }
    let mut out = Vec::new();
    let mut current = String::new();
    for para in text.split("\n\n") {
        let para_len = para.chars().count();
        if !current.is_empty() && current.chars().count() + para_len + 2 > budget {
            out.push(std::mem::take(&mut current));
        }
        if para_len > budget {
            // A single oversized paragraph: hard-cut it on char boundaries.
            let chars: Vec<char> = para.chars().collect();
            for slice in chars.chunks(budget) {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
                out.push(slice.iter().collect());
            }
            continue;
        }
        if !current.is_empty() {
            current.push_str("\n\n");
        }
        current.push_str(para);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// A file's mtime as an ISO-8601 UTC timestamp, when the platform reports one.
fn modified_iso(path: &Path) -> Option<String> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let secs = modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    let dt = chrono::DateTime::from_timestamp(secs as i64, 0)?;
    Some(dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A policy that permits exactly the fixture directory.
    fn policy(tmp: &tempfile::TempDir) -> DocStorePolicy {
        DocStorePolicy::new(vec![tmp.path().canonicalize().unwrap()])
    }

    fn seed(files: &[(&str, &[u8])]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        for (rel, bytes) in files {
            let path = tmp.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
        }
        tmp
    }

    /// Why: the walk order and the fingerprints ARE the idempotency contract —
    /// two scans of an untouched tree must be identical.
    /// What: scans a nested corpus twice and asserts the item lists match, are
    /// path-sorted, carry content hashes, and record provenance.
    /// Test: self-contained.
    #[test]
    fn scan_is_deterministic_and_hashes_content() {
        let tmp = seed(&[
            ("b.md", b"beta"),
            ("a.txt", b"alpha"),
            ("nested/c.md", b"gamma"),
            ("skipme.png", b"not-text-by-extension"),
            (".hidden/d.md", b"hidden"),
        ]);
        let first = scan(tmp.path(), &[], true, DEFAULT_CHUNK_CHARS, &policy(&tmp)).unwrap();
        let second = scan(tmp.path(), &[], true, DEFAULT_CHUNK_CHARS, &policy(&tmp)).unwrap();
        assert_eq!(first.items, second.items, "scan must be deterministic");

        let ids: Vec<&str> = first.items.iter().map(|i| i.item_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["a.txt", "b.md", "nested/c.md"],
            "sorted, dotdirs skipped"
        );
        assert_eq!(
            first.skipped_extension, 1,
            "the .png is filtered by extension"
        );
        assert!(first.items[0].fingerprint.starts_with("sha256:"));
        assert_eq!(
            first.items[2].fields.get("source_path").map(String::as_str),
            Some("nested/c.md")
        );
        assert_eq!(
            first.items[2].name, "nested/c",
            "name derives from the rel path"
        );

        // Non-recursive must stay at depth 1.
        let flat = scan(tmp.path(), &[], false, DEFAULT_CHUNK_CHARS, &policy(&tmp)).unwrap();
        assert_eq!(flat.items.len(), 2);
    }

    /// Why: a binary file in the corpus is normal; it must be reported and
    /// stepped over, never crash the walk or produce a garbage entity.
    /// What: seeds a NUL-bearing and an invalid-UTF-8 file with text extensions
    /// alongside a good one; asserts only the good one becomes an item.
    /// Test: self-contained.
    #[test]
    fn binary_files_are_skipped() {
        let tmp = seed(&[
            ("good.md", b"readable"),
            ("nulls.txt", b"pdf\x00\x01binary"),
            ("badutf.txt", &[0xff, 0xfe, 0x41, 0x42]),
        ]);
        let out = scan(tmp.path(), &[], true, DEFAULT_CHUNK_CHARS, &policy(&tmp)).unwrap();
        assert_eq!(out.items.len(), 1);
        assert_eq!(out.items[0].item_id, "good.md");
        assert_eq!(
            out.skipped_binary,
            vec!["badutf.txt".to_string(), "nulls.txt".to_string()],
            "both binaries surfaced by name"
        );
        assert!(out.errors.is_empty(), "binary content is not an error");
    }

    /// Why (#12746): an unreadable file must be findable without its content.
    /// What: a file over the byte limit is named by its relative path with
    /// reason `too_large`, beside its `errors` entry; a readable file is not.
    /// Test: self-contained.
    #[test]
    fn an_unreadable_file_is_named_with_its_reason_kind() {
        let big = vec![b'x'; MAX_FILE_BYTES as usize + 1];
        let tmp = seed(&[("good.md", b"readable"), ("sub/big.md", big.as_slice())]);
        let out = scan(tmp.path(), &[], true, DEFAULT_CHUNK_CHARS, &policy(&tmp)).unwrap();
        assert_eq!(out.items.len(), 1);
        assert_eq!(
            out.unreadable,
            vec![UnreadableFile {
                path: "sub/big.md".to_string(),
                reason: "too_large".to_string(),
            }]
        );
        assert_eq!(out.errors.len(), 1, "{:?}", out.errors);
    }

    /// Why: change detection must be content-based — the whole point of hashing
    /// rather than trusting a path or an mtime.
    /// What: scans, edits one file, rescans, and asserts only that file's
    /// fingerprint moved.
    /// Test: self-contained.
    #[test]
    fn edit_changes_the_fingerprint() {
        let tmp = seed(&[("a.md", b"before"), ("b.md", b"stable")]);
        let before = scan(tmp.path(), &[], true, DEFAULT_CHUNK_CHARS, &policy(&tmp)).unwrap();
        std::fs::write(tmp.path().join("a.md"), b"after").unwrap();
        let after = scan(tmp.path(), &[], true, DEFAULT_CHUNK_CHARS, &policy(&tmp)).unwrap();

        assert_ne!(
            before.items[0].fingerprint, after.items[0].fingerprint,
            "a.md changed"
        );
        assert_eq!(
            before.items[1].fingerprint, after.items[1].fingerprint,
            "b.md did not"
        );
        assert_eq!(
            before.items[0].item_id, after.items[0].item_id,
            "id is stable"
        );
    }

    /// Why: chunking must not break the ledger — every part of one file shares
    /// the file's hash so any edit re-ingests all parts, and part ids are
    /// positional so they dedupe independently.
    /// What: chunks a multi-paragraph document under a small budget and asserts
    /// ids, shared fingerprint, and reproducibility.
    /// Test: self-contained.
    #[test]
    fn large_file_chunks_deterministically() {
        let para = "x".repeat(60);
        let body = vec![para.as_str(); 40].join("\n\n");
        let tmp = seed(&[("big.md", body.as_bytes())]);

        let out = scan(tmp.path(), &[], true, 1_000, &policy(&tmp)).unwrap();
        assert!(
            out.items.len() > 1,
            "expected a split; got {}",
            out.items.len()
        );
        let ids: Vec<&str> = out.items.iter().map(|i| i.item_id.as_str()).collect();
        assert_eq!(ids[0], "big.md#0");
        assert_eq!(ids[1], "big.md#1");
        let fp = &out.items[0].fingerprint;
        assert!(
            out.items.iter().all(|i| &i.fingerprint == fp),
            "all parts share the whole-file hash"
        );
        assert_eq!(out.items[0].name, "big part 1");
        assert!(out.items[0].fields.contains_key("part"));

        // Reassembling the parts must lose nothing.
        let joined: String = out
            .items
            .iter()
            .map(|i| i.body.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        assert_eq!(joined.chars().filter(|c| *c == 'x').count(), 40 * 60);
        assert_eq!(
            out.items,
            scan(tmp.path(), &[], true, 1_000, &policy(&tmp))
                .unwrap()
                .items
        );
    }

    fn names(patterns: &[&str]) -> Vec<String> {
        patterns.iter().map(|p| p.to_string()).collect()
    }

    /// Why (#12453): vendored trees and generated lists are noise, and an
    /// excluded directory must not be walked at all.
    /// What: excludes two directory names and a file glob; asserts no item
    /// and no skip count comes from inside the pruned trees (their `.pyc` and
    /// `.js` files would raise `skipped_extension` if walked), and the counts.
    /// Test: self-contained.
    #[test]
    fn excluded_dirs_are_pruned_and_globs_skip_files() {
        let tmp = seed(&[
            ("keep.md", b"keep"),
            ("requirements.txt", b"pkg==1"),
            ("requirements-dev.txt", b"pkg==2"),
            ("sub/notes.txt", b"notes"),
            ("sub/__pycache__/mod.pyc", b"bytecode"),
            ("sub/__pycache__/stale.md", b"stale"),
            ("node_modules/lib/index.js", b"js"),
            ("node_modules/README.md", b"vendored"),
        ]);
        let exclude = names(&["requirements*.txt", "__pycache__", "node_modules"]);
        let out = scan_excluding(
            tmp.path(),
            &[],
            true,
            DEFAULT_CHUNK_CHARS,
            &policy(&tmp),
            &exclude,
        )
        .unwrap();
        let ids: Vec<&str> = out.items.iter().map(|i| i.item_id.as_str()).collect();
        assert_eq!(ids, vec!["keep.md", "sub/notes.txt"]);
        assert_eq!(out.excluded_files, 2, "both requirements lists");
        assert_eq!(out.excluded_dirs, 2, "__pycache__ and node_modules");
        assert_eq!(out.skipped_extension, 0, "pruned trees were never walked");
    }

    /// Why (#12453): the model tool calls `scan`; an empty exclude list must
    /// leave its walk exactly as it was.
    /// What: scans one tree with `scan` and with `scan_excluding(.., &[])` and
    /// asserts the outcomes are equal and nothing counts as excluded.
    /// Test: self-contained.
    #[test]
    fn an_empty_exclude_list_scans_like_scan() {
        let tmp = seed(&[
            ("a.md", b"alpha"),
            ("requirements.txt", b"pkg==1"),
            ("node_modules/x.md", b"x"),
        ]);
        let plain = scan(tmp.path(), &[], true, DEFAULT_CHUNK_CHARS, &policy(&tmp)).unwrap();
        let empty = scan_excluding(
            tmp.path(),
            &[],
            true,
            DEFAULT_CHUNK_CHARS,
            &policy(&tmp),
            &[],
        )
        .unwrap();
        assert_eq!(plain, empty);
        assert_eq!(plain.items.len(), 3);
        assert_eq!((plain.excluded_files, plain.excluded_dirs), (0, 0));
    }

    /// Why (#12453): a pattern with a path separator could never match a
    /// name, so it would exclude nothing without saying so.
    /// What: a `/` pattern, an empty pattern and an invalid glob each fail
    /// with a parse error.
    /// Test: self-contained.
    #[test]
    fn a_bad_exclude_pattern_is_refused() {
        let tmp = seed(&[("a.md", b"alpha")]);
        for bad in ["sub/node_modules", " ", "[unclosed"] {
            let err = scan_excluding(
                tmp.path(),
                &[],
                true,
                DEFAULT_CHUNK_CHARS,
                &policy(&tmp),
                &names(&[bad]),
            )
            .unwrap_err();
            assert!(matches!(err, OkfError::Parse { .. }), "{bad:?}: {err}");
            assert!(validate_excludes(&names(&[bad])).is_err(), "{bad:?}");
        }
        assert!(validate_excludes(&names(&["node_modules", "*.lock"])).is_ok());
    }

    /// The single item a one-file scan of `files` yields for `rel`.
    fn only_item(files: &[(&str, &[u8])], rel: &str) -> SourceItem {
        let tmp = seed(files);
        let out = scan(tmp.path(), &[], true, DEFAULT_CHUNK_CHARS, &policy(&tmp)).unwrap();
        out.items
            .into_iter()
            .find(|i| i.item_id == rel)
            .unwrap_or_else(|| panic!("no item for {rel}"))
    }

    /// Why (#12832): a manuscript titled only in its own front matter was
    /// stored under its file stem, with that front matter nested in the body.
    /// What: `lantern.md` with `title: Noon Lantern` scans to an item titled
    /// "Noon Lantern", named by its stem, whose front matter holds the file's
    /// other keys and whose body holds no front-matter block.
    /// Test: self-contained.
    #[test]
    fn a_front_matter_title_becomes_the_item_title() {
        let text = b"---\ntitle: Noon Lantern\ngenre: fiction\n---\nThe lantern burned at noon.\n";
        let item = only_item(&[("lantern.md", text)], "lantern.md");
        assert_eq!(item.title, "Noon Lantern");
        assert_eq!(item.name, "lantern", "the concept path is unchanged");
        assert_eq!(
            item.frontmatter.get("genre"),
            Some(&serde_yaml::Value::String("fiction".into()))
        );
        assert!(item.frontmatter.get("title").is_none(), "{item:?}");
        assert!(
            !item.body.contains("title:"),
            "nested front matter: {item:?}"
        );
        assert_eq!(item.body, "The lantern burned at noon.\n");
    }

    /// Why (#12832): a file without front matter must keep the title it had.
    /// What: a heading-only Markdown file and a `.txt` file that opens with a
    /// `---` block keep their stem as title, their whole text as body and an
    /// empty front matter.
    /// Test: self-contained.
    #[test]
    fn a_file_without_front_matter_keeps_its_stem_title() {
        let heading: &[u8] = b"# The Blue Shelf\n\nBooks on a blue shelf.\n";
        let txt: &[u8] = b"---\ntitle: Not A Title\n---\nplain text\n";
        let files = [("shelf.md", heading), ("notes.txt", txt)];
        for (rel, stem, bytes) in [("shelf.md", "shelf", heading), ("notes.txt", "notes", txt)] {
            let item = only_item(&files, rel);
            assert_eq!(item.title, stem, "{rel}");
            assert_eq!(item.body.as_bytes(), bytes, "{rel}");
            assert!(item.frontmatter.is_empty(), "{rel}");
        }
    }

    /// Why (#12832): only the front matter may change; the document's own
    /// text must reach the store unaltered.
    /// What: a CRLF front matter followed by a blank line, indentation, a
    /// later `---` line and a tab leaves the body equal to every byte after
    /// the closing fence.
    /// Test: self-contained.
    #[test]
    fn front_matter_handling_leaves_the_body_unchanged() {
        let body = "\r\n  indented line\r\n---\r\nnot a fence\n\ttab end";
        let text = format!("---\r\ntitle: Noon Lantern\r\n---\r\n{body}");
        let item = only_item(&[("lantern.md", text.as_bytes())], "lantern.md");
        assert_eq!(item.body, body);
        assert_eq!(item.title, "Noon Lantern");
    }
}

#[cfg(test)]
#[path = "docstore_dotdir_tests.rs"]
mod dotdir_tests;
