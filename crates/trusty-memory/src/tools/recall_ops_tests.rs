//! Unit tests for the single-palace recall tail in `tools::recall_ops`.

use super::*;
use crate::engine::palace::Drawer;
use crate::tools::recall_supersede::Supersessions;
use uuid::Uuid;

fn hit(content: &str, tags: &[&str], score: f32, layer: u8) -> RecallResult {
    let mut drawer = Drawer::new(Uuid::new_v4(), content);
    drawer.tags = tags.iter().map(|t| t.to_string()).collect();
    RecallResult {
        drawer,
        score,
        layer,
    }
}

/// Why (#9421 review): the rulings floor lifts a ruling that answers the
/// query to rank 3. A superseded ruling can answer it while its replacement,
/// worded differently, does not; lifting the stale one would put it above
/// the ruling that replaced it.
/// What: four strong project hits, a replacement ruling that is not floored
/// and the superseded ruling it replaced, floored and joined to it by an edge
/// the rulings palace reported. A historical search (#10609) keeps the old
/// ruling, and the replacement ranks above it; the default leaves it out
/// (`the_default_leaves_a_superseded_ruling_out`).
#[test]
fn the_rulings_floor_never_lifts_a_superseded_ruling_above_its_replacement() {
    let (out, new_id, old_id) = superseded_ruling_recall(true);
    let ids = result_ids(&out);
    let rank = |id: Uuid| ids.iter().position(|i| *i == id.to_string());
    let (n, o) = (rank(new_id), rank(old_id));
    assert!(n.is_some() && o.is_some(), "{out:#}");
    assert!(
        n < o,
        "the replacement must rank above the old ruling: {out:#}"
    );
}

/// Why (#10609, D83): without the opt-in the superseded ruling is not in the
/// answer at all, and the replacement is.
#[test]
fn the_default_leaves_a_superseded_ruling_out() {
    let (out, new_id, old_id) = superseded_ruling_recall(false);
    let ids = result_ids(&out);
    assert!(ids.contains(&new_id.to_string().as_str()), "{out:#}");
    assert!(!ids.contains(&old_id.to_string().as_str()), "{out:#}");
}

fn result_ids(out: &Value) -> Vec<&str> {
    out["results"]
        .as_array()
        .expect("results")
        .iter()
        .map(|r| r["drawer_id"].as_str().expect("drawer_id"))
        .collect()
}

fn superseded_ruling_recall(include_superseded: bool) -> (Value, Uuid, Uuid) {
    let mut results: Vec<RecallResult> = (0..4)
        .map(|n| hit(&format!("project {n}"), &[], 0.9 - 0.05 * n as f32, 2))
        .collect();
    let new = hit("four builders at once", &["ruling"], 0.30, 1);
    let old = hit(
        "maximum concurrent rust builders is six",
        &["ruling"],
        0.70,
        1,
    );
    let (new_id, old_id) = (new.drawer.id, old.drawer.id);
    // #13536: the four project hits are own hits, the two rulings are folded.
    let own = results.iter().map(|r| r.drawer.id).collect();
    results.extend([new, old]);
    let fold = RulingsFold {
        degraded: Vec::new(),
        floored: vec![old_id],
        superseded: Supersessions::from([(old_id, new_id)]),
        superseded_unverified: false,
        owners: [new_id, old_id]
            .into_iter()
            .map(|id| (id, "rulings-a".to_string()))
            .collect(),
        own,
        ..RulingsFold::default()
    };
    let (out, _) = RecallCut::new(6, None, false, include_superseded).rank_and_serialize(
        "project-a",
        "project-a",
        "maximum concurrent rust builders",
        (results, Vec::new()),
        fold,
        SupersessionLookup::default(),
    );
    (out, new_id, old_id)
}

/// Why (#13536 AC2): the fail-closed rule — a hit that is neither an own hit
/// nor a folded ruling with a known palace must never be labelled the target,
/// or a foreign drawer would pass a caller's own-palace check.
/// What: one own hit, one folded hit with an owner, one folded hit whose owner
/// entry is empty and one hit in neither set. Only the first two are served,
/// labelled `project-a` and `rulings-a`.
/// Test: this function.
#[test]
fn a_hit_with_no_provenance_is_dropped_not_labelled_the_target() {
    let own_hit = hit("project fact", &[], 0.9, 2);
    let ruling = hit("a ruling", &["ruling"], 0.8, 1);
    let blank_owner = hit("a ruling with a blank owner", &["ruling"], 0.7, 1);
    let stray = hit("a hit from nowhere", &[], 0.6, 2);
    let ids = [own_hit.drawer.id, ruling.drawer.id, blank_owner.drawer.id];
    let fold = RulingsFold {
        owners: [(ids[1], "rulings-a".to_string()), (ids[2], String::new())]
            .into_iter()
            .collect(),
        own: [ids[0]].into_iter().collect(),
        ..RulingsFold::default()
    };
    let (out, _) = RecallCut::new(10, None, false, false).rank_and_serialize(
        "project-a",
        "project-a",
        "fact",
        (vec![own_hit, ruling, blank_owner, stray], Vec::new()),
        fold,
        SupersessionLookup::default(),
    );
    let labels: Vec<(&str, &str)> = out["results"]
        .as_array()
        .expect("results")
        .iter()
        .map(|r| {
            let palace = r["palace_id"].as_str().expect("palace_id on every row");
            (r["drawer_id"].as_str().expect("drawer_id"), palace)
        })
        .collect();
    let (own_id, ruling_id) = (ids[0].to_string(), ids[1].to_string());
    assert_eq!(
        labels,
        [
            (own_id.as_str(), "project-a"),
            (ruling_id.as_str(), "rulings-a")
        ],
        "{out:#}"
    );
}

/// `#5290` with every count at `n`; `None` is a scan that did not finish.
fn counted(n: Option<usize>) -> crate::engine::retrieval::LiteralCount {
    let mut count = crate::engine::retrieval::LiteralCount::default();
    count.literal = "#5290".into();
    (count.found, count.superseded, count.plain) = (n, n, n);
    count
}

/// Section 7 "Failures" of the hybrid recall design (#14232): each one reaches
/// the answer with its state, its code and a note, and the other hits stay.
#[test]
fn every_failure_reaches_the_answer_and_keeps_the_hits() {
    use crate::engine::retrieval::{TextSearchReason as R, TextSearchReport};
    for (reason, state) in [
        (R::DrawersUnreadable, "partial"),
        (R::RoomsUnreadable, "partial"),
        (R::SimilarityLookupFailed, "partial"),
        (R::SupersessionLookupFailed, "partial"),
        (R::SupersessionLookupTimedOut, "partial"),
        (R::IndexIncomplete, "partial"),
        (R::ScanTimedOut, "failed"),
        (R::ScanFailed, "failed"),
        (R::ScopeUnresolved, "failed"),
    ] {
        let results = vec![hit("a project fact", &[], 0.9, 2)];
        let fold = RulingsFold::unfolded(&results);
        let mut report = TextSearchReport::default();
        report.exact.push(counted(None));
        report.add_reason(reason);
        let (out, _) = RecallCut::new(5, None, false, false)
            .with_exact(ExactContext::of_report(report))
            .rank_and_serialize(
                "p",
                "p",
                "#5290",
                (results, Vec::new()),
                fold,
                SupersessionLookup::default(),
            );
        assert_eq!(result_ids(&out).len(), 1, "{reason:?}: {out:#}");
        let search = &out["text_search"];
        assert_eq!(search["state"], state, "{reason:?}");
        assert_eq!(search["reasons"], json!([reason]));
        assert!(search["exact"][0]["found"].is_null(), "never a zero");
        let note = search["note"].as_str().expect("note");
        assert!(!note.starts_with("No memory"), "{reason:?}: {note}");
    }
}

/// The tools' own supersession lookup can fail when the engine's did not, and
/// a rulings palace can be missing: both are said.
#[test]
fn a_failed_lookup_and_a_missing_rulings_palace_make_the_report_partial() {
    use crate::engine::retrieval::{TextSearchReason as R, TextSearchReport};
    let search = |unverified: bool, exact_unsure: bool| {
        let mut report = TextSearchReport::default();
        report.exact.push(counted(Some(0)));
        let fold = RulingsFold {
            exact_unsure,
            ..RulingsFold::default()
        };
        let lookup = SupersessionLookup {
            unverified,
            ..SupersessionLookup::default()
        };
        let cut = RecallCut::new(5, None, false, false);
        let cut = cut.with_exact(ExactContext::of_report(report));
        let (out, _) =
            cut.rank_and_serialize("p", "p", "#5290", (Vec::new(), Vec::new()), fold, lookup);
        out["text_search"].clone()
    };
    let lookup = search(true, false);
    assert_eq!(lookup["reasons"], json!([R::SupersessionLookupFailed]));
    let rulings = search(false, true);
    assert_eq!(rulings["reasons"], json!([R::PalaceNotSearched]));
    for out in [lookup, rulings] {
        assert_eq!(out["state"], "partial");
        assert_eq!(
            out["note"],
            "No match found, but some memories could not be checked."
        );
    }
    assert_eq!(search(false, false)["state"], "ok");
}
