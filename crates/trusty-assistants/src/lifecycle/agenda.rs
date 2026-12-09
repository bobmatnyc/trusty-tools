//! An instance's goals and commitments (#12453, item 2).
//!
//! Why: an instance's goals and commitments are part of the identity that must
//! survive idle exits, crashes and upgrades. They are data the instance reads
//! on every ask, never timers: a due date is shown, and nothing fires on it
//! (timers were cut by #11632).
//! What: [`Agenda`] over `<home>/stores/agenda.json` ([`AGENDA_FILE`]).
//! Unknown fields round-trip at the top level and on every item, so a newer
//! `ta` adding a field loses nothing to an older one. A file with a higher
//! `v` than [`AGENDA_VERSION`] is readable but every write is refused.
//! Writes run read-modify-write under `state_writer::atomic_update`.
//! Test: `super::tests` — the `agenda` cases.

use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

use crate::assistants::AssistantHome;
use crate::state_writer::atomic_update;

/// File name of the agenda inside the home's `stores/` directory.
pub const AGENDA_FILE: &str = "agenda.json";

/// Agenda format version written by this build.
pub const AGENDA_VERSION: u32 = 1;

/// Longest goal or commitment text accepted, in characters.
pub const MAX_ITEM_CHARS: usize = 1000;

/// One goal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Goal {
    pub id: String,
    pub text: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_at: Option<String>,
    /// Fields this build does not know, kept as written.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One commitment; `due` is display only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Commitment {
    pub id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_at: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The whole agenda file.
/// Test: `super::tests::newer_agenda_unknown_fields_round_trip`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Agenda {
    pub v: u32,
    #[serde(default)]
    pub goals: Vec<Goal>,
    #[serde(default)]
    pub commitments: Vec<Commitment>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Agenda {
    fn default() -> Self {
        Self {
            v: AGENDA_VERSION,
            goals: Vec::new(),
            commitments: Vec::new(),
            extra: Map::new(),
        }
    }
}

impl Agenda {
    /// Goals not yet done, in file order.
    pub fn open_goals(&self) -> impl Iterator<Item = &Goal> {
        self.goals.iter().filter(|g| g.done_at.is_none())
    }

    /// Commitments not yet done, in file order.
    pub fn open_commitments(&self) -> impl Iterator<Item = &Commitment> {
        self.commitments.iter().filter(|c| c.done_at.is_none())
    }

    /// `ta agenda <id> list`: goals then commitments, numbered from 1 in a
    /// stable order (done items keep their number).
    /// Test: `super::tests::v2_agenda_refuses_write_but_renders`.
    pub fn render_list(&self) -> String {
        if self.goals.is_empty() && self.commitments.is_empty() {
            return "no goals or commitments\n".into();
        }
        let mut out = String::new();
        let mut n = 0;
        for g in &self.goals {
            n += 1;
            out.push_str(&format!("{n}. goal: {}{}\n", g.text, done(&g.done_at)));
        }
        for c in &self.commitments {
            n += 1;
            let due = c
                .due
                .as_ref()
                .map(|d| format!(" (due {d})"))
                .unwrap_or_default();
            out.push_str(&format!(
                "{n}. commitment: {}{due}{}\n",
                c.text,
                done(&c.done_at)
            ));
        }
        out
    }
}

fn done(at: &Option<String>) -> String {
    at.as_ref()
        .map(|a| format!(" [done {a}]"))
        .unwrap_or_default()
}

/// An agenda read or write that did not happen.
#[derive(Debug, Error)]
pub enum AgendaError {
    #[error("agenda `{}` is unreadable: {reason}", path.display())]
    Corrupt { path: PathBuf, reason: String },
    #[error(
        "agenda `{}` was written by a newer ta (format v{found}, this ta writes v{ours}); \
         it is shown but not changed",
        path.display()
    )]
    Newer {
        path: PathBuf,
        found: u32,
        ours: u32,
    },
    #[error("the text is empty or over {MAX_ITEM_CHARS} characters")]
    BadText,
    #[error("no agenda item number {0}; `ta agenda <instance> list` numbers them")]
    NoSuchItem(usize),
    #[error("{0}")]
    Io(String),
}

/// What [`mark_done`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DoneOutcome {
    Done,
    /// The item was already done; nothing was written.
    AlreadyDone,
}

/// `<home>/stores/agenda.json`.
pub fn agenda_path(home: &AssistantHome) -> PathBuf {
    home.stores_dir().join(AGENDA_FILE)
}

/// Read `home`'s agenda; an absent file is an empty agenda.
/// Test: `super::tests::v2_agenda_refuses_write_but_renders`.
pub fn load(home: &AssistantHome) -> Result<Agenda, AgendaError> {
    let path = agenda_path(home);
    match std::fs::read(&path) {
        Ok(raw) => parse(&path, &raw),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Agenda::default()),
        Err(e) => Err(AgendaError::Io(format!("{}: {e}", path.display()))),
    }
}

fn parse(path: &Path, raw: &[u8]) -> Result<Agenda, AgendaError> {
    serde_json::from_slice(raw).map_err(|e| AgendaError::Corrupt {
        path: path.to_path_buf(),
        reason: e.to_string(),
    })
}

/// Add a goal.
/// Test: `super::tests::newer_agenda_unknown_fields_round_trip`.
pub fn add_goal(home: &AssistantHome, text: &str, now: DateTime<Utc>) -> Result<(), AgendaError> {
    let text = checked(text)?;
    update(home, |agenda| {
        agenda.goals.push(Goal {
            id: uuid::Uuid::new_v4().to_string(),
            text,
            created_at: now.to_rfc3339(),
            done_at: None,
            extra: Map::new(),
        });
        Ok(true)
    })
}

/// Add a commitment with an optional display-only due date.
/// Test: `super::tests::done_marks_the_numbered_item`.
pub fn add_commitment(
    home: &AssistantHome,
    text: &str,
    due: Option<NaiveDate>,
    now: DateTime<Utc>,
) -> Result<(), AgendaError> {
    let text = checked(text)?;
    update(home, |agenda| {
        agenda.commitments.push(Commitment {
            id: uuid::Uuid::new_v4().to_string(),
            text,
            due: due.map(|d| d.format("%Y-%m-%d").to_string()),
            created_at: now.to_rfc3339(),
            done_at: None,
            extra: Map::new(),
        });
        Ok(true)
    })
}

/// Mark item `n` (as [`Agenda::render_list`] numbers it) done.
/// Test: `super::tests::done_marks_the_numbered_item`.
pub fn mark_done(
    home: &AssistantHome,
    n: usize,
    now: DateTime<Utc>,
) -> Result<DoneOutcome, AgendaError> {
    let mut outcome = DoneOutcome::AlreadyDone;
    update(home, |agenda| {
        let goals = agenda.goals.len();
        let slot = match n.checked_sub(1) {
            Some(i) if i < goals => &mut agenda.goals[i].done_at,
            Some(i) if i - goals < agenda.commitments.len() => {
                &mut agenda.commitments[i - goals].done_at
            }
            _ => return Err(AgendaError::NoSuchItem(n)),
        };
        if slot.is_some() {
            return Ok(false);
        }
        *slot = Some(now.to_rfc3339());
        outcome = DoneOutcome::Done;
        Ok(true)
    })?;
    Ok(outcome)
}

fn checked(text: &str) -> Result<String, AgendaError> {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > MAX_ITEM_CHARS {
        return Err(AgendaError::BadText);
    }
    Ok(text.to_string())
}

/// Read, change and write the agenda under one lock.
///
/// What: `change` returns whether to write. A file whose `v` is above
/// [`AGENDA_VERSION`] is [`AgendaError::Newer`] and is never written.
fn update(
    home: &AssistantHome,
    change: impl FnOnce(&mut Agenda) -> Result<bool, AgendaError>,
) -> Result<(), AgendaError> {
    let path = agenda_path(home);
    let mut failure = None;
    atomic_update(&path, |existing| {
        let result = (|| {
            let mut agenda = match existing {
                Some(raw) => parse(&path, raw)?,
                None => Agenda::default(),
            };
            if agenda.v > AGENDA_VERSION {
                return Err(AgendaError::Newer {
                    path: path.clone(),
                    found: agenda.v,
                    ours: AGENDA_VERSION,
                });
            }
            if !change(&mut agenda)? {
                return Ok(None);
            }
            serde_json::to_vec_pretty(&agenda)
                .map(Some)
                .map_err(|e| AgendaError::Io(e.to_string()))
        })();
        match result {
            Ok(bytes) => Ok(bytes),
            Err(e) => {
                failure = Some(e);
                Ok(None)
            }
        }
    })
    .map_err(|e| AgendaError::Io(format!("{e:#}")))?;
    failure.map_or(Ok(()), Err)
}
