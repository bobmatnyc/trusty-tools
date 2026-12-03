//! `build_plan`: the deterministic, read-only plan for a verb on a project (#12287).
//!
//! Why: the owner sees exactly what a live run would do, and every reason it
//! would refuse, before anything changes; the confirm token ties a live run
//! to the plan that was shown.
//! What: [`build_plan`] (resolve, then live sessions, git state, remote and
//! gh, target, memory and search facts, then the step list), `describe` and
//! `plan_restore`. Only `git fetch` writes (remote-tracking refs). The token
//! is set only when nothing refuses. Departures (see the README): an
//! unreadable tmux, git read, pin file or palaces directory refuses, and a
//! detached HEAD whose commit no branch holds refuses as the script meant
//! (git lists the detached HEAD itself, so the script's check never fired).
//! Test: `lifecycle_cases_match_the_goldens`, `lifecycle_departures_hold`.

use serde_json::Value;

use super::facts::{
    Resolved, dirty, git_facts, has_stash, lines, local_refs, resolve, search_hits, worktrees,
};
use super::memory::memory_targets;
use super::model::{Plan, refusal};
use super::ports::Row;
use super::pyos::{dirname, exists, inside, isdir, join, join_all, lexists, realpath};
use super::steps::{describe, plan_restore};
use super::{Ctx, HIDDEN, LifecycleError, NOT_LIVE, fingerprint, state};

/// The live-session refusals: a tmux pane or a live tm session in the root.
fn live_sessions(ctx: &Ctx, plan: &mut Plan, row: &Row, root: &str) {
    match ctx.ports.tmux_paths() {
        Ok(paths) => {
            if let Some(tp) = paths.iter().find(|tp| inside(root, tp)) {
                plan.refusals
                    .push(refusal("live-session", format!("a tmux pane is in {tp}")));
            }
        }
        // #12287: an unreadable tmux refuses instead of reading as "no panes".
        Err(e) => plan.refusals.push(refusal("sessions-unreadable", e)),
    }
    let sessions = match ctx.ports.tm_sessions() {
        Ok(s) => s,
        Err(e) => {
            plan.refusals.push(refusal("sessions-unreadable", e));
            return;
        }
    };
    let shown = |v: Option<&Value>| match v {
        None | Some(Value::Null) => "None".to_owned(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => if *b { "True" } else { "False" }.to_owned(),
        Some(other) => other.to_string(),
    };
    for s in &sessions {
        let state = shown(s.get("state"));
        let st_text = match s.get("state") {
            None => String::new(),
            v => shown(v),
        };
        if s.get("deleted").is_some_and(truthy)
            || NOT_LIVE.contains(&st_text.to_lowercase().as_str())
        {
            continue;
        }
        let by_cwd = s.get("cwd").is_some_and(truthy)
            && s.get("cwd")
                .and_then(Value::as_str)
                .is_some_and(|c| inside(root, c));
        let src = match s.get("source_id") {
            None => String::new(),
            v => shown(v),
        };
        let by_src = row.owner.as_deref().is_some_and(|o| !o.is_empty())
            && src.to_lowercase() == plan.label.to_lowercase();
        if by_cwd || by_src {
            plan.refusals.push(refusal(
                "live-session",
                format!(
                    "tm session {} is {state} (cwd {})",
                    shown(s.get("name")),
                    shown(s.get("cwd"))
                ),
            ));
            break;
        }
    }
}

/// Python truthiness of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// The git-state refusals: repo root, dirty trees, stash, detached heads.
fn git_state(
    ctx: &Ctx,
    plan: &mut Plan,
    root: &str,
) -> Result<Vec<super::facts::Worktree>, LifecycleError> {
    let p = &ctx.ports;
    let top = crate::pystr::strip(&p.git(root, &["rev-parse", "--show-toplevel"])?.out).to_owned();
    if !top.is_empty() && realpath(&top) != root {
        plan.refusals.push(refusal(
            "not-a-repo-root",
            format!("{root} is not the top of a git work tree"),
        ));
    } else if p.git(root, &["rev-parse", "--git-dir"])?.code != 0 {
        plan.refusals.push(refusal(
            "not-a-repo-root",
            format!("{root} is not a git repository"),
        ));
    }
    let wts = worktrees(ctx, root, &mut plan.refusals)?;
    let mut places = vec![root.to_owned()];
    places.extend(wts.iter().map(|w| w.path.clone()));
    for wh in places {
        let d = dirty(ctx, &wh, &mut plan.refusals)?;
        if !d.is_empty() {
            let shown: Vec<&str> = d.iter().take(6).map(|x| crate::pystr::strip(x)).collect();
            let more = if d.len() > 6 { " ..." } else { "" };
            plan.refusals.push(refusal(
                "dirty-tree",
                format!("{wh}: {} uncommitted: {}{more}", d.len(), shown.join(", ")),
            ));
        }
    }
    if has_stash(ctx, root, &mut plan.refusals)? {
        plan.refusals.push(refusal(
            "stash",
            format!("git stash list is not empty in {root}"),
        ));
    }
    if p.git(root, &["symbolic-ref", "-q", "HEAD"])?.code != 0 {
        let out = p
            .git(
                root,
                &["branch", "--contains", "HEAD", "--format=%(refname:short)"],
            )?
            .out;
        // #12287: git lists the detached HEAD itself as "(HEAD detached ...)";
        // the script counted it as a branch, so this refusal never fired.
        if !lines(&out).iter().any(|l| !l.starts_with('(')) {
            plan.refusals.push(refusal(
                "detached-head",
                "HEAD is detached at a commit no branch contains",
            ));
        }
    }
    for w in &wts {
        if w.branch.is_none() {
            plan.refusals.push(refusal(
                "detached-worktree",
                format!("worktree {} is detached", w.path),
            ));
        }
    }
    Ok(wts)
}

/// The remote and gh facts and refusals.
fn remote_facts(
    ctx: &Ctx,
    plan: &mut Plan,
    row: &Row,
    root: &str,
    verb: &str,
) -> Result<(), LifecycleError> {
    let p = &ctx.ports;
    let url = crate::pystr::strip(&p.git(root, &["remote", "get-url", "origin"])?.out).to_owned();
    let has_src = row.owner.as_deref().is_some_and(|o| !o.is_empty()) && !url.is_empty();
    let cfg = if has_src {
        p.gh_config_dir(
            row.owner.as_deref(),
            p.record_config_dir(&row.name)?.as_deref(),
        )
    } else {
        None
    };
    let bad = if has_src {
        p.remote_ok(&url, &plan.label)
    } else {
        None
    };
    if !has_src {
        let (b, t) = local_refs(ctx, root, &mut plan.refusals)?;
        let f = &mut plan.facts;
        (f.branches, f.tags) = (Some(b), Some(t));
        (f.push_branches, f.push_tags) = (Some(Vec::new()), Some(Vec::new()));
        if verb == "decommission" {
            plan.refusals
                .push(refusal("no-github-source", "no GitHub source"));
        }
    } else if let Some(bad) = bad {
        plan.refusals.push(refusal("no-github-remote", bad));
    } else if let Some(c) = cfg.as_deref().filter(|c| !c.is_empty()) {
        let (ok, msg) = p.gh_reach(&plan.label, c)?;
        if !ok {
            plan.refusals.push(refusal(
                "gh-unreachable",
                format!("gh cannot reach {} with {c}: {msg}", plan.label),
            ));
        } else if let Some(((b, t), (pb, pt))) = git_facts(ctx, root, Some(c), &mut plan.refusals)?
        {
            let f = &mut plan.facts;
            (f.branches, f.tags, f.push_branches, f.push_tags) =
                (Some(b), Some(t), Some(pb), Some(pt));
        }
    } else {
        plan.refusals.push(refusal(
            "no-gh-account",
            format!(
                "no GH_CONFIG_DIR mapping for owner {} (instance-github-accounts)",
                row.owner.as_deref().unwrap_or("None")
            ),
        ));
    }
    plan.facts.remote_url = Some((!url.is_empty()).then_some(url));
    plan.facts.no_remote = Some(!has_src);
    plan.facts.gh_config_dir = Some(cfg);
    Ok(())
}

/// The target, delete-safety, memory and search facts.
fn target_facts(
    ctx: &Ctx,
    plan: &mut Plan,
    row: &Row,
    root: &str,
    verb: &str,
) -> Result<(), LifecycleError> {
    let owner_dir = plan.facts.owner_dir.clone().unwrap_or_default();
    let proj_dir = plan.facts.proj_dir.clone().unwrap_or_default();
    if verb == "archive" {
        let target = join_all(&ctx.archive_root, &[&owner_dir, &proj_dir]);
        if lexists(&target) {
            plan.refusals.push(refusal(
                "target-exists",
                format!("archive target {target} already exists"),
            ));
        }
        let mut anc = target.clone();
        while !exists(&anc) {
            anc = dirname(&anc);
        }
        use std::os::unix::fs::MetadataExt;
        let dev = |p: &str| {
            std::fs::metadata(p)
                .map(|m| m.dev())
                .map_err(|e| LifecycleError::os(&e, p))
        };
        if dev(&anc)? != dev(root)? {
            plan.refusals.push(refusal(
                "different-filesystem",
                format!("{anc} is on another filesystem than {root}; the move would not be atomic"),
            ));
        }
        plan.target = Some(target);
    } else {
        let home = std::env::var("HOME").unwrap_or_default();
        if root == home
            || root == "/"
            || root.matches('/').count() < 3
            || !exists(&join(root, ".git"))
        {
            plan.refusals.push(refusal(
                "unsafe-delete",
                format!("{root} is not a safe delete target"),
            ));
        }
    }
    let palaces = match memory_targets(ctx, row) {
        Ok(p) => p,
        Err(r) => {
            plan.refusals.push(r);
            Vec::new()
        }
    };
    for (pal, _) in &palaces {
        let d = join_all(&ctx.memory_root, &[&owner_dir, &proj_dir, pal]);
        if lexists(&d) {
            plan.refusals.push(refusal(
                "memory-archive-exists",
                format!("memory archive {d} already exists"),
            ));
        }
    }
    plan.facts.palaces = Some(palaces);
    let (hit, bad) = search_hits(ctx, root);
    plan.facts.indexes = Some(hit);
    plan.refusals.extend(bad);
    Ok(())
}

/// `build_plan(ctx, verb, ref)`.
///
/// # Errors
/// An exception the script would raise (an unreadable registry or state
/// file, a git that cannot be started).
pub fn build_plan(ctx: &Ctx, verb: &str, reference: &str) -> Result<Plan, LifecycleError> {
    let mut plan = Plan::new(verb, reference);
    let row = match resolve(ctx, reference, verb)? {
        Err(r) => {
            plan.refusals.push(r);
            return Ok(plan);
        }
        Ok(Resolved::Archived(alias, entry)) => {
            plan.alias = Some(alias.clone());
            return plan_restore(plan, &alias, &entry);
        }
        Ok(Resolved::Registered(row)) => row,
    };
    plan.alias = Some(row.name.clone());
    let has_owner = row.owner.as_deref().is_some_and(|o| !o.is_empty());
    plan.label = if has_owner {
        format!(
            "{}/{}",
            row.owner.as_deref().unwrap_or(""),
            row.repo.as_deref().unwrap_or("None")
        )
    } else {
        row.name.clone()
    };
    let Some(root) = row.path.clone().filter(|p| !p.is_empty() && isdir(p)) else {
        let shown = row
            .path
            .clone()
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "(none in project-paths.json)".into());
        plan.refusals.push(refusal(
            "root-missing",
            format!("registered root {shown} does not exist"),
        ));
        return Ok(plan);
    };
    let root = realpath(&root);
    plan.root = Some(root.clone());
    let st = state::load_state(&ctx.state)?;
    if let Some(s) = st
        .get(&row.name)
        .and_then(state::entry_state)
        .filter(|s| HIDDEN.contains(s))
    {
        plan.refusals.push(refusal(
            "already-archived",
            format!("{} is already {s}", row.name),
        ));
    }
    live_sessions(ctx, &mut plan, &row, &root);
    let wts = git_state(ctx, &mut plan, &root)?;
    plan.facts.worktrees = Some(wts.iter().map(|w| w.path.clone()).collect());
    plan.facts.indexes = Some(Vec::new());
    plan.facts.palaces = Some(Vec::new());
    plan.facts.owner_dir = Some(
        row.owner
            .clone()
            .filter(|o| !o.is_empty())
            .unwrap_or_else(|| "_no-github".into()),
    );
    plan.facts.proj_dir = Some(
        row.repo
            .clone()
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| row.name.clone()),
    );
    remote_facts(ctx, &mut plan, &row, &root, verb)?;
    target_facts(ctx, &mut plan, &row, &root, verb)?;
    describe(&mut plan, verb);
    if plan.refusals.is_empty() {
        plan.token = Some(fingerprint(&plan));
    }
    Ok(plan)
}
