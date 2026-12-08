//! The lifecycle state file and ledger (#12287).
//!
//! Why: `tm project` has no archive verb, so the lifecycle keeps its own
//! state (`local/project-lifecycle.json`) and an append-only ledger
//! (`local/project-lifecycle.jsonl`); the Projects view hides what the state
//! marks.
//! What: [`load_state`], [`hidden_aliases`], `save_state` (temp file then
//! rename, `indent=2, sort_keys=True`) and `append_ledger` (one sorted-key
//! line). Departure: a state file whose `projects` is not an object, or
//! holds a non-object entry, is an error, where the script read it as empty
//! and the next save wrote over it (see the README).
//! Test: `load_state_refuses_a_malformed_projects_table`, `save_state_writes_mode_0600`,
//! `lifecycle_cases_match_the_goldens`.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;

use serde_json::{Map, Value};

use super::LifecycleError;
use super::pyos::dirname;
use crate::dashboard::canonical::{python_dumps, python_pretty};

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `load_state(path)`: `{"projects": {alias: entry}}`; a missing file is empty.
///
/// # Errors
/// An unreadable or malformed file. #12287: also a `projects` that is not an
/// object, or an entry that is not one (the script read those as empty).
pub fn load_state(path: &str) -> Result<Map<String, Value>, LifecycleError> {
    let text = match std::fs::read(path) {
        Ok(b) => String::from_utf8(b).map_err(|e| {
            LifecycleError::new(
                "UnicodeDecodeError",
                crate::pyjson_file::decode_error(e.as_bytes(), &e.utf8_error()),
            )
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(LifecycleError::os(&e, path)),
    };
    crate::pyjson_load::loads(&text)
        .map_err(|e| LifecycleError::new("JSONDecodeError", e.py_str()))?;
    let doc: Value = serde_json::from_str(&text)
        .map_err(|e| LifecycleError::new("JSONDecodeError", e.to_string()))?;
    let Value::Object(mut d) = doc else {
        return Err(LifecycleError::new(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", type_name(&doc)),
        ));
    };
    match d.remove("projects") {
        None => Ok(Map::new()),
        Some(Value::Object(p)) => {
            if let Some((alias, v)) = p.iter().find(|(_, v)| !v.is_object()) {
                return Err(LifecycleError::new(
                    "ValueError",
                    format!(
                        "{path}: projects.{alias} is a {}, not an object",
                        type_name(v)
                    ),
                ));
            }
            Ok(p)
        }
        Some(other) => Err(LifecycleError::new(
            "ValueError",
            format!("{path}: projects is a {}, not an object", type_name(&other)),
        )),
    }
}

/// `hidden_aliases(path)`: the aliases the state marks archived or decommissioned.
///
/// # Errors
/// As [`load_state`].
pub fn hidden_aliases(path: &str) -> Result<Vec<String>, LifecycleError> {
    Ok(load_state(path)?
        .into_iter()
        .filter(|(_, v)| entry_state(v).is_some_and(|s| super::HIDDEN.contains(&s)))
        .map(|(a, _)| a)
        .collect())
}

/// An entry's `state`, when it is a string.
pub(crate) fn entry_state(v: &Value) -> Option<&str> {
    v.get("state").and_then(Value::as_str)
}

/// Why: `_save_state(path, d)`; one rename, so a reader never sees half a file.
/// What: writes `{"projects": projects}` to a new mode-0600 temp file (as
/// `mkstemp`) in the same directory, then renames it over `path`.
/// Test: `save_state_writes_mode_0600`.
pub(crate) fn save_state(path: &str, projects: Map<String, Value>) -> Result<(), LifecycleError> {
    let dir = dirname(path);
    std::fs::create_dir_all(&dir).map_err(|e| LifecycleError::os(&e, &dir))?;
    let mut doc = Map::new();
    doc.insert("projects".into(), Value::Object(projects));
    let text = python_pretty(&Value::Object(doc));
    // mkstemp: a new file in the same directory, then one rename over the state.
    let mut n = 0u32;
    let (tmp, mut f) = loop {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let tmp = format!("{dir}/tmp{}{nanos:x}{n}.tmp", std::process::id());
        // #12287: mkstemp creates the temp file, and so the state file, 0600.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
        {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => n += 1,
            Err(e) => return Err(LifecycleError::os(&e, &tmp)),
        }
    };
    let wrote = f
        .write_all(text.as_bytes())
        .map_err(|e| LifecycleError::os(&e, &tmp));
    drop(f);
    if let Err(e) =
        wrote.and_then(|()| std::fs::rename(&tmp, path).map_err(|e| LifecycleError::os(&e, &tmp)))
    {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// `_append_ledger(path, entry)`: one `json.dumps(sort_keys=True)` line.
pub(crate) fn append_ledger(path: &str, entry: &Value) -> Result<(), LifecycleError> {
    let dir = dirname(path);
    std::fs::create_dir_all(&dir).map_err(|e| LifecycleError::os(&e, &dir))?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| LifecycleError::os(&e, path))?;
    f.write_all(format!("{}\n", python_dumps(entry, true)).as_bytes())
        .map_err(|e| LifecycleError::os(&e, path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn save_state_writes_mode_0600() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("d/s.json").to_string_lossy().into_owned();
        save_state(&p, Map::new()).unwrap();
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{mode:o}");
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "{\n  \"projects\": {}\n}"
        );
    }

    #[test]
    fn load_state_refuses_a_malformed_projects_table() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("s.json").to_string_lossy().into_owned();
        assert!(load_state(&p).unwrap().is_empty());
        std::fs::write(&p, "{}").unwrap();
        assert!(load_state(&p).unwrap().is_empty());
        std::fs::write(&p, r#"{"projects": []}"#).unwrap();
        assert_eq!(load_state(&p).unwrap_err().kind, "ValueError");
        std::fs::write(&p, r#"{"projects": {"a": 1}}"#).unwrap();
        assert_eq!(load_state(&p).unwrap_err().kind, "ValueError");
        std::fs::write(&p, "{").unwrap();
        assert_eq!(load_state(&p).unwrap_err().kind, "JSONDecodeError");
        std::fs::write(&p, "[]").unwrap();
        assert_eq!(load_state(&p).unwrap_err().kind, "AttributeError");
    }
}
