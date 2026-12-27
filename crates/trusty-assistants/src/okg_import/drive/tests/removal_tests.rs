//! Tests of entries whose files are left out now, and of the undo name. Every
//! name is invented. #14482

use super::*;

/// The owner takes one more folder out, after its file came in.
async fn narrowed() -> (Root, Fake) {
    let (root, fake) = (Root::new(), Fake::new());
    assert_eq!(root.run(&fake).await.new, 2);
    root.private("list.txt", &format!("{LIST}legal\tBox\n"));
    (root, fake)
}

#[tokio::test]
async fn an_entry_of_a_file_that_is_left_out_now_is_reported() {
    let (root, fake) = narrowed().await;
    let before = root.entries();
    let args = root.accept(&fake, "yes.txt").await;
    let names = std::fs::read_to_string(root.beside("yes.txt")).unwrap();
    let row = "\nleft-out-entry-stands\tlegal\ttext\t";
    assert_eq!(names.matches(row).count(), 1);
    assert_eq!(names.matches("\nleft-out-entry-stands\t").count(), 1);
    let (report, _) = import(&root.path(), &args, &fake, now()).await.unwrap();
    assert_eq!(report.standing, 1);
    let out = report.to_string();
    assert!(out.contains("\nleft out, but an entry stands: 1"));
    assert_counts_only(&out);
    // Nothing is removed without being asked for.
    assert_eq!(root.entries(), before);
}

#[tokio::test]
async fn exactly_the_marked_entries_go_and_come_back() {
    let (root, fake) = narrowed().await;
    let before = root.entries();
    let list = root.accept(&fake, "yes.txt").await.accepted.unwrap();
    let args = root.args();
    let calls = fake.calls("");
    let go = || super::super::remove(&root.path(), &args, &list, now(), told);
    let one = |removed, gone, left| Removed {
        removed,
        gone,
        left,
    };
    assert_eq!(go().unwrap(), one(1, 0, 0));
    let entries = root.entries();
    assert!(entries.len() == 1 && entries[0].ends_with("\nOne.\n"));
    assert_eq!(go().unwrap(), one(0, 1, 0));
    let name = TOLD.take();
    assert_eq!(name.len(), 1);
    let done = undo(&root.path(), &args, &name[0], now()).unwrap();
    assert_eq!((done.restored, done.left), (1, 0));
    assert_eq!(root.entries(), before);
    // An entry with a note of its owner stays.
    let files = root.files().into_iter();
    let mut two = files.filter(|(_, t)| t.ends_with(b"\nTwo.\n"));
    let (path, text) = two.next_back().unwrap();
    std::fs::write(path, [text.as_slice(), b"My note.\n"].concat()).unwrap();
    assert_eq!(go().unwrap(), one(0, 0, 1));
    // The list serves only the leave-out list it was made with.
    root.private("list.txt", LIST);
    assert!(matches!(go(), Err(DriveError::Accepted)));
    assert_eq!(root.entries().len(), 2);
    assert_eq!(fake.calls(""), calls);
}

#[tokio::test]
async fn the_undo_name_is_told_also_by_a_run_that_stops() {
    let root = Root::new();
    let mut fake = Fake::new();
    let stop = Err(ReadError::SignIn);
    fake.content.insert("file-000002".into(), stop);
    let mut setup = setup();
    setup.tell = told;
    let args = root.args();
    let got = import_with(&root.path(), &args, &fake, now(), &setup).await;
    let (report, stopped) = got.unwrap();
    assert!(stopped.is_some());
    assert_eq!(TOLD.take(), vec![report.undo.unwrap()]);
}
