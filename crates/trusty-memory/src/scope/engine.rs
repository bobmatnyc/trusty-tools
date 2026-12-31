//! The scope engine: resolve a caller once, decide each palace (#14699).
//!
//! Why: every route of the daemon must make the same decision from the same
//! evidence. mm-T0q: the trusty-memory CLI opens no store, so the daemon's
//! router gate is the only caller; the CLI-side check is gone.
//! What: [`ScopeEngine`] holds the policy, the process table, the binding
//! source, the audit sink and the registry directory aliases resolve under.
//! [`ScopeEngine::resolve`] classifies a pid; [`ScopeEngine::decide`] judges
//! one alias-resolved palace; [`ScopeEngine::conclude`] applies the mode and
//! writes the audit line.
//! Test: `scope::tests`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use trusty_secrets::ancestry::{OsProcessTable, ProcessTable};

use super::{
    Access, AuditRecord, AuditSink, Binding, BindingAnswer, BindingError, BindingSource,
    CallerClass, CallerScope, ChainLink, Decision, FileAudit, ScopeMode, ScopePolicy,
    TmBindingSource, UnknownReason, Verdict, chain,
};

/// How long a tm answer (bound or not) is reused for the same ancestry.
const ANSWER_TTL: Duration = Duration::from_secs(60);
/// How long a failed tm lookup is reused, so a hung tm costs one timeout.
const ERROR_TTL: Duration = Duration::from_secs(10);
/// The cache's bound; past it the cache is cleared.
const CACHE_CAP: usize = 4096;

type Cached = (Instant, Result<BindingAnswer, BindingError>);

/// The engine one daemon decides scope with.
pub struct ScopeEngine {
    policy: ScopePolicy,
    procs: Arc<dyn ProcessTable>,
    source: Arc<dyn BindingSource>,
    audit: Arc<dyn AuditSink>,
    registry_dir: PathBuf,
    cache: parking_lot::Mutex<HashMap<Vec<ChainLink>, Cached>>,
}

impl std::fmt::Debug for ScopeEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScopeEngine")
            .field("policy", &self.policy)
            .field("registry_dir", &self.registry_dir)
            .finish_non_exhaustive()
    }
}

impl ScopeEngine {
    /// An engine over the given parts.
    pub fn new(
        policy: ScopePolicy,
        procs: Arc<dyn ProcessTable>,
        source: Arc<dyn BindingSource>,
        audit: Arc<dyn AuditSink>,
        registry_dir: PathBuf,
    ) -> Self {
        Self {
            policy,
            procs,
            source,
            audit,
            registry_dir,
            cache: parking_lot::Mutex::new(HashMap::new()),
        }
    }

    /// The live engine for a daemon run.
    ///
    /// Why: one constructor, so every daemon reads its policy file and audits
    /// to the same place.
    /// What: the policy from `<data_dir>/scope.toml`, the host process table,
    /// the tm client and `<data_dir>/logs/scope-audit.jsonl`; aliases resolve
    /// under `registry_dir` (the palace root). Logs the mode and the policy
    /// hash, and an unusable policy file as an error.
    /// Test: `policy_defaults_to_report_and_parses_enforce`.
    pub fn live(data_dir: &Path, registry_dir: PathBuf) -> Self {
        let (policy, problem) = ScopePolicy::load(data_dir);
        if let Some(problem) = problem {
            tracing::error!(%problem, "scope policy unusable; running in enforce mode");
        }
        let audit = FileAudit::under(data_dir);
        tracing::info!(
            mode = policy.mode.as_str(),
            policy = %policy.hash(),
            audit = %audit.path().display(),
            "project scope engine"
        );
        let procs: Arc<dyn ProcessTable> = Arc::new(OsProcessTable);
        let source = Arc::new(TmBindingSource::new(&policy, Arc::clone(&procs)));
        Self::new(policy, procs, source, Arc::new(audit), registry_dir)
    }

    /// The mode.
    pub fn mode(&self) -> ScopeMode {
        self.policy.mode
    }

    /// The policy.
    pub fn policy(&self) -> &ScopePolicy {
        &self.policy
    }

    /// The binding source, for grant checks beyond one palace.
    pub(crate) fn source(&self) -> &dyn BindingSource {
        self.source.as_ref()
    }

    /// The directory palace ids and aliases resolve under.
    pub fn registry_dir(&self) -> &Path {
        &self.registry_dir
    }

    /// Classify the process `peer_pid` once.
    ///
    /// Why: Bound only on tm's positive answer for this exact ancestry;
    /// External only for an allowlisted executable with no tm root; Unknown
    /// for everything else, including every failure.
    /// What: walks the chain ([`chain::walk`]), asks the binding source (cached
    /// per chain), checks tm's root is on the chain, else looks for an
    /// allowlisted executable nearest first.
    /// Test: `bound_peer_is_scoped_to_its_own_palace`,
    /// `external_root_without_tm_root_gets_full_access_audited`,
    /// `fail_open_chain_ending_at_pid_1_is_unknown`,
    /// `fail_open_missing_peer_is_unknown`.
    pub async fn resolve(
        &self,
        peer_pid: Option<u32>,
        accepted_at: Option<SystemTime>,
    ) -> CallerScope {
        let class = match peer_pid {
            None => CallerClass::Unknown(UnknownReason::NoPeer),
            Some(pid) => self.classify(pid, accepted_at).await,
        };
        CallerScope { peer_pid, class }
    }

    async fn classify(&self, pid: u32, accepted_at: Option<SystemTime>) -> CallerClass {
        let chain = match chain::walk(self.procs.as_ref(), pid, accepted_at) {
            Ok(chain) => chain,
            Err(reason) => return CallerClass::Unknown(reason),
        };
        match self.lookup(&chain).await {
            Err(e) => CallerClass::Unknown(UnknownReason::Tm(e)),
            Ok(answer) if answer.bound => match bound_from(answer, &chain) {
                Ok(binding) => CallerClass::Bound(binding),
                Err(reason) => CallerClass::Unknown(reason),
            },
            // See #14699, #14843: an unbound answer is what tm gives after a
            // restart or a failed registration, so External also needs a
            // chain with no Claude Code on it.
            Ok(_) => match self.external_root(&chain) {
                Ok(Some(root_pid)) => match self.agent_on(&chain) {
                    Ok(()) => CallerClass::External { root_pid },
                    Err(reason) => CallerClass::Unknown(reason),
                },
                Ok(None) => CallerClass::Unknown(UnknownReason::NoRoot),
                Err(reason) => CallerClass::Unknown(reason),
            },
        }
    }

    /// Refuses a chain that has a Claude Code process on it.
    ///
    /// Why: #14843 — tm answers unbound for a session it lost on restart, and
    /// an agent that starts an allowlisted executable must not gain External
    /// access that way. What: asks [`ProcessTable::is_agent`] for every link;
    /// `true` is [`UnknownReason::AgentOnChain`], an unreadable answer is
    /// [`UnknownReason::AgentUnreadable`]. A detached caller (launchd above
    /// the executable) has no agent on its chain and stays External.
    /// Test: `unbound_chain_with_claude_above_an_external_exe_is_unknown`,
    /// `unreadable_agent_check_is_unknown`,
    /// `known_gap_detached_caller_is_external`.
    fn agent_on(&self, chain: &[ChainLink]) -> Result<(), UnknownReason> {
        for link in chain {
            let pid = link.pid;
            match self.procs.is_agent(pid) {
                Ok(false) => {}
                Ok(true) => return Err(UnknownReason::AgentOnChain { pid }),
                Err(_) => return Err(UnknownReason::AgentUnreadable { pid }),
            }
        }
        Ok(())
    }

    /// tm's answer for `chain`, reused within its TTL.
    async fn lookup(&self, chain: &[ChainLink]) -> Result<BindingAnswer, BindingError> {
        if let Some((at, answer)) = self.cache.lock().get(chain) {
            let ttl = if answer.is_ok() {
                ANSWER_TTL
            } else {
                ERROR_TTL
            };
            if at.elapsed() < ttl {
                return answer.clone();
            }
        }
        let answer = self.source.binding_lookup(chain).await;
        let mut cache = self.cache.lock();
        if cache.len() >= CACHE_CAP {
            cache.clear();
        }
        cache.insert(chain.to_vec(), (Instant::now(), answer.clone()));
        answer
    }

    /// The nearest allowlisted executable on `chain`, if any.
    fn external_root(&self, chain: &[ChainLink]) -> Result<Option<u32>, UnknownReason> {
        if self.policy.external_exes.is_empty() {
            return Ok(None);
        }
        let allowed: Vec<PathBuf> = self
            .policy
            .external_exes
            .iter()
            .map(|p| canonical(p))
            .collect();
        for link in chain {
            let exe = self
                .procs
                .executable(link.pid)
                .map_err(|_| UnknownReason::ExeUnreadable { pid: link.pid })?;
            if allowed.contains(&canonical(&exe)) {
                return Ok(Some(link.pid));
            }
        }
        Ok(None)
    }

    /// The alias-resolved id of `palace`, as the handler would open it.
    pub fn canonical_palace(&self, palace: &str) -> String {
        trusty_common::palace_alias::canonical_palace_id(&self.registry_dir, palace)
    }

    /// Whether the palace `canonical` exists under the registry directory.
    fn palace_present(&self, canonical: &str) -> bool {
        let plain = !canonical.is_empty()
            && !canonical.contains(['/', '\\'])
            && canonical != "."
            && canonical != "..";
        plain
            && !matches!(
                self.registry_dir
                    .join(canonical)
                    .join("palace.json")
                    .try_exists(),
                Ok(false)
            )
    }

    /// Judge one alias-resolved palace for `scope`.
    ///
    /// Why: one rule for every route.
    /// What: External is allowed (D73). Unknown is denied. For Bound, an
    /// absent palace is denied (unless `creates`), the bound palace is
    /// allowed, and any other palace needs tm's grant for this session and
    /// verb.
    /// Test: `grant_for_read_allows_recall_only_for_its_session`,
    /// `foreign_and_missing_palace_refusals_are_identical`.
    pub async fn decide(
        &self,
        scope: &CallerScope,
        canonical: &str,
        access: Access,
        creates: bool,
    ) -> Decision {
        let binding = match &scope.class {
            CallerClass::External { .. } => return Decision::allow("external: full access (D73)"),
            CallerClass::Unknown(reason) => return Decision::deny(format!("unknown: {reason}")),
            CallerClass::Bound(binding) => binding,
        };
        if !creates && !self.palace_present(canonical) {
            return Decision::deny("palace absent");
        }
        if self.canonical_palace(&binding.palace_id) == canonical {
            return Decision::allow(rebound("own palace", binding));
        }
        match self
            .source
            .grant_check(&binding.session_id, canonical, access)
            .await
        {
            Ok(grant) if grant.allowed => Decision {
                allowed: true,
                reason: rebound("grant", binding),
                grant_id: grant.grant_id,
            },
            Ok(_) => Decision::deny(rebound("foreign palace, no grant", binding)),
            Err(e) => Decision::deny(format!("grant check failed: {e}")),
        }
    }

    /// Apply the mode to `decision` and write its audit line.
    ///
    /// What: allowed is `allow`; refused is `would_deny` in report mode and
    /// `deny` in enforce mode.
    /// Test: `bound_peer_is_scoped_to_its_own_palace`.
    pub fn conclude(
        &self,
        scope: &CallerScope,
        method: &str,
        palace: Option<&str>,
        decision: &Decision,
    ) -> Verdict {
        let verdict = match (decision.allowed, self.policy.mode) {
            (true, _) => Verdict::Allow,
            (false, ScopeMode::Report) => Verdict::WouldDeny,
            (false, ScopeMode::Enforce) => Verdict::Deny,
        };
        self.audit.record(&AuditRecord {
            ts: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            mode: self.policy.mode.as_str(),
            method: method.to_string(),
            palace: palace.map(str::to_string),
            class: scope.class.as_str(),
            peer_pid: scope.peer_pid,
            root_pid: scope.root_pid(),
            bound_palace: scope.bound_palace().map(str::to_string),
            verdict: verdict.as_str(),
            reason: decision.reason.clone(),
            grant_id: decision.grant_id.clone(),
            // #14700: the caller's own attribution, null until it ships.
            claimed_session_id: None,
            claimed_agent_id: None,
        });
        verdict
    }
}

/// A Bound class from tm's answer, if it names a root on `chain`.
fn bound_from(answer: BindingAnswer, chain: &[ChainLink]) -> Result<Binding, UnknownReason> {
    let mismatch = |what: &str| UnknownReason::BindingMismatch(what.to_string());
    let root_pid = answer.root_pid.ok_or_else(|| mismatch("no root_pid"))?;
    let root_start_time_us = answer
        .root_start_time_us
        .ok_or_else(|| mismatch("no root_start_time_us"))?;
    let root = ChainLink {
        pid: root_pid,
        start_time_us: root_start_time_us,
    };
    if !chain.contains(&root) {
        return Err(mismatch("root not on the chain"));
    }
    let nonempty =
        |v: Option<String>, what: &str| v.filter(|s| !s.is_empty()).ok_or_else(|| mismatch(what));
    Ok(Binding {
        root_pid,
        root_start_time_us,
        session_id: nonempty(answer.session_id, "no session_id")?,
        session_kind: answer.session_kind.unwrap_or_default(),
        palace_id: nonempty(answer.palace_id, "no palace_id")?,
        rebound: answer.rebound,
    })
}

/// `reason`, marked when the binding was learned after a tm identity change.
fn rebound(reason: &str, binding: &Binding) -> String {
    if binding.rebound {
        format!("{reason} (rebound)")
    } else {
        reason.to_string()
    }
}

/// `path` canonicalized, or as given when it cannot be.
pub(crate) fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}
