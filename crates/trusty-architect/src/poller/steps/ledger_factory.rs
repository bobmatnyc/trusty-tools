//! #12301 wire-3c: `factory_overdue_alerts` as the shadow tap, compute only.
//!
//! Why: until the poller flip (#12293) the Python poller runs the factory step
//! live; a shadow cycle needs the Rust answer to compare with it, through a
//! path that cannot write. The live Rust step is `ledger_factory_live`.
//! What: [`factory_tap`] reads the store's `items` and `sessions` over
//! [`DashDeps`], the owner label, the rig's factory sessions and their sender
//! aliases from the checkout's config, and the inbox (`ARCHITECT_INBOX_DIR`, then
//! `SUPERVISOR_INBOX_DIR`, then `<root>/inbox`, as the factory verb reads
//! it), then runs [`overdue::compute`]: the `factory_overdue` alert and the
//! cue per overdue session. A read or check error is the wrapper's `factory
//! tasks ERROR <Class>: <message>` line and no alert. It writes nothing and
//! starts nothing.
//! Test: `factory_tap_in_shadow_writes_no_store_and_types_nothing`,
//! `live_cycle_never_reaches_the_factory_tap` (tests/ledger_wire3c_cycle.rs).

use std::path::{Path, PathBuf};

use super::ledger_dash::{DashDeps, class_line};
use super::ledger_fleet::to_json;
use crate::architect_config::{load, load_rig};
use crate::dashboard::store::py::{PyStore, PyStoreError};
use crate::il::json::Json;
use crate::pyjson_load::{PyInt, PyValue};
use crate::tasks::track::overdue::{self, FactoryRig, Item, OverdueOut};

/// What one tap gave: the alert rows, the `(session, cue)` pairs and the
/// overdue sessions, one per overdue row (#12301 wire-3d).
pub type Tapped = (Vec<Json>, Vec<(String, String)>, Vec<String>);

/// `store.list_docs(coll)` as the factory check reads it.
fn docs(store: &PyStore, coll: &str) -> Result<Vec<Item>, PyStoreError> {
    let name = PyValue::Str(coll.to_owned());
    Ok(store
        .list_docs(&name, None, None, false, None)?
        .into_iter()
        .map(|d| Item {
            id: d.id,
            version: match d.version {
                PyInt::Small(n) => n,
                PyInt::Big(_) => i64::MAX,
            },
            data: crate::pyval::to_json(&d.data),
        })
        .collect())
}

/// The store's `items` and `sessions`.
///
/// # Errors
/// The store exception as `<Class>: <message>`.
// #12301 wire-3f: shared with the live step (`ledger_factory_live`).
pub(super) fn collections(store: &PyStore) -> Result<(Vec<Item>, Vec<Item>), String> {
    docs(store, "items")
        .and_then(|i| Ok((i, docs(store, "sessions")?)))
        .map_err(|e| class_line(&e))
}

/// The store as the poller opens it, and the rig's factory values.
///
/// # Errors
/// A config, rig or store error as `<Class>: <message>`.
pub(super) fn open(
    d: &DashDeps<'_>,
    checkout: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(PyStore, FactoryRig), String> {
    let bad_config = |e: crate::architect_config::ConfigError| format!("ConfigError: {e}");
    let cfg = load(checkout, env).map_err(bad_config)?;
    let rig = load_rig(checkout, env).map_err(bad_config)?;
    let store = d
        .open(checkout, Some("poller"))
        .map_err(|e| class_line(&e))?;
    let frig = FactoryRig {
        owner_label: cfg.owner_name,
        extra: rig.factory_sessions,
        // #12301 gap 1: a run reported under an alias is a run.
        aliases: rig.factory_sender_aliases.into_iter().collect(),
        ..FactoryRig::default()
    };
    Ok((store, frig))
}

/// The poller's inbox as the factory verb resolves it.
fn inbox_dir(checkout: &Path, env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    ["ARCHITECT_INBOX_DIR", "SUPERVISOR_INBOX_DIR"]
        .iter()
        .find_map(|k| env(k).filter(|v| !v.is_empty()))
        .map_or_else(|| checkout.join("inbox"), PathBuf::from)
}

fn compute(
    d: &DashDeps<'_>,
    checkout: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    now: f64,
) -> Result<OverdueOut, String> {
    let (store, frig) = open(d, checkout, env)?;
    let (all, sessions) = collections(&store)?;
    overdue::compute(now, &all, &sessions, &inbox_dir(checkout, env), &frig)
}

/// Why: the shadow tap of `factory_overdue_alerts(now, dry_run=True)`.
/// What: see the module docs; an error is pushed to `logged`.
/// Test: `factory_tap_in_shadow_writes_no_store_and_types_nothing`.
pub fn factory_tap(
    d: &DashDeps<'_>,
    checkout: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    now: f64,
    logged: &mut Vec<String>,
) -> Tapped {
    match compute(d, checkout, env, now) {
        Ok(out) => {
            // #12301 wire-3d: the overdue rows' sessions, as Python's stamp keeps `r[1]`.
            let overdue = out.overdue.iter().map(|(_, s, _)| s.clone()).collect();
            let alerts = out.alerts.iter().map(to_json).collect();
            (alerts, out.would_send, overdue)
        }
        Err(line) => {
            logged.push(format!("factory tasks ERROR {line}"));
            (Vec::new(), Vec::new(), Vec::new())
        }
    }
}
