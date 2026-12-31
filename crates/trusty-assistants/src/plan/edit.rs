//! `ta plan edit`: change a plan's rule or a check's labels in place (#12800).
//!
//! Why: until now an edit was a delete and a new plan, which loses the id,
//! the history and, for a check, the mailbox position.
//! What: [`PlanStore::edit`] appends one record that carries the new values:
//! a `resumed` record for an active plan, a `paused` one for a paused plan. A
//! new record kind would make the whole store unreadable to an older build;
//! these it reads, ignoring the new values, so it keeps the old rule for this
//! one plan and every other plan is untouched. The account of a check is not
//! editable: another mailbox is another position, so it is a new plan.
//! Test: `super::tests::check_store_tests::an_edit_keeps_the_id_and_the_position`,
//! `super::tests::check_store_tests::an_edit_that_does_not_fit_is_refused`.

use chrono::{DateTime, Utc};

use super::PlanError;
use super::check::{PlanEdit, check_rule, checked_selection};
use super::rule::{Rule, Schedule, next_run};
use super::store::{PLAN_RECORD_VERSION, Plan, PlanRecord, PlanState, PlanStore, found, unknown};

impl PlanStore {
    /// Change the rule, the labels, or both, of plan `id`.
    ///
    /// What: only an active or paused plan; labels only on a check. With a new
    /// rule an active plan's next run is that rule's first slot after `now`;
    /// new labels alone keep the next run. Equal values write nothing.
    pub async fn edit(
        &self,
        id: &str,
        rule: Option<Rule>,
        selection: Option<Vec<String>>,
        now: DateTime<Utc>,
    ) -> Result<Plan, PlanError> {
        let selection = selection.map(checked_selection).transpose()?;
        let fold = self
            .apply_many(|fold| {
                let plan = fold.get(id).ok_or_else(|| unknown(id))?;
                Ok(edit_record(plan, rule, selection, now)?
                    .into_iter()
                    .collect())
            })
            .await?;
        found(&fold, id)
    }
}

/// The record that changes `plan`, `None` when nothing would change.
fn edit_record(
    plan: &Plan,
    rule: Option<Rule>,
    selection: Option<Vec<String>>,
    now: DateTime<Utc>,
) -> Result<Option<PlanRecord>, PlanError> {
    let refuse = |why: &str| Err(PlanError::Check(why.to_string()));
    if !matches!(plan.state, PlanState::Active | PlanState::Paused) {
        return refuse("the plan has already ended; add a new one");
    }
    if selection.is_some() && plan.check.is_none() {
        return refuse("--select applies to a plan with a check");
    }
    if let (Some(rule), Some(_)) = (&rule, &plan.check) {
        check_rule(rule)?;
    }
    if plan.monitor && matches!(rule, Some(Rule::Once { .. })) {
        return refuse("a --monitor plan needs a repeating rule, not --once");
    }
    let edit = PlanEdit {
        rule: rule.filter(|r| *r != plan.rule),
        selection: selection
            .filter(|labels| plan.check.as_ref().is_some_and(|c| c.selection != *labels)),
    };
    if edit.rule.is_none() && edit.selection.is_none() {
        return Ok(None);
    }
    let next = match &edit.rule {
        None => plan.next_run,
        Some(rule) => {
            let schedule = Schedule {
                rule: rule.clone(),
                ..plan.schedule()?
            };
            let next = next_run(&schedule, now);
            if next.is_none() {
                return Err(PlanError::InvalidRule(
                    "the time is in the past; the plan would never run".to_string(),
                ));
            }
            next
        }
    };
    let (v, id, at) = (PLAN_RECORD_VERSION, plan.id.clone(), now);
    let edit = Some(edit);
    Ok(Some(match plan.state {
        PlanState::Paused => PlanRecord::Paused { v, id, at, edit },
        _ => PlanRecord::Resumed {
            v,
            id,
            at,
            next_run: next,
            edit,
            check_run: None,
        },
    }))
}
