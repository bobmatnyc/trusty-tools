//! The check flags of `ta plan add` and the `ta plan edit` verb (#12800).
//!
//! Why: kept apart from `cli` so that file stays under the size cap.
//! What: [`check_from`] turns `--check`, `--account` and `--select` into a
//! [`CheckSpec`] and refuses a source or an account this assistant cannot
//! read; [`edit`] changes a plan in place; [`check_words`] is the part of a
//! list line that says how the last check ended.
//! Test: `super::tests::check_cli_tests`; `tests/plan_cli.rs`
//! (`a_check_is_added_edited_and_listed`).

use chrono::{SecondsFormat, Utc};

use super::PlanError;
use super::check::{CheckResult, CheckSource, CheckSpec, DEFAULT_CHECK_RULE};
use super::cli::{Flags, RULE_FLAGS, rule_from, store_of};
use super::rule::Rule;
use super::store::Plan;
use crate::assistants::AssistantHome;

/// The sources a check may name one day; this build reads the mailbox only.
const NOT_YET: &[&str] = &["slack", "sms", "whatsapp"];

/// The check the flags ask for, `None` without `--check`.
///
/// What: `--account` and `--select` need `--check`; `--check email` needs
/// `--account`. A source this build cannot read is refused with that reason.
/// Test: `super::tests::check_cli_tests::a_source_that_is_not_available_is_refused`.
pub(crate) fn check_from(flags: &Flags) -> Result<Option<CheckSpec>, PlanError> {
    let Some(source) = flags.one("--check") else {
        if flags.has("--account") || flags.has("--select") {
            return Err(PlanError::Usage(
                "`--account` and `--select` need `--check email`".to_string(),
            ));
        }
        return Ok(None);
    };
    if NOT_YET.contains(&source) {
        return Err(PlanError::Check(format!(
            "`{source}` is not available to an assistant as a check; only `email` is"
        )));
    }
    if source != "email" {
        return Err(PlanError::Usage(format!(
            "unknown check `{source}`; give `email`"
        )));
    }
    let account = flags
        .one("--account")
        .ok_or_else(|| PlanError::Usage("`--check email` needs `--account <profile>`".into()))?;
    CheckSpec::email(account, labels_from(flags).unwrap_or_default()).map(Some)
}

/// Refuse a check of an account `home` may not check
/// ([`super::check_account::allowed`]).
/// Test: `super::tests::check_cli_tests::an_account_the_home_does_not_list_is_refused`,
/// `super::tests::check_cli_tests::a_check_may_read_only_an_account_of_its_own_assistant`.
pub(crate) fn account_allowed(home: &AssistantHome, check: &CheckSpec) -> Result<(), PlanError> {
    super::check_account::allowed(home, &check.account).map_err(PlanError::Check)
}

/// The rule of a new plan; a check without one runs every 15 minutes.
/// Test: `super::tests::check_cli_tests::a_check_defaults_to_every_15_minutes`.
pub(crate) fn rule_or_default(flags: &Flags, check: Option<&CheckSpec>) -> Result<Rule, PlanError> {
    let given = RULE_FLAGS.iter().any(|f| flags.has(f));
    match check.is_some() && !given {
        true => Ok(DEFAULT_CHECK_RULE),
        false => rule_from(flags),
    }
}

/// `--select a,b` as its labels, `None` when the flag is absent.
fn labels_from(flags: &Flags) -> Option<Vec<String>> {
    flags
        .one("--select")
        .map(|raw| raw.split(',').map(|l| l.trim().to_string()).collect())
}

/// `ta plan edit <plan_id> [rule] [--select <labels>]`.
///
/// What: at least one change is needed, and every other flag is refused, so an
/// edit never looks as if it changed something it did not.
/// Test: `super::tests::check_cli_tests::an_edit_takes_a_rule_and_labels_only`.
pub(crate) async fn edit(flags: &Flags) -> Result<Plan, PlanError> {
    let (id, rule, labels) = edit_from(flags)?;
    store_of(id).await?.edit(id, rule, labels, Utc::now()).await
}

/// What [`edit`] was asked to change.
#[allow(clippy::type_complexity)] // One private caller unpacks it at once.
pub(crate) fn edit_from(
    flags: &Flags,
) -> Result<(&str, Option<Rule>, Option<Vec<String>>), PlanError> {
    let usage = |why: &str| Err(PlanError::Usage(why.to_string()));
    let [id] = flags.positional.as_slice() else {
        return usage("`plan edit` takes one <plan_id>");
    };
    let is_rule = |flag: &str| RULE_FLAGS.contains(&flag);
    let mut given = flags.values.keys().chain(&flags.switches);
    if let Some(flag) =
        given.find(|f| !is_rule(f.as_str()) && !["--select", "--json"].contains(&f.as_str()))
    {
        return usage(&format!(
            "`plan edit` changes the rule and `--select` only, not `{flag}`; \
             for anything else delete the plan and add a new one"
        ));
    }
    let rule = match RULE_FLAGS.iter().any(|f| flags.has(f)) {
        true => Some(rule_from(flags)?),
        false => None,
    };
    let labels = labels_from(flags);
    if rule.is_none() && labels.is_none() {
        return usage("`plan edit` needs a new rule or `--select <labels>`");
    }
    Ok((id.as_str(), rule, labels))
}

/// What a list line adds for a plan with a check; empty without one.
/// Test: `super::tests::check_cli_tests::a_list_line_says_how_the_last_check_ended`.
pub(crate) fn check_words(plan: &Plan) -> String {
    let (Some(check), Some(state)) = (&plan.check, &plan.check_state) else {
        return String::new();
    };
    let source = match check.source {
        CheckSource::Email => "email",
        CheckSource::Unknown => "unknown source",
    };
    let last = match (state.last_checked_at, state.last_result) {
        (Some(at), Some(result)) => {
            let at = at.to_rfc3339_opts(SecondsFormat::Secs, true);
            match result {
                CheckResult::NothingNew => format!("last {at} nothing new"),
                CheckResult::Reported => format!("last {at} {} new", state.new_items),
                CheckResult::Failed => {
                    let why = state.last_error.as_deref().unwrap_or("no reason recorded");
                    format!("last {at} failed: {why}")
                }
            }
        }
        _ => "not checked yet".to_string(),
    };
    format!(
        "  [checks {source} {} {}; {last}]",
        check.account,
        check.selection.join(",")
    )
}
