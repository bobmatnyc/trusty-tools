//! The plan store: `<home>/stores/plans.jsonl`, folded per plan id (#12835).
//!
//! Why: plans must survive a restart, and the CLI, the console (#12865) and
//! the runner (#12836) all write the same file. An append-only log under an
//! exclusive lock loses no record to a concurrent writer, and folding it
//! gives every reader the same view.
//! What: [`PlanRecord`] lines through [`LockedJsonl`] (the handoff ledger's
//! format). Every operation opens and locks the file, reads it, appends its
//! records, and drops the lock before returning; nothing holds it between
//! operations. [`PlanFold`] folds the records: `created` makes a plan,
//! `paused`/`resumed`/`deleted` change its state. A deleted plan stays in
//! the fold as [`PlanState::Deleted`] so its id is never reused, but it is
//! not live and never due. #12836: `fired`/`settled` set the next run and the
//! `last_*` fields; #12837: `skipped` and a fire's `skipped` count `misses`.
//! #12800: a plan may carry a check ([`super::check`]); a plan without one is
//! written and read byte for byte as before.
//! Test: `super::tests::store_tests` — the whole module.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

use super::PlanError;
use super::catchup::{Decision, decide, resume_records};
// #12800: the optional check of a plan.
use super::check::{CheckSource, CheckSpec, CheckState, check_rule, hide_from_older};
// #12800: the record type lives beside this file, for the SLOC cap.
pub use super::record::{PLAN_RECORD_VERSION, PlanRecord};
use super::rule::{Rule, Schedule, next_run, parse_zone};
use crate::assistants::AssistantHome;
use crate::handoff::ledger::LockedJsonl;

/// File name of the plan store inside the home's `stores/` directory.
pub const PLANS_FILE: &str = "plans.jsonl";

/// Why a check is refused when another check of the home reads another
/// account (#12800).
pub(super) const ONE_ACCOUNT: &str =
    "this assistant has checks on two mail accounts; all its mail checks must read the same one";

/// Hex characters in a minted plan id.
const PLAN_ID_LEN: usize = 12;

/// A plan's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanState {
    Active,
    Paused,
    Deleted,
    /// #12836: a `once` plan whose one slot has fired.
    Complete,
    /// #12837: a `once` plan whose slot passed its grace unrun.
    Missed,
}

/// Where a plan's last fired slot stands (#12836).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// Claimed; the post has not been recorded as finished.
    Running,
    Done,
    Failed,
}

/// One plan, folded from its records.
/// Test: `super::tests::store_tests::a_restart_reads_the_same_fold`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Plan {
    pub id: String,
    pub assistant: String,
    pub title: String,
    pub instruction: String,
    pub rule: Rule,
    /// The IANA zone the rule's wall-clock times are in.
    pub tz: String,
    pub state: PlanState,
    pub created_at: DateTime<Utc>,
    /// The next slot as a UTC instant; `None` while paused or when no slot is
    /// left (a past `once`).
    pub next_run: Option<DateTime<Utc>>,
    /// #12836: the last fired slot, its state, its thread id and, when it
    /// failed, why. The reply itself lives in the thread file.
    pub last_slot: Option<DateTime<Utc>>,
    pub last_state: Option<RunState>,
    pub last_thread: Option<String>,
    pub last_error: Option<String>,
    /// #12836: when the last slot was claimed; not part of the JSON view.
    #[serde(skip)]
    pub fired_at: Option<DateTime<Utc>>,
    /// #14119: when the plan was last resumed, `None` once it is paused again;
    /// not part of the JSON view.
    #[serde(skip)]
    pub resumed_at: Option<DateTime<Utc>>,
    /// #12837: a recurring check whose missed gap is skipped, not run.
    pub monitor: bool,
    /// #12837: due slots that never ran on their own: the gap one catch-up
    /// run stood in for, or slots skipped outright.
    pub misses: u32,
    /// #13112: see [`PlanRecord::Created`]'s `origin_thread`; omitted when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_thread: Option<String>,
    /// #12800: the check and where it stands; both omitted without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<CheckSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_state: Option<CheckState>,
}

impl Plan {
    /// The plan's rule bound to its zone and creation instant.
    /// Test: `super::tests::store_tests::resume_skips_the_paused_slots`.
    pub fn schedule(&self) -> Result<Schedule, PlanError> {
        Ok(Schedule {
            rule: self.rule.clone(),
            tz: parse_zone(&self.tz)?,
            anchor: self.created_at,
        })
    }
}

/// Every plan in one store, by id.
/// Test: `super::tests::store_tests` — the whole module.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlanFold {
    plans: BTreeMap<String, Plan>,
}

impl PlanFold {
    /// Fold `records` in file order.
    ///
    /// What: `created` inserts a plan (a second `created` for a known id is
    /// ignored); `paused` sets the state and clears the next run; `resumed`
    /// sets the state and the recorded next run; `deleted` marks the plan
    /// deleted and clears the next run. #12836: `fired` sets the last slot
    /// (`running`), its thread and the next run, and completes a plan left
    /// with none; `settled` sets the last state and error when its slot is
    /// the last one. A record for an unknown or deleted id changes nothing.
    /// Test: `super::tests::store_tests::a_restart_reads_the_same_fold`,
    /// `super::tests::store_tests::paused_and_deleted_plans_are_never_due`.
    pub fn from_records(records: &[PlanRecord]) -> Self {
        let mut plans: BTreeMap<String, Plan> = BTreeMap::new();
        for record in records {
            if let PlanRecord::Created {
                id,
                at,
                assistant,
                title,
                instruction,
                rule,
                tz,
                next_run,
                monitor,
                origin_thread,
                check,
                check_run,
                ..
            } = record
            {
                plans.entry(id.clone()).or_insert_with(|| Plan {
                    id: id.clone(),
                    assistant: assistant.clone(),
                    title: title.clone(),
                    instruction: instruction.clone(),
                    rule: rule.clone(),
                    tz: tz.clone(),
                    state: PlanState::Active,
                    created_at: *at,
                    next_run: check_run.or(*next_run),
                    last_slot: None,
                    last_state: None,
                    last_thread: None,
                    last_error: None,
                    fired_at: None,
                    resumed_at: None,
                    monitor: *monitor,
                    misses: 0,
                    origin_thread: origin_thread.clone(),
                    check: check.clone(),
                    check_state: check.as_ref().map(|_| CheckState::new(*at)),
                });
                continue;
            }
            let Some(plan) = plans
                .get_mut(record.id())
                .filter(|p| p.state != PlanState::Deleted)
            else {
                continue;
            };
            let (state, next) = match record {
                PlanRecord::Paused { edit, .. } => {
                    plan.resumed_at = None;
                    plan.apply_edit(edit.as_ref());
                    (PlanState::Paused, None)
                }
                PlanRecord::Resumed {
                    at,
                    next_run,
                    edit,
                    check_run,
                    ..
                } => {
                    // #12800: an edit is not a resume, so its time stays.
                    if !plan.apply_edit(edit.as_ref()) {
                        plan.resumed_at = Some(*at);
                    }
                    (PlanState::Active, check_run.or(*next_run))
                }
                PlanRecord::Deleted { .. } => (PlanState::Deleted, None),
                // #12836: a fired `once` has no next run and is complete.
                PlanRecord::Fired {
                    at,
                    slot,
                    thread,
                    next_run,
                    skipped,
                    batch,
                    check_run,
                    ..
                } => {
                    let next_run = check_run.or(*next_run);
                    if let Some(check) = &mut plan.check_state {
                        // #12800: a re-claim of the same slot keeps its batch.
                        let held = check.batch.take().filter(|_| plan.last_slot == Some(*slot));
                        check.batch = batch.clone().or(held);
                    }
                    plan.fired_at = Some(*at);
                    plan.misses = plan.misses.saturating_add(*skipped);
                    plan.last_slot = Some(*slot);
                    plan.last_state = Some(RunState::Running);
                    plan.last_thread = Some(thread.clone());
                    plan.last_error = None;
                    let state = match (plan.state, next_run) {
                        (PlanState::Active, None) => PlanState::Complete,
                        (state, _) => state,
                    };
                    (state, next_run)
                }
                PlanRecord::Settled {
                    at,
                    slot,
                    state,
                    error,
                    check: note,
                    ..
                } => {
                    if plan.last_slot == Some(*slot) {
                        plan.last_state = Some(*state);
                        plan.last_error = error.clone();
                        if let Some(check) = &mut plan.check_state {
                            // #12800: a look that posted nothing has no thread.
                            if check.batch.is_none() {
                                plan.last_thread = None;
                            }
                            let thread = plan.last_thread.as_deref();
                            check.settle(*at, *state, error.as_deref(), thread, note.as_ref());
                        }
                    }
                    continue;
                }
                // #12837: a `once` skipped past its grace is missed.
                PlanRecord::Skipped {
                    count,
                    next_run,
                    check_run,
                    ..
                } => {
                    let next_run = check_run.or(*next_run);
                    plan.misses = plan.misses.saturating_add(*count);
                    let state = match (plan.state, next_run) {
                        (PlanState::Active, None) => PlanState::Missed,
                        (state, _) => state,
                    };
                    (state, next_run)
                }
                PlanRecord::Created { .. } => continue,
            };
            plan.state = state;
            plan.next_run = next;
        }
        Self { plans }
    }

    /// A plan that is not deleted.
    pub fn get(&self, id: &str) -> Option<&Plan> {
        self.plans.get(id).filter(|p| p.state != PlanState::Deleted)
    }

    /// Every plan that is not deleted, by id.
    pub fn live(&self) -> impl Iterator<Item = &Plan> {
        self.plans
            .values()
            .filter(|p| p.state != PlanState::Deleted)
    }

    /// The account of every mail check that is not deleted, paused ones
    /// included. A Slack check has no mail account and does not count.
    /// Test: `super::tests::check_slack_tick_tests::a_mail_check_and_a_slack_check_of_one_home_both_run`.
    pub(super) fn mail_accounts(&self) -> impl Iterator<Item = &str> {
        self.live()
            .filter_map(|p| p.check.as_ref())
            .filter(|check| check.source == CheckSource::Email)
            .map(|check| check.account.as_str())
    }

    /// The plans to run at `now`: active, with a next run at or before it.
    ///
    /// Why: the one due query the runner (#12836) uses; a paused or deleted
    /// plan never fires because it is never in this list.
    /// Test: `super::tests::store_tests::paused_and_deleted_plans_are_never_due`.
    pub fn due(&self, now: DateTime<Utc>) -> Vec<&Plan> {
        self.live()
            .filter(|p| p.state == PlanState::Active && p.next_run.is_some_and(|t| t <= now))
            .collect()
    }
}

/// What `ta plan add` asks for, already validated.
#[derive(Debug, Clone)]
pub struct NewPlan {
    pub assistant: String,
    pub title: String,
    pub instruction: String,
    pub rule: Rule,
    pub tz: Tz,
    /// #12837: see [`Plan::monitor`].
    pub monitor: bool,
    /// #13112: see [`Plan::origin_thread`]; the CLI has checked its shape.
    pub origin_thread: Option<String>,
}

/// One store file. Holds no lock and no open file.
/// Test: `super::tests::store_tests` — the whole module.
#[derive(Debug, Clone)]
pub struct PlanStore {
    path: PathBuf,
}

impl PlanStore {
    /// The store of an assistant instance home. Touches no filesystem.
    pub fn for_home(home: &AssistantHome) -> Self {
        Self::at(home.stores_dir().join(PLANS_FILE))
    }

    /// The store at an explicit path. Touches no filesystem.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The store file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read and fold the store; a missing file is an empty fold and is not
    /// created.
    /// Test: `super::tests::store_tests::a_restart_reads_the_same_fold`.
    pub async fn fold(&self) -> Result<PlanFold, PlanError> {
        if !self.path.exists() {
            return Ok(PlanFold::default());
        }
        let log = LockedJsonl::<PlanRecord>::open(&self.path).await?;
        Ok(PlanFold::from_records(log.records()))
    }

    /// Add a plan whose first run is the first slot after `now`.
    ///
    /// Why: a repeated create (a double click, a retried POST or command) must
    /// not make a second plan (#13284).
    /// What: refuses a rule with no slot after `now` (a past `once`). A plan
    /// equals the create when assistant, origin thread (or none), title,
    /// instruction, rule, zone, monitor flag and check are the same. An equal
    /// active plan is returned and nothing is written. When only a paused one
    /// is equal, the create is refused with [`PlanError::PausedDuplicate`];
    /// that plan stays paused. A deleted, complete or missed plan does not
    /// block; a recurring plan that has fired is still active and is returned.
    /// Plans already stored twice are left as they are. Otherwise mints a
    /// 12-hex id unused in this store and appends one `created` record. The
    /// check and the append run under one lock.
    /// Test: `super::tests::store_tests::a_restart_reads_the_same_fold`,
    /// `super::tests::store_tests::a_past_once_is_refused`,
    /// `super::tests::store_tests::a_repeated_linked_add_returns_the_first_plan`,
    /// `super::tests::store_tests::concurrent_linked_adds_make_one_plan`,
    /// `super::tests::store_tests::a_repeated_unlinked_add_returns_the_first_plan`,
    /// `super::tests::store_tests::concurrent_unlinked_adds_make_one_plan`,
    /// `super::tests::store_tests::a_different_create_makes_its_own_plan`,
    /// `super::tests::store_tests::only_an_active_plan_answers_a_repeat`,
    /// `super::tests::store_tests::a_repeat_of_a_paused_plan_is_refused_with_its_id`,
    /// `super::tests::store_tests::an_active_plan_answers_before_a_paused_one`,
    /// `super::tests::store_tests::a_create_with_another_title_makes_its_own_plan`,
    /// `super::tests::store_tests::stored_duplicates_load_and_are_left_alone`,
    /// `super::tests::store_tests::an_add_to_an_unreadable_store_is_an_error`,
    /// `super::tests::store_tests::a_repeat_waits_for_a_locked_store`,
    /// `super::tests::store_tests::a_linked_add_after_delete_makes_a_new_plan`.
    pub async fn add(&self, new: NewPlan, now: DateTime<Utc>) -> Result<Plan, PlanError> {
        self.add_with(new, None, now).await
    }

    /// [`Self::add`] for a plan that looks at `check` first (#12800). The
    /// caller has checked that the home may read the account
    /// (`super::check_account`); a second account in one store is refused here.
    /// Test: `super::tests::check_store_tests::a_check_is_an_ordinary_plan_with_one_more_field`,
    /// `super::tests::check_store_tests::one_home_checks_one_account_only`.
    pub async fn add_check(
        &self,
        new: NewPlan,
        check: CheckSpec,
        now: DateTime<Utc>,
    ) -> Result<Plan, PlanError> {
        check_rule(&new.rule)?;
        if new.monitor {
            return Err(PlanError::Check("a check takes no --monitor".to_string()));
        }
        self.add_with(new, Some(check), now).await
    }

    /// [`Self::add`], with the plan's check when it has one.
    async fn add_with(
        &self,
        new: NewPlan,
        check: Option<CheckSpec>,
        now: DateTime<Utc>,
    ) -> Result<Plan, PlanError> {
        let schedule = Schedule {
            rule: new.rule.clone(),
            tz: new.tz,
            anchor: now,
        };
        let Some(first) = next_run(&schedule, now) else {
            return Err(PlanError::InvalidRule(
                "the time is in the past; the plan would never run".to_string(),
            ));
        };
        let mut minted = String::new();
        let fold = self
            .apply(|fold| {
                // #13284: every field of the request is compared.
                let equal: Vec<&Plan> = fold
                    .live()
                    .filter(|p| {
                        p.origin_thread == new.origin_thread
                            && p.assistant == new.assistant
                            && p.title == new.title
                            && p.instruction == new.instruction
                            && p.rule == new.rule
                            && p.tz == new.tz.name()
                            && p.monitor == new.monitor
                            && p.check == check
                    })
                    .collect();
                if let Some(active) = equal.iter().find(|p| p.state == PlanState::Active) {
                    minted = active.id.clone();
                    return Ok(None);
                }
                // #13284: a paused plan never fires, so it is no answer.
                if let Some(paused) = equal.iter().find(|p| p.state == PlanState::Paused) {
                    return Err(PlanError::PausedDuplicate(paused.id.clone()));
                }
                // #12800: all mail checks of one home read one account.
                if let Some(check) = &check
                    && check.source == CheckSource::Email
                    && fold.mail_accounts().any(|a| a != check.account)
                {
                    return Err(PlanError::Check(ONE_ACCOUNT.to_string()));
                }
                minted = loop {
                    let id = uuid::Uuid::new_v4().simple().to_string()[..PLAN_ID_LEN].to_string();
                    if !fold.plans.contains_key(&id) {
                        break id;
                    }
                };
                Ok(Some(PlanRecord::Created {
                    v: PLAN_RECORD_VERSION,
                    id: minted.clone(),
                    at: now,
                    assistant: new.assistant,
                    title: new.title,
                    instruction: new.instruction,
                    rule: new.rule,
                    tz: new.tz.name().to_string(),
                    next_run: Some(first),
                    monitor: new.monitor,
                    origin_thread: new.origin_thread,
                    check,
                    check_run: None,
                }))
            })
            .await?;
        found(&fold, &minted)
    }

    /// Pause a live plan; pausing a paused plan changes nothing.
    /// Test: `super::tests::store_tests::paused_and_deleted_plans_are_never_due`.
    pub async fn pause(&self, id: &str, now: DateTime<Utc>) -> Result<Plan, PlanError> {
        let fold = self
            .apply(|fold| {
                let plan = fold.get(id).ok_or_else(|| unknown(id))?;
                Ok(
                    (plan.state == PlanState::Active).then(|| PlanRecord::Paused {
                        v: PLAN_RECORD_VERSION,
                        id: id.to_string(),
                        at: now,
                        edit: None,
                    }),
                )
            })
            .await?;
        found(&fold, id)
    }

    /// Resume a paused plan at `now`.
    ///
    /// What: a recurring plan resumes at its first slot after `now`; the
    /// slots it missed while paused are skipped. #14119: a `once` plan keeps
    /// its one slot, or becomes `missed` past the grace
    /// ([`resume_records`]). Resuming any other plan changes nothing, except
    /// an active `once` that no tick will run: one with no next run, which an
    /// older build left behind, or one past the grace. It is settled like a
    /// paused one, so a missed plan is never answered as active.
    /// Test: `super::tests::store_tests::resume_skips_the_paused_slots`,
    /// `super::tests::resume_tests` — the whole module.
    pub async fn resume(&self, id: &str, now: DateTime<Utc>) -> Result<Plan, PlanError> {
        let fold = self
            .apply_many(|fold| {
                let plan = fold.get(id).ok_or_else(|| unknown(id))?;
                // #14119: active with no next run (an older resume), or past
                // the grace (a late resume whose `skipped` write failed).
                let stuck = plan.state == PlanState::Active
                    && matches!(plan.rule, Rule::Once { .. })
                    && (plan.next_run.is_none()
                        || matches!(decide(plan, now), Decision::Skip { .. }));
                // #12836: only a paused plan resumes; a complete one stays so.
                if plan.state != PlanState::Paused && !stuck {
                    return Ok(Vec::new());
                }
                resume_records(plan, now)
            })
            .await?;
        found(&fold, id)
    }

    /// Delete a live plan. Returns it as it was, marked deleted.
    /// Test: `super::tests::store_tests::paused_and_deleted_plans_are_never_due`.
    pub async fn delete(&self, id: &str, now: DateTime<Utc>) -> Result<Plan, PlanError> {
        let fold = self
            .apply(|fold| {
                fold.get(id).ok_or_else(|| unknown(id))?;
                Ok(Some(PlanRecord::Deleted {
                    v: PLAN_RECORD_VERSION,
                    id: id.to_string(),
                    at: now,
                }))
            })
            .await?;
        fold.plans.get(id).cloned().ok_or_else(|| unknown(id))
    }

    /// One locked operation: open, fold, decide, append at most one record,
    /// fold again, drop the lock.
    ///
    /// Why: the check and the append must see the same file, and the lock
    /// must never outlive the operation (#12835 criterion 4).
    /// Test: `super::tests::store_tests::the_lock_is_free_between_operations`,
    /// `super::tests::store_tests::concurrent_writers_lose_no_record`.
    async fn apply<F>(&self, decide: F) -> Result<PlanFold, PlanError>
    where
        F: FnOnce(&PlanFold) -> Result<Option<PlanRecord>, PlanError>,
    {
        self.apply_many(|fold| Ok(decide(fold)?.into_iter().collect()))
            .await
    }

    /// [`Self::apply`] with any number of records, appended in order
    /// (#12836: one lock claims every due slot of a tick).
    /// Test: `super::tests::tick_tests::a_due_plan_posts_once_per_slot`.
    pub(crate) async fn apply_many<F>(&self, decide: F) -> Result<PlanFold, PlanError>
    where
        F: FnOnce(&PlanFold) -> Result<Vec<PlanRecord>, PlanError>,
    {
        let mut log = LockedJsonl::<PlanRecord>::open(&self.path).await?;
        let fold = PlanFold::from_records(log.records());
        let records = decide(&fold)?;
        if records.is_empty() {
            return Ok(fold);
        }
        for record in records {
            // #12800: an older build must not see a check plan as due.
            let is_check = matches!(&record, PlanRecord::Created { check: Some(_), .. })
                || fold.get(record.id()).is_some_and(|p| p.check.is_some());
            log.append(hide_from_older(record, is_check))?;
        }
        Ok(PlanFold::from_records(log.records()))
    }
}

/// The live-or-deleted plan `id` in `fold`.
pub(super) fn found(fold: &PlanFold, id: &str) -> Result<Plan, PlanError> {
    fold.plans.get(id).cloned().ok_or_else(|| unknown(id))
}

pub(super) fn unknown(id: &str) -> PlanError {
    PlanError::UnknownPlan(id.to_string())
}
