//! The daemon's scope gate on the RPC router (#14699).
//!
//! Why: one check every request passes before any handler — the `tools/call`
//! envelope, a bare tool name and every `memory.*` method — with the caller
//! resolved from the peer pid the server read at accept (a value, never a
//! task-local read in a spawned task).
//! What: [`ScopeAdmission`] implements trusty-common's `RpcAdmission`. It
//! classifies the call ([`super::table`]), resolves the caller once, judges
//! every palace the call names on its alias-resolved id before the palace
//! opens, writes the audit, and in enforce mode refuses with
//! [`super::ScopeDenied`]. In enforce mode a Bound caller that omits the
//! palace gets its own, and its `memory_recall_all` is narrowed to its own and
//! granted palaces through [`SCOPE_PALACES_ARG`]. mm-T0q: a Bound caller's
//! `memory_recall_all` is allowed only after a real miss on its own selected
//! palace ([`RecallSequence`]); the gate tags its recalls of that palace
//! with [`SCOPE_SESSION_ARG`] so the handler records the outcome. Apart from
//! that internal tag, report mode changes no request.
//! Test: `scope::tests` (`bound_*`, `recall_all_*`, `every_path_*`).

use std::sync::Arc;

use async_trait::async_trait;
use futures::StreamExt as _;
use serde_json::{Value, json};
use trusty_common::uds::server::{RequestPeer, RpcAdmission, RpcError};

use super::{
    Access, Binding, CallerClass, CallerScope, Decision, RecallSequence, Rule, SCOPE_SESSION_ARG,
    ScopeDenied, ScopeEngine, ScopeMode, Verdict, classify_method, classify_tool,
};

/// The argument the gate sets on a narrowed `memory_recall_all`: the palace
/// ids it may search. Removed from every caller's arguments first, so only
/// the gate sets it.
pub const SCOPE_PALACES_ARG: &str = "_scope_palaces";

/// How many grant checks a narrowed `memory_recall_all` runs at once.
const GRANT_CHECK_CONCURRENCY: usize = 8;

/// The tools whose recall folds in the configured rulings palaces (F8).
const RULINGS_TOOLS: &[&str] = &["memory_recall", "memory_recall_deep"];

/// The scope gate.
pub struct ScopeAdmission {
    engine: Arc<ScopeEngine>,
    default_palace: Option<String>,
    rulings: Vec<String>,
    sequence: Arc<RecallSequence>,
}

impl ScopeAdmission {
    /// A gate over `engine`, with the daemon's `--palace` default and its
    /// configured rulings palaces.
    pub fn new(
        engine: Arc<ScopeEngine>,
        default_palace: Option<String>,
        rulings: Vec<String>,
    ) -> Self {
        Self {
            engine,
            default_palace,
            rulings,
            sequence: Arc::default(),
        }
    }

    /// Share `sequence` with the recall handlers (mm-T0q); the daemon passes
    /// its `AppState`'s.
    pub fn with_sequence(mut self, sequence: Arc<RecallSequence>) -> Self {
        self.sequence = sequence;
        self
    }

    /// The recall order this gate reads.
    pub fn sequence(&self) -> &Arc<RecallSequence> {
        &self.sequence
    }

    /// Judge one classified call; `Err` only in enforce mode.
    ///
    /// Why: see the module docs.
    /// What: an unclassified name is denied. `Global` is External only.
    /// `Inbox` is denied only for Unknown. `Palace` and `RecallAll` are below.
    /// Test: `every_path_denies_a_bound_caller_a_foreign_palace`.
    pub async fn judge(
        &self,
        scope: &CallerScope,
        label: &str,
        rule: Option<Rule>,
        args: &mut Value,
    ) -> Result<(), ScopeDenied> {
        let refuse_method = || ScopeDenied::Method {
            method: label.to_string(),
        };
        let rule = match rule {
            None => {
                let verdict = self.engine.conclude(
                    scope,
                    label,
                    None,
                    &Decision::deny("unclassified method"),
                );
                return refuse(verdict, refuse_method);
            }
            Some(Rule::Open | Rule::Envelope) => return Ok(()),
            Some(rule) => rule,
        };
        match rule {
            Rule::Palace {
                keys,
                access,
                default,
                creates,
            } => {
                self.judge_palaces(scope, label, args, (keys, access, default, creates))
                    .await
            }
            Rule::Inbox { key } => self.judge_inbox(scope, label, args, key),
            Rule::RecallAll => self.judge_recall_all(scope, label, args).await,
            Rule::Global(_) => {
                let decision = match &scope.class {
                    CallerClass::External { .. } => Decision::allow("external: full access (D73)"),
                    CallerClass::Bound(_) => Decision::deny("daemon-wide data"),
                    CallerClass::Unknown(reason) => Decision::deny(format!("unknown: {reason}")),
                };
                refuse(
                    self.engine.conclude(scope, label, None, &decision),
                    refuse_method,
                )
            }
            Rule::Open | Rule::Envelope => Ok(()),
        }
    }

    async fn judge_palaces(
        &self,
        scope: &CallerScope,
        label: &str,
        args: &mut Value,
        (keys, access, default, creates): (&[&str], Access, bool, bool),
    ) -> Result<(), ScopeDenied> {
        let mut named: Vec<String> = keys
            .iter()
            .filter_map(|key| args.get(*key).and_then(Value::as_str).map(str::to_string))
            .collect();
        if named.is_empty() {
            match self.fallback_palace(scope, args, keys, default) {
                Ok(Some(palace)) => named.push(palace),
                Ok(None) => return Ok(()),
                Err(decision) => {
                    let verdict = self.engine.conclude(scope, label, None, &decision);
                    return refuse(verdict, || ScopeDenied::Method {
                        method: label.to_string(),
                    });
                }
            }
        }
        // mm-T0r: the recall is tagged only when every palace it reaches is
        // allowed and is the session's own selected palace.
        let mut own_and_allowed = true;
        for requested in named {
            let canonical = self.engine.canonical_palace(&requested);
            let decision = self.engine.decide(scope, &canonical, access, creates).await;
            let verdict = self
                .engine
                .conclude(scope, label, Some(&canonical), &decision);
            own_and_allowed &= verdict == Verdict::Allow && self.is_own_palace(scope, &canonical);
            refuse(verdict, || ScopeDenied::Palace { requested })?;
        }
        self.audit_rulings(scope, label);
        if own_and_allowed {
            self.tag_session(scope, label, args);
        }
        Ok(())
    }

    /// Whether `canonical` is a Bound caller's own selected palace.
    fn is_own_palace(&self, scope: &CallerScope, canonical: &str) -> bool {
        matches!(&scope.class, CallerClass::Bound(binding)
            if self.engine.canonical_palace(&binding.palace_id) == canonical)
    }

    /// Tag a Bound caller's recall of its own selected palace with its tm
    /// session, so the handler records the outcome for [`RecallSequence`]
    /// (mm-T0q). A recall of a granted palace, or an out-of-scope one (allowed
    /// only in report mode), is not tagged: its miss says nothing about the
    /// selected palace, so it must not open the widen (mm-T0r).
    /// Test: `the_gate_tags_a_bound_recall_and_strips_a_forged_tag`,
    /// `a_miss_on_a_granted_palace_does_not_widen`.
    fn tag_session(&self, scope: &CallerScope, label: &str, args: &mut Value) {
        let tool = label.strip_prefix("tools/call:").unwrap_or(label);
        if let (true, CallerClass::Bound(binding)) = (RULINGS_TOOLS.contains(&tool), &scope.class) {
            set_arg(args, SCOPE_SESSION_ARG, json!(binding.session_id));
        }
    }

    /// The palace a call that names none reaches, or why it is out of scope.
    ///
    /// What: a rule without a default touches no palace (`Ok(None)`, audited
    /// as allowed unless Unknown). With a default, enforce mode gives a Bound
    /// caller its own palace, written into `args`; otherwise the daemon's
    /// `--palace` default, and with none the handler answers an error or an
    /// index of palaces, which only External may read.
    fn fallback_palace(
        &self,
        scope: &CallerScope,
        args: &mut Value,
        keys: &[&str],
        default: bool,
    ) -> Result<Option<String>, Decision> {
        if !default {
            if let CallerClass::Unknown(reason) = &scope.class {
                return Err(Decision::deny(format!("unknown: {reason}")));
            }
            return Ok(None);
        }
        if let (CallerClass::Bound(binding), ScopeMode::Enforce) =
            (&scope.class, self.engine.mode())
        {
            set_arg(args, keys[0], json!(binding.palace_id));
            return Ok(Some(binding.palace_id.clone()));
        }
        if let Some(palace) = &self.default_palace {
            return Ok(Some(palace.clone()));
        }
        match &scope.class {
            CallerClass::External { .. } => Ok(None),
            CallerClass::Bound(_) => Err(Decision::deny(
                "no palace named; the handler may list palaces",
            )),
            CallerClass::Unknown(reason) => Err(Decision::deny(format!("unknown: {reason}"))),
        }
    }

    fn judge_inbox(
        &self,
        scope: &CallerScope,
        label: &str,
        args: &Value,
        key: &str,
    ) -> Result<(), ScopeDenied> {
        let requested = args.get(key).and_then(Value::as_str).map(str::to_string);
        let canonical = requested
            .as_deref()
            .map(|p| self.engine.canonical_palace(p));
        let decision = match &scope.class {
            CallerClass::Unknown(reason) => Decision::deny(format!("unknown: {reason}")),
            _ => Decision::allow("inbox append (F8)"),
        };
        let verdict = self
            .engine
            .conclude(scope, label, canonical.as_deref(), &decision);
        refuse(verdict, || match requested {
            Some(requested) => ScopeDenied::Palace { requested },
            None => ScopeDenied::Method {
                method: label.to_string(),
            },
        })
    }

    async fn judge_recall_all(
        &self,
        scope: &CallerScope,
        label: &str,
        args: &mut Value,
    ) -> Result<(), ScopeDenied> {
        // mm-T0q: a Bound caller widens only after a real miss on its own
        // selected palace; access rights are unchanged (own and granted).
        let decision = match (&scope.class, self.engine.mode()) {
            (CallerClass::External { .. }, _) => Decision::allow("external: full access (D73)"),
            (CallerClass::Unknown(reason), _) => Decision::deny(format!("unknown: {reason}")),
            (CallerClass::Bound(binding), _) if !self.sequence.may_widen(&binding.session_id) => {
                Decision::deny("widen before a miss: recall the selected palace first")
            }
            (CallerClass::Bound(_), ScopeMode::Report) => {
                Decision::allow("widen after a miss; report mode does not narrow")
            }
            (CallerClass::Bound(binding), ScopeMode::Enforce) => {
                let palaces = self.scoped_palaces(binding).await;
                let reason = format!(
                    "widen after a miss: narrowed to {} own or granted palaces",
                    palaces.len()
                );
                set_arg(args, SCOPE_PALACES_ARG, json!(palaces));
                Decision::allow(reason)
            }
        };
        let verdict = self.engine.conclude(scope, label, None, &decision);
        refuse(verdict, || ScopeDenied::Method {
            method: label.to_string(),
        })
    }

    /// The Bound session's own palace and every palace tm grants it to read.
    async fn scoped_palaces(&self, binding: &Binding) -> Vec<String> {
        let own = self.engine.canonical_palace(&binding.palace_id);
        let others: Vec<String> = std::fs::read_dir(self.engine.registry_dir())
            .map(|dir| {
                dir.filter_map(Result::ok)
                    .filter(|e| e.path().join("palace.json").is_file())
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|id| *id != own)
                    .collect()
            })
            .unwrap_or_default();
        let source = self.engine.source();
        let granted: Vec<String> = futures::stream::iter(others)
            .map(|id| async move {
                let grant = source
                    .grant_check(&binding.session_id, &id, Access::Read)
                    .await;
                grant.is_ok_and(|g| g.allowed).then_some(id)
            })
            .buffer_unordered(GRANT_CHECK_CONCURRENCY)
            .filter_map(|id| async move { id })
            .collect()
            .await;
        let mut palaces = vec![own];
        palaces.extend(granted);
        palaces.sort_unstable();
        palaces
    }

    /// One allowed audit line per configured rulings palace a recall reads.
    fn audit_rulings(&self, scope: &CallerScope, label: &str) {
        let tool = label.strip_prefix("tools/call:").unwrap_or(label);
        if !RULINGS_TOOLS.contains(&tool) {
            return;
        }
        let decision = Decision::allow("rulings fold-in (daemon config, F8)");
        for palace in &self.rulings {
            self.engine
                .conclude(scope, &format!("{label}#rulings"), Some(palace), &decision);
        }
    }
}

#[async_trait]
impl RpcAdmission for ScopeAdmission {
    async fn admit(
        &self,
        peer: Option<RequestPeer>,
        method: &str,
        params: &mut Value,
    ) -> Result<(), RpcError> {
        let (label, rule, args) = match classify_method(method) {
            Some(Rule::Envelope) => {
                let tool = params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let label = format!("tools/call:{tool}");
                let rule = classify_tool(tool);
                (label, rule, envelope_args(params))
            }
            rule => (method.to_string(), rule, params),
        };
        if let Some(object) = args.as_object_mut() {
            object.remove(SCOPE_PALACES_ARG);
            object.remove(SCOPE_SESSION_ARG);
        }
        if rule == Some(Rule::Open) {
            return Ok(());
        }
        let scope = self
            .engine
            .resolve(peer.map(|p| p.pid), peer.map(|p| p.accepted_at))
            .await;
        self.judge(&scope, &label, rule, args)
            .await
            .map_err(|denied| denied.to_rpc_error())
    }
}

/// `Err` for a `Deny` verdict, else `Ok`.
fn refuse(verdict: Verdict, denied: impl FnOnce() -> ScopeDenied) -> Result<(), ScopeDenied> {
    match verdict {
        Verdict::Deny => Err(denied()),
        Verdict::Allow | Verdict::WouldDeny => Ok(()),
    }
}

/// The `arguments` of a `tools/call` envelope (`null` when absent, which the
/// dispatcher reads the same way); a non-object envelope is returned whole.
fn envelope_args(params: &mut Value) -> &mut Value {
    match params {
        Value::Object(object) => object.entry("arguments").or_insert(Value::Null),
        other => other,
    }
}

/// Set `key` on `args`, making `args` an object when it is `null`.
fn set_arg(args: &mut Value, key: &str, value: Value) {
    if args.is_null() {
        *args = json!({});
    }
    if let Some(object) = args.as_object_mut() {
        object.insert(key.to_string(), value);
    }
}
