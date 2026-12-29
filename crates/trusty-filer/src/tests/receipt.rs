//! The receipt file after a crash. A panic in the rename stands for the
//! crash: `apply` has no buffer, so the file is as a killed process leaves it.

use std::panic::{AssertUnwindSafe, catch_unwind};

use super::*;
use crate::apply::apply_on;
use crate::{Receipt, StepState, undo};

/// Crashes in the only move and returns the tree and its state before.
fn crashed(host: &Fake) -> (Tree, BTreeMap<String, String>) {
    let tree = Tree::new(&[("a.pdf", "1")]);
    let before = tree.state();
    let plan = tree.plan(&[by_extension("pdf", "Docs")]);
    let run = || apply_on(host, &tree.scope(), &plan, &tree.receipt());
    assert!(catch_unwind(AssertUnwindSafe(run)).is_err(), "no crash");
    (tree, before)
}

fn crash() -> Option<OnRename> {
    Some(Box::new(|_, _, _| panic!("simulated crash")))
}

fn states(receipt: &Receipt) -> Vec<StepState> {
    receipt.steps.iter().map(|s| s.state).collect()
}

#[test]
fn a_crash_after_the_move_is_read_as_done() {
    let (tree, before) = crashed(&Fake {
        after_rename: crash(),
        ..Fake::default()
    });
    assert!(tree.at("Docs/a.pdf").exists());
    let receipt = Receipt::load(&tree.scope(), &tree.receipt()).unwrap();
    assert_eq!(states(&receipt), [StepState::Done, StepState::Done]);
    assert!(undo(&tree.scope(), &receipt).unwrap().is_complete());
    assert_eq!(tree.state(), before);
}

#[test]
fn a_crash_before_the_move_is_read_as_not_started() {
    let (tree, before) = crashed(&Fake {
        before_rename: crash(),
        ..Fake::default()
    });
    let receipt = Receipt::load(&tree.scope(), &tree.receipt()).unwrap();
    assert_eq!(states(&receipt), [StepState::Done, StepState::NotStarted]);
    assert!(undo(&tree.scope(), &receipt).unwrap().is_complete());
    assert_eq!(tree.state(), before);
}

#[test]
fn a_crash_and_an_edit_are_read_as_unclear_and_left_alone() {
    let (tree, _) = crashed(&Fake {
        after_rename: crash(),
        ..Fake::default()
    });
    tree.write("Docs/a.pdf", "9");
    let receipt = Receipt::load(&tree.scope(), &tree.receipt()).unwrap();
    assert_eq!(states(&receipt), [StepState::Done, StepState::Unclear]);
    let report = undo(&tree.scope(), &receipt).unwrap();
    assert_eq!(report.refused.len(), 1);
    assert_eq!(tree.state()["Docs/a.pdf"], "9");
}

#[test]
fn a_torn_last_line_is_ignored() {
    let (tree, _) = crashed(&Fake {
        after_rename: crash(),
        ..Fake::default()
    });
    let whole = Receipt::load(&tree.scope(), &tree.receipt()).unwrap();
    let mut text = std::fs::read_to_string(tree.receipt()).unwrap();
    text.push_str("{\"line\":\"do");
    std::fs::write(tree.receipt(), text).unwrap();
    let torn = Receipt::load(&tree.scope(), &tree.receipt()).unwrap();
    assert_eq!(torn, whole);
}

#[test]
fn a_damaged_receipt_is_refused() {
    let tree = Tree::new(&[]);
    let start = "{\"line\":\"start\",\"format\":1,\"ops\":[]}\n";
    for text in [
        String::new(),
        "{\"line\":\"start\"".into(),
        "nonsense\n".into(),
        format!("{start}nonsense\n"),
        format!("{start}{{\"line\":\"done\",\"step\":0}}\n"),
    ] {
        std::fs::write(tree.receipt(), &text).unwrap();
        let result = Receipt::load(&tree.scope(), &tree.receipt());
        assert!(
            matches!(result, Err(FilerError::ReceiptDamaged { .. })),
            "{text}: {result:?}"
        );
    }
    std::fs::write(tree.receipt(), "{\"line\":\"start\",\"format\":2}\n").unwrap();
    let result = Receipt::load(&tree.scope(), &tree.receipt());
    assert!(
        matches!(result, Err(FilerError::Format { found: 2, .. })),
        "{result:?}"
    );
}
