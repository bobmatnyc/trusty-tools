//! tm's in-memory map of session roots and the grants between sessions
//! (#14699).
//!
//! Why: identity must come from state an agent cannot write. Every file
//! under `~/.trusty-mpm` is agent-writable (same uid), and so are a
//! session's cwd, pin file and git remote; tm's own memory is not. So the
//! binding a session gets at spawn, and every grant, live here and nowhere
//! else. A daemon restart forgets them all, and every session then reads
//! unbound, which is the fail-closed direction.
//! What: [`ScopeRegistry`] holds one [`Binding`] per session (root process
//! `(pid, start time)`, kind, palace id) and the live [`Grant`]s. A binding's
//! kind and palace never change once registered; a resume may move its root
//! only. A spawn that asks for a worker reserves that kind by session id
//! before the session exists; registration consumes the reservation.
//! A poisoned lock answers [`Refusal::Unavailable`] or "nothing", never a
//! stale success.
//! Test: `scope::tests`.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};
use std::time::SystemTime;

use trusty_secrets::ancestry::StartTime;

use super::grant::{Grant, GrantVerbs, MAX_GRANT_TTL, Refusal, Verb};
use crate::runtime::RuntimeKind;
use crate::session_manager::{ManagedSessionId, SessionKind};

/// The longest chain `binding_lookup` reads; a longer one is unbound.
pub const MAX_CHAIN: usize = 64;

/// One process, named for its whole life: its pid and its start time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Root {
    /// The process id.
    pub pid: u32,
    /// The process start time, as the process table reads it.
    pub start: StartTime,
}

/// What kind of session a binding names, on the wire.
///
/// Why: only a PM session may issue grants, and the record's own `kind` is
/// reloaded from an agent-writable file, so the kind is fixed at spawn.
/// Test: `scope_kind_maps_every_session_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeSessionKind {
    /// An ordinary managed session running a PM (`claude-code` or `tcode`).
    Pm,
    /// A one-shot `tcode-micro` run.
    Micro,
    /// The Architect.
    Supervisor,
    /// A helper of the Architect.
    SupervisorAux,
    /// A session spawned as a worker: it holds grants, never issues them.
    Worker,
    /// A kind this build does not know.
    Unknown,
}

impl ScopeSessionKind {
    /// The scope kind of a session of `kind` running `runtime`.
    pub fn of(kind: SessionKind, runtime: RuntimeKind) -> Self {
        match (kind, runtime) {
            (SessionKind::Ordinary, RuntimeKind::TcodeMicro) => Self::Micro,
            (SessionKind::Ordinary, _) => Self::Pm,
            (SessionKind::Architect, _) => Self::Supervisor,
            (SessionKind::ArchitectAux, _) => Self::SupervisorAux,
            (SessionKind::Unknown, _) => Self::Unknown,
        }
    }

    /// The wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pm => "pm",
            Self::Micro => "micro",
            Self::Supervisor => "supervisor",
            Self::SupervisorAux => "supervisor_aux",
            Self::Worker => "worker",
            Self::Unknown => "unknown",
        }
    }
}

/// One session's spawn-time binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    /// The session.
    pub session_id: ManagedSessionId,
    /// Its kind, fixed at spawn; never changes.
    pub kind: ScopeSessionKind,
    /// Its palace, resolved once at spawn; never changes.
    pub palace_id: String,
    /// The pane process every process of the session descends from.
    pub root: Root,
}

/// Why a registration was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterRefusal {
    /// The session already has a binding; its palace never changes.
    AlreadyBound,
    /// Another session already holds this root.
    RootTaken(ManagedSessionId),
    /// The palace id is not valid.
    InvalidPalace,
    /// The registry lock is poisoned.
    Unavailable,
}

/// What an issue asks for, before validation.
#[derive(Debug, Clone)]
pub struct IssueRequest {
    /// The grantee's session id, as sent.
    pub grantee: String,
    /// The target palace id, as sent.
    pub palace_id: String,
    /// The verbs, as sent.
    pub verbs: Vec<String>,
    /// The asked-for life in seconds.
    pub ttl_secs: u64,
}

#[derive(Debug, Default)]
struct Inner {
    bindings: HashMap<ManagedSessionId, Binding>,
    grants: HashMap<String, Grant>,
    /// Sessions a spawn asked to be workers, not yet registered.
    workers_pending: HashSet<ManagedSessionId>,
    /// #14843: every session a spawn reserved as a worker, kept for this
    /// daemon's life whether or not its binding registered.
    workers: HashSet<ManagedSessionId>,
}

impl Inner {
    fn purge_expired(&mut self, now: SystemTime) {
        self.grants.retain(|_, g| g.live_at(now));
    }
}

/// tm's in-memory session roots and grants; see the module doc.
#[derive(Debug, Default)]
pub struct ScopeRegistry {
    inner: Mutex<Inner>,
}

impl ScopeRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// The state, or `None` when the lock is poisoned (fail closed).
    fn state(&self) -> Option<MutexGuard<'_, Inner>> {
        self.inner.lock().ok()
    }

    /// Record `binding` for its session.
    ///
    /// What: refused when the session is already bound (its palace never
    /// changes), when another session holds the same root, or when the
    /// palace id is invalid.
    /// Test: `a_second_registration_never_changes_the_palace`.
    pub fn register(&self, binding: Binding) -> Result<(), RegisterRefusal> {
        if !trusty_common::palace_id::palace_id_is_valid(&binding.palace_id) {
            return Err(RegisterRefusal::InvalidPalace);
        }
        let mut state = self.state().ok_or(RegisterRefusal::Unavailable)?;
        if state.bindings.contains_key(&binding.session_id) {
            return Err(RegisterRefusal::AlreadyBound);
        }
        if let Some(other) = state.bindings.values().find(|b| b.root == binding.root) {
            return Err(RegisterRefusal::RootTaken(other.session_id));
        }
        state.bindings.insert(binding.session_id, binding);
        Ok(())
    }

    /// Move a bound session's root to `root` (a resume made a new pane),
    /// keeping its palace. `false` when the session has no binding, or the
    /// root is held by another session.
    /// Test: `a_resume_moves_the_root_and_keeps_the_palace`.
    pub fn rebind_root(&self, session: &ManagedSessionId, root: Root) -> bool {
        let Some(mut state) = self.state() else {
            return false;
        };
        if state
            .bindings
            .values()
            .any(|b| b.root == root && b.session_id != *session)
        {
            return false;
        }
        match state.bindings.get_mut(session) {
            Some(binding) => {
                binding.root = root;
                true
            }
            None => false,
        }
    }

    /// Reserve the `worker` kind for `session`, which a spawn is about to
    /// create. `false` when the lock is poisoned, or the session is already
    /// bound (a bound kind never changes).
    /// Test: `a_worker_reservation_makes_the_binding_a_worker`,
    /// `a_bound_kind_never_changes`.
    pub fn reserve_worker(&self, session: ManagedSessionId) -> bool {
        let Some(mut state) = self.state() else {
            return false;
        };
        if state.bindings.contains_key(&session) {
            return false;
        }
        state.workers_pending.insert(session);
        state.workers.insert(session); // See #14843
        true
    }

    /// Whether a spawn reserved `session` as a worker during this daemon's
    /// life (#14843).
    ///
    /// Why: the launch decides the worker sandbox from it, and a binding that
    /// failed to register must not turn a worker into a PM.
    /// What: `true` once [`Self::reserve_worker`] accepted `session`, also
    /// after the reservation is taken; a poisoned lock reads `true` (fail
    /// closed). A daemon restart forgets it, as it forgets every binding:
    /// named gap (d), a worker resumed after a restart launches without the
    /// worker sandbox. Plan: persist the kind on the session record and OR it
    /// in here (`crate::core::worker_sandbox` module doc).
    /// Test: `a_worker_stays_a_worker_after_its_reservation_is_taken_14843`.
    pub fn is_worker(&self, session: &ManagedSessionId) -> bool {
        self.state()
            .is_none_or(|state| state.workers.contains(session))
    }

    /// Consume `session`'s worker reservation: whether one was made. A
    /// poisoned lock reads as a reservation, so a worker spawn never comes
    /// up a PM (fail closed).
    /// Test: `a_worker_reservation_makes_the_binding_a_worker`.
    pub fn take_worker_reservation(&self, session: &ManagedSessionId) -> bool {
        self.state()
            .is_none_or(|mut state| state.workers_pending.remove(session))
    }

    /// The binding of `session`, if it has one.
    pub fn binding(&self, session: &ManagedSessionId) -> Option<Binding> {
        self.state()?.bindings.get(session).cloned()
    }

    /// The binding whose root is exactly `root`, if any.
    pub fn binding_for_root(&self, root: Root) -> Option<Binding> {
        self.state()?
            .bindings
            .values()
            .find(|b| b.root == root)
            .cloned()
    }

    /// The first `(pid, start)` of `chain` that is a registered root.
    ///
    /// What: `None` for an empty chain, a chain longer than [`MAX_CHAIN`],
    /// or a poisoned lock.
    /// Test: `ops_lookup_returns_the_registered_session_and_its_palace`,
    /// `ops_lookup_with_a_start_time_mismatch_is_unbound`.
    pub fn match_chain(&self, chain: &[Root]) -> Option<Binding> {
        if chain.is_empty() || chain.len() > MAX_CHAIN {
            return None;
        }
        let state = self.state()?;
        chain
            .iter()
            .find_map(|root| state.bindings.values().find(|b| b.root == *root).cloned())
    }

    /// Drop every grant held by `session` (it stopped); its binding stays so
    /// a resume keeps the palace. Returns the dropped grants.
    /// Test: `grants_drop_when_the_grantee_stops`.
    pub fn drop_grants_of(&self, session: &ManagedSessionId) -> Vec<Grant> {
        let Some(mut state) = self.state() else {
            return Vec::new();
        };
        let ids: Vec<String> = state
            .grants
            .values()
            .filter(|g| g.grantee == *session)
            .map(|g| g.grant_id.clone())
            .collect();
        ids.iter()
            .filter_map(|id| state.grants.remove(id))
            .collect()
    }

    /// Issue a grant from `issuer` for `req` at `now`.
    ///
    /// What: the issuer must be a PM session; the grantee a bound session;
    /// the palace a valid id; the verbs `read` or `read,write`; the TTL at
    /// least one second, capped at [`MAX_GRANT_TTL`].
    /// Test: `a_pm_issues_and_a_non_pm_is_refused`, `issue_validates_every_field`.
    pub fn issue(
        &self,
        issuer: &Binding,
        req: &IssueRequest,
        now: SystemTime,
    ) -> Result<Grant, Refusal> {
        require_pm(issuer)?;
        let verbs = GrantVerbs::parse(&req.verbs)?;
        if !trusty_common::palace_id::palace_id_is_valid(&req.palace_id) {
            return Err(Refusal::InvalidPalace);
        }
        if req.ttl_secs == 0 {
            return Err(Refusal::InvalidTtl);
        }
        let grantee = parse_session_id(&req.grantee).ok_or(Refusal::GranteeNotBound)?;
        let ttl = std::time::Duration::from_secs(req.ttl_secs).min(MAX_GRANT_TTL);
        let expires_at = now.checked_add(ttl).ok_or(Refusal::InvalidTtl)?;
        let mut state = self.state().ok_or(Refusal::Unavailable)?;
        state.purge_expired(now);
        if !state.bindings.contains_key(&grantee) {
            return Err(Refusal::GranteeNotBound);
        }
        let grant = Grant {
            grant_id: uuid::Uuid::new_v4().to_string(),
            issuer: issuer.session_id,
            grantee,
            palace_id: req.palace_id.clone(),
            verbs,
            issued_at: now,
            expires_at,
        };
        state.grants.insert(grant.grant_id.clone(), grant.clone());
        Ok(grant)
    }

    /// Revoke `grant_id`, which `caller` must have issued.
    ///
    /// What: a caller that is not a PM session is [`Refusal::NotPm`]. An
    /// unknown, expired or someone else's grant is [`Refusal::GrantNotFound`]
    /// alike, so a caller learns nothing about other sessions' grants.
    /// Test: `only_the_issuer_revokes_and_a_revoked_grant_never_checks`,
    /// `a_worker_is_refused_revoke_and_list`.
    pub fn revoke(
        &self,
        caller: &Binding,
        grant_id: &str,
        now: SystemTime,
    ) -> Result<Grant, Refusal> {
        require_pm(caller)?;
        let mut state = self.state().ok_or(Refusal::Unavailable)?;
        state.purge_expired(now);
        match state.grants.get(grant_id) {
            Some(g) if g.issuer == caller.session_id => {}
            _ => return Err(Refusal::GrantNotFound),
        }
        state.grants.remove(grant_id).ok_or(Refusal::GrantNotFound)
    }

    /// The live grant letting `session` do `verb` in `palace_id` at `now`.
    ///
    /// What: exact match on grantee, palace and verb; `None` for no match,
    /// an expired grant, or a poisoned lock. Liveness of the grantee is the
    /// caller's to check ([`super::ops::grant_check`]).
    /// Test: `check_is_true_only_for_the_exact_grant`.
    pub fn check(
        &self,
        session: &ManagedSessionId,
        palace_id: &str,
        verb: Verb,
        now: SystemTime,
    ) -> Option<Grant> {
        let mut state = self.state()?;
        state.purge_expired(now);
        state
            .grants
            .values()
            .find(|g| g.grantee == *session && g.palace_id == palace_id && g.verbs.allows(verb))
            .cloned()
    }

    /// The live grants `issuer` issued, oldest first.
    /// Test: `grants_lists_only_the_callers_own`.
    pub fn grants_by(&self, issuer: &ManagedSessionId, now: SystemTime) -> Vec<Grant> {
        let Some(mut state) = self.state() else {
            return Vec::new();
        };
        state.purge_expired(now);
        let mut out: Vec<Grant> = state
            .grants
            .values()
            .filter(|g| g.issuer == *issuer)
            .cloned()
            .collect();
        out.sort_by_key(|g| g.issued_at);
        out
    }

    /// Poison the lock, for the fail-closed tests.
    #[cfg(test)]
    pub(crate) fn poison(&self) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = self.inner.lock();
            panic!("poisoning the scope registry for a test");
        }));
    }
}

/// `Ok` only for a PM session: the one kind that may issue, revoke or list
/// grants.
///
/// # Errors
///
/// [`Refusal::NotPm`] naming the caller's kind (`worker`, `micro`, ...).
///
/// Test: `a_worker_is_refused_issue_to_another_session_and_to_itself`,
/// `a_worker_is_refused_revoke_and_list`.
pub fn require_pm(caller: &Binding) -> Result<(), Refusal> {
    if caller.kind == ScopeSessionKind::Pm {
        Ok(())
    } else {
        Err(Refusal::NotPm(caller.kind.as_str()))
    }
}

/// `raw` as a session id; `None` when it is not a UUID.
pub fn parse_session_id(raw: &str) -> Option<ManagedSessionId> {
    uuid::Uuid::parse_str(raw.trim())
        .ok()
        .map(ManagedSessionId::from)
}
