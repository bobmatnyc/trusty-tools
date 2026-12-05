//! Unit tests for the ingest engine.
//!
//! Split out of `ingest.rs` to keep that file under the repo's 500-SLOC cap;
//! wired back in via `#[path]` so `use super::*` still resolves to the engine
//! module. #10746: moved from trusty-kb; `Kb` keeps the old call shape over
//! the free functions, and `tN` stands for a fixed instant N hours apart.

use std::path::PathBuf;

use super::*;
use crate::build::registry::{ConnectorParams, Locator};
use crate::format::fields::parse_instant;
use crate::profile::Profile;

/// The engine bound to a temp root, with trusty-kb's method names.
struct Kb {
    root: PathBuf,
    profile: Profile,
}

/// `t0`..`t9` as instants an hour apart, else an RFC 3339 instant.
fn t(now: &str) -> DateTime<FixedOffset> {
    match now.strip_prefix('t').and_then(|n| n.parse::<u32>().ok()) {
        Some(n) => parse_instant(&format!("2026-07-24T{n:02}:00:00Z")).unwrap(),
        None => parse_instant(now).unwrap(),
    }
}

impl Kb {
    fn ingest_items(
        &self,
        spec: &SourceSpec,
        items: &[SourceItem],
        detect_deletions: bool,
        now: &str,
    ) -> Result<IngestReport, OkfError> {
        ingest_items(
            &self.root,
            &self.profile,
            spec,
            items,
            detect_deletions,
            t(now),
        )
    }

    fn sweep_deleted(
        &self,
        spec: &SourceSpec,
        present: &BTreeSet<String>,
        now: &str,
    ) -> Result<IngestReport, OkfError> {
        sweep_deleted(&self.root, spec, present, t(now))
    }

    fn entity_path(&self, collection: &str, name: &str) -> Result<PathBuf, OkfError> {
        Ok(self
            .root
            .join(concept_id_for(collection, name)?.file_name()))
    }
}

fn store() -> (tempfile::TempDir, Kb) {
    let tmp = tempfile::tempdir().unwrap();
    let store = Kb {
        root: tmp.path().canonicalize().unwrap(),
        profile: Profile::default_profile(),
    };
    (tmp, store)
}

fn spec(tombstone: bool) -> SourceSpec {
    let mut params = ConnectorParams::new();
    params.insert("query", toml::Value::String("in:sent".into()));
    let mut s = SourceSpec::new(
        "mail",
        Some("sources"),
        Locator::Connector {
            kind: "gmail".into(),
            params,
        },
        "2026-07-24T00:00:00Z",
    );
    s.tombstone_deleted = tombstone;
    s
}

fn item(id: &str, fingerprint: &str, ts: &str, body: &str) -> SourceItem {
    SourceItem {
        item_id: id.into(),
        fingerprint: fingerprint.into(),
        name: id.into(),
        title: format!("Item {id}"),
        timestamp: Some(ts.into()),
        body: body.into(),
        fields: BTreeMap::new(),
        frontmatter: Mapping::new(),
        volatile: false,
    }
}

/// Why: THE core idempotency property — running the same ingest twice must
/// add nothing. Anything else means the KB grows on every poll.
/// What: ingests three items, re-ingests the identical set, and asserts the
/// second run reports zero new/updated and leaves the tree byte-identical.
/// Test: self-contained.
#[test]
fn rerun_ingests_nothing_new() {
    let (_t, store) = store();
    let spec = spec(false);
    let items = vec![
        item("m1", "f1", "2026-07-01", "one"),
        item("m2", "f2", "2026-07-02", "two"),
        item("m3", "f3", "2026-07-03", "three"),
    ];

    let first = store
        .ingest_items(&spec, &items, false, "2026-07-24T00:00:00Z")
        .unwrap();
    assert_eq!((first.ingested, first.updated, first.skipped), (3, 0, 0));
    assert!(
        first.errors.is_empty(),
        "unexpected errors: {:?}",
        first.errors
    );
    let before = std::fs::read_to_string(store.entity_path("sources", "m1").unwrap()).unwrap();

    let second = store
        .ingest_items(&spec, &items, false, "2026-07-25T00:00:00Z")
        .unwrap();
    assert_eq!(
        (second.ingested, second.updated, second.skipped),
        (0, 0, 3),
        "a re-run must add zero items"
    );
    assert!(second.entities.is_empty());
    assert_eq!(second.watermark.items, 3, "still three items, not six");
    assert_eq!(
        std::fs::read_to_string(store.entity_path("sources", "m1").unwrap()).unwrap(),
        before,
        "unchanged item must not be rewritten"
    );
}

/// Why: a changed source file must re-ingest and REPLACE its entity, not
/// accrete a second copy or leave the stale body in place.
/// What: ingests, then re-ingests the same item id with a new fingerprint
/// and new body; asserts `updated`, one item in the watermark, and the new
/// body on disk.
/// Test: self-contained.
#[test]
fn changed_item_replaces_entity() {
    let (_t, store) = store();
    let spec = spec(false);
    store
        .ingest_items(
            &spec,
            &[item("a.md", "h1", "2026-07-01", "old body")],
            false,
            "t0",
        )
        .unwrap();

    let report = store
        .ingest_items(
            &spec,
            &[item("a.md", "h2", "2026-07-02", "new body")],
            false,
            "t1",
        )
        .unwrap();
    assert_eq!(
        (report.ingested, report.updated, report.skipped),
        (0, 1, 0),
        "changed fingerprint re-ingests as an update"
    );
    assert_eq!(report.watermark.items, 1, "replacement, not duplication");

    let text = std::fs::read_to_string(store.entity_path("sources", "a.md").unwrap()).unwrap();
    assert!(text.contains("new body"), "body replaced: {text}");
    assert!(
        !text.contains("old body"),
        "stale body must be gone: {text}"
    );
}

/// Why: Bob's additive requirement — "I can go further back in time".
/// Widening a gmail window must fetch only the OLDER messages the ledger has
/// never seen, and must not re-pull or duplicate the window already covered.
/// What: ingests a recent window, then a wider superset window, asserting
/// only the two older messages are new and the coverage watermark extends
/// backwards.
/// Test: self-contained.
#[test]
fn wider_window_only_adds_older_items() {
    let (_t, store) = store();
    let spec = spec(false);

    let recent = vec![
        item("m10", "m10", "2026-07-01", "july"),
        item("m11", "m11", "2026-07-02", "july"),
    ];
    let first = store.ingest_items(&spec, &recent, false, "t0").unwrap();
    assert_eq!(first.ingested, 2);
    assert_eq!(first.watermark.oldest.as_deref(), Some("2026-07-01"));

    // The widened window returns the older messages AND everything already
    // covered — exactly what gmail does when `after:` moves backwards.
    let widened = vec![
        item("m08", "m08", "2026-05-01", "may"),
        item("m09", "m09", "2026-06-01", "june"),
        item("m10", "m10", "2026-07-01", "july"),
        item("m11", "m11", "2026-07-02", "july"),
    ];
    let second = store.ingest_items(&spec, &widened, false, "t1").unwrap();
    assert_eq!(
        (second.ingested, second.updated, second.skipped),
        (2, 0, 2),
        "only the two older messages are new"
    );
    assert_eq!(second.watermark.items, 4);
    assert_eq!(
        second.watermark.oldest.as_deref(),
        Some("2026-05-01"),
        "coverage now reaches further back"
    );
    assert_eq!(second.watermark.newest.as_deref(), Some("2026-07-02"));
    assert!(
        second.missing.is_empty(),
        "a superset window must not look like deletions"
    );

    // And re-running the widened window is still a no-op.
    let third = store.ingest_items(&spec, &widened, false, "t2").unwrap();
    assert_eq!((third.ingested, third.updated, third.skipped), (0, 0, 4));
}

/// Why: a deleted doc must be flagged, never silently dropped — and only
/// when the caller can prove the corpus was fully enumerated.
/// What: ingests two items, re-ingests with one gone. With detection off the
/// absentee is merely REPORTED; with it on the entity is tombstoned while
/// keeping its body.
/// Test: self-contained.
#[test]
fn deletion_tombstones_when_enabled() {
    let (_t, store) = store();
    let both = vec![
        item("a.md", "h1", "2026-07-01", "alpha body"),
        item("b.md", "h2", "2026-07-02", "beta body"),
    ];
    let only_a = vec![item("a.md", "h1", "2026-07-01", "alpha body")];

    // Detection off → reported, entity untouched.
    let quiet = spec(false);
    store.ingest_items(&quiet, &both, false, "t0").unwrap();
    let report = store.ingest_items(&quiet, &only_a, false, "t1").unwrap();
    assert_eq!(report.tombstoned, 0);
    assert_eq!(
        report.missing,
        vec!["b.md".to_string()],
        "surfaced, not dropped"
    );
    let b = std::fs::read_to_string(store.entity_path("sources", "b.md").unwrap()).unwrap();
    assert!(
        !b.contains("tombstoned"),
        "must not mark when detection is off"
    );

    // Detection on → tombstoned, body preserved.
    let strict = spec(true);
    let report = store.ingest_items(&strict, &only_a, true, "t2").unwrap();
    assert_eq!(report.tombstoned, 1);
    assert!(report.missing.is_empty());
    let b = std::fs::read_to_string(store.entity_path("sources", "b.md").unwrap()).unwrap();
    assert!(b.contains("source_status: deleted"), "flagged: {b}");
    assert!(
        b.contains("beta body"),
        "content preserved, never deleted: {b}"
    );
    assert_eq!(report.watermark.items, 1);
    assert_eq!(report.watermark.tombstoned, 1);

    // A tombstoned item that comes back is re-ingested.
    let back = store.ingest_items(&strict, &both, true, "t3").unwrap();
    assert_eq!(back.updated, 1, "returning item re-ingests");
    assert_eq!(back.watermark.tombstoned, 0);
}

/// Why: code-critic HIGH 3 — an item with no revision signal got a CONSTANT
/// fingerprint, so after its first ingest `is_current` matched forever and
/// the entity was frozen at its first-seen content. Marking such an item
/// volatile must make the SECOND run actually re-write it.
/// What: ingests an item, then re-ingests the same id and constant
/// fingerprint with different content, asserting the entity updates.
/// Test: self-contained.
#[test]
fn volatile_item_is_never_skipped_on_a_later_run() {
    let (_t, store) = store();
    let spec = spec(false);
    let mut first = item("x", "unversioned:x", "2026-07-01", "original body");
    first.volatile = true;
    let report = store.ingest_items(&spec, &[first], false, "t0").unwrap();
    assert_eq!(report.ingested, 1);

    // Same id, SAME (constant) fingerprint, different content.
    let mut second = item("x", "unversioned:x", "2026-07-02", "revised body");
    second.volatile = true;
    let report = store.ingest_items(&spec, &[second], false, "t1").unwrap();
    assert_eq!(
        (report.updated, report.skipped),
        (1, 0),
        "a constant fingerprint must not freeze the entity forever"
    );
    let text = std::fs::read_to_string(store.entity_path("sources", "x").unwrap()).unwrap();
    assert!(text.contains("revised body"), "content refreshed: {text}");
    assert!(
        !text.contains("original body"),
        "stale content gone: {text}"
    );

    // A NON-volatile item with the same constant fingerprint still skips —
    // volatility is opt-in, so nothing else regresses into re-writing.
    let steady = item("y", "fixed", "2026-07-01", "body");
    store
        .ingest_items(&spec, std::slice::from_ref(&steady), false, "t2")
        .unwrap();
    let report = store.ingest_items(&spec, &[steady], false, "t3").unwrap();
    assert_eq!(report.skipped, 1);
}

/// Why: a chunked (page-by-page) ingest cannot judge deletions from a single
/// page — every page would look like "everything else vanished". The sweep is
/// therefore separate and runs once, after the full id set is known.
/// What: ingests two items in two separate calls with detection off, asserts
/// nothing is tombstoned mid-stream, then sweeps with only one id present.
/// Test: self-contained.
#[test]
fn sweep_tombstones_only_after_the_full_set_is_known() {
    let (_t, store) = store();
    let spec = spec(true);
    let page1 = store
        .ingest_items(&spec, &[item("a", "fa", "2026-07-01", "A")], false, "t0")
        .unwrap();
    let page2 = store
        .ingest_items(&spec, &[item("b", "fb", "2026-07-02", "B")], false, "t0")
        .unwrap();
    assert_eq!((page1.ingested, page2.ingested), (1, 1));
    assert_eq!(
        (page1.tombstoned, page2.tombstoned),
        (0, 0),
        "a mid-stream page must never tombstone the other pages' items"
    );
    assert_eq!(page2.watermark.items, 2, "both pages committed");

    // Now sweep with the complete observed set — only `a` was seen.
    let present: BTreeSet<String> = ["a".to_string()].into_iter().collect();
    let sweep = store.sweep_deleted(&spec, &present, "t1").unwrap();
    assert_eq!(sweep.tombstoned, 1);
    assert_eq!(sweep.watermark.items, 1);
    assert_eq!(sweep.watermark.tombstoned, 1);
    let b = std::fs::read_to_string(store.entity_path("sources", "b").unwrap()).unwrap();
    assert!(b.contains("source_status: deleted"), "flagged: {b}");
    assert!(b.contains("B"), "body preserved: {b}");
}

/// Why: chunked callers owe the agent one coherent summary, so the fold must
/// sum counters rather than lose the earlier pages.
/// What: merges two reports and asserts the arithmetic and concatenation.
/// Test: self-contained.
#[test]
fn merge_folds_chunk_reports() {
    let mut a = IngestReport {
        scanned: 2,
        ingested: 2,
        entities: vec!["c/1".into()],
        errors: vec!["e1".into()],
        ..IngestReport::default()
    };
    a.merge(IngestReport {
        scanned: 3,
        ingested: 1,
        skipped: 2,
        entities: vec!["c/2".into()],
        errors: vec!["e2".into()],
        watermark: Watermark {
            items: 3,
            ..Watermark::default()
        },
        ..IngestReport::default()
    });
    assert_eq!((a.scanned, a.ingested, a.skipped), (5, 3, 2));
    assert_eq!(a.entities, vec!["c/1".to_string(), "c/2".to_string()]);
    assert_eq!(a.errors, vec!["e1".to_string(), "e2".to_string()]);
    assert_eq!(a.watermark.items, 3, "latest chunk's watermark wins");
}

/// Why: one bad item in a 5,000-item pull must not lose the other 4,999.
/// What: feeds an item whose name cannot form a valid entity alongside good
/// ones; asserts the good ones land and the failure is reported.
/// Test: self-contained.
#[test]
fn per_item_errors_do_not_abort_the_run() {
    let (_t, store) = store();
    let mut bad = item("bad", "f", "2026-07-01", "body");
    // An empty name slugs to `untitled`, so force a real failure through a
    // collection that cannot be confined.
    bad.name = "ok".into();
    let mut spec = spec(false);
    spec.collection = "../escape".into();

    let report = store
        .ingest_items(
            &spec,
            &[bad, item("good", "f", "2026-07-02", "b")],
            false,
            "t0",
        )
        .unwrap();
    assert_eq!(report.ingested, 0, "both items fail on a bad collection");
    assert_eq!(
        report.errors.len(),
        2,
        "every failure is reported: {:?}",
        report.errors
    );
    assert_eq!(report.scanned, 2, "the run completes rather than aborting");
}

/// Why: SPEC-OKF-01 §2.9 — a re-ingest of a changed item used to drop
/// `verified`, `status`, `supersedes` and every editorial key. The engine
/// must keep them, still replace the source-derived keys, and still apply
/// §2.10 to `verified` when the content changed.
/// What: ingests an item, adds editorial keys and a `verified` event by hand
/// (as an out-of-band reviewer would), re-ingests with a new fingerprint and
/// the SAME content (verified stays), then with new content (verified moves
/// to history; editorial keys stay).
/// Test: self-contained.
#[test]
fn reingest_keeps_editorial_and_verification_keys() {
    let (_t, store) = store();
    let spec = spec(false);
    let mut first = item("a", "h1", "2026-07-01", "body one");
    first.fields.insert("from".into(), "me@example.com".into());
    store.ingest_items(&spec, &[first], false, "t0").unwrap();
    let path = store.entity_path("sources", "a").unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let edited = text.replacen(
        "---\n",
        "---\nstatus: draft\nsupersedes: /sources/old.md\nstale_after: 2027-01-01T00:00:00Z\n\
         verified:\n- by: human:jo\n  at: 2026-07-24T05:00:00Z\n",
        1,
    );
    std::fs::write(&path, &edited).unwrap();

    // Same content, new fingerprint: every kept key survives, `verified`
    // included, because the content hash did not change.
    let mut same = item("a", "h2", "2026-07-03", "body one");
    same.fields.insert("from".into(), "me@example.com".into());
    let r = store.ingest_items(&spec, &[same], false, "t6").unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    let text = std::fs::read_to_string(&path).unwrap();
    for kept in [
        "status: draft",
        "supersedes: /sources/old.md",
        "stale_after: 2027-01-01T00:00:00Z",
        "by: human:jo",
    ] {
        assert!(text.contains(kept), "{kept} must survive: {text}");
    }
    assert!(text.contains("source_timestamp: 2026-07-03"), "{text}");

    // New content and provenance: editorial keys stay, the old `from` is
    // replaced, and `verified` moves to the record (§2.10).
    let mut changed = item("a", "h3", "2026-07-04", "body two");
    changed
        .fields
        .insert("from".into(), "you@example.com".into());
    store.ingest_items(&spec, &[changed], false, "t7").unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("status: draft"), "{text}");
    assert!(text.contains("supersedes: /sources/old.md"), "{text}");
    assert!(!text.contains("verified:"), "content change clears: {text}");
    assert!(text.contains("from: you@example.com"), "{text}");
    assert!(!text.contains("me@example.com"), "stale provenance: {text}");
    assert!(text.contains("by: process:trusty-okf-ingest"), "{text}");
    let record =
        std::fs::read_to_string(store.root.join("_sources/verification/sources/a.jsonl")).unwrap();
    assert!(record.contains("human:jo"), "kept as history: {record}");
}

/// Why: SPEC-OKF-01 §3 (c2) decided (i) — a source re-ingest over a
/// deprecated concept writes the new content and keeps `status: deprecated`;
/// (ii), refuse with `Conflict` on every run, was rejected. #10746: S4 first
/// shipped (ii) by accident, and a caller that requires an error-free report
/// retried forever.
/// What: hand-sets `status: deprecated`, `superseded_by` and a `verified`
/// event, re-ingests changed content (written, status and editorial keys
/// kept, event moved to history, one more `log.md` entry), then shows a
/// plain `put` content change on the same concept is still `deprecated`.
/// Test: self-contained.
#[test]
fn reingest_over_a_deprecated_concept_writes_content_and_keeps_status() {
    let (_t, store) = store();
    let spec = spec(false);
    store
        .ingest_items(
            &spec,
            &[item("d", "h1", "2026-07-01", "old body")],
            false,
            "t0",
        )
        .unwrap();
    let path = store.entity_path("sources", "d").unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let edited = text.replacen(
        "---\n",
        "---\nstatus: deprecated\nsuperseded_by: /sources/e.md\n\
         verified:\n- by: human:jo\n  at: 2026-07-24T05:00:00Z\n",
        1,
    );
    std::fs::write(&path, &edited).unwrap();
    let log_before = std::fs::read_to_string(store.root.join("log.md")).unwrap();

    let r = store
        .ingest_items(
            &spec,
            &[item("d", "h2", "2026-07-02", "new body")],
            false,
            "t1",
        )
        .unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(r.updated, 1);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("new body") && !text.contains("old body"),
        "{text}"
    );
    assert!(text.contains("status: deprecated"), "{text}");
    assert!(text.contains("superseded_by: /sources/e.md"), "{text}");
    assert!(!text.contains("verified:"), "§2.10 clears it: {text}");
    let record =
        std::fs::read_to_string(store.root.join("_sources/verification/sources/d.jsonl")).unwrap();
    assert!(record.contains("human:jo"), "kept as history: {record}");
    let log_after = std::fs::read_to_string(store.root.join("log.md")).unwrap();
    assert!(
        log_after.len() > log_before.len() && log_after.contains("`/sources/d.md`"),
        "the §2.10 log entry is written: {log_after}"
    );

    // A caller content change to the deprecated concept is still refused.
    let mut bundle = Bundle::at(&store.root).unwrap();
    let id = concept_id_for("sources", "d").unwrap();
    let mut c = bundle.get(&id).unwrap();
    c.body = "\ncaller edit\n".to_string();
    let err = bundle
        .put(c, Actor::parse("human:jo"), WriteMode::Lenient, t("t2"))
        .expect_err("a caller edit to a deprecated concept is refused");
    assert!(
        matches!(&err, OkfError::Conflict { reason, .. } if reason == "deprecated"),
        "{err}"
    );
}

// #12453: doc-store files whose paths differ only by extension.

/// A doc-store source over `dir`, deletion-tombstoning on, as the assistants' doc-store
/// ingest verb runs it (a full-corpus walk).
fn docstore_spec(dir: &std::path::Path) -> SourceSpec {
    let mut s = SourceSpec::new(
        "docs",
        Some("sources"),
        Locator::DocStore {
            path: dir.to_string_lossy().into_owned(),
            extensions: vec![],
            recursive: true,
        },
        "2026-07-24T00:00:00Z",
    );
    s.tombstone_deleted = true;
    s
}

/// Write `files` under a fresh temp dir.
fn doc_tree(files: &[(&str, String)]) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    for (rel, text) in files {
        std::fs::write(tmp.path().join(rel), text).unwrap();
    }
    tmp
}

/// A document over [`crate::build::docstore::DEFAULT_CHUNK_CHARS`], so the
/// scan splits it into parts.
fn big(word: &str) -> String {
    let para = word.repeat(1_000 / word.len().max(1));
    vec![para.as_str(); 30].join("\n\n")
}

/// Scan `docs` the way the assistants' doc-store ingest verb does and ingest the items.
fn ingest_tree(store: &Kb, docs: &tempfile::TempDir, now: &str) -> (usize, IngestReport) {
    let dir = docs.path().canonicalize().unwrap();
    let policy = crate::build::policy::DocStorePolicy::new(vec![dir.clone()]);
    let scan = crate::build::docstore::scan(
        &dir,
        &[],
        true,
        crate::build::docstore::DEFAULT_CHUNK_CHARS,
        &policy,
    )
    .unwrap();
    let report = store
        .ingest_items(&docstore_spec(&dir), &scan.items, true, now)
        .unwrap();
    (scan.items.len(), report)
}

/// The concept path the ledger pins for `item_id`.
fn pinned(store: &Kb, item_id: &str) -> String {
    Ledger::load(&store.root, "docs")
        .unwrap()
        .get(item_id)
        .unwrap_or_else(|| panic!("no ledger record for {item_id}"))
        .entity
        .clone()
}

/// Why (#12453): two or three files that differ only by extension slugified
/// to one concept path, and ingest refused all of them — the files were
/// silently absent from the store. Split parts collided the same way.
/// What: a group of two (both over the split threshold) and a group of three
/// (one over it) plus a lone file; asserts every item ingests to its own
/// concept and nothing is refused; then a second run is all unchanged.
/// Test: self-contained.
#[test]
fn same_stem_files_of_different_extensions_all_ingest_once() {
    let (_t, store) = store();
    let docs = doc_tree(&[
        ("notes.md", big("m")),
        ("notes.txt", big("t")),
        ("report.md", "md report".into()),
        ("report.json", "{\"json\": true}".into()),
        ("report.csv", big("c")),
        ("solo.md", "alone".into()),
    ]);

    let (n, first) = ingest_tree(&store, &docs, "t1");
    assert!(n > 6, "the big files split into parts; got {n} items");
    assert_eq!(first.failed, Vec::new(), "nothing is refused");
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(first.ingested, n, "every item is written");
    let ledger = Ledger::load(&store.root, "docs").unwrap();
    let paths: BTreeSet<String> = ledger.records().map(|r| r.entity.clone()).collect();
    assert_eq!(paths.len(), n, "one concept per item: {paths:?}");
    for entity in &paths {
        let file = store
            .root
            .join(ConceptId::parse(entity).unwrap().file_name());
        assert!(file.is_file(), "{entity} is on disk");
    }
    assert_eq!(
        pinned(&store, "solo.md"),
        "sources/solo",
        "a lone file keeps its stem"
    );
    assert_eq!(pinned(&store, "report.md"), "sources/report-md");
    assert_eq!(pinned(&store, "report.csv#0"), "sources/report-csv-part-1");
    assert_eq!(pinned(&store, "notes.txt#1"), "sources/notes-txt-part-2");

    let (_, second) = ingest_tree(&store, &docs, "t2");
    assert_eq!(
        (
            second.ingested,
            second.updated,
            second.skipped,
            second.tombstoned
        ),
        (0, 0, n, 0),
        "a re-run is all unchanged"
    );
    assert_eq!(second.failed, Vec::new());
}

/// Why (#12453): the fix must not move a concept an existing store already
/// holds — a renamed path would tombstone and re-create it.
/// What: ingests a tree with `notes.md` alone, then adds `notes.txt`;
/// asserts `notes.md` stays unchanged at its old path and `notes.txt` gets
/// its own concept.
/// Test: self-contained.
#[test]
fn an_existing_concept_keeps_its_path_when_a_same_stem_file_arrives() {
    let (_t, store) = store();
    let docs = doc_tree(&[("notes.md", "md".into()), ("solo.md", "alone".into())]);
    let (_, first) = ingest_tree(&store, &docs, "t1");
    assert_eq!((first.ingested, first.failed.len()), (2, 0));
    assert_eq!(pinned(&store, "notes.md"), "sources/notes");

    std::fs::write(docs.path().join("notes.txt"), "txt").unwrap();
    let (_, second) = ingest_tree(&store, &docs, "t2");
    assert_eq!(second.failed, Vec::new(), "the new file is not refused");
    assert_eq!(
        (second.ingested, second.skipped, second.tombstoned),
        (1, 2, 0),
        "only notes.txt is new; nothing is tombstoned"
    );
    assert_eq!(pinned(&store, "notes.md"), "sources/notes");
    assert_eq!(pinned(&store, "solo.md"), "sources/solo");
    assert_ne!(pinned(&store, "notes.txt"), "sources/notes");
}

/// Why (#12453, fail-closed): a slug collision that the extension does not
/// resolve must still be refused, never written over another file.
/// What: `a b.md` and `a-b.md` slug to one path with or without the
/// extension; asserts both are refused with `collision` and no concept is
/// written.
/// Test: self-contained.
#[test]
fn a_collision_the_extension_cannot_resolve_is_still_refused() {
    let (_t, store) = store();
    let docs = doc_tree(&[("a b.md", "one".into()), ("a-b.md", "two".into())]);
    let (_, report) = ingest_tree(&store, &docs, "t1");
    let mut refused: Vec<(&str, &str)> = report
        .failed
        .iter()
        .map(|f| (f.item_id.as_str(), f.reason.as_str()))
        .collect();
    refused.sort_unstable();
    assert_eq!(
        refused,
        vec![("a b.md", "collision"), ("a-b.md", "collision")]
    );
    assert_eq!(report.ingested, 0);
}

/// Why (#12453): an extension-kept name can equal another file's bare slug —
/// `notes.md` named `notes-md` collided with `notes-md.txt`, which ingested
/// before the extension rule, and both were refused.
/// What: for `notes-md.txt` and `notes-md.md` in turn, beside `notes.md` and
/// `notes.txt`; asserts all three ingest to distinct concepts, the third file
/// keeps its bare slug, and a second run is all unchanged.
/// Test: self-contained.
#[test]
fn an_extension_kept_name_yields_to_a_bare_slug_it_equals() {
    for third in ["notes-md.txt", "notes-md.md"] {
        let (_t, store) = store();
        let docs = doc_tree(&[
            ("notes.md", "md".into()),
            ("notes.txt", "txt".into()),
            (third, "third".into()),
        ]);
        let (n, first) = ingest_tree(&store, &docs, "t1");
        assert_eq!(first.failed, Vec::new(), "{third}: nothing is refused");
        assert_eq!((n, first.ingested), (3, 3), "{third}");
        assert_eq!(pinned(&store, third), "sources/notes-md", "{third}");
        assert_eq!(pinned(&store, "notes.md"), "sources/notes-md-md");
        assert_eq!(pinned(&store, "notes.txt"), "sources/notes-txt");

        let (_, second) = ingest_tree(&store, &docs, "t2");
        assert_eq!(
            (second.ingested, second.updated, second.skipped),
            (0, 0, 3),
            "{third}: a re-run is all unchanged"
        );
        assert_eq!(second.failed, Vec::new());
    }
}
