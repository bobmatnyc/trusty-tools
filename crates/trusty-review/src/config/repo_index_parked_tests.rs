//! A parked index is present to both index resolvers (#11417, #11545).
//!
//! Why: the daemon lists a parked index in its `parked` array, not in
//! `indexes`, so `review_pr` and the checkout resolver reported "no index"
//! for an index that one search would reload (#11545).
//! Test: this module.

use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use trusty_common::search_rpc::TRUSTY_SEARCH_SOCKET_ENV;

use super::{RepoIndexError, resolve_repo_index};
use crate::config::ReviewConfig;
use crate::integrations::search_client::HttpSearchClient;
use crate::integrations::search_transport::TRUSTY_SEARCH_URL_ENV;
use crate::integrations::search_transport::fixture::{EnvGuard, FakeSearchSocket, Reply};

/// The root the parked row records; the checkout test rewrites it per run.
const PARKED_ROOT_ENV: &str = "R11545_PARKED_ROOT";

/// A daemon whose only registration for the repo is a parked row. Like
/// trusty-search's `parked_registrations`, it filters parked rows by the
/// `repo_identity` param; the rows themselves carry no identity.
fn parked_only(method: &str, params: &Value) -> Reply {
    let root = std::env::var(PARKED_ROOT_ENV).unwrap_or_else(|_| "/src/tga".to_string());
    let rows = [
        (
            "trusty-git-analytics",
            root.as_str(),
            "bobmatnyc/trusty-git-analytics",
        ),
        ("widget", "/src/globex-widget", "globex/widget"),
        // #13736: real ids carry a hash suffix, so they differ from the repo name.
        (
            "trusty-tools-4e2cf878",
            "/src/trusty-tools",
            "bobmatnyc/trusty-tools",
        ),
        ("widget-1a2b3c4d", "/src/globex-widget-2", "globex/widget"),
    ];
    let filter = params.get("repo_identity").and_then(Value::as_str);
    let parked: Vec<Value> = rows
        .iter()
        .filter(|(_, _, owner)| filter.is_none_or(|f| f == *owner))
        .map(|(id, root, _)| json!({ "id": id, "root_path": root, "root_state": "present" }))
        .collect();
    match method {
        "search.indexes.list" => Ok(json!({
            "indexes": [{ "id": "other", "root_path": "/src/other", "repo_identity": "acme/other" }],
            "parked": parked,
        })),
        _ => Err((-32601, "method not found".to_string(), None)),
    }
}

/// Serve `parked_only` on a fresh socket and build a client over it.
fn parked_client(prefix: &str) -> (tempfile::TempDir, FakeSearchSocket, Vec<EnvGuard>) {
    serve_client(prefix, parked_only)
}

/// Serve `reply` on a fresh socket and point the client env at it.
fn serve_client(
    prefix: &str,
    reply: impl Fn(&str, &Value) -> Reply + Send + Sync + 'static,
) -> (tempfile::TempDir, FakeSearchSocket, Vec<EnvGuard>) {
    let dir = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in("/tmp")
        .expect("tempdir under /tmp");
    let socket = dir.path().join("search.sock");
    let fake = FakeSearchSocket::serve(&socket, reply);
    let guards = vec![
        EnvGuard::set(TRUSTY_SEARCH_SOCKET_ENV, &socket.to_string_lossy()),
        EnvGuard::unset(TRUSTY_SEARCH_URL_ENV),
    ];
    (dir, fake, guards)
}

/// Why: #11545 error arm — `review_pr` must resolve an index the daemon lists
/// only under `parked`, not fail with "no index".
/// Test: this test.
#[serial_test::serial]
#[tokio::test]
async fn review_pr_resolves_an_index_listed_only_as_parked() {
    let (_dir, _fake, _env) = parked_client("r11545r");
    let client = HttpSearchClient::from_config(&ReviewConfig::load(None)).expect("client builds");

    let got = resolve_repo_index(&client, "bobmatnyc", "trusty-git-analytics", None).await;
    assert_eq!(
        got.expect("a parked index is present"),
        "trusty-git-analytics"
    );
}

/// Why: #11545 — a parked `widget` owned by globex/widget must not resolve for
/// bobmatnyc/widget; a bare id match would, unlike a foreign live pin.
/// Test: this test.
#[serial_test::serial]
#[tokio::test]
async fn review_pr_refuses_a_parked_index_of_another_owner() {
    let (_dir, _fake, _env) = parked_client("r11545o");
    let client = HttpSearchClient::from_config(&ReviewConfig::load(None)).expect("client builds");

    let got = resolve_repo_index(&client, "bobmatnyc", "widget", None).await;
    let err = got.expect_err("a parked index of another owner is not this repo's");
    assert!(
        err.to_string().contains("trusty-search index <path>"),
        "{err}"
    );
}

/// Why: #11545 error arm — the checkout resolver behind the context gate must
/// pick a parked index covering the checkout, not clear the index.
/// Test: this test.
#[serial_test::serial]
#[tokio::test]
async fn checkout_resolver_counts_a_parked_index_as_present() {
    let checkout = tempfile::tempdir().expect("checkout dir");
    std::fs::create_dir(checkout.path().join(".git")).expect(".git");
    let root = checkout.path().canonicalize().expect("canonical root");
    let _root = EnvGuard::set(PARKED_ROOT_ENV, &root.to_string_lossy());
    let (_dir, _fake, _env) = parked_client("r11545c");
    let client = HttpSearchClient::from_config(&ReviewConfig::load(None)).expect("client builds");
    let mut config = ReviewConfig::load(None);
    config.search_index = "main".to_string();
    config.search_index_explicit = false;

    let original = std::env::current_dir().expect("cwd");
    std::env::set_current_dir(&root).expect("enter checkout");
    config.resolve_index(&client).await;
    std::env::set_current_dir(original).expect("restore cwd");

    assert_eq!(config.search_index, "trusty-git-analytics");
}

/// Why: #11417 — an id that is neither live nor parked keeps the index remedy.
/// Test: this test.
#[serial_test::serial]
#[tokio::test]
async fn no_index_for_an_unknown_id_keeps_the_index_remedy() {
    let (_dir, _fake, _env) = parked_client("r11417u");
    let client = HttpSearchClient::from_config(&ReviewConfig::load(None)).expect("client builds");

    let err = resolve_repo_index(&client, "acme", "widget", None)
        .await
        .expect_err("no index");
    let text = err.to_string();
    assert!(text.contains("trusty-search index <path>"), "{text}");
}

/// Why: #13736 — a registered id is `<repo>-<8 hex>`, not the repo name, so a
/// bare-name parked check discarded the daemon's own identity-filtered row.
/// Test: this test.
#[serial_test::serial]
#[tokio::test]
async fn review_pr_resolves_a_parked_hash_suffixed_index() {
    let (_dir, _fake, _env) = parked_client("r13736r");
    let client = HttpSearchClient::from_config(&ReviewConfig::load(None)).expect("client builds");

    let got = resolve_repo_index(&client, "bobmatnyc", "trusty-tools", Some("main")).await;
    assert_eq!(
        got.expect("a parked hash-suffixed index is present"),
        "trusty-tools-4e2cf878"
    );
}

/// Why: #13736 — globex/widget's parked `widget-1a2b3c4d` must not resolve for
/// bobmatnyc/widget; only rows filed under this repo's identity count.
/// Test: this test.
#[serial_test::serial]
#[tokio::test]
async fn review_pr_refuses_a_parked_hash_suffixed_index_of_another_owner() {
    let (_dir, _fake, _env) = parked_client("r13736o");
    let client = HttpSearchClient::from_config(&ReviewConfig::load(None)).expect("client builds");

    let got = resolve_repo_index(&client, "bobmatnyc", "widget", Some("widget-1a2b3c4d")).await;
    let err = got.expect_err("a parked index of another owner is not this repo's");
    assert!(matches!(err, RepoIndexError::NoIndex { .. }), "{err}");
}

/// Why: #13736 Fail-Open Check — an unreadable parked listing is no index,
/// never a guess. The fake fails only the third listing (the parked one), so
/// an unfiltered retry or a bare-name guess would return an id.
/// Test: this test.
#[serial_test::serial]
#[tokio::test]
async fn a_failed_parked_listing_is_no_index() {
    let calls = AtomicUsize::new(0);
    let reply = move |method: &str, params: &Value| -> Reply {
        if calls.fetch_add(1, Ordering::SeqCst) == 2 {
            return Err((-32000, "parked listing failed".to_string(), None));
        }
        parked_only(method, params)
    };
    let (_dir, _fake, _env) = serve_client("r13736f", reply);
    let client = HttpSearchClient::from_config(&ReviewConfig::load(None)).expect("client builds");

    let err = resolve_repo_index(&client, "bobmatnyc", "trusty-tools", None)
        .await
        .expect_err("an unreadable parked listing resolves nothing");
    assert!(matches!(err, RepoIndexError::NoIndex { .. }), "{err}");
    assert!(
        err.to_string().contains("parked index ids unreadable"),
        "{err}"
    );
}

/// Why: #13736 — a miss must name the repo identity and every id compared.
/// Test: this test.
#[serial_test::serial]
#[tokio::test]
async fn no_index_names_the_identity_and_the_ids_compared() {
    let (_dir, _fake, _env) = parked_client("r13736n");
    let client = HttpSearchClient::from_config(&ReviewConfig::load(None)).expect("client builds");

    let err = resolve_repo_index(&client, "bobmatnyc", "widget", None)
        .await
        .expect_err("no index");
    let text = err.to_string();
    assert!(
        text.contains("repo_identity \"bobmatnyc/widget\""),
        "{text}"
    );
    assert!(
        text.contains("compared registered index ids [\"other\"]"),
        "{text}"
    );
    assert!(
        text.contains("parked index ids [] filed under bobmatnyc/widget"),
        "{text}"
    );
}

/// A daemon parking several indexes per repo, filtered by identity.
fn many_parked(method: &str, params: &Value) -> Reply {
    let parked: &[&str] = match params.get("repo_identity").and_then(Value::as_str) {
        Some("acme/gadget") => &["gadget-ffff0000", "gadget", "gadget-00001111"],
        Some("acme/gizmo") => &["gizmo-ffff0000", "gizmo-00001111"],
        _ => &[],
    };
    match method {
        "search.indexes.list" => Ok(json!({ "indexes": [], "parked": parked
            .iter()
            .map(|id| json!({ "id": id }))
            .collect::<Vec<_>>() })),
        _ => Err((-32601, "method not found".to_string(), None)),
    }
}

/// Why: #13736 — the choice among several parked ids is deterministic: the
/// pin, then the repo name, then `pick_identity_match`'s order (smallest id).
/// Test: this test.
#[serial_test::serial]
#[tokio::test]
async fn parked_choice_prefers_pin_then_repo_name_then_smallest_id() {
    let (_dir, _fake, _env) = serve_client("r13736p", many_parked);
    let client = HttpSearchClient::from_config(&ReviewConfig::load(None)).expect("client builds");
    let pick = |repo: &'static str, pin: Option<&'static str>| {
        let client = &client;
        async move {
            resolve_repo_index(client, "acme", repo, pin)
                .await
                .expect(repo)
        }
    };

    assert_eq!(
        pick("gadget", Some("gadget-ffff0000")).await,
        "gadget-ffff0000"
    );
    assert_eq!(pick("gadget", Some("gizmo-ffff0000")).await, "gadget");
    assert_eq!(pick("gadget", None).await, "gadget");
    assert_eq!(pick("gizmo", None).await, "gizmo-00001111");
}
