//! Tests for the `tctl install` agent and skill deploy (#12488). The content
//! step's `FakeRunner` stands in for `tm`, so no test deploys anything.

use super::*;
use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};

/// With trusty-mpm not placed, nothing runs.
#[test]
fn no_agent_skill_deploy_without_trusty_mpm_12488() {
    let runner = FakeRunner::succeeding();
    let placed = vec![(
        "trusty-search".to_owned(),
        PathBuf::from("/x/trusty-search"),
    )];
    assert_eq!(run_after_content(&placed, None, &runner, true), None);
    assert!(runner.calls().is_empty());
}

/// A `tm` that cannot be started is a failed step naming `tm install`.
#[test]
fn an_unstartable_tm_is_a_failed_deploy_12488() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runner = FakeRunner::answering(|| Err(std::io::Error::other("no such file")));
    let outcome =
        run_after_content(&placed_with_mpm(dir.path()), None, &runner, true).expect("the step ran");
    assert!(!outcome.ok);
    assert!(outcome.detail.contains("could not run"), "{outcome:?}");
    assert!(outcome.detail.contains("run `tm install`"), "{outcome:?}");
}
