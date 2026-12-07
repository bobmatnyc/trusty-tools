//! Read-only auth checks per profile and the dashboard snapshot (`cli_profiles.status`, `snapshot`; #12285).
//!
//! Why: the owner sees which logins are live without the Architect reading a
//! credential; a check reports only ok / expired / missing / unchecked and
//! account or org names.
//! What: [`check_profile`] runs the tool's `check` argv under the profile's
//! selector (25 s bound), `missing` when a `dir_check` directory is absent,
//! the binary is not installed or the output names an unknown profile;
//! `expired` on a timeout or any other failure. [`status`] checks every
//! profile on up to 8 threads, rows in file order. [`SnapshotCache`] is the
//! `/api/cli-profiles` body with the checks cached for `ttl` seconds.
//! Test: `profiles_cli_matches_python_goldens`, `profiles_snapshot_matches_python_goldens`,
//! `gh_accounts_take_the_active_block`.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::data::Profiles;
use super::odict::{as_str, dict, get, pairs, text};
use super::resolve::{find_dir, resolved_row};
use super::{ProfileError, RunReply, Runner};
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::{contains_ci, is_space};
use crate::pyval::truthy;

/// `CHECK_TIMEOUT_S`.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(25);

/// One profile's check result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The tool.
    pub tool: String,
    /// The profile.
    pub profile: String,
    /// `ok`, `expired`, `missing` or `unchecked`.
    pub status: &'static str,
    /// Account or org names, or the reason.
    pub names: Vec<String>,
}

impl Row {
    pub(crate) fn value(&self) -> PyValue {
        dict(vec![
            ("tool", text(&self.tool)),
            ("profile", text(&self.profile)),
            ("status", text(self.status)),
            (
                "names",
                PyValue::List(self.names.iter().map(|n| text(n)).collect()),
            ),
        ])
    }
}

/// `(start of the run, the run)` of each `account (\S+)` match, scanning left to right.
fn accounts(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let key: Vec<char> = "account ".chars().collect();
    let (mut out, mut i) = (Vec::new(), 0);
    while i + key.len() < chars.len() {
        if chars[i..].starts_with(&key) && !is_space(chars[i + key.len()]) {
            let start = i + key.len();
            let end = (start..chars.len())
                .find(|&j| is_space(chars[j]))
                .unwrap_or(chars.len());
            out.push(chars[start..end].iter().collect());
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// Char offsets where `(?=Logged in to \S+ account )` matches.
fn login_starts(chars: &[char]) -> Vec<usize> {
    let lead: Vec<char> = "Logged in to ".chars().collect();
    let tail: Vec<char> = " account ".chars().collect();
    (0..chars.len())
        .filter(|&i| {
            if !chars[i..].starts_with(&lead) {
                return false;
            }
            let s = i + lead.len();
            let e = (s..chars.len())
                .find(|&j| is_space(chars[j]))
                .unwrap_or(chars.len());
            e > s && chars[e..].starts_with(&tail)
        })
        .collect()
}

/// `_names(parse, out)`: account or org names, never anything else.
pub(crate) fn names(parse: Option<&str>, out: &str) -> Vec<String> {
    match parse {
        Some("neon-orgs") => {
            let Ok(d) = loads(out) else {
                return Vec::new();
            };
            let rows = match &d {
                PyValue::List(r) => r.as_slice(),
                PyValue::Dict(_) => match get(&d, "organizations") {
                    Some(PyValue::List(r)) => r.as_slice(),
                    _ => &[],
                },
                _ => &[],
            };
            rows.iter()
                .filter(|r| pairs(r).is_some())
                .filter_map(|r| {
                    get(r, "name")
                        .filter(|n| truthy(n))
                        .map(crate::pyval::py_str)
                })
                .collect()
        }
        Some("gh-accounts") => {
            let chars: Vec<char> = out.chars().collect();
            let mut cuts = login_starts(&chars);
            cuts.insert(0, 0);
            cuts.push(chars.len());
            let active: Vec<String> = cuts
                .windows(2)
                .map(|w| chars[w[0]..w[1]].iter().collect::<String>())
                .filter(|b| b.contains("Active account: true"))
                .filter_map(|b| accounts(&b).into_iter().next())
                .collect();
            if let Some(last) = active.last() {
                return vec![last.clone()];
            }
            let mut all = accounts(out);
            all.sort();
            all.dedup();
            all
        }
        _ => Vec::new(),
    }
}

/// `profile .* not found` on one line, caselessly.
fn says_missing(text: &str) -> bool {
    let all: Vec<char> = text.chars().collect();
    let fixed = ["unknown profile", "no such profile", "could not be found"];
    if fixed.iter().any(|p| contains_ci(&all, p)) {
        return true;
    }
    text.split('\n').any(|line| {
        let c: Vec<char> = line.chars().collect();
        (0..c.len())
            .find(|&i| crate::pystr::starts_with_ci(&c[i..], "profile "))
            .is_some_and(|i| contains_ci(&c[i + 8..], " not found"))
    })
}

/// Why: `check_profile`; one read-only probe per profile, no token read or printed.
/// What: as the module doc says.
/// Test: the `status` golden cases.
///
/// # Errors
/// [`ProfileError`] for an unknown tool or profile, or a run that failed to start for a reason other than a missing binary.
pub fn check_profile(
    data: &Profiles,
    tool: &str,
    profile: &str,
    runner: &dyn Runner,
    base_env: &[(String, String)],
    home: Option<&str>,
) -> Result<Row, ProfileError> {
    let t = data.tool(tool)?;
    data.profile(tool, profile)?;
    let mut row = Row {
        tool: tool.to_owned(),
        profile: profile.to_owned(),
        status: "unchecked",
        names: Vec::new(),
    };
    let chk: Vec<String> = match get(t, "check") {
        Some(PyValue::List(items)) if !items.is_empty() => items
            .iter()
            .filter_map(|i| as_str(Some(i)).map(str::to_owned))
            .collect(),
        _ => return Ok(row),
    };
    let value = data.value_of(tool, profile, home)?;
    let chk: Vec<String> = chk
        .iter()
        .map(|s| s.replace("{value}", &value).replace("{profile}", profile))
        .collect();
    let (env, argv) = data.apply(
        &[(tool.to_owned(), profile.to_owned())],
        &chk,
        base_env,
        home,
    )?;
    if get(t, "dir_check").is_some_and(truthy) && !Path::new(&value).is_dir() {
        row.status = "missing";
        return Ok(row);
    }
    let parse = as_str(get(t, "parse"));
    match runner.run(&argv, Some(&env), CHECK_TIMEOUT) {
        RunReply::NotFound => {
            row.status = "missing";
            row.names = vec![format!(
                "{} not installed",
                argv.first().map_or("", String::as_str)
            )];
        }
        RunReply::TimedOut => {
            row.status = "expired";
            row.names = vec!["check timed out".to_owned()];
        }
        RunReply::Failed(e) => return Err(ProfileError::Os(e)),
        RunReply::Done {
            code,
            stdout,
            stderr,
        } => {
            let text = format!("{stdout}\n{stderr}");
            if code == 0 {
                row.status = "ok";
                row.names = names(
                    parse,
                    if parse == Some("gh-accounts") {
                        &text
                    } else {
                        &stdout
                    },
                );
            } else if says_missing(&text) {
                row.status = "missing";
            } else {
                row.status = "expired";
            }
        }
    }
    Ok(row)
}

/// `status(data, tool)`: every profile of one tool (or all), checked in parallel, rows in file order.
///
/// # Errors
/// [`ProfileError`] for an unknown tool, or as [`check_profile`].
pub fn status(
    data: &Profiles,
    tool: Option<&str>,
    runner: &dyn Runner,
    base_env: &[(String, String)],
    home: Option<&str>,
) -> Result<Vec<Row>, ProfileError> {
    let jobs: Vec<(String, String)> = data
        .tools()
        .iter()
        .filter(|(t, _)| tool.is_none_or(|x| x == t))
        .flat_map(|(t, m)| {
            get(m, "profiles")
                .and_then(pairs)
                .unwrap_or(&[])
                .iter()
                .map(move |(p, _)| (t.clone(), p.clone()))
        })
        .collect();
    if let Some(t) = tool
        && get(&data.root, "tools").and_then(|x| get(x, t)).is_none()
    {
        return Err(ProfileError::Usage(format!("unknown tool {t}")));
    }
    let next = AtomicUsize::new(0);
    let slots: Vec<Mutex<Option<Result<Row, ProfileError>>>> =
        jobs.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..jobs.len().clamp(1, 8) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some((t, p)) = jobs.get(i) else { break };
                    let r = check_profile(data, t, p, runner, base_env, home);
                    if let Ok(mut slot) = slots[i].lock() {
                        *slot = Some(r);
                    }
                }
            });
        }
    });
    slots
        .into_iter()
        .map(|m| {
            m.into_inner()
                .ok()
                .flatten()
                .unwrap_or_else(|| Err(ProfileError::Os("check did not run".to_owned())))
        })
        .collect()
}

/// The `/api/cli-profiles` body with the auth checks cached (the script's `_CACHE`).
#[derive(Debug, Default)]
pub struct SnapshotCache {
    inner: Mutex<Option<(f64, PathBuf, Vec<Row>)>>,
}

/// Inputs of one [`SnapshotCache::snapshot`] call.
pub struct SnapshotArgs<'a> {
    /// The profile table.
    pub path: &'a Path,
    /// Seconds a check result stays fresh (the script's int `ttl`).
    pub ttl: u32,
    /// Now, seconds since the epoch.
    pub now: f64,
    /// Ignore the cache.
    pub refresh: bool,
    /// The projects roots for the owner guess.
    pub roots: &'a [PathBuf],
    /// The checks' runner.
    pub runner: &'a dyn Runner,
    /// The checks' base environment.
    pub env: &'a [(String, String)],
    /// `$HOME`.
    pub home: Option<&'a str>,
}

impl SnapshotCache {
    /// Why: `snapshot`; the dashboard view re-reads the tables every call but the checks call the network.
    /// What: `{tools, checked_at, ttl, owners, projects}` as `json.dumps` text.
    /// Test: `profiles_snapshot_matches_python_goldens`.
    ///
    /// # Errors
    /// [`ProfileError`] from the load or a check.
    pub fn snapshot(&self, a: &SnapshotArgs<'_>) -> Result<String, ProfileError> {
        let data = Profiles::load(a.path)?;
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| ProfileError::Os("snapshot cache poisoned".to_owned()))?;
        let fresh = guard
            .as_ref()
            .is_some_and(|(at, p, _)| p == a.path && a.now - at < f64::from(a.ttl) && !a.refresh);
        if !fresh {
            let rows = status(&data, None, a.runner, a.env, a.home)?;
            *guard = Some((a.now, a.path.to_path_buf(), rows));
        }
        let (at, _, rows) = guard
            .as_ref()
            .ok_or_else(|| ProfileError::Os("snapshot cache empty".to_owned()))?;
        let mut tools = Vec::new();
        for (tool, meta) in data.tools() {
            let mut profs = Vec::new();
            for (n, p) in get(meta, "profiles").and_then(pairs).unwrap_or(&[]) {
                let hit = rows.iter().find(|r| &r.tool == tool && &r.profile == n);
                let login = if get(meta, "login_cmd").is_some_and(truthy) {
                    data.login_cmd(tool, n, a.home)?
                } else {
                    String::new()
                };
                profs.push(dict(vec![
                    ("name", text(n)),
                    (
                        "account",
                        get(p, "account").cloned().unwrap_or_else(|| text("")),
                    ),
                    (
                        "orgs",
                        get(p, "orgs").cloned().unwrap_or(PyValue::List(Vec::new())),
                    ),
                    ("status", text(hit.map_or("unchecked", |r| r.status))),
                    (
                        "names",
                        PyValue::List(
                            hit.map_or_else(Vec::new, |r| {
                                r.names.iter().map(|x| text(x)).collect()
                            }),
                        ),
                    ),
                    ("login_cmd", text(&login)),
                ]));
            }
            let default = get(meta, "default").cloned().unwrap_or(PyValue::Null);
            tools.push((
                tool.clone(),
                dict(vec![
                    ("default", default),
                    ("profiles", PyValue::List(profs)),
                ]),
            ));
        }
        let guess = |name: &str| {
            find_dir(name, a.roots).and_then(|d| {
                Path::new(&d)
                    .parent()
                    .and_then(|p| p.file_name())
                    .map(|f| f.to_string_lossy().into_owned())
            })
        };
        let owners = data
            .table("owners")
            .iter()
            .map(|(o, row)| {
                dict(vec![
                    ("owner", text(o)),
                    ("tools", resolved_row(&data, None, Some(row))),
                ])
            })
            .collect();
        let projects = data
            .table("projects")
            .iter()
            .map(|(p, row)| {
                let owner = guess(p);
                let tools = resolved_row(&data, Some(row), data.owner_row(owner.as_deref()));
                dict(vec![
                    ("project", text(p)),
                    ("owner", super::odict::opt_text(owner.as_deref())),
                    ("tools", tools),
                ])
            })
            .collect();
        let body = dict(vec![
            ("tools", PyValue::Dict(tools)),
            ("checked_at", PyValue::Float(*at)),
            (
                "ttl",
                PyValue::Int(crate::pyjson_load::PyInt::Small(i64::from(a.ttl))),
            ),
            ("owners", PyValue::List(owners)),
            ("projects", PyValue::List(projects)),
        ]);
        Ok(crate::pyval::dumps(&body, None, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gh_accounts_take_the_active_block() {
        let out = "x\nLogged in to h account a1 (k)\n Active account: false\nLogged in to h account b2 (k)\n Active account: true\n";
        assert_eq!(names(Some("gh-accounts"), out), ["b2"]);
        let none = "Logged in to h account zed\nLogged in to h account abe\naccount zed";
        assert_eq!(names(Some("gh-accounts"), none), ["abe", "zed"]);
        assert_eq!(
            names(
                Some("neon-orgs"),
                "{\"organizations\": [{\"name\": \"o\"}]}"
            ),
            ["o"]
        );
        assert!(names(Some("neon-orgs"), "nope").is_empty());
        assert!(says_missing("Error: Profile x y NOT FOUND"));
        assert!(!says_missing("profile x\n not found"));
    }
}
