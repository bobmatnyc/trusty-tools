//! Fold contact store lines into the work and personal tables (#13436).
//!
//! Why: every reader (the CLI, export, an import preview) must see the same
//! tables, tiers and reasons from the same file.
//! What: [`ContactFold::from_lines`] walks the lines in file order. A
//! Gmail account is bound to the table of its first interaction; a later
//! interaction of that account in the other table is skipped with a warning,
//! so one account's evidence never shows in the other table. An interaction
//! key seen twice counts once. Counts are distinct messages. The latest
//! `settings` line wins. [`ContactFold::classify`] gives each contact's
//! tiers, each with one readable reason. Order is fixed: work table first,
//! then personal; inside a table by address; tiers by number.
//! Test: `super::tests::store_tests` — the whole module.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;

use super::record::{ContactLine, ContactRecord, Direction, Table, TierOverride};

/// Default Tier 2 threshold: this many distinct messages …
pub const DEFAULT_TIER2_MIN_MESSAGES: u32 = 5;
/// … within this many days. Both are settings; `ta contacts threshold` changes them.
pub const DEFAULT_TIER2_WINDOW_DAYS: u32 = 365;

/// The Tier 2 threshold in force.
/// Test: `super::tests::store_tests::the_tier2_threshold_is_a_setting`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Settings {
    pub tier2_min_messages: u32,
    pub tier2_window_days: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            tier2_min_messages: DEFAULT_TIER2_MIN_MESSAGES,
            tier2_window_days: DEFAULT_TIER2_WINDOW_DAYS,
        }
    }
}

/// One message's evidence for one contact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Evidence {
    date: DateTime<Utc>,
    sent: bool,
}

/// One contact as the lines built it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContactState {
    /// The name the owner set, which beats any name seen in mail.
    pub owner_name: Option<String>,
    /// The latest display name seen in mail.
    pub seen_name: Option<String>,
    pub tier1: TierOverride,
    pub tier2: TierOverride,
    /// Distinct (account, message) pairs.
    messages: BTreeMap<(String, String), Evidence>,
}

impl ContactState {
    /// The name to show: the owner's, else the one seen in mail.
    pub fn name(&self) -> Option<&str> {
        self.owner_name.as_deref().or(self.seen_name.as_deref())
    }
}

/// How a tier membership came about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// Mail evidence (Tier 1: the owner sent mail to the contact).
    Evidence,
    /// Over the Tier 2 threshold; a suggestion the owner has not confirmed.
    Proposed,
    /// The owner set the tier on.
    Owner,
}

/// One tier a contact is in, with its reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Membership {
    pub tier: u8,
    pub basis: Basis,
    pub reason: String,
}

/// One contact as a reader sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContactView {
    pub table: Table,
    pub email: String,
    pub name: Option<String>,
    pub tier1: TierOverride,
    pub tier2: TierOverride,
    pub messages: usize,
    pub sent: usize,
    pub last_seen: Option<String>,
    pub tiers: Vec<Membership>,
}

/// The folded contact store.
/// Test: `super::tests::store_tests::a_new_store_instance_reads_the_same_tables`.
#[derive(Debug, Clone, Default)]
pub struct ContactFold {
    contacts: BTreeMap<(Table, String), ContactState>,
    accounts: BTreeMap<String, Table>,
    keys: HashSet<(Table, String, String, String, Direction)>,
    settings: Settings,
    warnings: Vec<String>,
    /// #13436: lines this build could not read (newer version, unknown kind).
    unread: usize,
}

impl ContactFold {
    /// Fold `lines` in file order; line `n` of the file is `lines[n - 1]`.
    pub fn from_lines(lines: &[ContactLine]) -> Self {
        let mut fold = Self::default();
        for (index, line) in lines.iter().enumerate() {
            match line {
                ContactLine::Record(record) => fold.apply(index + 1, record),
                ContactLine::Skipped { v, kind, .. } => {
                    fold.unread += 1;
                    fold.warnings.push(format!(
                        "line {}: skipped a `{kind}` record of version {v}, written by a newer build or of an unknown kind",
                        index + 1
                    ))
                }
            }
        }
        fold
    }

    fn apply(&mut self, line: usize, record: &ContactRecord) {
        match record {
            ContactRecord::Interaction {
                table,
                account,
                message,
                email,
                name,
                direction,
                date,
                ..
            } => {
                let bound = *self.accounts.entry(account.clone()).or_insert(*table);
                if bound != *table {
                    self.warnings.push(format!(
                        "line {line}: account {account} belongs to the {} table; its {} interaction was skipped",
                        bound.as_str(),
                        table.as_str()
                    ));
                    return;
                }
                let key = (
                    *table,
                    account.clone(),
                    message.clone(),
                    email.clone(),
                    *direction,
                );
                if !self.keys.insert(key) {
                    return;
                }
                let state = self.contacts.entry((*table, email.clone())).or_default();
                let evidence = state
                    .messages
                    .entry((account.clone(), message.clone()))
                    .or_insert(Evidence {
                        date: *date,
                        sent: false,
                    });
                evidence.sent |= *direction == Direction::Sent;
                if name.is_some() {
                    state.seen_name.clone_from(name);
                }
            }
            ContactRecord::Settings {
                tier2_min_messages,
                tier2_window_days,
                ..
            } => {
                self.settings = Settings {
                    tier2_min_messages: *tier2_min_messages,
                    tier2_window_days: *tier2_window_days,
                };
            }
            ContactRecord::ContactSet {
                table,
                email,
                name,
                tier1,
                tier2,
                ..
            } => {
                let state = self.contacts.entry((*table, email.clone())).or_default();
                if let Some(name) = name {
                    state.owner_name = (!name.is_empty()).then(|| name.clone());
                }
                if let Some(tier1) = tier1 {
                    state.tier1 = *tier1;
                }
                if let Some(tier2) = tier2 {
                    state.tier2 = *tier2;
                }
            }
        }
    }

    /// The Tier 2 threshold in force.
    pub fn settings(&self) -> Settings {
        self.settings
    }

    /// One warning per skipped line, in file order.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The warnings labelled as the store's, for output that also carries
    /// warnings about an input file. #13436: every reading command shows them.
    pub fn store_warnings(&self) -> Vec<String> {
        self.warnings.iter().map(|w| format!("store {w}")).collect()
    }

    /// How many lines this build could not read (newer version or unknown
    /// kind); a write over them is refused by default, see
    /// `ContactStore::apply`.
    /// Test: `super::tests::store_tests::a_write_over_unread_lines_is_refused_unless_allowed`.
    pub fn unread_lines(&self) -> usize {
        self.unread
    }

    /// The table `account` is bound to, if it has been ingested.
    pub fn account_table(&self, account: &str) -> Option<Table> {
        self.accounts.get(account).copied()
    }

    /// Whether this interaction key is already in the store.
    pub fn has_key(
        &self,
        table: Table,
        account: &str,
        message: &str,
        email: &str,
        d: Direction,
    ) -> bool {
        self.keys.contains(&(
            table,
            account.to_string(),
            message.to_string(),
            email.to_string(),
            d,
        ))
    }

    /// The contact `email` in `table`.
    pub fn contact(&self, table: Table, email: &str) -> Option<&ContactState> {
        self.contacts.get(&(table, email.to_string()))
    }

    /// Every contact, work table first, then by address.
    pub fn contacts(&self) -> impl Iterator<Item = (Table, &str, &ContactState)> {
        self.contacts
            .iter()
            .map(|((table, email), state)| (*table, email.as_str(), state))
    }

    /// Every contact of `table` (or all), classified as of `now`.
    /// Test: `super::tests::store_tests::sent_mail_sets_tier1_with_a_reason`.
    pub fn views(&self, table: Option<Table>, now: DateTime<Utc>) -> Vec<ContactView> {
        self.contacts()
            .filter(|(t, _, _)| table.is_none_or(|want| want == *t))
            .map(|(t, email, state)| self.view(t, email, state, now))
            .collect()
    }

    fn view(
        &self,
        table: Table,
        email: &str,
        state: &ContactState,
        now: DateTime<Utc>,
    ) -> ContactView {
        ContactView {
            table,
            email: email.to_string(),
            name: state.name().map(str::to_string),
            tier1: state.tier1,
            tier2: state.tier2,
            messages: state.messages.len(),
            sent: state.messages.values().filter(|e| e.sent).count(),
            last_seen: state.messages.values().map(|e| e.date).max().map(day),
            tiers: self.classify(state, now),
        }
    }

    /// The tiers `state` is in as of `now`, Tier 1 first.
    ///
    /// What: an `on` override is a member with [`Basis::Owner`]; `off` is
    /// never a member. On `auto`, Tier 1 is any message the owner sent to the
    /// contact ([`Basis::Evidence`]); Tier 2 is at least
    /// `tier2_min_messages` distinct messages dated within
    /// `tier2_window_days` before `now` ([`Basis::Proposed`]).
    /// Test: `super::tests::store_tests::sent_mail_sets_tier1_with_a_reason`,
    /// `super::tests::store_tests::the_tier2_threshold_is_a_setting`,
    /// `super::tests::store_tests::an_override_beats_the_evidence_both_ways`.
    pub fn classify(&self, state: &ContactState, now: DateTime<Utc>) -> Vec<Membership> {
        let mut out = Vec::new();
        let sent: Vec<&Evidence> = state.messages.values().filter(|e| e.sent).collect();
        match state.tier1 {
            TierOverride::On => out.push(owner(1)),
            TierOverride::Off => {}
            TierOverride::Auto if !sent.is_empty() => {
                let accounts: BTreeSet<&str> = state
                    .messages
                    .iter()
                    .filter(|(_, e)| e.sent)
                    .map(|((account, _), _)| account.as_str())
                    .collect();
                let last = sent
                    .iter()
                    .map(|e| e.date)
                    .max()
                    .map(day)
                    .unwrap_or_default();
                out.push(Membership {
                    tier: 1,
                    basis: Basis::Evidence,
                    reason: format!(
                        "you sent mail to this address ({} message{}, last on {last}, from {})",
                        sent.len(),
                        plural(sent.len()),
                        accounts.into_iter().collect::<Vec<_>>().join(", ")
                    ),
                });
            }
            TierOverride::Auto => {}
        }
        let Settings {
            tier2_min_messages: min,
            tier2_window_days: days,
        } = self.settings;
        match state.tier2 {
            TierOverride::On => out.push(owner(2)),
            TierOverride::Off => {}
            TierOverride::Auto => {
                let since = now - Duration::days(i64::from(days));
                let recent = state.messages.values().filter(|e| e.date >= since).count();
                if recent >= min as usize {
                    out.push(Membership {
                        tier: 2,
                        basis: Basis::Proposed,
                        reason: format!(
                            "{recent} messages in the last {days} days (threshold {min}); proposed, not confirmed"
                        ),
                    });
                }
            }
        }
        out
    }
}

fn owner(tier: u8) -> Membership {
    Membership {
        tier,
        basis: Basis::Owner,
        reason: format!("the owner set Tier {tier} on"),
    }
}

fn day(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d").to_string()
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}
