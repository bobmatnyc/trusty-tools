//! `ta okg ingest`: seed one assistant's OKG from a document root (#12453),
//! and the `ta okg` parser; its read verbs are `crate::okg_read`, the mail
//! import is `crate::okg_import` (#14391).
//!
//! Why: the only doc-store ingest was the model tool `okg_ingest_docstore`,
//! so seeding an assistant's graph took a model turn. The operator needs one
//! deterministic command. The tool's `agent` argument cannot reach the
//! assistant's own store: it maps to `<knowledge_dir>/<slug>`, and `root`
//! must sit under the knowledge directory, while `ta ask` searches
//! `<home>/okg`.
//! What: [`run`] parses the verb, resolves the instance home, and calls
//! [`crate::tools::okg::docstore::ingest_into_store`] with a store at
//! `<home>/okg` and the operator's `[okg] docstore_roots` policy. It refuses a
//! document root that contains the store or sits inside it, so the root is
//! only read. It prints counts on stdout and never any content. #12746: each
//! failed item and unreadable file goes to stderr, one line each, by its path
//! relative to the root and a reason kind; an item failure exits
//! [`EXIT_ITEMS_FAILED`].
//! Test: `tests/okg_ingest_cli.rs`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use trusty_okf::build::policy::DocStorePolicy;
use trusty_okf::profile::Profile;

use crate::assistants::home::AssistantHome;
use crate::cli::BIN_NAME;
use crate::kb::store::KbStore;
use crate::tools::traits::ToolResult;

/// The undo and exit-code notes `ta okg ingest --help` prints.
const AFTER_HELP: &str = "Undo in this release: copy the assistant's okg directory \
(<home>/okg) before the run, and restore that copy to undo it. There is no \
undo verb.

Each failed item and unreadable file is named on stderr by its path relative \
to --root and a reason kind, first 50 of each. Exit status: 0 when every item \
was written or skipped, including a run with unreadable files only (they are \
reported and left out, as binary files are); 3 when at least one item failed \
(failed > 0); 1 on any other error.";

/// #12746: the exit status of a run that refused at least one item. Distinct
/// from 1 (any other error) and 2 (clap's usage error).
pub(crate) const EXIT_ITEMS_FAILED: u8 = 3;

/// #12746: at most this many failed items, and as many unreadable files, are
/// named on stderr; the rest are counted in one closing line.
const MAX_NAMED: usize = 50;

/// A run that finished and printed its counts, but refused at least one item.
///
/// Why (#12746): the run exited 0 with `failed > 0`, so a script saw success.
/// What: [`crate::cli::run_to_completion`] maps it to [`EXIT_ITEMS_FAILED`].
/// Test: `failed_and_unreadable_items_are_named_and_the_run_exits_3`.
#[derive(Debug, thiserror::Error)]
#[error("okg ingest: {0} item(s) failed; each is named above")]
pub(crate) struct ItemsFailed(pub usize);

/// `ta okg <verb>`.
#[derive(clap::Parser, Debug)]
#[command(
    name = concat!(env!("TA_BIN_NAME"), " okg"),
    about = "Build or read an assistant's knowledge graph (OKG) without a model turn."
)]
struct OkgParser {
    #[command(subcommand)]
    verb: OkgVerb,
}

#[derive(clap::Subcommand, Debug)]
enum OkgVerb {
    /// Ingest a directory of text documents into an assistant's own OKG
    /// (<home>/okg, the store `ask` searches). Unchanged files are skipped by
    /// content hash, so a rerun reports 0 new. The document root is only read.
    #[command(after_help = AFTER_HELP)]
    Ingest(IngestArgs),
    /// Import the sent mail of one Google account into an assistant's own OKG:
    /// the mails, the people they went to and the relation between them.
    /// Account, mailbox and window stand in [okg.import] of its config.toml.
    /// Unchanged mails are not read again; nothing is changed at Google.
    // #14391
    ImportMail(crate::okg_import::ImportMailArgs),
    /// Import the own Google Drive documents of the last twelve months into an
    /// assistant's own OKG, minus the folders of a private leave-out list.
    /// The account stands in [okg.import] of its config.toml. Unchanged files
    /// are not read again; nothing is changed at Google. Start with --dry-run.
    // #14482
    ImportDrive(crate::okg_import::drive::ImportDriveArgs),
    /// Add the contacts of this Mac to the people of the one assistant whose
    /// config.toml has [okg.contacts]. The Mac app calls this through the
    /// console; the contacts come as JSON on stdin, and the answer is counts.
    // #14462
    ImportContacts(crate::okg_import::contacts::ImportContactsArgs),
    // #14392: the verbs that only read an assistant's own OKG.
    #[command(flatten)]
    Read(crate::okg_read::cli::ReadVerb),
}

/// `ta okg ingest`'s arguments.
#[derive(clap::Args, Debug, Clone)]
pub(crate) struct IngestArgs {
    /// The assistant instance whose <home>/okg receives the documents.
    pub instance: String,
    /// The document root. Must be under an `[okg] docstore_roots` entry
    /// (default $HOME) and outside the assistant's okg directory.
    #[arg(long)]
    pub root: PathBuf,
    /// Stable name for this document root; the same id again updates it.
    #[arg(long = "source-id")]
    pub source_id: String,
    /// Extensions to accept, without dots; repeat or comma-separate. Omitted:
    /// the built-in text set.
    #[arg(long = "ext", value_delimiter = ',')]
    pub extensions: Vec<String>,
    /// A file or directory NAME glob to skip, e.g. `requirements*.txt`,
    /// `node_modules`; repeatable. A matching directory is not entered.
    /// Applies to this run only.
    #[arg(long = "exclude")]
    pub exclude: Vec<String>,
    /// KB collection to write into (default `sources`).
    #[arg(long)]
    pub collection: Option<String>,
}

/// `ta okg …` from the argv tail starting at the literal `okg` token.
///
/// Why/What: see the module doc. clap prints help and usage errors itself.
/// Test: `ingest_seeds_the_okg_then_reruns_with_nothing_new`.
pub(crate) async fn run(argv_tail: &[String]) -> Result<()> {
    use clap::Parser as _;
    let argv = std::iter::once(format!("{BIN_NAME} okg")).chain(argv_tail[1..].iter().cloned());
    let parsed = match OkgParser::try_parse_from(argv) {
        Ok(parsed) => parsed,
        Err(e) => {
            // #14392: with `--json` a read verb's refusal is JSON too.
            crate::okg_read::cli::note_usage_error(&argv_tail[1..], &e)?;
            e.exit()
        }
    };
    let args = match parsed.verb {
        OkgVerb::Ingest(args) => args,
        OkgVerb::ImportMail(args) => return crate::okg_import::run(&args).await,
        OkgVerb::ImportDrive(args) => return crate::okg_import::drive::run(&args).await,
        OkgVerb::ImportContacts(args) => return crate::okg_import::contacts::run(&args).await,
        OkgVerb::Read(verb) => return crate::okg_read::cli::run(&verb),
    };
    let home = crate::ask::daemon::resolve_home(None, &args.instance)?;
    let policy = crate::tools::okg::docstore_policy();
    let outcome = ingest(&home, &args, &policy).await?;
    println!("{}", outcome.summary);
    // #12746: name every failed item and unreadable file on stderr.
    for line in &outcome.named {
        eprintln!("{line}");
    }
    if outcome.failed > 0 {
        return Err(ItemsFailed(outcome.failed).into());
    }
    Ok(())
}

/// What one `ta okg ingest` run reports.
#[derive(Debug)]
pub(crate) struct IngestOutcome {
    /// The three count lines, for stdout.
    pub summary: String,
    /// #12746: one stderr line per failed item and unreadable file, capped.
    pub named: Vec<String>,
    /// #12746: how many items failed; non-zero exits [`EXIT_ITEMS_FAILED`].
    pub failed: usize,
}

/// Ingest `args.root` into `home`'s `<home>/okg` and return what to print.
///
/// Why: the testable body of [`run`]; the policy is a parameter so a test
/// needs no `$HOME`.
/// What: refuses a root that contains the okg directory or lies inside it,
/// then runs the shared engine. Every refusal happens before any write.
/// Test: `tests/okg_ingest_cli.rs`.
pub(crate) async fn ingest(
    home: &AssistantHome,
    args: &IngestArgs,
    policy: &DocStorePolicy,
) -> Result<IngestOutcome> {
    let okg = home.okg_dir();
    refuse_overlap(&args.root, &okg)?;
    let store = KbStore::new(okg.clone(), Profile::default_profile());
    let mut call = json!({
        "source_id": args.source_id,
        "path": args.root.to_string_lossy(),
        "exclude": args.exclude,
    });
    if !args.extensions.is_empty() {
        call["extensions"] = json!(args.extensions);
    }
    if let Some(c) = &args.collection {
        call["collection"] = json!(c);
    }
    let result = crate::tools::okg::docstore::ingest_into_store(&call, store, policy).await?;
    let text = match result {
        ToolResult::Success(text) => text,
        ToolResult::Error { message, .. } => anyhow::bail!(message),
    };
    let out: Value = serde_json::from_str(&text).context("ingest result is not JSON")?;
    let failed = entries(&out["ingest"]["failed"], "item_id");
    let unreadable = entries(&out["unreadable"], "path");
    let mut named = named_lines("failed", &failed);
    named.extend(named_lines("unreadable", &unreadable));
    Ok(IngestOutcome {
        summary: count_lines(&args.source_id, &okg, &out),
        named,
        failed: failed.len(),
    })
}

/// `(name, reason)` pairs of a JSON array of objects; empty when absent.
fn entries(list: &Value, name_key: &str) -> Vec<(String, String)> {
    let Some(list) = list.as_array() else {
        return Vec::new();
    };
    list.iter()
        .map(|v| (text(v, name_key), text(v, "reason")))
        .collect()
}

/// The string at `key`, or empty.
fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

/// One stderr line per entry, `okg ingest: <label>: <path> (<reason>)`,
/// the first [`MAX_NAMED`] only, then `… and N more <label>` (#12746).
/// Test: `named_lines_cap_the_list_and_count_the_rest`.
fn named_lines(label: &str, entries: &[(String, String)]) -> Vec<String> {
    let mut lines: Vec<String> = entries
        .iter()
        .take(MAX_NAMED)
        .map(|(name, reason)| format!("okg ingest: {label}: {name} ({reason})"))
        .collect();
    if entries.len() > MAX_NAMED {
        let more = entries.len() - MAX_NAMED;
        lines.push(format!("okg ingest: … and {more} more {label}"));
    }
    lines
}

/// Refuse a document root that contains `okg` or lies inside it.
///
/// Why (#12453): the root must only be read. With the store inside the root,
/// the run would write under the root; with the root inside the store, the
/// run would ingest its own output.
fn refuse_overlap(root: &Path, okg: &Path) -> Result<()> {
    let root = root
        .canonicalize()
        .with_context(|| format!("document root {} cannot be resolved", root.display()))?;
    // The okg directory may not exist yet: resolve the home and rejoin.
    let okg = match okg.canonicalize() {
        Ok(p) => p,
        Err(_) => match (okg.parent(), okg.file_name()) {
            (Some(parent), Some(name)) => parent
                .canonicalize()
                .with_context(|| format!("assistant home {} cannot be resolved", parent.display()))?
                .join(name),
            _ => okg.to_path_buf(),
        },
    };
    if okg.starts_with(&root) || root.starts_with(&okg) {
        anyhow::bail!(
            "document root {} overlaps the assistant's okg directory {}; the root must \
             not contain the store or sit inside it",
            root.display(),
            okg.display()
        );
    }
    Ok(())
}

/// The counts `ta okg ingest` prints: three lines, no file path or content.
fn count_lines(source_id: &str, okg: &Path, out: &Value) -> String {
    let n = |v: &Value, key: &str| v.get(key).and_then(Value::as_u64).unwrap_or(0);
    let len = |v: &Value, key: &str| v.get(key).and_then(Value::as_array).map_or(0, Vec::len);
    let (scan, ingest) = (&out["scan"], &out["ingest"]);
    format!(
        "okg ingest: source {source_id} into {}\n\
         files: scanned={} excluded={} excluded_dirs={} skipped_extension={} \
         skipped_binary={} unreadable={}\n\
         items: new={} changed={} unchanged={} tombstoned={} missing={} failed={}",
        okg.display(),
        n(scan, "text_files"),
        n(scan, "excluded_files"),
        n(scan, "excluded_dirs"),
        n(scan, "skipped_extension"),
        n(scan, "skipped_binary"),
        n(scan, "unreadable"),
        n(ingest, "ingested"),
        n(ingest, "updated"),
        n(ingest, "skipped"),
        n(ingest, "tombstoned"),
        len(ingest, "missing"),
        len(ingest, "failed"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why (#12746): a run with thousands of failures must not flood stderr.
    /// What: 52 entries print 50 named lines and one `… and 2 more` line.
    /// Test: itself.
    #[test]
    fn named_lines_cap_the_list_and_count_the_rest() {
        let all: Vec<(String, String)> = (0..MAX_NAMED + 2)
            .map(|i| (format!("d/{i}.md"), "collision".to_string()))
            .collect();
        let lines = named_lines("failed", &all);
        assert_eq!(lines.len(), MAX_NAMED + 1);
        assert_eq!(lines[0], "okg ingest: failed: d/0.md (collision)");
        assert_eq!(lines[MAX_NAMED], "okg ingest: … and 2 more failed");
        assert_eq!(named_lines("failed", &all[..1]).len(), 1);
    }
}
