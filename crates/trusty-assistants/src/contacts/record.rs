//! The contact store's line format (#13436).
//!
//! Why: one append-only file holds every interaction, setting and owner edit,
//! so a restart reads the same tables and nothing is rewritten in place.
//! What: [`ContactRecord`] is one versioned line, tagged by `kind`.
//! [`ContactLine`] wraps it with the store's forward-compatibility rule:
//! a line whose `v` is at most [`CONTACT_RECORD_VERSION`] and whose `kind`
//! this build knows is read; a line from a newer build (`v` above ours) or
//! of a kind this build does not know is kept as [`ContactLine::Skipped`]
//! and reported as a warning, never dropped silently. A line that is not a
//! JSON object with a numeric `v` and a string `kind`, or a known kind whose
//! fields do not parse, makes the whole read fail. New kinds are additive:
//! a later version may add kinds and optional fields, never change one.
//! Test: `super::tests::store_tests::a_newer_or_unknown_line_is_skipped_with_a_warning`,
//! `super::tests::store_tests::a_malformed_known_line_is_an_error`.

use chrono::{DateTime, Utc};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use super::ContactError;
use crate::handoff::ledger::JsonlRecord;

/// Record format version written by this build. Every version from 1 up to
/// this one is read.
pub const CONTACT_RECORD_VERSION: u32 = 1;

/// The `kind` tags this build reads.
const KNOWN_KINDS: &[&str] = &["interaction", "settings", "contact_set"];

/// Which contact table a row belongs to. A Gmail account feeds one table.
/// Test: `super::tests::store_tests::an_account_stays_in_its_first_table`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Table {
    Work,
    Personal,
}

impl Table {
    /// Parse `work` or `personal`.
    pub fn parse(raw: &str) -> Result<Self, ContactError> {
        match raw {
            "work" => Ok(Self::Work),
            "personal" => Ok(Self::Personal),
            other => Err(ContactError::Invalid(format!(
                "unknown table `{other}`; give work or personal"
            ))),
        }
    }

    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Work => "work",
            Self::Personal => "personal",
        }
    }
}

/// Whether the owner sent the message or received it. A sent message is a
/// reply or a first send; the fold decides which (see `fold::ContactFold`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// The owner sent it; the contact is a recipient.
    Sent,
    /// The contact sent it to the owner.
    Received,
}

/// An owner's per-contact tier setting. `Auto` follows the evidence.
/// Test: `super::tests::store_tests::an_override_beats_the_evidence_both_ways`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TierOverride {
    #[default]
    Auto,
    /// Member whatever the evidence says.
    On,
    /// Never a member whatever the evidence says.
    Off,
}

impl TierOverride {
    /// Parse `auto`, `on` or `off`.
    pub fn parse(raw: &str) -> Result<Self, ContactError> {
        match raw {
            "auto" => Ok(Self::Auto),
            "on" => Ok(Self::On),
            "off" => Ok(Self::Off),
            other => Err(ContactError::Invalid(format!(
                "unknown tier setting `{other}`; give auto, on or off"
            ))),
        }
    }
}

/// One contact store line.
/// Test: `super::tests::store_tests::ingest_twice_adds_no_duplicate`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContactRecord {
    /// One address on one message of one account. The key
    /// (`table`, `account`, `message`, `email`, `direction`) is written once.
    /// `thread` is optional, so a line written before it existed still reads.
    Interaction {
        v: u32,
        at: DateTime<Utc>,
        table: Table,
        account: String,
        message: String,
        email: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        direction: Direction,
        date: DateTime<Utc>,
        /// #13436: the Gmail `threadId`; absent on lines from before it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
    },
    /// The Tier 2 threshold from now on.
    Settings {
        v: u32,
        at: DateTime<Utc>,
        tier2_min_messages: u32,
        tier2_window_days: u32,
    },
    /// The owner set fields of one contact. An absent field is unchanged; an
    /// empty `name` clears it.
    ContactSet {
        v: u32,
        at: DateTime<Utc>,
        table: Table,
        email: String,
        source: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tier1: Option<TierOverride>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tier2: Option<TierOverride>,
    },
}

impl ContactRecord {
    fn v(&self) -> u32 {
        match self {
            Self::Interaction { v, .. } | Self::Settings { v, .. } | Self::ContactSet { v, .. } => {
                *v
            }
        }
    }
}

/// One line as this build reads it ([`ContactRecord`] or a skipped line).
#[derive(Debug, Clone, PartialEq)]
pub enum ContactLine {
    /// A line this build reads.
    Record(ContactRecord),
    /// A newer build's line or an unknown kind, kept verbatim and reported.
    Skipped { v: u32, kind: String, raw: Value },
}

impl ContactLine {
    /// Classify one parsed JSON line by the forward-compatibility rule.
    fn classify(value: Value) -> Result<Self, String> {
        let v = value
            .get("v")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .ok_or("the line has no numeric `v`")?;
        let kind = value
            .get("kind")
            .and_then(Value::as_str)
            .ok_or("the line has no string `kind`")?
            .to_string();
        if v == 0 {
            return Err("record version 0 is not a version".to_string());
        }
        if v > CONTACT_RECORD_VERSION || !KNOWN_KINDS.contains(&kind.as_str()) {
            return Ok(Self::Skipped {
                v,
                kind,
                raw: value,
            });
        }
        serde_json::from_value(value)
            .map(Self::Record)
            .map_err(|e| e.to_string())
    }
}

impl Serialize for ContactLine {
    fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Record(record) => record.serialize(out),
            Self::Skipped { raw, .. } => raw.serialize(out),
        }
    }
}

impl<'de> Deserialize<'de> for ContactLine {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        Self::classify(Value::deserialize(input)?).map_err(D::Error::custom)
    }
}

impl JsonlRecord for ContactLine {
    const VERSION: u32 = CONTACT_RECORD_VERSION;
    fn version(&self) -> u32 {
        match self {
            Self::Record(record) => record.v(),
            Self::Skipped { v, .. } => *v,
        }
    }
    /// Every line [`ContactLine::classify`] accepted is read or reported.
    fn readable(&self) -> Result<(), String> {
        Ok(())
    }
}
