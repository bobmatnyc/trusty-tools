//! `ta okg ingest`: seed one assistant's OKG from a document root (#12453).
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
//! only read. It prints counts, never a path inside the root or any content.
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

/// The undo note `ta okg ingest --help` prints.
const UNDO_NOTE: &str = "Undo in this release: copy the assistant's okg directory \
(<home>/okg) before the run, and restore that copy to undo it. There is no \
undo verb.";

/// `ta okg <verb>`.
#[derive(clap::Parser, Debug)]
#[command(
    name = concat!(env!("TA_BIN_NAME"), " okg"),
    about = "Build an assistant's knowledge graph (OKG) without a model turn."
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
    #[command(after_help = UNDO_NOTE)]
    Ingest(IngestArgs),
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
    let OkgVerb::Ingest(args) = OkgParser::parse_from(argv).verb;
    let home = crate::ask::daemon::resolve_home(None, &args.instance)?;
    let policy = crate::tools::okg::docstore_policy();
    let summary = ingest(&home, &args, &policy).await?;
    println!("{summary}");
    Ok(())
}

/// Ingest `args.root` into `home`'s `<home>/okg` and return the count lines.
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
) -> Result<String> {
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
    Ok(count_lines(&args.source_id, &okg, &out))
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
