//! The W3d2 command lines on `trusty-architect-tasks`: `factory-tasks`
//! (`factory_tasks.py seed|check`), `task-tag` (`task_tag.py
//! relay-check|has-tag`) and `task-pulse` (`task_pulse.py`, in
//! [`super::cli_pulse`] since #12471).
//!
//! Why: the poller and relay call these scripts; each verb takes the
//! script's arguments and prints its lines, so the cutover swaps one path.
//! What: [`run`] dispatches. The dashboard store, the inbox and the IL
//! ledgers are read only; every write goes to the trial store
//! ([`ShadowRoot`] from [`super::cli::shadow_of`], #12293). Rig values
//! (the factory sessions, the owner's label) come from `local/rig.json`
//! and `local/architect.json`, never constants.
//! Departures: `factory-tasks seed` takes ids from the store snapshot
//! without the id counter hint (a dry run names one next id for every
//! session, as the script does), and plans its documents into the trial
//! dashboard log; the factory sender aliases and per-session actions have
//! no rig key yet, so every session reports under its own name and gets
//! the common actions.
//! Test: `cli_w3d2_verbs_write_only_under_the_shadow_dir`,
//! `cli_w3d2_usage_errors_exit_2` (tests/tasks_w3d2_cli.rs).
// #12293: W3d2 script entry points.

use std::path::{Path, PathBuf};

use super::cli::{Deps, usage_error, value};
use super::factory::{self, FactoryRig, Store, record_dash_writes};
use super::shadow::ShadowRoot;
use super::steer::Item;
use super::tag_relay;
use crate::dashboard::store::{Doc, Format, Snapshot};
use crate::il::json::Json;
use crate::pyjson_load::{PyInt, PyValue};
use crate::tasks::store_read::list_docs;
use crate::writers::{Outcome, outcome};

/// A decoded Python JSON value as the crate's ordered JSON.
fn to_json(v: &PyValue) -> Json {
    match v {
        PyValue::Null => Json::Null,
        PyValue::Bool(b) => Json::Bool(*b),
        PyValue::Int(PyInt::Small(i)) => Json::Int(*i),
        PyValue::Int(PyInt::Big(s)) => Json::parse(s).unwrap_or(Json::Null),
        PyValue::Float(f) => Json::Float(*f),
        PyValue::Str(s) => Json::Str(s.clone()),
        PyValue::List(l) => Json::Arr(l.iter().map(to_json).collect()),
        PyValue::Dict(d) => Json::Obj(d.iter().map(|(k, v)| (k.clone(), to_json(v))).collect()),
    }
}

/// The dashboard store root and format (`DASHBOARD_ROOT`, `DASHBOARD_FORMAT`).
pub(super) fn store_of(
    checkout: &Path,
    root: Option<&str>,
    deps: &Deps<'_>,
) -> Result<(String, Format), String> {
    let format = match (deps.env)("DASHBOARD_FORMAT").as_deref() {
        None | Some("" | "dir") => Format::Dir,
        Some("jsonl") => Format::Jsonl,
        Some(other) => return Err(format!("ValueError: DASHBOARD_FORMAT {other:?}")),
    };
    let root = root
        .map(str::to_owned)
        .or_else(|| (deps.env)("DASHBOARD_ROOT").filter(|r| !r.is_empty()))
        .unwrap_or_else(|| {
            checkout
                .join("local")
                .join("owner-queue")
                .to_string_lossy()
                .into_owned()
        });
    Ok((root, format))
}

/// `store.list_docs(coll)`, read only, as [`Item`]s.
pub(super) fn docs(store: &(String, Format), coll: &str) -> Result<Vec<Item>, String> {
    Ok(list_docs(&store.0, store.1, coll)?
        .iter()
        .map(|d| Item {
            id: d.id.clone(),
            version: i64::try_from(d.version).unwrap_or(i64::MAX),
            data: to_json(&d.data),
        })
        .collect())
}

/// The inbox: `--inbox`, then the environment, then `<checkout>/inbox`.
pub(super) fn inbox_of(checkout: &Path, over: Option<&str>, deps: &Deps<'_>) -> PathBuf {
    over.map(PathBuf::from)
        .or_else(|| {
            ["ARCHITECT_INBOX_DIR", "SUPERVISOR_INBOX_DIR"]
                .iter()
                .find_map(|k| (deps.env)(k).filter(|v| !v.is_empty()))
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| checkout.join("inbox"))
}

/// Why: the W3d2 verbs of `trusty-architect-tasks`.
/// What: see the module doc; `verb` is the first argument.
/// Test: `cli_w3d2_verbs_write_only_under_the_shadow_dir`, `cli_w3d2_usage_errors_exit_2`.
pub fn run(
    verb: &str,
    args: &[String],
    checkout: &Path,
    shadow: &ShadowRoot,
    deps: &mut Deps<'_>,
) -> Outcome {
    let now = deps.clock.now_unix();
    match verb {
        "factory-tasks" => factory_tasks(args, checkout, shadow, deps, now),
        "task-tag" => {
            let (err, code) = tag_relay::main(args, deps.env, checkout, shadow, now);
            outcome(String::new(), err, code)
        }
        // #12471: every task_pulse.py verb lives in cli_pulse.
        _ => super::cli_pulse::run(args, checkout, shadow, deps, now),
    }
}

// #12471: argparse wraps the usage at 78 columns.
const FACTORY_USAGE: &str = concat!(
    "usage: factory_tasks.py [-h] [--root ROOT] [--dry-run] [--cadence CADENCE]\n",
    "                        {seed,check}"
);

fn factory_tasks(
    args: &[String],
    checkout: &Path,
    shadow: &ShadowRoot,
    deps: &Deps<'_>,
    now: f64,
) -> Outcome {
    let (mut cmd, mut root, mut dry, mut cadence) = (None, None, false, "daily".to_owned());
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--dry-run" {
            dry = true;
        } else if let Some(v) = value(args, &mut i, "--root") {
            match v {
                Ok(v) => root = Some(v),
                Err(e) => return usage_error(FACTORY_USAGE, "factory_tasks.py", &e),
            }
        } else if let Some(v) = value(args, &mut i, "--cadence") {
            match v {
                Ok(v) => cadence = v,
                Err(e) => return usage_error(FACTORY_USAGE, "factory_tasks.py", &e),
            }
        } else if cmd.is_none() && (a == "seed" || a == "check") {
            cmd = Some(a.to_owned());
        } else {
            return usage_error(
                FACTORY_USAGE,
                "factory_tasks.py",
                &format!("unrecognized arguments: {a}"),
            );
        }
        i += 1;
    }
    let Some(cmd) = cmd else {
        return usage_error(
            FACTORY_USAGE,
            "factory_tasks.py",
            "the following arguments are required: cmd",
        );
    };
    match factory_cmd(
        &cmd,
        root.as_deref(),
        dry,
        &cadence,
        checkout,
        shadow,
        deps,
        now,
    ) {
        Ok(lines) => outcome(lines, String::new(), 0),
        Err(e) => outcome(String::new(), format!("factory_tasks: {e}\n"), 1),
    }
}

#[allow(clippy::too_many_arguments)]
fn factory_cmd(
    cmd: &str,
    root: Option<&str>,
    dry: bool,
    cadence: &str,
    checkout: &Path,
    shadow: &ShadowRoot,
    deps: &Deps<'_>,
    now: f64,
) -> Result<String, String> {
    let env = |k: &str| (deps.env)(k);
    let cfg = crate::architect_config::load(checkout, &env).map_err(|e| e.to_string())?;
    let rig = crate::architect_config::load_rig(checkout, &env).map_err(|e| e.to_string())?;
    let frig = FactoryRig {
        owner_label: cfg.owner_name,
        extra: rig.factory_sessions,
        ..FactoryRig::default()
    };
    let store = store_of(checkout, root, deps)?;
    let inbox = inbox_of(checkout, None, deps);
    let (items, sessions) = (docs(&store, "items")?, docs(&store, "sessions")?);
    let mut out = String::new();
    if cmd == "check" {
        let c = factory::check(now, &items, &sessions, &inbox, &frig, true)?;
        record_dash_writes(shadow, &c.writes)?;
        for (i, s, n) in c.overdue {
            out.push_str(&format!("overdue {i} {s} due {n}\n"));
        }
        return Ok(out);
    }
    let goals = docs(&store, "goals")?;
    let mut snap = Snapshot::new();
    for coll in crate::dashboard::ids::ID_COLLECTIONS {
        let ds: Vec<Doc> = list_docs(&store.0, store.1, coll)?
            .iter()
            .filter_map(|d| {
                let v: serde_json::Value = serde_json::from_str(&to_json(&d.data).dump()).ok()?;
                Some(Doc {
                    id: d.id.clone(),
                    version: d.version,
                    data: v.as_object()?.clone(),
                })
            })
            .collect();
        snap.insert(coll.to_owned(), ds);
    }
    let mut next = || {
        let id = crate::dashboard::ids::next_id(&snap, 'T')?;
        // #12471: a dry run stores nothing, so the script's next snapshot
        // names the same id for every session.
        if dry {
            return Some(id);
        }
        if let Some(items) = snap.get_mut("items") {
            items.push(Doc {
                id: id.clone(),
                version: 1,
                data: serde_json::Map::new(),
            });
        }
        Some(id)
    };
    let st = Store {
        items: &items,
        sessions: &sessions,
        goals: &goals,
    };
    let (made, writes) = factory::seed(now, &st, cadence, dry, &inbox, &frig, &mut next)?;
    record_dash_writes(shadow, &writes)?;
    for (i, s) in made {
        out.push_str(&format!(
            "{} {i} {s}\n",
            if dry { "would create" } else { "created" }
        ));
    }
    Ok(out)
}
