//! `trusty-architect-tasks work-driver`: one work-driver cycle over
//! [`super::work_driver::step`] on the trial store.
//!
//! Why: `work_driver.py` has no `main()`; the poller calls `step` with its
//! per-cycle inputs, and the port needs an entry point to run it alone.
//! What: [`work_driver`] reads `--cycle FILE` (JSON: `panes`, `band`,
//! `projection`, `multi`, `quiet`, and `il`, a map of session to IL
//! `state.json` path), takes the skip globs and owner names from the rig
//! (`work_driver_skip` plus `tm-architect*`, `owner` plus
//! `owner_handles`), and runs one step. The box-empty probe answers idle;
//! the sender is a no-op that reports a failed send (q8), so a cue is
//! logged and counted only in the trial state and log. `--dry-run` prints
//! the script's `  work-driver <json>` lines and writes nothing.
//! Test: `cli_w3d3_work_driver_writes_only_the_shadow`,
//! `cli_w3d3_usage_errors_match_python` (tests/tasks_w3d3_cli.rs).
// #12471: W3d3 item d (split from cli_w3d3 for the SLOC cap).

use std::path::{Path, PathBuf};

use super::cli::{Deps, usage_error, value};
use super::drive_io::{num, read_state};
use super::shadow::ShadowRoot;
use super::work_driver::{self as wd, DriverPorts, DriverRig, Gates, Multi};
use crate::il::json::Json;
use crate::writers::{Outcome, outcome};

const DRIVER_USAGE: &str =
    "usage: trusty-architect-tasks work-driver [-h] [--dry-run] --cycle CYCLE";

/// The CLI's driver ports: IL states read from the cycle's paths; the
/// probe answers idle; the sender sends nothing (q8).
struct CliPorts {
    il: Json,
    rig: DriverRig,
}

impl CliPorts {
    fn path(&self, session: &str) -> Option<PathBuf> {
        self.il
            .get(session)
            .and_then(Json::as_str)
            .map(PathBuf::from)
    }
}

impl DriverPorts for CliPorts {
    fn il_unblocked(&mut self, session: &str) -> (usize, String) {
        let st = self
            .path(session)
            .and_then(|p| read_state(&p).ok().flatten());
        wd::il_unblocked(st.as_ref(), &self.rig)
    }

    fn il_stamp(&mut self, session: &str) -> Option<f64> {
        let m = std::fs::metadata(self.path(session)?)
            .ok()?
            .modified()
            .ok()?;
        m.duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_secs_f64())
    }

    fn idle_now(&mut self, _session: &str) -> bool {
        true
    }

    fn send(&mut self, _session: &str, _text: &str) -> (bool, String) {
        // #12471: sends stay a no-op through q8; the cue is logged as failed.
        (
            false,
            "not sent: no sender before the poller flip (q8)".into(),
        )
    }
}

/// `[(session, idle_since or None)]`.
type Panes = Vec<(String, Option<f64>)>;

/// The cycle document: panes and gates.
fn cycle_of(doc: &Json) -> Result<(Panes, Gates), String> {
    let mut panes = Vec::new();
    for p in doc.arr("panes") {
        match p.as_arr() {
            Some([Json::Str(s), t]) if matches!(t, Json::Null) || num(t).is_some() => {
                panes.push((s.clone(), num(t)))
            }
            _ => return Err(format!("cycle: bad pane {}", p.dump())),
        }
    }
    let multi = match doc.get("multi") {
        None | Some(Json::Null) => None,
        Some(m) => Some(Multi {
            pct: m.get("pct").and_then(num),
            left: m.get("left").and_then(num).unwrap_or(0.0),
        }),
    };
    let gates = Gates {
        band: doc.get("band").and_then(Json::as_str).map(str::to_owned),
        projection: doc.get("projection").and_then(num),
        multi,
        quiet: doc.arr("quiet").iter().map(Json::py_str).collect(),
    };
    Ok((panes, gates))
}

/// Why: one work-driver cycle from the command line.
/// What: see the module doc.
/// Test: `cli_w3d3_work_driver_writes_only_the_shadow`.
pub(super) fn work_driver(
    args: &[String],
    checkout: &Path,
    shadow: &ShadowRoot,
    deps: &Deps<'_>,
    now: f64,
) -> Outcome {
    let usage = |m: &str| usage_error(DRIVER_USAGE, "work-driver", m);
    let (mut dry, mut cycle) = (false, None);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return outcome(format!("{DRIVER_USAGE}\n"), String::new(), 0),
            "--dry-run" => dry = true,
            _ => match value(args, &mut i, "--cycle") {
                Some(Ok(v)) => cycle = Some(v),
                Some(Err(e)) => return usage(&e),
                None => return usage(&format!("unrecognized arguments: {}", args[i..].join(" "))),
            },
        }
        i += 1;
    }
    let Some(cycle) = cycle else {
        return usage("the following arguments are required: --cycle");
    };
    let fail = |e: String| outcome(String::new(), format!("work_driver: {e}\n"), 1);
    let doc = match read_state(Path::new(&cycle)) {
        Ok(Some(d @ Json::Obj(_))) => d,
        Ok(_) => return fail(format!("{cycle}: not a cycle object")),
        Err(e) => return fail(e),
    };
    let (panes, gates) = match cycle_of(&doc) {
        Ok(c) => c,
        Err(e) => return fail(e),
    };
    let env = |k: &str| (deps.env)(k);
    let rig = match crate::architect_config::load_rig(checkout, &env) {
        Ok(r) => r,
        Err(e) => return fail(e.to_string()),
    };
    // The program keeps its own `tm-architect*`; the rig adds its names.
    let mut skip = rig.work_driver_skip.clone();
    skip.push("tm-architect*".into());
    let mut who = vec!["owner".to_owned()];
    who.extend(rig.owner_handles.iter().map(|h| h.to_lowercase()));
    let rig = DriverRig {
        skip_globs: skip,
        owner_who: who,
    };
    let mut ports = CliPorts {
        il: doc.get("il").cloned().unwrap_or(Json::Null),
        rig: rig.clone(),
    };
    match wd::step(shadow, now, &panes, &gates, &mut ports, dry, &rig) {
        Err(e) => fail(e),
        Ok(out) => {
            let mut text: String = out.printed.iter().map(|l| format!("{l}\n")).collect();
            for a in &out.alerts {
                text.push_str(&format!(
                    "alert {} {}: {}\n",
                    a.kind, a.fingerprint, a.detail
                ));
            }
            outcome(text, String::new(), 0)
        }
    }
}
