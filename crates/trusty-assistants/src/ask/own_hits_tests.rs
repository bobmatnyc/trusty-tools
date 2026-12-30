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

/// A page as the daemon sends it with exact lookup on (#14232): `hits`, and a
/// report with `exact` counts and `note`.
fn searched(hits: Vec<Value>, exact: Value, note: &str) -> Value {
    let mut page = resolved_envelope(OWN, json!(OWN), hits);
    page["text_search"] = json!({
        "state": "ok", "reasons": [], "exact": exact, "skipped": [],
        "index": { "state": "off", "missing": 0 }, "note": note,
    });
    page
}

/// `row` marked as holding `literal`.
fn holding(mut row: Value, literal: &str) -> Value {
    row["exact_match"] = json!([{ "literal": literal, "matched_in": "content" }]);
    row
}

/// What the filter returns on `page` for the unaliased own palace.
fn own_page(page: &Value) -> Value {
    kept_for(OWN, page).0
}

/// Why: #14232 — the filter removed another palace's ruling, but the note still
/// said that a ruling in another store holds the number.
/// What: through the bound tool, with the ruling on the page and with it already
/// cut by the daemon. The own sentence stays, and so does the one on skipped
/// literals; a literal with a full stop does not end the sentence early.
#[tokio::test]
async fn no_text_about_another_palace_reaches_the_assistant() {
    let none = "No memory in this store holds #5290.";
    let ruling = "A ruling in another store holds #5290, v1.2.";
    let skipped = "Not looked up: #7.";
    for (hits, note, want) in [
        (true, format!("{none} {ruling}"), none.to_string()),
        (false, format!("{none} {ruling}"), none.to_string()),
        (
            true,
            format!("{none} {ruling} {skipped}"),
            format!("{none} {skipped}"),
        ),
    ] {
        let foreign = holding(hit("supervisor", FOREIGN), "#5290");
        let hits = if hits { vec![foreign] } else { vec![] };
        let exact = json!([{ "literal": "#5290", "found": 0, "shown": 0 }]);
        let mut page = searched(hits, exact, &note);
        page["text_search"]["palaces"] = json!([{ "palace": "supervisor" }]);

        let result = recall_deep(page).await;

        let text = result.content();
        assert_eq!(page_of(&result)["text_search"]["note"], json!(want));
        for wrong in ["another store", "ruling", "supervisor", FOREIGN] {
            assert!(!text.contains(wrong), "`{wrong}` in: {text}");
        }
    }
}

/// Why: #14232 — `shown` must say what the assistant really gets.
/// What: one own and one foreign row hold the number and the daemon counted
/// both. A replaced own row is not counted either.
#[test]
fn shown_counts_only_the_rows_that_remain() {
    let mut replaced = holding(hit(OWN, "old"), "#5290");
    replaced["superseded"] = json!(true);
    let hits = vec![
        holding(hit(OWN, OWN_FACT), "#5290"),
        holding(hit("supervisor", FOREIGN), "#5290"),
        replaced,
    ];
    let exact = json!([{ "literal": "#5290", "found": 2, "shown": 2 }]);

    let page = own_page(&searched(hits, exact, "2 shown of 2 that hold #5290."));

    let report = &page["text_search"];
    assert_eq!(report["exact"][0]["shown"], json!(1), "{page}");
    assert_eq!(report["exact"][0]["found"], json!(2), "{page}");
    assert_eq!(report["note"], json!("1 shown of 2 that hold #5290."));
}

/// Why: #14232, fail closed — if trusty-memory changes its wording, the new
/// sentence must not pass.
#[test]
fn a_note_in_unknown_words_about_another_store_is_replaced() {
    for note in [
        "Another palace: one ruling of another store names #5290.",
        "No memory in the 3 stores searched holds #5290.",
    ] {
        let page = own_page(&searched(vec![], json!([]), note));
        let said = page["text_search"]["note"].as_str().unwrap_or_default();
        assert!(said.contains("could not be read"), "{note} -> {said}");
    }
    let mut page = searched(vec![], json!([]), "");
    page["text_search"] = json!("a ruling of another store names #5290");
    let page = own_page(&page).to_string();
    assert!(page.contains("could not be read"), "{page}");
    assert!(!page.contains("another store"), "{page}");
}

/// Control (#14232): a report about the own store alone passes as it is, also
/// one of a failed search, and a page without a report gets none.
#[test]
fn a_report_about_the_own_store_is_unchanged() {
    let own = || vec![holding(hit(OWN, OWN_FACT), "#5290")];
    let exact = json!([{ "literal": "#5290", "found": 1, "shown": 1 }]);
    let failed = json!([{ "literal": "#5290", "found": null, "shown": 0 }]);
    for page in [
        searched(own(), exact, "1 shown of 1 that holds #5290."),
        searched(
            vec![],
            failed,
            "The search for exact matches did not finish.",
        ),
        resolved_envelope(OWN, json!(OWN), own()),
    ] {
        assert_eq!(own_page(&page), page);
    }
}

/// Why: #14232 — `palace_not_searched` told the assistant that there is another
/// store. Without it the report must not become surer than it was.
/// What: the code goes, alone and beside another one, and the state and the
/// careful note stay. A list of reasons that cannot be read is dropped.
#[test]
fn no_reason_speaks_of_another_store() {
    let unsure = "No match found, but some memories could not be checked.";
    for (reasons, want) in [
        (json!(["palace_not_searched"]), json!([])),
        (
            json!(["palace_not_searched", "literal_skipped"]),
            json!(["literal_skipped"]),
        ),
        (json!("palace_not_searched"), json!([])),
    ] {
        let exact = json!([{ "literal": "#5290", "found": 0, "shown": 0 }]);
        let mut page = searched(vec![], exact, unsure);
        page["text_search"]["state"] = json!("partial");
        page["text_search"]["reasons"] = reasons;

        let page = own_page(&page);

        assert_eq!(page["text_search"]["reasons"], want);
        assert_eq!(page["text_search"]["state"], json!("partial"));
        assert_eq!(page["text_search"]["note"], json!(unsure));
        assert!(!page.to_string().contains("palace_not_searched"), "{page}");
    }
}

/// Why: mm-T0r (#14699) — the daemon now returns each searched palace's
/// identity and essential rows in `context`. A bound recall held to the own
/// palace must drop another palace's context rows, and rows that name no
/// palace, as it drops such hits.
/// Catches: a filter that holds `results` only and passes `context` through.
/// Test: itself.
#[test]
fn context_rows_of_another_palace_never_reach_the_assistant() {
    let mut page = envelope(OWN, vec![hit(OWN, OWN_FACT)]);
    page["context"] = json!([
        hit("supervisor", FOREIGN),
        hit(OWN, "Own identity"),
        { "drawer_id": "d-3", "content": UNATTRIBUTED },
    ]);

    let (page, dropped) = kept_for(OWN, &page);

    let context: Vec<&str> = page["context"]
        .as_array()
        .expect("context")
        .iter()
        .filter_map(|r| r["content"].as_str())
        .collect();
    assert_eq!(context, ["Own identity"], "{page}");
    assert!(!page.to_string().contains(FOREIGN), "{page}");
    assert!(!page.to_string().contains(UNATTRIBUTED), "{page}");
    assert_eq!(contents(&page), [OWN_FACT], "{page}");
    assert_eq!(dropped, Dropped::default(), "context rows are not hits");
}
