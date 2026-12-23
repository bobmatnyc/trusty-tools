//! The tm project registry, read-only: `secrets_bridge.registered_projects` and friends (#12287).
//!
//! Why: the lifecycle resolves `<owner>/<project>` against the tm registry,
//! the set `tm project list` prints, and nothing else (W3f ports the rest of
//! `secrets_bridge.py`).
//! What: [`mpm_root`], `load_json` (`_load_json`: absent is `None`,
//! unreadable or malformed is an error; objects keep file order),
//! [`registered_projects`] (one row per record of
//! `project-registry/projects.json`, the path from `project-paths.json`,
//! dropped with a stderr note when the checkout's origin is another GitHub
//! repo) and [`record_config_dir`].
//! Test: `registered_projects_reads_paths_and_drops_a_foreign_origin`.

use super::LifecycleError;
use super::ghurl::{owner_repo, registry_char};
use super::pyos::join_all;
use crate::pyjson_load::{PyValue, loads};

/// `mpm_root(env)`: `$TRUSTY_MPM_ROOT` when set and non-empty, else `~/.trusty-mpm`.
pub fn mpm_root(env: &dyn Fn(&str) -> Option<String>) -> String {
    env("TRUSTY_MPM_ROOT")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| super::pyos::join(&env("HOME").unwrap_or_default(), ".trusty-mpm")) // path-literal: allow (#11821; #12287 Python parity)
}

fn bridge(path: &str) -> LifecycleError {
    LifecycleError::new(
        "BridgeError",
        format!("tm registry unreadable or malformed: {path}"),
    )
}

/// `_load_json(path)`: `None` for a missing file.
fn load_json(path: &str) -> Result<Option<PyValue>, LifecycleError> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(bridge(path)),
    };
    let text = String::from_utf8(bytes).map_err(|_| bridge(path))?;
    loads(&text).map(Some).map_err(|_| bridge(path))
}

/// `d.get(key)` on a JSON object (`None` for a non-object).
fn get<'a>(v: &'a PyValue, key: &str) -> Option<&'a PyValue> {
    match v {
        PyValue::Dict(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

fn as_str(v: Option<&PyValue>) -> Option<&str> {
    match v {
        Some(PyValue::Str(s)) => Some(s),
        _ => None,
    }
}

/// `checkout_origin(path)`: the GitHub `(owner, repo)` of the checkout's origin.
fn checkout_origin(path: &str) -> Option<(String, String)> {
    let r = super::ports::run(
        &["git", "-C", path, "config", "--get", "remote.origin.url"],
        None,
        10,
    )
    .ok()?;
    if r.code != 0 {
        return None;
    }
    owner_repo(crate::pystr::strip(&r.out), false, registry_char)
}

/// `origin_matches(path, owner, repo)`: false only for a known, different origin.
fn origin_matches(path: &str, owner: &str, repo: Option<&str>) -> bool {
    let Some((o, r)) = checkout_origin(path) else {
        return true;
    };
    o.to_lowercase() == owner.to_lowercase()
        && repo.is_none_or(|want| want.is_empty() || r.to_lowercase() == want.to_lowercase())
}

/// `registered_projects(root)`: `(rows, stderr notes)` in file order.
///
/// # Errors
/// `BridgeError` for a malformed registry file or one in the wrong shape.
pub fn registered_projects(root: &str) -> Result<(Vec<super::Row>, String), LifecycleError> {
    let store = load_json(&join_all(root, &["project-registry", "projects.json"]))?
        .filter(truthy)
        .unwrap_or(PyValue::Dict(Vec::new()));
    let rows = load_json(&join_all(root, &["project-paths.json"]))?
        .filter(truthy)
        .unwrap_or(PyValue::List(Vec::new()));
    let (PyValue::List(rows), PyValue::Dict(_)) = (&rows, &store) else {
        return Err(LifecycleError::new(
            "BridgeError",
            "tm registry is not in the expected shape",
        ));
    };
    let records: &[(String, PyValue)] = match get(&store, "projects") {
        Some(PyValue::Dict(m)) => m,
        _ => &[],
    };
    let claimed = |a: &str| records.iter().any(|(k, _)| k == a);
    let mut exact: Vec<(&str, &str)> = Vec::new();
    let mut folded: Vec<(&str, &str)> = Vec::new();
    for r in rows {
        if let (Some(a), Some(p)) = (as_str(get(r, "alias")), as_str(get(r, "path")))
            && p.starts_with('/')
        {
            if !exact.iter().any(|(x, _)| *x == a) {
                exact.push((a, p));
            }
            folded.push((a, p));
        }
    }
    let mut out = Vec::new();
    let mut notes = String::new();
    for (name, rec) in records {
        let url = as_str(get(rec, "repo_url")).unwrap_or("");
        let (owner, repo) =
            owner_repo(url, false, registry_char).map_or((None, None), |(o, r)| (Some(o), Some(r)));
        let mut path = exact
            .iter()
            .find(|(a, _)| a == name)
            .map(|(_, p)| (*p).to_owned());
        if path.is_none() {
            // #10763: fold case only on a row alias no other record claims exactly.
            path = folded
                .iter()
                .find(|(a, _)| a.to_lowercase() == name.to_lowercase() && !claimed(a))
                .map(|(_, p)| (*p).to_owned());
        }
        if let (Some(p), Some(o)) = (&path, &owner)
            && !origin_matches(p, o, repo.as_deref())
        {
            let r = repo.as_deref().unwrap_or("None");
            notes.push_str(&format!(
                "secrets_bridge: path for {name} dropped: git origin is not {o}/{r}\n"
            ));
            path = None;
        }
        out.push(super::Row {
            name: name.clone(),
            path,
            owner,
            repo,
        });
    }
    Ok((out, notes))
}

/// Python truthiness of a loaded JSON value (`x or default`).
fn truthy(v: &PyValue) -> bool {
    match v {
        PyValue::Null => false,
        PyValue::Bool(b) => *b,
        PyValue::Int(crate::pyjson_load::PyInt::Small(n)) => *n != 0,
        PyValue::Int(crate::pyjson_load::PyInt::Big(_)) => true,
        PyValue::Float(f) => *f != 0.0,
        PyValue::Str(s) => !s.is_empty(),
        PyValue::List(a) => !a.is_empty(),
        PyValue::Dict(o) => !o.is_empty(),
    }
}

/// `record(alias)["github"]["config_dir"]`: the gh config dir the alias's
/// registry record names, if any.
///
/// # Errors
/// `BridgeError` for a malformed registry file.
pub fn record_config_dir(root: &str, alias: &str) -> Result<Option<String>, LifecycleError> {
    let d = load_json(&join_all(root, &["project-registry", "projects.json"]))?;
    let rec = d
        .as_ref()
        .and_then(|d| get(d, "projects"))
        .and_then(|p| get(p, alias));
    Ok(as_str(
        rec.and_then(|r| get(r, "github"))
            .and_then(|g| get(g, "config_dir")),
    )
    .filter(|s| !s.is_empty())
    .map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_projects_reads_paths_and_drops_a_foreign_origin() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().to_string_lossy().into_owned();
        let git = t.path().join("g");
        std::fs::create_dir_all(t.path().join("project-registry")).unwrap();
        std::fs::create_dir_all(&git).unwrap();
        let ok = |a: &[&str]| {
            let s = std::process::Command::new("git")
                .arg("-C")
                .arg(&git)
                .args(a)
                .output()
                .unwrap();
            assert!(s.status.success());
        };
        ok(&["init", "-q"]);
        ok(&["remote", "add", "origin", "https://github.com/zz/other.git"]);
        let g = git.to_string_lossy();
        std::fs::write(
            t.path().join("project-registry/projects.json"),
            r#"{"projects": {"a": {"repo_url": "https://github.com/zz/a"}, "B": {"repo_url": "file:///x"}, "g": {"repo_url": "https://github.com/zz/g"}}}"#,
        )
        .unwrap();
        std::fs::write(
            t.path().join("project-paths.json"),
            format!(r#"[{{"alias": "a", "path": "/p/a"}}, {{"alias": "b", "path": "/p/b"}}, {{"alias": "g", "path": "{g}"}}, {{"alias": "a", "path": "rel"}}]"#),
        )
        .unwrap();
        let (rows, notes) = registered_projects(&root).unwrap();
        let got: Vec<(&str, Option<&str>, Option<&str>)> = rows
            .iter()
            .map(|r| (r.name.as_str(), r.path.as_deref(), r.owner.as_deref()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("a", Some("/p/a"), Some("zz")),
                ("B", Some("/p/b"), None),
                ("g", None, Some("zz"))
            ]
        );
        assert_eq!(
            notes,
            "secrets_bridge: path for g dropped: git origin is not zz/g\n"
        );
        std::fs::write(t.path().join("project-paths.json"), "{").unwrap();
        assert_eq!(registered_projects(&root).unwrap_err().kind, "BridgeError");
    }
}
