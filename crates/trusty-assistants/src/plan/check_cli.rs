//! The check flags of `ta plan add` and the `ta plan edit` verb (#12800).
//!
//! Why: kept apart from `cli` so that file stays under the size cap.
//! What: [`check_from`] turns `--check`, `--account`, `--select` and
//! `--exclude` into a [`CheckSpec`] and refuses a source or an account this
//! assistant cannot read; [`edit`] changes a plan in place; [`check_words`] is the part of a
//! list line that says how the last check ended.
//! Test: `super::tests::check_cli_tests`; `tests/plan_cli.rs`
//! (`a_check_is_added_edited_and_listed`).

use chrono::{SecondsFormat, Utc};

use super::PlanError;
use super::check::{CheckResult, CheckSource, CheckSpec, DEFAULT_CHECK_RULE, PlanEdit};
use super::cli::{Flags, RULE_FLAGS, rule_from, store_of};
use super::rule::Rule;
use super::store::Plan;
use crate::assistants::AssistantHome;

/// The sources a check may name one day; this build cannot read them.
const NOT_YET: &[&str] = &["sms", "whatsapp"];

/// The check the flags ask for, `None` without `--check`.
///
/// What: `--account` and `--select` go with `--check email`, which needs
/// `--account`; `--exclude` goes with `--check slack`. A source this build
/// cannot read is refused with that reason.
/// Test: `super::tests::check_cli_tests::a_source_that_is_not_available_is_refused`,
/// `super::tests::check_slack_store_tests::the_flags_make_and_edit_a_slack_check`.
pub(crate) fn check_from(flags: &Flags) -> Result<Option<CheckSpec>, PlanError> {
    let usage = |why: &str| Err(PlanError::Usage(why.to_string()));
    let source = flags.one("--check");
    let mail_flag = flags.has("--account") || flags.has("--select");
    if mail_flag && !source.is_some_and(|s| s == "email" || NOT_YET.contains(&s)) {
        return usage("`--account` and `--select` need `--check email`");
    }
    if flags.has("--exclude") && source != Some("slack") {
        return usage("`--exclude` needs `--check slack`");
    }
    let Some(source) = source else {
        return Ok(None);
    };
    if NOT_YET.contains(&source) {
        return Err(PlanError::Check(format!(
            "`{source}` is not available to an assistant as a check; `email` and `slack` are"
        )));
    }
    if source == "slack" {
        return CheckSpec::slack(ids_from(flags).unwrap_or_default()).map(Some);
    }
    if source != "email" {
        return usage(&format!(
            "unknown check `{source}`; give `email` or `slack`"
        ));
    }
    let account = flags
        .one("--account")
        .ok_or_else(|| PlanError::Usage("`--check email` needs `--account <profile>`".into()))?;
    CheckSpec::email(account, labels_from(flags).unwrap_or_default()).map(Some)
}

/// Refuse a check of an account `home` may not check
/// ([`super::check_account::allowed`]), and a Slack check of a home that may
/// have none ([`super::check_slack_home::allowed`]).
/// Test: `super::tests::check_cli_tests::an_account_the_home_does_not_list_is_refused`,
/// `super::tests::check_cli_tests::a_check_may_read_only_an_account_of_its_own_assistant`,
/// `super::tests::check_slack_tick_tests::a_home_that_may_not_check_slack_is_refused_with_no_call`.
pub(crate) fn account_allowed(home: &AssistantHome, check: &CheckSpec) -> Result<(), PlanError> {
    match check.source {
        CheckSource::Slack => super::check_slack_home::allowed(home),
        _ => super::check_account::allowed(home, &check.account),
    }
    .map_err(PlanError::Check)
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

/// `--exclude a,b` as its channel ids, `None` when the flag is absent; an
/// empty value is an empty list, which takes every exclusion back.
fn ids_from(flags: &Flags) -> Option<Vec<String>> {
    let raw = flags.one("--exclude")?;
    let ids = raw.split(',').map(str::trim).filter(|id| !id.is_empty());
    Some(ids.map(str::to_string).collect())
}

/// `ta plan edit <plan_id> [rule] [--select <labels>] [--exclude <ids>]`.
///
/// What: at least one change is needed, and every other flag is refused, so an
/// edit never looks as if it changed something it did not.
/// Test: `super::tests::check_cli_tests::an_edit_takes_a_rule_and_labels_only`,
/// `super::tests::check_slack_store_tests::the_flags_make_and_edit_a_slack_check`.
pub(crate) async fn edit(flags: &Flags) -> Result<Plan, PlanError> {
    let (id, change) = edit_from(flags)?;
    store_of(id).await?.change(id, change, Utc::now()).await
}

/// What [`edit`] was asked to change.
pub(crate) fn edit_from(flags: &Flags) -> Result<(&str, PlanEdit), PlanError> {
    let usage = |why: &str| Err(PlanError::Usage(why.to_string()));
    let [id] = flags.positional.as_slice() else {
        return usage("`plan edit` takes one <plan_id>");
    };
    let known = |flag: &str| {
        RULE_FLAGS.contains(&flag) || ["--select", "--exclude", "--json"].contains(&flag)
    };
    let mut given = flags.values.keys().chain(&flags.switches);
    if let Some(flag) = given.find(|f| !known(f.as_str())) {
        return usage(&format!(
            "`plan edit` changes the rule, `--select` and `--exclude` only, not `{flag}`; \
             for anything else delete the plan and add a new one"
        ));
    }
    let rule = match RULE_FLAGS.iter().any(|f| flags.has(f)) {
        true => Some(rule_from(flags)?),
        false => None,
    };
    let change = PlanEdit {
        rule,
        selection: labels_from(flags),
        exclude: ids_from(flags),
    };
    if change == PlanEdit::default() {
        return usage("`plan edit` needs a new rule, `--select <labels>` or `--exclude <ids>`");
    }
    Ok((id.as_str(), change))
}

/// What a list line adds for a plan with a check; empty without one.
/// Test: `super::tests::check_cli_tests::a_list_line_says_how_the_last_check_ended`.
pub(crate) fn check_words(plan: &Plan) -> String {
    let (Some(check), Some(state)) = (&plan.check, &plan.check_state) else {
        return String::new();
    };
    let what = format!("{} {}", check.account, check.selection.join(","));
    let what = match check.source {
        CheckSource::Email => format!("email {what}"),
        CheckSource::Slack => format!("slack, {} channel(s) excluded", check.exclude.len()),
        CheckSource::Unknown => format!("unknown source {what}"),
    };
    let gap = match &state.gap {
        Some(gap) => format!(" (not complete: {gap})"),
        None => String::new(),
    };
    let last = match (state.last_checked_at, state.last_result) {
        (Some(at), Some(result)) => {
            let at = at.to_rfc3339_opts(SecondsFormat::Secs, true);
            match result {
                CheckResult::NothingNew => format!("last {at} nothing new"),
                CheckResult::Partial => format!("last {at} nothing in what was read{gap}"),
                CheckResult::Reported => format!("last {at} {} new{gap}", state.new_items),
                CheckResult::Failed => {
                    let why = state.last_error.as_deref().unwrap_or("no reason recorded");
                    format!("last {at} failed: {why}")
                }
            }
        }
        _ => "not checked yet".to_string(),
    };
    format!("  [checks {what}; {last}]")
}
