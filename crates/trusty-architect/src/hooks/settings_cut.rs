//! Remove the Architect's `turn_record.py` Stop hook once the router runs it (#12599).
//!
//! Why: AC1 of #12599: the Architect's `.claude/settings.json` names only
//! `trusty-architect-hooks`. The router's `turn-record-stop` rule now writes
//! the per-turn record, so a kept Python entry would record each turn twice
//! and keep the settings off AC1.
//! What: [`cut`] removes every Stop hook whose command runs [`PYTHON_HOOK`],
//! then any Stop entry left with no hooks. Every other key keeps its value
//! and its place. It refuses rather than guess: text that is not a JSON
//! object, a `hooks`, `Stop`, entry or entry `hooks` of another shape, or a
//! Python hook with no bare [`ROUTER`] Stop hook to take over, is an error,
//! and nothing is written. [`apply`] runs it on `<root>/.claude/settings.json`
//! for `init`; an unreadable file is an error, never a skip.
//! Test: `settings_cut_tests.rs`.

use std::path::Path;

use crate::hooks::cli::HOOKS;
use crate::il::Json;

/// The Python Stop hook the router replaces.
pub const PYTHON_HOOK: &str = "scripts/turn_record.py";
/// The router binary a bare Stop hook runs.
pub const ROUTER: &str = "trusty-architect-hooks";
/// The settings file, relative to the Architect checkout.
pub const SETTINGS: &str = ".claude/settings.json";

/// Why the settings were not changed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CutError {
    /// The file exists but cannot be read (permissions, not UTF-8).
    #[error("cannot read: {0}")]
    Read(String),
    /// The text is not JSON.
    #[error("not JSON: {0}")]
    Json(String),
    /// A value the cut walks has another shape.
    #[error("{at} is {found}, not {want}")]
    Shape {
        /// Where, as a key path.
        at: String,
        /// The JSON type found.
        found: &'static str,
        /// The JSON type needed.
        want: &'static str,
    },
    /// The Python hook is there, and no router Stop hook would replace it.
    #[error(
        "hooks.Stop runs scripts/turn_record.py and no bare trusty-architect-hooks Stop hook \
         would take the turn record over; add the router Stop hook first"
    )]
    NoRouter,
    /// The new text could not be written.
    #[error("cannot write: {0}")]
    Write(String),
}

/// The JSON type name of `v`.
fn kind(v: &Json) -> &'static str {
    match v {
        Json::Null => "null",
        Json::Bool(_) => "a boolean",
        Json::Int(_) | Json::Float(_) => "a number",
        Json::Str(_) => "a string",
        Json::Arr(_) => "an array",
        Json::Obj(_) => "an object",
    }
}

fn shape(at: String, v: &Json, want: &'static str) -> CutError {
    CutError::Shape {
        at,
        found: kind(v),
        want,
    }
}

/// The `command` strings of one Stop entry; the entry must be an object
/// whose `hooks` is an array of objects.
fn commands(entry: &Json, at: &str) -> Result<Vec<Option<String>>, CutError> {
    if !matches!(entry, Json::Obj(_)) {
        return Err(shape(at.to_owned(), entry, "an object"));
    }
    let Some(hooks) = entry.get("hooks") else {
        return Ok(Vec::new());
    };
    let Json::Arr(hooks) = hooks else {
        return Err(shape(format!("{at}.hooks"), hooks, "an array"));
    };
    let mut out = Vec::with_capacity(hooks.len());
    for (j, h) in hooks.iter().enumerate() {
        if !matches!(h, Json::Obj(_)) {
            return Err(shape(format!("{at}.hooks[{j}]"), h, "an object"));
        }
        out.push(h.get("command").and_then(Json::as_str).map(str::to_owned));
    }
    Ok(out)
}

/// Whether `command` runs the router with no verb (the routed Stop entry).
fn is_router(command: &str) -> bool {
    command.contains(ROUTER)
        && !HOOKS
            .iter()
            .any(|v| command.contains(&format!("{ROUTER} {v}")))
}

/// Why: AC1 of #12599 (module doc).
/// What: `Ok(None)` when there is nothing to cut (empty text, no `hooks`, no
/// `Stop`, no Python hook); else the new text (`indent=2`, as `init` writes
/// it, ending in a newline) and how many hooks were removed.
/// Test: `the_python_turn_record_hook_is_cut_and_the_router_kept`,
/// `nothing_to_cut_is_none`, `bad_shapes_refuse_and_name_the_place`,
/// `no_router_stop_hook_refuses_the_cut`.
///
/// # Errors
/// [`CutError::Json`], [`CutError::Shape`] or [`CutError::NoRouter`].
pub fn cut(text: &str) -> Result<Option<(String, usize)>, CutError> {
    let raw = crate::pystr::strip(text);
    if raw.is_empty() {
        return Ok(None);
    }
    let mut doc = Json::parse(raw).map_err(CutError::Json)?;
    if !matches!(doc, Json::Obj(_)) {
        return Err(shape("the settings".to_owned(), &doc, "an object"));
    }
    let Some(hooks) = doc.get("hooks") else {
        return Ok(None);
    };
    if !matches!(hooks, Json::Obj(_)) {
        return Err(shape("hooks".to_owned(), hooks, "an object"));
    }
    let Some(stop) = hooks.get("Stop") else {
        return Ok(None);
    };
    let Json::Arr(entries) = stop else {
        return Err(shape("hooks.Stop".to_owned(), stop, "an array"));
    };
    let mut all = Vec::with_capacity(entries.len());
    for (i, e) in entries.iter().enumerate() {
        all.push(commands(e, &format!("hooks.Stop[{i}]"))?);
    }
    let python = |c: &Option<String>| c.as_deref().is_some_and(|c| c.contains(PYTHON_HOOK));
    let removed: usize = all.iter().flatten().filter(|c| python(*c)).count();
    if removed == 0 {
        return Ok(None);
    }
    if !all.iter().flatten().flatten().any(|c| is_router(c)) {
        return Err(CutError::NoRouter);
    }
    let mut kept = Vec::with_capacity(entries.len());
    for (mut entry, cmds) in entries.clone().into_iter().zip(&all) {
        if !cmds.iter().any(python) {
            kept.push(entry);
            continue;
        }
        if let Some(Json::Arr(hs)) = entry.get_mut("hooks") {
            let mut keep = cmds.iter().map(|c| !python(c));
            hs.retain(|_| keep.next().unwrap_or(true));
            if hs.is_empty() {
                continue;
            }
        }
        kept.push(entry);
    }
    if let Some(h) = doc.get_mut("hooks") {
        h.set("Stop", Json::Arr(kept));
    }
    Ok(Some((format!("{}\n", doc.dump_indent(2)), removed)))
}

/// Why: `init` is the step that re-runs on an existing Architect, so it
/// carries the cut to installs made before the router took the record.
/// What: [`cut`] on `<root>/.claude/settings.json`; a missing file is
/// `Ok(None)`. A change is written to a sibling `.tmp` and renamed over the
/// file. Returns how many hooks were removed.
/// Test: `apply_rewrites_the_file_and_refuses_an_unreadable_one`.
///
/// # Errors
/// [`CutError::Read`], [`CutError::Write`], or [`cut`]'s errors; the file
/// is unchanged on every error.
pub fn apply(root: &Path) -> Result<Option<usize>, CutError> {
    let path = root.join(SETTINGS);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(CutError::Read(e.to_string())),
    };
    let Some((new, removed)) = cut(&text)? else {
        return Ok(None);
    };
    let tmp = root.join(format!("{SETTINGS}.tmp"));
    std::fs::write(&tmp, new)
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| CutError::Write(e.to_string()))?;
    Ok(Some(removed))
}

#[cfg(test)]
#[path = "settings_cut_tests.rs"]
mod tests;
