//! The plan record and its JSON, as `project_lifecycle.py` builds it (#12287).
//!
//! Why: `--json` prints the plan dict and the confirm token hashes part of
//! it, so the port keeps the dict's keys, including which are absent.
//! What: [`Plan`] (the plan dict), [`Step`], [`Refusal`], [`Facts`] (the
//! `facts` dict: every key optional because the script adds them as it
//! goes), [`Plan::to_value`] and [`fingerprint`] (`_fingerprint`).
//! Test: `lifecycle_cases_match_the_goldens` (every plan's `--json` text and token).

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::ports::Index;

/// `{"code", "detail"}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The refusal code (`dirty-tree`, `live-session`, ...).
    pub code: String,
    /// The text shown to the owner.
    pub detail: String,
}

/// `_ref(code, detail)`.
pub(crate) fn refusal(code: &str, detail: impl Into<String>) -> Refusal {
    Refusal {
        code: code.to_owned(),
        detail: detail.into(),
    }
}

/// `{"step", "status", "detail"}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// The step name.
    pub step: String,
    /// `ok`, `refused`, `planned`, `skipped`, `info`, `running` or `failed`.
    pub status: String,
    /// What it does or did.
    pub detail: String,
}

/// The `facts` dict. `None` is a key the script never set on this plan.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Facts {
    /// `remote_url` (outer `None`: absent; inner `None`: JSON null).
    pub remote_url: Option<Option<String>>,
    /// `no_remote`.
    pub no_remote: Option<bool>,
    /// `worktrees`.
    pub worktrees: Option<Vec<String>>,
    /// `indexes`.
    pub indexes: Option<Vec<Index>>,
    /// `palaces`: `(palace, how)`.
    pub palaces: Option<Vec<(String, String)>>,
    /// `owner_dir`.
    pub owner_dir: Option<String>,
    /// `proj_dir`.
    pub proj_dir: Option<String>,
    /// `branches`: name to SHA.
    pub branches: Option<BTreeMap<String, String>>,
    /// `tags`: name to SHA.
    pub tags: Option<BTreeMap<String, String>>,
    /// `push_branches`: `(branch, "new" | "ahead")`.
    pub push_branches: Option<Vec<(String, String)>>,
    /// `push_tags`.
    pub push_tags: Option<Vec<String>>,
    /// `gh_config_dir` (outer `None`: absent).
    pub gh_config_dir: Option<Option<String>>,
    /// `memory`: one record per archived palace.
    pub memory: Option<Vec<Value>>,
    /// `indexes_removed`.
    pub indexes_removed: Option<Vec<String>>,
}

fn opt<T: Into<Value>>(v: Option<T>) -> Value {
    v.map_or(Value::Null, Into::into)
}

fn sha_map(m: &BTreeMap<String, String>) -> Value {
    Value::Object(m.iter().map(|(k, v)| (k.clone(), json!(v))).collect())
}

fn pairs(v: &[(String, String)]) -> Value {
    Value::Array(v.iter().map(|(a, b)| json!([a, b])).collect())
}

fn index_value(i: &Index) -> Value {
    json!({"id": i.id, "roots": i.roots})
}

impl Facts {
    /// The `facts` dict.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        let mut put = |k: &str, v: Option<Value>| {
            if let Some(v) = v {
                m.insert(k.to_owned(), v);
            }
        };
        put("remote_url", self.remote_url.clone().map(opt));
        put("no_remote", self.no_remote.map(Value::Bool));
        put("worktrees", self.worktrees.as_ref().map(|w| json!(w)));
        put(
            "indexes",
            self.indexes
                .as_ref()
                .map(|v| Value::Array(v.iter().map(index_value).collect())),
        );
        put("palaces", self.palaces.as_deref().map(pairs));
        put("owner_dir", self.owner_dir.as_ref().map(|s| json!(s)));
        put("proj_dir", self.proj_dir.as_ref().map(|s| json!(s)));
        put("branches", self.branches.as_ref().map(sha_map));
        put("tags", self.tags.as_ref().map(sha_map));
        put("push_branches", self.push_branches.as_deref().map(pairs));
        put("push_tags", self.push_tags.as_ref().map(|t| json!(t)));
        put("gh_config_dir", self.gh_config_dir.clone().map(opt));
        put("memory", self.memory.clone().map(Value::Array));
        put(
            "indexes_removed",
            self.indexes_removed.as_ref().map(|v| json!(v)),
        );
        Value::Object(m)
    }
}

/// The plan dict `build_plan` returns and `execute` extends.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// `archive`, `decommission` or `restore`.
    pub verb: String,
    /// The reference as given.
    pub reference: String,
    /// `owner/repo`, the alias, or the reference before it resolves.
    pub label: String,
    /// The registry alias once resolved.
    pub alias: Option<String>,
    /// The checkout (resolved), or the original root for a restore.
    pub root: Option<String>,
    /// The archive path (archive), or the archived path (restore).
    pub target: Option<String>,
    /// Every refusal; any one stops a live run before a change.
    pub refusals: Vec<Refusal>,
    /// The steps in run order.
    pub steps: Vec<Step>,
    /// The facts the plan rests on.
    pub facts: Facts,
    /// The confirm token; set only when nothing refuses.
    pub token: Option<String>,
    /// `live`, `ok`, `done`: set by `execute`.
    pub live: Option<bool>,
    /// True when the plan (and a live run) succeeded.
    pub ok: Option<bool>,
    /// The executed steps.
    pub done: Option<Vec<String>>,
}

/// One refusal as JSON.
pub(crate) fn refusal_value(r: &Refusal) -> Value {
    json!({"code": r.code, "detail": r.detail})
}

/// One step as JSON.
pub(crate) fn step_value(s: &Step) -> Value {
    json!({"step": s.step, "status": s.status, "detail": s.detail})
}

impl Plan {
    /// A fresh plan for `verb` on `reference`.
    pub(crate) fn new(verb: &str, reference: &str) -> Self {
        Self {
            verb: verb.to_owned(),
            reference: reference.to_owned(),
            label: reference.to_owned(),
            alias: None,
            root: None,
            target: None,
            refusals: Vec::new(),
            steps: Vec::new(),
            facts: Facts::default(),
            token: None,
            live: None,
            ok: None,
            done: None,
        }
    }

    /// `_step(plan, name, status, detail)`.
    pub(crate) fn step(&mut self, name: &str, status: &str, detail: impl Into<String>) {
        self.steps.push(Step {
            step: name.to_owned(),
            status: status.to_owned(),
            detail: detail.into(),
        });
    }

    /// The plan dict as JSON.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("verb".into(), json!(self.verb));
        m.insert("ref".into(), json!(self.reference));
        m.insert("label".into(), json!(self.label));
        m.insert("alias".into(), opt(self.alias.clone()));
        m.insert("root".into(), opt(self.root.clone()));
        m.insert("target".into(), opt(self.target.clone()));
        m.insert(
            "refusals".into(),
            Value::Array(self.refusals.iter().map(refusal_value).collect()),
        );
        m.insert(
            "steps".into(),
            Value::Array(self.steps.iter().map(step_value).collect()),
        );
        m.insert("facts".into(), self.facts.to_value());
        m.insert("token".into(), opt(self.token.clone()));
        if let Some(l) = self.live {
            m.insert("live".into(), Value::Bool(l));
        }
        if let Some(o) = self.ok {
            m.insert("ok".into(), Value::Bool(o));
        }
        if let Some(d) = &self.done {
            m.insert("done".into(), json!(d));
        }
        Value::Object(m)
    }
}

/// `_fingerprint(plan)`: the first 16 hex of the sha256 of the plan's
/// identity (verb, label, root, target, refs, pushes, index ids, palaces).
pub fn fingerprint(plan: &Plan) -> String {
    let f = &plan.facts;
    let ids: Vec<&str> = f.indexes.iter().flatten().map(|i| i.id.as_str()).collect();
    let pals: Vec<&str> = f.palaces.iter().flatten().map(|p| p.0.as_str()).collect();
    let blob = json!([
        plan.verb,
        plan.label,
        plan.root,
        plan.target,
        f.branches.as_ref().map(sha_map),
        f.tags.as_ref().map(sha_map),
        f.push_branches.as_deref().map(pairs),
        f.push_tags,
        ids,
        pals,
    ]);
    let text = crate::dashboard::canonical::python_dumps(&blob, true);
    crate::sha256::sha256_hex(text.as_bytes())[..16].to_owned()
}
