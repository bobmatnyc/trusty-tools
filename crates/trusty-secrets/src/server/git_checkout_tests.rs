//! A request's project directory belongs to an ordinary git checkout.
//!
//! A child of `wire_tests`, so it shares that module's fixture, in-memory
//! backends and fake process table.
//!
//! Test: itself.

use super::*;
use crate::store::git_checkout_tests::{clone_with_tracked_git_files, git};

/// The value a grant for `project` opens, or the kind that refuses it.
async fn value_or_refusal(fx: &Fixture, project: &Path) -> String {
    let params = json!({"project": project.display().to_string(), "child_pid": me(),
                        "keys": ["API_KEY"], "ttl_secs": 600});
    let grant = call(&fx.settings.socket, method::GRANT, params).await;
    if grant.error.is_some() {
        return fixed_error(&grant, method::GRANT).as_str().to_owned();
    }
    let token = ok(grant)["token"].as_str().unwrap().to_owned();
    let resolve = resolve_params(&token, "API_KEY");
    let answer = ok(call(&fx.settings.socket, method::RESOLVE, resolve).await);
    answer["value"].as_str().unwrap().to_owned()
}

/// Why: a project directory must belong to an ordinary git checkout. A
/// tracked directory with git's file names gives no identity, so no scopes,
/// no key names and no value; the clone's root still opens its own key.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_project_must_belong_to_an_ordinary_checkout() {
    let fx = fixture();
    seed(&fx, "API_KEY", "invented-web-value", true);
    SecretStore::new(
        Arc::clone(&fx.keychain) as Arc<dyn SecretBackend>,
        NamesIndex::at(&fx.settings.index_root),
    )
    .set(
        &vault("trusty/other/service"),
        &key("API_KEY"),
        &SecretValue::new("invented-service-value"),
    )
    .unwrap();
    git(&fx.repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let clone = fx.tmp.path().join("clone");
    let tracked = clone_with_tracked_git_files(&fx.repo, &clone);

    let (state, _grants) = state_with(&fx, procs_with_me());
    let server = fx.start_state(state).await;
    let root_value = value_or_refusal(&fx, &clone).await;
    let mut answers = Vec::new();
    for dir in &tracked {
        let params = json!({"project": dir.display().to_string()});
        let scopes = call(&fx.settings.socket, method::SCOPES, params).await;
        answers.push((value_or_refusal(&fx, dir).await, scopes.result));
    }
    server.stop().await;

    assert_eq!(root_value, "invented-web-value");
    let refused = ("project_unresolved".to_owned(), None);
    assert_eq!(answers, vec![refused; tracked.len()], "{tracked:?}");
}
