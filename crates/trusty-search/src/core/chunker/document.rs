//! Structured-document chunkers for non-code file formats.
//!
//! Why: code-aware AST chunking is the wrong tool for prose, config, and log
//! formats; sliding-window chunking shreds heading structure. Format-aware
//! chunking yields semantically coherent BM25/vector candidates.
//!
//! What: `chunk_document(file, content) -> Option<Vec<RawChunk>>` dispatches
//! on file extension to per-format chunkers:
//!   - md/mdx  → section-per-heading (`chunk_markdown`)
//!   - yaml/yml → top-level key sections (`chunk_yaml`)
//!   - toml    → `[section]` blocks (`chunk_toml`)
//!   - json    → whole file if < 500 lines, otherwise 200-line windows (`chunk_json`)
//!   - txt/log → blank-line paragraphs, capped at 50 lines/chunk (`chunk_plaintext`)
//!   - xml     → top-level child elements (`chunk_xml`)
//!
//! Returns `None` for unknown extensions so the caller can fall back to the
//! sliding-window chunker.
//!
//! Test: see `test_chunk_markdown_*`, `test_chunk_yaml_*`, etc. in
//! `core/chunker/tests.rs`.

use super::types::{ChunkType, RawChunk};

/// Maximum lines for a JSON file to be indexed as a single chunk. Larger
/// files are split into [`JSON_WINDOW_LINES`]-line windows.
const JSON_MAX_LINES: usize = 500;

/// Lines per window for a JSON file of [`JSON_MAX_LINES`] lines or more.
const JSON_WINDOW_LINES: usize = 200;

/// Most windows one JSON file may produce (owner ruling item 232, Q1(b)).
/// A file above `JSON_MAX_WINDOWS * JSON_WINDOW_LINES` lines yields no chunks.
const JSON_MAX_WINDOWS: usize = 50;

/// Maximum lines per plaintext / log chunk. Long paragraphs are split.
const PLAINTEXT_MAX_LINES: usize = 50;

/// Last 1-based line on which a markdown front-matter closer (`---` or
/// `...`) may sit. A later closer means the block is not front matter
/// (#13627); 100 lines covers real front matter and bounds the scan.
const FRONT_MATTER_MAX_LINES: usize = 100;

/// Structured document chunker dispatcher.
///
/// Why: code-aware chunking is the wrong tool for prose, config, and log
/// formats; sliding-window chunking shreds heading structure. Format-aware
/// chunking yields semantically coherent BM25/vector candidates.
/// What: dispatches on extension to per-format chunkers; returns `None` for
/// unknown extensions so the caller can fall back to the sliding-window chunker.
/// Test: `test_chunk_document_dispatch` in `core/chunker/tests.rs`.
pub fn chunk_document(file: &str, content: &str) -> Option<Vec<RawChunk>> {
    let ext = std::path::Path::new(file)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let chunks = match ext.as_str() {
        "md" | "mdx" => chunk_markdown(file, content),
        "yaml" | "yml" => chunk_yaml(file, content),
        "toml" => chunk_toml(file, content),
        "json" => chunk_json(file, content)?,
        "txt" | "log" => chunk_plaintext(file, content),
        "xml" => chunk_xml(file, content),
        _ => return None,
    };
    Some(chunks)
}

/// Build a generic document chunk with a specific language tag and chunk type.
///
/// Why: all document chunkers produce the same struct shape; this helper
/// avoids repeating the struct literal and guarantees consistent ID derivation.
/// What: constructs a `RawChunk` whose `id` embeds the chunk type and name
/// when available, falling back to `{file}:{start}:{end}`.
/// Test: covered transitively by every document-format test.
pub(super) fn document_chunk(
    file: &str,
    start_line: usize,
    end_line: usize,
    content: String,
    function_name: Option<String>,
    language: &str,
    chunk_type: ChunkType,
) -> RawChunk {
    let id = match &function_name {
        Some(name) if !name.is_empty() => {
            // #14263: `chunk_id::is_valid_suffix_of` accepts this shape by extension.
            format!("{file}::{}::{name}::{start_line}", chunk_type.as_str())
        }
        _ => format!("{file}:{start_line}:{end_line}"),
    };
    RawChunk {
        id,
        file: file.to_string(),
        start_line,
        end_line,
        content,
        function_name,
        language: Some(language.to_string()),
        chunk_type,
        calls: Vec::new(),
        inherits_from: Vec::new(),
        chunk_depth: 0,
        parent_chunk_id: None,
        child_chunk_ids: Vec::new(),
        nlp_keywords: Vec::new(),
        nlp_code_refs: Vec::new(),
        virtual_terms: Vec::new(),
    }
}

/// Markdown: split on `^#+ ` headings. Each heading + its body becomes one
/// chunk. A leading YAML front-matter block becomes its own chunk, headed by
/// its `title:`. Other content before the first heading becomes a leading
/// chunk.
///
/// Why: markdown files have strong natural section boundaries; splitting at
/// headings keeps each chunk topically coherent. A front-matter `title` is
/// the document's title, so it is indexed where headings are (#13627).
/// What: emits the front-matter chunk on its real lines (see
/// `markdown_front_matter`), then walks the remaining lines tracking fenced
/// code blocks (so `#` inside a fence is not treated as a heading), flushing
/// a chunk at each heading boundary. Line numbers of later chunks do not move.
/// Test: `test_chunk_markdown_sections`,
/// `test_chunk_markdown_ignores_hash_in_code_fence`,
/// `test_chunk_markdown_golden_without_front_matter`,
/// `test_chunk_markdown_front_matter_unquoted_title`.
pub(super) fn chunk_markdown(file: &str, content: &str) -> Vec<RawChunk> {
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<RawChunk> = Vec::new();
    let mut section_start = 0usize;
    let mut section_heading: Option<String> = None;
    let mut in_code_fence = false;

    // #13627: the front-matter block is its own chunk covering exactly its
    // lines; heading detection resumes on the line after the closing `---`.
    if let Some((close, title)) = markdown_front_matter(&lines) {
        out.push(document_chunk(
            file,
            1,
            close + 1,
            lines[..=close].join("\n"),
            title,
            "markdown",
            ChunkType::Docstring,
        ));
        section_start = close + 1;
    }

    let flush = |out: &mut Vec<RawChunk>,
                 start: usize,
                 end: usize,
                 heading: &Option<String>,
                 lines: &[&str]| {
        if start >= end {
            return;
        }
        let text = lines[start..end].join("\n");
        if text.trim().is_empty() {
            return;
        }
        out.push(document_chunk(
            file,
            start + 1,
            end,
            text,
            heading.clone(),
            "markdown",
            ChunkType::Docstring,
        ));
    };

    // #13627: skip the front-matter lines already chunked (0 without one).
    for (i, line) in lines.iter().enumerate().skip(section_start) {
        let trimmed = line.trim_start();
        // Track fenced code blocks so we don't treat `#` inside code as headings.
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_code_fence = !in_code_fence;
            continue;
        }
        if in_code_fence {
            continue;
        }
        if trimmed.starts_with('#') {
            // Heading line — flush previous section.
            flush(&mut out, section_start, i, &section_heading, &lines);
            // Extract heading text (strip leading #'s and whitespace).
            let heading = trimmed.trim_start_matches('#').trim().to_string();
            section_heading = if heading.is_empty() {
                None
            } else {
                Some(heading)
            };
            section_start = i;
        }
    }
    // Final section.
    flush(
        &mut out,
        section_start,
        lines.len(),
        &section_heading,
        &lines,
    );

    if out.is_empty() {
        // No content matched: fall back to a single whole-file chunk.
        out.push(document_chunk(
            file,
            1,
            lines.len(),
            content.to_string(),
            None,
            "markdown",
            ChunkType::Docstring,
        ));
    }
    out
}

/// Find a leading YAML front-matter block and its `title:` value.
///
/// Why: front matter carries a document's title outside any `#` heading;
/// `chunk_markdown` indexes that title as the block's heading (#13627).
/// What: returns `(closing_line_index, title)` when line 1 is `---` (a
/// leading UTF-8 BOM and trailing whitespace ignored), a `---` or `...`
/// closer sits on line [`FRONT_MATTER_MAX_LINES`] or earlier, and every line
/// between passes `front_matter_line_is_yaml`. Anything else is not front
/// matter and returns `None`, so the file chunks as before (#13627: a
/// leading `---` horizontal rule must not swallow the body). The title is
/// the first unindented `title:` scalar, with one pair of matching quotes
/// removed; an empty value is `None`. Only this one key is parsed.
/// Test: `test_chunk_markdown_front_matter_quoted_title`,
/// `test_chunk_markdown_front_matter_without_title`,
/// `test_chunk_markdown_unclosed_front_matter_chunks_as_before`,
/// `test_chunk_markdown_dashes_not_on_line_one_chunks_as_before`,
/// `test_chunk_markdown_leading_horizontal_rule_chunks_as_before`,
/// `test_chunk_markdown_front_matter_dots_crlf_and_bom`,
/// `test_chunk_markdown_front_matter_closer_line_bound`.
fn markdown_front_matter(lines: &[&str]) -> Option<(usize, Option<String>)> {
    if lines.first()?.trim_start_matches('\u{feff}').trim_end() != "---" {
        return None;
    }
    // #13627: stop at the first closer; any non-YAML line before it, or no
    // closer by line FRONT_MATTER_MAX_LINES, means no front matter.
    let mut close = None;
    for (i, line) in lines
        .iter()
        .enumerate()
        .take(FRONT_MATTER_MAX_LINES)
        .skip(1)
    {
        let l = line.trim_end();
        if l == "---" || l == "..." {
            close = Some(i);
            break;
        }
        if !front_matter_line_is_yaml(l) {
            return None;
        }
    }
    let close = close?;
    let title = lines[1..close]
        .iter()
        .find_map(|l| l.strip_prefix("title:"))
        .map(|v| {
            let v = v.trim();
            let unquoted = ['"', '\'']
                .iter()
                .find_map(|q| v.strip_prefix(*q)?.strip_suffix(*q));
            unquoted.unwrap_or(v).trim().to_string()
        })
        .filter(|t| !t.is_empty());
    Some((close, title))
}

/// Whether one line inside a candidate front-matter block looks like YAML.
///
/// Why: a markdown file may open with a `---` horizontal rule; prose before
/// the next `---` must not be read as front matter (#13627).
/// What: true for a blank line, a `#` comment, an indented continuation, a
/// `-` list item, or `key:` / `key: value` where the key is letters, digits,
/// `_`, `-` or `.`. The caller passes the line with trailing whitespace
/// already trimmed.
/// Test: `test_chunk_markdown_leading_horizontal_rule_chunks_as_before`,
/// `test_chunk_markdown_front_matter_without_title`.
fn front_matter_line_is_yaml(line: &str) -> bool {
    let rest = line.trim_start();
    if rest.is_empty() || rest.starts_with('#') || rest.len() != line.len() {
        return true;
    }
    if line == "-" || line.starts_with("- ") {
        return true;
    }
    let Some((key, value)) = line.split_once(':') else {
        return false;
    };
    !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
        && (value.is_empty() || value.starts_with([' ', '\t']))
}

/// YAML: split on top-level keys (lines starting at column 0 with `key:`).
/// Comments and blank lines are bundled with the following key's section.
///
/// Why: YAML files organise config under top-level keys; splitting there
/// gives BM25 a coherent key+value block per chunk.
/// What: delegates to `chunk_by_top_level_key` with a YAML key detector.
/// Test: `test_chunk_yaml_top_level_keys`.
pub(super) fn chunk_yaml(file: &str, content: &str) -> Vec<RawChunk> {
    chunk_by_top_level_key(file, content, "yaml", |line| {
        let trimmed = line.trim_end();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return None;
        }
        // Top-level YAML key: starts at col 0, not indented, contains ':'.
        if !line.starts_with(|c: char| c.is_whitespace() || c == '-') {
            if let Some(idx) = trimmed.find(':') {
                let key = trimmed[..idx].trim();
                if !key.is_empty() && !key.contains(' ') {
                    return Some(key.to_string());
                }
            }
        }
        None
    })
}

/// TOML: split on `[section]` and `[[array.section]]` headers at column 0.
///
/// Why: TOML files have explicit section headers; splitting there keeps each
/// chunk to one configuration section.
/// What: delegates to `chunk_by_top_level_key` with a TOML header detector.
/// Test: `test_chunk_toml_sections`.
pub(super) fn chunk_toml(file: &str, content: &str) -> Vec<RawChunk> {
    chunk_by_top_level_key(file, content, "toml", |line| {
        let trimmed = line.trim_end();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let inner = trimmed
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim()
                .to_string();
            if !inner.is_empty() {
                return Some(inner);
            }
        }
        None
    })
}

/// Generic top-level-key chunker.
///
/// Why: YAML and TOML share the same "flush on header" structure; a shared
/// helper avoids code duplication.
/// What: `header_of(line)` returns `Some(name)` when the line starts a new
/// section. Content before the first header is emitted as a leading "preamble"
/// chunk. Emits one chunk per section with the section name as `function_name`.
/// Test: `test_chunk_yaml_top_level_keys` and `test_chunk_toml_sections`.
fn chunk_by_top_level_key(
    file: &str,
    content: &str,
    language: &str,
    header_of: impl Fn(&str) -> Option<String>,
) -> Vec<RawChunk> {
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<RawChunk> = Vec::new();
    let mut section_start = 0usize;
    let mut section_name: Option<String> = None;

    let flush = |out: &mut Vec<RawChunk>,
                 start: usize,
                 end: usize,
                 name: &Option<String>,
                 lines: &[&str]| {
        if start >= end {
            return;
        }
        let text = lines[start..end].join("\n");
        if text.trim().is_empty() {
            return;
        }
        out.push(document_chunk(
            file,
            start + 1,
            end,
            text,
            name.clone(),
            language,
            ChunkType::Constant,
        ));
    };

    for (i, line) in lines.iter().enumerate() {
        if let Some(name) = header_of(line) {
            flush(&mut out, section_start, i, &section_name, &lines);
            section_name = Some(name);
            section_start = i;
        }
    }
    flush(&mut out, section_start, lines.len(), &section_name, &lines);

    if out.is_empty() {
        out.push(document_chunk(
            file,
            1,
            lines.len(),
            content.to_string(),
            None,
            language,
            ChunkType::Constant,
        ));
    }
    out
}

/// JSON: one whole-file chunk below `JSON_MAX_LINES` lines, otherwise
/// consecutive `JSON_WINDOW_LINES`-line windows.
///
/// Why: a small JSON file is most useful as one chunk. A large one used to be
/// skipped outright, which left it searchable nowhere (#8976); windows keep
/// each chunk a size the embedder and BM25 handle.
/// What: counts lines; blank content yields `Some(vec![])`, a small file one
/// chunk, a large file non-overlapping windows covering every line, and a
/// file above the window ceiling `Some(vec![])`. Never returns `None`.
/// Test: `test_chunk_json_small_file_single_chunk`,
/// `test_chunk_json_large_file_windowed`, and
/// `test_chunk_json_above_window_ceiling_yields_nothing`.
pub(super) fn chunk_json(file: &str, content: &str) -> Option<Vec<RawChunk>> {
    // #8976: blank content has nothing to index; a whitespace chunk is noise.
    // Above the ceiling the caller reports `too_large` (owner ruling 232).
    if content.trim().is_empty() || json_exceeds_window_ceiling(file, content) {
        return Some(Vec::new());
    }
    let line_count = content.lines().count();
    if line_count < JSON_MAX_LINES {
        return Some(vec![document_chunk(
            file,
            1,
            line_count,
            content.to_string(),
            None,
            "json",
            ChunkType::Constant,
        )]);
    }
    // #8976: a large file used to return zero chunks here, so the file was
    // never searchable and `index-file` still answered `indexed: true`.
    let lines: Vec<&str> = content.lines().collect();
    let windows = lines
        .chunks(JSON_WINDOW_LINES)
        .enumerate()
        .map(|(i, window)| {
            let start = i * JSON_WINDOW_LINES + 1;
            document_chunk(
                file,
                start,
                start + window.len() - 1,
                window.join("\n"),
                None,
                "json",
                ChunkType::Constant,
            )
        })
        .collect();
    Some(windows)
}

/// Whether `file` is JSON with more lines than its windows may cover.
///
/// Why: owner ruling item 232, Q1(b) — one huge JSON file must not flood the
/// corpus with windows, and its zero-chunk result is final, so the caller
/// keeps its content hash instead of retrying it on every reindex (#8976).
/// What: `.json` (any case) with more than `JSON_MAX_WINDOWS *
/// JSON_WINDOW_LINES` lines.
/// Test: `test_chunk_json_above_window_ceiling_yields_nothing`.
pub fn json_exceeds_window_ceiling(file: &str, content: &str) -> bool {
    let is_json = std::path::Path::new(file)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("json"));
    is_json && content.lines().count() > JSON_MAX_WINDOWS * JSON_WINDOW_LINES
}

/// Plaintext / logs: split on blank-line paragraphs, cap at
/// `PLAINTEXT_MAX_LINES` per chunk. Paragraphs longer than the cap are split
/// into successive fixed-size sub-chunks.
///
/// Why: log files have natural paragraph boundaries at blank lines; splitting
/// there keeps each chunk to one log entry or paragraph.
/// What: walks lines accumulating a "buffer" until a blank line is hit, then
/// flushes sub-chunks of up to `PLAINTEXT_MAX_LINES` lines.
/// Test: `test_chunk_plaintext_paragraphs` and
/// `test_chunk_plaintext_caps_at_50_lines`.
pub(super) fn chunk_plaintext(file: &str, content: &str) -> Vec<RawChunk> {
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }
    let lang = match std::path::Path::new(file)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "log" => "log",
        _ => "text",
    };
    let mut out: Vec<RawChunk> = Vec::new();
    let mut buf_start: Option<usize> = None;

    let push_buf =
        |out: &mut Vec<RawChunk>, start: usize, end: usize, lines: &[&str], lang: &str| {
            // Split into fixed PLAINTEXT_MAX_LINES windows (no overlap).
            let mut s = start;
            while s < end {
                let e = (s + PLAINTEXT_MAX_LINES).min(end);
                let text = lines[s..e].join("\n");
                if !text.trim().is_empty() {
                    out.push(document_chunk(
                        file,
                        s + 1,
                        e,
                        text,
                        None,
                        lang,
                        ChunkType::Code,
                    ));
                }
                s = e;
            }
        };

    for (i, line) in lines.iter().enumerate() {
        if line.trim().is_empty() {
            if let Some(start) = buf_start.take() {
                push_buf(&mut out, start, i, &lines, lang);
            }
        } else if buf_start.is_none() {
            buf_start = Some(i);
        }
    }
    if let Some(start) = buf_start {
        push_buf(&mut out, start, lines.len(), &lines, lang);
    }

    if out.is_empty() {
        out.push(document_chunk(
            file,
            1,
            lines.len(),
            content.to_string(),
            None,
            lang,
            ChunkType::Code,
        ));
    }
    out
}

/// XML: split on top-level child elements via a minimal depth-tracking parser.
/// Each direct child of the root becomes one chunk; the XML prolog and root
/// open/close tags are emitted as separate trivial chunks if present.
///
/// Why: XML files have strong element-level structure; chunking at top-level
/// children keeps each chunk to one entity (e.g. one `<book>`).
/// What: walks lines tracking open/close depth; at depth 1 a new opening tag
/// starts a child, which is flushed when it closes back to depth 1. Depth is
/// clamped at 0 so malformed input (orphan closing tags, more closes than
/// opens) never produces a negative depth and the emit guard never fires
/// spuriously on garbage input (closes #1181).
/// Test: `test_chunk_xml_top_level_children`,
/// `test_chunk_xml_malformed_leading_close`,
/// `test_chunk_xml_malformed_extra_closes`,
/// `test_chunk_xml_well_formed_unchanged`.
pub(super) fn chunk_xml(file: &str, content: &str) -> Vec<RawChunk> {
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }

    // Walk lines tracking element-open depth (excluding self-closing and
    // closing tags). Depth==1 is "inside root, at top of children".
    let mut out: Vec<RawChunk> = Vec::new();
    let mut depth: i32 = 0;
    let mut child_start: Option<usize> = None;
    let mut child_name: Option<String> = None;

    for (i, line) in lines.iter().enumerate() {
        let opens = count_xml_opens(line);
        let closes = count_xml_closes(line);

        // If we're at depth 1 with no active child and this line opens a new
        // element, start tracking.
        if depth == 1 && child_start.is_none() && opens > closes {
            child_start = Some(i);
            child_name = first_xml_tag_name(line);
        }

        let prev_depth = depth;
        depth += opens as i32;
        depth -= closes as i32;
        // Clamp to 0: malformed input (orphan closing tags, more closes than
        // opens) must not drive depth negative and trigger spurious emits.
        depth = depth.max(0);

        // Closed a top-level child: emit chunk.
        if let Some(start) = child_start {
            if depth <= 1 && prev_depth >= 1 && i >= start {
                let text = lines[start..=i].join("\n");
                if !text.trim().is_empty() {
                    out.push(document_chunk(
                        file,
                        start + 1,
                        i + 1,
                        text,
                        child_name.clone(),
                        "xml",
                        ChunkType::Class,
                    ));
                }
                child_start = None;
                child_name = None;
            }
        }
    }

    if out.is_empty() {
        out.push(document_chunk(
            file,
            1,
            lines.len(),
            content.to_string(),
            None,
            "xml",
            ChunkType::Class,
        ));
    }
    out
}

/// Count element-opening tags on a line, excluding self-closing (`<foo/>`),
/// closing tags (`</foo>`), prolog (`<?xml ... ?>`), comments, and DOCTYPE.
///
/// Why: the XML chunker tracks open/close depth per-line to find top-level
/// children without a full XML parser.
/// What: walks bytes counting `<tag>` occurrences that are not self-closing,
/// closing, prolog, comment, or doctype.
/// Test: covered transitively by `test_chunk_xml_top_level_children`.
fn count_xml_opens(line: &str) -> usize {
    let mut count = 0usize;
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            // Skip prolog/comment/doctype/closing.
            let rest = &line[i..];
            if rest.starts_with("<?")
                || rest.starts_with("<!--")
                || rest.starts_with("<!")
                || rest.starts_with("</")
            {
                i += 1;
                continue;
            }
            // Find the matching `>` and check if it's self-closing.
            if let Some(close) = rest.find('>') {
                let tag = &rest[..=close];
                if !tag.ends_with("/>") {
                    count += 1;
                }
                i += close + 1;
                continue;
            }
        }
        i += 1;
    }
    count
}

/// Count element-closing tags (`</foo>`) on a line.
///
/// Why: paired with `count_xml_opens` to track depth changes per line.
/// What: counts occurrences of `</` in the line string.
/// Test: covered transitively by `test_chunk_xml_top_level_children`.
fn count_xml_closes(line: &str) -> usize {
    line.matches("</").count()
}

/// Extract the first opening tag name from a line, e.g. `<book id="1">` → `book`.
///
/// Why: the XML chunker uses the first top-level child tag name as the chunk's
/// `function_name` so it appears in search results.
/// What: finds `<`, skips special tag types (`?`, `!`, `/`), then extracts
/// the tag name up to the first whitespace, `>`, or `/`.
/// Test: covered transitively by `test_chunk_xml_top_level_children`.
fn first_xml_tag_name(line: &str) -> Option<String> {
    let start = line.find('<')?;
    let rest = &line[start + 1..];
    if rest.starts_with('?') || rest.starts_with('!') || rest.starts_with('/') {
        return None;
    }
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .unwrap_or(rest.len());
    let name = rest[..end].trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}
