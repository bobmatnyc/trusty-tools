//! `SessionRegistry::create_with_id` (#12518) and the mint body it shares
//! with `create_with_delegation`, split out of `registry.rs` for the 500-SLOC
//! cap. A child module of `registry`, so it keeps access to the private
//! `lock` helper and `SessionEntry` fields.
//!
//! Why: a tm-managed session (`TM_MANAGED_SESSION_ID`) must keep one id
//! across a daemon restart, so `task.run`/`session.create` need to mint under
//! an id the caller names instead of a fresh UUIDv4.
//! What: [`SessionRegistry::create_with_id`] and the private `mint` body.
//! Test: `registry_tests::create_with_id_mints_under_the_given_id`,
//! `registry_tests::create_with_id_refuses_a_known_id`.

use super::*;

impl SessionRegistry {
    /// [`SessionRegistry::create_with_delegation`] under a caller-chosen id
    /// (#12518).
    ///
    /// Why: tm names the session before tcode starts, so the id must survive
    /// a restart of the tcode daemon. Kept separate from `create` and
    /// `create_with_delegation`, whose signatures trusty-assistants,
    /// trusty-code-gui, trusty-code-tui and trusty-mpm link against.
    /// What: the same mint (`SessionStarted`, then `Running`) under `id`. The
    /// vacancy check and the insert share one registry lock, so a concurrent
    /// mint of the same id cannot overwrite the first one. The caller
    /// validates `id` (see `crate::session::managed_id`).
    /// Errors: `-32009 already_exists` when `id` is already registered.
    /// Test: `registry_tests::create_with_id_mints_under_the_given_id`,
    /// `registry_tests::create_with_id_refuses_a_known_id`.
    pub fn create_with_id(
        &self,
        id: String,
        task: String,
        agent: Option<String>,
        binding: ProjectBinding,
        no_delegate: bool,
    ) -> Result<Session, RpcError> {
        self.mint(Some(id), task, agent, binding, no_delegate)
    }

    /// The one mint body: `id: None` draws a UUIDv4 until vacant; `Some(id)`
    /// refuses an id already present. See `create_with_delegation`.
    pub(super) fn mint(
        &self,
        id: Option<String>,
        task: String,
        agent: Option<String>,
        binding: ProjectBinding,
        no_delegate: bool,
    ) -> Result<Session, RpcError> {
        // #12707: a caller-chosen id is a tm-managed id (`create_with_id`).
        let managed = id.is_some();
        let session = {
            let mut sessions = self.lock();
            let id = match id {
                Some(id) if sessions.contains_key(&id) => {
                    return Err(RpcError::already_exists(format!(
                        "session `{id}` already exists"
                    )));
                }
                Some(id) => id,
                None => loop {
                    let candidate = Uuid::new_v4().to_string();
                    if !sessions.contains_key(&candidate) {
                        break candidate;
                    }
                },
            };
            let session = Session {
                id: id.clone(),
                task,
                agent,
                project: binding.label(),
                binding,
                status: SessionStatus::Created,
                created_at: Utc::now(),
                mode: None,
                workstream_id: None,
                result: None,
                no_delegate,
            };
            let mut entry = SessionEntry::fresh(session.clone());
            entry.managed = managed;
            sessions.insert(id, entry);
            session
        };
        let id = session.id.clone();
        self.record(
            &id,
            Event::SessionStarted {
                session_id: id.clone(),
                // The binding-derived label. Projectless yields `""`, exactly
                // as an absent `project` label already did before the binding
                // existed — no wire change for this event.
                project: session.project.clone().unwrap_or_default(),
            },
        );
        self.transition(&id, SessionStatus::Running);
        Ok(self.status(&id).unwrap_or(session))
    }

    /// Record that `id` was adopted under a tm-managed id (#12707).
    ///
    /// Why: a later `task.run` may name the session by its strict
    /// `session_id`; the run must still be checked by tm's pm-guard.
    /// What: sets the entry's flag; an unknown id is a no-op.
    /// Test: `task::executor::tests::a_managed_session_reused_by_session_id_is_guarded`.
    pub(crate) fn mark_managed(&self, id: &str) {
        if let Some(entry) = self.lock().get_mut(id) {
            entry.managed = true;
        }
    }

    /// Whether `id` was minted, adopted or restored under a tm-managed id.
    /// Test: `task::executor::tests::a_managed_session_reused_by_session_id_is_guarded`.
    pub fn is_managed(&self, id: &str) -> bool {
        self.lock().get(id).is_some_and(|entry| entry.managed)
    }
}

impl SessionEntry {
    /// A just-registered session's entry: no events, no run, no transcript.
    /// Shared by the mint and the #12518 restore.
    pub(super) fn fresh(session: Session) -> Self {
        Self {
            session,
            managed: false,
            seq: 0,
            ring: VecDeque::new(),
            attachments: HashMap::new(),
            // #8100: nobody is watching a brand-new session yet.
            prompters: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            execution: None,
            transcript: Vec::new(),
            usage: TokenUsage::default(),
            cost_usd: None,
            tokens_unknown: false,
            cost_unknown: false,
            uncertain_calls: 0,
            pm_transcript: None,
            memory_sink: None,
            memory_durability: MemoryDurabilityStatus::default(),
            memory_outcomes: Default::default(),
            readiness: None,
            context_budget: None,
            context_floor: super::super::registry_context_floor::ContextFloorState::default(),
            agents: Vec::new(),
            search_audit: VecDeque::new(),
        }
    }
}
