//! Where a schedule entry's IL record lives, and what it says (#12294).
//!
//! Why: `ctx-watch`, `ctx-cycle` and `il-archive` must read the same
//! `state.json` for one session, whatever the caller's cwd or tmux.
//! What: [`state_path_for`] (the entry's `state_path`, else
//! `<project>/.trusty-mpm/datg/[<name>/]state.json`), [`entry_dir`],
//! [`datg_env`], [`read_il`] and [`il_task_complete`].
//! Test: `il_state_paths_follow_the_entry_only`, `il_task_complete_matches_the_script`.

use std::path::{Path, PathBuf};

use super::{CtxWatchError, Warn, load_json};
use crate::il::json::Json;

/// A string field of an entry, `KeyError` when missing.
fn field<'a>(entry: &'a Json, key: &str) -> Result<&'a str, CtxWatchError> {
    match entry.get(key) {
        None => Err(CtxWatchError::key(key)),
        Some(Json::Str(s)) => Ok(s),
        Some(other) => Err(CtxWatchError::type_error(format!(
            "entry {key} is not a string: {}",
            other.dump()
        ))),
    }
}

/// `datg_dir(project, session)`: `datg/<session>/` once it holds a
/// `state.json`, else `datg/` (an attachments-only directory is not a state home).
fn datg_dir(project: &str, session: &str) -> PathBuf {
    let base = Path::new(project).join(".trusty-mpm").join("datg");
    let per = base.join(session);
    if per.join("state.json").is_file() {
        per
    } else {
        base
    }
}

/// `state_path_for(entry)`: the IL state file of one schedule entry. It
/// depends on the entry only, never on tmux, the environment or the cwd.
///
/// # Errors
/// `KeyError` (caught) for a missing `project` or `name`; `TypeError`
/// (fatal) for a field that is not a string.
pub fn state_path_for(entry: &Json) -> Result<PathBuf, CtxWatchError> {
    match entry.get("state_path") {
        Some(Json::Str(s)) if !s.is_empty() => return Ok(PathBuf::from(s)),
        Some(v) if v.truthy() => {
            return Err(CtxWatchError::type_error(format!(
                "state_path is not a string: {}",
                v.dump()
            )));
        }
        _ => {}
    }
    let project = field(entry, "project")?;
    let name = field(entry, "name")?;
    Ok(datg_dir(project, name).join("state.json"))
}

/// `entry_dir(entry)`: the directory holding the entry's `state.json`,
/// `log.jsonl` and `archive.jsonl`.
///
/// # Errors
/// As [`state_path_for`].
pub fn entry_dir(entry: &Json) -> Result<PathBuf, CtxWatchError> {
    let p = state_path_for(entry)?;
    Ok(p.parent().map(Path::to_path_buf).unwrap_or_default())
}

/// `datg_env(entry)`: `environ` plus `DATG_STATE_DIR=<entry_dir>`, so a
/// `datg.py` / `il-archive.py` child reads the entry's own state file.
///
/// # Errors
/// As [`state_path_for`].
pub fn datg_env(
    entry: &Json,
    environ: impl IntoIterator<Item = (String, String)>,
) -> Result<Vec<(String, String)>, CtxWatchError> {
    let dir = entry_dir(entry)?.to_string_lossy().into_owned();
    let mut env: Vec<(String, String)> = environ
        .into_iter()
        .filter(|(k, _)| k != "DATG_STATE_DIR")
        .collect();
    env.push(("DATG_STATE_DIR".into(), dir));
    Ok(env)
}

/// The entry's `state.json` as an object, or `None` (#12294: a file that
/// exists but is not a JSON object warns once; the script is silent).
fn state_doc(entry: &Json, warn: Warn<'_>) -> Result<Option<Json>, CtxWatchError> {
    let path = state_path_for(entry)?;
    Ok(match load_json(&path, false, warn) {
        Some(doc @ Json::Obj(_)) => Some(doc),
        // #12294: departure: a non-object state warns (the script is silent).
        Some(_) => {
            warn(&format!(
                "ctx-watch: warning: {} is not a JSON object; read as unreadable",
                path.display()
            ));
            None
        }
        None => None,
    })
}

/// `read_il(entry)`: the IL `session` record (`{}` when absent) and whether
/// `state.json` read as an object.
///
/// # Errors
/// As [`state_path_for`].
pub fn read_il(entry: &Json, warn: Warn<'_>) -> Result<(Json, bool), CtxWatchError> {
    let Some(st) = state_doc(entry, warn)? else {
        return Ok((Json::Obj(Vec::new()), false));
    };
    let sess = match st.get("session") {
        Some(s @ Json::Obj(_)) => s.clone(),
        _ => Json::Obj(Vec::new()),
    };
    Ok((sess, true))
}

/// `il_task_complete(entry)`: true when the IL shows nothing open — no
/// session task, owed item or running agent, and every task `done`. An
/// unreadable `state.json` is false (fail closed).
///
/// # Errors
/// As [`state_path_for`]; `TypeError` (fatal) for a `tasks` value the
/// script cannot iterate (a number).
pub fn il_task_complete(entry: &Json, warn: Warn<'_>) -> Result<bool, CtxWatchError> {
    let Some(st) = state_doc(entry, warn)? else {
        return Ok(false);
    };
    if let Some(ses @ Json::Obj(_)) = st.get("session")
        && ["task", "owed", "agents"]
            .iter()
            .any(|k| ses.get(k).is_some_and(Json::truthy))
    {
        return Ok(false);
    }
    match st.get("tasks") {
        Some(Json::Arr(tasks)) => Ok(tasks.iter().all(|t| {
            matches!(t, Json::Obj(_)) && t.get("status").and_then(Json::as_str) == Some("done")
        })),
        Some(v) if !v.truthy() => Ok(true),
        None => Ok(true),
        // A non-empty object or string iterates keys or characters: never a task object.
        Some(Json::Obj(_) | Json::Str(_)) => Ok(false),
        Some(other) => Err(CtxWatchError::type_error(format!(
            "tasks is not iterable: {}",
            other.dump()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quiet(_: &str) {}

    fn obj(text: &str) -> Json {
        Json::parse(text).expect("json")
    }

    #[test]
    fn il_state_paths_follow_the_entry_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let proj = dir.path().join("proj");
        let base = proj.join(".trusty-mpm").join("datg");
        std::fs::create_dir_all(base.join("tm-b")).expect("mkdir");
        std::fs::create_dir_all(base.join("tm-a")).expect("mkdir");
        std::fs::write(base.join("state.json"), r#"{"session": {"task": "A"}}"#).expect("w");
        std::fs::write(
            base.join("tm-b/state.json"),
            r#"{"session": {"task": "B"}}"#,
        )
        .expect("w");
        let p = proj.to_string_lossy();
        let a = obj(&format!(r#"{{"name": "tm-a", "project": "{p}"}}"#));
        let b = obj(&format!(r#"{{"name": "tm-b", "project": "{p}"}}"#));
        assert_eq!(read_il(&a, &quiet).expect("a").0.s("task"), "A");
        assert_eq!(read_il(&b, &quiet).expect("b").0.s("task"), "B");
        let env = datg_env(&b, [("DATG_STATE_DIR".to_owned(), "x".to_owned())]).expect("env");
        assert_eq!(
            env,
            vec![(
                "DATG_STATE_DIR".to_owned(),
                base.join("tm-b").to_string_lossy().into_owned()
            )]
        );
        let c = obj(r#"{"name": "tm-c", "project": "/p", "state_path": "/nowhere/s.json"}"#);
        assert_eq!(state_path_for(&c), Ok(PathBuf::from("/nowhere/s.json")));
        assert_eq!(read_il(&c, &quiet), Ok((Json::Obj(Vec::new()), false)));
        assert_eq!(
            state_path_for(&obj(r#"{"name": "x"}"#)),
            Err(CtxWatchError::key("project"))
        );
    }

    #[test]
    fn il_task_complete_matches_the_script() {
        let cases = [
            (r#"{"session": {}, "tasks": []}"#, true),
            (r#"{"session": {"task": "x"}, "tasks": []}"#, false),
            (r#"{"session": {"owed": [{"check": "c"}]}}"#, false),
            (r#"{"session": {"agents": ["a"]}}"#, false),
            (r#"{"session": {}, "tasks": [{"status": "open"}]}"#, false),
            (r#"{"session": {}, "tasks": [{"status": "done"}]}"#, true),
        ];
        for (doc, want) in cases {
            let dir = tempfile::tempdir().expect("tempdir");
            let d = dir.path().join(".trusty-mpm/datg");
            std::fs::create_dir_all(&d).expect("mkdir");
            std::fs::write(d.join("state.json"), doc).expect("w");
            let e = obj(&format!(
                r#"{{"name": "tm-x", "project": "{}"}}"#,
                dir.path().display()
            ));
            assert_eq!(il_task_complete(&e, &quiet), Ok(want), "{doc}");
            let none = obj(r#"{"name": "tm-x", "project": "/nonexistent-ctxwatch"}"#);
            assert_eq!(il_task_complete(&none, &quiet), Ok(false));
        }
    }
}
