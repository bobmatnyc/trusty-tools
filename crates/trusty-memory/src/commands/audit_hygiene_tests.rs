//! Tests for `audit hygiene` (#12742): the stale and duplicate definitions,
//! and the read-only scan of a real palace store.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use crate::engine::palace::{Drawer, Palace, PalaceId};
use crate::engine::share::assert_superseded_by;
use crate::engine::store::kg::KnowledgeGraph;
use crate::engine::store::kg_redb::KgStoreRedb;
use crate::engine::store::{OpenIntent, PalaceStore};
use chrono::{Duration, Utc};
use uuid::Uuid;

use super::*;

/// A drawer in a fixed room with `content`, optionally expiring at `expires`.
fn drawer(content: &str, expires: Option<DateTime<Utc>>) -> Drawer {
    let mut d = Drawer::new(Uuid::nil(), content);
    d.expires_at = expires;
    d
}

/// Every file under `root` with its bytes, to prove a scan wrote nothing.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).expect("ls").flatten() {
            let path = e.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.insert(path.clone(), std::fs::read(&path).expect("read"));
            }
        }
    }
    out
}

/// Why: the counts are the metric; each definition in the module doc must
/// hold. What: two whitespace-variant copies of one text (one duplicate),
/// three copies of another (two duplicates, one group), one expired drawer,
/// one drawer superseded by a drawer of the palace, one that is both, an edge
/// whose replacement is not in the palace (not stale), a future expiry
/// (not stale), and one retired only by its `superseded-by:` tag, with no
/// edge (stale, as recall hides it; #12742 review).
#[test]
fn hygiene_counts_expired_superseded_and_duplicate_drawers() {
    let now = Utc::now();
    let past = Some(now - Duration::hours(1));
    let future = Some(now + Duration::days(3));
    let drawers = vec![
        drawer("alpha fact", None),
        drawer("alpha fact   \n", None),
        drawer("beta", None),
        drawer("beta", None),
        drawer("beta", None),
        drawer("expired note", past),
        drawer("old ruling", None),
        drawer("new ruling", None),
        drawer("old and expired", past),
        drawer("orphan edge", None),
        drawer("later expiry", future),
        drawer("tag-only retiree", None),
    ];
    let mut drawers = drawers;
    let replacement = drawers[7].id;
    drawers[11].mark_retired_by(replacement);
    let id = |i: usize| drawers[i].id;
    let edges = HashMap::from([(id(6), id(7)), (id(8), id(7)), (id(9), Uuid::new_v4())]);

    let h = palace_hygiene("p", &drawers, &edges, now);

    assert_eq!(h.drawers, 12);
    assert_eq!((h.expired, h.superseded, h.stale), (2, 3, 4), "{h:?}");
    assert_eq!((h.duplicate, h.duplicate_groups), (3, 2), "{h:?}");
    assert_eq!(h.stale_rate, Some(4.0 / 12.0));
    assert_eq!(h.duplicate_rate, Some(3.0 / 12.0));
}

/// An empty palace has zero counts and no rates, never a division by zero.
#[test]
fn an_empty_palace_has_no_rates() {
    let h = palace_hygiene("p", &[], &HashMap::new(), Utc::now());
    assert_eq!((h.drawers, h.stale, h.duplicate), (0, 0, 0));
    assert_eq!((h.stale_rate, h.duplicate_rate), (None, None));
}

/// Write palace `slug` under `root` with `drawers`, then supersede
/// `edges[i].0` by `edges[i].1` through the real KG write path.
async fn fixture_palace(root: &Path, slug: &str, drawers: &[Drawer], edges: &[(Uuid, Uuid)]) {
    let data_dir = root.join(slug);
    std::fs::create_dir_all(&data_dir).expect("palace dir");
    PalaceStore::save_palace(&Palace {
        id: PalaceId(slug.to_string()),
        name: slug.to_string(),
        description: None,
        created_at: Utc::now(),
        data_dir: data_dir.clone(),
    })
    .expect("save palace");
    let path = data_dir.join("kg.redb");
    {
        let store = KgStoreRedb::open_with_intent(&path, OpenIntent::Writer).expect("open store");
        for d in drawers {
            store.upsert_drawer(d).expect("upsert");
        }
    }
    let kg = KnowledgeGraph::open_with_intent(&path, OpenIntent::Writer).expect("open kg");
    for (old, new) in edges {
        assert_superseded_by(&kg, *old, *new, "test")
            .await
            .expect("edge");
    }
}

/// Why: the scan must read drawers and edges from the store and never change
/// the palace. What: one palace with a duplicate, an expired drawer and a
/// superseded drawer; a second, filtered-out palace; the files are byte
/// identical after the scan and no store copy is left behind.
#[tokio::test]
async fn scan_counts_a_real_palace_from_a_copy_and_leaves_it_unchanged() {
    let root = tempfile::tempdir().expect("root");
    let scratch = tempfile::tempdir().expect("scratch");
    let now = Utc::now();
    let ds = vec![
        drawer("same text", None),
        drawer("same text", None),
        drawer("gone", Some(now - Duration::days(1))),
        drawer("v1", None),
        drawer("v2", None),
    ];
    fixture_palace(root.path(), "alpha", &ds, &[(ds[3].id, ds[4].id)]).await;
    fixture_palace(root.path(), "beta", &[drawer("other", None)], &[]).await;
    let before = snapshot(root.path());

    let rows = scan_palaces(root.path(), Some("alpha"), scratch.path(), now).expect("scan");

    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!((r.palace.as_str(), r.store), ("alpha", StoreState::Read));
    assert_eq!((r.drawers, r.unreadable), (5, 0));
    assert_eq!((r.stale, r.expired, r.superseded), (2, 1, 1), "{r:?}");
    assert_eq!((r.duplicate, r.duplicate_groups), (1, 1), "{r:?}");
    assert_eq!(snapshot(root.path()), before, "the scan wrote to a palace");
    assert_eq!(std::fs::read_dir(scratch.path()).expect("ls").count(), 0);
    assert!(scan_palaces(root.path(), Some("nope"), scratch.path(), now).is_err());
}

/// JSON output carries counts, rates and palace ids, and no drawer text.
#[test]
fn json_output_is_counts_only() {
    let secret_text = "drawer body that must never be printed";
    let drawers = vec![drawer(secret_text, None), drawer(secret_text, None)];
    let rows = vec![palace_hygiene("p", &drawers, &HashMap::new(), Utc::now())];
    let mut buf = Vec::new();
    render(&mut buf, &rows, true).expect("render");
    let text = String::from_utf8(buf).expect("utf8");
    let doc: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(doc["totals"]["duplicate"], 1);
    assert_eq!(doc["totals"]["duplicate_rate"], 0.5);
    assert_eq!(doc["palaces"][0]["palace"], "p");
    assert!(!text.contains(secret_text));
    assert!(!text.contains(&drawers[0].id.to_string()));
}
