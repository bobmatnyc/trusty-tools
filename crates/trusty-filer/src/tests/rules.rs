//! Rule conditions and the empty rerun.

use chrono::NaiveDate;

use super::*;
use crate::names::fold_key;
use crate::rules::compile;
use crate::{apply, plan};

fn rule(when: Match) -> Rule {
    Rule {
        when,
        into: "Hit".into(),
    }
}

#[test]
fn bad_rules_are_refused() {
    let into = |s: &str| by_glob("**", s);
    for bad in [
        rule(Match::default()),
        by_extension(".pdf", "Docs"),
        by_glob("[", "Docs"),
        into(""),
        into("/abs"),
        into("a//b"),
        into("../up"),
        into("a/../b"),
        into(".hidden"),
        into("New.app/x"),
        into("{week}"),
    ] {
        let result = compile(std::slice::from_ref(&bad));
        assert!(
            matches!(result, Err(FilerError::Rule { index: 1, .. })),
            "accepted {bad:?}"
        );
    }
    let misspelled = r#"{"when":{"extension":["pdf"],"glob":"**"},"into":"Docs"}"#;
    assert!(serde_json::from_str::<Rule>(misspelled).is_err());
}

#[test]
fn each_condition_selects_its_files() {
    let tree = Tree::new(&[("a/one.PDF", ""), ("a/b/two.txt", ""), ("old.txt", "")]);
    tree.date("old.txt", MARCH - 1);
    let day = NaiveDate::from_ymd_opt(2026, 3, 5);
    let text = |s: &str| Some(s.to_string());
    let cases: [(Match, &[&str]); 7] = [
        (
            Match {
                glob: text("a/*"),
                ..Match::default()
            },
            &["a/one.PDF"],
        ),
        (
            Match {
                glob: text("A/**"),
                ..Match::default()
            },
            &["a/one.PDF", "a/b/two.txt"],
        ),
        (
            Match {
                extensions: vec!["pdf".into()],
                ..Match::default()
            },
            &["a/one.PDF"],
        ),
        (
            Match {
                name: text("t*"),
                ..Match::default()
            },
            &["a/b/two.txt"],
        ),
        (
            Match {
                modified_from: day,
                ..Match::default()
            },
            &["a/one.PDF", "a/b/two.txt"],
        ),
        (
            Match {
                modified_before: day,
                ..Match::default()
            },
            &["old.txt"],
        ),
        // All conditions must hold.
        (
            Match {
                glob: text("a/**"),
                name: text("one*"),
                ..Match::default()
            },
            &["a/one.PDF"],
        ),
    ];
    for (when, expected) in cases {
        let mut from: Vec<_> = moves(&tree, &tree.plan(&[rule(when.clone())]))
            .into_iter()
            .map(|(from, _)| from)
            .collect();
        from.sort();
        let mut expected = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(from, expected, "{when:?}");
    }
}

#[test]
fn the_first_match_wins_and_dates_fill_the_folder() {
    let tree = Tree::new(&[("a.pdf", ""), ("b.txt", "")]);
    let plan = tree.plan(&[
        by_extension("pdf", "Docs/{year}/{month}-{day}"),
        by_glob("**", "Rest"),
    ]);
    assert_eq!(
        moves(&tree, &plan),
        [
            pair("a.pdf", "Docs/2026/03-05/a.pdf"),
            pair("b.txt", "Rest/b.txt")
        ]
    );
}

#[test]
fn fold_key_joins_case_and_normalization() {
    assert_eq!(fold_key("CAFE\u{301}.txt"), fold_key("caf\u{e9}.TXT"));
    assert_ne!(fold_key("cafe.txt"), fold_key("caf\u{e9}.txt"));
}

/// Applies `rules` for real and returns the plan made afterwards.
fn rerun(tree: &Tree, rules: &[Rule]) -> Plan {
    let (scope, job) = (tree.scope(), tree.job(rules));
    let first = plan(&scope, &job).unwrap();
    assert!(!first.is_empty());
    let receipt = apply(&scope, &first, &tree.receipt()).unwrap();
    assert!(receipt.is_complete(), "{:?}", receipt.failure);
    plan(&scope, &job).unwrap()
}

#[test]
fn a_rerun_on_the_result_is_empty() {
    let tree = Tree::new(&[("in/a.pdf", ""), ("in/b.txt", ""), ("c.pdf", "")]);
    let again = rerun(
        &tree,
        &[by_extension("pdf", "Docs/{year}"), by_glob("**", "Rest")],
    );
    assert!(again.is_empty(), "{again:?}");
    let reason = tree.reason(&again, "Docs/2026/a.pdf");
    assert_eq!(reason, Some(&SkipReason::InPlace));
}

#[test]
fn a_rerun_is_empty_when_an_earlier_glob_matches_the_new_place() {
    // After the move to `Docs`, rule 1 matches `Docs/a.pdf`.
    let tree = Tree::new(&[("in/a.pdf", "")]);
    let again = rerun(
        &tree,
        &[by_glob("Docs/*", "Archive"), by_extension("pdf", "Docs")],
    );
    assert!(again.is_empty(), "{again:?}");
}

#[test]
fn a_name_freed_by_an_earlier_move_is_used() {
    // `a/x.txt` comes first in walk order, so it waits until `b/x.txt` is gone.
    let tree = Tree::new(&[("a/x.txt", "1"), ("b/x.txt", "2")]);
    tree.date("b/x.txt", MARCH - 1);
    let day = NaiveDate::from_ymd_opt(2026, 3, 5);
    let new = Match {
        modified_from: day,
        ..Match::default()
    };
    let old = Match {
        modified_before: day,
        ..Match::default()
    };
    let rules = [(new, "b"), (old, "c")].map(|(when, into)| Rule {
        when,
        into: into.into(),
    });
    let plan = tree.plan(&rules);
    assert_eq!(
        moves(&tree, &plan),
        [pair("b/x.txt", "c/x.txt"), pair("a/x.txt", "b/x.txt")]
    );
    let again = rerun(&tree, &rules);
    assert_eq!(std::fs::read_to_string(tree.at("b/x.txt")).unwrap(), "1");
    assert!(again.is_empty(), "{again:?}");
}
