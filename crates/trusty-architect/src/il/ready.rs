//! `ready`: `datg_ready.op_ready` with Python's exit code, reasons and info (#12298).
//!
//! Why: a caller that replaces `datg.py ready` must print what the Python
//! prints, remediation hints included, and hand back the same `info` record.
//! The restart gate's [`crate::ledger::fresh::ready`] keeps its own shorter
//! wording, so this is a second rendering, not a second rule set.
//! What: [`op_ready`] loads `state.json` with Python's error text
//! (`crate::pyjson_file`), takes the failed rules from
//! [`crate::ledger::fresh::unmet`] and the freshness verdict from
//! [`super::freshness::fresh`], and words them as `datg_ready.py` does.
//! Test: `ready_golden_replays_against_the_port`, `ready_golden_records_its_source`.

use std::path::Path;

use serde_json::{Map, Value};

use super::freshness::fresh;
use super::json::Json;
use super::store::{Paths, shape_ok};
use crate::ledger::fresh::{Unmet, unmet};
use crate::pyjson_file::{LoadError, load};

/// `op_ready`'s `(code, reasons, info)`.
#[derive(Debug, Clone, PartialEq)]
pub struct Ready {
    /// 0 ready, 1 not ready, 2 missing or unreadable.
    pub code: i32,
    /// One line per failed rule; empty when ready.
    pub reasons: Vec<String>,
    /// `{"written_at": ..., "hold": ...}`, or `{}` on code 2.
    pub info: Json,
}

impl Ready {
    fn unreadable(reason: String) -> Self {
        Self {
            code: 2,
            reasons: vec![reason],
            info: Json::Obj(Vec::new()),
        }
    }
}

/// Why: `datg.py ready` is what `self-clear.sh` and the fleet read; a Rust
/// caller needs the same verdict in the same words (#12298).
/// What: `op_ready(project, since, max_age)` against the store at `paths`
/// (the caller resolves it, as `datg_store.paths(project)` does). `project`
/// is the text the task/next hint names. `now` is the clock `op_fresh` reads.
/// Ready (0) needs every rule of [`unmet`] met and a fresh write; 1 gives one
/// reason per failed rule; 2 means missing or unreadable, with an empty info.
/// Test: `ready_golden_replays_against_the_port`, `a_non_object_item_makes_op_ready_unreadable`.
pub fn op_ready(
    project: &Path,
    paths: &Paths,
    since: Option<&str>,
    max_age: Option<f64>,
    now: f64,
) -> Ready {
    if !paths.state.exists() {
        return Ready::unreadable("the Intent Ledger is missing; run datg.py init".to_owned());
    }
    let st = match load_state(&paths.state) {
        Ok(st) => st,
        Err(e) => return Ready::unreadable(format!("the Intent Ledger cannot be read ({e})")),
    };
    let shown = project.display().to_string();
    let rules = match to_serde(&st) {
        Value::Object(m) => unmet(&m),
        _ => unmet(&Map::new()), // never taken: `shape_ok` proved an object
    };
    // #12298: a non-object `goals`/`tasks` item is code 2; Python exits 1 with a traceback.
    let rules = match rules {
        Ok(rules) => rules,
        Err(e) => return Ready::unreadable(format!("the Intent Ledger cannot be read ({e})")),
    };
    let mut reasons: Vec<String> = rules.into_iter().map(|u| render(u, &shown)).collect();
    let (code, msg) = fresh(paths, since, max_age, now);
    if code == 2 {
        return Ready::unreadable(format!("the Intent Ledger cannot be read ({msg})"));
    }
    if code != 0 {
        reasons.push(format!(
            "the ledger was not written after the latest change ({msg})"
        ));
    }
    let empty = Json::Obj(Vec::new());
    let ses = st.get("session").unwrap_or(&empty);
    let info = Json::Obj(vec![
        (
            "written_at".to_owned(),
            ses.get("written_at").cloned().unwrap_or(Json::Null),
        ),
        (
            "hold".to_owned(),
            ses.get("hold")
                .filter(|h| h.truthy())
                .cloned()
                .unwrap_or_else(|| Json::Str(String::new())),
        ),
    ]);
    Ready {
        code: if reasons.is_empty() { 0 } else { 1 },
        reasons,
        info,
    }
}

/// `datg_store.load_state` with Python's `str(e)` in the message.
fn load_state(path: &Path) -> Result<Json, String> {
    let st = load(path).map_err(|e| match e {
        LoadError::NotFound(_) => "state.json missing; run init".to_owned(),
        LoadError::Other(t) => format!("state.json malformed ({t}); refusing to write"),
    })?;
    if shape_ok(&st) {
        Ok(st)
    } else {
        Err("state.json malformed (bad shape); refusing to write".to_owned())
    }
}

/// One failed rule in `datg_ready.py`'s words.
fn render(u: Unmet, project: &str) -> String {
    let (key, what) = match u {
        Unmet::Task => ("task", "what is being worked on"),
        Unmet::Next => ("next", "the next step"),
        Unmet::Work => {
            return "no open goal or task item: there is no saved work to resume".to_owned();
        }
        Unmet::Owed => {
            return "what is owed is not recorded; set it with datg.py session set \
                    --owe CHECK=EXPECT@REF or --owe none"
                .to_owned();
        }
        Unmet::Crons => {
            return "the scheduled jobs are not recorded; set them with datg.py session set \
                    --cron ... or --cron none"
                .to_owned();
        }
    };
    format!(
        "no {key} recorded ({what}). Set the current task and next step: run \
         python3 scripts/datg.py --project {project} session set --task \"...\" --next \"...\""
    )
}

/// The same value as a `serde_json::Value`, for [`unmet`].
fn to_serde(j: &Json) -> Value {
    match j {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Bool(*b),
        Json::Int(n) => Value::from(*n),
        // #12298: serde holds no `1e400`; its text ("inf", as Python's str()) stays truthy.
        Json::Float(f) if f.is_infinite() => Value::String(f.to_string()),
        Json::Float(f) => serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number),
        Json::Str(s) => Value::String(s.clone()),
        Json::Arr(a) => Value::Array(a.iter().map(to_serde).collect()),
        Json::Obj(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), to_serde(v))).collect()),
    }
}
