//! The arguments and the printed form of the `ta okg` read verbs (#14392).
//!
//! Why: one command serves the owner at the terminal and a later console
//! route, so the JSON is the contract and the text is a view of it.
//! What: [`run`] opens the named instance's tree, runs one query and prints
//! the [`Answer`] as one JSON line (`--json`) or as text. A refusal exits 2.
//! Text from a file is printed without control or invisible characters.
//! Test: `tests/okg_read_cli.rs`, `super::tests::text_output_is_inert`.

use std::io::Write as _;
use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use super::links::{Direction, LinkState, Neighbour};
use super::page::{DEFAULT_LIMIT, MAX_LIMIT, Page, SUGGEST_LIMIT};
use super::query::{Hit, TypeCount};
use super::{Answer, Entry, Okg};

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
    let root = crate::assistants::assistants_root()?;
    let out = render(&root, verb)?;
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
    }
}

/// The JSON line, or one text line per item and the closing notes.
fn printed<T: Serialize>(
    json: bool,
    answer: &Answer<T>,
    line: impl Fn(&T) -> String,
) -> Result<String> {
    if json {
        return Ok(escaped(&serde_json::to_string(answer)?) + "\n");
    }
    let mut lines: Vec<String> = answer.entry.iter().map(entry_line).collect();
    lines.extend(answer.items.iter().map(line));
    lines.push(format!("{} of {}", answer.items.len(), answer.total));
    if answer.skipped.total > 0 {
        let reasons = answer.skipped.reasons.iter();
        let reasons: Vec<String> = reasons
            .map(|(reason, n)| format!("{} {n}", reason.as_str()))
            .collect();
        let total = answer.skipped.total;
        lines.push(format!("not shown: {total} ({})", reasons.join(", ")));
    }
    if let Some(cursor) = &answer.next_cursor {
        lines.push(format!("more: --cursor {cursor}"));
    }
    Ok(lines.iter().map(|l| inert(l) + "\n").collect())
}

/// The JSON text `json` with each invisible or control character as `\u….`.
///
/// Why: `serde_json` escapes only U+0000 to U+001F, and a terminal may act on
/// the rest. Such a character can stand only inside a JSON string, so the
/// parsed value stays the same.
/// Test: `super::tests::json_output_is_inert`.
fn escaped(json: &str) -> String {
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
            format!("  (ambiguous: {})", ids.join(", "))
        }
    };
    format!("{arrow} {}  {end}{state}", n.label)
}
