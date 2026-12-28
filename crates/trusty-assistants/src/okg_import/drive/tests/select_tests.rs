//! Tests of the choice of files. Every name is invented. #14482

use super::*;
use crate::okg_import::drive::select::{UNSEEN, select, window};

fn list(root: &Root) -> LeaveOut {
    LeaveOut::read(&root.beside("list.txt")).unwrap()
}

#[tokio::test]
async fn the_selection_follows_the_rule_of_the_metadata_run() {
    let root = Root::new();
    let mut fake = Fake::new();
    // A circle of folders, a file with no folder, one of the last instant
    // before the window and one of its first.
    fake.folder("folder-ring1", "Ring", "folder-ring2");
    fake.folder("folder-ring2", "Ring", "folder-ring1");
    let text = DocKind::Text;
    fake.file("file-000021", "Plan", text, "folder-ring1", 9, "x");
    fake.file("file-000022", "Plan", text, TOP, 9, "x");
    fake.edit("file-000022").parent = None;
    // Listed and unseen: the list gives the reason.
    fake.folder("folder-far-1", "Old", "folder-far-2");
    fake.folder("folder-far-2", "Box", "folder-gone1");
    fake.file("file-000023", "Plan", text, "folder-far-1", 9, "x");
    fake.file("file-000024", "Early", text, TOP, 9, "x");
    fake.file("file-000025", "First", text, TOP, 9, "x");
    let start = window(now());
    fake.edit("file-000024").modified = start - chrono::Duration::milliseconds(1);
    fake.edit("file-000025").modified = start;
    let got = select(&fake, ME, &mut list(&root), now()).await.unwrap();
    let found: Vec<(&str, Option<&str>)> = got
        .files
        .iter()
        .map(|f| (f.item.id.as_str(), f.out.as_deref()))
        .collect();
    let archive = Some("archive");
    assert_eq!(
        found,
        vec![
            ("file-000025", None),
            ("file-000001", None),
            ("file-000002", None),
            ("file-000003", archive),
            ("file-000004", archive),
            ("file-000005", Some(UNSEEN)),
            ("file-000021", Some(UNSEEN)),
            ("file-000022", Some(UNSEEN)),
            ("file-000023", archive),
        ]
    );
    assert_eq!(got.incomplete, 0);
    assert!(got.unmatched.is_empty());
}

#[test]
fn the_window_is_the_one_of_the_metadata_run() {
    let at = |y, m, d, h| Utc.with_ymd_and_hms(y, m, d, h, 0, 0).unwrap();
    assert_eq!(window(at(2026, 12, 15, 12)), at(2025, 12, 15, 0));
    assert_eq!(window(at(2026, 12, 31, 23)), at(2025, 12, 28, 0));
    assert_eq!(window(at(2028, 2, 29, 1)), at(2027, 2, 28, 0));
}

#[tokio::test]
async fn a_slice_with_many_files_is_read_page_by_page() {
    let root = Root::new();
    let mut fake = Fake::new();
    for n in 0..301 {
        let id = format!("file-2000{n:03}");
        fake.file(&id, "Plan", DocKind::Text, "folder-box-1", 9, "x");
    }
    fake.page = 100;
    let got = select(&fake, ME, &mut list(&root), now()).await.unwrap();
    assert_eq!(got.files.len(), 306);
    assert_eq!(got.incomplete, 0);
}

#[tokio::test]
async fn an_incomplete_slice_is_cut_and_then_counted() {
    let root = Root::new();
    let mut fake = Fake::new();
    // Whole only in slices of up to three days: cut until they are. The
    // folders need none, since their one long slice would be cut for ever.
    fake.whole_up_to = 3 * 86_400;
    let got = select(&fake, ME, &mut list(&root), now()).await.unwrap();
    assert_eq!(got.files.len(), 5);
    assert!(got.incomplete > 0, "the span since 1970 cannot be proven");
    let files = fake.calls("list Files");
    // 27 slices, each cut in halves down to 1.75 days: 1 + 2 + 4 + 8 at most.
    assert!((27 * 7..=27 * 15).contains(&files), "{files}");

    // Never whole: an end all the same, and never called done.
    fake.whole_up_to = 0;
    let got = import(&root.path(), &root.args(), &fake, now()).await;
    let (report, stopped) = got.unwrap();
    assert!(stopped.is_none());
    assert!(report.incomplete > 0 && !report.is_whole());
    assert_eq!(report.new, 2);
    let out = report.to_string();
    assert!(out.starts_with("okg import-drive: NOT COMPLETE\n"));
    assert!(out.contains("\nincomplete slices: "));
}

#[tokio::test]
async fn an_unseen_folder_does_not_stand_for_a_renamed_one() {
    let root = Root::new();
    let mut fake = Fake::new();
    // The listed folder has a new name; the same path ends in nowhere.
    fake.edit("folder-old-1").name = "Older".into();
    fake.folder("folder-far-1", "Old", "folder-far-2");
    fake.folder("folder-far-2", "Box", "folder-gone1");
    fake.file("file-000023", "Plan", DocKind::Text, "folder-far-1", 9, "x");
    let got = select(&fake, ME, &mut list(&root), now()).await.unwrap();
    let out = got.files.iter().find(|f| f.item.id == "file-000023");
    assert_eq!(out.unwrap().out.as_deref(), Some("archive"));
    assert_eq!(got.unmatched, vec![2]);
    // So the files of the renamed folder do not come in.
    let e = root.refused(&fake, &root.args()).await;
    assert!(matches!(e, DriveError::Unmatched(1)));
    assert_eq!(fake.calls("content"), 0);
}
