//! Tests of the word index itself (#14194). The reference is the documents,
//! run through the shipped `tokenize` and the shipped filter test.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use tempfile::TempDir;
use trusty_common::bm25::tokenize;

use super::index::{Builder, FlushError, FlushStage, TantivyIndex};
use super::{engine_named, Changes, WordEngine, WordFilter};
use crate::core::chunk_id::ChunkIdShapes;
use crate::core::corpus::ChangeStamp;
use crate::core::store::path_match::matches_chunk_id;

pub(super) const IDS: [&str; 16] = [
    "crates/foo/src/lib.rs:1:9",
    "crates/foo/src/lib.rs::Function::run::10::20",
    "crates/foo/src/lib.rs::Method::Type::run::21::30",
    "crates/foobar/src/lib.rs:1:9",
    "crates/bar/foo/deep/a.rs:1:5",
    "vendor/foo:evil/secret.rs:1:2",
    "vendor/foo/ok.rs:1:2",
    "src/foo::bar.rs:10:20",
    "src/foo:9lives.rs:15:25",
    "src/foo:1:2",
    "README.md:1:40",
    "a/b/a/b/c.md:1:3",
    "a//b/c.md:1:3",
    "/abs/root/x.rs:1:2",
    "@root1/lib/x.rs:1:2",
    "docs/a::dup::1/z.md:4:8",
];

const PREFIXES: [&str; 25] = [
    "",
    "/",
    "crates",
    "crates/",
    "crates/foo",
    "crates/foo/",
    "crates/fo",
    "crates/foo/src/lib.rs",
    "crates/foo/src/lib.rs/",
    "crates/foo/src/lib.rs:1",
    "crates/foo/src/lib.rs:1:9",
    "crates/foo/src/lib.rs::Method::Type",
    "vendor/foo",
    "src/foo",
    "src/foo::bar.rs",
    "README.md",
    "a/",
    "a//",
    "a//b",
    "/abs",
    "/abs/root/",
    "@root1",
    "docs/a",
    "docs/a::dup::1",
    "missing",
];
const REPOS: [&[&str]; 14] = [
    &["foo"],
    &["crates"],
    &["foo", "vendor"],
    &["a/b"],
    &["b/a"],
    &["crates/foo"],
    &["foo/crates"],
    &[""],
    &["", "src"],
    &["a/"],
    &["/abs"],
    &["foo:evil"],
    &["lib.rs"],
    &["missing"],
];

pub(super) type Truth = BTreeMap<String, String>;

/// A small repeatable random source (xorshift).
pub(super) struct Rng(pub(super) u64);

impl Rng {
    pub(super) fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    pub(super) fn text(&mut self) -> String {
        const WORDS: [&str; 5] = ["alpha", "BetaGamma", "delta2", "epsilon", "zeta"];
        let words = (0..=self.below(5)).map(|_| WORDS[self.below(WORDS.len())]);
        let words: Vec<_> = words.collect();
        format!("common {}", words.join(" "))
    }
}

pub(super) fn starting_truth(rng: &mut Rng) -> Truth {
    IDS.iter().map(|id| (id.to_string(), rng.text())).collect()
}

fn index_dir(dir: &TempDir) -> PathBuf {
    dir.path().join("lexical")
}

fn open(dir: &TempDir, stamp: &ChangeStamp) -> Result<TantivyIndex, String> {
    TantivyIndex::open(&index_dir(dir), stamp, None).map_err(|r| r.reason)
}

fn build(dir: &TempDir, truth: &Truth, stamp: &ChangeStamp) -> TantivyIndex {
    std::fs::create_dir_all(index_dir(dir)).unwrap();
    let mut builder = Builder::create(&index_dir(dir)).unwrap();
    for (id, text) in truth {
        builder.add(id, text).unwrap();
    }
    builder.finish(stamp, 0).unwrap();
    open(dir, stamp).unwrap()
}

fn upserts(docs: &[(&str, &str)]) -> Changes {
    let one = |(id, text): &(&str, &str)| (id.to_string(), Some(text.to_string()));
    docs.iter().map(one).collect()
}

/// Apply `changes` to both the reference and the index.
fn save(index: &TantivyIndex, truth: &mut Truth, changes: Changes) {
    for (id, text) in &changes {
        match text {
            Some(text) => drop(truth.insert(id.clone(), text.clone())),
            None => drop(truth.remove(id)),
        }
    }
    index.save(changes, index.stamp().next()).unwrap();
}

fn filters() -> Vec<WordFilter> {
    let repos = |r: &[&str]| r.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let mut scopes = vec![(None, vec![]), (Some("crates"), repos(&["foo"]))];
    scopes.extend(PREFIXES.iter().map(|p| (Some(*p), vec![])));
    scopes.extend(REPOS.iter().map(|r| (None, repos(r))));
    let shapes = [ChunkIdShapes::NewOnly, ChunkIdShapes::NewAndLegacy];
    let with = |shapes| {
        let scopes = scopes.clone().into_iter();
        scopes.map(move |(p, repos)| WordFilter {
            path_prefix: p.map(str::to_string),
            repos,
            shapes,
        })
    };
    shapes.into_iter().flat_map(with).collect()
}

fn accepts(f: &WordFilter, id: &str) -> bool {
    matches_chunk_id(id, f.path_prefix.as_deref(), &f.repos, f.shapes)
}

/// Ids holding any (or `all`) words of `query` that the shipped test admits.
fn expected(truth: &Truth, query: &str, f: &WordFilter, all: bool) -> BTreeSet<String> {
    let words = tokenize(query);
    let hit = |text: &str| {
        let have: BTreeSet<String> = tokenize(text).into_iter().collect();
        match all {
            true => words.iter().all(|w| have.contains(w)),
            false => words.iter().any(|w| have.contains(w)),
        }
    };
    let wanted = truth
        .iter()
        .filter(|(id, text)| hit(text) && accepts(f, id));
    wanted.map(|(id, _)| id.clone()).collect()
}

/// Every exact check that holds for any state of the index.
fn check(index: &TantivyIndex, truth: &Truth, at: &str) {
    assert_eq!(index.live(), truth.len() as u64, "{at}: live count");
    let ids: BTreeSet<String> = truth.keys().cloned().collect();
    assert_eq!(index.all_ids().unwrap(), ids, "{at}: all ids");
    for query in ["common", "alpha", "BetaGamma zeta", "delta2", "absent", ""] {
        for f in filters() {
            let want = expected(truth, query, &f, false);
            let got = index.matching(query, &f).unwrap();
            assert_eq!(got, want, "{at}: {query:?} {f:?}");
            let hits = index.search(query, &f, 100).unwrap();
            let ids: BTreeSet<String> = hits.iter().map(|(id, _)| id.clone()).collect();
            assert_eq!(ids, want, "{at}: ranked set of {query:?} {f:?}");
            assert_eq!(hits.len(), ids.len(), "{at}: an id was returned twice");
            for w in hits.windows(2) {
                let ordered = w[0].1 > w[1].1 || (w[0].1 == w[1].1 && w[0].0 < w[1].0);
                assert!(ordered, "{at}: score, then id: {w:?}");
            }
            let top = index.search(query, &f, 3).unwrap();
            assert_eq!(
                top,
                hits[..hits.len().min(3)],
                "{at}: cut of {query:?} {f:?}"
            );
        }
        let all = index.containing_all(query).unwrap();
        let all = all.map(|(ids, live)| (ids.into_iter().collect(), live));
        let want = expected(truth, query, &WordFilter::default(), true);
        let want = (!tokenize(query).is_empty()).then_some((want, truth.len() as u64));
        assert_eq!(all, want, "{at}: all of {query:?}");
    }
}

/// Section 2 of the design: none, one, all, `:` in paths, several folders,
/// absolute prefixes, extra roots, and both chunk-id grammars.
#[test]
fn filters_equal_the_shipped_test() {
    let dir = tempfile::tempdir().unwrap();
    let truth = starting_truth(&mut Rng(11));
    let fits = |f: &WordFilter| truth.keys().filter(|id| accepts(f, id)).count();
    let counts: BTreeSet<usize> = filters().iter().map(fits).collect();
    // Equality proves little unless some filters admit none, one, some and all.
    for n in [0, 1, truth.len()] {
        assert!(counts.contains(&n), "no filter admits {n}: {counts:?}");
    }
    check(&build(&dir, &truth, &ChangeStamp::first()), &truth, "built");
}

#[test]
fn random_edits_keep_the_sets_exact_across_flush_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let mut rng = Rng(7);
    let mut truth = starting_truth(&mut rng);
    let mut index = build(&dir, &truth, &ChangeStamp::first());
    for round in 0..9 {
        let mut changes = Changes::new();
        for id in IDS {
            match rng.below(6) {
                0 => drop(changes.insert(id.to_string(), None)),
                1 | 2 => drop(changes.insert(id.to_string(), Some(rng.text()))),
                _ => {}
            }
        }
        save(&index, &mut truth, changes);
        check(&index, &truth, &format!("round {round}, saved"));
        if round % 3 == 2 {
            assert!(index.flush().is_ok());
            assert!(!index.has_writer(), "a flushed index holds no writer");
            check(&index, &truth, &format!("round {round}, flushed"));
            let stamp = index.stamp();
            drop(index);
            index = open(&dir, &stamp).unwrap();
            check(&index, &truth, &format!("round {round}, reopened"));
        }
    }
}

#[test]
fn a_deleted_or_replaced_chunk_is_never_returned() {
    let dir = tempfile::tempdir().unwrap();
    let mut truth = starting_truth(&mut Rng(3));
    let index = build(&dir, &truth, &ChangeStamp::first());
    let mut changes = upserts(&[(IDS[1], "freshword only")]);
    changes.insert(IDS[0].to_string(), None);
    save(&index, &mut truth, changes);
    assert_eq!(index.unflushed(), 2, "nothing was committed to disk");
    let hits = index.search("freshword", &WordFilter::default(), 5);
    assert_eq!(hits.unwrap()[0].0, IDS[1]);
    check(&index, &truth, "before a flush");
    // A chunk that is added and removed again was never on disk.
    save(&index, &mut truth, upserts(&[("new.rs:1:2", "common new")]));
    save(
        &index,
        &mut truth,
        Changes::from([("new.rs:1:2".into(), None)]),
    );
    check(&index, &truth, "added and removed");
}

/// Hold a flush before and after its disk commit; save and check at each.
#[test]
fn saves_during_a_flush_are_found_and_survive_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut truth = starting_truth(&mut Rng(5));
    let index = build(&dir, &truth, &ChangeStamp::first());
    let all = truth.clone();
    let all: Vec<(&str, &str)> = all.iter().map(|(i, t)| (&**i, &**t)).collect();
    save(&index, &mut truth, upserts(&all));
    let (reached, stages) = mpsc::channel();
    let (go_on, wait) = mpsc::channel::<()>();
    *index.on_flush.lock().unwrap() = Some(Box::new(move |stage| {
        reached.send(stage)?;
        // An error means the test failed and dropped its end; let go.
        let _ = wait.recv_timeout(Duration::from_secs(60));
        Ok(())
    }));
    std::thread::scope(|scope| {
        let flush = scope.spawn(|| index.flush().ok());
        for (stage, ids, gone, at) in [
            (FlushStage::BeforeCommit, 0..3, IDS[10], "before"),
            (FlushStage::AfterCommit, 2..5, IDS[11], "after"),
        ] {
            assert_eq!(stages.recv_timeout(Duration::from_secs(60)).unwrap(), stage);
            for id in &IDS[ids] {
                let text = format!("common alpha {at}");
                save(&index, &mut truth, upserts(&[(id, &text)]));
                check(&index, &truth, at);
            }
            save(&index, &mut truth, Changes::from([(gone.into(), None)]));
            check(&index, &truth, at);
            assert!(!flush.is_finished(), "the saves overlap the flush");
            go_on.send(()).unwrap();
        }
        assert_eq!(flush.join().unwrap(), Some(IDS.len()));
    });
    *index.on_flush.lock().unwrap() = None;
    assert_eq!(index.unflushed(), 7, "changed or deleted meanwhile");
    check(&index, &truth, "after the flush");
    assert!(index.flush().is_ok());
    let stamp = index.stamp();
    drop(index);
    check(&open(&dir, &stamp).unwrap(), &truth, "reopened");
}

/// A kill before the disk commit leaves the old commit, one after it the new
/// one. Each opens only at the change it covers.
#[test]
fn files_left_by_a_kill_open_only_at_the_change_they_cover() {
    for (stage, survives) in [
        (FlushStage::BeforeCommit, false),
        (FlushStage::AfterCommit, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut truth = starting_truth(&mut Rng(9));
        let first = ChangeStamp::first();
        let index = build(&dir, &truth, &first);
        let before = truth.clone();
        save(&index, &mut truth, upserts(&[(IDS[0], "common edited")]));
        let last = index.stamp();
        *index.on_flush.lock().unwrap() = Some(Box::new(move |at| {
            anyhow::ensure!(at != stage, "killed");
            Ok(())
        }));
        let failed = index.flush();
        match stage {
            FlushStage::BeforeCommit => assert!(matches!(failed, Err(FlushError::Retry(_)))),
            FlushStage::AfterCommit => assert!(matches!(failed, Err(FlushError::Broken(_)))),
        }
        drop(index);
        let (at, not_at, want) = match survives {
            true => (last, first, truth),
            false => (first, last, before),
        };
        assert!(
            open(&dir, &not_at).is_err(),
            "{stage:?}: wrong change opened"
        );
        check(&open(&dir, &at).unwrap(), &want, "after the kill");
    }
}

/// A flush that fails before its commit keeps the changes and can be repeated.
#[test]
fn a_failed_flush_keeps_the_changes_searchable() {
    let dir = tempfile::tempdir().unwrap();
    let mut truth = starting_truth(&mut Rng(13));
    let index = build(&dir, &truth, &ChangeStamp::first());
    save(&index, &mut truth, upserts(&[(IDS[2], "common kept")]));
    *index.on_flush.lock().unwrap() = Some(Box::new(|_| anyhow::bail!("disk full")));
    assert!(matches!(index.flush(), Err(FlushError::Retry(_))));
    assert!(index.dirty(), "the changes are still to be written");
    check(&index, &truth, "after the failure");
    *index.on_flush.lock().unwrap() = None;
    assert!(index.flush().is_ok());
    let stamp = index.stamp();
    drop(index);
    check(&open(&dir, &stamp).unwrap(), &truth, "after the retry");
}

/// One changed byte, a file cut short, and a missing file: each file of the
/// index in turn is damaged, and none of the results opens.
#[test]
fn damaged_files_do_not_open() {
    let dir = tempfile::tempdir().unwrap();
    let truth = starting_truth(&mut Rng(17));
    let stamp = ChangeStamp::first();
    drop(build(&dir, &truth, &stamp));
    let files = std::fs::read_dir(index_dir(&dir)).unwrap();
    let mut tried = 0;
    for path in files.map(|f| f.unwrap().path()) {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        // Tantivy's lock files and its list of files to clean up hold no data.
        if name.ends_with(".lock") || name == ".managed.json" {
            continue;
        }
        let good = std::fs::read(&path).unwrap();
        let mut flipped = good.clone();
        flipped[0] ^= 1;
        for bad in [Some(flipped), Some(good[..good.len() / 2].to_vec()), None] {
            match &bad {
                Some(bytes) => std::fs::write(&path, bytes).unwrap(),
                None => std::fs::remove_file(&path).unwrap(),
            }
            let case = bad.map_or("missing".into(), |b| format!("{} bytes", b.len()));
            assert!(open(&dir, &stamp).is_err(), "{name}, {case}: opened");
        }
        std::fs::write(&path, &good).unwrap();
        tried += 1;
    }
    assert!(tried >= 5, "only {tried} files were damaged");
    check(&open(&dir, &stamp).unwrap(), &truth, "restored");
}

/// #14194: the change number matching is not enough when counts disagree.
#[test]
fn a_different_row_count_does_not_open() {
    let dir = tempfile::tempdir().unwrap();
    let truth = starting_truth(&mut Rng(19));
    let stamp = ChangeStamp::first();
    drop(build(&dir, &truth, &stamp));
    let rows = truth.len() as u64;
    let open = |rows| TantivyIndex::open(&index_dir(&dir), &stamp, Some(rows)).is_ok();
    assert!(open(rows));
    assert!(!open(rows + 1));
}

#[test]
fn disk_and_recent_chunks_are_scored_on_one_scale() {
    let dir = tempfile::tempdir().unwrap();
    let same = "alpha epsilon common";
    let filler = (0..40).map(|i| (format!("d/{i:02}.rs:1:2"), "zeta".to_string()));
    let mut truth: Truth = filler.collect();
    truth.insert("d/a.rs:1:2".into(), same.into());
    let index = build(&dir, &truth, &ChangeStamp::first());
    save(&index, &mut truth, upserts(&[("d/b.rs:1:2", same)]));
    let hits = index.search("alpha", &WordFilter::default(), 5).unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].1, hits[1].1, "same text, one on disk, one recent");
    assert_eq!(hits[0].0, "d/a.rs:1:2", "a tie is broken by id");
}

/// Tantivy cannot index a token this long; the query must not require it.
#[test]
fn a_query_with_only_an_unindexable_word_reports_no_answer() {
    let dir = tempfile::tempdir().unwrap();
    let long = "a".repeat(70_000);
    let truth = Truth::from([("x.rs:1:2".to_string(), format!("common {long}"))]);
    let index = build(&dir, &truth, &ChangeStamp::first());
    assert_eq!(index.containing_all(&long).unwrap(), None, "caller scans");
    let both = index.containing_all(&format!("common {long}")).unwrap();
    assert_eq!(both.unwrap().0, ["x.rs:1:2"]);
}

/// The daemon refuses to start on the error arm.
#[test]
fn the_setting_names_memory_tantivy_or_nothing_else() {
    for (value, want) in [
        (None, WordEngine::Memory),
        (Some(""), WordEngine::Memory),
        (Some("memory"), WordEngine::Memory),
        (Some(" Tantivy "), WordEngine::Tantivy),
    ] {
        assert_eq!(engine_named(value), Ok(want), "{value:?}");
    }
    let refused = engine_named(Some("tantvy")).unwrap_err();
    assert!(
        refused.contains("tantvy") && refused.contains("memory"),
        "{refused}"
    );
}
