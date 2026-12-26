//! The arguments and the printed form of the `ta okg` read verbs (#14392).
//!
//! Why: one command serves the owner at the terminal and a later console
//! route, so the JSON is the contract and the text is a view of it.
//! What: [`run`] opens the named instance's tree, runs one query and prints
//! the [`Answer`] as one JSON line (`--json`) or as text. A refusal exits 2;
//! with `--json` it also prints `{version, error: {kind, message}}`.
//! Text from a file is printed without control or invisible characters.
//! Test: `tests/okg_read_cli.rs`, `super::tests::text_output_is_inert`.

use std::io::Write as _;
use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use super::links::{Direction, LinkState, Neighbour};
use super::page::{DEFAULT_LIMIT, MAX_LIMIT, Page, SUGGEST_LIMIT};
use super::query::{Hit, TypeCount};
use super::show::{Body, Shown};
use super::size::{MAX_FIELD, MAX_REPLY, clip};
use super::{Answer, CONTRACT_VERSION, Entry, Okg, OkgReadError, RefusalKind, Skipped};

/// What every read verb takes.
#[derive(clap::Args, Debug, Clone)]
pub(crate) struct Common {
    /// The assistant instance whose OKG is read, and no other.
    pub instance: String,
    /// Print the versioned JSON answer.
    #[arg(long)]
    pub json: bool,
    /// Items per page, 1 to 200 (default 50; 10 for suggest).
    #[arg(long, value_parser = page_limit)]
    pub limit: Option<usize>,
    /// `next_cursor` of the previous page.
    #[arg(long)]
    pub cursor: Option<String>,
}

/// The `ta okg` verbs that only read.
#[derive(clap::Subcommand, Debug, Clone)]
pub(crate) enum ReadVerb {
    /// The entity types in an assistant's OKG, with their counts.
    Types {
        #[command(flatten)]
        common: Common,
    },
    /// The entries of an assistant's OKG, by title.
    List {
        #[command(flatten)]
        common: Common,
        /// Only entries of this type, as `types` prints it.
        #[arg(long = "type")]
        kind: Option<String>,
    },
    /// Typeahead: entries with a title word starting with the text.
    Suggest {
        #[command(flatten)]
        common: Common,
        /// The start of one or more title words.
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// Keyword search: entries holding every word, with the passage found.
    Search {
        #[command(flatten)]
        common: Common,
        /// The words to look for.
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// The labelled relations of one entry, both ways.
    Neighbours {
        #[command(flatten)]
        common: Common,
        /// The entry's id, as `list` prints it.
        id: String,
    },
    /// One whole entry: properties, text, sources and relations.
    ///
    /// A long text comes in pieces: `--cursor` asks for the next one.
    /// `--limit` counts the relations shown; `neighbours` pages them.
    Show {
        #[command(flatten)]
        common: Common,
        /// The entry's id, as `list` prints it.
        id: String,
    },
}

impl ReadVerb {
    fn common(&self) -> &Common {
        match self {
            ReadVerb::Types { common }
            | ReadVerb::List { common, .. }
            | ReadVerb::Suggest { common, .. }
            | ReadVerb::Search { common, .. }
            | ReadVerb::Neighbours { common, .. }
            | ReadVerb::Show { common, .. } => common,
        }
    }
}

fn page_limit(s: &str) -> Result<usize, String> {
    match s.parse() {
        Ok(n) if (1..=MAX_LIMIT).contains(&n) => Ok(n),
        _ => Err(format!("a page holds 1 to {MAX_LIMIT} items")),
    }
}

/// Run `verb` against the real assistants root and print its answer.
/// Test: `tests/okg_read_cli.rs`.
pub(crate) fn run(verb: &ReadVerb) -> Result<()> {
    let answer = || -> Result<String> { render(&crate::assistants::assistants_root()?, verb) };
    let error = match answer() {
        Ok(out) => return put(&out),
        Err(error) => error,
    };
    if verb.common().json {
        put(&refusal(&error))?;
    }
    Err(error)
}

/// Print the JSON refusal of a command line clap refused, when it asked for
/// `--json`; clap itself prints the text and exits 2.
/// Test: `a_json_refusal_names_its_kind` (`tests/okg_read_cli.rs`).
pub(crate) fn note_usage_error(args: &[String], error: &clap::Error) -> Result<()> {
    let reads = args.first().is_some_and(|verb| verb != "ingest");
    let json = args
        .iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "--json");
    if !(reads && json && error.use_stderr()) {
        return Ok(());
    }
    let text = error.to_string();
    let first = text.lines().next().unwrap_or_default();
    let first = first.strip_prefix("error: ").unwrap_or(first);
    put(&refusal_line(RefusalKind::InvalidInput, first))
}

/// The JSON line of a refused or failed read. A failed read names no path.
/// Test: `super::tests::a_failed_read_names_no_path_in_json`.
pub(super) fn refusal(error: &anyhow::Error) -> String {
    match error.downcast_ref::<OkgReadError>() {
        Some(e) if !matches!(e, OkgReadError::Read(_)) => refusal_line(e.kind(), &e.to_string()),
        _ => refusal_line(
            RefusalKind::Unreadable,
            "this assistant's OKG cannot be read",
        ),
    }
}

fn refusal_line(kind: RefusalKind, message: &str) -> String {
    let message = clip(message, MAX_FIELD);
    let error = serde_json::json!({ "kind": kind, "message": message });
    let line = serde_json::json!({ "version": CONTRACT_VERSION, "error": error });
    escaped(&line.to_string()) + "\n"
}

fn put(out: &str) -> Result<()> {
    // A reader that closes the pipe early (`| head`) is not a failure.
    match std::io::stdout().write_all(out.as_bytes()) {
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => Err(e.into()),
        _ => Ok(()),
    }
}

/// What `verb` prints, reading under the assistants root `root`.
/// Test: `super::tests::text_output_is_inert`.
pub(crate) fn render(root: &Path, verb: &ReadVerb) -> Result<String> {
    let page = |c: &Common, default: usize| Page {
        limit: c.limit.unwrap_or(default),
        cursor: c.cursor.clone(),
    };
    let open = |c: &Common| Okg::open(root, &c.instance);
    match verb {
        ReadVerb::Types { common: c } => {
            let answer = open(c)?.types(&page(c, DEFAULT_LIMIT))?;
            printed(c.json, &answer, type_line)
        }
        ReadVerb::List { common: c, kind } => {
            let answer = open(c)?.list(kind.as_deref(), &page(c, DEFAULT_LIMIT))?;
            printed(c.json, &answer, entry_line)
        }
        ReadVerb::Suggest { common: c, text } => {
            let answer = open(c)?.suggest(&text.join(" "), &page(c, SUGGEST_LIMIT))?;
            printed(c.json, &answer, entry_line)
        }
        ReadVerb::Search { common: c, text } => {
            let answer = open(c)?.search(&text.join(" "), &page(c, DEFAULT_LIMIT))?;
            printed(c.json, &answer, hit_line)
        }
        ReadVerb::Neighbours { common: c, id } => {
            let answer = open(c)?.neighbours(id, &page(c, DEFAULT_LIMIT))?;
            printed(c.json, &answer, neighbour_line)
        }
        ReadVerb::Show { common: c, id } => {
            let shown = open(c)?.show(id, &page(c, DEFAULT_LIMIT))?;
            reply(c.json, &shown, || shown_text(&shown))
        }
    }
}

/// The JSON line of `answer`, or `text`; an error when it is over
/// [`MAX_REPLY`], which the limits on its parts leave to a tree with ids of
/// many thousand characters.
/// Test: `super::tests::no_reply_is_over_the_limit`.
fn reply<T: Serialize>(json: bool, answer: &T, text: impl FnOnce() -> String) -> Result<String> {
    let out = if json {
        escaped(&serde_json::to_string(answer)?) + "\n"
    } else {
        text()
    };
    if out.len() > MAX_REPLY {
        return Err(OkgReadError::TooLarge.into());
    }
    Ok(out)
}

/// The JSON line, or one text line per item and the closing notes.
fn printed<T: Serialize>(
    json: bool,
    answer: &Answer<T>,
    line: impl Fn(&T) -> String,
) -> Result<String> {
    reply(json, answer, || answer_text(answer, line))
}

fn answer_text<T>(answer: &Answer<T>, line: impl Fn(&T) -> String) -> String {
    let mut lines: Vec<String> = answer.entry.iter().map(entry_line).collect();
    lines.extend(answer.items.iter().map(line));
    lines.push(format!("{} of {}", answer.items.len(), answer.total));
    lines.extend(skipped_line(&answer.skipped));
    if let Some(cursor) = &answer.next_cursor {
        lines.push(format!("more: --cursor {cursor}"));
    }
    lines.iter().map(|l| inert(l) + "\n").collect()
}

fn skipped_line(skipped: &Skipped) -> Option<String> {
    let reasons = skipped.reasons.iter();
    let reasons: Vec<String> = reasons
        .map(|(reason, n)| format!("{} {n}", reason.as_str()))
        .collect();
    let total = skipped.total;
    (total > 0).then(|| format!("not shown: {total} ({})", reasons.join(", ")))
}

/// One entry as text. Each line of its body is indented, so no body can
/// imitate a line of this command.
/// Test: `super::tests::show_text_marks_a_cut_body`.
fn shown_text(shown: &Shown) -> String {
    let mut lines = vec![entry_line(&shown.entry)];
    for p in &shown.properties {
        let value = p.value.as_str().map(str::to_string);
        let value = value.unwrap_or_else(|| p.value.to_string());
        let cut = if p.cut { "  (cut)" } else { "" };
        lines.push(format!("{}: {value}{cut}", p.name));
    }
    let (some, all) = (shown.properties.len(), shown.properties_total);
    if some < all {
        lines.push(format!("properties: {some} of {all}"));
    }
    let body = &shown.body;
    lines.extend(body.text.lines().map(|l| format!("  {l}")));
    if body.from > 0 || body.cut {
        let Body {
            from, end, total, ..
        } = body;
        lines.push(format!("text cut: bytes {from} to {end} of {total}"));
    }
    if let Some(cursor) = &shown.next_cursor {
        lines.push(format!("more text: --cursor {cursor}"));
    }
    lines.extend(shown.links.items.iter().map(neighbour_line));
    let (some, all) = (shown.links.items.len(), shown.links.total);
    lines.push(format!("relations: {some} of {all}"));
    lines.extend(skipped_line(&shown.skipped));
    lines.iter().map(|l| inert(l) + "\n").collect()
}

/// The JSON text `json` with each invisible or control character as `\u….`.
///
/// Why: `serde_json` escapes only U+0000 to U+001F, and a terminal may act on
/// the rest. Such a character can stand only inside a JSON string, so the
/// parsed value stays the same.
/// Test: `super::tests::json_output_is_inert`.
pub(super) fn escaped(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if c.is_control() || crate::ask::mail::is_hidden_format(c) {
            for unit in c.encode_utf16(&mut [0; 2]) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// `s` without characters that move the cursor or hide text: the tree holds
/// text from mail and shared files.
/// Test: `super::tests::text_output_is_inert`.
fn inert(s: &str) -> String {
    s.chars()
        .filter(|c| !crate::ask::mail::is_hidden_format(*c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn type_line(t: &TypeCount) -> String {
    format!("{:>7}  {}", t.count, t.kind)
}

fn entry_line(e: &Entry) -> String {
    format!("{}  [{}]  {}", e.title, e.kind, e.id)
}

fn hit_line(h: &Hit) -> String {
    let passage = h.passage.as_ref().map_or_else(String::new, |p| {
        format!("  |  {}>>{}<<{}", p.before, p.hit, p.after)
    });
    format!("{}{passage}", entry_line(&h.entry))
}

fn neighbour_line(n: &Neighbour) -> String {
    let arrow = match n.direction {
        Direction::Out => "->",
        Direction::In => "<-",
    };
    let end = n.entry.as_ref().map_or_else(|| n.link.clone(), entry_line);
    let state = match n.state {
        LinkState::Resolved => String::new(),
        LinkState::Unresolved => "  (unresolved)".to_string(),
        LinkState::Ambiguous => {
            let ids: Vec<&str> = n.candidates.iter().map(|c| c.id.as_str()).collect();
            let more = match n.candidates_total - ids.len() {
                0 => String::new(),
                more => format!(" and {more} more"),
            };
            format!("  (ambiguous: {}{more})", ids.join(", "))
        }
    };
    format!("{arrow} {}  {end}{state}", n.label)
}
