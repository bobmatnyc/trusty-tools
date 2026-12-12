//! `ta contacts ingest|list|threshold|export|import` (#13436).
//!
//! Why: the owner needs one command surface over an assistant's contact
//! tables, and a test needs the real binary's exit codes.
//! What: [`run`] parses the verb's flags by hand and acts on the assistant's
//! [`ContactStore`] as the owner; there is no `--as`. Text output by
//! default, one JSON object with `--json` (`export` always prints JSON).
//! Warnings go to stderr in text mode and into the object in JSON mode. A
//! refused request is a [`ContactError`] whose [`ContactError::is_refusal`]
//! maps to exit [`super::EXIT_REFUSED`] in `cli::run_to_completion`; a
//! store failure exits 1. `import` previews and writes nothing unless
//! `--apply` is given. Every verb that reads the store shows the store's
//! warnings; a write over lines this build cannot read is refused unless
//! `--allow-unread-lines` is given (#13436).
//! Test: `tests/contacts_cli.rs`.

use std::collections::BTreeMap;

use anyhow::Result;
use chrono::Utc;
use serde_json::json;

use super::fixture::read_fixture;
use super::fold::{Basis, ContactView, Settings};
use super::record::Table;
use super::store::ContactStore;
use super::transfer::{self, ImportPlan};
use super::{ContactError, IngestReport};

/// The one-line usage a refused command line prints after its reason.
pub const CONTACTS_USAGE_SHORT: &str = "usage: ta contacts ingest|list|threshold|export|import …; `ta contacts --help` prints the details";

/// `ta contacts --help`.
pub const CONTACTS_USAGE: &str = concat!(
    "Usage (every verb takes --assistant <id>; all but export take --json):\n  ",
    env!("TA_BIN_NAME"),
    " contacts ingest --table work|personal --fixture <gmail-fixture.json>\n  ",
    env!("TA_BIN_NAME"),
    " contacts list [--table work|personal] [--tier 1|2]\n  ",
    env!("TA_BIN_NAME"),
    " contacts threshold [--messages <n>] [--days <n>]\n  ",
    env!("TA_BIN_NAME"),
    " contacts export\n  ",
    env!("TA_BIN_NAME"),
    " contacts import --file <export.json> [--apply]\n\n\
An assistant's work and personal contact tables, kept in\n\
<home>/stores/contacts.jsonl, for the owner only. Tier 1: you replied to\n\
the contact's mail in its thread; mail you sent with no reply on record\n\
is Tier 1 provisional, not confirmed. Tier 2 (proposed): at least <n>\n\
messages within <days> days, 5 in 365 by default. A Gmail account feeds\n\
one table. Ingesting a fixture again adds nothing. import shows what it\n\
would change and writes nothing; --apply writes it. A store line from a\n\
newer build or of an unknown kind is skipped with a warning by every\n\
verb, and ingest, threshold and import --apply refuse to write over it\n\
unless --allow-unread-lines is given. A refused request exits 2; a store\n\
failure exits 1.\n",
);

const VERBS: &[&str] = &["ingest", "list", "threshold", "export", "import"];
const ONE_VALUE: &[&str] = &[
    "--assistant",
    "--table",
    "--fixture",
    "--tier",
    "--messages",
    "--days",
    "--file",
];
const SWITCHES: &[&str] = &["--json", "--apply", "--allow-unread-lines", "--help", "-h"];

/// One verb's parsed argv: flag values and switches.
#[derive(Debug, Default)]
struct Flags {
    values: BTreeMap<String, String>,
    switches: Vec<String>,
}

impl Flags {
    fn one(&self, flag: &str) -> Option<&str> {
        self.values.get(flag).map(String::as_str)
    }

    fn has(&self, flag: &str) -> bool {
        self.switches.iter().any(|s| s == flag) || self.values.contains_key(flag)
    }

    fn need(&self, flag: &str, what: &str) -> Result<&str, ContactError> {
        self.one(flag)
            .ok_or_else(|| ContactError::Usage(format!("`{flag} <{what}>` is required")))
    }

    fn number(&self, flag: &str) -> Result<Option<u32>, ContactError> {
        self.one(flag)
            .map(|raw| {
                raw.parse::<u32>()
                    .map_err(|_| ContactError::Invalid(format!("`{flag}` takes a whole number")))
            })
            .transpose()
    }
}

/// Split argv into flag values and switches; a positional word, an unknown
/// or repeated flag, or a flag missing its value is refused.
fn scan(words: &[String]) -> Result<Flags, ContactError> {
    let mut flags = Flags::default();
    let mut rest = words.iter();
    while let Some(word) = rest.next() {
        if flags.has(word) {
            return Err(ContactError::Usage(format!("`{word}` given twice")));
        }
        if SWITCHES.contains(&word.as_str()) {
            flags.switches.push(word.clone());
        } else if ONE_VALUE.contains(&word.as_str()) {
            let value = rest
                .next()
                .ok_or_else(|| ContactError::Usage(format!("`{word}` needs a value")))?;
            flags.values.insert(word.clone(), value.clone());
        } else if word.starts_with('-') {
            return Err(ContactError::Usage(format!("unknown flag `{word}`")));
        } else {
            return Err(ContactError::Usage(format!("unexpected word `{word}`")));
        }
    }
    Ok(flags)
}

/// `ta contacts …`: run one verb.
///
/// What: no verb, `help`, `--help` or `-h` prints [`CONTACTS_USAGE`].
/// Otherwise resolves `--assistant` to an existing home and runs the verb.
/// Test: `tests/contacts_cli.rs` — the whole file.
pub async fn run(words: &[String]) -> Result<()> {
    let Some((verb, rest)) = words.split_first() else {
        print!("{CONTACTS_USAGE}");
        return Ok(());
    };
    if matches!(verb.as_str(), "help" | "--help" | "-h") {
        print!("{CONTACTS_USAGE}");
        return Ok(());
    }
    let flags = scan(rest)?;
    if flags.has("--help") || flags.has("-h") {
        print!("{CONTACTS_USAGE}");
        return Ok(());
    }
    Ok(run_verb(verb, &flags).await?)
}

async fn run_verb(verb: &str, flags: &Flags) -> Result<(), ContactError> {
    if !VERBS.contains(&verb) {
        return Err(ContactError::Usage(format!(
            "unknown contacts verb `{verb}`"
        )));
    }
    let id = flags.need("--assistant", "id")?;
    let home = crate::ask::daemon::resolve_home(None, id)
        .map_err(|e| ContactError::UnknownAssistant(e.to_string()))?;
    // #13436: writing over unread store lines needs this explicit switch.
    let store = ContactStore::for_home(&home).allowing_unread(flags.has("--allow-unread-lines"));
    let json = flags.has("--json");
    let now = Utc::now();
    match verb {
        "ingest" => {
            let table = Table::parse(flags.need("--table", "work|personal")?)?;
            let text = read_input(flags.need("--fixture", "file")?)?;
            let report = store.ingest(table, &read_fixture(&text)?, now).await?;
            print_ingest(&report, json);
        }
        "list" => {
            let table = flags.one("--table").map(Table::parse).transpose()?;
            let tier = match flags.number("--tier")? {
                None => None,
                Some(t @ (1 | 2)) => Some(t),
                Some(_) => return Err(ContactError::Invalid("`--tier` is 1 or 2".to_string())),
            };
            let fold = store.fold()?;
            let views: Vec<ContactView> = fold
                .views(table, now)
                .into_iter()
                .filter(|v| tier.is_none_or(|t| v.tiers.iter().any(|m| u32::from(m.tier) == t)))
                .collect();
            print_list(&views, fold.warnings(), json);
        }
        "threshold" => {
            // #13436: the threshold read shows the store's warnings too.
            let fold = store.fold()?;
            let current = fold.settings();
            let (messages, days) = (flags.number("--messages")?, flags.number("--days")?);
            let settings = match (messages, days) {
                (None, None) => current,
                _ => {
                    let wanted = Settings {
                        tier2_min_messages: messages.unwrap_or(current.tier2_min_messages),
                        tier2_window_days: days.unwrap_or(current.tier2_window_days),
                    };
                    store.set_threshold(wanted, now).await?
                }
            };
            print_threshold(settings, &fold.store_warnings(), json);
        }
        "export" => {
            let fold = store.fold()?;
            warn_all(fold.warnings());
            let doc = transfer::export(&fold, now);
            let text = serde_json::to_string_pretty(&doc)
                .map_err(|e| ContactError::Invalid(format!("the export did not serialize: {e}")))?;
            println!("{text}");
        }
        "import" => {
            let text = read_input(flags.need("--file", "file")?)?;
            let apply = flags.has("--apply");
            let plan = match apply {
                true => transfer::apply(&store, &text, now).await?,
                false => transfer::plan(&store.fold()?, &text)?,
            };
            print_plan(&plan, apply, json);
        }
        other => {
            return Err(ContactError::Usage(format!(
                "unknown contacts verb `{other}`"
            )));
        }
    }
    Ok(())
}

/// Read a fixture or import file; a read failure is a refusal.
fn read_input(path: &str) -> Result<String, ContactError> {
    std::fs::read_to_string(path)
        .map_err(|e| ContactError::Invalid(format!("cannot read `{path}`: {e}")))
}

fn warn_all(warnings: &[String]) {
    for warning in warnings {
        eprintln!("warning: {warning}");
    }
}

fn print_ingest(report: &IngestReport, json: bool) {
    if json {
        println!("{}", json!(report));
        return;
    }
    warn_all(&report.warnings);
    println!(
        "ingested {} message(s) from {} into the {} table: {} new interaction(s), {} already held, {} warning(s)",
        report.messages,
        report.account,
        report.table.as_str(),
        report.added,
        report.already,
        report.warnings.len()
    );
}

fn print_list(views: &[ContactView], warnings: &[String], json: bool) {
    if json {
        println!("{}", json!({ "contacts": views, "warnings": warnings }));
        return;
    }
    warn_all(warnings);
    if views.is_empty() {
        eprintln!("no contacts");
    }
    for view in views {
        println!(
            "{}  {}  {}  {} message(s)",
            view.table.as_str(),
            view.email,
            view.name.as_deref().unwrap_or("-"),
            view.messages
        );
        for member in &view.tiers {
            // #13436: a provisional Tier 1 says so on its own line.
            let label = match member.basis {
                Basis::Provisional => " (provisional)",
                _ => "",
            };
            println!("    tier {}{label}: {}", member.tier, member.reason);
        }
    }
}

fn print_threshold(settings: Settings, warnings: &[String], json: bool) {
    if json {
        println!(
            "{}",
            json!({
                "tier2_min_messages": settings.tier2_min_messages,
                "tier2_window_days": settings.tier2_window_days,
                "warnings": warnings,
            })
        );
    } else {
        warn_all(warnings);
        println!(
            "Tier 2 (proposed): at least {} messages within {} days",
            settings.tier2_min_messages, settings.tier2_window_days
        );
    }
}

/// The import plan: what would change (preview) or what changed (`--apply`).
fn print_plan(plan: &ImportPlan, applied: bool, json: bool) {
    if json {
        println!("{}", json!({ "applied": applied, "plan": plan }));
        return;
    }
    warn_all(&plan.warnings);
    let mode = match applied {
        true => "applied",
        false => "preview, nothing written",
    };
    println!("import version {}: {mode}", plan.version);
    if let Some(s) = &plan.settings {
        println!("settings: {} -> {}", s.from, s.to);
    }
    for change in &plan.changes {
        let verb = if change.new { "add" } else { "change" };
        let fields: Vec<String> = change
            .fields
            .iter()
            .map(|f| format!("{} `{}` -> `{}`", f.field, f.from, f.to))
            .collect();
        println!(
            "{verb} {} {}: {}",
            change.table.as_str(),
            change.email,
            if fields.is_empty() {
                "new contact".to_string()
            } else {
                fields.join(", ")
            }
        );
    }
    println!("unchanged: {}", plan.unchanged);
    for problem in &plan.problems {
        println!("problem: {problem}");
    }
    if !applied && plan.unread_lines > 0 {
        println!(
            "--apply would be refused: the store holds {} line(s) this build cannot read (--allow-unread-lines writes anyway)",
            plan.unread_lines
        );
    } else if !applied && !plan.problems.is_empty() {
        println!("--apply would be refused until every problem is fixed");
    } else if !applied && !plan.is_noop() {
        println!("run again with --apply to write these changes");
    }
}
