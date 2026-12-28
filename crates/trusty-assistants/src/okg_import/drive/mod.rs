//! `ta okg import-drive`: the own documents of one Google account into the
//! knowledge tree of one assistant, and the undo of such a run. #14482
//!
//! Why: the owner wants an assistant to know their documents, minus the
//! folders they listed, and to see the numbers before a byte is read.
//! What: a dry run shows and writes a list ([`report`]); the owner accepts it,
//! and the real run takes only what stands in it ([`accepted`]).
//! [`run`] takes the account and its address from the `[okg.import]`
//! table the mail import uses, reads the leave-out list, asks Google whose
//! Drive the sign-in opens, lists the own files of the last twelve months
//! ([`select`]), asks again where each one lies right before it is opened
//! ([`recheck`]), and hands the text of each new or changed one ([`read`],
//! [`extract`], [`worker`]) to [`trusty_okf::import::documents`]. A dry run
//! ends before the first download. A file that fails is counted and named in
//! the private list, and the run goes on; a failed sign-in, a lasting rate
//! limit or [`read::MOST_FAILURES`] failures in a row stop it.
//! Nothing printed holds a name, an address or text: [`Report`] is numbers
//! and [`DriveError`] is fixed words. The only calls to Google are
//! those of [`DriveSource`], all reads.
//! Test: `super::drive::tests`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use trusty_gworkspace::api::auth::TokenStorage;
use trusty_gworkspace::api::client::BaseClient;
use trusty_gworkspace::api::drive_reader::{
    DocKind, DriveItem, DrivePage, DriveReader, Listing, ReadError, Wait,
};
use trusty_okf::OkfError;
use trusty_okf::build::registry::{ConnectorParams, Locator, SourceSpec};
use trusty_okf::import::documents::{DocumentImport, Removal, Undone};

use self::accepted::Accepted;
use self::leave_out::{LeaveOut, ListError};
use self::read::Reading;
use self::recheck::Recheck;
use self::report::{Report, Rows};
use self::worker::Reader;
pub(crate) use self::worker::child_exit;
use super::{ImportMailError, MAILBOX_KEY, allowed};
use crate::assistants::home::OKG_DIR;

mod accepted;
mod extract;
mod leave_out;
mod read;
mod recheck;
mod report;
mod select;
#[cfg(test)]
mod tests;
mod worker;

/// The name of the source in the tree.
const STORE: &str = "drive";
/// How long the folders of one listing are trusted.
const FOLDERS_AGAIN: Duration = Duration::from_secs(120);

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
    /// The list the owner accepted: the file that `--list-file` of a dry run
    /// wrote, as it was written. Only the files in it are read.
    #[arg(
        long,
        conflicts_with = "dry_run",
        required_unless_present_any = ["dry_run", "undo", "remove_left_out"]
    )]
    pub accepted: Option<PathBuf>,
    /// Open files again that broke their reader in an earlier run.
    #[arg(long)]
    pub try_again: bool,
    /// Write the list of files, with names, to this file (mode 600): a new
    /// one, or the list of an earlier run, which it replaces.
    #[arg(long)]
    pub list_file: Option<PathBuf>,
    /// Remove the entries whose files are left out now: exactly the rows
    /// `left-out-entry-stands` of this list, which a dry run wrote with the
    /// same leave-out list. `--undo` brings them back; no call to Google.
    #[arg(long, conflicts_with_all = ["dry_run", "list_file", "accepted", "try_again"])]
    pub remove_left_out: Option<PathBuf>,
    /// Take back what the run of this name did; no call to Google.
    #[arg(long, conflicts_with_all = [
        "leave_out", "dry_run", "list_file", "accepted", "try_again", "remove_left_out"
    ])]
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
    #[error(
        "the accepted list is missing, open to others, not whole or changed, or was made for \
         another assistant, account or leave-out list; make a new dry run with --list-file"
    )]
    Accepted,
    #[error(
        "{0} folders have another path than in the accepted list; nothing was opened. Make a new \
         dry run"
    )]
    Moved(usize),
    #[error(
        "a listed folder has a new name or place since the run began; what was written stays. \
         Make a new dry run"
    )]
    Changed,
    #[error("the reader for PDF and Office files does not start; what was written stays")]
    NoReader,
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
            | Self::Accepted
            | Self::Moved(_)
            | Self::WrongAccount
            | Self::Unmatched(_)
            | Self::NoSuchRun => true,
            Self::Tree(_)
            | Self::Google(_)
            | Self::SamePage
            | Self::Changed
            | Self::NoReader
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
    /// What one file is now; `None` when it is no own file any more.
    async fn item(&self, me: &str, id: &str) -> Result<Option<DriveItem>, ReadError>;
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

    async fn item(&self, me: &str, id: &str) -> Result<Option<DriveItem>, ReadError> {
        DriveReader::item(self, me, id).await
    }

    async fn content(&self, id: &str, kind: DocKind) -> Result<Vec<u8>, ReadError> {
        DriveReader::content(self, id, kind).await
    }
}

/// What a run needs besides its arguments; a test takes other values.
pub(crate) struct Setup {
    /// Reads PDF and Office files.
    pub reader: Reader,
    /// How long the folders of one listing are trusted.
    pub folders_again: Duration,
    /// Told the name of the undo list, before the first change.
    pub tell: fn(&str),
}

/// Say the name of the undo list as soon as there is one: a run that is
/// killed later must not take it with it.
fn tell(name: &str) {
    println!("to take this run back: --undo {name}");
}

/// Run `ta okg import-drive` against the real assistants root and Google.
///
/// What: the sign-in store is the one under the user's home, and only the
/// named account is used. The name of the undo list is printed before the
/// first change of an entry.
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
    if let Some(list) = &args.remove_left_out {
        let done = remove(&root, args, list, Utc::now(), tell)?;
        println!(
            "okg import-drive: removed\nentries: removed={} already_gone={} left_alone={}",
            done.removed, done.gone, done.left
        );
        return Ok(());
    }
    let store = dirs::home_dir()
        .ok_or_else(|| anyhow::anyhow!("no home directory"))?
        .join(".gworkspace-mcp/tokens.json");
    let client = BaseClient::with_storage(TokenStorage::with_path(store))?;
    let reader = DriveReader::new(client, &args.account, Wait::default());
    let setup = Setup {
        reader: Reader::own()?,
        folders_again: FOLDERS_AGAIN,
        tell,
    };
    let (report, stopped) = import(&root, args, &reader, Utc::now(), &setup).await?;
    if let Some(e) = stopped {
        // A report that ends with "done" would be wrong here.
        println!("okg import-drive: stopped");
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
/// What: every check that needs no Google runs first, the one of the accepted
/// list among them; then the owner of the Drive; then the listing; then,
/// unless the run is dry, the files. The second value is why a run stopped
/// after its first download began.
/// Test: `super::drive::tests`.
pub(crate) async fn import(
    root: &Path,
    args: &ImportDriveArgs,
    source: &dyn DriveSource,
    now: DateTime<Utc>,
    setup: &Setup,
) -> Result<(Report, Option<DriveError>), DriveError> {
    let checked = allowed(root, &args.instance, &args.account);
    let (home, settings, hash) = checked.map_err(DriveError::Refused)?;
    let list = args.leave_out.as_deref().ok_or(ListError::Unreadable)?;
    let mut list = LeaveOut::read(list)?;
    let made_for = made_for(args, &hash, &list);
    let accepted = match (&args.accepted, args.dry_run) {
        (_, true) => None,
        (Some(path), false) => Some(Accepted::read(path, &made_for)?),
        (None, false) => return Err(DriveError::Accepted),
    };
    let store = store(&settings.account, &hash, now);
    let open = |dry: bool| {
        let (store, at) = (store.clone(), now.fixed_offset());
        DocumentImport::open(home.path(), OKG_DIR, store, dry, at)
    };
    // Refuses a link or an unreadable tree before any call to Google.
    drop(open(true)?);
    let mut rows = Rows::open(args.list_file.as_deref(), args.dry_run)?;
    if source.address().await? != settings.mailbox {
        return Err(DriveError::WrongAccount);
    }
    let selection = select::select(source, &settings.mailbox, &mut list, now).await?;
    if !args.dry_run && !selection.unmatched.is_empty() {
        // A listed folder with a new name would no longer be left out.
        return Err(DriveError::Unmatched(selection.unmatched.len()));
    }
    let moved = accepted.as_ref().map_or(0, |a| a.moved(&selection.places));
    if moved > 0 {
        return Err(DriveError::Moved(moved));
    }
    let mut run = open(args.dry_run)?;
    run.on_first_write(setup.tell);
    let mut report = Report {
        dry_run: args.dry_run,
        files: selection.files.len(),
        incomplete: selection.incomplete,
        unmatched: selection.unmatched,
        seal: accepted.as_ref().map(|a| short(&a.seal)),
        ..Report::default()
    };
    let check = match &accepted {
        None => None,
        Some(accepted) => Some(Recheck {
            source,
            me: &settings.mailbox,
            list: &mut list,
            accepted,
            places: selection.places,
            // A folder renamed during the run has a time after its start.
            before: now + chrono::Duration::days(1),
            seen: std::time::Instant::now(),
            every: setup.folders_again,
        }),
    };
    let mut reading = Reading {
        run: &mut run,
        report: &mut report,
        rows: &mut rows,
        check,
        reader: &setup.reader,
        try_again: args.try_again,
    };
    let read = reading.all(&selection.files).await;
    report.undo = run.run_name().map(String::from);
    // Also after a stop: the entries get their log, the owner the names.
    let finished = run.finish().map_err(DriveError::from);
    let whole = args.dry_run && read.is_ok() && finished.is_ok();
    let saved = rows.save(whole.then_some(made_for.as_str())).map(|seal| {
        if let Some(seal) = seal {
            report.seal = Some(short(&seal));
        }
    });
    let stopped = read.and(finished).and(saved);
    Ok((report, stopped.err()))
}

/// What a list is sealed for. #14482: an accepted list must not serve another
/// assistant or account, nor outlive a change of the leave-out list.
fn made_for(args: &ImportDriveArgs, hash: &str, list: &LeaveOut) -> String {
    format!("{}\n{hash}\n{}", args.instance, list.hash)
}

/// The part of a seal that a report shows.
fn short(seal: &str) -> String {
    seal.chars().take(12).collect()
}

/// What `--remove-left-out` did.
#[derive(Debug, Default, PartialEq, Eq)]
struct Removed {
    removed: usize,
    gone: usize,
    left: usize,
}

/// Remove the entries that the list at `path` marks as standing although
/// their files are left out.
///
/// Test: `tests::removal_tests::exactly_the_marked_entries_go_and_come_back`.
fn remove(
    root: &Path,
    args: &ImportDriveArgs,
    path: &Path,
    now: DateTime<Utc>,
    tell: fn(&str),
) -> Result<Removed, DriveError> {
    let checked = allowed(root, &args.instance, &args.account);
    let (home, settings, hash) = checked.map_err(DriveError::Refused)?;
    let list = args.leave_out.as_deref().ok_or(ListError::Unreadable)?;
    let list = LeaveOut::read(list)?;
    let accepted = Accepted::read(path, &made_for(args, &hash, &list))?;
    let mut done = Removed::default();
    // A list without such a row must not make a tree or a lock file.
    if accepted.standing().next().is_none() {
        return Ok(done);
    }
    let store = store(&settings.account, &hash, now);
    let at = now.fixed_offset();
    let mut run = DocumentImport::open(home.path(), OKG_DIR, store, false, at)?;
    run.on_first_write(tell);
    let mut work = || -> Result<(), DriveError> {
        for file in accepted.standing() {
            *match run.remove(file)? {
                Removal::Done => &mut done.removed,
                Removal::NoEntry => &mut done.gone,
                Removal::Left(_) => &mut done.left,
            } += 1;
        }
        Ok(())
    };
    let worked = work();
    run.finish()?;
    worked.map(|()| done)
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
