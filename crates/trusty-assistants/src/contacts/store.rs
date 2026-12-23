//! The contact store: `<home>/stores/contacts.jsonl`, one per assistant (#13436).
//!
//! Why: the tables must survive a restart and a repeated ingest or import must
//! add nothing twice; an append-only log under an exclusive lock, folded on
//! read, gives both, as the task store does (#13437).
//! What: [`ContactLine`] lines through [`LockedJsonl`]. A write opens and
//! locks the file (created owner-only, 0600), folds it, decides the records,
//! appends them one by one (each synced) and drops the lock. A failed append
//! is an error and the caller reports no success; the lines already appended
//! are whole and a retry skips them, because every write is keyed. A write
//! over lines this build cannot read is refused unless the store was made
//! with [`ContactStore::allowing_unread`] (#13436).
//! [`ContactStore::fold`] reads without the lock, so a reader never waits.
//! Test: `super::tests::store_tests` — the whole module.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::ContactError;
use super::fixture::{GmailFixture, interactions};
use super::fold::{ContactFold, Settings};
use super::record::{CONTACT_RECORD_VERSION, ContactLine, ContactRecord, Table};
use crate::assistants::AssistantHome;
use crate::handoff::ledger::{LockedJsonl, read_unlocked};

/// File name of the contact store inside the home's `stores/` directory.
pub const CONTACTS_FILE: &str = "contacts.jsonl";

/// The accepted range of the Tier 2 message count and window.
const MAX_MIN_MESSAGES: u32 = 10_000;
const MAX_WINDOW_DAYS: u32 = 3_650;

/// What one ingest did.
/// Test: `super::tests::store_tests::ingest_twice_adds_no_duplicate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IngestReport {
    pub account: String,
    pub table: Table,
    /// Messages in the fixture.
    pub messages: usize,
    /// Interactions written now.
    pub added: usize,
    /// Interactions the store already held.
    pub already: usize,
    /// The store's warnings (`store line N: …`), then one line per skipped
    /// message or address of the fixture.
    pub warnings: Vec<String>,
}

/// One assistant's contact store. Holds no lock and no open file.
/// Test: `super::tests::store_tests` — the whole module.
#[derive(Debug, Clone)]
pub struct ContactStore {
    path: PathBuf,
    /// #13436: write even when the store holds lines this build cannot read.
    allow_unread: bool,
}

impl ContactStore {
    /// The store of an assistant instance home. Touches no filesystem.
    pub fn for_home(home: &AssistantHome) -> Self {
        Self::at(home.stores_dir().join(CONTACTS_FILE))
    }

    /// The store at `path`. Touches no filesystem.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            allow_unread: false,
        }
    }

    /// This store, writing over unread lines when `allow` is true (the
    /// `--allow-unread-lines` flag). Off by default.
    /// Test: `super::tests::store_tests::a_write_over_unread_lines_is_refused_unless_allowed`.
    pub fn allowing_unread(mut self, allow: bool) -> Self {
        self.allow_unread = allow;
        self
    }

    /// The store file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read and fold the store without its lock; a missing file is empty and
    /// is not created, and a torn last line is ignored.
    /// Test: `super::tests::store_tests::a_new_store_instance_reads_the_same_tables`.
    pub fn fold(&self) -> Result<ContactFold, ContactError> {
        Ok(ContactFold::from_lines(&read_unlocked::<ContactLine>(
            &self.path,
        )?))
    }

    /// Add `fixture`'s interactions to `table`.
    ///
    /// Why: criterion 1 — repeated ingestion creates no duplicate contact or
    /// interaction count.
    /// What: refuses an account already bound to the other table. Writes one
    /// `interaction` per (message, address, direction) the store does not
    /// hold; a held one counts in `already`. The store's warnings, then the
    /// fixture's, are returned.
    /// Test: `super::tests::store_tests::ingest_twice_adds_no_duplicate`,
    /// `super::tests::store_tests::an_account_stays_in_its_first_table`,
    /// `super::tests::store_tests::a_write_over_unread_lines_is_refused_unless_allowed`.
    pub async fn ingest(
        &self,
        table: Table,
        fixture: &GmailFixture,
        now: DateTime<Utc>,
    ) -> Result<IngestReport, ContactError> {
        let (seen, fixture_warnings) = interactions(fixture);
        let account = fixture.account.clone();
        let mut already = 0;
        let mut warnings = Vec::new();
        let (_, added) = self
            .apply(|fold| {
                // #13436: the report carries what the planning read skipped.
                warnings = fold.store_warnings();
                if let Some(bound) = fold.account_table(&account)
                    && bound != table
                {
                    return Err(ContactError::Invalid(format!(
                        "account {account} is in the {} table; ingest it with --table {}",
                        bound.as_str(),
                        bound.as_str()
                    )));
                }
                let mut batch = HashSet::new();
                let mut records = Vec::new();
                for s in seen {
                    let key = (s.message.clone(), s.email.clone(), s.direction);
                    if fold.has_key(table, &account, &s.message, &s.email, s.direction)
                        || !batch.insert(key)
                    {
                        already += 1;
                        continue;
                    }
                    records.push(ContactRecord::Interaction {
                        v: CONTACT_RECORD_VERSION,
                        at: now,
                        table,
                        account: account.clone(),
                        message: s.message,
                        email: s.email,
                        name: s.name,
                        direction: s.direction,
                        date: s.date,
                        thread: s.thread,
                    });
                }
                Ok(records)
            })
            .await?;
        warnings.extend(fixture_warnings);
        Ok(IngestReport {
            account: fixture.account.clone(),
            table,
            messages: fixture.messages.len(),
            added,
            already,
            warnings,
        })
    }

    /// Set the Tier 2 threshold; the same values write nothing.
    /// Test: `super::tests::store_tests::the_tier2_threshold_is_a_setting`.
    pub async fn set_threshold(
        &self,
        settings: Settings,
        now: DateTime<Utc>,
    ) -> Result<Settings, ContactError> {
        let settings = checked_settings(settings)?;
        let (fold, _) = self
            .apply(|fold| Ok(settings_record(fold, settings, now).into_iter().collect()))
            .await?;
        Ok(fold.settings())
    }

    /// One locked operation: open, fold, decide, append every record, fold
    /// again, drop the lock. Returns the new fold and how many were appended.
    ///
    /// Why (#13436): a line this build cannot read may hold a value the write
    /// would override (a newer build's tier2 off, an account's binding).
    /// What: when the fold holds unread lines and the store was not made with
    /// [`Self::allowing_unread`], refuses with every store warning and
    /// writes nothing, so an unknown state never silently advances.
    /// Test: `super::tests::store_tests::ingest_twice_adds_no_duplicate`,
    /// `super::tests::store_tests::a_write_over_unread_lines_is_refused_unless_allowed`.
    pub(crate) async fn apply<F>(&self, decide: F) -> Result<(ContactFold, usize), ContactError>
    where
        F: FnOnce(&ContactFold) -> Result<Vec<ContactRecord>, ContactError>,
    {
        let mut log = LockedJsonl::<ContactLine>::open(&self.path).await?;
        let fold = ContactFold::from_lines(log.records());
        refuse_unread(&fold, self.allow_unread)?;
        let records = decide(&fold)?;
        let added = records.len();
        for record in records {
            log.append(ContactLine::Record(record))?;
        }
        Ok((ContactFold::from_lines(log.records()), added))
    }
}

/// #13436: [`ContactError::Invalid`] when `fold` holds lines this build cannot
/// read and `allow` is false; it names every store warning.
fn refuse_unread(fold: &ContactFold, allow: bool) -> Result<(), ContactError> {
    if allow || fold.unread_lines() == 0 {
        return Ok(());
    }
    Err(ContactError::Invalid(format!(
        "the contact store holds {} line(s) this build cannot read; nothing was written:\n  {}\n\
         a newer build may have written them, and a write here could override them; \
         upgrade, or rerun with --allow-unread-lines to write anyway",
        fold.unread_lines(),
        fold.store_warnings().join("\n  ")
    )))
}

/// The `settings` record that moves `fold` to `settings`, if it differs.
pub(crate) fn settings_record(
    fold: &ContactFold,
    settings: Settings,
    now: DateTime<Utc>,
) -> Option<ContactRecord> {
    (fold.settings() != settings).then_some(ContactRecord::Settings {
        v: CONTACT_RECORD_VERSION,
        at: now,
        tier2_min_messages: settings.tier2_min_messages,
        tier2_window_days: settings.tier2_window_days,
    })
}

/// `settings` when both values are in range.
/// Test: `super::tests::store_tests::the_tier2_threshold_is_a_setting`.
pub fn checked_settings(settings: Settings) -> Result<Settings, ContactError> {
    if !(1..=MAX_MIN_MESSAGES).contains(&settings.tier2_min_messages) {
        return Err(ContactError::Invalid(format!(
            "the Tier 2 message count must be 1 to {MAX_MIN_MESSAGES}"
        )));
    }
    if !(1..=MAX_WINDOW_DAYS).contains(&settings.tier2_window_days) {
        return Err(ContactError::Invalid(format!(
            "the Tier 2 window must be 1 to {MAX_WINDOW_DAYS} days"
        )));
    }
    Ok(settings)
}
