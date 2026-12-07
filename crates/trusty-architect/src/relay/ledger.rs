//! `relay_supersession.ledger_items`: the ledger items the supersession check reads, and each damaged record (#12298).
//!
//! Why: an owner cite whose ruling the owner has since superseded must not
//! pass, and the supersession links live in the Intent Ledgers; a ledger the
//! check cannot read must be reported, never taken as "no link".
//! What: [`ledger_items`] reads the schedule (`IL_SCHEDULE`, default
//! `<checkout>/local/il-schedule.json`) once to report it as damage when it
//! cannot be read or decoded, lists the ledgers with the `dashboard_il`
//! port's [`discover`] (the Architect IL, `ARCHITECT_IL`, default
//! `<checkout>/local/il`, then each schedule session), and reads every
//! `state.json` and the `archive.jsonl` beside it. A missing file holds no
//! link and is not damage; any other read error, a body that is not UTF-8
//! JSON, a `state.json` that is not an object with an `items` list, and an
//! archive line that is not a JSON object are each one [`Damage`].
//! Known gap: a relative `IL_SCHEDULE` or `ARCHITECT_IL` resolves against
//! the process working directory, not [`Context::cwd`].
//! Test: `relay_supersession_golden_replays_against_the_port`.

use crate::dashboard::views::il::{IlInputs, architect_session, discover};
use crate::lifecycle::pyos::{dirname, join, join_all};
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::{dumps, get, type_name};
use crate::spec_drift::py::decode_error;
use crate::writers::errno_text;

use super::Context;

/// One ledger item: a JSON object from a `state.json` `items` list or an archive line's `item`.
#[derive(Debug, Clone, PartialEq)]
pub struct Item(pub(crate) PyValue);

impl Item {
    /// `json.dumps(item, ensure_ascii=False)`.
    pub fn json(&self) -> String {
        dumps(&self.0, None, false)
    }
}

/// One damaged record: `{path, reason, raw}`; `raw` is `None` when the file could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Damage {
    /// The file, or `<archive>:<line number>` for an archive line.
    pub path: String,
    /// Why it is damaged, as the script words it.
    pub reason: String,
    /// The record's bytes, when they were read.
    pub raw: Option<Vec<u8>>,
}

/// `json.loads(raw.decode("utf-8"))`; `Err` is `str()` of the `ValueError`.
fn decode(raw: &[u8]) -> Result<PyValue, String> {
    let text = std::str::from_utf8(raw)
        .map_err(|e| decode_error(raw, &e).msg)?;
    loads(text).map_err(|e| e.py_str())
}

/// `_read(path, damage)`: the bytes; `None` when missing, or unreadable (recorded).
fn read(path: &str, damage: &mut Vec<Damage>) -> Option<Vec<u8>> {
    match std::fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            damage.push(Damage {
                path: path.to_owned(),
                reason: format!("cannot be read ({})", errno_text(&e, path)),
                raw: None,
            });
            None
        }
    }
}

/// The tail of an unreadable schedule's damage reason.
const SCHED_UNREAD: &str = "so its sessions' ledgers were not read";

/// `_ledger_paths(damage)`: the `state.json` path of every ledger `discover` lists.
fn ledger_paths(ctx: &Context<'_>, damage: &mut Vec<Damage>) -> Vec<String> {
    let root = ctx.checkout.to_string_lossy().into_owned();
    let home_sched = join_all(&root, &["local", "il-schedule.json"]);
    let sched = ctx.var("IL_SCHEDULE").map_or(home_sched, str::to_owned);
    let problem = match std::fs::read(&sched) {
        Ok(bytes) => decode(&bytes).err(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(errno_text(&e, &sched)),
    };
    if let Some(e) = problem {
        damage.push(Damage {
            path: sched.clone(),
            reason: format!("cannot be read ({e}), {SCHED_UNREAD}"),
            raw: None,
        });
    }
    let home_il = join_all(&root, &["local", "il"]);
    let arch = ctx.var("ARCHITECT_IL").map_or(home_il, str::to_owned);
    let inputs = IlInputs {
        schedule: sched,
        architect_il: Some(arch),
        architect_session: architect_session(&|k: &str| ctx.var(k).map(str::to_owned)),
        ..IlInputs::default()
    };
    let ledgers = discover(&inputs);
    ledgers.into_iter().map(|m| m.state_path).collect()
}

/// The `items` of one `state.json`; `Err` is the reason it is corrupt.
fn state_items(raw: &[u8]) -> Result<Vec<Item>, String> {
    let doc = decode(raw)?;
    if !matches!(doc, PyValue::Dict(_)) {
        let kind = type_name(&doc);
        return Err(format!("'{kind}' object has no attribute 'get'"));
    }
    let Some(PyValue::List(list)) = get(&doc, "items") else {
        return Err("no items list".to_owned());
    };
    let dicts = list.iter().filter(|i| matches!(i, PyValue::Dict(_)));
    Ok(dicts.cloned().map(Item).collect())
}

/// `bytes.splitlines()`: split on `\n`, `\r` and `\r\n`; no empty last line.
fn split_lines(b: &[u8]) -> Vec<&[u8]> {
    let (mut out, mut start, mut i) = (Vec::new(), 0, 0);
    while i < b.len() {
        match b[i] {
            b'\n' => {
                out.push(&b[start..i]);
                i += 1;
                start = i;
            }
            b'\r' => {
                out.push(&b[start..i]);
                i += if b.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
                start = i;
            }
            _ => i += 1,
        }
    }
    if start < b.len() {
        out.push(&b[start..]);
    }
    out
}

/// Why: the supersession check needs every ledger item, open and archived,
/// and must know which records it could not read (#12298).
/// What: `ledger_items()`: (items, damage) as the module doc describes, in
/// the script's order: per ledger, its `state.json`, then its archive lines.
/// Test: `relay_supersession_golden_replays_against_the_port`.
pub fn ledger_items(ctx: &Context<'_>) -> (Vec<Item>, Vec<Damage>) {
    let (mut items, mut damage) = (Vec::new(), Vec::new());
    for sp in ledger_paths(ctx, &mut damage) {
        if let Some(raw) = read(&sp, &mut damage) {
            match state_items(&raw) {
                Ok(got) => items.extend(got),
                Err(e) => damage.push(Damage {
                    path: sp.clone(),
                    reason: format!("is corrupt ({e})"),
                    raw: Some(raw),
                }),
            }
        }
        let ap = join(&dirname(&sp), "archive.jsonl");
        let archive = read(&ap, &mut damage).unwrap_or_default();
        for (n, line) in split_lines(&archive).into_iter().enumerate() {
            match decode(line) {
                Ok(rec @ PyValue::Dict(_)) => {
                    if let Some(item @ PyValue::Dict(_)) = get(&rec, "item") {
                        items.push(Item(item.clone()));
                    }
                }
                _ => damage.push(Damage {
                    path: format!("{ap}:{}", n + 1),
                    reason: "is a corrupt archive line".to_owned(),
                    raw: Some(line.to_vec()),
                }),
            }
        }
    }
    (items, damage)
}
