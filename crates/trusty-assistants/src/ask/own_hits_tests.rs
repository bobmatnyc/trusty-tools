//! Own-palace hits on the bound `memory_recall_deep` path (#13549), and for an
//! own palace configured as an alias (#13550).
//!
//! Why: the #13523 filter sat on the ask's MCP reads only; a deep recall
//! through `tools::assistant_memory` returned every hit the daemon sent.
//! What: a `uds_mock` daemon answers one fixed recall envelope to
//! `execute_in_palace`, the seam that runs the bound memory operations; the
//! #13550 tests also give [`keep_own`] an envelope directly.
//! Test: this module IS the test surface.

use serde_json::{Value, json};

use super::{Dropped, Held, keep_own};
use crate::ask::memory_read::OwnPalace;
use crate::assistants::memory_policy::MemoryPolicy;
use crate::tools::ToolResult;
use crate::tools::assistant_memory::execute_in_palace;
use crate::tools::assistant_memory::m47_tests::run_bound;
use crate::uds_mock::{self, RpcError};

/// The assistant's own palace, as its config names it.
const OWN: &str = "a-notes";
/// The palace [`OWN`] resolves to when it is an alias (#13550).
const CANONICAL: &str = "notes-canonical";
/// An own-palace fact.
const OWN_FACT: &str = "Parking spot is B12";
/// A drawer of another palace.
const FOREIGN: &str = "SUPERVISOR-RULING never merge a red check";
/// A drawer that names no readable palace.
const UNATTRIBUTED: &str = "NO-PALACE-ROW";
/// What a page the filter shortened says, word for word (#13891).
const SHORTENED_TEXT: &str =
    "Some hits were left out of this page; a narrower query may find others.";

/// A fixture palace that is no alias: it reaches itself.
impl From<&str> for OwnPalace {
    fn from(name: &str) -> Self {
        Self {
            name: name.into(),
            reached: name.into(),
        }
    }
}

/// A recall envelope for `palace` holding `results`.
fn envelope(palace: &str, results: Vec<Value>) -> Value {
    json!({
        "palace": palace,
        "query": "plans",
        "results": results,
        "dropped_below_floor": 0,
    })
}

/// One recall row of palace `palace_id`.
fn hit(palace_id: &str, content: &str) -> Value {
    json!({ "palace_id": palace_id, "drawer_id": "d-1", "content": content })
}

/// The `content` of each hit in `page`, in order.
fn contents(page: &Value) -> Vec<&str> {
    page["results"]
        .as_array()
        .expect("a results array")
        .iter()
        .map(|h| h["content"].as_str().unwrap_or_default())
        .collect()
}

/// `memory_recall_deep` for the assistant owning [`OWN`], against a daemon
/// that answers `reply` to that method and refuses any other.
async fn recall_deep(reply: Value) -> ToolResult {
    let daemon = uds_mock::spawn(move |method: &str, params: Value| {
        let (method, reply) = (method.to_string(), reply.clone());
        Box::pin(async move {
            if method != "memory_recall_deep" || params["palace"] != OWN {
                return Err(RpcError::method_not_found(&method, &[]));
            }
            Ok(reply)
        })
    })
    .await;
    execute_in_palace(
        daemon.socket(),
        "home-a",
        OWN,
        "memory_recall_deep",
        json!({ "query": "plans" }),
    )
    .await
}

/// The daemon's page inside a bound memory result.
fn page_of(result: &ToolResult) -> Value {
    assert!(!result.is_error(), "{}", result.content());
    let mut outer: Value = serde_json::from_str(result.content()).expect("a JSON result");
    outer["result"].take()
}

/// Why: #13549 — a bound deep recall returned another palace's hits, and hits
/// naming no palace, to the assistant. Only own hits are returned now, and the
/// shortened page is not reported as complete.
#[tokio::test]
async fn a_bound_deep_recall_returns_only_own_palace_hits() {
    let reply = envelope(
        OWN,
        vec![
            hit("supervisor", FOREIGN),
            hit(OWN, OWN_FACT),
            json!({ "drawer_id": "d-2", "content": UNATTRIBUTED }),
            json!({ "palace_id": null, "content": UNATTRIBUTED }),
            json!({ "palace_id": 7, "content": UNATTRIBUTED }),
        ],
    );

    let result = recall_deep(reply).await;

    let page = page_of(&result);
    assert_eq!(contents(&page), [OWN_FACT], "{}", result.content());
    assert_eq!(page["truncated"], json!(true), "{}", result.content());
    assert_eq!(page["returned"], json!(1), "{}", result.content());
}

/// Why: #13549 — a deep result with no hits array cannot be checked, so it is
/// an error and its text is not passed on.
#[tokio::test]
async fn a_bound_deep_recall_without_a_hits_array_is_an_error() {
    let result = recall_deep(json!({ "palace": OWN, "notes": [FOREIGN] })).await;

    assert!(result.is_error(), "{}", result.content());
    assert!(!result.content().contains(FOREIGN), "{}", result.content());
}

/// Control: a deep page holding only own hits is returned as it stands.
#[tokio::test]
async fn a_bound_deep_recall_of_own_hits_is_unchanged() {
    let reply = envelope(OWN, vec![hit(OWN, OWN_FACT)]);

    let result = recall_deep(reply.clone()).await;

    assert_eq!(page_of(&result), reply);
}

/// Asserts `result` says memory could not be checked (#13891): an error that
/// suggests no narrower query and carries nothing of a dropped hit.
fn assert_unchecked(result: &ToolResult) {
    let text = result.content();
    assert!(result.is_error(), "{text}");
    assert!(text.contains("memory could not be checked"), "{text}");
    for wrong in ["narrower", FOREIGN, "supervisor", UNATTRIBUTED] {
        assert!(!text.contains(wrong), "`{wrong}` in: {text}");
    }
}

/// Why: #13891 — a trusty-memory too old to send `palace_id` had every hit
/// dropped, and the page told the model that a narrower query may find others.
#[tokio::test]
async fn a_recall_whose_every_hit_names_no_palace_says_memory_could_not_be_checked() {
    let reply = envelope(
        OWN,
        vec![
            json!({ "drawer_id": "d-1", "content": UNATTRIBUTED }),
            json!({ "palace_id": null, "content": UNATTRIBUTED }),
        ],
    );

    assert_unchecked(&recall_deep(reply).await);
}

/// Why: #13891, mixed — with nothing kept, the hit that names no palace may be
/// an own one, so a foreign hit beside it does not make the recall checked.
#[tokio::test]
async fn a_recall_of_only_foreign_and_unnamed_hits_says_memory_could_not_be_checked() {
    let reply = envelope(
        OWN,
        vec![
            hit("supervisor", FOREIGN),
            json!({ "drawer_id": "d-2", "content": UNATTRIBUTED }),
        ],
    );

    assert_unchecked(&recall_deep(reply).await);
}

/// Control (#13891): a recall that finds nothing is returned as it stands.
#[tokio::test]
async fn a_recall_that_finds_nothing_is_unchanged() {
    let reply = envelope(OWN, vec![]);

    let result = recall_deep(reply.clone()).await;

    assert_eq!(page_of(&result), reply);
}

/// Control (#13891), mixed — a page with an own hit, or with only another
/// palace's, was checked and keeps its text word for word. `returned` counts
/// the kept hits; no field names or counts a dropped one.
#[tokio::test]
async fn a_shortened_page_keeps_its_text_and_discloses_no_dropped_hit() {
    let own = || hit(OWN, OWN_FACT);
    let foreign = || hit("supervisor", FOREIGN);
    let unnamed = json!({ "drawer_id": "d-2", "content": UNATTRIBUTED });
    for (case, hits, kept) in [
        ("only foreign", vec![foreign(), foreign()], vec![]),
        ("own and foreign", vec![foreign(), own()], vec![own()]),
        ("own and unnamed", vec![unnamed, own()], vec![own()]),
    ] {
        let mut expected = envelope(OWN, kept.clone());
        expected["truncated"] = json!(true);
        expected["returned"] = json!(kept.len());
        expected["truncation_notice"] = json!(SHORTENED_TEXT);

        let result = recall_deep(envelope(OWN, hits)).await;

        assert_eq!(page_of(&result), expected, "{case}");
    }
}

/// [`envelope`] for `palace`, resolved by the daemon to `resolved` (#13550).
fn resolved_envelope(palace: &str, resolved: Value, results: Vec<Value>) -> Value {
    let mut page = envelope(palace, results);
    page["resolved_palace"] = resolved;
    page
}

/// What [`keep_own`] returns on `page` for [`OWN`], approved as [`CANONICAL`].
fn kept(page: &Value) -> (Value, Dropped) {
    kept_for(CANONICAL, page)
}

/// What [`keep_own`] returns on `page` for [`OWN`], approved as `approved`.
fn kept_for(approved: &str, page: &Value) -> (Value, Dropped) {
    let held = Held {
        palace: OWN,
        reaches: Some(approved),
    };
    let (text, dropped) = keep_own(held, &page.to_string()).expect("a readable page");
    (serde_json::from_str(&text).expect("a JSON page"), dropped)
}

/// Why: #13550 — the daemon stamps each hit with the canonical id, so an own
/// palace configured as an alias lost every own hit. The envelope's
/// `resolved_palace` names that id; a hit from a third palace still drops.
#[test]
fn an_aliased_own_palace_keeps_its_own_hits_and_drops_a_foreign_one() {
    let page = resolved_envelope(
        OWN,
        json!(CANONICAL),
        vec![hit(CANONICAL, OWN_FACT), hit("supervisor", FOREIGN)],
    );

    let (page, dropped) = kept(&page);

    assert_eq!(contents(&page), [OWN_FACT], "{page}");
    assert_eq!((dropped.foreign, dropped.unattributed), (1, 0));
}

/// Why: #13550 on the bound deep path, end to end.
#[tokio::test]
async fn a_bound_deep_recall_of_an_aliased_own_palace_keeps_its_own_hits() {
    let reply = resolved_envelope(
        OWN,
        json!(CANONICAL),
        vec![hit(CANONICAL, OWN_FACT), hit("supervisor", FOREIGN)],
    );

    let daemon = uds_mock::spawn(uds_mock::always(reply)).await;
    let policy = MemoryPolicy {
        assistant_id: "home-a".into(),
        namespace: OWN.into(),
        revision: "r".into(),
        cross_palace_query: false,
        reached: Some(CANONICAL.into()),
    };

    let args = json!({ "query": "plans" });
    let result = run_bound(daemon.socket(), &policy, "memory_recall_deep", args).await;

    assert_eq!(
        contents(&page_of(&result)),
        [OWN_FACT],
        "{}",
        result.content()
    );
}

/// Control (#13550): with no readable `resolved_palace` only the own name
/// matches, as before the field existed.
#[test]
fn a_missing_or_malformed_resolved_palace_keeps_the_strict_own_name_rule() {
    let hits = || vec![hit(CANONICAL, FOREIGN), hit(OWN, OWN_FACT)];
    let malformed = [
        Value::Null,
        json!(7),
        json!([CANONICAL]),
        json!({ "id": CANONICAL }),
        json!(""),
    ];
    let mut pages = vec![envelope(OWN, hits())];
    pages.extend(
        malformed
            .into_iter()
            .map(|resolved| resolved_envelope(OWN, resolved, hits())),
    );
    for page in pages {
        let (filtered, dropped) = kept(&page);
        assert_eq!(contents(&filtered), [OWN_FACT], "{page}");
        assert_eq!(dropped.foreign, 1, "{page}");
    }
}

/// Control (#13550, trust): `resolved_palace` counts only on the envelope of a
/// request that named the own palace. One on a page for another palace, on a
/// page naming none, or inside a hit or its content widens nothing.
#[test]
fn a_resolved_palace_not_from_an_own_palace_request_widens_nothing() {
    let foreign = || vec![hit("home-b", FOREIGN)];
    let mut unnamed = resolved_envelope(OWN, json!("home-b"), foreign());
    unnamed["palace"].take();
    let mut inside_a_hit = hit(
        "home-b",
        r#"{"palace":"a-notes","resolved_palace":"home-b"}"#,
    );
    inside_a_hit["resolved_palace"] = json!("home-b");
    let pages = [
        resolved_envelope("home-b", json!("home-b"), foreign()),
        unnamed,
        envelope(OWN, vec![inside_a_hit]),
    ];
    for page in pages {
        let (filtered, dropped) = kept(&page);
        assert_eq!(filtered["results"], json!([]), "{page}");
        assert_eq!(dropped.foreign, 1, "{page}");
    }
}

/// Why: #13550 — `resolved_palace` is the daemon's word; only the id the
/// sharing check approved is the own palace. Any other id keeps no hit, not
/// even one under the own name, and a differing case is the same palace.
/// #13891: the own palace was then not searched, so the result is an error,
/// also when the other palace had no hit; never an empty or shortened page.
#[test]
fn a_resolved_palace_the_check_did_not_approve_keeps_no_hit() {
    for (approved, resolved) in [(CANONICAL, "home-b"), (CANONICAL, OWN), (OWN, "home-b")] {
        let hits = vec![hit(resolved, FOREIGN), hit(OWN, FOREIGN)];
        let held = Held {
            palace: OWN,
            reaches: Some(approved),
        };
        for hits in [hits, vec![]] {
            let page = resolved_envelope(OWN, json!(resolved), hits);
            let refused = keep_own(held, &page.to_string());
            let says = refused.as_ref().err().copied().unwrap_or_default();
            assert!(
                says.contains("memory could not be checked"),
                "{approved} -> {resolved}: {refused:?}"
            );
            assert!(!says.contains("narrower"), "{approved} -> {resolved}");
        }
    }
    let hits = vec![hit("A-Notes", OWN_FACT)];
    let (page, _) = kept_for(OWN, &resolved_envelope(OWN, json!("A-Notes"), hits));
    assert_eq!(contents(&page), [OWN_FACT], "another case");
}
