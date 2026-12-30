//! `apply`: nothing happens on a refusal, and nothing is ever overwritten.

use std::os::unix::fs::symlink;

use super::*;
use crate::apply::apply_on;
use crate::host::VolumeKind;
use crate::undo::undo_on;
use crate::{PLAN_FORMAT, Receipt, StepState};

fn apply(tree: &Tree, plan: &Plan) -> Result<Receipt, FilerError> {
    apply_on(&Fake::default(), &tree.scope(), plan, &tree.receipt())
}

/// Two files into two folders, and the plan for them.
fn two() -> (Tree, Plan) {
    let tree = Tree::new(&[("a.pdf", "1"), ("b.txt", "2")]);
    let plan = tree.plan(&[by_extension("pdf", "Docs"), by_extension("txt", "Text")]);
    assert_eq!(plan.ops.len(), 4);
    (tree, plan)
}

/// Applies and checks that a refusal left the tree and the receipts alone.
fn refusal(tree: &Tree, plan: &Plan, host: &Fake) -> FilerError {
    let before = tree.state();
    let result = apply_on(host, &tree.scope(), plan, &tree.receipt());
    assert_eq!(tree.state(), before);
    assert!(!tree.receipt().exists(), "a refused plan has no receipt");
    result.expect_err("the plan must be refused")
}

#[test]
fn apply_refuses_a_stale_plan_whole() {
    let (tree, plan) = two();
    // Same length, other content; the first file is still as planned.
    tree.write("b.txt", "3");
    let error = refusal(&tree, &plan, &Fake::default());
    assert!(matches!(error, FilerError::Stale { .. }), "{error}");

    std::fs::remove_file(tree.at("b.txt")).unwrap();
    let error = refusal(&tree, &plan, &Fake::default());
    assert!(matches!(error, FilerError::Stale { .. }), "{error}");
}

#[test]
fn apply_refuses_a_symlink_swapped_in() {
    let tree = Tree::new(&[("in/a.pdf", "1"), ("Docs/x", "")]);
    let outside = Tree::new(&[("a.pdf", "1")]);
    let plan = tree.plan(&[by_extension("pdf", "Docs")]);
    for dir in ["in", "Docs"] {
        let aside = tree.at("aside");
        std::fs::rename(tree.at(dir), &aside).unwrap();
        symlink(&outside.root, tree.at(dir)).unwrap();
        let error = refusal(&tree, &plan, &Fake::default());
        assert!(matches!(error, FilerError::OutsideScope { .. }), "{error}");

        // A link that stays in scope is refused too.
        std::fs::remove_file(tree.at(dir)).unwrap();
        symlink(&aside, tree.at(dir)).unwrap();
        let error = refusal(&tree, &plan, &Fake::default());
        assert!(matches!(error, FilerError::Refused { .. }), "{error}");
        std::fs::remove_file(tree.at(dir)).unwrap();
        std::fs::rename(&aside, tree.at(dir)).unwrap();
    }
    assert_eq!(outside.state().len(), 1);
}

#[test]
fn apply_refuses_a_plan_edited_to_leave_the_scope() {
    let tree = Tree::new(&[("a.pdf", "1"), ("Docs/x", "")]);
    let plan = tree.plan(&[by_extension("pdf", "Docs")]);
    let outside = Tree::new(&[]);
    for target in [
        outside.at("a.pdf"),
        tree.at("../a.pdf"),
        tree.at("Docs/../../a.pdf"),
    ] {
        let mut edited = plan.clone();
        let Some(Op::Move { to, .. }) = edited.ops.get_mut(0) else {
            panic!("{edited:?}");
        };
        *to = target;
        let error = refusal(&tree, &edited, &Fake::default());
        assert!(matches!(error, FilerError::OutsideScope { .. }), "{error}");
    }
}

#[test]
fn apply_refuses_a_scope_that_no_longer_covers_the_plan() {
    let (tree, plan) = two();
    let other = Tree::new(&[]);
    let result = apply_on(&Fake::default(), &other.scope(), &plan, &tree.receipt());
    assert!(
        matches!(result, Err(FilerError::OutsideScope { .. })),
        "{result:?}"
    );
}

#[test]
fn apply_refuses_a_taken_destination() {
    let (tree, plan) = two();
    tree.write("Text", "a file with the folder's name");
    let error = refusal(&tree, &plan, &Fake::default());
    assert!(matches!(error, FilerError::Taken { .. }), "{error}");
}

#[test]
fn apply_refuses_a_case_or_unicode_equal_destination() {
    let tree = Tree::new(&[("caf\u{e9}.pdf", "1"), ("Docs/x", "")]);
    let plan = tree.plan(&[by_extension("pdf", "Docs")]);
    assert_eq!(plan.ops.len(), 1);
    for taken in ["Docs/CAF\u{c9}.PDF", "Docs/cafe\u{301}.pdf"] {
        tree.write(taken, "other");
        let error = refusal(&tree, &plan, &Fake::default());
        assert!(matches!(error, FilerError::Taken { .. }), "{error}");
        std::fs::remove_file(tree.at(taken)).unwrap();
    }
}

#[test]
fn apply_refuses_when_a_check_has_no_answer() {
    let (tree, plan) = two();
    let host = Fake {
        cloud_error: Some(tree.root.clone()),
        ..Fake::default()
    };
    let error = refusal(&tree, &plan, &host);
    assert!(error.to_string().contains("cloud check failed"), "{error}");
    let host = Fake {
        volumes: vec![(tree.root.clone(), Err("no answer".into()))],
        ..Fake::default()
    };
    let error = refusal(&tree, &plan, &host);
    assert!(error.to_string().contains("volume check failed"), "{error}");
}

#[test]
fn apply_refuses_a_volume_or_cloud_edge_that_appeared() {
    let tree = Tree::new(&[("in/a.pdf", "1"), ("Docs/x", "")]);
    let plan = tree.plan(&[by_extension("pdf", "Docs")]);
    let volume = Volume {
        id: u64::MAX,
        kind: VolumeKind::Usable,
    };
    let host = Fake {
        volumes: vec![(tree.at("Docs"), Ok(volume))],
        ..Fake::default()
    };
    assert!(
        refusal(&tree, &plan, &host)
            .to_string()
            .contains("another volume")
    );
    let host = Fake {
        cloud: vec![tree.at("in")],
        ..Fake::default()
    };
    assert!(
        refusal(&tree, &plan, &host)
            .to_string()
            .contains("cloud-synced")
    );
}

#[test]
fn apply_refuses_a_file_that_became_dataless_or_protected() {
    let (tree, plan) = two();
    let host = Fake {
        dataless: vec![tree.at("b.txt")],
        ..Fake::default()
    };
    let error = refusal(&tree, &plan, &host);
    assert!(error.to_string().contains("only in the cloud"), "{error}");
    tree.write("SKILL.md", "");
    let error = refusal(&tree, &plan, &Fake::default());
    assert!(error.to_string().contains("skill"), "{error}");
}

#[test]
fn apply_refuses_an_unknown_plan_format() {
    let (tree, mut plan) = two();
    plan.format = PLAN_FORMAT + 1;
    let error = refusal(&tree, &plan, &Fake::default());
    assert!(matches!(error, FilerError::Format { .. }), "{error}");
}

#[test]
fn apply_refuses_a_receipt_in_the_job_or_over_a_file() {
    let (tree, plan) = two();
    let before = tree.state();
    std::fs::write(tree.receipt(), "mine").unwrap();
    for place in [tree.at("receipt.jsonl"), tree.receipt(), "relative".into()] {
        let result = apply_on(&Fake::default(), &tree.scope(), &plan, &place);
        assert!(
            matches!(result, Err(FilerError::ReceiptLocation { .. })),
            "{result:?}"
        );
    }
    assert_eq!(tree.state(), before);
    assert_eq!(std::fs::read_to_string(tree.receipt()).unwrap(), "mine");
}

#[test]
fn a_destination_taken_in_a_race_is_not_overwritten() {
    let (tree, plan) = two();
    let host = Fake {
        before_rename: Some(Box::new(|_, _, to| std::fs::write(to, "theirs"))),
        ..Fake::default()
    };
    let receipt = apply_on(&host, &tree.scope(), &plan, &tree.receipt()).unwrap();
    assert_eq!(receipt.failure.as_ref().and_then(|f| f.step), Some(1));
    assert_eq!(receipt.steps[1].state, StepState::NotStarted);
    let state = tree.state();
    assert_eq!((&*state["a.pdf"], &*state["Docs/a.pdf"]), ("1", "theirs"));
}

/// #14734: the swap happens after every check, just before the rename. A
/// rename by path would follow the link out of the granted folder.
#[test]
fn a_parent_swapped_for_a_symlink_during_the_move_keeps_files_in_scope() {
    for dir in ["Docs", "in"] {
        let tree = Tree::new(&[("in/a.pdf", "1"), ("Docs/x", "")]);
        // Outside, a file the source link would bring in.
        let outside = Tree::new(&[("a.pdf", "theirs"), ("keep", "")]);
        let plan = tree.plan(&[by_extension("pdf", "Docs")]);
        assert_eq!(moves(&tree, &plan), [pair("in/a.pdf", "Docs/a.pdf")]);
        if dir == "Docs" {
            std::fs::remove_file(outside.at("a.pdf")).unwrap();
        }
        let before = outside.state();
        let (real, aside, link) = (tree.at(dir), tree.at("aside"), outside.root.clone());
        let host = Fake {
            before_rename: Some(Box::new(move |n, _, _| {
                if n == 0 {
                    std::fs::rename(&real, &aside)?;
                    symlink(&link, &real)?;
                }
                Ok(())
            })),
            ..Fake::default()
        };
        let receipt = apply_on(&host, &tree.scope(), &plan, &tree.receipt()).unwrap();
        assert_eq!(outside.state(), before, "{dir}: {receipt:?}");
        let state = tree.state();
        if dir == "Docs" {
            // Moved into the folder that was opened, which is now `aside`; the
            // check after the move cannot find it, and the way back is a link.
            assert_eq!(state["aside/a.pdf"], "1");
            assert_eq!(receipt.steps[0].state, StepState::Unclear);
        } else {
            assert_eq!(state["Docs/a.pdf"], "1");
            assert!(receipt.is_complete(), "{receipt:?}");
        }
    }
}

#[test]
fn apply_stops_at_the_first_failure_and_undo_restores() {
    let (tree, plan) = two();
    let before = tree.state();
    let host = Fake {
        before_rename: Some(Box::new(|n, _, _| match n {
            1 => Err(io::Error::other("disk trouble")),
            _ => Ok(()),
        })),
        ..Fake::default()
    };
    let receipt = apply_on(&host, &tree.scope(), &plan, &tree.receipt()).unwrap();
    assert!(!receipt.is_complete());
    assert_eq!(receipt.finished().count(), 3, "two folders and one file");
    let failure = receipt.failure.as_ref().unwrap();
    assert_eq!(
        (failure.step, failure.state),
        (Some(3), StepState::NotStarted)
    );
    assert!(failure.message.contains("disk trouble"));
    let loaded = Receipt::load(&tree.scope(), &tree.receipt()).unwrap();
    assert_eq!(loaded, receipt);

    let report = undo_on(&Fake::default(), &tree.scope(), &receipt).unwrap();
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(tree.state(), before);
}

#[test]
fn a_file_edited_during_apply_is_put_back() {
    let (tree, plan) = two();
    let host = Fake {
        before_rename: Some(Box::new(|n, from, _| match n {
            0 => std::fs::write(from, "edited"),
            _ => Ok(()),
        })),
        ..Fake::default()
    };
    let receipt = apply_on(&host, &tree.scope(), &plan, &tree.receipt()).unwrap();
    assert_eq!(receipt.steps[1].state, StepState::NotStarted);
    assert!(receipt.failure.is_some());
    assert_eq!(tree.state()["a.pdf"], "edited");
}

#[test]
fn apply_moves_the_files_and_keeps_their_dates() {
    let (tree, plan) = two();
    let receipt = apply(&tree, &plan).unwrap();
    assert!(receipt.is_complete());
    let state = tree.state();
    assert_eq!((&*state["Docs/a.pdf"], &*state["Text/b.txt"]), ("1", "2"));
    assert_eq!(state.len(), 4);
    let date = tree
        .at("Docs/a.pdf")
        .metadata()
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(date, UNIX_EPOCH + Duration::from_secs(MARCH));
}

#[test]
fn a_failed_journal_write_leaves_a_receipt_that_loads() {
    // Line 0 is the start, then two lines per step, and line 9 is the end.
    for n in 1..=9 {
        let (tree, plan) = two();
        let before = tree.state();
        let host = Fake {
            torn_line: Some(n),
            ..Fake::default()
        };
        let receipt = apply_on(&host, &tree.scope(), &plan, &tree.receipt()).unwrap();
        let failure = receipt.failure.as_ref().unwrap();
        assert!(failure.message.contains("disk full"), "{failure:?}");
        let loaded = Receipt::load(&tree.scope(), &tree.receipt()).unwrap();
        assert_eq!(loaded.steps, receipt.steps, "line {n}");
        let report = undo_on(&Fake::default(), &tree.scope(), &loaded).unwrap();
        assert!(report.is_complete(), "line {n}: {report:?}");
        assert_eq!(tree.state(), before, "line {n}");
    }
}
