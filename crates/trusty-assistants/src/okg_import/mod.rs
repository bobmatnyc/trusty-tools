//! `ta okg import-mail`: the sent mail of one account into the knowledge
//! tree of one assistant. #14391
//!
//! Why: the entries of July came from a script that ran once. The owner needs
//! the same entries again, with the mails since then, and on repeat.
//! What: [`run`] reads `[okg.import]` in the assistant's own `config.toml`,
//! refuses a mailbox another assistant already has, asks Google which mailbox
//! the sign-in opens, and hands the sent mails of the window, one calendar
//! month at a time, to [`trusty_okf::import::sent_mail`]. The addresses stand
//! in the file and not on the command line, where the process list and the
//! shell history would show them.
//! Nothing printed holds an address, a subject or text: [`Report`] is counts,
//! and [`ImportMailError`] drops the path and id of the error under it.
//! The only calls to Google are the three of [`SentMailSource`], all reads.
//! Test: `super::okg_import::tests`.

use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::{DateTime, Datelike, Months, TimeZone, Utc};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use trusty_gworkspace::api::auth::TokenStorage;
use trusty_gworkspace::api::bulk::GmailPage;
use trusty_gworkspace::api::client::BaseClient;
use trusty_gworkspace::api::sent_mail::{FullMail, ReadError, SentMailReader, Wait, is_mail_id};
use trusty_okf::OkfError;
use trusty_okf::build::registry::{ConnectorParams, Locator, SourceRegistry, SourceSpec};
use trusty_okf::import::sent_mail::{Counts, SentMail, SentMailImport, Takeover, Tally};

use crate::assistants::home::OKG_DIR;
use crate::assistants::{AssistantHome, AssistantInstanceId};

// #14462: the cards of the owner's address book.
pub(crate) mod contacts;
// #14482: the documents of the owner's Drive.
pub(crate) mod drive;
#[cfg(test)]
mod tests;
mod text;

/// The exit status of a refused request, as the other `ta okg` verbs use.
pub(crate) const EXIT_REFUSED: u8 = 2;
/// The name of the source in the tree.
const STORE: &str = "sent-mail";
/// The registry key that says which mailbox the source is. A plain hash of an
/// address can be guessed, so it is never printed.
const MAILBOX_KEY: &str = "mailbox_sha256";
/// The most months a window may have.
const MAX_MONTHS: u32 = 600;

/// `ta okg import-mail`'s arguments.
#[derive(clap::Args, Debug, Clone)]
pub(crate) struct ImportMailArgs {
    /// The assistant instance whose <home>/okg receives the mails.
    pub instance: String,
    /// The Google sign-in to read with; must be the `account` of the
    /// `[okg.import]` table in the assistant's config.toml.
    #[arg(long)]
    pub account: String,
    /// A list an earlier import wrote (JSON lines: assistant, id, sha256);
    /// may be given more than once. Entries that still have bytes of any list
    /// are taken over as they are.
    #[arg(long)]
    pub takeover: Vec<PathBuf>,
    /// Read and count as usual, and write nothing.
    #[arg(long)]
    pub dry_run: bool,
}

/// Why an import did not run or did not end. No message holds an address.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ImportMailError {
    #[error("no assistant instance of that name; `ta list` shows the instances")]
    UnknownInstance,
    #[error(
        "the assistant's config.toml needs a table [okg.import] with the keys account (the \
         sign-in's name) and mailbox (its address), and may have own (a list of the owner's other \
         addresses) and months (1 to 600, default 12); it is missing or not in that form"
    )]
    Settings,
    #[error("--account is not the account of [okg.import] in this assistant's config.toml")]
    OtherAccount,
    #[error("the assistant {0:?} already has this account or mailbox; one mailbox serves one")]
    Taken(String),
    #[error("the config.toml or source list of the assistant {0:?} cannot be read; not checked")]
    Unchecked(String),
    #[error("this assistant's tree already holds the sent mail of another mailbox")]
    OtherMailboxInTree,
    #[error("the sign-in opens another mailbox than [okg.import] names; nothing was read")]
    WrongMailbox,
    #[error("a takeover list cannot be read, or a row of it has another form")]
    Takeover,
    #[error("a takeover list names no entry of this assistant; leave that list out")]
    TakeoverOfOthers,
    #[error("a link stands in the path of the assistant's tree; nothing is written through it")]
    Link,
    #[error("the assistant's tree cannot be read or written ({0})")]
    Tree(String),
    #[error("{0}; what was written stays, and the same command goes on from there")]
    Google(#[from] ReadError),
    #[error("Google gave the same page twice; what was written stays, try again later")]
    SamePage,
}

impl ImportMailError {
    /// Whether the request was refused, as opposed to a failed run.
    pub(crate) fn is_refusal(&self) -> bool {
        !matches!(self, Self::Tree(_) | Self::Google(_) | Self::SamePage)
    }
}

impl From<OkfError> for ImportMailError {
    /// The error without its path or id, which can name a person.
    fn from(e: OkfError) -> Self {
        match e {
            OkfError::PathEscape(_) => Self::Link,
            OkfError::Io { source, .. } => Self::Tree(source.kind().to_string()),
            OkfError::RecoveryPending { .. } => Self::Tree("an unfinished write holds it".into()),
            _ => Self::Tree("a damaged or conflicting file".into()),
        }
    }
}

/// The `[okg.import]` table.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    account: String,
    mailbox: String,
    #[serde(default)]
    own: Vec<String>,
    #[serde(default = "a_year")]
    months: u32,
}

fn a_year() -> u32 {
    12
}

/// Where the sent mails come from; Google, or a fake in a test.
#[async_trait]
pub(crate) trait SentMailSource: Sync {
    /// The address of the mailbox, in lower case.
    async fn mailbox(&self) -> Result<String, ReadError>;
    /// One page of the mails sent from `after` to before `before`.
    async fn list(
        &self,
        after: DateTime<Utc>,
        before: DateTime<Utc>,
        page: Option<&str>,
    ) -> Result<GmailPage, ReadError>;
    /// One whole mail.
    async fn message(&self, id: &str) -> Result<FullMail, ReadError>;
}

#[async_trait]
impl SentMailSource for SentMailReader {
    async fn mailbox(&self) -> Result<String, ReadError> {
        SentMailReader::mailbox(self).await
    }

    async fn list(
        &self,
        after: DateTime<Utc>,
        before: DateTime<Utc>,
        page: Option<&str>,
    ) -> Result<GmailPage, ReadError> {
        SentMailReader::list(self, after, before, page).await
    }

    async fn message(&self, id: &str) -> Result<FullMail, ReadError> {
        SentMailReader::message(self, id).await
    }
}

/// What one run did, as `ta` prints it to the owner: counts, and the entry id
/// of each hidden person a new mail brought back. An id holds a name, so no
/// log may take this text. #14537
/// Test: `tests::a_hidden_mail_is_not_read_and_a_person_who_comes_back_is_reported`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Report {
    pub dry_run: bool,
    /// The mails Google listed, each once.
    pub listed: usize,
    pub counts: Counts,
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let line = |t: &Tally| {
            format!(
                "new={} changed={} unchanged={} left_out={}",
                t.new,
                t.changed,
                t.unchanged,
                t.left.values().sum::<usize>()
            )
        };
        if self.dry_run {
            writeln!(f, "okg import-mail: dry run, nothing was written")?;
        } else {
            writeln!(f, "okg import-mail: done")?;
        }
        let Counts {
            mails,
            people,
            relations,
            shown,
        } = &self.counts;
        writeln!(f, "mails: listed={} {}", self.listed, line(mails))?;
        writeln!(f, "people: {}", line(people))?;
        write!(f, "relations: {relations}")?;
        // #14537: nobody comes back without a word. The ids hold names.
        let what = if self.dry_run {
            "would come back"
        } else {
            "came back"
        };
        for id in shown {
            write!(f, "\n{what}: {id}")?;
        }
        for (what, tally) in [("mails", mails), ("people", people)] {
            for (reason, n) in &tally.left {
                write!(f, "\nleft out: {n} {what}, {reason}")?;
            }
        }
        Ok(())
    }
}

/// Run `ta okg import-mail` against the real assistants root and Google.
///
/// What: the sign-in store is the one under the user's home, never one in the
/// current directory, and only the named account is used.
/// Test: `tests::the_sent_mail_becomes_mails_people_and_relations`.
pub(crate) async fn run(args: &ImportMailArgs) -> anyhow::Result<()> {
    let root = crate::assistants::assistants_root()?;
    let store = dirs::home_dir()
        .ok_or_else(|| anyhow::anyhow!("no home directory"))?
        .join(".gworkspace-mcp/tokens.json");
    let client = BaseClient::with_storage(TokenStorage::with_path(store))?;
    let reader = SentMailReader::new(client, &args.account, Wait::default());
    println!("{}", import(&root, args, &reader, Utc::now()).await?);
    Ok(())
}

/// Import the sent mail `source` gives into one assistant under `root`.
///
/// What: every check that needs no Google runs first; then the mailbox check;
/// then the first listing.
/// Test: `super::okg_import::tests`.
pub(crate) async fn import(
    root: &Path,
    args: &ImportMailArgs,
    source: &dyn SentMailSource,
    now: DateTime<Utc>,
) -> Result<Report, ImportMailError> {
    let (home, settings, hash) = allowed(root, &args.instance, &args.account)?;
    let list = takeover(&args.takeover, home.id().as_str())?;
    let mut params = ConnectorParams::new();
    let value = |s: &str| toml::Value::String(s.to_string());
    params.insert("account", value(&settings.account));
    params.insert(MAILBOX_KEY, value(&hash));
    let locator = Locator::Connector {
        kind: "gmail".to_string(),
        params,
    };
    let store = SourceSpec::new(STORE, Some("mail"), locator, &now.to_rfc3339());
    let open = |dry: bool| {
        let (store, at) = (store.clone(), now.fixed_offset());
        SentMailImport::open(home.path(), OKG_DIR, store, &list, dry, at)
    };
    // Refuses a link or an unreadable tree before any call to Google.
    drop(open(true)?);
    if source.mailbox().await? != settings.mailbox {
        return Err(ImportMailError::WrongMailbox);
    }
    let mut run = open(args.dry_run)?;
    let read = read_all(source, &settings, &mut run, now).await;
    // Also after a stop: what was written gets its log entries.
    let counts = run.finish()?;
    Ok(Report {
        dry_run: args.dry_run,
        listed: read?,
        counts,
    })
}

/// The assistant `instance` under `root`, its `[okg.import]` table and the
/// hash of its mailbox, when it may import from the sign-in `account`.
///
/// What: every check that needs no Google; nothing is written. #14482: both
/// imports use it, so one sign-in serves one assistant for mail and files.
/// Test: `tests::one_mailbox_serves_one_assistant`,
/// `drive::tests::another_account_is_refused_before_any_call`.
fn allowed(
    root: &Path,
    instance: &str,
    account: &str,
) -> Result<(AssistantHome, Settings, String), ImportMailError> {
    let home = AssistantInstanceId::new(instance)
        .map(|id| AssistantHome::under(root, id))
        .map_err(|_| ImportMailError::UnknownInstance)?;
    match std::fs::symlink_metadata(home.path()) {
        Ok(m) if m.is_symlink() => return Err(ImportMailError::Link),
        Ok(m) if m.is_dir() => {}
        _ => return Err(ImportMailError::UnknownInstance),
    }
    let settings = settings(&home)?;
    if settings.account != account {
        return Err(ImportMailError::OtherAccount);
    }
    let hash = sha256(&settings.mailbox);
    refuse_a_second_assistant(root, &home, &settings.account, &hash)?;
    refuse_a_second_mailbox(&home, &hash)?;
    Ok((home, settings, hash))
}

/// Hand every sent mail of the window to `run`, oldest month first; returns
/// how many mails were listed.
///
/// Why: Google allows no more than 500 ids per page and the window has no
/// ceiling, so only one month of mails is held at a time.
async fn read_all(
    source: &dyn SentMailSource,
    settings: &Settings,
    run: &mut SentMailImport,
    now: DateTime<Utc>,
) -> Result<usize, ImportMailError> {
    let own = settings.own.iter().chain([&settings.mailbox]);
    let own: BTreeSet<String> = own.map(|a| text::untag(a)).collect();
    let mut seen = HashSet::new();
    for (after, before) in slices(settings.months, now) {
        let (mut mails, mut pages) = (Vec::new(), HashSet::new());
        let mut page: Option<String> = None;
        loop {
            let got = source.list(after, before, page.as_deref()).await?;
            for (id, _) in got.messages {
                if !seen.insert(id.clone()) {
                    continue;
                }
                if !is_mail_id(&id) {
                    run.leave_out(UNREADABLE);
                    continue;
                }
                if !run.wants(&id)? {
                    continue;
                }
                match source.message(&id).await {
                    // #14482: a mail of another time would make an entry in a
                    // month that a restart does not ask for again.
                    Ok(mail) if !in_slice(&mail, after, before) => run.leave_out(OTHER_TIME),
                    Ok(mail) => match ready(mail, &own) {
                        Ok(mail) => mails.push(mail),
                        Err(why) => run.leave_out(why),
                    },
                    Err(ReadError::Missing) => run.leave_out("deleted since it was listed"),
                    Err(ReadError::BadReply) => run.leave_out(UNREADABLE),
                    Err(e) => return Err(e.into()),
                }
            }
            page = got.next;
            match &page {
                None => break,
                Some(token) if !pages.insert(token.clone()) => {
                    return Err(ImportMailError::SamePage);
                }
                Some(_) => {}
            }
        }
        run.apply(&mails)?;
    }
    Ok(seen.len())
}

/// The reason for a mail whose answer or id has not the expected form.
const UNREADABLE: &str = "not readable";
/// The reason for a mail that Google listed for a time it is not of.
const OTHER_TIME: &str = "its own date is outside the time asked for";

/// Whether the mail's own date lies in the slice it was listed for; both ends
/// count in whole seconds, as the question does.
///
/// Test: `tests::a_mail_dated_outside_the_asked_slice_is_left_out`.
fn in_slice(mail: &FullMail, after: DateTime<Utc>, before: DateTime<Utc>) -> bool {
    (after.timestamp()..before.timestamp()).contains(&mail.at_ms.div_euclid(1000))
}

/// The mail as the tree keeps it, or why it is left out.
///
/// What: an address counts as the owner's with and without a `+tag`; `own`
/// holds them without.
/// Test: `tests::a_tagged_own_address_is_the_owner`,
/// `tests::mail_that_is_not_the_owners_is_left_out_and_counted`.
fn ready(mail: FullMail, own: &BTreeSet<String>) -> Result<SentMail, &'static str> {
    if !mail.sent {
        return Err("not sent mail");
    }
    let from = text::recipients(std::slice::from_ref(&mail.from));
    if !from.iter().any(|(_, a)| own.contains(&text::untag(a))) {
        return Err("sent from an address the config does not name");
    }
    if mail.undecoded {
        return Err("its text cannot be decoded");
    }
    let mut to = text::recipients(&mail.recipients);
    to.retain(|(_, a)| !own.contains(&text::untag(a)));
    Ok(SentMail {
        at: DateTime::from_timestamp_millis(mail.at_ms).ok_or(UNREADABLE)?,
        subject: text::line(&mail.subject),
        to,
        text: text::body(mail.plain.as_deref(), mail.html.as_deref()),
        id: mail.id,
    })
}

/// The window of `months` before `now`, cut at each first of a month.
///
/// Test: `tests::the_window_is_cut_into_calendar_months`.
fn slices(months: u32, now: DateTime<Utc>) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    let mut out = Vec::new();
    let mut at = now.checked_sub_months(Months::new(months)).unwrap_or(now);
    while at < now {
        let next = Utc
            .with_ymd_and_hms(at.year(), at.month(), 1, 0, 0, 0)
            .single()
            .and_then(|first| first.checked_add_months(Months::new(1)))
            .map_or(now, |next| next.min(now));
        out.push((at, next));
        at = next;
    }
    out
}

/// This assistant's `[okg.import]` table, its addresses in lower case.
fn settings(home: &AssistantHome) -> Result<Settings, ImportMailError> {
    let table = okg_table(home, "import")
        .ok()
        .flatten()
        .ok_or(ImportMailError::Settings)?;
    let mut s: Settings = table.try_into().map_err(|_| ImportMailError::Settings)?;
    s.mailbox = s.mailbox.trim().to_lowercase();
    for own in &mut s.own {
        *own = own.trim().to_lowercase();
    }
    let addresses = s.own.iter().chain([&s.mailbox]);
    let good =
        |a: &String| text::recipients(std::slice::from_ref(a)) == [(String::new(), a.clone())];
    if s.account.trim().is_empty()
        || !(1..=MAX_MONTHS).contains(&s.months)
        || !addresses.into_iter().all(good)
    {
        return Err(ImportMailError::Settings);
    }
    Ok(s)
}

/// The table `[okg.<name>]` as it stands in `home`'s config.toml; `Err` when
/// the file cannot be read or is no TOML.
fn okg_table(home: &AssistantHome, name: &str) -> Result<Option<toml::Value>, ()> {
    let raw = match std::fs::read_to_string(home.config_path()) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let file: toml::Table = raw.parse().map_err(|_| ())?;
    Ok(file.get("okg").and_then(|okg| okg.get(name)).cloned())
}

/// The mailbox hashes in the source list of `home`'s tree.
fn mailboxes(home: &AssistantHome) -> Result<Vec<String>, OkfError> {
    let of = |s: &SourceSpec| match &s.locator {
        Locator::Connector { params, .. } => params
            .get(MAILBOX_KEY)
            .and_then(toml::Value::as_str)
            .map(String::from),
        Locator::DocStore { .. } => None,
    };
    let list = SourceRegistry::load(&home.okg_dir())?;
    Ok(list.sources.iter().filter_map(of).collect())
}

/// Refuse when another assistant under `root` has this mailbox in its source
/// list, or this account in its `[okg.import]`; also when one cannot be read.
///
/// Test: `tests::one_mailbox_serves_one_assistant`.
fn refuse_a_second_assistant(
    root: &Path,
    home: &AssistantHome,
    account: &str,
    hash: &str,
) -> Result<(), ImportMailError> {
    let failed = |e: std::io::Error| ImportMailError::Tree(e.kind().to_string());
    for entry in std::fs::read_dir(root).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // A name that is no instance id is no assistant.
        let Ok(id) = AssistantInstanceId::new(&name) else {
            continue;
        };
        if name == home.id().as_str() || !entry.path().is_dir() {
            continue;
        }
        let other = AssistantHome::under(root, id);
        let unread = || ImportMailError::Unchecked(name.clone());
        let table = okg_table(&other, "import").map_err(|()| unread())?;
        let theirs = table.as_ref().and_then(|t| t.get("account"));
        let theirs = theirs.and_then(toml::Value::as_str);
        let boxes = mailboxes(&other).map_err(|_| unread())?;
        if theirs == Some(account) || boxes.iter().any(|b| b == hash) {
            return Err(ImportMailError::Taken(name));
        }
    }
    Ok(())
}

/// Refuse when this tree already holds the sent mail of another mailbox: a
/// changed config would mix two of them.
fn refuse_a_second_mailbox(home: &AssistantHome, hash: &str) -> Result<(), ImportMailError> {
    match mailboxes(home)?.iter().all(|b| b == hash) {
        true => Ok(()),
        false => Err(ImportMailError::OtherMailboxInTree),
    }
}

/// One line of a takeover list.
#[derive(Deserialize)]
struct Written {
    assistant: String,
    id: String,
    sha256: String,
}

/// The entries of `assistant` in the takeover lists at `paths`: each ID with
/// every hash listed for it, since a later import can have replaced a file of
/// an earlier one.
///
/// What: a last row without its line end is left out; the import that wrote
/// it stopped before the file of that row.
/// Test: `tests::a_takeover_list_is_read_for_its_own_assistant`.
fn takeover(paths: &[PathBuf], assistant: &str) -> Result<Takeover, ImportMailError> {
    let failed = || ImportMailError::Takeover;
    let mut out = Takeover::new();
    for path in paths {
        let raw = std::fs::read_to_string(path).map_err(|_| failed())?;
        let whole = raw.rfind('\n').map_or("", |end| &raw[..end]);
        let mut named = false;
        for line in whole.lines().filter(|l| !l.trim().is_empty()) {
            let row: Written = serde_json::from_str(line).map_err(|_| failed())?;
            if row.assistant == assistant {
                out.entry(row.id).or_default().insert(row.sha256);
                named = true;
            }
        }
        if !named {
            return Err(ImportMailError::TakeoverOfOthers);
        }
    }
    Ok(out)
}

fn sha256(s: &str) -> String {
    let digest = Sha256::digest(s.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}
