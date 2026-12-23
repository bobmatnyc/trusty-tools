//! `execute`: plan, and when live, carry the plan out step by step (#12287).
//!
//! Why: a live run must do exactly what the shown plan said, stop before any
//! change on a refusal, a stale token or (decommission) a wrong typed name,
//! and stop at the first failed step with nothing later run.
//! What: [`execute`] and the step bodies `do_sync` (push new or ahead
//! branches and missing tags, never forced; remove clean worktrees),
//! `do_verify` (every branch and tag on the remote at the same SHA),
//! `do_memory`, `do_search` (re-checks the roots right before removing),
//! `do_dir` (rename, or delete), `do_registry` and `do_ledger`. A step's
//! exception is reported as `FAIL <kind>: <msg>`.
//! Test: `lifecycle_cases_match_the_goldens`, `tests/lifecycle_fail_closed.rs`.

use serde_json::{Map, Value, json};

use super::facts::{lines, search_hits};
use super::memory::{archive_palace, rmtree};
use super::model::{Plan, refusal};
use super::pyos::{basename, cut, dirname, last_line, lexists, utc_stamp};
use super::state::{append_ledger, load_state, save_state};
use super::{Ctx, LifecycleError, build_plan};

/// A step's result: `Ok(detail)` (`"ok"` keeps the planned detail), or the
/// `FAIL` text without its prefix.
type StepResult = Result<String, String>;

/// `execute(ctx, verb, ref, live, token, confirm_name)`.
///
/// # Errors
/// An exception raised while planning (a step's exception fails the step).
pub fn execute(
    ctx: &mut Ctx,
    verb: &str,
    reference: &str,
    live: bool,
    token: Option<&str>,
    confirm_name: Option<&str>,
) -> Result<Plan, LifecycleError> {
    let mut plan = build_plan(ctx, verb, reference)?;
    plan.live = Some(live);
    plan.ok = Some(plan.refusals.is_empty());
    plan.done = Some(Vec::new());
    if !live || !plan.refusals.is_empty() {
        return Ok(plan);
    }
    if let Some(t) = token
        && Some(t) != plan.token.as_deref()
    {
        plan.refusals.push(refusal(
            "plan-changed",
            "the project changed since the plan was shown; review the new plan",
        ));
        plan.ok = Some(false);
        return Ok(plan);
    }
    if verb == "decommission" {
        let typed = crate::pystr::strip(confirm_name.unwrap_or("")).to_lowercase();
        let alias = plan.alias.clone().unwrap_or_default().to_lowercase();
        let label = plan.label.to_lowercase();
        let last = label.rsplit('/').next().unwrap_or("").to_owned();
        if typed != label && typed != alias && typed != last {
            plan.refusals.push(refusal(
                "name-not-confirmed",
                format!(
                    "decommission needs the project name typed exactly: {}",
                    plan.label
                ),
            ));
            plan.ok = Some(false);
            return Ok(plan);
        }
    }
    for i in 0..plan.steps.len() {
        if matches!(plan.steps[i].status.as_str(), "skipped" | "info") {
            (ctx.on_step)(&plan.steps[i]);
            continue;
        }
        plan.steps[i].status = "running".into();
        (ctx.on_step)(&plan.steps[i]);
        let name = plan.steps[i].step.clone();
        let res = run_step(ctx, &mut plan, &name, verb)
            .unwrap_or_else(|e| Err(format!("{}: {}", e.kind, cut(&e.msg, 200))));
        match res {
            Err(why) => {
                let s = &mut plan.steps[i];
                (s.status, s.detail) = ("failed".into(), why);
                plan.ok = Some(false);
                (ctx.on_step)(&plan.steps[i]);
                break;
            }
            Ok(detail) => {
                let s = &mut plan.steps[i];
                s.status = "ok".into();
                if !detail.is_empty() && detail != "ok" {
                    s.detail = detail;
                }
                if let Some(d) = plan.done.as_mut() {
                    d.push(name);
                }
                (ctx.on_step)(&plan.steps[i]);
            }
        }
    }
    Ok(plan)
}

fn run_step(
    ctx: &Ctx,
    plan: &mut Plan,
    name: &str,
    verb: &str,
) -> Result<StepResult, LifecycleError> {
    match name {
        "preflight" => Ok(Ok("ok".into())),
        "sync" => do_sync(ctx, plan),
        "verify-remote" => do_verify(ctx, plan),
        "memory" => do_memory(ctx, plan),
        "search" => do_search(ctx, plan),
        "directory" => do_dir(plan, verb),
        "registry" => do_registry(ctx, plan, verb),
        "ledger" => do_ledger(ctx, plan, verb),
        other => Err(LifecycleError::new(
            "KeyError",
            crate::pystr::py_repr(other),
        )),
    }
}

fn root_of(plan: &Plan) -> Result<String, LifecycleError> {
    plan.root
        .clone()
        .ok_or_else(|| LifecycleError::new("TypeError", "the plan has no root"))
}

fn target_of(plan: &Plan) -> Result<String, LifecycleError> {
    plan.target
        .clone()
        .ok_or_else(|| LifecycleError::new("TypeError", "the plan has no target"))
}

fn do_sync(ctx: &Ctx, plan: &Plan) -> Result<StepResult, LifecycleError> {
    let (p, root, f) = (&ctx.ports, root_of(plan)?, &plan.facts);
    let cfg = f.gh_config_dir.clone().flatten();
    let pb = f.push_branches.clone().unwrap_or_default();
    let pt = f.push_tags.clone().unwrap_or_default();
    let wts = f.worktrees.clone().unwrap_or_default();
    for (b, kind) in &pb {
        let args: Vec<&str> = if kind == "new" {
            vec!["push", "-u", "origin", b]
        } else {
            vec!["push", "origin", b]
        };
        let r = p.git_net(&root, &args, cfg.as_deref())?;
        if r.code != 0 {
            return Ok(Err(format!("push {b}: {}", last_line(&r.err, r.code))));
        }
    }
    for t in &pt {
        let spec = format!("refs/tags/{t}:refs/tags/{t}");
        let r = p.git_net(&root, &["push", "origin", &spec], cfg.as_deref())?;
        if r.code != 0 {
            return Ok(Err(format!("push tag {t}: {}", last_line(&r.err, r.code))));
        }
    }
    for w in &wts {
        // Clean only: no --force.
        let r = p.git(&root, &["worktree", "remove", w])?;
        if r.code != 0 {
            return Ok(Err(format!(
                "worktree remove {w}: {}",
                last_line(&r.err, r.code)
            )));
        }
    }
    Ok(Ok(format!(
        "pushed {} branch(es), {} tag(s); removed {} worktree(s)",
        pb.len(),
        pt.len(),
        wts.len()
    )))
}

fn do_verify(ctx: &Ctx, plan: &Plan) -> Result<StepResult, LifecycleError> {
    let f = &plan.facts;
    let r = ctx.ports.git_net(
        &root_of(plan)?,
        &["ls-remote", "--heads", "--tags", "origin"],
        f.gh_config_dir.clone().flatten().as_deref(),
    )?;
    if r.code != 0 {
        return Ok(Err(format!(
            "cannot read the remote: {}",
            last_line(&r.err, r.code)
        )));
    }
    let mut remote = std::collections::BTreeMap::new();
    for l in lines(&r.out) {
        let parts: Vec<&str> = l.split('\t').collect();
        let (Some(sha), Some(name)) = (parts.first(), parts.get(1)) else {
            return Err(LifecycleError::new("IndexError", "list index out of range"));
        };
        remote.insert((*name).to_owned(), (*sha).to_owned());
    }
    let (branches, tags) = (
        f.branches.clone().unwrap_or_default(),
        f.tags.clone().unwrap_or_default(),
    );
    let mut miss: Vec<String> = Vec::new();
    for (b, s) in &branches {
        if remote.get(&format!("refs/heads/{b}")) != Some(s) {
            miss.push(format!("branch {b}"));
        }
    }
    for (t, s) in &tags {
        if remote.get(&format!("refs/tags/{t}")) != Some(s) {
            miss.push(format!("tag {t}"));
        }
    }
    if !miss.is_empty() {
        miss.truncate(10);
        return Ok(Err(format!(
            "not on the remote at the same SHA: {}",
            miss.join(", ")
        )));
    }
    Ok(Ok(format!(
        "all {} branch(es) and {} tag(s) match the remote",
        branches.len(),
        tags.len()
    )))
}

fn do_memory(ctx: &Ctx, plan: &mut Plan) -> Result<StepResult, LifecycleError> {
    let f = &plan.facts;
    let owner = f.owner_dir.clone().unwrap_or_default();
    let repo = f.proj_dir.clone().unwrap_or_default();
    let mut res = Vec::new();
    for (pal, _) in f.palaces.clone().unwrap_or_default() {
        res.push(archive_palace(ctx, &owner, &repo, &pal)?);
    }
    plan.facts.memory = Some(res.clone());
    let line = |r: &Value| {
        format!(
            "{}: {}",
            r["palace"].as_str().unwrap_or(""),
            r["detail"].as_str().unwrap_or("")
        )
    };
    let bad: Vec<String> = res
        .iter()
        .filter(|r| r["status"] == "failed")
        .map(line)
        .collect();
    if !bad.is_empty() {
        return Ok(Err(bad.join("; ")));
    }
    Ok(Ok(res.iter().map(line).collect::<Vec<_>>().join("; ")))
}

fn do_search(ctx: &Ctx, plan: &mut Plan) -> Result<StepResult, LifecycleError> {
    let root = plan.root.clone().unwrap_or_default();
    // The root_path check, again, immediately before the remove.
    let (hit, bad) = search_hits(ctx, &root);
    if let Some(b) = bad.first() {
        return Ok(Err(b.detail.clone()));
    }
    let mut done: Vec<String> = Vec::new();
    for i in hit {
        let (ok, msg) = ctx.ports.search_remove(&i.id)?;
        if !ok {
            plan.facts.indexes_removed = Some(done);
            return Ok(Err(format!("remove index {}: {msg}", i.id)));
        }
        done.push(i.id);
    }
    let shown = if done.is_empty() {
        "none".to_owned()
    } else {
        done.join(", ")
    };
    plan.facts.indexes_removed = Some(done);
    Ok(Ok(format!("removed index(es): {shown}")))
}

fn rename(from: &str, to: &str) -> Result<(), LifecycleError> {
    std::fs::rename(from, to).map_err(|e| {
        let one = LifecycleError::os(&e, from);
        LifecycleError::new(
            &one.kind,
            format!("{} -> {}", one.msg, crate::pystr::py_repr(to)),
        )
    })
}

fn do_dir(plan: &Plan, verb: &str) -> Result<StepResult, LifecycleError> {
    let (root, target) = (root_of(plan)?, plan.target.clone());
    if verb == "restore" {
        let target = target_of(plan)?;
        let parent = dirname(&root);
        std::fs::create_dir_all(&parent).map_err(|e| LifecycleError::os(&e, &parent))?;
        rename(&target, &root)?;
        return Ok(Ok(format!("moved back to {root}")));
    }
    if verb == "archive" {
        let target =
            target.ok_or_else(|| LifecycleError::new("TypeError", "the plan has no target"))?;
        let parent = dirname(&target);
        std::fs::create_dir_all(&parent).map_err(|e| LifecycleError::os(&e, &parent))?;
        if lexists(&target) {
            return Ok(Err(format!("archive target appeared: {target}")));
        }
        rename(&root, &target)?;
        return Ok(Ok(format!("moved to {target}")));
    }
    rmtree(&root)?;
    Ok(Ok(format!("deleted {root}")))
}

fn do_registry(ctx: &Ctx, plan: &Plan, verb: &str) -> Result<StepResult, LifecycleError> {
    let mut d = load_state(&ctx.state)?;
    let alias = plan.alias.clone().unwrap_or_default();
    let file = basename(&ctx.state);
    if verb == "restore" {
        d.remove(&alias);
        save_state(&ctx.state, d)?;
        return Ok(Ok(format!("cleared {alias} from {file}")));
    }
    let f = &plan.facts;
    let no_remote = f.no_remote.unwrap_or(false);
    let st = if verb == "archive" {
        "archived"
    } else {
        "decommissioned"
    };
    let mut e = Map::new();
    e.insert("state".into(), json!(st));
    e.insert("label".into(), json!(plan.label));
    e.insert(
        "owner".into(),
        if no_remote {
            Value::Null
        } else {
            json!(f.owner_dir)
        },
    );
    e.insert("repo".into(), json!(f.proj_dir));
    e.insert("no_remote".into(), json!(no_remote));
    e.insert("original_root".into(), json!(plan.root));
    e.insert("archived_root".into(), json!(plan.target));
    e.insert("remote_url".into(), json!(f.remote_url.clone().flatten()));
    e.insert("at".into(), json!(utc_stamp(ctx.ports.now())));
    d.insert(alias, Value::Object(e));
    save_state(&ctx.state, d)?;
    Ok(Ok(format!("marked {st} in {file}")))
}

fn do_ledger(ctx: &Ctx, plan: &Plan, verb: &str) -> Result<StepResult, LifecycleError> {
    let f = &plan.facts;
    let at = utc_stamp(ctx.ports.now());
    let entry = if verb == "restore" {
        json!({"at": at, "verb": "restore", "project": plan.label, "alias": plan.alias,
               "final_location": plan.root, "restored_from": plan.target})
    } else {
        let mem: Map<String, Value> = f
            .memory
            .clone()
            .unwrap_or_default()
            .iter()
            .map(|m| {
                let path = m
                    .get("path")
                    .filter(|p| p.as_str().is_some_and(|s| !s.is_empty()));
                (
                    m["palace"].as_str().unwrap_or("").to_owned(),
                    path.unwrap_or(&m["status"]).clone(),
                )
            })
            .collect();
        let facts = f.to_value();
        json!({"at": at, "verb": verb, "project": plan.label, "alias": plan.alias,
               "remote_url": facts.get("remote_url").cloned().unwrap_or(Value::Null),
               "no_remote": f.no_remote.unwrap_or(false),
               "branches": facts.get("branches").cloned().unwrap_or(Value::Null),
               "tags": facts.get("tags").cloned().unwrap_or(Value::Null),
               "indexes_removed": f.indexes_removed.clone().unwrap_or_default(),
               "memory_archive": mem,
               "final_location": if verb == "archive" { json!(plan.target) } else { json!("deleted") },
               "original_root": plan.root})
    };
    append_ledger(&ctx.ledger, &entry)?;
    Ok(Ok(format!("appended {}", basename(&ctx.ledger))))
}
