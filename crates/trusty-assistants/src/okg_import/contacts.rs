//! `ta okg import-contacts`: the cards of this Mac's address book into the
//! people of one assistant's knowledge tree. #14462
//!
//! Why: the owner presses a button in the Mac app. The app reads the address
//! book and hands the whole list over; what it means for the tree is decided
//! here, and the owner sees the numbers before anything is written.
//! What: [`run`] reads one JSON body from stdin, never from the command line,
//! where the process list would show it. [`ready`] checks and cleans it.
//! [`chosen`] finds the one assistant whose own `config.toml` has
//! `[okg.contacts]`; the body cannot name one. [`answer`] plans, applies or
//! takes back with [`trusty_okf::import::contacts`].
//! Apply needs the seal of a preview: another list or another tree in between
//! stops it before the first write.
//! Nothing printed holds a contact: the answer is numbers, [`ContactsError`]
//! is fixed words and names at most an assistant, and the text of a JSON
//! error, which can quote the body, is dropped.
//! Test: `super::contacts::tests`.

use std::collections::{BTreeMap, HashSet};
use std::io::Read as _;
use std::path::Path;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use trusty_okf::OkfError;
use trusty_okf::build::registry::{ConnectorParams, Locator, SourceRegistry, SourceSpec};
use trusty_okf::import::contacts::{Contact, ContactCounts, ContactImport};
use trusty_okf::import::sent_mail::names::unquote;

use super::{ImportMailError, okg_table, settings, sha256, text};
use crate::assistants::home::OKG_DIR;
use crate::assistants::{AssistantHome, AssistantInstanceId};

#[cfg(test)]
#[path = "contacts_tests.rs"]
mod tests;

/// The name of the source in the tree.
const STORE: &str = "apple-contacts";
/// The assistant that never takes this address book, whatever its config
/// says: the work account is its own, and the two are not linked.
const NEVER: &str = "cto-assistant";
/// The largest body, the most contacts and the longest values it may hold.
/// The console has the first one too (`contacts_routes::MAX_BODY_BYTES`).
const MAX_BODY: usize = 8 * 1024 * 1024;
const MAX_CONTACTS: usize = 20_000;
const MAX_TEXT: usize = 200;
const MAX_VALUE: usize = 320;
const MAX_VALUES: usize = 50;
/// The owner's own card.
const OWN_CARD: &str = "the owner's own card";

/// `ta okg import-contacts`'s arguments.
#[derive(clap::Args, Debug, Clone)]
pub(crate) struct ImportContactsArgs {
    /// What to do with the JSON body on stdin.
    #[arg(value_enum)]
    pub verb: Verb,
}

/// The step of the button.
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verb {
    /// Name the assistant and its newest run; takes no body, writes nothing.
    State,
    /// Count what `{"contacts": [...]}` would change; writes nothing.
    Preview,
    /// Write `{"contacts": [...], "accept": "<seal of the preview>"}`.
    Apply,
    /// Take back `{"run": "<name>"}`.
    Undo,
}

/// Why nothing was written, or a run did not end. A refusal starts with its
/// kind, which the console maps to a status.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ContactsError {
    #[error(
        "invalid: the body has another form than the contract's, or a value over its limit; \
         nothing was read from it"
    )]
    Body,
    #[error("invalid: the list holds no contact, as after a lost permission; nothing was counted")]
    Empty,
    #[error("not_found: there is no contact run of that name")]
    NoSuchRun,
    #[error(
        "not_set: exactly one assistant takes the contacts, and none says so; its config.toml \
         needs a table [okg.contacts] with source = \"apple\""
    )]
    NotSet,
    #[error(
        "not_set: the table [okg.contacts] or [okg.import] of the assistant {0:?} is not in the \
         expected form"
    )]
    Settings(String),
    #[error("not_set: the config.toml or source list of the assistant {0:?} cannot be read")]
    Unchecked(String),
    #[error("not_allowed: the CTO Assistant never takes Apple Contacts; remove its [okg.contacts]")]
    NotAllowed,
    #[error("taken: the assistant {0:?} also has these contacts; one address book serves one")]
    Taken(String),
    #[error("changed: the contacts or the tree changed since the preview; nothing was written")]
    Changed,
    #[error("{0}")]
    Tree(ImportMailError),
}

impl ContactsError {
    /// Whether the request was refused, as opposed to a failed run.
    pub(crate) fn is_refusal(&self) -> bool {
        !matches!(self, Self::Tree(_))
    }
}

impl From<OkfError> for ContactsError {
    /// The error without its path or id, which can name a person.
    fn from(e: OkfError) -> Self {
        Self::Tree(e.into())
    }
}

/// The body of `preview`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewBody {
    contacts: Vec<Given>,
}

/// The body of `apply`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyBody {
    contacts: Vec<Given>,
    accept: String,
}

/// The body of `undo`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UndoBody {
    run: String,
}

/// One contact as the app gives it. Any other field, a note or a picture,
/// refuses the body.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Given {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    addresses: Vec<String>,
    #[serde(default)]
    phones: Vec<String>,
    #[serde(default)]
    organization: String,
    #[serde(default)]
    title: String,
}

/// The `[okg.contacts]` table.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContactSettings {
    source: String,
}

/// Run `ta okg import-contacts` against the real assistants root: one JSON
/// body from stdin, one JSON object to stdout.
pub(crate) async fn run(args: &ImportContactsArgs) -> anyhow::Result<()> {
    let root = crate::assistants::assistants_root()?;
    let mut body = Vec::new();
    let limit = MAX_BODY as u64 + 1;
    std::io::stdin().take(limit).read_to_end(&mut body)?;
    println!("{}", answer(&root, args.verb, &body, Utc::now())?);
    Ok(())
}

/// Do what `verb` says with `body` for the chosen assistant under `root`.
///
/// Test: `super::contacts::tests`.
fn answer(
    root: &Path,
    verb: Verb,
    body: &[u8],
    now: DateTime<Utc>,
) -> Result<Value, ContactsError> {
    let (given, accept) = match verb {
        Verb::State if body.is_empty() => return state(root, now),
        Verb::State => return Err(ContactsError::Body),
        Verb::Preview => (parsed::<PreviewBody>(body)?.contacts, None),
        Verb::Apply => {
            let body: ApplyBody = parsed(body)?;
            (body.contacts, Some(body.accept))
        }
        Verb::Undo => return undo(root, &parsed::<UndoBody>(body)?.run, now),
    };
    let total = given.len();
    if total == 0 {
        return Err(ContactsError::Empty);
    }
    let contacts = ready(given)?;
    let home = chosen(root)?;
    let (contacts, own) = without_own(&home, contacts)?;
    let plan = open(&home, true, now)?.plan(&contacts)?;
    // The seal also stands for the assistant that was shown.
    let seal = |plan: &str| sha256(&format!("{}\n{plan}", home.id().as_str()));
    let shown = seal(&plan.seal);
    let (mut counts, mut name) = (plan.counts.clone(), None);
    if let Some(accept) = &accept {
        if *accept != shown {
            return Err(ContactsError::Changed);
        }
        // Without a change not even a lock file is made.
        if !plan.is_empty() {
            let mut run = open(&home, false, now)?;
            let plan = run.plan(&contacts)?;
            if seal(&plan.seal) != shown {
                return Err(ContactsError::Changed);
            }
            let did = run.apply(plan);
            name = run.run_name().map(String::from);
            // Also after a stop: what was written gets its log entries.
            run.finish()?;
            counts = did?;
        }
    }
    let last = open(&home, true, now)?.last_run()?;
    let ContactCounts { left, .. } = &counts;
    let mut left: BTreeMap<&str, usize> = left.iter().map(|(why, n)| (*why, *n)).collect();
    if own > 0 {
        left.insert(OWN_CARD, own);
    }
    Ok(json!({
        "version": 1,
        "assistant": home.id().as_str(),
        "dry_run": accept.is_none(),
        "contacts": total,
        "new": counts.new,
        "changed": counts.changed,
        "unchanged": counts.unchanged,
        "named": counts.named,
        "left": left,
        "values_left": counts.values_left,
        "gone": counts.gone,
        "accept": shown,
        "run": name,
        "last_run": last,
    }))
}

/// The assistant that takes the contacts and its newest run, for the app's
/// undo button before it has read a contact.
///
/// Test: `tests::the_state_names_the_assistant_and_its_last_run`.
fn state(root: &Path, now: DateTime<Utc>) -> Result<Value, ContactsError> {
    let home = chosen(root)?;
    Ok(json!({
        "version": 1,
        "assistant": home.id().as_str(),
        "last_run": open(&home, true, now)?.last_run()?,
    }))
}

/// Take back one contact run.
///
/// Test: `tests::an_undo_takes_a_run_back`.
fn undo(root: &Path, name: &str, now: DateTime<Utc>) -> Result<Value, ContactsError> {
    let home = chosen(root)?;
    // A name without a list must not make a tree or a lock file.
    if !home.okg_dir().is_dir() || open(&home, true, now)?.undo(name)?.is_none() {
        return Err(ContactsError::NoSuchRun);
    }
    let mut run = open(&home, false, now)?;
    let done = run.undo(name);
    run.finish()?;
    let done = done?.ok_or(ContactsError::NoSuchRun)?;
    Ok(json!({
        "version": 1,
        "assistant": home.id().as_str(),
        "removed": done.removed,
        "restored": done.restored,
        "already": done.already,
        "left": done.left,
    }))
}

fn open(home: &AssistantHome, dry: bool, now: DateTime<Utc>) -> Result<ContactImport, OkfError> {
    let locator = Locator::Connector {
        kind: STORE.to_string(),
        params: ConnectorParams::new(),
    };
    let store = SourceSpec::new(STORE, Some("people"), locator, &now.to_rfc3339());
    ContactImport::open(home.path(), OKG_DIR, store, dry, now.fixed_offset())
}

/// The one assistant under `root` that takes the contacts.
///
/// What: the one whose config has `[okg.contacts]`. A second one, one whose
/// tree already holds these contacts, and one that cannot be read refuse; so
/// does the table in the CTO Assistant's config. Nothing is written.
/// Test: `tests::only_a_home_that_says_so_takes_the_contacts`,
/// `tests::the_cto_assistant_never_takes_the_contacts`.
fn chosen(root: &Path) -> Result<AssistantHome, ContactsError> {
    let failed = |e: std::io::Error| {
        let why = e.kind().to_string();
        ContactsError::Tree(ImportMailError::Tree(why))
    };
    let (mut set, mut holds) = (Vec::new(), Vec::new());
    for entry in std::fs::read_dir(root).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // A name that is no instance id is no assistant.
        let Ok(id) = AssistantInstanceId::new(&name) else {
            continue;
        };
        if !entry.path().is_dir() {
            continue;
        }
        let home = AssistantHome::under(root, id);
        let unread = || ContactsError::Unchecked(name.clone());
        let table = okg_table(&home, "contacts").map_err(|()| unread())?;
        let sources = SourceRegistry::load(&home.okg_dir()).map_err(|_| unread())?;
        if sources.sources.iter().any(|s| s.id == STORE) {
            holds.push(name.clone());
        }
        let Some(table) = table else {
            continue;
        };
        if name == NEVER {
            return Err(ContactsError::NotAllowed);
        }
        let table: ContactSettings = table
            .try_into()
            .map_err(|_| ContactsError::Settings(name.clone()))?;
        if table.source != "apple" {
            return Err(ContactsError::Settings(name));
        }
        if entry.path().is_symlink() {
            return Err(ContactsError::Tree(ImportMailError::Link));
        }
        set.push(home);
    }
    let home = set.pop().ok_or(ContactsError::NotSet)?;
    let other = set.pop().map(|h| h.id().as_str().to_string());
    let other = other.or_else(|| holds.into_iter().find(|n| n != home.id().as_str()));
    match other {
        Some(name) => Err(ContactsError::Taken(name)),
        None => Ok(home),
    }
}

/// `body` as `T`. The text of the error is dropped: it can quote the body.
fn parsed<T: DeserializeOwned>(body: &[u8]) -> Result<T, ContactsError> {
    if body.len() > MAX_BODY {
        return Err(ContactsError::Body);
    }
    serde_json::from_slice(body).map_err(|_| ContactsError::Body)
}

/// The contacts, each value on one line without control characters.
///
/// Test: `tests::a_body_of_another_form_is_refused_without_quoting_it`.
fn ready(given: Vec<Given>) -> Result<Vec<Contact>, ContactsError> {
    let mut ids = HashSet::new();
    let short = |s: &String, most: usize| s.chars().count() <= most;
    let good = |g: &Given| {
        (1..=MAX_TEXT).contains(&g.id.len())
            && g.id.bytes().all(|b| b.is_ascii_graphic())
            && [&g.name, &g.organization, &g.title]
                .iter()
                .all(|s| short(s, MAX_TEXT))
            && [&g.addresses, &g.phones]
                .iter()
                .all(|v| v.len() <= MAX_VALUES && v.iter().all(|s| short(s, MAX_VALUE)))
    };
    if given.len() > MAX_CONTACTS || !given.iter().all(|g| good(g) && ids.insert(g.id.clone())) {
        return Err(ContactsError::Body);
    }
    let lines = |v: Vec<String>| v.iter().map(|s| text::line(s)).collect();
    let contact = |g: Given| Contact {
        name: unquote(&text::line(&g.name)).to_string(),
        addresses: lines(g.addresses),
        phones: lines(g.phones),
        organization: text::line(&g.organization),
        title: text::line(&g.title),
        id: g.id,
    };
    Ok(given.into_iter().map(contact).collect())
}

/// The contacts without the owner's own card, and how many that were. The
/// owner's addresses stand in `[okg.import]`, when the assistant has it.
///
/// Test: `tests::the_owners_own_card_is_left`.
fn without_own(
    home: &AssistantHome,
    mut contacts: Vec<Contact>,
) -> Result<(Vec<Contact>, usize), ContactsError> {
    let name = || home.id().as_str().to_string();
    let table = okg_table(home, "import").map_err(|()| ContactsError::Unchecked(name()))?;
    if table.is_none() {
        return Ok((contacts, 0));
    }
    let owner = settings(home).map_err(|_| ContactsError::Settings(name()))?;
    let own = owner.own.iter().chain([&owner.mailbox]);
    let own: HashSet<String> = own.map(|a| text::untag(a)).collect();
    let all = contacts.len();
    let mine = |a: &String| own.contains(&text::untag(&a.to_lowercase()));
    contacts.retain(|c| !c.addresses.iter().any(mine));
    let left = all - contacts.len();
    Ok((contacts, left))
}
