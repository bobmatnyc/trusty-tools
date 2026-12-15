//! Tests for native task lists (#13437).
//!
//! Why: the store and the access rule are file-local, so they are tested in
//! process against a temporary store; the CLI's exit codes are tested against
//! the built binary in `tests/tasks_cli.rs`, and the ask tool in
//! `crate::ask::tests::task_lists_tests`.
//! Test: this module IS the test surface.

mod access_tests;
mod store_tests;

use chrono::{DateTime, Utc};

use super::principal::Principal;
use super::store::{NewList, NewTask, TaskStore};
use super::{Task, TaskList};

/// The assistant every test store acts as.
const ASSISTANT: &str = "izzie";

/// A store under a fresh temporary directory.
fn store() -> (tempfile::TempDir, TaskStore) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = TaskStore::at(dir.path().join("stores").join("tasks.jsonl"), ASSISTANT);
    (dir, store)
}

/// A fixed instant, so folds compare equal.
fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-12T15:00:00Z")
        .expect("rfc3339")
        .with_timezone(&Utc)
}

/// `raw` as a principal.
fn p(raw: &str) -> Principal {
    Principal::parse(raw).expect("principal")
}

/// Create list `name` owned by `owner`, aimed at `target`.
async fn list(store: &TaskStore, owner: &str, name: &str, target: Option<&str>) -> TaskList {
    let owner = p(owner);
    let new = NewList {
        name: name.to_string(),
        owner: owner.clone(),
        target: target.map(p),
        source: Some("thr_0000000000000001".to_string()),
    };
    store
        .create_list(&owner, new, now())
        .await
        .expect("create list")
}

/// Add task `title` to `list` as `by`.
async fn task(store: &TaskStore, by: &str, list: &str, title: &str) -> Task {
    let new = NewTask {
        list: list.to_string(),
        title: title.to_string(),
        ..NewTask::default()
    };
    store.add_task(&p(by), new, now()).await.expect("add task")
}

/// The store file's lines.
fn lines(store: &TaskStore) -> Vec<String> {
    std::fs::read_to_string(store.path())
        .expect("read store")
        .lines()
        .map(str::to_string)
        .collect()
}
