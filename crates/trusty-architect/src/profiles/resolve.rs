//! Which project, owner and repo a target names, and the profile per tool (`cli_profiles.identify`, `resolve`; #12285).
//!
//! Why: `cli-profile.py run <target> -- CMD` must pick the account the
//! most specific mapping names: project, then owner, then the tool default.
//! What: [`identify`] reads a repo path (owner and repo from its `origin`
//! remote, else from `<root>/<owner>/<repo>`), `owner/repo`, a known owner,
//! or a project key, alias or tm session name `tm-<name>-NN` (then looks the
//! directory up under each root). [`resolve`] adds `{profile, level, via}`
//! per tool. The git call goes through the [`Runner`] seam with a 10 s bound.
//! The projects roots are the caller's input (`Config::projects_root`, #12277).
//! Test: `profiles_cli_matches_python_goldens`, `remote_owner_follows_the_python_pattern`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::data::{Profiles, expand_user};
use super::odict::{as_str, dict, get, opt_text, text};
use super::{RunReply, Runner};
use crate::pyjson_load::PyValue;
use crate::pystr::{is_digit, is_space};
use crate::pyval::truthy;

/// What a target names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ident {
    /// The target as given.
    pub target: String,
    /// The projects key, when one maps.
    pub project: Option<String>,
    /// The GitHub owner.
    pub owner: Option<String>,
    /// The repo name.
    pub repo: Option<String>,
    /// The checkout directory, when one was found.
    pub path: Option<String>,
}

/// One tool's pick: `(profile, level, via)`.
pub type Pick = (Option<String>, &'static str, Option<String>);

/// `SESSION_RE.match(name).group(1)`: `^tm-(.+?)(?:-\d+)?$`.
pub(crate) fn session_base(name: &str) -> Option<String> {
    let rest: Vec<char> = name.strip_prefix("tm-")?.chars().collect();
    let end = rest.strip_suffix(&['\n']).map_or(rest.len(), <[char]>::len);
    (1..=end)
        .find(|&k| {
            let tail = &rest[k..end];
            tail.is_empty()
                || (tail.len() > 1 && tail[0] == '-' && tail[1..].iter().all(|c| is_digit(*c)))
        })
        .map(|k| rest[..k].iter().collect())
}

/// `REMOTE_RE.search(url)`: `github\.com[:/]+([^/\s]+)/([^/\s]+?)(?:\.git)?/?$`.
pub fn remote_owner(url: &str) -> Option<(String, String)> {
    let key = "github.com";
    let mut from = 0;
    while let Some(i) = url[from..].find(key) {
        let start = from + i + key.len();
        from = from + i + 1;
        let rest = &url[start..];
        let body = rest.trim_start_matches([':', '/']);
        if body.len() == rest.len() {
            continue;
        }
        let Some((owner, tail)) = body.split_once('/') else {
            continue;
        };
        if owner.is_empty() || owner.chars().any(is_space) {
            continue;
        }
        let tail = tail.strip_suffix('\n').unwrap_or(tail);
        let s = tail.strip_suffix('/').unwrap_or(tail);
        if s.is_empty() || s.contains('/') || s.chars().any(is_space) {
            continue;
        }
        let repo = match s.strip_suffix(".git") {
            Some(r) if !r.is_empty() => r,
            _ => s,
        };
        return Some((owner.to_owned(), repo.to_owned()));
    }
    None
}

fn git_owner(path: &str, runner: &dyn Runner) -> (Option<String>, Option<String>) {
    let argv: Vec<String> = ["git", "-C", path, "remote", "get-url", "origin"]
        .map(str::to_owned)
        .to_vec();
    match runner.run(&argv, None, Duration::from_secs(10)) {
        RunReply::Done {
            code: 0, stdout, ..
        } => match remote_owner(crate::pystr::strip(&stdout)) {
            Some((o, r)) => (Some(o), Some(r)),
            None => (None, None),
        },
        _ => (None, None),
    }
}

/// `_find_dir(name, roots)`: the one `<root>/*/<name>` (first root with exactly one hit), when a directory.
pub(crate) fn find_dir(name: &str, roots: &[PathBuf]) -> Option<String> {
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        let mut hits: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .filter(|e| e.path().is_dir())
            .map(|e| e.path().join(name))
            .filter(|p| p.symlink_metadata().is_ok())
            .collect();
        hits.sort();
        if hits.len() == 1 && hits[0].is_dir() {
            return Some(hits[0].to_string_lossy().into_owned());
        }
    }
    None
}

fn base(p: &str) -> String {
    Path::new(p)
        .file_name()
        .map_or_else(String::new, |f| f.to_string_lossy().into_owned())
}

fn parent(p: &str) -> String {
    Path::new(p)
        .parent()
        .map_or_else(String::new, |d| d.to_string_lossy().into_owned())
}

fn realpath(p: &Path) -> String {
    std::fs::canonicalize(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

impl Profiles {
    /// `_project_key(name)`: exact, alias, or the session base; `None` when unmapped.
    pub(crate) fn project_key(&self, name: &str) -> Option<String> {
        let aliases = get(&self.root, "aliases");
        let projects = get(&self.root, "projects");
        let mut cands = vec![name.to_owned()];
        cands.extend(session_base(name));
        cands.into_iter().find_map(|c| {
            let c = aliases
                .and_then(|a| as_str(get(a, &c)))
                .map_or(c.clone(), str::to_owned);
            projects.and_then(|p| get(p, &c)).map(|_| c)
        })
    }

    /// `_owner_row(owner)`: the owners row whose key matches caselessly.
    pub(crate) fn owner_row(&self, owner: Option<&str>) -> Option<&PyValue> {
        let owner = owner?.to_lowercase();
        self.table("owners")
            .iter()
            .find(|(k, _)| k.to_lowercase() == owner)
            .map(|(_, v)| v)
    }
}

/// Why: `identify`; the run wrapper and the dashboard name a checkout many ways.
/// What: as the module doc says, in the script's order.
/// Test: the `show` golden cases.
pub fn identify(
    data: &Profiles,
    target: &str,
    runner: &dyn Runner,
    roots: &[PathBuf],
    home: Option<&str>,
) -> Ident {
    let mut out = Ident {
        target: target.to_owned(),
        ..Ident::default()
    };
    let expanded = expand_user(target, home);
    let looks_path = target.contains('/') || target == "." || target == "..";
    if looks_path && Path::new(&expanded).is_dir() {
        let path = realpath(Path::new(&expanded));
        (out.owner, out.repo) = git_owner(&path, runner);
        let real_roots: Vec<String> = roots.iter().map(|r| realpath(r)).collect();
        if out.owner.is_none() && real_roots.contains(&parent(&parent(&path))) {
            (out.owner, out.repo) = (Some(base(&parent(&path))), Some(base(&path)));
        }
        let name = out
            .repo
            .clone()
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| base(&path));
        out.project = data
            .project_key(&name)
            .or_else(|| data.project_key(&base(&path)));
        out.path = Some(path);
        return out;
    }
    if target.contains('/') && !target.starts_with('/') {
        if let Some((o, r)) = target.split_once('/') {
            (out.owner, out.repo) = (Some(o.to_owned()), Some(r.to_owned()));
            out.project = data.project_key(r);
        }
        return out;
    }
    let lower = target.to_lowercase();
    if data
        .table("owners")
        .iter()
        .any(|(k, _)| k.to_lowercase() == lower)
    {
        out.owner = Some(target.to_owned());
        return out;
    }
    out.project = data.project_key(target);
    let session = session_base(target).unwrap_or_else(|| target.to_owned());
    let names = [out.project.clone(), Some(session), Some(target.to_owned())];
    for name in names.iter().flatten().filter(|n| !n.is_empty()) {
        if let Some(d) = find_dir(name, roots) {
            (out.owner, out.repo) = git_owner(&d, runner);
            if out.owner.is_none() {
                (out.owner, out.repo) = (Some(base(&parent(&d))), Some(base(&d)));
            }
            if out.project.is_none() {
                out.project = data.project_key(&base(&d));
            }
            out.path = Some(d);
            break;
        }
    }
    out
}

fn truthy_str(row: Option<&PyValue>, tool: &str) -> Option<String> {
    row.and_then(|r| get(r, tool))
        .filter(|v| truthy(v))
        .map(crate::pyval::py_str)
}

/// `resolve`: [`identify`] plus the pick per tool, in the tools' order.
pub fn resolve(
    data: &Profiles,
    target: &str,
    runner: &dyn Runner,
    roots: &[PathBuf],
    home: Option<&str>,
) -> (Ident, Vec<(String, Pick)>) {
    let ident = identify(data, target, runner, roots, home);
    let proj = ident
        .project
        .as_deref()
        .and_then(|p| get(&data.root, "projects").and_then(|t| get(t, p)));
    let own = data.owner_row(ident.owner.as_deref());
    let tools = data
        .tools()
        .iter()
        .map(|(tool, meta)| {
            let pick = if let Some(p) = truthy_str(proj, tool) {
                (Some(p), "project", ident.project.clone())
            } else if let Some(p) = truthy_str(own, tool) {
                (Some(p), "owner", ident.owner.clone())
            } else if let Some(p) = truthy_str(Some(meta), "default") {
                (Some(p), "default", Some(tool.clone()))
            } else {
                (None, "none", None)
            };
            (tool.clone(), pick)
        })
        .collect();
    (ident, tools)
}

/// The `resolve()` dict as `json.dumps` sees it.
pub(crate) fn resolved_value(ident: &Ident, tools: &[(String, Pick)]) -> PyValue {
    let rows = tools
        .iter()
        .map(|(t, (p, level, via))| {
            let row = dict(vec![
                ("profile", opt_text(p.as_deref())),
                ("level", text(level)),
                ("via", opt_text(via.as_deref())),
            ]);
            (t.clone(), row)
        })
        .collect();
    dict(vec![
        ("target", text(&ident.target)),
        ("project", opt_text(ident.project.as_deref())),
        ("owner", opt_text(ident.owner.as_deref())),
        ("repo", opt_text(ident.repo.as_deref())),
        ("path", opt_text(ident.path.as_deref())),
        ("tools", PyValue::Dict(rows)),
    ])
}

/// The `{tool: {profile, level}}` of one owners or projects row (`snapshot`'s `resolved`).
pub(crate) fn resolved_row(
    data: &Profiles,
    row: Option<&PyValue>,
    owner_row: Option<&PyValue>,
) -> PyValue {
    let mut out = Vec::new();
    for (tool, meta) in data.tools() {
        let pick = truthy_str(row, tool)
            .map(|p| (p, "project"))
            .or_else(|| truthy_str(owner_row, tool).map(|p| (p, "owner")))
            .or_else(|| truthy_str(Some(meta), "default").map(|p| (p, "default")));
        if let Some((p, level)) = pick {
            out.push((
                tool.clone(),
                dict(vec![("profile", text(&p)), ("level", text(level))]),
            ));
        }
    }
    PyValue::Dict(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_owner_follows_the_python_pattern() {
        let cases = [
            (
                "github.com:gh-example/alpha.git",
                Some(("gh-example", "alpha")),
            ),
            ("https://github.com/Owner/repo/", Some(("Owner", "repo"))),
            ("https://github.com//o/.git", Some(("o", ".git"))),
            ("https://github.com/o/r.git/", Some(("o", "r"))),
            ("https://github.com/o/r/extra", None),
            ("https://gitlab.com/o/r", None),
            ("github.com/o", None),
        ];
        for (url, want) in cases {
            let want = want.map(|(o, r)| (o.to_owned(), r.to_owned()));
            assert_eq!(remote_owner(url), want, "{url}");
        }
        assert_eq!(session_base("tm-a-1-2").as_deref(), Some("a-1"));
        assert_eq!(session_base("tm-foo").as_deref(), Some("foo"));
        assert_eq!(session_base("tm-"), None);
    }
}
