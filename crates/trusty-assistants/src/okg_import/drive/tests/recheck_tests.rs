//! Tests of the question asked right before a file is opened. Every name is
//! invented. #14482

use super::*;

/// A Drive with one more folder and a file in it.
fn with_notes() -> Fake {
    let mut fake = Fake::new();
    fake.folder("folder-note1", "Notes", TOP);
    let text = DocKind::Text;
    fake.file("file-000009", "Plan", text, "folder-note1", 9, "Nine.");
    fake
}

#[tokio::test]
async fn a_file_that_changed_its_place_is_not_opened() {
    let root = Root::new();
    let mut fake = with_notes();
    let text = DocKind::Text;
    for n in 6..=8 {
        fake.file(&format!("file-00000{n}"), "Plan", text, TOP, 8, "Text.");
    }
    fake.lost.push("file-000006".into());
    // The listing is over when this happens.
    fake.at("item file-000001", |drive| {
        for (id, parent) in [
            ("file-000002", "folder-old-1"),
            ("file-000007", "folder-note1"),
            ("file-000008", "folder-gone1"),
        ] {
            drive.edit(id).parent = Some(parent.into());
        }
        drive.edit("file-000009").name = "Secret".into();
    });
    let report = root.run(&fake).await;
    assert_eq!((report.new, report.later), (1, 1));
    let out: Vec<_> = report.out.iter().map(|(r, n)| (r.as_str(), *n)).collect();
    let want = [("archive", 3), ("changed-place", 2), ("unseen-folder", 2)];
    assert_eq!(out, want);
    assert_eq!(fake.calls("content"), 1);
    assert_eq!(root.entries().len(), 1);
}

#[tokio::test]
async fn a_file_moved_after_the_acceptance_is_left_out() {
    let root = Root::new();
    let mut fake = with_notes();
    let args = root.accept(&fake, "yes.txt").await;
    fake.edit("file-000002").parent = Some("folder-note1".into());
    let (report, stopped) = import(&root.path(), &args, &fake, now()).await.unwrap();
    assert!(stopped.is_none());
    assert_eq!((report.new, report.out["changed-place"]), (2, 1));
    assert_eq!((fake.calls("item"), fake.calls("content")), (2, 2));
}

#[tokio::test]
async fn a_folder_renamed_during_the_run_stops_it() {
    // One of the leave-out list, and one of the accepted list.
    for folder in ["folder-old-1", "folder-note1"] {
        let root = Root::new();
        let mut fake = with_notes();
        fake.at("item file-000001", |drive| {
            drive.edit(folder).name = "Fresh".into();
            // A rename can give the folder the time of the rename.
            drive.edit(folder).modified = now() + chrono::Duration::minutes(5);
        });
        let mut setup = setup();
        setup.folders_again = Duration::ZERO;
        let args = root.args();
        let got = import_with(&root.path(), &args, &fake, now(), &setup).await;
        let (report, stopped) = got.unwrap();
        let e = stopped.unwrap();
        assert!(matches!(e, DriveError::Changed) && !e.is_refusal(), "{e}");
        // The one file before the rename stays, with its undo list.
        assert_eq!((report.new, root.entries().len()), (1, 1));
        assert!(report.undo.is_some());
        assert_eq!(fake.calls("content"), 1);
    }
}

#[tokio::test]
async fn the_folders_are_read_again_only_after_a_while() {
    let mut asked = Vec::new();
    for again in [Duration::from_secs(3600), Duration::ZERO] {
        let root = Root::new();
        let fake = Fake::new();
        let mut setup = setup();
        setup.folders_again = again;
        let args = root.args();
        let got = import_with(&root.path(), &args, &fake, now(), &setup).await;
        assert!(got.unwrap().1.is_none());
        asked.push(fake.calls("list Folders"));
    }
    // Two files, each after a listing of two pages.
    assert_eq!(asked[1], asked[0] + 4);
}
