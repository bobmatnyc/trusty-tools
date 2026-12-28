//! `ta plan edit`: change a plan's rule, or a check's labels or excluded
//! channels, in place (#12800).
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
use super::check::{CheckSource, PlanEdit, check_rule, checked_selection};
use super::check_slack_mark::checked_exclude;
use super::rule::{Rule, Schedule, next_run};
use super::store::{PLAN_RECORD_VERSION, Plan, PlanRecord, PlanState, PlanStore, found, unknown};

impl PlanStore {
    /// Change the rule, the labels, or both, of plan `id`; see [`Self::change`].
    pub async fn edit(
        &self,
        id: &str,
        rule: Option<Rule>,
        selection: Option<Vec<String>>,
        now: DateTime<Utc>,
    ) -> Result<Plan, PlanError> {
        let change = PlanEdit {
            rule,
            selection,
            exclude: None,
        };
        self.change(id, change, now).await
    }

    /// Change what `change` names of plan `id`.
    ///
    /// What: only an active or paused plan; labels only on a mail check,
    /// exclusions only on a Slack check. With a new rule an active plan's next
    /// run is that rule's first slot after `now`; the other values alone keep
    /// the next run. Equal values write nothing.
    /// Test: `super::tests::check_slack_store_tests::an_exclusion_forgets_the_channel_position`.
    pub async fn change(
        &self,
        id: &str,
        change: PlanEdit,
        now: DateTime<Utc>,
    ) -> Result<Plan, PlanError> {
        let change = PlanEdit {
            rule: change.rule,
            selection: change.selection.map(checked_selection).transpose()?,
            exclude: change.exclude.map(checked_exclude).transpose()?,
        };
        let fold = self
            .apply_many(|fold| {
                let plan = fold.get(id).ok_or_else(|| unknown(id))?;
                Ok(edit_record(plan, change, now)?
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
    change: PlanEdit,
    now: DateTime<Utc>,
) -> Result<Option<PlanRecord>, PlanError> {
    let PlanEdit {
        rule,
        selection,
        exclude,
    } = change;
    let slack = matches!(&plan.check, Some(c) if c.source == CheckSource::Slack);
    let refuse = |why: &str| Err(PlanError::Check(why.to_string()));
    if !matches!(plan.state, PlanState::Active | PlanState::Paused) {
        return refuse("the plan has already ended; add a new one");
    }
    if selection.is_some() && plan.check.is_none() {
        return refuse("--select applies to a plan with a check");
    }
    if selection.is_some() && slack {
        return refuse("--select applies to a check of email; a check of slack takes --exclude");
    }
    if exclude.is_some() && !slack {
        return refuse("--exclude applies to a plan with a check of slack");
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
        exclude: exclude.filter(|ids| plan.check.as_ref().is_some_and(|c| c.exclude != *ids)),
    };
    if edit == PlanEdit::default() {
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
