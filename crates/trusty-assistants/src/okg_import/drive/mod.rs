//! `ta okg import-drive`: the own documents of one Google account into the
//! knowledge tree of one assistant, and the undo of such a run. #14482
//!
//! Why: the owner wants an assistant to know their documents, minus the
//! folders they listed, and to see the numbers before a byte is read.
//! What: [`run`] takes the account and its address from the `[okg.import]`
//! table the mail import uses, reads the leave-out list, asks Google whose
//! Drive the sign-in opens, lists the own files of the last twelve months
//! ([`select`]), and hands the text of each new or changed one ([`extract`])
//! to [`trusty_okf::import::documents`]. A dry run ends before the first
//! download. A file that fails is counted and named in the private list, and
//! the run goes on; a failed sign-in, a lasting rate limit or
//! [`MOST_FAILURES`] failures in a row stop it.
//! Nothing printed holds a name, an address or text: [`Report`] is numbers
//! and [`DriveError`] is fixed words. The only calls to Google are the four
//! of [`DriveSource`], all reads.
//! Test: `super::drive::tests`.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use trusty_gworkspace::api::auth::TokenStorage;
use trusty_gworkspace::api::client::BaseClient;
use trusty_gworkspace::api::drive_reader::{
    DocKind, DriveItem, DrivePage, DriveReader, Listing, MAX_CONTENT, ReadError, Wait,
};
use trusty_okf::OkfError;
use trusty_okf::build::registry::{ConnectorParams, Locator, SourceSpec};
use trusty_okf::import::documents::{Document, DocumentImport, State, Undone};

use self::extract::{NO_TEXT, TOO_LARGE, TOO_LONG};
use self::leave_out::{LeaveOut, ListError};
use self::report::{Report, Rows};
use self::select::{Found, Selection};
use super::{ImportMailError, MAILBOX_KEY, allowed, sha256};
use crate::assistants::home::OKG_DIR;

mod extract;
mod leave_out;
mod report;
mod select;
#[cfg(test)]
mod tests;

/// The name of the source in the tree.
const STORE: &str = "drive";
/// So many failures in a row are no longer the fault of single files.
const MOST_FAILURES: usize = 10;
/// The reason of a file that is gone when it is read.
const GONE: &str = "deleted since it was listed";

/// `ta okg import-drive`'s arguments.
#[derive(clap::Args, Debug, Clone)]
pub(crate) struct ImportDriveArgs {
    /// The assistant instance whose <home>/okg receives the documents.
    pub instance: String,
    /// The Google sign-in to read with; must be the `account` of the
    /// `[okg.import]` table in the assistant's config.toml.
    #[arg(long)]
    pub account: String,
    /// The private list (mode 600) of folders that stay out: one
    /// `reason<TAB>folder / subfolder` per line. Without it nothing is read.
    #[arg(long, required_unless_present = "undo")]
    pub leave_out: Option<PathBuf>,
    /// List and count only: no file is opened and nothing is written.
    #[arg(long)]
    pub dry_run: bool,
    /// Write the list of files, with names, to this file (mode 600): a new
    /// one, or the list of an earlier run, which it replaces.
    #[arg(long)]
    pub list_file: Option<PathBuf>,
    /// Take back what the run of this name wrote; no call to Google.
    #[arg(long, conflicts_with_all = ["leave_out", "dry_run", "list_file"])]
    pub undo: Option<String>,
}

/// Why an import did not run or did not end. No message holds a name.
#[derive(Debug, thiserror::Error)]
pub(crate) enum DriveError {
    #[error("{0}")]
    Refused(ImportMailError),
    #[error("{0}")]
    Tree(ImportMailError),
    #[error("{0}")]
    LeaveOut(#[from] ListError),
    #[error("the list file cannot be written; name a new file, or the list of an earlier run")]
    ListFile,
    #[error("the sign-in opens the Drive of another address than [okg.import] names")]
    WrongAccount,
    #[error(
        "{0} listed folders match no folder of the Drive; nothing was opened. A dry run names \
         their lines"
    )]
    Unmatched(usize),
    #[error("this assistant's tree has no undo list of that name")]
    NoSuchRun,
    #[error("{0}; what was written stays, and the same command goes on from there")]
    Google(#[from] ReadError),
    #[error("Google gave the same page twice; try again later")]
    SamePage,
    #[error("too many files in a row failed; what was written stays, try again later")]
    TooManyFailures,
    #[error("the run is not complete; see the lines above")]
    NotComplete,
}

impl DriveError {
    /// Whether the request was refused, as opposed to a failed run.
    pub(crate) fn is_refusal(&self) -> bool {
        match self {
            Self::Refused(e) => e.is_refusal(),
            Self::LeaveOut(_)
            | Self::ListFile
            | Self::WrongAccount
            | Self::Unmatched(_)
            | Self::NoSuchRun => true,
            Self::Tree(_)
            | Self::Google(_)
            | Self::SamePage
            | Self::TooManyFailures
            | Self::NotComplete => false,
        }
    }
}

impl From<OkfError> for DriveError {
    fn from(e: OkfError) -> Self {
        match ImportMailError::from(e) {
            e @ ImportMailError::Link => Self::Refused(e),
            e => Self::Tree(e),
        }
    }
}

/// Where the documents come from; Google, or a fake in a test.
#[async_trait]
pub(crate) trait DriveSource: Sync {
    /// The address of the Drive's owner, in lower case.
    async fn address(&self) -> Result<String, ReadError>;
    /// The id of the top folder.
    async fn top(&self) -> Result<String, ReadError>;
    /// One page of the own files or folders changed from `after` to `before`.
    async fn list(
        &self,
        me: &str,
        what: Listing,
        after: DateTime<Utc>,
        before: DateTime<Utc>,
        page: Option<&str>,
    ) -> Result<DrivePage, ReadError>;
    /// The content of one file.
    async fn content(&self, id: &str, kind: DocKind) -> Result<Vec<u8>, ReadError>;
}

#[async_trait]
impl DriveSource for DriveReader {
    async fn address(&self) -> Result<String, ReadError> {
        DriveReader::address(self).await
    }

    async fn top(&self) -> Result<String, ReadError> {
        DriveReader::top(self).await
    }

    async fn list(
        &self,
        me: &str,
        what: Listing,
        after: DateTime<Utc>,
        before: DateTime<Utc>,
        page: Option<&str>,
    ) -> Result<DrivePage, ReadError> {
        DriveReader::list(self, me, what, after, before, page).await
    }

    async fn content(&self, id: &str, kind: DocKind) -> Result<Vec<u8>, ReadError> {
        DriveReader::content(self, id, kind).await
    }
}

/// Run `ta okg import-drive` against the real assistants root and Google.
///
/// What: the sign-in store is the one under the user's home, and only the
/// named account is used. The numbers are printed also after a stop, with the
/// name of the undo list.
/// Test: `tests::the_documents_become_entries`, `tests::an_undo_needs_no_google`.
pub(crate) async fn run(args: &ImportDriveArgs) -> anyhow::Result<()> {
    let root = crate::assistants::assistants_root()?;
    if let Some(name) = &args.undo {
        let done = undo(&root, args, name, Utc::now())?;
        println!(
            "okg import-drive: undone\nentries: removed={} restored={} already={} left_alone={}",
            done.removed, done.restored, done.already, done.left
        );
        return Ok(());
    }
    let store = dirs::home_dir()
        .ok_or_else(|| anyhow::anyhow!("no home directory"))?
        .join(".gworkspace-mcp/tokens.json");
    let client = BaseClient::with_storage(TokenStorage::with_path(store))?;
    let reader = DriveReader::new(client, &args.account, Wait::default());
    let (report, stopped) = import(&root, args, &reader, Utc::now()).await?;
    if let Some(e) = stopped {
        // A report that ends with "done" would be wrong here.
        if let Some(name) = &report.undo {
            println!("okg import-drive: stopped\nto take this run back: --undo {name}");
        }
        return Err(e.into());
    }
    println!("{report}");
    match report.is_whole() {
        true => Ok(()),
        false => Err(DriveError::NotComplete.into()),
    }
}

/// The source of `account` as the tree registers it.
fn store(account: &str, hash: &str, now: DateTime<Utc>) -> SourceSpec {
    let value = |s: &str| toml::Value::String(s.to_string());
    let mut params = ConnectorParams::new();
    params.insert("account", value(account));
    // The key of the mail import: one account serves one assistant.
    params.insert(MAILBOX_KEY, value(hash));
    let kind = "google-drive".to_string();
    let locator = Locator::Connector { kind, params };
    SourceSpec::new(STORE, Some("documents"), locator, &now.to_rfc3339())
}

/// Import the documents `source` gives into one assistant under `root`.
///
/// What: every check that needs no Google runs first; then the owner of the
/// Drive; then the listing; then, unless the run is dry, the files. The
/// second value is why a run stopped after its first download began.
/// Test: `super::drive::tests`.
pub(crate) async fn import(
    root: &Path,
    args: &ImportDriveArgs,
    source: &dyn DriveSource,
    now: DateTime<Utc>,
) -> Result<(Report, Option<DriveError>), DriveError> {
    let checked = allowed(root, &args.instance, &args.account);
    let (home, settings, hash) = checked.map_err(DriveError::Refused)?;
    let list = args.leave_out.as_deref().ok_or(ListError::Unreadable)?;
    let mut list = LeaveOut::read(list)?;
    let store = store(&settings.account, &hash, now);
    let open = |dry: bool| {
        let (store, at) = (store.clone(), now.fixed_offset());
        DocumentImport::open(home.path(), OKG_DIR, store, dry, at)
    };
    // Refuses a link or an unreadable tree before any call to Google.
    drop(open(true)?);
    let mut rows = Rows::open(args.list_file.as_deref())?;
    if source.address().await? != settings.mailbox {
        return Err(DriveError::WrongAccount);
    }
    let selection = select::select(source, &settings.mailbox, &mut list, now).await?;
    if !args.dry_run && !selection.unmatched.is_empty() {
        // A listed folder with a new name would no longer be left out.
        return Err(DriveError::Unmatched(selection.unmatched.len()));
    }
    let mut run = open(args.dry_run)?;
    let mut report = Report {
        dry_run: args.dry_run,
        files: selection.files.len(),
        incomplete: selection.incomplete,
        unmatched: selection.unmatched.clone(),
        ..Report::default()
    };
    let read = read_all(source, &selection, &mut run, &mut report, &mut rows).await;
    report.undo = run.run_name().map(String::from);
    // Also after a stop: the entries get their log, the owner the names.
    let (finished, saved) = (run.finish(), rows.save());
    let stopped = read.and(finished.map_err(DriveError::from)).and(saved);
    Ok((report, stopped.err()))
}

/// Take back the run `name` in one assistant under `root`.
///
/// Test: `tests::an_undo_needs_no_google`.
fn undo(
    root: &Path,
    args: &ImportDriveArgs,
    name: &str,
    now: DateTime<Utc>,
) -> Result<Undone, DriveError> {
    let checked = allowed(root, &args.instance, &args.account);
    let (home, settings, hash) = checked.map_err(DriveError::Refused)?;
    let store = store(&settings.account, &hash, now);
    let at = now.fixed_offset();
    // A name without a list must not make a tree or a lock file.
    if !home.okg_dir().is_dir() {
        return Err(DriveError::NoSuchRun);
    }
    let mut run = DocumentImport::open(home.path(), OKG_DIR, store, false, at)?;
    let done = run.undo(name);
    run.finish()?;
    done?.ok_or(DriveError::NoSuchRun)
}

/// Go through the selected files, oldest first.
async fn read_all(
    source: &dyn DriveSource,
    selection: &Selection,
    run: &mut DocumentImport,
    report: &mut Report,
    rows: &mut Rows,
) -> Result<(), DriveError> {
    let mut in_a_row = 0;
    for found in &selection.files {
        if let Some(reason) = &found.out {
            *report.out.entry(reason.clone()).or_default() += 1;
            rows.add("left-out", reason, found);
            continue;
        }
        let item = &found.item;
        // The reader gives a file no other form; a folder is none of them.
        let Some(kind) = item.kind else {
            continue;
        };
        let version = version(item);
        let mut state = run.state(&item.id, &version)?;
        if matches!(state, State::New | State::Changed) {
            if let Some(why) = held(item, kind) {
                hold(report, rows, why, found);
                continue;
            }
            if !report.dry_run {
                match fetch(source, item, kind).await {
                    Ok(doc) => {
                        in_a_row = 0;
                        state = run.apply(&doc, &version)?;
                    }
                    Err(Miss::Held(why)) => {
                        // Each of them leaves a thread behind.
                        in_a_row = if why == TOO_LONG { in_a_row + 1 } else { 0 };
                        hold(report, rows, why, found);
                        enough(in_a_row)?;
                        continue;
                    }
                    Err(Miss::Failed(e)) => {
                        in_a_row += 1;
                        report.failed += 1;
                        rows.add("failed", &e.to_string(), found);
                        enough(in_a_row)?;
                        continue;
                    }
                    Err(Miss::Stop(e)) => {
                        rows.add("failed", &e.to_string(), found);
                        return Err(e.into());
                    }
                }
            }
        }
        match state {
            State::New | State::Changed => {
                let new = state == State::New;
                let count = if new {
                    &mut report.new
                } else {
                    &mut report.changed
                };
                *count += 1;
                *report.kinds.entry(kind).or_default() += 1;
                rows.add(if new { "new" } else { "changed" }, "", found);
            }
            State::Present => {
                report.present += 1;
                rows.add("present", "", found);
            }
            State::Left(why) => {
                *report.left.entry(why).or_default() += 1;
                rows.add("left-alone", why, found);
            }
        }
    }
    Ok(())
}

/// The version of a file: its time, and its name because a rename alone may
/// keep the time.
fn version(item: &DriveItem) -> String {
    let at = item.modified.to_rfc3339_opts(SecondsFormat::Millis, true);
    format!("{at}/{}", &sha256(&item.name)[..8])
}

/// Why a file is known not to become an entry before it is opened.
fn held(item: &DriveItem, kind: DocKind) -> Option<&'static str> {
    // Drive's size of a Google document is not the size of its export.
    match item.size.filter(|_| kind.export().is_none()) {
        Some(0) => Some(NO_TEXT),
        Some(n) if n > MAX_CONTENT as u64 => Some(TOO_LARGE),
        _ => None,
    }
}

fn hold(report: &mut Report, rows: &mut Rows, why: &'static str, found: &Found) {
    *report.held.entry(why).or_default() += 1;
    rows.add("held", why, found);
}

fn enough(in_a_row: usize) -> Result<(), DriveError> {
    match in_a_row < MOST_FAILURES {
        true => Ok(()),
        false => Err(DriveError::TooManyFailures),
    }
}

/// Why a file gave no document.
enum Miss {
    /// It cannot become an entry in this version.
    Held(&'static str),
    /// Google did not give it this time.
    Failed(ReadError),
    /// No further read makes sense.
    Stop(ReadError),
}

/// Read one file and take its text out.
///
/// Test: `tests::a_failed_file_is_counted_and_the_run_goes_on`,
/// `tests::a_lost_sign_in_or_a_row_of_failures_stops_the_run`.
async fn fetch(
    source: &dyn DriveSource,
    item: &DriveItem,
    kind: DocKind,
) -> Result<Document, Miss> {
    let bytes = source.content(&item.id, kind).await.map_err(|e| match e {
        ReadError::Missing => Miss::Held(GONE),
        ReadError::TooLarge => Miss::Held(TOO_LARGE),
        // A server error on one export says nothing about the next one.
        ReadError::Limited(500..=599) => Miss::Failed(e),
        ReadError::SignIn | ReadError::Limited(_) => Miss::Stop(e),
        ReadError::Refused | ReadError::Status(_) | ReadError::Network | ReadError::BadReply => {
            Miss::Failed(e)
        }
    })?;
    let text = extract::text_of(kind, bytes).await.map_err(Miss::Held)?;
    Ok(Document {
        file: item.id.clone(),
        title: super::text::line(&item.name),
        kind: kind.as_str(),
        link: item.link.clone(),
        modified: item.modified,
        text,
    })
}
