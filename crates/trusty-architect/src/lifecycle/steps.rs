//! The step lists a plan shows: `_describe` and `_plan_restore` (#12287).
//!
//! Why: the owner reads these steps before a live run, and a live run
//! executes exactly them, in this order; split from `plan.rs` for the
//! 500-line cap.
//! What: `describe` (preflight, sync, verify-remote for a decommission,
//! memory, search, directory, registry, ledger) and `plan_restore` (the
//! restore's refusals and steps from the state entry). A step is `refused`
//! when the plan has any refusal, else `planned`, or `skipped`/`info` when
//! there is nothing to do.
//! Test: `lifecycle_cases_match_the_goldens`.

use serde_json::Value;

use super::model::{Facts, Plan, refusal};
use super::pyos::{isdir, lexists};
use super::{LifecycleError, fingerprint};

/// `_describe(plan, verb)`: the step list of an archive or decommission.
pub(crate) fn describe(plan: &mut Plan, verb: &str) {
    let refused = !plan.refusals.is_empty();
    let st = if refused { "refused" } else { "planned" };
    let n = plan.refusals.len();
    plan.step(
        "preflight",
        if refused { "refused" } else { "ok" },
        if refused {
            format!("{n} refusal(s)")
        } else {
            "no live session, clean trees, GitHub reachable".into()
        },
    );
    let f: Facts = plan.facts.clone();
    let pb = f.push_branches.unwrap_or_default();
    let pb = if pb.is_empty() {
        "none".to_owned()
    } else {
        pb.iter()
            .map(|(b, k)| format!("{b} ({k})"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let nw = f.worktrees.as_ref().map_or(0, Vec::len);
    if f.no_remote == Some(true) {
        let extra = if nw > 0 {
            format!("; remove worktrees: {nw}")
        } else {
            String::new()
        };
        plan.step(
            "sync",
            if nw > 0 { st } else { "skipped" },
            format!("skipped: no GitHub source{extra}"),
        );
    } else {
        let pt = f.push_tags.clone().unwrap_or_default();
        let pt = if pt.is_empty() {
            "none".to_owned()
        } else {
            pt.join(", ")
        };
        plan.step(
            "sync",
            st,
            format!("fetch --all --prune; push branches: {pb}; tags: {pt}; remove worktrees: {nw}"),
        );
    }
    if verb == "decommission" {
        plan.step(
            "verify-remote",
            st,
            format!(
                "every one of {} branch(es) and {} tag(s) must be on the remote at the same SHA",
                f.branches.as_ref().map_or(0, |b| b.len()),
                f.tags.as_ref().map_or(0, |t| t.len())
            ),
        );
    }
    let pal = f.palaces.clone().unwrap_or_default();
    if pal.is_empty() {
        plan.step(
            "memory",
            "skipped",
            "skipped: no palace maps to this project",
        );
    } else {
        let names: Vec<&str> = pal.iter().map(|(a, _)| a.as_str()).collect();
        plan.step(
            "memory",
            st,
            format!(
                "copy {} to ~/.trusty-memory/archives/{}/<palace> with manifest; memory archive: pending native feature",
                names.join(", "),
                plan.label
            ),
        );
    }
    let idx = f.indexes.clone().unwrap_or_default();
    if idx.is_empty() {
        plan.step(
            "search",
            "skipped",
            "skipped: no index root is under the project",
        );
    } else {
        let ids: Vec<&str> = idx.iter().map(|i| i.id.as_str()).collect();
        plan.step("search", st, format!("remove index(es) {}", ids.join(", ")));
    }
    let root = plan.root.clone().unwrap_or_default();
    let dir = if verb == "archive" {
        format!(
            "move {root} -> {}",
            plan.target.clone().unwrap_or_else(|| "None".into())
        )
    } else {
        format!("delete {root}")
    };
    plan.step("directory", st, dir);
    let alias = plan.alias.clone().unwrap_or_default();
    let mark = if verb == "archive" {
        "archived"
    } else {
        "decommissioned"
    };
    plan.step(
        "registry",
        st,
        format!(
            "mark {alias} {mark} in local/project-lifecycle.json (tm project has no archive verb)"
        ),
    );
    plan.step("ledger", st, "append local/project-lifecycle.jsonl");
}

fn entry_str(
    entry: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<String>, LifecycleError> {
    match entry.get(key) {
        None => Err(LifecycleError::new("KeyError", crate::pystr::py_repr(key))),
        Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(LifecycleError::new(
            "TypeError",
            format!("{key} is not a string"),
        )),
    }
}

/// `_plan_restore(ctx, plan, row)`.
pub(crate) fn plan_restore(
    mut plan: Plan,
    alias: &str,
    entry: &serde_json::Map<String, Value>,
) -> Result<Plan, LifecycleError> {
    let label = entry_str(entry, "label")?.unwrap_or_else(|| "None".into());
    let original = entry_str(entry, "original_root")?;
    let archived = entry_str(entry, "archived_root")?;
    let state = entry_str(entry, "state")?.unwrap_or_default();
    plan.label = label.clone();
    plan.root = original.clone();
    plan.target = archived.clone();
    let shown = |o: &Option<String>| o.clone().unwrap_or_else(|| "None".into());
    if state != "archived" {
        let remote = match entry.get("remote_url") {
            Some(Value::String(s)) => s.clone(),
            _ => "None".into(),
        };
        plan.refusals.push(refusal(
            "decommissioned",
            format!("{label} was deleted; re-clone {remote} (every SHA is in the ledger)"),
        ));
    } else if !archived.as_deref().is_some_and(isdir) {
        plan.refusals.push(refusal(
            "archive-missing",
            format!("{} no longer exists", shown(&archived)),
        ));
    }
    if original.as_deref().is_some_and(lexists) {
        plan.refusals.push(refusal(
            "root-exists",
            format!("{} already exists", shown(&original)),
        ));
    }
    plan.facts = Facts {
        indexes: Some(Vec::new()),
        palaces: Some(Vec::new()),
        branches: Some(Default::default()),
        tags: Some(Default::default()),
        ..Facts::default()
    };
    let refused = !plan.refusals.is_empty();
    let st = if refused { "refused" } else { "planned" };
    let n = plan.refusals.len();
    plan.step(
        "preflight",
        st,
        if refused {
            format!("{n} refusal(s)")
        } else {
            "archive present, original path free".into()
        },
    );
    plan.step(
        "directory",
        st,
        format!("move {} -> {}", shown(&archived), shown(&original)),
    );
    plan.step(
        "memory",
        "skipped",
        "memory restore: pending native feature (the palace was left in place by archive)",
    );
    plan.step(
        "search",
        "info",
        format!(
            "indexes are not recreated; run `trusty-search index {}` if needed",
            shown(&original)
        ),
    );
    plan.step(
        "registry",
        st,
        format!("clear {alias} from local/project-lifecycle.json"),
    );
    plan.step("ledger", st, "append local/project-lifecycle.jsonl");
    if !refused {
        plan.token = Some(fingerprint(&plan));
    }
    Ok(plan)
}
