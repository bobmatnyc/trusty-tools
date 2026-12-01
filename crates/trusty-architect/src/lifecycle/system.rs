//! The real-world [`Ports`]: git, gh, tmux, tm, trusty-search and trusty-memory (#12287).
//!
//! Why: `project_lifecycle_ports.Ports`, the one object every outside call
//! goes through. No method prints a token: gh runs with `GH_TOKEN` and
//! `GITHUB_TOKEN` removed and an explicit `GH_CONFIG_DIR`. No force flag
//! exists anywhere here.
//! What: [`SystemPorts`] built from the process environment and the rig's
//! `gh_config_dirs` (the script's hard-coded `GH_DIRS`; #12277 moved those
//! names out of the program). Departures, each a silent failure the script
//! had (see the README): a tmux error other than "no server" or a missing
//! tmux is an `Err` (the plan refuses), as is an unreadable pin file or
//! palaces directory; a `tm sessions` list that is not a list of objects is
//! the `sessions-unreadable` refusal, not a crash.
//! Test: `system_ports_read_pins_and_palaces`, `tmux_no_server_is_no_panes`,
//! `tm_sessions_reply_refuses_a_bad_reply`.

use std::collections::BTreeMap;

use super::ports::{Index, Ports, Ran, Row, run};
use super::pyos::{cut, join, join_all, last_line, realpath};
use super::{LifecycleError, registry};
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pystr::{is_space, splitlines, strip};

/// The production ports.
#[derive(Debug, Clone)]
pub struct SystemPorts {
    /// tm's root (`TRUSTY_MPM_ROOT`, else `~/.trusty-mpm`).
    pub mpm_root: String,
    /// The trusty-search binary.
    pub search_bin: String,
    /// The trusty-memory binary.
    pub memory_bin: String,
    /// trusty-memory's palaces directory.
    pub palaces_dir: String,
    /// `~`.
    pub home: String,
    /// Owner (lower-cased) to gh config dir: the rig's `gh_config_dirs`.
    pub gh_dirs: BTreeMap<String, String>,
    /// The environment children start from.
    pub environ: Vec<(String, String)>,
}

impl SystemPorts {
    /// Ports for `environ` with the rig's owner-to-gh-dir table.
    pub fn new(environ: Vec<(String, String)>, gh_dirs: BTreeMap<String, String>) -> Self {
        let env = |k: &str| environ.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let home = env("HOME").unwrap_or_default();
        let palaces_dir = if cfg!(target_os = "macos") {
            join_all(
                &home,
                &["Library", "Application Support", "trusty-memory", "palaces"],
            )
        } else {
            join_all(&home, &[".local", "share", "trusty-memory", "palaces"])
        };
        Self {
            mpm_root: registry::mpm_root(&env),
            search_bin: "trusty-search".into(),
            memory_bin: "trusty-memory".into(),
            palaces_dir,
            home,
            gh_dirs,
            environ,
        }
    }

    fn env_without(&self, drop: &[&str]) -> Vec<(String, String)> {
        self.environ
            .iter()
            .filter(|(k, _)| !drop.contains(&k.as_str()))
            .cloned()
            .collect()
    }

    fn gh_env(&self, cfg: Option<&str>) -> Vec<(String, String)> {
        let mut env = self.env_without(&["GH_TOKEN", "GITHUB_TOKEN"]);
        if let Some(c) = cfg.filter(|c| !c.is_empty()) {
            env.retain(|(k, _)| k != "GH_CONFIG_DIR");
            env.push(("GH_CONFIG_DIR".into(), c.to_owned()));
        }
        env
    }
}

/// `json.loads(out[out.index("{"):])`, with the exception's class and text.
fn json_tail(out: &str) -> Result<PyValue, (String, String)> {
    let Some(at) = out.find('{') else {
        return Err(("ValueError".into(), "substring not found".into()));
    };
    loads(&out[at..]).map_err(|e| ("JSONDecodeError".into(), e.py_str()))
}

fn get<'a>(v: &'a PyValue, key: &str) -> Option<&'a PyValue> {
    match v {
        PyValue::Dict(p) => p.iter().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

fn items(v: Option<&PyValue>) -> &[PyValue] {
    match v {
        Some(PyValue::List(l)) => l,
        _ => &[],
    }
}

fn text(v: Option<&PyValue>) -> Option<&str> {
    match v {
        Some(PyValue::Str(s)) if !s.is_empty() => Some(s),
        _ => None,
    }
}

/// `re.search(r"^palace:\s*([^\s#]+)", text, re.M)`, quotes stripped.
fn pin_of(text: &str) -> Option<String> {
    let starts = std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1));
    for at in starts {
        let Some(rest) = text[at..].strip_prefix("palace:") else {
            continue;
        };
        let rest = rest.trim_start_matches(is_space);
        let name: String = rest
            .chars()
            .take_while(|c| !is_space(*c) && *c != '#')
            .collect();
        if !name.is_empty() {
            return Some(name.trim_matches(|c| c == '\'' || c == '"').to_owned());
        }
    }
    None
}

/// `tmux list-panes` failing because no server runs means no panes.
fn no_tmux_server(r: &Ran) -> bool {
    r.code == 127 || r.err.contains("no server running") || r.err.contains("error connecting to")
}

impl Ports for SystemPorts {
    fn registered(&self) -> Result<Vec<Row>, LifecycleError> {
        let (rows, notes) = registry::registered_projects(&self.mpm_root)?;
        eprint!("{notes}");
        Ok(rows)
    }

    fn record_config_dir(&self, alias: &str) -> Result<Option<String>, LifecycleError> {
        registry::record_config_dir(&self.mpm_root, alias)
    }

    fn tmux_paths(&self) -> Result<Vec<String>, String> {
        let r = run(
            &["tmux", "list-panes", "-a", "-F", "#{pane_current_path}"],
            None,
            5,
        )
        .map_err(|e| format!("tmux list-panes failed: {e}"))?;
        if r.code == 0 {
            return Ok(r
                .out
                .lines()
                .filter(|p| !p.is_empty())
                .map(str::to_owned)
                .collect());
        }
        // #12287: the script read every tmux failure as "no panes"; only a
        // missing tmux or no server is that, anything else refuses.
        if no_tmux_server(&r) {
            return Ok(Vec::new());
        }
        Err(format!(
            "tmux list-panes failed: {}",
            last_line(&r.err, r.code)
        ))
    }

    fn tm_sessions(&self) -> Result<Vec<serde_json::Value>, String> {
        let r = run(&["tm", "sessions", "ls", "--json"], None, 20)
            .map_err(|e| format!("tm sessions ls failed: {e}"))?;
        // #12287: the reply parser is a pure function so a test can feed it.
        tm_sessions_reply(&r)
    }

    fn git(&self, root: &str, args: &[&str]) -> Result<Ran, LifecycleError> {
        let cmd: Vec<&str> = ["git", "-C", root]
            .into_iter()
            .chain(args.iter().copied())
            .collect();
        run(&cmd, None, 120)
    }

    fn git_net(&self, root: &str, args: &[&str], cfg: Option<&str>) -> Result<Ran, LifecycleError> {
        let pre = [
            "-c",
            "credential.helper=",
            "-c",
            "credential.helper=!gh auth git-credential",
        ];
        let cmd: Vec<&str> = ["git", "-C", root]
            .into_iter()
            .chain(pre)
            .chain(args.iter().copied())
            .collect();
        run(&cmd, Some(&self.gh_env(cfg)), 300)
    }

    fn gh_config_dir(&self, owner: Option<&str>, record_dir: Option<&str>) -> Option<String> {
        if let Some(d) = record_dir.filter(|d| !d.is_empty()) {
            return Some(d.to_owned());
        }
        let rel = self.gh_dirs.get(&owner.unwrap_or("").to_lowercase())?;
        let home = (!self.home.is_empty()).then_some(self.home.as_str());
        Some(join(
            &self.home,
            &crate::architect_config::expand_home(rel, home),
        ))
    }

    fn gh_reach(&self, label: &str, cfg: &str) -> Result<(bool, String), LifecycleError> {
        let r = run(
            &["gh", "repo", "view", label, "--json", "name"],
            Some(&self.gh_env(Some(cfg))),
            30,
        )?;
        Ok(if r.code == 0 {
            (true, String::new())
        } else {
            (false, cut(&last_line(&r.err, r.code), 200))
        })
    }

    fn search_indexes(&self) -> Result<Vec<Index>, String> {
        let env = self.env_without(&["TRUSTY_INDEX"]);
        let r = run(&[&self.search_bin, "list", "--json"], Some(&env), 30)
            .map_err(|e| e.to_string())?;
        if r.code != 0 {
            return Err(format!(
                "trusty-search list failed: {}",
                last_line(&r.err, r.code)
            ));
        }
        let d = json_tail(&r.out).map_err(|(_, m)| m)?;
        let mut found = Vec::new();
        for p in items(get(&d, "parked")) {
            if let Some(root) = text(get(p, "root_path")) {
                let id = match get(p, "id") {
                    Some(PyValue::Str(s)) => s.clone(),
                    Some(_) => return Err("trusty-search list: a parked id is not text".into()),
                    None => return Err("'id'".into()),
                };
                found.push(Index {
                    id,
                    roots: vec![root.to_owned()],
                });
            }
        }
        for i in items(get(&d, "indexes")) {
            let PyValue::Str(i) = i else {
                return Err("trusty-search list: an index id is not text".into());
            };
            let r = run(
                &[&self.search_bin, "status", "--json", "-i", i],
                Some(&env),
                30,
            )
            .map_err(|e| e.to_string())?;
            if r.code != 0 {
                return Err(format!("trusty-search status -i {i} failed"));
            }
            let s = json_tail(&r.out).map_err(|(_, m)| m)?;
            let roots: Vec<String> = match get(&s, "roots") {
                Some(PyValue::List(l)) if !l.is_empty() => l
                    .iter()
                    .filter_map(|v| text(Some(v)).map(str::to_owned))
                    .collect(),
                _ => text(get(&s, "root_path"))
                    .map(str::to_owned)
                    .into_iter()
                    .collect(),
            };
            found.push(Index {
                id: i.clone(),
                roots,
            });
        }
        Ok(found)
    }

    fn search_remove(&self, index_id: &str) -> Result<(bool, String), LifecycleError> {
        let env = self.env_without(&["TRUSTY_INDEX"]);
        let r = run(
            &[&self.search_bin, "index", "remove", "-i", index_id, "--yes"],
            Some(&env),
            120,
        )?;
        Ok(if r.code == 0 {
            (true, String::new())
        } else {
            (false, cut(&last_line(&r.err, r.code), 200))
        })
    }

    fn pinned_palace(&self, root: &str) -> Result<Option<String>, String> {
        let path = join_all(root, &[".trusty-tools", "trusty-memory.yaml"]);
        match crate::writers::read_text(std::path::Path::new(&path)) {
            Ok(t) => Ok(pin_of(&t)),
            Err(crate::writers::ReadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                Ok(None)
            }
            // #12287: the script read an unreadable pin file as "no pin".
            Err(e) => Err(format!("{path}: {e}")),
        }
    }

    fn palace_dirs(&self) -> Result<Vec<String>, String> {
        let rd = match std::fs::read_dir(&self.palaces_dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            // #12287: the script read an unreadable palaces dir as "no palaces".
            Err(e) => return Err(crate::writers::errno_text(&e, &self.palaces_dir)),
        };
        let mut out = Vec::new();
        for e in rd {
            let e = e.map_err(|e| crate::writers::errno_text(&e, &self.palaces_dir))?;
            let n = e.file_name().to_string_lossy().into_owned();
            if std::path::Path::new(&join_all(&self.palaces_dir, &[&n, "palace.json"])).is_file() {
                out.push(n);
            }
        }
        out.sort();
        Ok(out)
    }

    fn palace_data_dir(&self, name: &str) -> Option<String> {
        let d = join(&self.palaces_dir, name);
        let t = crate::writers::read_text(std::path::Path::new(&join(&d, "palace.json"))).ok()?;
        let doc = loads(&t).ok()?;
        let declared = text(get(&doc, "data_dir"))?;
        (realpath(declared) == realpath(&d)).then_some(d)
    }

    fn palace_vectors(&self, name: &str) -> Option<i64> {
        let r = run(
            &[&self.memory_bin, "monitor", "palaces", name, "--json"],
            None,
            30,
        )
        .ok()?;
        if r.code != 0 {
            return None;
        }
        match get(&json_tail(&r.out).ok()?, "vectors")? {
            PyValue::Int(PyInt::Small(n)) => Some(*n),
            PyValue::Bool(b) => Some(i64::from(*b)),
            PyValue::Float(f) if f.is_finite() => Some(f.trunc() as i64),
            PyValue::Str(s) => strip(s).parse().ok(),
            _ => None,
        }
    }

    fn memory_version(&self) -> Option<String> {
        let r = run(&[&self.memory_bin, "--version"], None, 10).ok()?;
        (r.code == 0).then(|| strip(&r.out).to_owned())
    }

    fn palace_compact_measure(&self, name: &str) -> (bool, String) {
        let r = match run(
            &[&self.memory_bin, "palace", "compact", name, "--dry-run"],
            None,
            120,
        ) {
            Ok(r) => r,
            Err(e) => return (false, cut(&e.to_string(), 240)),
        };
        let src = if r.out.is_empty() { &r.err } else { &r.out };
        let lines: Vec<&str> = splitlines(src)
            .into_iter()
            .filter(|x| !strip(x).is_empty() && !x.contains("Update available"))
            .take(3)
            .collect();
        (r.code == 0, cut(&lines.join("; "), 240))
    }

    fn now(&self) -> f64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64())
    }
}

/// Why: departure 6 of #12287, a bad `tm sessions ls --json` reply must
/// refuse, not crash or read as "no sessions".
/// What: a nonzero exit, text with no JSON object, unparsable JSON, a
/// non-object document, or a `sessions` value that is not a list of objects
/// is an `Err`; a missing or null `sessions` is no sessions.
/// Test: `tm_sessions_reply_refuses_a_bad_reply`.
fn tm_sessions_reply(r: &Ran) -> Result<Vec<serde_json::Value>, String> {
    if r.code != 0 {
        return Err(format!(
            "tm sessions ls failed: {}",
            last_line(&r.err, r.code)
        ));
    }
    let unreadable = |kind: &str| format!("tm sessions ls: unreadable JSON ({kind})");
    let at = r.out.find('{').ok_or_else(|| unreadable("ValueError"))?;
    loads(&r.out[at..]).map_err(|_| unreadable("JSONDecodeError"))?;
    let doc: serde_json::Value =
        serde_json::from_str(&r.out[at..]).map_err(|_| unreadable("JSONDecodeError"))?;
    let Some(obj) = doc.as_object() else {
        return Err(unreadable("AttributeError"));
    };
    match obj.get("sessions") {
        None | Some(serde_json::Value::Null) => Ok(Vec::new()),
        // #12287: a sessions value that is not a list of objects refuses.
        Some(serde_json::Value::Array(a)) if a.iter().all(serde_json::Value::is_object) => {
            Ok(a.clone())
        }
        Some(_) => Err(unreadable("AttributeError")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tm_sessions_reply_refuses_a_bad_reply() {
        let reply = |code: i32, out: &str| Ran {
            code,
            out: out.into(),
            err: "boom\n".into(),
        };
        let bad = "tm sessions ls: unreadable JSON (AttributeError)";
        assert_eq!(
            tm_sessions_reply(&reply(0, r#"{"sessions": {}}"#)),
            Err(bad.into())
        );
        assert_eq!(
            tm_sessions_reply(&reply(0, r#"{"sessions": [1]}"#)),
            Err(bad.into())
        );
        assert_eq!(
            tm_sessions_reply(&reply(0, r#"{"sessions": [{"a": 1}, "x"]}"#)),
            Err(bad.into())
        );
        assert!(
            tm_sessions_reply(&reply(1, ""))
                .unwrap_err()
                .starts_with("tm sessions ls failed: ")
        );
        assert_eq!(
            tm_sessions_reply(&reply(0, "no json")),
            Err("tm sessions ls: unreadable JSON (ValueError)".into())
        );
        assert_eq!(
            tm_sessions_reply(&reply(0, r#"{"sessions": [{"a": 1}]}"#)),
            Ok(vec![serde_json::json!({"a": 1})])
        );
    }

    #[test]
    fn system_ports_read_pins_and_palaces() {
        assert_eq!(pin_of("x: 1\npalace:  'zz-p'  # c\n"), Some("zz-p".into()));
        assert_eq!(pin_of("palace:\n  zz\n"), Some("zz".into()));
        assert_eq!(pin_of(" palace: zz\n"), None);
        let t = tempfile::tempdir().unwrap();
        let mut p = SystemPorts::new(vec![("HOME".into(), "/h".into())], BTreeMap::new());
        p.palaces_dir = t.path().join("none").to_string_lossy().into_owned();
        assert_eq!(p.palace_dirs(), Ok(Vec::new()));
        p.palaces_dir = t.path().to_string_lossy().into_owned();
        std::fs::create_dir_all(t.path().join("b")).unwrap();
        std::fs::create_dir_all(t.path().join("a")).unwrap();
        std::fs::write(t.path().join("b/palace.json"), "{}").unwrap();
        std::fs::write(t.path().join("a/palace.json"), "{}").unwrap();
        std::fs::create_dir_all(t.path().join("c")).unwrap();
        assert_eq!(p.palace_dirs(), Ok(vec!["a".into(), "b".into()]));
        assert_eq!(p.gh_config_dir(Some("ZZ"), None), None);
        p.gh_dirs.insert("zz".into(), ".config/gh-zz".into());
        assert_eq!(
            p.gh_config_dir(Some("ZZ"), None).as_deref(),
            Some("/h/.config/gh-zz")
        );
        assert_eq!(
            p.gh_config_dir(Some("ZZ"), Some("/r")).as_deref(),
            Some("/r")
        );
    }

    #[test]
    fn tmux_no_server_is_no_panes() {
        let r = |code: i32, err: &str| Ran {
            code,
            out: String::new(),
            err: err.into(),
        };
        assert!(no_tmux_server(&r(
            1,
            "no server running on /tmp/tmux-1/default"
        )));
        assert!(no_tmux_server(&r(127, "tmux: not found")));
        assert!(!no_tmux_server(&r(
            124,
            "tmux list-panes: timed out after 5s"
        )));
        assert!(!no_tmux_server(&r(1, "server exited unexpectedly")));
    }
}
