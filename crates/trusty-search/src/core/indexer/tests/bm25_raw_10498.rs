//! #10498: the raw BM25 score reaches each BM25-lane hit and the debug log, and
//! ranking is untouched (the D49 closure condition).

use super::*;
use crate::core::classifier::{QueryClassifier, QueryIntent};
use crate::core::lexical::WordEngine;

/// Collects every log line at DEBUG and above written on this thread.
#[derive(Clone, Default)]
struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("capture lock").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn capture() -> (Capture, tracing::subscriber::DefaultGuard) {
    let cap = Capture::default();
    let writer = cap.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .without_time()
        .finish();
    (cap, tracing::subscriber::set_default(subscriber))
}

async fn corpus(on: &TestEngine) -> CodeIndexer {
    let idx = on.indexer(make_indexer()).await;
    for (id, file, body) in [
        (
            "src/auth.rs:1:5",
            "src/auth.rs",
            "fn authenticate(user: &str, password: &str) -> bool { true }",
        ),
        (
            "src/session.rs:1:4",
            "src/session.rs",
            "fn authenticate_session(token: &str) -> bool { check(token) }",
        ),
        (
            "src/render.rs:1:3",
            "src/render.rs",
            "fn render_ui_components() { /* svelte */ }",
        ),
        (
            "src/db.rs:1:4",
            "src/db.rs",
            "struct Database { conn: String }",
        ),
        (
            "src/pay.rs:1:6",
            "src/pay.rs",
            "fn payment_processor_retry(attempts: u32) { /* TODO retry five times */ }",
        ),
        (
            "src/user.rs:1:6",
            "src/user.rs",
            "struct UserAccount { password_hash: String, salt: String }",
        ),
    ] {
        on.add(&idx, raw(id, file, body)).await.expect("add chunk");
    }
    idx
}

fn query(text: &str) -> SearchQuery {
    SearchQuery {
        text: text.to_string(),
        top_k: 10,
        expand_graph: false,
        ..Default::default()
    }
}

/// A BM25-lane hit carries the word engine's own score for that doc.
///
/// Test: this test.
#[tokio::test]
// #11445: reaches the index-identity file; see IDENTITY_REACHING.
#[serial_test::parallel]
async fn a_bm25_hit_carries_the_engines_raw_score() {
    on_both(a_bm25_hit_carries_the_engines_raw_score_on).await;
}

async fn a_bm25_hit_carries_the_engines_raw_score_on(on: TestEngine) {
    let idx = corpus(&on).await;
    let engine = match on.engine {
        WordEngine::Memory => idx.bm25_search("authenticate", 40, None).await,
        // #14194: the score Tantivy itself gives.
        WordEngine::Tantivy => idx
            .word_search(&query("authenticate"), 40, None, None)
            .await
            .map(|(hits, _)| hits),
    }
    .expect("bm25");
    assert!(!engine.is_empty(), "fixture: BM25 matches the query");
    let hits = idx.search(&query("authenticate")).await.expect("search");
    for (id, raw_score) in &engine {
        let hit = hits.iter().find(|h| &h.id == id).expect("bm25 hit on page");
        assert_eq!(
            hit.bm25_raw,
            Some(*raw_score),
            "{id}: bm25_raw must equal the engine score, not the fused score {}",
            hit.score
        );
    }
}

/// A vector-only hit has no `bm25_raw`, and the key is absent from its JSON.
///
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_vector_only_hit_has_no_bm25_raw_and_no_json_key() {
    on_both(a_vector_only_hit_has_no_bm25_raw_and_no_json_key_on).await;
}

async fn a_vector_only_hit_has_no_bm25_raw_and_no_json_key_on(on: TestEngine) {
    let idx = corpus(&on).await;
    let hits = idx.search(&query("authenticate")).await.expect("search");
    let vector_only = hits
        .iter()
        .find(|h| h.match_reason == "vector")
        .expect("fixture: the mock embedder returns docs BM25 does not match");
    assert_eq!(vector_only.bm25_raw, None);
    let json = serde_json::to_value(vector_only).expect("serialize");
    assert!(
        json.get("bm25_raw").is_none(),
        "bm25_raw must be absent, got {json}"
    );
    let bm25_hit = hits
        .iter()
        .find(|h| h.bm25_raw.is_some())
        .expect("a bm25 hit");
    assert!(serde_json::to_value(bm25_hit).unwrap()["bm25_raw"].is_number());
}

/// Ranking identity: the ordered ids and exact fused scores for one query per
/// intent match a snapshot taken before the field existed. Scores are compared
/// as raw bits, so any change to RRF, the intent weights, a floor or the grep
/// merge fails here.
/// #12809 re-pinned the `Conceptual` scores for weights 0.7/0.3; the order and
/// every other intent's scores are the original snapshot.
///
/// #14194: the snapshot holds BM25 score bits, so it is the in-memory engine's.
/// On Tantivy [`assert_ranking_holds`] states what it protects.
///
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn ranking_is_byte_identical_to_the_pre_change_snapshot() {
    on_both(ranking_is_byte_identical_to_the_pre_change_snapshot_on).await;
}

async fn ranking_is_byte_identical_to_the_pre_change_snapshot_on(on: TestEngine) {
    let idx = corpus(&on).await;
    let queries = [
        ("struct Database", QueryIntent::Definition),
        ("callers of authenticate", QueryIntent::Usage),
        ("how does the password check work", QueryIntent::Conceptual),
        ("TODO retry", QueryIntent::BugDebt),
        ("authenticate", QueryIntent::Keyword),
        (
            "the payment_processor retries failed attempts five times",
            QueryIntent::Unknown,
        ),
    ];
    let mut snapshot = String::new();
    for (text, want_intent) in &queries {
        assert_eq!(
            QueryClassifier::classify_with_domain(text, &[]),
            *want_intent,
            "fixture: {text:?} must keep its intent"
        );
        snapshot.push_str(&format!("# {want_intent:?}\n"));
        for hit in idx.search(&query(text)).await.expect("search") {
            snapshot.push_str(&format!("{} {:08x}\n", hit.id, hit.score.to_bits()));
        }
    }
    if std::env::var("PRINT_SNAPSHOT_10498").is_ok() {
        println!("SNAPSHOT_BEGIN\n{snapshot}SNAPSHOT_END");
    }
    match on.engine {
        WordEngine::Memory => {
            assert_eq!(snapshot, SNAPSHOT, "ranking changed:\n{snapshot}");
        }
        WordEngine::Tantivy => {
            assert_ranking_holds(&snapshot);
            let mut again = String::new();
            for (text, want_intent) in &queries {
                again.push_str(&format!("# {want_intent:?}\n"));
                for hit in idx.search(&query(text)).await.expect("search") {
                    again.push_str(&format!("{} {:08x}\n", hit.id, hit.score.to_bits()));
                }
            }
            assert_eq!(again, snapshot, "the same query must rank the same");
        }
    }
}

/// #14194: the files whose chunks answer each query of the ranking test, from
/// what the query and the chunks say. Their order among themselves is open.
const LEADERS: &[(&str, &[&str])] = &[
    // The one chunk that declares `Database`.
    ("Definition", &["src/db.rs"]),
    // No chunk calls `authenticate`. These two carry the word in their name;
    // the others do not hold it.
    ("Usage", &["src/auth.rs", "src/session.rs"]),
    // `authenticate` takes a password, `authenticate_session` calls `check`,
    // and `UserAccount` stores the password hash. No other chunk speaks of a
    // password or a check.
    (
        "Conceptual",
        &["src/auth.rs", "src/session.rs", "src/user.rs"],
    ),
    // The one chunk with the TODO and with `retry`.
    ("BugDebt", &["src/pay.rs"]),
    // The query is the exact name of one function. `authenticate_session` is
    // another function that only contains the word.
    ("Keyword", &["src/auth.rs"]),
    // The one chunk about payments, retries and five times.
    ("Unknown", &["src/pay.rs"]),
];

/// Ids and scores of one answer, in order.
type Page = Vec<(String, f32)>;

/// #14194: a ranking without BM25's score bits.
///
/// What: for every query the page holds the chunks of [`SNAPSHOT`], each once,
/// by falling score, and the chunks of [`LEADERS`] hold its first places.
fn assert_ranking_holds(snapshot: &str) {
    let pages = |text: &str| {
        let mut pages: Vec<(String, Page)> = Vec::new();
        for line in text.lines() {
            if let Some(intent) = line.strip_prefix("# ") {
                pages.push((intent.to_string(), Vec::new()));
                continue;
            }
            let (id, bits) = line.rsplit_once(' ').expect("id and score");
            let bits = u32::from_str_radix(bits, 16).expect("score bits");
            let page = &mut pages.last_mut().expect("an intent first").1;
            page.push((id.to_string(), f32::from_bits(bits)));
        }
        pages
    };
    let (got, want) = (pages(snapshot), pages(SNAPSHOT));
    assert_eq!(got.len(), want.len(), "one page per query:\n{snapshot}");
    assert_eq!(got.len(), LEADERS.len(), "leaders for every query");
    for (((intent, got), (want_intent, want)), (led_intent, leaders)) in
        got.iter().zip(&want).zip(LEADERS)
    {
        assert_eq!(intent, want_intent);
        assert_eq!(intent, led_intent);
        let ids = |page: &Page| {
            let mut ids: Vec<String> = page.iter().map(|(id, _)| id.clone()).collect();
            ids.sort();
            ids
        };
        assert_eq!(ids(got), ids(want), "{intent}: other chunks:\n{snapshot}");
        assert!(
            got.windows(2).all(|w| w[0].1 >= w[1].1),
            "{intent}: not in score order:\n{snapshot}"
        );
        for (id, _) in &got[..leaders.len()] {
            assert!(
                leaders.iter().any(|file| id.starts_with(file)),
                "{intent}: {id} is above a chunk of {leaders:?}:\n{snapshot}"
            );
        }
    }
}

/// The per-query debug line carries each top hit's raw BM25 score and ranks,
/// and never the query text.
///
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn the_debug_log_names_raw_bm25_scores_without_the_query_text() {
    on_both(the_debug_log_names_raw_bm25_scores_without_the_query_text_on).await;
}

async fn the_debug_log_names_raw_bm25_scores_without_the_query_text_on(on: TestEngine) {
    let idx = corpus(&on).await;
    let text = "authenticate";
    // #10633: tracing-core caches one interest per callsite. While one
    // dispatcher exists, a callsite's first hit asks only the hitting thread's
    // default subscriber, so a parallel test with none caches "never" here.
    // This search registers the callsites. The next `capture()` builds a new
    // dispatcher, and that rebuilds every registered callsite's interest.
    {
        let (_primed, _guard) = capture();
        idx.search(&query(text)).await.expect("priming search");
    }
    let (cap, _guard) = capture();
    idx.search(&query(text)).await.expect("search");
    let log = cap.text();
    let line = log
        .lines()
        .find(|l| l.contains("bm25 raw scores"))
        .unwrap_or_else(|| panic!("no bm25 raw score line in:\n{log}"));
    for field in [
        "DEBUG",
        "index_id=test",
        "query_id=",
        "src/auth.rs:1:5",
        "bm25_rank=",
        "fused_rank=",
    ] {
        assert!(line.contains(field), "{field} missing from: {line}");
    }
    assert!(!line.contains(text), "query text leaked into: {line}");
}

impl Capture {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("capture lock")).into_owned()
    }
}

/// Captured from the pre-change ranking (stub commit, ranking code untouched).
const SNAPSHOT: &str = concat!(
    "# Definition\n",
    "src/db.rs:1:4 3fc20e00\n",
    "src/user.rs:1:6 3c837ff6\n",
    "src/render.rs:1:3 3b9e8e0a\n",
    "src/auth.rs:1:5 3b99999a\n",
    "src/session.rs:1:4 3b973ca7\n",
    "src/pay.rs:1:6 3b94f20a\n",
    "# Usage\n",
    "src/auth.rs:1:5 3c864b8a\n",
    "src/session.rs:1:4 3c831494\n",
    "src/pay.rs:1:6 3c042108\n",
    "src/render.rs:1:3 3c000000\n",
    "src/user.rs:1:6 3bfc0fc1\n",
    "src/db.rs:1:4 3bf83e10\n",
    "# Conceptual\n",
    "src/session.rs:1:4 3c864b8a\n",
    "src/user.rs:1:6 3c837ff6\n",
    "src/auth.rs:1:5 3c813d1c\n",
    "src/pay.rs:1:6 3c360b61\n",
    "src/render.rs:1:3 3c30716d\n",
    "src/db.rs:1:4 3c2dc50b\n",
    "# BugDebt\n",
    "src/pay.rs:1:6 3c8577f9\n",
    "src/render.rs:1:3 3ad6df43\n",
    "src/db.rs:1:4 3ad3680d\n",
    "src/auth.rs:1:5 3ad00d02\n",
    "src/user.rs:1:6 3acccccd\n",
    "src/session.rs:1:4 3ac6980d\n",
    "# Keyword\n",
    "src/auth.rs:1:5 3c82849e\n",
    "src/session.rs:1:4 3c7ea610\n",
    "src/user.rs:1:6 3c212773\n",
    "src/render.rs:1:3 3c1e8e0a\n",
    "src/pay.rs:1:6 3c1c09c2\n",
    "src/db.rs:1:4 3c173ca7\n",
    "# Unknown\n",
    "src/pay.rs:1:6 3c83bcb2\n",
    "src/render.rs:1:3 3c212773\n",
    "src/user.rs:1:6 3c1e8e0a\n",
    "src/auth.rs:1:5 3c19999a\n",
    "src/db.rs:1:4 3c173ca7\n",
    "src/session.rs:1:4 3c14f20a\n",
);
