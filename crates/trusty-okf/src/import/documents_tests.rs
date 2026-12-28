//! Tests of the document writer. All names are invented. #14482

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use chrono::TimeZone;

use super::undo::{UNDO, undo_rel};
use super::*;
use crate::build::registry::{ConnectorParams, Locator};
use crate::bundle::ops::fail;
use crate::format::concept::link_values;

fn now(hour: u32) -> DateTime<FixedOffset> {
    let at = Utc.with_ymd_and_hms(2026, 12, 1, hour, 0, 0).unwrap();
    at.fixed_offset()
}

fn store() -> SourceSpec {
    let mut params = ConnectorParams::new();
    params.insert("account", toml::Value::String("work".into()));
    let kind = "google-drive".to_string();
    let locator = Locator::Connector { kind, params };
    SourceSpec::new("drive", Some("documents"), locator, "2026-12-01")
}

fn doc(file: &str, title: &str, body: &str) -> Document {
    Document {
        file: file.into(),
        title: title.into(),
        kind: "google-doc",
        link: format!("https://docs.google.com/document/d/{file}"),
        modified: Utc.with_ymd_and_hms(2026, 6, 2, 9, 30, 0).unwrap(),
        text: body.into(),
    }
}

fn docs() -> Vec<(Document, &'static str)> {
    vec![
        (doc("file-000001", "Boat Plan", "First."), "v1"),
        (doc("file-000002", "", ""), "v1"),
        (doc("file-000003", "Boat Plan", "Third [[people/x]]."), "v1"),
    ]
}

/// The second state at the source: one new text, one new name.
fn later() -> Vec<(Document, &'static str)> {
    let mut all = docs();
    all[0] = (doc("file-000001", "Harbour Plan", "Second."), "v2");
    all.push((doc("file-000004", "New", "Fourth."), "v1"));
    all
}

fn id_of(slug: &str, file: &str) -> String {
    format!("documents/{slug}-{}", &hex(file)[..8])
}

struct Place {
    _tmp: tempfile::TempDir,
    home: PathBuf,
}

impl Place {
    fn new() -> Place {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        Place { _tmp: tmp, home }
    }

    fn path(&self, id: &str) -> PathBuf {
        self.home.join("kb").join(format!("{id}.md"))
    }

    fn text(&self, id: &str) -> String {
        std::fs::read_to_string(self.path(id)).unwrap()
    }

    fn open(&self, dry: bool, hour: u32) -> DocumentImport {
        DocumentImport::open(&self.home, "kb", store(), dry, now(hour)).unwrap()
    }

    /// One run; what it did per document and the name of its undo list.
    fn run(
        &self,
        docs: &[(Document, &str)],
        hour: u32,
    ) -> Result<(Vec<State>, Option<String>), OkfError> {
        let mut run = DocumentImport::open(&self.home, "kb", store(), false, now(hour))?;
        let mut did = Vec::new();
        for (doc, version) in docs {
            did.push(match run.state(&doc.file, version)? {
                State::New | State::Changed => run.apply(doc, version)?,
                other => other,
            });
        }
        let name = run.run_name().map(String::from);
        run.finish()?;
        Ok((did, name))
    }

    fn undo(&self, name: &str, hour: u32) -> Result<Option<Undone>, OkfError> {
        let mut run = DocumentImport::open(&self.home, "kb", store(), false, now(hour))?;
        let done = run.undo(name)?;
        run.finish()?;
        Ok(done)
    }

    fn files(&self) -> BTreeMap<String, Vec<u8>> {
        walkdir::WalkDir::new(&self.home)
            .into_iter()
            .map(Result::unwrap)
            .filter(|e| e.file_type().is_file())
            .map(|e| {
                let rel = e.path().strip_prefix(&self.home).unwrap();
                let bytes = std::fs::read(e.path()).unwrap();
                (rel.to_string_lossy().into_owned(), bytes)
            })
            .collect()
    }

    /// The documents a reader sees.
    fn entries(&self) -> BTreeMap<String, Vec<u8>> {
        let mut files = self.files();
        files.retain(|path, _| path.starts_with("kb/documents/"));
        files
    }
}

#[test]
fn a_document_becomes_an_untrusted_entry_without_links() {
    let place = Place::new();
    let (did, _) = place.run(&docs(), 1).unwrap();
    assert_eq!(did, vec![State::New; 3]);
    let id = id_of("boat-plan", "file-000003");
    let c = parse(&ConceptId::parse(&id).unwrap(), place.text(&id).as_bytes()).unwrap();
    for (key, want) in [
        ("type", "Document"),
        ("title", "Boat Plan"),
        ("document_kind", "google-doc"),
        ("resource", "https://docs.google.com/document/d/file-000003"),
        ("source_id", "drive"),
        ("source_kind", "google-drive"),
        ("source_item_id", "file-000003"),
        ("source_timestamp", "2026-06-02T09:30:00Z"),
        ("trust", "untrusted-external"),
    ] {
        assert_eq!(c.get(key), Some(&text(want)), "{key}");
    }
    assert_eq!(c.body, "\nThird [[people/x]].\n");
    // The link in the text is text: no key of the entry leads anywhere.
    assert!(c.values().iter().all(|(_, v)| link_values(v).is_empty()));
    let empty = place.text(&id_of("x", "file-000002"));
    assert!(empty.contains("title: (no name)") && empty.ends_with("\n(no text)\n"));
}

#[test]
fn a_second_run_over_the_same_documents_writes_nothing() {
    let place = Place::new();
    place.run(&docs(), 1).unwrap();
    let before = place.files();
    let (did, name) = place.run(&docs(), 2).unwrap();
    assert_eq!(did, vec![State::Present; 3]);
    assert_eq!(name, None);
    assert_eq!(place.files(), before);
}

/// Why: #14537: only the mail import may show an entry again.
#[test]
fn a_hidden_document_stays_as_it_is() {
    let place = Place::new();
    place.run(&docs(), 1).unwrap();
    let id = id_of("boat-plan", "file-000001");
    let marked = "---\nsource_status: deleted\n";
    let text = place.text(&id).replacen("---\n", marked, 1);
    std::fs::write(place.path(&id), &text).unwrap();
    let (did, _) = place.run(&later(), 2).unwrap();
    assert_eq!(did[0], State::Left(BY_HAND));
    assert_eq!(place.text(&id), text);
    assert_eq!(place.entries().len(), 4);
}

#[test]
fn a_dry_run_of_documents_writes_nothing() {
    let place = Place::new();
    let mut dry = place.open(true, 1);
    let (first, version) = &docs()[0];
    assert_eq!(dry.state(&first.file, version).unwrap(), State::New);
    assert_eq!(dry.apply(first, version).unwrap(), State::New);
    assert_eq!(dry.run_name(), None);
    dry.finish().unwrap();
    assert!(place.files().is_empty() && !place.home.join("kb").exists());
    place.run(&docs(), 1).unwrap();
    let before = place.files();
    let dry = place.open(true, 2);
    assert_eq!(dry.state(&first.file, version).unwrap(), State::Present);
    assert_eq!(dry.state(&first.file, "v2").unwrap(), State::Changed);
    assert_eq!(place.files(), before);
}

#[test]
fn a_changed_and_renamed_document_keeps_its_id() {
    let place = Place::new();
    place.run(&docs(), 1).unwrap();
    let (did, _) = place.run(&later(), 2).unwrap();
    let same = State::Present;
    assert_eq!(did, vec![State::Changed, same, same, State::New]);
    let now = place.text(&id_of("boat-plan", "file-000001"));
    assert!(now.contains("title: Harbour Plan") && now.ends_with("\nSecond.\n"));
    assert_eq!(place.entries().len(), 4);
}

#[test]
fn a_document_changed_or_removed_by_hand_is_left_alone() {
    let place = Place::new();
    place.run(&docs(), 1).unwrap();
    let edited = place.path(&id_of("boat-plan", "file-000001"));
    let mine = std::fs::read_to_string(&edited).unwrap() + "My note.\n";
    std::fs::write(&edited, &mine).unwrap();
    // Moved out of the tree: for the import, the entry is gone.
    let gone = place.path(&id_of("x", "file-000002"));
    std::fs::rename(gone, place.home.join("gone.md")).unwrap();
    // A file of a person where a new entry would stand.
    let foreign = place.path(&id_of("new", "file-000004"));
    std::fs::write(&foreign, "---\ntype: Note\n---\nMine.\n").unwrap();
    let mut all = later();
    all[1].1 = "v2";
    let before = place.entries();
    let (did, _) = place.run(&all, 2).unwrap();
    assert_eq!(did[0], State::Left(BY_HAND));
    assert_eq!(did[1], State::Left(REMOVED));
    assert_eq!(did[3], State::New);
    let after = place.entries();
    assert!(before.iter().all(|(path, text)| after[path] == *text));
    assert_eq!(after.len(), before.len() + 1);
    let whole = format!("documents/new-{}", hex("file-000004"));
    assert!(place.path(&whole).is_file());
}

#[test]
fn an_edit_between_the_question_and_the_write_is_left_alone() {
    let place = Place::new();
    place.run(&docs(), 1).unwrap();
    let mut run = place.open(false, 2);
    let (first, version) = &later()[0];
    assert_eq!(run.state(&first.file, version).unwrap(), State::Changed);
    let id = id_of("boat-plan", "file-000001");
    let mine = place.text(&id) + "My note.\n";
    std::fs::write(place.path(&id), &mine).unwrap();
    assert_eq!(run.apply(first, version).unwrap(), State::Left(BY_HAND));
    run.finish().unwrap();
    assert_eq!(place.text(&id), mine);
}

#[test]
fn an_undo_puts_every_byte_back() {
    let place = Place::new();
    let (_, first) = place.run(&docs(), 1).unwrap();
    let old = place.entries();
    let (_, second) = place.run(&later(), 2).unwrap();
    let new = place.entries();
    let done = place.undo(&second.unwrap(), 3).unwrap().unwrap();
    assert_eq!((done.restored, done.removed), (1, 1));
    assert_eq!((done.already, done.left), (0, 0));
    assert_eq!(place.entries(), old);
    // What was undone can be imported again, under the same names.
    let (did, third) = place.run(&later(), 4).unwrap();
    assert_eq!(did[0], State::Changed);
    assert_eq!(did[3], State::New);
    assert!(place.entries().keys().eq(new.keys()));
    // Back through all of them: nothing is left of the import.
    place.undo(&third.unwrap(), 5).unwrap();
    assert_eq!(place.entries(), old);
    let done = place.undo(&first.unwrap(), 6).unwrap().unwrap();
    assert_eq!((done.removed, done.left), (3, 0));
    assert!(place.entries().is_empty());
}

#[test]
fn an_undo_leaves_later_changes_alone() {
    let place = Place::new();
    let (_, first) = place.run(&docs(), 1).unwrap();
    let first = first.unwrap();
    // The first by a later run, the third by hand.
    place.run(&later(), 2).unwrap();
    let id = id_of("boat-plan", "file-000003");
    std::fs::write(place.path(&id), place.text(&id) + "My note.\n").unwrap();
    let before = place.entries();
    let done = place.undo(&first, 3).unwrap().unwrap();
    assert_eq!((done.removed, done.restored, done.left), (1, 0, 2));
    let mut want = before;
    let gone = id_of("x", "file-000002");
    want.remove(&format!("kb/{gone}.md"));
    assert_eq!(place.entries(), want);
    // Asked again it finds its work done; other names find no list.
    let done = place.undo(&first, 4).unwrap().unwrap();
    assert_eq!((done.removed, done.already, done.left), (0, 1, 2));
    for name in ["", "documents-0-0", "../revisions", "Documents"] {
        assert_eq!(place.undo(name, 5).unwrap(), None, "{name}");
    }
}

#[test]
fn a_damaged_undo_list_changes_nothing() {
    let place = Place::new();
    let (_, name) = place.run(&docs(), 1).unwrap();
    let name = name.unwrap();
    let list = place.home.join("kb").join(undo_rel(&name));
    let text = std::fs::read_to_string(&list).unwrap();
    std::fs::write(&list, format!("a word\n{text}")).unwrap();
    let before = place.entries();
    let got = place.undo(&name, 2);
    assert!(matches!(got, Err(OkfError::Parse { .. })));
    assert_eq!(place.entries(), before);
    // Half a last line is a write that never began.
    std::fs::write(&list, format!("{text}{{\"id\": \"docu")).unwrap();
    assert_eq!(place.undo(&name, 3).unwrap().unwrap().removed, 3);
}

/// Count the steps of `f`, then run it once per step with that step failing.
fn at_every_step(
    prepare: impl Fn() -> Place,
    f: impl Fn(&Place) -> Result<(), OkfError>,
    then: impl Fn(&Place, usize),
) {
    let seen = Rc::new(RefCell::new(0));
    let place = prepare();
    let s = seen.clone();
    fail::set(move |_| {
        *s.borrow_mut() += 1;
        false
    });
    let done = f(&place);
    fail::clear();
    done.unwrap();
    let steps = *seen.borrow();
    assert!(steps > 5, "{steps} steps");
    for stop in 1..=steps {
        let place = prepare();
        let at = Cell::new(0);
        // A dead process does nothing more, so every later step fails too.
        fail::set(move |_| {
            at.set(at.get() + 1);
            at.get() >= stop
        });
        let got = f(&place);
        fail::clear();
        assert!(got.is_err(), "step {stop} did not stop the run");
        then(&place, stop);
    }
}

#[test]
fn a_document_run_stopped_at_any_step_goes_on_to_the_same_tree() {
    let prepare = || {
        let place = Place::new();
        place.run(&docs(), 1).unwrap();
        place
    };
    let clean = prepare();
    let old = clean.entries();
    clean.run(&later(), 2).unwrap();
    let want = clean.entries();
    let run = |place: &Place| place.run(&later(), 2).map(|_| ());
    at_every_step(prepare, run, |place, stop| {
        place.run(&later(), 2).unwrap();
        assert_eq!(place.entries(), want, "stopped at step {stop}");
        let before = place.files();
        place.run(&later(), 3).unwrap();
        assert_eq!(place.files(), before, "third run after step {stop}");
        // Every write is in a list, also the last one before the stop.
        let lists = std::fs::read_dir(place.home.join("kb").join(UNDO)).unwrap();
        let mut names: Vec<String> = lists
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        let first = format!("{}-0.jsonl", run_name_of(1));
        names.retain(|n| *n != first);
        for name in names.iter().rev() {
            let name = name.strip_suffix(".jsonl").unwrap();
            place.undo(name, 4).unwrap().unwrap();
        }
        assert_eq!(place.entries(), old, "undone after step {stop}");
    });
}

/// The name of a run at `hour`, without its count.
fn run_name_of(hour: u32) -> String {
    revisions::run_id(RUN, &["drive", &instant_string(&now(hour))])
}

#[test]
fn an_undo_stopped_at_any_step_goes_on() {
    let prepare = || {
        let place = Place::new();
        place.run(&docs(), 1).unwrap();
        place.run(&later(), 2).unwrap();
        place
    };
    let old = Place::new();
    old.run(&docs(), 1).unwrap();
    let name = format!("{}-0", run_name_of(2));
    let undo = |place: &Place| place.undo(&name, 3).map(|_| ());
    at_every_step(prepare, undo, |place, stop| {
        let done = place.undo(&name, 3).unwrap().unwrap();
        assert_eq!(done.left, 0, "stopped at step {stop}");
        assert_eq!(place.entries(), old.entries(), "stopped at step {stop}");
        let (did, _) = place.run(&later(), 4).unwrap();
        assert_eq!((did[0], did[3]), (State::Changed, State::New));
    });
}

#[path = "documents/removal_tests.rs"]
mod removal_tests;
