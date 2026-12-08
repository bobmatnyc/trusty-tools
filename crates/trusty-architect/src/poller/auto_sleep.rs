//! The port of the Architect's `auto_sleep.py`: the owner's state turns to
//! `sleeping` by itself at the configured local start time (#12301).
//!
//! Why: the owner wants sleep to start at a set time without asking; only the
//! owner leaves it. The poller runs `auto_sleep.step` every cycle, and this
//! port must take the same decision and write the same document before the
//! poller can call it instead (it is unwired until then).
//! What: [`AutoSleep::step`] reads `meta/settings` through the
//! `dashboard_store.py` port ([`crate::dashboard::store::py`]) with actor
//! [`ACTOR`]. Once per local date in `tz`, when the local time is at or past
//! `sleep_start`, it writes `user_state` `sleeping`, `user_state_at`,
//! `user_state_by` [`BY`] and `sleep_auto_on` (the local date), pinned with
//! `if_version` ([`Outcome::Fired`]). When the state is already `sleeping`
//! it records `sleep_auto_on` only ([`Outcome::Marked`]). Missing settings,
//! an invalid `sleep_start` or `tz`, or a version conflict give `None`; any
//! other store error is returned. [`AutoSleep::read`], [`decide`] and
//! [`AutoSleep::write`] are the three steps `step` runs, in order.
//! Python behaviour kept as it is: `sleep_start` is read with `int()`, so
//! `" +9:5"` and non-ASCII digits are accepted; `user_state_at` always ends
//! `.000Z` with the seconds truncated; `now` rounds to the microsecond, half
//! to even, before the minute is compared.
//! Known gaps: zone data is chrono-tz's bundled IANA data, case-sensitive
//! (see [`Zone`]); a `now` outside years 1-9999, NaN or infinite gives `None`
//! where Python may raise `OverflowError`; the caller names the store root
//! (Python defaults to `local/owner-queue` in its checkout).
//! Test: `auto_sleep_golden_replays_against_the_port`,
//! `auto_sleep_golden_records_its_source` (tests/auto_sleep_parity.rs),
//! `auto_sleep_is_unreachable_from_live_entry_points` (tests/auto_sleep_unwired.rs).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::classify::alerts::iso;
use crate::clock::Clock;
use crate::dashboard::store::py::{Options as StoreOptions, PyStore, PyStoreError};
use crate::poller::pyfmt::py_int_text;
use crate::poller::steps::usage::{UtcTime, Zone};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::{get, py_str, truthy, type_name};

/// `BY`: the `user_state_by` the step writes.
pub const BY: &str = "Architect (auto-sleep)";
/// The change-log actor of every write (`Store(..., actor="poller")`).
pub const ACTOR: &str = "poller";

const US_PER_S: i64 = 1_000_000;

/// An exception `auto_sleep.step` lets through, by class.
#[derive(Debug, thiserror::Error)]
pub enum AutoSleepError {
    /// A store error other than `NotFound` on the read or `Conflict` on the write.
    #[error(transparent)]
    Store(#[from] PyStoreError),
    /// `data.get` on a document body that is not a dict (`AttributeError`).
    #[error("'{0}' object has no attribute 'get'")]
    NotAnObject(&'static str),
}

impl AutoSleepError {
    /// `type(e).__name__` of the exception Python raises.
    pub fn class(&self) -> &str {
        match self {
            Self::Store(e) => e.class(),
            Self::NotAnObject(_) => "AttributeError",
        }
    }
}

/// What a step did: `"fired"` or `"marked"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The state was set to `sleeping`.
    Fired,
    /// The state was already `sleeping`; only `sleep_auto_on` was written.
    Marked,
}

impl Outcome {
    /// The string `step` returns.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fired => "fired",
            Self::Marked => "marked",
        }
    }
}

/// `meta/settings` as read: its version and body.
#[derive(Debug, Clone)]
pub struct Settings {
    version: PyInt,
    data: PyValue,
}

/// The patch a step writes, and the outcome it reports when the write lands.
#[derive(Debug, Clone)]
pub struct Decision {
    patch: PyValue,
    outcome: Outcome,
}

impl Decision {
    /// The outcome reported once the patch is written.
    pub fn outcome(&self) -> Outcome {
        self.outcome
    }
}

/// `auto_sleep.step` over one store root.
pub struct AutoSleep {
    store: PyStore,
    clock: Arc<dyn Clock + Send + Sync>,
}

impl AutoSleep {
    /// Why: `step` builds `ds.Store(root, actor="poller")`, so the format and
    /// schema mode come from `DASHBOARD_FORMAT` and `DASHBOARD_SCHEMA`.
    /// What: the store over `root` (made absolute against the current
    /// directory) with actor [`ACTOR`]; `schema_dir` is
    /// `dashboard_schema.SCHEMA_DIR`; `clock` gives `now` when the caller
    /// passes none and stamps the change log.
    /// Test: `auto_sleep_golden_replays_against_the_port`.
    ///
    /// # Errors
    /// [`AutoSleepError::Store`] for a bad `DASHBOARD_FORMAT` or `DASHBOARD_SCHEMA`.
    pub fn open(
        root: &Path,
        schema_dir: PathBuf,
        env: &dyn Fn(&str) -> Option<String>,
        clock: Arc<dyn Clock + Send + Sync>,
    ) -> Result<Self, AutoSleepError> {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        let opts = StoreOptions {
            actor: Some(ACTOR.to_owned()),
            ..StoreOptions::default()
        };
        let store = PyStore::new(
            &root.to_string_lossy(),
            opts,
            env,
            &cwd,
            schema_dir,
            clock.clone(),
        )?;
        Ok(Self { store, clock })
    }

    /// Why: one poller cycle's auto-sleep check.
    /// What: `step(root, now)`: [`AutoSleep::read`], [`decide`], then
    /// [`AutoSleep::write`]; `now` defaults to the clock.
    /// Test: `auto_sleep_golden_replays_against_the_port`.
    ///
    /// # Errors
    /// As [`AutoSleep::read`], [`decide`] and [`AutoSleep::write`].
    pub fn step(&self, now: Option<f64>) -> Result<Option<Outcome>, AutoSleepError> {
        let Some(settings) = self.read()? else {
            return Ok(None);
        };
        let now = now.unwrap_or_else(|| self.clock.now_unix());
        match decide(&settings, now)? {
            Some(d) => self.write(&settings, d),
            None => Ok(None),
        }
    }

    /// `store.get("meta", "settings")`; `None` on `NotFound`.
    ///
    /// # Errors
    /// Any other store error (an unreadable document, the other format).
    pub fn read(&self) -> Result<Option<Settings>, AutoSleepError> {
        match self.store.get(&text("meta"), &text("settings")) {
            Ok(doc) => Ok(Some(Settings {
                version: doc.version,
                data: doc.data,
            })),
            Err(PyStoreError::NotFound(_)) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Why: the settings may have changed since the read; the next cycle retries.
    /// What: `store.update("meta", "settings", patch, if_version=version)`;
    /// a `Conflict` is `None`.
    /// Test: `auto_sleep_golden_replays_against_the_port` (`version-conflict`).
    ///
    /// # Errors
    /// Any store error other than `Conflict`.
    pub fn write(
        &self,
        settings: &Settings,
        decision: Decision,
    ) -> Result<Option<Outcome>, AutoSleepError> {
        let version = PyValue::Int(settings.version.clone());
        match self.store.update(
            &text("meta"),
            &text("settings"),
            Some(&decision.patch),
            Some(&version),
            None,
        ) {
            Ok(_) => Ok(Some(decision.outcome)),
            Err(PyStoreError::Conflict(_)) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}

/// Why: the decision is pure, so the parity test can race a write between
/// the read and the write.
/// What: `None` for an invalid `sleep_start` or `tz`, when `sleep_auto_on`
/// is the local date, or before `sleep_start` (minutes compared, seconds
/// ignored); else the patch and its outcome.
/// Test: `auto_sleep_golden_replays_against_the_port`.
///
/// # Errors
/// [`AutoSleepError::NotAnObject`] when the body is not a dict.
pub fn decide(settings: &Settings, now: f64) -> Result<Option<Decision>, AutoSleepError> {
    let data = &settings.data;
    if !matches!(data, PyValue::Dict(_)) {
        return Err(AutoSleepError::NotAnObject(type_name(data)));
    }
    let Some(start) = hhmm(get(data, "sleep_start")) else {
        return Ok(None);
    };
    // `str(data.get("tz") or "")`.
    let key = get(data, "tz")
        .filter(|v| truthy(v))
        .map(py_str)
        .unwrap_or_default();
    let Some((t, local)) = Zone::parse(&key)
        .ok()
        .and_then(|zone| UtcTime::from_unix(now).ok().map(|t| (zone, t)))
        .and_then(|(zone, t)| zone.wall(t).ok().map(|w| (t, w)))
    else {
        return Ok(None);
    };
    let today = format!("{:04}-{:02}-{:02}", local.year, local.month, local.day);
    let marked = matches!(get(data, "sleep_auto_on"), Some(PyValue::Str(s)) if *s == today);
    if marked || (local.hour, local.minute) < start {
        return Ok(None);
    }
    let sleeping = matches!(get(data, "user_state"), Some(PyValue::Str(s)) if s == "sleeping");
    let (patch, outcome) = if sleeping {
        (vec![("sleep_auto_on", text(&today))], Outcome::Marked)
    } else {
        (
            vec![
                ("user_state", text("sleeping")),
                ("user_state_at", text(&stamp(t))),
                ("user_state_by", text(BY)),
                ("sleep_auto_on", text(&today)),
            ],
            Outcome::Fired,
        )
    };
    let patch = PyValue::Dict(patch.into_iter().map(|(k, v)| (k.to_owned(), v)).collect());
    Ok(Some(Decision { patch, outcome }))
}

/// `_hhmm(text)`: `str(text).split(":")` into exactly two `int()`s, hour
/// under 24 and minute under 60.
fn hhmm(v: Option<&PyValue>) -> Option<(i64, i64)> {
    let s = v.map_or_else(|| "None".to_owned(), py_str);
    let mut parts = s.split(':');
    let (h, m) = (parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    // A value past i64 is out of range either way.
    let h: i64 = py_int_text(h)?.parse().ok()?;
    let m: i64 = py_int_text(m)?.parse().ok()?;
    ((0..24).contains(&h) && (0..60).contains(&m)).then_some((h, m))
}

/// `local.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")`.
fn stamp(t: UtcTime) -> String {
    let whole = iso(t.micros().div_euclid(US_PER_S) as f64);
    format!("{}.000Z", whole.trim_end_matches('Z'))
}

fn text(s: &str) -> PyValue {
    PyValue::Str(s.to_owned())
}
