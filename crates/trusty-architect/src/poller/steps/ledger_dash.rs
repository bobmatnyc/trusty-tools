//! #12301 wire-3b: the two dashboard ledger steps, in Rust.
//!
//! Why: `fleet-poll-ledger.py` ran `run_dashboard_updates` and
//! `stale_task_alerts` in Python; Dt7 retired Decision F2, so they move into
//! the Rust cycle in `fleet-poll.cycle` order, after the four wire-3 steps.
//! What: [`dashboard_updates`] is `fleet-poll.run_dashboard_updates()`: one
//! `dashboard_updates.ingest` pass ([`crate::dashboard::pyupdates`]) over the
//! store at `$DASHBOARD_ROOT`, else `<root>/local/owner-queue`, with the
//! checkout's `<root>/inbox`, then one log line when it added or met an
//! error. [`stale_alerts`] is `fleet-poll.stale_task_alerts(now)`: the
//! `stale_ranked` rows ([`crate::dashboard::pyderive::stale`]) as one batched
//! `stale_tasks` alert per two-hour bucket. Both log what the wrapper logs
//! and never raise: an exception is the wrapper's `<step> ERROR <Class>:
//! <message>` line. The store, its clock, its variables and the wall clock
//! come from [`DashDeps`] and the caller's clock, never the process (the
//! wire-3 review). The caller never runs the ingest in a shadow run (it has
//! no dry-run form); the stale step only reads.
//! Test: `dashboard_steps_replay_the_frozen_wrappers`,
//! `failed_dashboard_step_alerts_and_the_cycle_goes_on`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::Clock;
use crate::classify::{Alert, alert};
use crate::dashboard::pyderive::stale::{Row, ranked};
use crate::dashboard::pyupdates::{Fail, SINCE_HOURS, ingest};
use crate::dashboard::store::py::{Options as StoreOptions, PyStore, PyStoreError};
use crate::poller::pyfmt::py_g;
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::repr;
use crate::tasks::store_read::PyDoc;

/// `fleet-poll.STALE_TASK_HOURS` (`dashboard_derive.STALE_HOURS`).
pub const STALE_TASK_HOURS: f64 = 24.0;
/// `fleet-poll.STALE_ALERT_BUCKET_H`: one batched alert per two-hour bucket.
pub const STALE_ALERT_BUCKET_H: i64 = 2;

/// What the dashboard steps read besides the checkout root and the wall clock.
pub struct DashDeps<'a> {
    /// The variables the steps and the store read (`DASHBOARD_ROOT`,
    /// `DASHBOARD_FORMAT`, `DASHBOARD_SCHEMA`, `DASHBOARD_ACTOR`).
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The working directory a relative `DASHBOARD_ROOT` resolves against.
    pub cwd: PathBuf,
    /// The store's own clock (its change-log and prune stamps).
    pub clock: Arc<dyn Clock + Send + Sync>,
}

impl DashDeps<'_> {
    /// `root or os.environ.get("DASHBOARD_ROOT") or dashboard_store.DEFAULT_ROOT`.
    fn store_root(&self, checkout: &Path) -> String {
        (self.env)("DASHBOARD_ROOT")
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                checkout
                    .join("local")
                    .join("owner-queue")
                    .to_string_lossy()
                    .into_owned()
            })
    }

    /// `dashboard_store.Store(root, actor=actor)` over the checkout's schemas.
    // #12301 wire-3c: the daily and exited steps open the same store.
    pub(super) fn open(
        &self,
        checkout: &Path,
        actor: Option<&str>,
    ) -> Result<PyStore, PyStoreError> {
        let opts = StoreOptions {
            actor: actor.map(str::to_owned),
            ..StoreOptions::default()
        };
        let schemas = checkout.join("schemas").join("dashboard");
        PyStore::new(
            &self.store_root(checkout),
            opts,
            self.env,
            &self.cwd,
            schemas,
            self.clock.clone(),
        )
    }
}

/// `type(e).__name__` and `str(e)` of a store exception.
pub(super) fn class_line(e: &PyStoreError) -> String {
    format!("{}: {e}", e.class())
}

/// Why: `run_dashboard_updates()`, the cycle's update-snippet ingest.
/// What: one `ingest(root)` at `wall_now` (the script's `datetime.now`)
/// over `<checkout>/inbox`; logs `dashboard updates: added {...} errors
/// [...]` when it added an entry or met a store error, or `dashboard updates
/// ERROR <Class>: <message>` when it raised. Writes the store (live only).
/// Test: `dashboard_steps_replay_the_frozen_wrappers` (`updates-*`).
pub fn dashboard_updates(
    d: &DashDeps<'_>,
    checkout: &Path,
    wall_now: f64,
    logged: &mut Vec<String>,
) {
    let inbox = checkout.join("inbox");
    let done = d
        .open(checkout, Some("poller"))
        .map_err(Fail::Store)
        .and_then(|store| ingest(&store, &inbox, wall_now, SINCE_HOURS));
    let r = match done {
        Ok(r) => r,
        Err(e) => {
            let line = match e {
                Fail::Store(e) => class_line(&e),
                Fail::Raise(line) => line,
            };
            logged.push(format!("dashboard updates ERROR {line}"));
            return;
        }
    };
    if r.added.is_empty() && r.errors.is_empty() {
        return;
    }
    let added = PyValue::Dict(
        r.added
            .iter()
            .map(|(id, n)| {
                let n = i64::try_from(*n).unwrap_or(i64::MAX);
                (id.clone(), PyValue::Int(PyInt::Small(n)))
            })
            .collect(),
    );
    let errors = PyValue::List(r.errors.iter().cloned().map(PyValue::Str).collect());
    logged.push(format!(
        "dashboard updates: added {} errors {}",
        repr(&added),
        repr(&errors)
    ));
}

/// `store.list_docs(coll)` as `dashboard_derive` reads it.
fn docs(store: &PyStore, coll: &str) -> Result<Vec<PyDoc>, PyStoreError> {
    let name = PyValue::Str(coll.to_owned());
    Ok(store
        .list_docs(&name, None, None, false, None)?
        .into_iter()
        .map(|d| PyDoc {
            version: match d.version {
                PyInt::Small(n) => u64::try_from(n).ok().filter(|v| *v >= 1).unwrap_or(1),
                PyInt::Big(_) => 1,
            },
            id: d.id,
            data: d.data,
        })
        .collect())
}

/// Why: `stale_task_alerts(now)`: one batched alert while any open task is stale.
/// What: the `stale_ranked` rows over `items` and `goals` at `now` with
/// [`STALE_TASK_HOURS`]; none is no alert. The alert's fingerprint is
/// `bucket-<hour // 2>`, its detail `N tasks >24h; oldest <id> <age>;
/// top-rank <id>` (the oldest is a never-touched task first, then the
/// largest age, then the id). A store or rule exception is the wrapper's
/// `stale tasks ERROR <Class>: <message>` line and no alert. Reads only.
/// Test: `dashboard_steps_replay_the_frozen_wrappers` (`stale-*`).
pub fn stale_alerts(
    d: &DashDeps<'_>,
    checkout: &Path,
    now: f64,
    logged: &mut Vec<String>,
) -> Vec<Alert> {
    let read = d
        .open(checkout, None)
        .and_then(|s| Ok((docs(&s, "items")?, docs(&s, "goals")?)))
        .map_err(|e| class_line(&e))
        .and_then(|(items, goals)| ranked(&items, &goals, now, STALE_TASK_HOURS));
    let rows = match read {
        Ok(r) => r,
        Err(line) => {
            logged.push(format!("stale tasks ERROR {line}"));
            return Vec::new();
        }
    };
    let (Some(top), Some(old)) = (rows.first(), oldest(&rows)) else {
        return Vec::new();
    };
    let age = old
        .age_h
        .map_or_else(|| "never touched".to_owned(), |h| format!("{}h", py_g(h)));
    let detail = format!(
        "{} tasks >{}h; oldest {} {age}; top-rank {}",
        rows.len(),
        py_g(STALE_TASK_HOURS),
        old.id,
        top.id
    );
    let bucket = ((now / 3600.0).floor() as i64).div_euclid(STALE_ALERT_BUCKET_H);
    let mut a = alert(
        "stale_tasks",
        &format!("bucket-{bucket}"),
        &detail,
        "",
        "",
        now,
    );
    a.display = format!("[dashboard]: stale tasks: {detail}");
    vec![a]
}

/// `min(rows, key=lambda r: (r["age_h"] is not None, -(r["age_h"] or 0), r["id"]))`.
fn oldest(rows: &[Row]) -> Option<&Row> {
    rows.iter().min_by(|a, b| {
        let key = |r: &Row| (r.age_h.is_some(), -r.age_h.unwrap_or(0.0));
        let (ka, kb) = (key(a), key(b));
        ka.0.cmp(&kb.0)
            .then(ka.1.total_cmp(&kb.1))
            .then_with(|| a.id.cmp(&b.id))
    })
}
