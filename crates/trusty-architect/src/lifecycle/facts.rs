//! The facts a plan rests on: resolve, git refs and trees, search hits (#12287).
//!
//! Why: `project_lifecycle.py`'s read-only half. A plan is only as safe as
//! these reads, so each one either yields data or a refusal.
//! What: [`resolve`] (registry or state row for a reference), `git_facts`
//! (fetch, then each local branch and tag against the remote), `local_refs`,
//! `worktrees`, `dirty`, `stash` and `search_hits`. Departure: a nonzero exit
//! from `for-each-ref`, `worktree list`, `status` or `stash list` is the
//! `git-unreadable` refusal, where the script read the empty output as "no
//! refs", "no worktrees", "clean" or "no stash" (see the README).
//! Test: `lifecycle_cases_match_the_goldens`, `a_failing_git_read_refuses`.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use super::model::{Refusal, refusal};
use super::ports::{Index, Row};
use super::pyos::{basename, cut, inside, isdir, last_line};
use super::{Ctx, HIDDEN, LifecycleError, state};

/// `_lines(out)`: the non-empty lines.
pub(crate) fn lines(out: &str) -> Vec<&str> {
    crate::pystr::splitlines(out)
        .into_iter()
        .filter(|l| !l.is_empty())
        .collect()
}

/// A resolved reference: a registry row, or a state entry for a restore.
pub(crate) enum Resolved {
    /// From the tm registry.
    Registered(Row),
    /// From the lifecycle state: the alias and its entry.
    Archived(String, Map<String, Value>),
}

/// `resolve(ctx, ref, verb)`: the row, or the refusal.
pub(crate) fn resolve(
    ctx: &Ctx,
    reference: &str,
    verb: &str,
) -> Result<Result<Resolved, Refusal>, LifecycleError> {
    let want = crate::pystr::strip(reference).to_lowercase();
    if verb == "restore" {
        let st = state::load_state(&ctx.state)?;
        let hits: Vec<(&String, &Value)> = st
            .iter()
            .filter(|(a, v)| {
                state::entry_state(v).is_some_and(|s| HIDDEN.contains(&s))
                    && (v
                        .get("label")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_lowercase()
                        == want
                        || a.to_lowercase() == want)
            })
            .collect();
        return Ok(match hits.as_slice() {
            [(a, v)] => Ok(Resolved::Archived(
                (*a).clone(),
                v.as_object().cloned().unwrap_or_default(),
            )),
            [] => Err(refusal(
                "not-archived",
                format!("{reference} is not in {}", basename(&ctx.state)),
            )),
            many => Err(refusal(
                "not-archived",
                format!(
                    "ambiguous: {}",
                    many.iter()
                        .map(|(a, _)| a.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )),
        });
    }
    let mut rows: Vec<Row> = ctx
        .ports
        .registered()?
        .into_iter()
        .filter(|r| {
            let key = match &r.owner {
                Some(o) if !o.is_empty() => {
                    format!("{o}/{}", r.repo.as_deref().unwrap_or("None")).to_lowercase()
                }
                _ => r.name.to_lowercase(),
            };
            key == want
        })
        .collect();
    if rows.len() > 1 {
        let with_path: Vec<Row> = rows
            .iter()
            .filter(|r| r.path.as_deref().is_some_and(|p| !p.is_empty() && isdir(p)))
            .cloned()
            .collect();
        if with_path.len() == 1 {
            rows = with_path;
        }
    }
    Ok(match rows.len() {
        0 => Err(refusal(
            "not-registered",
            format!("{reference} is not in the tm registry (tm project list)"),
        )),
        1 => Ok(Resolved::Registered(rows.remove(0))),
        _ => Err(refusal(
            "ambiguous",
            format!(
                "{reference} matches aliases {}",
                rows.iter()
                    .map(|r| r.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
    })
}

/// #12287: a git read that exited nonzero refuses instead of reading as empty.
fn read_git(
    ctx: &Ctx,
    root: &str,
    args: &[&str],
    r: &mut Vec<Refusal>,
) -> Result<String, LifecycleError> {
    let ran = ctx.ports.git(root, args)?;
    if ran.code != 0 {
        r.push(refusal(
            "git-unreadable",
            format!(
                "git {} failed in {root}: {}",
                args.join(" "),
                cut(&last_line(&ran.err, ran.code), 200)
            ),
        ));
    }
    Ok(ran.out)
}

fn unpack_err(n: usize) -> LifecycleError {
    LifecycleError::new(
        "ValueError",
        format!("not enough values to unpack (expected 2, got {n})"),
    )
}

/// `_local_refs(ctx, root)`: `({branch: sha}, {tag: sha})`.
pub(crate) type Refs = (BTreeMap<String, String>, BTreeMap<String, String>);

/// `_local_refs`, refusing on a failed `for-each-ref`.
pub(crate) fn local_refs(
    ctx: &Ctx,
    root: &str,
    r: &mut Vec<Refusal>,
) -> Result<Refs, LifecycleError> {
    let mut read = |ns: &str| -> Result<BTreeMap<String, String>, LifecycleError> {
        let out = read_git(
            ctx,
            root,
            &[
                "for-each-ref",
                ns,
                "--format=%(objectname) %(refname:short)",
            ],
            r,
        )?;
        let mut m = BTreeMap::new();
        for l in lines(&out) {
            let parts: Vec<&str> = l
                .split(crate::pystr::is_space)
                .filter(|p| !p.is_empty())
                .collect();
            let (Some(sha), Some(name)) = (parts.first(), parts.get(1)) else {
                return Err(LifecycleError::new("IndexError", "list index out of range"));
            };
            m.insert((*name).to_owned(), (*sha).to_owned());
        }
        Ok(m)
    };
    Ok((read("refs/heads")?, read("refs/tags")?))
}

/// `(push_branches, push_tags)` of `_git_facts`.
pub(crate) type Pushes = (Vec<(String, String)>, Vec<String>);

/// `_git_facts`: fetch, then classify each local branch and tag against the
/// remote. `None` when the fetch or `ls-remote` failed (a refusal says so).
pub(crate) fn git_facts(
    ctx: &Ctx,
    root: &str,
    cfg: Option<&str>,
    r: &mut Vec<Refusal>,
) -> Result<Option<(Refs, Pushes)>, LifecycleError> {
    let p = &ctx.ports;
    let ran = p.git_net(root, &["fetch", "--all", "--prune"], cfg)?;
    if ran.code != 0 {
        r.push(refusal(
            "fetch-failed",
            cut(&last_line(&ran.err, ran.code), 200),
        ));
        return Ok(None);
    }
    let ran = p.git_net(root, &["ls-remote", "--heads", "--tags", "origin"], cfg)?;
    if ran.code != 0 {
        r.push(refusal(
            "remote-unreachable",
            cut(&last_line(&ran.err, ran.code), 200),
        ));
        return Ok(None);
    }
    let (mut rh, mut rt) = (BTreeMap::new(), BTreeMap::new());
    for line in lines(&ran.out) {
        let (sha, reference) = line.split_once('\t').ok_or_else(|| unpack_err(1))?;
        if reference.ends_with("^{}") {
            continue;
        }
        let name = reference
            .splitn(3, '/')
            .nth(2)
            .ok_or_else(|| LifecycleError::new("IndexError", "list index out of range"))?;
        let m = if reference.starts_with("refs/heads/") {
            &mut rh
        } else {
            &mut rt
        };
        m.insert(name.to_owned(), sha.to_owned());
    }
    let (local_b, local_t) = local_refs(ctx, root, r)?;
    let (mut push_b, mut push_t) = (Vec::new(), Vec::new());
    for (b, sha) in &local_b {
        let Some(remote) = rh.get(b) else {
            push_b.push((b.clone(), "new".to_owned()));
            continue;
        };
        if remote == sha {
            continue;
        }
        let short = |s: &str| s.chars().take(9).collect::<String>();
        if p.git(root, &["cat-file", "-e", &format!("{remote}^{{commit}}")])?
            .code
            != 0
        {
            r.push(refusal(
                "branch-diverged",
                format!("{b}: remote {} is not in the local clone", short(remote)),
            ));
            continue;
        }
        if p.git(root, &["merge-base", "--is-ancestor", remote, sha])?
            .code
            == 0
        {
            push_b.push((b.clone(), "ahead".to_owned()));
        } else if p
            .git(root, &["merge-base", "--is-ancestor", sha, remote])?
            .code
            == 0
        {
            r.push(refusal(
                "branch-behind",
                format!("{b} is behind origin/{b}; pull or reset it first"),
            ));
        } else {
            r.push(refusal(
                "branch-diverged",
                format!(
                    "{b} has diverged from origin/{b} (local {}, remote {})",
                    short(sha),
                    short(remote)
                ),
            ));
        }
    }
    for (t, sha) in &local_t {
        match rt.get(t) {
            None => push_t.push(t.clone()),
            Some(remote) if remote != sha => r.push(refusal(
                "tag-diverged",
                format!(
                    "tag {t} is {} locally and {} on the remote",
                    sha.chars().take(9).collect::<String>(),
                    remote.chars().take(9).collect::<String>()
                ),
            )),
            Some(_) => {}
        }
    }
    Ok(Some(((local_b, local_t), (push_b, push_t))))
}

/// One linked worktree: its path and branch (`None`: detached).
pub(crate) struct Worktree {
    pub(crate) path: String,
    pub(crate) branch: Option<String>,
}

/// `_worktrees(ctx, root)`: the linked worktrees, the main checkout left out.
pub(crate) fn worktrees(
    ctx: &Ctx,
    root: &str,
    r: &mut Vec<Refusal>,
) -> Result<Vec<Worktree>, LifecycleError> {
    let out = read_git(ctx, root, &["worktree", "list", "--porcelain"], r)?;
    let mut wts = Vec::new();
    let mut cur: Option<Worktree> = None;
    for line in crate::pystr::splitlines(&out)
        .into_iter()
        .chain(std::iter::once(""))
    {
        if let Some(p) = line.strip_prefix("worktree ") {
            cur = Some(Worktree {
                path: p.to_owned(),
                branch: None,
            });
        } else if let (Some(b), Some(c)) = (line.strip_prefix("branch "), cur.as_mut()) {
            c.branch = Some(b.replace("refs/heads/", ""));
        } else if line.is_empty()
            && let Some(c) = cur.take()
        {
            wts.push(c);
        }
    }
    Ok(wts.into_iter().skip(1).collect())
}

/// `_dirty(ctx, path)`: the `status --porcelain` lines.
pub(crate) fn dirty(
    ctx: &Ctx,
    path: &str,
    r: &mut Vec<Refusal>,
) -> Result<Vec<String>, LifecycleError> {
    let out = read_git(ctx, path, &["status", "--porcelain"], r)?;
    Ok(lines(&out).into_iter().map(str::to_owned).collect())
}

/// `git stash list` is not empty.
pub(crate) fn has_stash(
    ctx: &Ctx,
    root: &str,
    r: &mut Vec<Refusal>,
) -> Result<bool, LifecycleError> {
    Ok(!lines(&read_git(ctx, root, &["stash", "list"], r)?).is_empty())
}

/// `_search_hits(ctx, root)`: the indexes wholly under `root`, and a refusal
/// per index that also covers roots outside it.
pub(crate) fn search_hits(ctx: &Ctx, root: &str) -> (Vec<Index>, Vec<Refusal>) {
    let idx = match ctx.ports.search_indexes() {
        Ok(i) => i,
        Err(e) => return (Vec::new(), vec![refusal("search-unreadable", cut(&e, 200))]),
    };
    let (mut hit, mut bad) = (Vec::new(), Vec::new());
    for i in idx {
        let ins: Vec<bool> = i
            .roots
            .iter()
            .filter(|r| !r.is_empty())
            .map(|r| inside(root, r))
            .collect();
        if !ins.is_empty() && ins.iter().all(|b| *b) {
            hit.push(i);
        } else if ins.iter().any(|b| *b) {
            bad.push(refusal(
                "index-shared",
                format!(
                    "index {} also covers roots outside this project: {}",
                    i.id,
                    i.roots.join(", ")
                ),
            ));
        }
    }
    (hit, bad)
}
