//! The check flags of `ta plan add` and `ta plan edit` (#12800).
//! Test: this file IS the test.

use chrono_tz::Tz;

use super::tick_tests::plan;
use super::{argv, utc};
use crate::assistants::{AssistantHome, AssistantInstanceId};
use crate::plan::PlanError;
use crate::plan::check::{CheckResult, CheckSpec, DEFAULT_CHECK_RULE};
use crate::plan::check_cli::{
    account_allowed, check_from, check_words, edit_from, rule_or_default,
};
use crate::plan::cli::scan;
use crate::plan::rule::Rule;
use crate::plan::store::PlanStore;

fn check(words: &[&str]) -> Result<Option<CheckSpec>, PlanError> {
    check_from(&scan(&argv(words)).expect("scan"))
}

/// Criterion 7: SMS and WhatsApp are refused with the reason, and any other
/// name is a usage error; none is saved.
#[test]
fn a_source_that_is_not_available_is_refused() {
    for source in ["sms", "whatsapp"] {
        let refused = check(&["--check", source, "--account", "work"]);
        let Err(PlanError::Check(why)) = refused else {
            panic!("{source}: {refused:?}");
        };
        assert!(
            why.contains(source) && why.contains("not available"),
            "{why}"
        );
    }
    for bad in [
        &["--check", "pager", "--account", "work"][..],
        &["--check", "email"],
        &["--account", "work"],
        &["--select", "INBOX"],
    ] {
        let refused = check(bad);
        assert!(matches!(refused, Err(PlanError::Usage(_))), "{refused:?}");
        assert!(refused.expect_err("refused").is_refusal());
    }
    assert_eq!(check(&["--hourly"]).expect("no check"), None);
    let labels = [
        "--check",
        "email",
        "--account",
        "work",
        "--select",
        "INBOX, News",
    ];
    let spec = check(&labels).expect("spec").expect("a check");
    assert_eq!(spec.selection, ["INBOX", "News"]);
}

/// Criterion 6: the save is refused for an account the home does not list, and
/// for a home that lists none.
#[test]
fn an_account_the_home_does_not_list_is_refused() {
    let root = tempfile::tempdir().expect("root");
    let id = AssistantInstanceId::new("demo-a").expect("id");
    let home = AssistantHome::under(root.path(), id);
    std::fs::create_dir_all(home.path()).expect("home");
    let spec = |account: &str| CheckSpec::email(account, Vec::new()).expect("spec");
    let none = account_allowed(&home, &spec("work"));
    assert!(matches!(none, Err(PlanError::Check(_))), "{none:?}");
    let table = "[gworkspace]\naccounts = [\"work\", \"side\"]\n";
    std::fs::write(home.config_path(), format!("id = \"demo-a\"\n\n{table}")).expect("config");
    for listed in ["work", "side"] {
        account_allowed(&home, &spec(listed)).expect(listed);
    }
    let refused = account_allowed(&home, &spec("other"));
    let Err(PlanError::Check(why)) = refused else {
        panic!("{refused:?}");
    };
    assert!(why.contains("other") && !why.contains("side"), "{why}");
}

/// B1, both directions: an assistant with a main account may check that one
/// and no other, although its chat list names more; one with a list only may
/// not check another assistant's main account, and nothing when another
/// assistant's settings cannot be read.
#[test]
fn a_check_may_read_only_an_account_of_its_own_assistant() {
    const LISTS_BOTH: &str = "account = \"work\"\naccounts = [\"side\"]";
    const LIST_ONLY: &str = "accounts = [\"work\", \"side\"]";
    let root = tempfile::tempdir().expect("root");
    let [one, two] = ["demo-a", "demo-b"].map(|name| {
        let id = AssistantInstanceId::new(name).expect("id");
        let home = AssistantHome::under(root.path(), id);
        std::fs::create_dir_all(home.path()).expect("home");
        std::fs::write(home.path().join("instructions.md"), "You help.\n").expect("md");
        home
    });
    let settings = |home: &AssistantHome, table: &str| {
        let text = format!("id = \"{}\"\n\n[gworkspace]\n{table}\n", home.id());
        std::fs::write(home.config_path(), text).expect("config");
    };
    let spec = |account: &str| CheckSpec::email(account, Vec::new()).expect("spec");
    // (settings of demo-a, of demo-b, account, may demo-a check it)
    for (mine, theirs, account, allowed) in [
        (LISTS_BOTH, "account = \"side\"", "work", true),
        (LISTS_BOTH, "account = \"side\"", "side", false),
        (LISTS_BOTH, "account = \"other\"", "side", false),
        ("account = \"side\"", LISTS_BOTH, "side", true),
        ("account = \"side\"", LISTS_BOTH, "work", false),
        (LIST_ONLY, "account = \"side\"", "work", true),
        (LIST_ONLY, "account = \"side\"", "side", false),
        (LIST_ONLY, "accounts = [\"side\"]", "side", true),
        (LIST_ONLY, "account = [broken", "work", false),
        ("account = \"work\"", "account = [broken", "work", true),
        ("account = \"\"", LIST_ONLY, "work", false),
    ] {
        settings(&one, mine);
        settings(&two, theirs);
        let got = account_allowed(&one, &spec(account));
        assert_eq!(
            got.is_ok(),
            allowed,
            "{mine} / {theirs} / {account}: {got:?}"
        );
    }
}

#[test]
fn a_check_defaults_to_every_15_minutes() {
    let spec = CheckSpec::email("work", Vec::new()).expect("spec");
    let bare = scan(&argv(&["--account", "work"])).expect("scan");
    let rule = rule_or_default(&bare, Some(&spec)).expect("rule");
    assert_eq!(rule, Rule::Every { secs: 900 });
    let given = scan(&argv(&["--every", "1h"])).expect("scan");
    let rule = rule_or_default(&given, Some(&spec)).expect("rule");
    assert_eq!(rule, Rule::Every { secs: 3600 });
    let plain = rule_or_default(&bare, None);
    assert!(matches!(plain, Err(PlanError::Usage(_))), "{plain:?}");
}

/// Criterion 2: what an edit may change, and nothing else silently ignored.
#[test]
fn an_edit_takes_a_rule_and_labels_only() {
    let words = argv(&["abc", "--every", "30m", "--select", "INBOX,News", "--json"]);
    let flags = scan(&words).expect("scan");
    let (id, change) = edit_from(&flags).expect("edit");
    assert_eq!(id, "abc");
    assert_eq!(change.rule, Some(Rule::Every { secs: 1800 }));
    assert_eq!(change.selection, Some(argv(&["INBOX", "News"])));
    assert_eq!(change.exclude, None);
    for bad in [
        &["abc"][..],
        &["--every", "30m"],
        &["abc", "--account", "side"],
        &["abc", "--every", "30m", "--tz", "UTC"],
        &["abc", "--every", "30m", "--monitor"],
        &["abc", "--every", "30m", "--hourly"],
    ] {
        let flags = scan(&argv(bad)).expect("scan");
        let refused = edit_from(&flags);
        assert!(matches!(refused, Err(PlanError::Usage(_))), "{bad:?}");
    }
}

/// Criterion 10: the text line and the JSON view name the last check.
#[tokio::test]
async fn a_list_line_says_how_the_last_check_ended() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = PlanStore::at(dir.path().join("plans.jsonl"));
    let created = utc("2027-01-01T00:00:00Z");
    let spec = CheckSpec::email("work", Vec::new()).expect("spec");
    let mut found = store
        .add_check(plan(DEFAULT_CHECK_RULE, Tz::UTC), spec, created)
        .await
        .expect("add");
    let head = "  [checks email work INBOX; ";
    assert_eq!(check_words(&found), format!("{head}not checked yet]"));
    let state = found.check_state.as_mut().expect("state");
    state.last_checked_at = Some(utc("2027-01-01T00:15:00Z"));
    state.last_result = Some(CheckResult::Failed);
    state.last_error = Some("no sign-in".to_string());
    assert_eq!(
        check_words(&found),
        format!("{head}last 2027-01-01T00:15:00Z failed: no sign-in]")
    );
    let view = serde_json::to_value(&found).expect("view");
    assert_eq!(view["check"]["source"], "email");
    assert_eq!(view["check"]["account"], "work");
    assert_eq!(view["check_state"]["last_result"], "failed");
    assert_eq!(view["check_state"]["last_error"], "no sign-in");
    assert_eq!(
        view["check_state"]["last_checked_at"],
        "2027-01-01T00:15:00Z"
    );
    assert!(view["check_state"].get("position").is_none(), "{view}");
    found.check = None;
    assert_eq!(check_words(&found), "");
}
