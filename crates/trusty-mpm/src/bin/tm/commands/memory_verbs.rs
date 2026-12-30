//! `tm memory recall|remember|note|forget|get` — the no-MCP palace verbs (#8352).
//!
//! Why: a thin translation layer, the same shape `commands::memory` uses for
//! `import` — clap args in, one library call out, one report rendered. The verbs
//! themselves live in [`trusty_mpm::core::memory_verbs`] so they are testable
//! without a CLI, and so nothing about reaching the daemon is duplicated here.
//! What: [`run`] builds [`MemoryVerbOptions`], runs the verb, and prints either
//! the stable JSON envelope (`--json`) or a human summary. Returns `Err` — a
//! non-zero exit — when the palace could not be resolved, the socket could not
//! be derived, or the daemon did not answer. Exits
//! [`EXIT_SLOT_REFUSED`] (3) when a write was stored but its `--fact-key` slot
//! was refused (#9142). A forget the daemon did not report `deleted` is an
//! `Err` too (#9340), and so is a `--fact-key` that does not resolve to
//! exactly one live drawer. A get (#13438) prints the drawer, exits
//! [`EXIT_DRAWER_NOT_FOUND`] (4) on `found: false`, and is an `Err` on an
//! answer without a boolean `found`.
//! Test: `cli_parses_memory_recall`, `cli_parses_memory_remember_with_tags`,
//! `cli_parses_memory_note`, `cli_parses_memory_forget` in `tests.rs`; the
//! socket behaviour is covered by
//! `tests/memory_verbs_socket.rs`.

use std::path::PathBuf;

use std::io::Write as _;

use anyhow::Context as _;
use serde_json::Value;
use trusty_mpm::core::memory_forget::{forget_failure, resolve_fact_key};
use trusty_mpm::core::memory_get::{EXIT_DRAWER_NOT_FOUND, drawer_found};
use trusty_mpm::core::memory_verbs::{
    EXIT_SLOT_REFUSED, MemoryVerb, MemoryVerbOptions, MemoryVerbOutcome, run_verb, slot_refusal,
};

/// Longest slice of a recalled drawer printed per line.
///
/// Why: a recall hit can be a whole paragraph, and the human summary is an
/// index — `--json` is where the full text lives.
const SNIPPET_CHARS: usize = 160;

/// Printed for a `text_search` report without a readable `note` (#14232).
const NOTE_MISSING: &str = "The daemon did not say what its search for exact matches checked.";

/// Run one no-MCP memory verb.
///
/// Why: keeps `commands::memory`'s dispatcher one arm per action.
/// What: see the module doc. A refused slot prints a warning (stderr under
/// `--json`, whose stdout is unchanged) and exits [`EXIT_SLOT_REFUSED`]; the
/// stored drawer is left as it is and nothing is retried. A forget answered
/// with anything but `deleted` prints the envelope under `--json`, no human
/// summary, and returns `Err` (#9340).
/// Test: `tests/memory_verbs_socket.rs`.
pub(crate) async fn run(
    verb: MemoryVerb,
    palace: Option<String>,
    memory_socket: Option<PathBuf>,
    json: bool,
) -> anyhow::Result<()> {
    let opts = MemoryVerbOptions {
        palace,
        socket: memory_socket,
        cwd: None,
    };
    let outcome = run_verb(&verb, &opts).await?;
    if let MemoryVerb::Get { drawer_id } = &verb {
        return finish_get(drawer_id, &outcome, json);
    }
    // #9340: `not_found` is a successful daemon answer; it must not exit 0.
    if let MemoryVerb::Forget { drawer_id } = &verb
        && let Some(reason) = forget_failure(drawer_id, outcome.palace.as_deref(), &outcome.result)
    {
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&outcome).context("serialise the memory envelope")?
            );
        }
        anyhow::bail!(reason);
    }
    // #9142: a refused slot still stores the drawer; make that loud.
    let refusal = slot_refusal(&verb, &outcome.result);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&outcome).context("serialise the memory envelope")?
        );
        if let Some(reason) = &refusal {
            eprintln!("WARNING: slot refused: {reason}");
        }
    } else {
        print_summary(&outcome, refusal.as_deref());
    }
    if refusal.is_some() {
        std::io::stdout().flush().ok();
        std::process::exit(EXIT_SLOT_REFUSED);
    }
    Ok(())
}

/// Report a `tm memory get` the daemon answered (#13438).
///
/// Why: only `found: false` may exit [`EXIT_DRAWER_NOT_FOUND`]; an answer with
/// no boolean `found`, or `found: true` with no `drawer` object, is an error,
/// so a caller never reads "gone" or an empty drawer off a reply it could not
/// understand.
/// What: under `--json` prints the envelope for a found drawer and a miss
/// alike. A miss then prints `drawer <id> not found in palace <p>` to stderr
/// and exits 4; a found drawer without `--json` prints [`print_drawer`].
/// Test: `get_prints_the_drawer_content_and_fields`,
/// `get_of_a_missing_drawer_exits_with_the_not_found_code`,
/// `get_with_an_unreadable_answer_is_an_error`.
fn finish_get(drawer_id: &str, outcome: &MemoryVerbOutcome, json: bool) -> anyhow::Result<()> {
    let found = drawer_found(&outcome.result).map_err(anyhow::Error::msg)?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(outcome).context("serialise the memory envelope")?
        );
    }
    if !found {
        let palace = outcome.palace.as_deref().unwrap_or("(none resolved)");
        eprintln!("drawer {} not found in palace {palace}", drawer_id.trim());
        std::io::stdout().flush().ok();
        std::process::exit(EXIT_DRAWER_NOT_FOUND);
    }
    if !json {
        print_drawer(outcome);
    }
    Ok(())
}

/// Print one drawer's fields, then its full content (#13438).
///
/// Nothing parses this; `--json` is the machine surface.
fn print_drawer(outcome: &MemoryVerbOutcome) {
    let palace = outcome.palace.as_deref().unwrap_or("(none resolved)");
    let drawer = &outcome.result["drawer"];
    let field = |key: &str| match &drawer[key] {
        Value::Null => "-".to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let tags: Vec<&str> = drawer["tags"]
        .as_array()
        .map(|t| t.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    println!("drawer      {} → palace {palace}", field("drawer_id"));
    println!("type        {}", field("drawer_type"));
    println!("importance  {}", field("importance"));
    println!("created_at  {}", field("created_at"));
    println!("expires_at  {}", field("expires_at"));
    println!("fact_key    {}", field("fact_key"));
    println!("tags        {}", tags.join(", "));
    println!("accessed    {} time(s)", field("access_count"));
    println!();
    println!("{}", drawer["content"].as_str().unwrap_or(""));
}

/// Run `tm memory forget --fact-key <key>`.
///
/// Why (#9340): an operator knows a slot (`pr:<n>/state`), not the UUID of the
/// drawer holding it; the supervisor ruled the CLI resolves one from the other.
/// What: [`resolve_fact_key`] lists the palace and picks the one live occupant,
/// refusing every unprovable case before anything is deleted. The forget then
/// goes through [`run`] as the id form, pinned to the palace and socket the
/// listing used, so its checks and output are the id form's own.
/// Not atomic: a write to the slot between the listing and the forget retires
/// the listed drawer, and the forget then removes that retired drawer.
/// Test: `forget_by_fact_key_forgets_the_one_listed_occupant`,
/// `forget_by_fact_key_with_no_match_fails_closed`.
pub(crate) async fn run_forget_fact_key(
    fact_key: &str,
    palace: Option<String>,
    memory_socket: Option<PathBuf>,
    json: bool,
) -> anyhow::Result<()> {
    let opts = MemoryVerbOptions {
        palace,
        socket: memory_socket,
        cwd: None,
    };
    let target = resolve_fact_key(fact_key, &opts).await?;
    let verb = MemoryVerb::Forget {
        drawer_id: target.drawer_id,
    };
    run(verb, Some(target.palace), Some(target.socket), json).await
}

/// Render the human summary.
///
/// Why: an operator running this by hand wants the hits, or the one line saying
/// what the write did — not the envelope. Nothing parses this; `--json` is the
/// machine surface.
/// What: a recall prints one line per hit plus a count; a write prints the
/// daemon's own `status`, its reason when it skipped, and the drawer id when it
/// stored. A palace index (the #6318 answer to a recall with no palace) prints
/// the hint the daemon supplied. A `refusal` adds a WARNING line (#9142).
/// A recall ends with [`exact_note`], when there is one (#14232).
/// Test: `a_recall_ends_with_the_note_of_the_exact_lookup`; the rest is
/// cosmetic and exercised through `tests/memory_verbs_socket.rs`.
fn print_summary(outcome: &MemoryVerbOutcome, refusal: Option<&str>) {
    let palace = outcome.palace.as_deref().unwrap_or("(none resolved)");
    match outcome.count {
        Some(count) => {
            let results = outcome
                .result
                .get("results")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            for hit in results {
                let score = hit.get("score").and_then(Value::as_f64).unwrap_or(0.0);
                let layer = hit.get("layer").and_then(Value::as_str).unwrap_or("-");
                let content = hit.get("content").and_then(Value::as_str).unwrap_or("");
                println!("[{score:.3}] {layer:<10} {}", snippet(content));
            }
            if let Some(hint) = outcome.result.get("hint").and_then(Value::as_str) {
                println!("{hint}");
            }
            println!("\n{count} hit(s) from palace {palace}");
            // #14232: last, so what could not be checked is not scrolled past.
            if let Some(note) = exact_note(&outcome.result) {
                println!("{note}");
            }
        }
        None => {
            let status = outcome
                .result
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("stored");
            let drawer = outcome
                .result
                .get("drawer_id")
                .and_then(Value::as_str)
                .unwrap_or("-");
            match outcome.result.get("reason").and_then(Value::as_str) {
                Some(reason) => println!("{status} → palace {palace}: {reason}"),
                None => println!("{status} {drawer} → palace {palace}"),
            }
            if let Some(reason) = refusal {
                println!("WARNING: slot refused: {reason} — drawer {drawer} was stored unslotted");
            }
        }
    }
}

/// What the daemon says about the numbers and names of the question (#14232).
///
/// Why: "0 hits" must not read as "no memory holds it" when part of the search
/// failed, and a holder below the snippet's first line is otherwise not seen.
/// What: the `note` of `text_search`, when the question has a literal or the
/// state is not `ok`. `None` without the field: exact lookup is off, or the
/// daemon predates it. A report that has something to say but no note gives a
/// line that says so, never silence.
/// Test: `a_recall_ends_with_the_note_of_the_exact_lookup`,
/// `a_recall_without_an_exact_lookup_prints_no_note`.
pub(crate) fn exact_note(result: &Value) -> Option<String> {
    let report = result.get("text_search").filter(|r| !r.is_null())?;
    let asked = report["exact"].as_array().is_some_and(|e| !e.is_empty());
    if !asked && report["state"].as_str() == Some("ok") {
        return None;
    }
    let note = report["note"].as_str().filter(|n| !n.trim().is_empty());
    Some(note.unwrap_or(NOTE_MISSING).to_string())
}

/// One line of `content`, capped at [`SNIPPET_CHARS`] characters.
fn snippet(content: &str) -> String {
    let first = content.lines().next().unwrap_or("").trim();
    if first.chars().count() <= SNIPPET_CHARS {
        return first.to_string();
    }
    let cut: String = first.chars().take(SNIPPET_CHARS).collect();
    format!("{cut}…")
}
