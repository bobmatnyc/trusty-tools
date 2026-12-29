//! Tests of the removal of entries, the undo name and the record of files
//! that broke their reader. All names are invented. #14482

use super::*;

/// Take the entries of `files` away in one run; its name.
fn remove(place: &Place, files: &[&str], hour: u32) -> Result<Option<String>, OkfError> {
    let mut run = DocumentImport::open(&place.home, "kb", store(), false, now(hour))?;
    for file in files {
        run.remove(file)?;
    }
    let name = run.run_name().map(String::from);
    run.finish()?;
    Ok(name)
}

#[test]
fn a_removed_entry_comes_back_with_the_undo() {
    let place = Place::new();
    place.run(&docs(), 1).unwrap();
    let old = place.entries();
    let edited = id_of("boat-plan", "file-000003");
    std::fs::write(place.path(&edited), place.text(&edited) + "My note.\n").unwrap();
    let mut run = place.open(false, 2);
    assert!(run.stands("file-000001").unwrap());
    assert_eq!(run.remove("file-000001").unwrap(), Removal::Done);
    assert!(!run.stands("file-000001").unwrap());
    assert_eq!(run.remove("file-000001").unwrap(), Removal::NoEntry);
    assert_eq!(run.remove("file-000009").unwrap(), Removal::NoEntry);
    let mine = run.remove("file-000003").unwrap();
    assert_eq!(mine, Removal::Left(BY_HAND));
    let name = run.run_name().map(String::from).unwrap();
    run.finish().unwrap();
    assert_eq!(place.entries().len(), 2);
    // A gone entry is not one a person removed: it could be imported again.
    let dry = place.open(true, 3);
    assert_eq!(dry.state("file-000001", "v1").unwrap(), State::New);
    let done = place.undo(&name, 4).unwrap().unwrap();
    assert_eq!((done.restored, done.removed, done.left), (1, 0, 0));
    let first = format!("kb/{}.md", id_of("boat-plan", "file-000001"));
    assert_eq!(place.entries()[&first], old[&first]);
    let dry = place.open(true, 5);
    assert_eq!(dry.state("file-000001", "v1").unwrap(), State::Present);
}

#[test]
fn a_removal_stopped_at_any_step_goes_on() {
    let prepare = || {
        let place = Place::new();
        place.run(&docs(), 1).unwrap();
        place
    };
    let old = prepare().entries();
    let go = |place: &Place| remove(place, &["file-000001"], 2).map(|_| ());
    at_every_step(prepare, go, |place, stop| {
        remove(place, &["file-000001"], 3).unwrap();
        assert_eq!(place.entries().len(), 2, "stopped at step {stop}");
        let dry = place.open(true, 3);
        assert_eq!(dry.state("file-000001", "v1").unwrap(), State::New);
        // One of the lists brings it back, whichever run took it away.
        let lists = std::fs::read_dir(place.home.join("kb").join(UNDO)).unwrap();
        for list in lists {
            let list = list.unwrap().file_name().to_string_lossy().into_owned();
            let name = list.strip_suffix(".jsonl").unwrap();
            if !name.starts_with(&run_name_of(1)) {
                place.undo(name, 4).unwrap().unwrap();
            }
        }
        assert_eq!(place.entries(), old, "undone after step {stop}");
    });
}

#[test]
fn the_undo_name_is_told_before_the_first_change() {
    use std::sync::{Arc, Mutex};
    let place = Place::new();
    let mut run = place.open(false, 1);
    let told = Arc::new(Mutex::new(Vec::new()));
    let (list, entries) = (told.clone(), place.home.join("kb").join(FOLDER));
    run.on_first_write(move |name| {
        assert!(!entries.exists());
        list.lock().unwrap().push(name.to_string());
    });
    assert!(told.lock().unwrap().is_empty());
    for (doc, version) in docs() {
        run.apply(&doc, version).unwrap();
    }
    let name = run.run_name().map(String::from).unwrap();
    assert_eq!(*told.lock().unwrap(), vec![name.clone()]);
    run.finish().unwrap();
    assert_eq!(place.undo(&name, 2).unwrap().unwrap().removed, 3);
    // A run without a change has no list and tells none.
    let mut run = place.open(false, 3);
    run.on_first_write(|name| panic!("{name}"));
    run.finish().unwrap();
}

#[test]
fn a_file_that_broke_its_reader_is_on_record_until_it_changes() {
    let place = Place::new();
    let mut dry = place.open(true, 1);
    dry.set_broke("file-000001", "v1", "slow").unwrap();
    assert!(place.files().is_empty());
    let mut run = place.open(false, 1);
    run.set_broke("file-000001", "v1", "slow").unwrap();
    assert_eq!(run.broke("file-000001", "v1"), Some("slow"));
    run.finish().unwrap();
    let before = place.files();
    let mut run = place.open(false, 2);
    assert_eq!(run.broke("file-000001", "v1"), Some("slow"));
    assert_eq!(run.broke("file-000001", "v2"), None);
    assert_eq!(run.broke("file-000002", "v1"), None);
    // The same again is no new line.
    run.set_broke("file-000001", "v1", "slow").unwrap();
    run.finish().unwrap();
    assert_eq!(place.files(), before);
}
