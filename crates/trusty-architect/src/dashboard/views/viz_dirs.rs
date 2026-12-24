//! `dashboard_viz.resolve_dir` and `decode`: naming a Claude project
//! directory that is not in the allowlist.
//!
//! Why: every token row names a directory; the Visualize view must show a
//! project for each, never an empty name.
//! What: [`enc`] (Claude Code's directory name for a path: every character
//! outside `[A-Za-z0-9]` as `-`), [`decode`] (the
//! real path whose encoding is a name, matched level by level against the
//! directory listing), and [`resolve_dir`]: a scratchpad follows its
//! parent, then the tm registry by path, then the projects root's
//! `<owner>/<repo>`, then OS temp dirs, else the name flagged unresolved.
//! Test: `viz_matches_python_goldens` (tests/views_parity.rs).
// #12299: W4b slice 2.

use super::ViewsError;
use super::viz_attr::{Body, DirRow, goal_of, owner_sessions};
use crate::lifecycle::Row;
use crate::lifecycle::pyos::{basename, join, realpath};

/// `decode`'s recursion depth bound (Python stops at its recursion limit).
const MAX_DEPTH: usize = 128;
/// `decode`'s directory-listing budget: a pathological tree of names that
/// all encode alike cannot make the walk exponential.
const MAX_LISTINGS: usize = 4096;
/// `TEMP_PREFIXES`: `(encoded prefix, label)`.
const TEMP_PREFIXES: [(&str, &str); 4] = [
    ("-private-var-folders-", "var/folders/"),
    ("-var-folders-", "var/folders/"),
    ("-private-tmp-", ""),
    ("-tmp-", ""),
];

/// Why: Claude Code's project directory name for a path, the key every
/// token row carries.
/// What: the real path with every character outside `[A-Za-z0-9]` as `-`
/// (so `_` too), as `dashboard_viz.enc` since #10571 and as [`decode`] reads it.
/// Test: `viz_goldens_hold_under_a_temp_dir_with_an_underscore`.
// #12910: `/` and `.` only kept `_`, so a root holding `_` never matched its
// Claude directory name (`enc(path) == d`, the projects-root prefix).
pub(crate) fn enc(path: &str) -> String {
    enc_name(&realpath(path))
}

/// `_enc_name(name)`: every character outside `[A-Za-z0-9]` as `-`.
fn enc_name(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// `_inside(root, path)`, lexically.
fn inside(root: &str, path: &str) -> bool {
    path == root || path.starts_with(&format!("{}/", root.trim_end_matches('/')))
}

/// `os.listdir(path)` sorted longest name first (stable over the listing).
fn listing(path: &str) -> Option<Vec<String>> {
    let mut names: Vec<String> = std::fs::read_dir(path)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_by_key(|n| std::cmp::Reverse(n.chars().count()));
    Some(names)
}

fn walk(path: &str, rest: &str, depth: usize, budget: &mut usize) -> Option<String> {
    if rest.is_empty() {
        return Some(path.to_owned());
    }
    if depth >= MAX_DEPTH || *budget == 0 {
        return None;
    }
    *budget -= 1;
    for n in listing(path)? {
        let e = enc_name(&n);
        let next = if rest == e {
            Some("")
        } else {
            rest.strip_prefix(&format!("{e}-"))
        };
        if let Some(next) = next
            && let Some(got) = walk(&join(path, &n), next, depth + 1, budget)
        {
            return Some(got);
        }
    }
    None
}

/// Why: `decode(d, base="/")`: the real path whose [`enc`] is `d`.
/// What: `/`, `.` and `-` all encode to `-`, so each level is matched
/// against the real listing (longest name first) with backtracking.
/// Bounded by [`MAX_DEPTH`] levels and [`MAX_LISTINGS`] listings.
/// Test: `viz_matches_python_goldens`.
pub(crate) fn decode(d: &str) -> Option<String> {
    let rest = d.strip_prefix('-').unwrap_or(d);
    if rest.is_empty() {
        return None;
    }
    let mut budget = MAX_LISTINGS;
    walk("/", rest, 0, &mut budget)
}

fn hex_run(c: &[char], at: usize, n: usize) -> bool {
    c.get(at..at + n).is_some_and(|s| {
        s.iter()
            .all(|x| x.is_ascii_digit() || ('a'..='f').contains(x))
    })
}

/// `SCRATCH.match(d)`: group 1, the scratchpad's parent directory name.
fn scratch_parent(d: &str) -> Option<String> {
    let c: Vec<char> = d.strip_prefix("-private-tmp-claude-")?.chars().collect();
    let digits = c.iter().take_while(|x| crate::pystr::is_digit(**x)).count();
    let g = digits + 1;
    if digits == 0 || c.get(digits) != Some(&'-') || c.get(g) != Some(&'-') {
        return None;
    }
    let tail = |p: usize| {
        let mut at = p;
        for n in [8, 4, 4, 4, 12] {
            if c.get(at) != Some(&'-') || !hex_run(&c, at + 1, n) {
                return false;
            }
            at += n + 1;
        }
        c.get(at..at + 11)
            .is_some_and(|s| s.iter().collect::<String>() == "-scratchpad")
    };
    (g + 2..=c.len())
        .find(|p| tail(*p))
        .map(|p| c[g..p].iter().collect())
}

/// `_temp(d, real)`: the `temp: ...` name.
fn temp_name(d: &str, real: Option<&str>) -> String {
    for (pre, label) in TEMP_PREFIXES {
        if let Some(rest) = d.strip_prefix(pre) {
            let rest = if label.is_empty() {
                rest.to_owned()
            } else {
                match real {
                    Some(r) => basename(r).to_owned(),
                    None => rest.rsplit('-').next().unwrap_or(rest).to_owned(),
                }
            };
            let rest = if rest.is_empty() {
                d.trim_matches('-').to_owned()
            } else {
                rest
            };
            return format!("temp: {label}{rest}");
        }
    }
    format!("temp: {}", d.trim_matches('-'))
}

fn bare(name: String, basis: &str) -> DirRow {
    DirRow {
        name,
        goal: String::new(),
        sessions: Vec::new(),
        basis: basis.to_owned(),
    }
}

/// The inputs `resolve_dir` reads besides the directory name.
pub(crate) struct DirCtx<'a> {
    pub(crate) registry: &'a [Row],
    pub(crate) sessions: &'a [Body],
    pub(crate) goals: &'a [Body],
    pub(crate) projects_root: &'a str,
}

impl DirCtx<'_> {
    /// `_row(name, owner, repo, alias, basis, ...)`.
    fn row(
        &self,
        name: String,
        owner: Option<&str>,
        repo: &str,
        alias: &str,
        basis: &str,
    ) -> Result<DirRow, ViewsError> {
        let names = if repo.is_empty() {
            Vec::new()
        } else {
            owner_sessions(owner, repo, alias, self.sessions)?
        };
        let mut sorted = names.clone();
        sorted.sort();
        Ok(DirRow {
            name,
            goal: goal_of(&names, self.sessions, self.goals)?,
            sessions: sorted,
            basis: if names.is_empty() {
                format!("{basis}; no session found")
            } else {
                basis.to_owned()
            },
        })
    }

    /// Why: `resolve_dir(d, registry, sessions, goals, projects_root)`.
    /// What: see the module doc; the name is never empty.
    /// Test: `viz_matches_python_goldens`.
    ///
    /// # Errors
    /// As [`owner_sessions`] and [`goal_of`].
    pub(crate) fn resolve(&self, d: &str, top: bool) -> Result<DirRow, ViewsError> {
        if top && let Some(parent) = scratch_parent(d) {
            let par = self.resolve(&parent, false)?;
            if !par.basis.starts_with("OS temp dir") && !par.basis.starts_with("unresolved") {
                let first = par.basis.split(';').next().unwrap_or_default().to_owned();
                return Ok(DirRow {
                    basis: format!("Claude scratchpad of {} ({first})", par.name),
                    name: format!("{} (scratch)", par.name),
                    ..par
                });
            }
        }
        let real = decode(d);
        let mut best: Option<(String, &Row)> = None;
        for r in self.registry {
            let Some(path) = r.path.as_deref().filter(|p| !p.is_empty()) else {
                continue;
            };
            let rp = realpath(path);
            if (real.as_deref().is_some_and(|x| inside(&rp, x)) || enc(path) == d)
                && best
                    .as_ref()
                    .is_none_or(|(b, _)| rp.chars().count() > b.chars().count())
            {
                best = Some((rp, r));
            }
        }
        if let Some((_, r)) = best {
            let (owner, repo) = (
                r.owner.as_deref().filter(|o| !o.is_empty()),
                r.repo.as_deref().filter(|o| !o.is_empty()),
            );
            let name = match (owner, repo) {
                (Some(o), Some(p)) => format!("{o}/{p}"),
                _ => r.name.clone(),
            };
            let repo = repo.unwrap_or(&r.name);
            return self.row(name, owner, repo, &r.name, "tm registry (path match)");
        }
        let root = realpath(self.projects_root);
        if let Some(real) = &real
            && inside(&root, real)
            && *real != root
        {
            let rel = real
                .strip_prefix(&format!("{}/", root.trim_end_matches('/')))
                .unwrap_or(real);
            let parts: Vec<&str> = rel.split('/').collect();
            if parts.len() >= 2 {
                let name = format!("{}/{}", parts[0], parts[1]);
                return self.row(name, Some(parts[0]), parts[1], "", "path, not registered");
            }
            return Ok(bare(
                parts[0].to_owned(),
                "path, not registered; no session found",
            ));
        }
        if real.is_none()
            && let Some(rest) = d.strip_prefix(&format!("{}-", enc(self.projects_root)))
        {
            for o in listing(self.projects_root).unwrap_or_default() {
                let olen = o.chars().count();
                if rest.starts_with(&format!("{}-", enc_name(&o)))
                    && rest.chars().count() > olen + 1
                {
                    let repo: String = rest.chars().skip(olen + 1).collect();
                    let name = format!("{o}/{repo}");
                    let basis = "path, not registered; checkout not on disk";
                    return self.row(name, Some(&o), &repo, "", basis);
                }
            }
        }
        if let Some(r) = &real
            && !(inside("/private/tmp", r) || inside("/private/var", r))
        {
            let b = basename(r);
            let name = if b.is_empty() {
                r.clone()
            } else {
                b.to_owned()
            };
            return Ok(bare(
                name,
                "path, not registered; outside the projects root",
            ));
        }
        if real.is_some() || TEMP_PREFIXES.iter().any(|(p, _)| d.starts_with(p)) {
            return Ok(bare(temp_name(d, real.as_deref()), "OS temp dir"));
        }
        let s: Vec<char> = d.trim_matches('-').chars().collect();
        let tail: String = s[s.len().saturating_sub(40)..].iter().collect();
        let tail = if tail.is_empty() { d.to_owned() } else { tail };
        Ok(bare(
            format!("unresolved: {tail}"),
            "unresolved: directory not found on disk",
        ))
    }
}
