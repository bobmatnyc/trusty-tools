//! Tests for `pm_guard_work_budget.rs`.

use std::panic::{AssertUnwindSafe, catch_unwind};

use super::*;

/// What `f` returns under a budget of `limit` units, or the refusal text.
fn within<T>(limit: u64, f: impl FnOnce() -> T) -> Result<T, &'static str> {
    open(limit);
    let out = catch_unwind(AssertUnwindSafe(f));
    let out = out.map_err(|caught| refusal(&*caught).expect("only the budget unwinds"));
    LEFT.set(None);
    out
}

/// A charge past the limit ends the read, and so does every later one.
#[test]
fn a_spent_budget_stays_spent() {
    assert_eq!(within(10, || spend(9)), Ok(()));
    assert_eq!(within(10, || spend(11)), Err(REASON));
    let swallowed = within(10, || {
        assert!(catch_unwind(|| spend(11)).is_err());
        spend(1);
    });
    assert_eq!(swallowed, Err(REASON));
}

/// Without [`open`] no charge has an effect.
#[test]
fn no_open_budget_is_no_limit() {
    spend(usize::MAX);
    assert!(try_spend(usize::MAX));
}

/// Each rule whose work can grow faster than its command charges that work, so
/// a small budget stops it; the same shape at an ordinary size does not.
#[test]
fn each_rule_whose_work_can_outgrow_its_command_is_charged() {
    use crate::commands::pm_guard_bash::evaluate_destructive_delete_command;
    use crate::commands::pm_guard_bash::fleet_relaunch::evaluate_fleet_relaunch;
    use crate::commands::pm_guard_secret_consumers::evaluate_gh_api_secret_delete;
    use crate::commands::pm_guard_secret_script::presence_key::evaluate_script_body_presence_key;
    use crate::commands::pm_guard_secret_store_tree::store_tree_read_at;
    use crate::commands::pm_guard_secret_substitution_read::evaluate_substitution_read_command;

    let cwd = std::path::Path::new("/no-such-dir");
    let values: String = (0..60).map(|n| format!("A=/v{n};")).collect();
    type Rule<'a> = &'a dyn Fn(&str) -> bool;
    let delete: Rule = &|c| evaluate_destructive_delete_command(c, cwd).is_some();
    let script: Rule = &|c| evaluate_script_body_presence_key(c, cwd).is_some();
    // #13935: a brace x glob word is matched against every store path.
    let store: Rule = &|c| {
        let input = serde_json::json!({ "command": c });
        let home = std::path::Path::new("/home/user");
        store_tree_read_at("Bash", Some(&input), Some(cwd), home).is_some()
    };
    let globs = "ls ~/.{a,b,c,d}{e,f,g,h}{i,j,k,l}* ;";
    let rows: [(&str, &str, &str, Rule); 6] = [
        ("delete", "", "cd a;", delete),
        ("script", ">/tmp/", "${", script),
        ("gh api", "A=1;", "$A ", &|c| {
            evaluate_gh_api_secret_delete(c).is_some()
        }),
        ("relaunch", "", "$(>a);", &|c| {
            evaluate_fleet_relaunch(c).is_some()
        }),
        ("secret write", &values, ">$A;", &|c| {
            evaluate_substitution_read_command(c).is_some()
        }),
        ("credential store", "", globs, store),
    ];
    for (name, head, part, rule) in rows {
        let long = format!("{head}{}", part.repeat(4_000));
        assert_eq!(within(2_000_000, || rule(&long)), Err(REASON), "{name}");
        let short = format!("{head}{}", part.repeat(3));
        assert!(within(2_000_000, || rule(&short)).is_ok(), "{name}");
    }
}
