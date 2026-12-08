//! The profile table file: load, atomic save, selectors and edits (`cli_profiles.py`, #12285).
//!
//! Why: every project CLI call must run under the account the table names,
//! and the table is edited by the CLI only, so a load, an edit and a save
//! must keep the file's key order and its exact bytes.
//! What: [`Profiles::load`] reads the JSON, refuses a file with no `tools`
//! object, and adds empty `owners`, `projects` and `aliases` tables when
//! absent; [`Profiles::save`] writes `json.dump(indent=1)` plus a newline
//! through a temp file in the same directory, fsync and rename. The
//! selector ([`Profiles::selector`]), the user-run login command, the child
//! environment ([`Profiles::apply`]) and the four edits follow the script.
//! Known gap: `~user` in a profile value stays as written (Python looks the
//! user up); a non-string selector template is skipped where Python raises.
//! Test: `profiles_cli_matches_python_goldens` (tests/profiles_parity.rs).

use std::io::Write;
use std::path::Path;

use super::ProfileError;
use super::odict::{self, as_str, dict, get, get_mut, pairs, set, setdefault, text};
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::{dumps, py_str, truthy};

/// A loaded profile table; keys keep the file's order.
#[derive(Debug, Clone, PartialEq)]
pub struct Profiles {
    pub(crate) root: PyValue,
}

/// An environment as `(name, value)` pairs, in order.
pub type EnvPairs = Vec<(String, String)>;

/// `(env set, env unset, flag argv)` that select one profile.
pub type Selector = (EnvPairs, Vec<String>, Vec<String>);

/// Python `os.path.expanduser` for the `~` and `~/...` forms, with `home` as `$HOME`.
pub fn expand_user(path: &str, home: Option<&str>) -> String {
    let Some(rest) = path.strip_prefix('~') else {
        return path.to_owned();
    };
    let Some(home) = home else {
        return path.to_owned();
    };
    if !(rest.is_empty() || rest.starts_with('/')) {
        return path.to_owned();
    }
    let joined = format!("{}{rest}", home.trim_end_matches('/'));
    if joined.is_empty() {
        "/".to_owned()
    } else {
        joined
    }
}

/// `NAME_RE.match(s)`: `^[A-Za-z0-9][A-Za-z0-9_.@-]{0,63}$`, where `$` also
/// matches before one final newline.
fn good_name(s: &str) -> bool {
    let s = s.strip_suffix('\n').unwrap_or(s);
    let mut chars = s.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    let rest: Vec<char> = chars.collect();
    first_ok
        && rest.len() <= 63
        && rest
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || "_.@-".contains(*c))
}

fn checked_name<'a>(s: &'a str, what: &str) -> Result<&'a str, ProfileError> {
    if good_name(s) {
        Ok(s)
    } else {
        Err(ProfileError::Usage(format!("bad {what} name")))
    }
}

fn strings(v: Option<&PyValue>) -> Vec<String> {
    match v {
        Some(PyValue::List(items)) => items
            .iter()
            .filter_map(|i| as_str(Some(i)).map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

fn fill(template: &str, value: &str, profile: &str) -> String {
    template
        .replace("{value}", value)
        .replace("{profile}", profile)
}

impl Profiles {
    /// Why: `cli_profiles.load`; a missing or broken file is a usage error the CLI prints.
    /// What: as the module doc says; a read error other than a missing file is [`ProfileError::Os`].
    /// Test: the `bare.json`, `notools.json`, `broken.json` and `absent.json` golden cases.
    ///
    /// # Errors
    /// [`ProfileError::Usage`] for a missing, non-JSON or tool-less file.
    pub fn load(path: &Path) -> Result<Self, ProfileError> {
        let shown = path.to_string_lossy();
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(ProfileError::Usage(format!("{shown} does not exist")));
            }
            Err(e) => return Err(ProfileError::Os(crate::writers::errno_text(&e, &shown))),
        };
        let bad = || ProfileError::Usage(format!("{shown} is not valid JSON"));
        let text_body = String::from_utf8(bytes).map_err(|_| bad())?;
        let mut root = loads(&text_body).map_err(|_| bad())?;
        if !matches!(get(&root, "tools"), Some(PyValue::Dict(_))) {
            return Err(ProfileError::Usage(format!("{shown} has no tools table")));
        }
        for key in ["owners", "projects", "aliases"] {
            setdefault(&mut root, key, PyValue::Dict(Vec::new()));
        }
        Ok(Self { root })
    }

    /// `json.dump(data, indent=1)` plus `\n`, written atomically next to `path`.
    ///
    /// # Errors
    /// [`ProfileError::Os`] when the temp file cannot be written or renamed.
    pub fn save(&self, path: &Path) -> Result<(), ProfileError> {
        let dir = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let tmp = dir.join(format!(".cli-profiles-{}-{nanos}", std::process::id()));
        let body = format!("{}\n", dumps(&self.root, Some(1), true));
        let written = std::fs::File::create(&tmp).and_then(|mut f| {
            f.write_all(body.as_bytes())?;
            f.flush()?;
            f.sync_all()
        });
        let done = written.and_then(|()| std::fs::rename(&tmp, path));
        done.map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            ProfileError::Os(crate::writers::errno_text(&e, &tmp.to_string_lossy()))
        })
    }

    pub(crate) fn table(&self, name: &str) -> &[(String, PyValue)] {
        get(&self.root, name).and_then(pairs).unwrap_or(&[])
    }

    /// The tools table, in file order.
    pub(crate) fn tools(&self) -> &[(String, PyValue)] {
        self.table("tools")
    }

    pub(crate) fn tool(&self, tool: &str) -> Result<&PyValue, ProfileError> {
        get(&self.root, "tools")
            .and_then(|t| get(t, tool))
            .ok_or_else(|| {
                let mut known: Vec<&str> = self.tools().iter().map(|(k, _)| k.as_str()).collect();
                known.sort_unstable();
                ProfileError::Usage(format!("unknown tool {tool}; known: {}", known.join(", ")))
            })
    }

    pub(crate) fn profile(&self, tool: &str, profile: &str) -> Result<&PyValue, ProfileError> {
        get(self.tool(tool)?, "profiles")
            .and_then(|p| get(p, profile))
            .ok_or_else(|| ProfileError::Usage(format!("{tool} has no profile {profile}")))
    }

    /// `value_of`: the profile's `value`, else its name; `~` expanded.
    pub(crate) fn value_of(
        &self,
        tool: &str,
        profile: &str,
        home: Option<&str>,
    ) -> Result<String, ProfileError> {
        let p = self.profile(tool, profile)?;
        let raw = match get(p, "value") {
            Some(v) if truthy(v) => py_str(v),
            _ => profile.to_owned(),
        };
        Ok(expand_user(&raw, home))
    }

    /// `selector(data, tool, profile)`.
    pub(crate) fn selector(
        &self,
        tool: &str,
        profile: &str,
        home: Option<&str>,
    ) -> Result<Selector, ProfileError> {
        let t = self.tool(tool)?;
        let v = self.value_of(tool, profile, home)?;
        let env = get(t, "env")
            .and_then(pairs)
            .unwrap_or(&[])
            .iter()
            .filter_map(|(k, s)| as_str(Some(s)).map(|s| (k.clone(), fill(s, &v, profile))))
            .collect();
        let flag = strings(get(t, "flag"))
            .iter()
            .map(|s| fill(s, &v, profile))
            .collect();
        Ok((env, strings(get(t, "unset")), flag))
    }

    /// `login_cmd`: the command the user runs; `$HOME` stands for the home directory.
    pub(crate) fn login_cmd(
        &self,
        tool: &str,
        profile: &str,
        home: Option<&str>,
    ) -> Result<String, ProfileError> {
        let t = self.tool(tool)?;
        self.profile(tool, profile)?;
        let tpl = match get(t, "login_cmd") {
            Some(v) if truthy(v) => py_str(v),
            _ => return Err(ProfileError::Usage(format!("{tool} has no login_cmd"))),
        };
        let mut v = self.value_of(tool, profile, home)?;
        let tilde = expand_user("~", home);
        if !tilde.is_empty() {
            v = v.replace(&tilde, "$HOME");
        }
        Ok(tpl.replace("{value}", &v).replace("{profile}", profile))
    }

    /// The tool's `bin`, when it is a string.
    pub(crate) fn bin(&self, tool: &str) -> Option<&str> {
        get(&self.root, "tools")
            .and_then(|t| get(t, tool))
            .and_then(|m| as_str(get(m, "bin")))
    }

    /// `apply`: each chosen profile's env unset and set, and its flag after
    /// `argv[0]` when `argv[0]`'s basename is the tool's bin.
    pub(crate) fn apply(
        &self,
        picked: &[(String, String)],
        argv: &[String],
        base_env: &[(String, String)],
        home: Option<&str>,
    ) -> Result<(EnvPairs, Vec<String>), ProfileError> {
        let mut env = base_env.to_vec();
        let mut argv = argv.to_vec();
        for (tool, profile) in picked {
            let (set_env, unset, flag) = self.selector(tool, profile, home)?;
            env.retain(|(k, _)| !unset.contains(k));
            for (k, v) in set_env {
                match env.iter_mut().find(|(n, _)| *n == k) {
                    Some(slot) => slot.1 = v,
                    None => env.push((k, v)),
                }
            }
            let base = argv
                .first()
                .map(|a| a.rsplit('/').next().unwrap_or(a).to_owned());
            if !flag.is_empty() && base.is_some() && base.as_deref() == self.bin(tool) {
                argv.splice(1..1, flag);
            }
        }
        Ok((env, argv))
    }

    /// `tool_for_bin(argv0)`: the first tool whose `bin` is `argv0`'s basename.
    pub(crate) fn tool_for_bin(&self, argv0: &str) -> Option<String> {
        let b = argv0.rsplit('/').next().unwrap_or(argv0);
        self.tools()
            .iter()
            .find(|(t, _)| self.bin(t) == Some(b))
            .map(|(t, _)| t.clone())
    }

    /// `add_profile`: `{account, orgs[, value]}` under the tool's profiles.
    pub(crate) fn add_profile(
        &mut self,
        tool: &str,
        profile: &str,
        account: &str,
        orgs: &[String],
        value: &str,
    ) -> Result<(), ProfileError> {
        self.tool(tool)?;
        let name = checked_name(profile, "profile")?;
        let mut row = dict(vec![
            ("account", text(account)),
            (
                "orgs",
                PyValue::List(orgs.iter().map(|o| text(o)).collect()),
            ),
        ]);
        if !value.is_empty() {
            set(&mut row, "value", text(value));
        }
        if let Some(t) = get_mut(&mut self.root, "tools").and_then(|t| get_mut(t, tool))
            && let Some(p) = setdefault(t, "profiles", PyValue::Dict(Vec::new()))
        {
            set(p, name, row);
        }
        Ok(())
    }

    /// `remove_profile`: drops it and every mapping naming it; the count of mappings dropped.
    pub(crate) fn remove_profile(
        &mut self,
        tool: &str,
        profile: &str,
    ) -> Result<usize, ProfileError> {
        self.profile(tool, profile)?;
        let mut n = 0;
        if let Some(t) = get_mut(&mut self.root, "tools").and_then(|t| get_mut(t, tool)) {
            if let Some(p) = get_mut(t, "profiles") {
                odict::remove(p, profile);
            }
            if as_str(get(t, "default")) == Some(profile) {
                set(t, "default", PyValue::Null);
                n += 1;
            }
        }
        for table in ["owners", "projects"] {
            let Some(PyValue::Dict(rows)) = get_mut(&mut self.root, table) else {
                continue;
            };
            let mut emptied = Vec::new();
            for (key, row) in rows.iter_mut() {
                if as_str(get(row, tool)) == Some(profile) {
                    odict::remove(row, tool);
                    n += 1;
                    if matches!(row, PyValue::Dict(p) if p.is_empty()) {
                        emptied.push(key.clone());
                    }
                }
            }
            rows.retain(|(key, _)| !emptied.contains(key));
        }
        Ok(n)
    }

    /// `map_to(table, key, tool, profile)`; `table` is `projects` or `owners`.
    pub(crate) fn map_to(
        &mut self,
        table: &str,
        key: &str,
        tool: &str,
        profile: &str,
    ) -> Result<(), ProfileError> {
        self.profile(tool, profile)?;
        let key = checked_name(key, "key")?;
        if let Some(t) = get_mut(&mut self.root, table)
            && let Some(row) = setdefault(t, key, PyValue::Dict(Vec::new()))
        {
            set(row, tool, text(profile));
        }
        Ok(())
    }

    /// `unmap(table, key, tool)`; an emptied row is dropped.
    pub(crate) fn unmap(&mut self, table: &str, key: &str, tool: &str) -> Result<(), ProfileError> {
        let missing = || ProfileError::Usage(format!("{key} has no {tool} mapping"));
        let t = get_mut(&mut self.root, table).ok_or_else(missing)?;
        let row = get_mut(t, key).filter(|r| truthy(r)).ok_or_else(missing)?;
        if !odict::remove(row, tool) {
            return Err(missing());
        }
        if matches!(row, PyValue::Dict(p) if p.is_empty()) {
            odict::remove(t, key);
        }
        Ok(())
    }
}
