//! Tests of the leave-out list. Every folder is invented. #14482

use std::path::Path;

use super::*;
use crate::okg_import::drive::leave_out::path_of;

#[tokio::test]
async fn a_list_that_is_not_surely_whole_is_refused() {
    let root = Root::new();
    let fake = Fake::new();
    let refused = async |path: &Path| {
        let mut args = root.args();
        args.leave_out = Some(path.to_path_buf());
        match root.refused(&fake, &args).await {
            DriveError::LeaveOut(e) => e,
            other => panic!("{other}"),
        }
    };
    let list = root.beside("other.txt");
    assert_eq!(refused(&list).await, ListError::Unreadable);
    assert_eq!(refused(&root.path()).await, ListError::Unreadable);
    for (text, want) in [
        ("", ListError::Empty),
        ("# a note\n\n=total\t7\n", ListError::Empty),
        ("archive\tBox\nBox / Old\n", ListError::Form(2)),
        ("archive\t \n", ListError::Form(1)),
        ("\tBox\n", ListError::Form(1)),
        ("Old Box\tBox\n", ListError::Form(1)),
        ("=total\tmany\n", ListError::Form(1)),
    ] {
        root.private("other.txt", text);
        let got = refused(&list).await;
        assert_eq!(got, want, "{text:?}");
        assert!(!got.to_string().contains("Box"));
    }
    root.private("other.txt", LIST);
    let link = root.beside("link.txt");
    std::os::unix::fs::symlink(&list, &link).unwrap();
    assert_eq!(refused(&link).await, ListError::Unreadable);
    let open = PermissionsExt::from_mode(0o640);
    std::fs::set_permissions(&list, open).unwrap();
    assert_eq!(refused(&list).await, ListError::OpenToOthers);
    let mut args = root.args();
    args.leave_out = None;
    let e = root.refused(&fake, &args).await;
    assert!(matches!(e, DriveError::LeaveOut(ListError::Unreadable)));
    assert!(e.is_refusal());
    assert_eq!(fake.calls(""), 0);
}

#[test]
fn the_longest_listed_folder_gives_the_reason() {
    let root = Root::new();
    let text = "archive\tBox\nlegal\tBox  /  Cafe\u{301}\nscans\tBox / In\u{2215}Out\ntest\tNone\n";
    root.private("list.txt", text);
    let mut list = LeaveOut::read(&root.beside("list.txt")).unwrap();
    let mut judge = |names: &[&str]| list.judge(&path_of(names.iter().copied()), true);
    assert_eq!(judge(&[]), None);
    assert_eq!(judge(&["Boxes"]), None);
    assert_eq!(judge(&["Other", "Box"]), None);
    assert_eq!(judge(&["box"]), None);
    assert_eq!(judge(&["Box"]).as_deref(), Some("archive"));
    assert_eq!(judge(&["Box", "New"]).as_deref(), Some("archive"));
    // Another Unicode form, more spaces, a slash inside a name.
    let deep = ["Box ", "Caf\u{e9}", "Deep"];
    assert_eq!(judge(&deep).as_deref(), Some("legal"));
    assert_eq!(judge(&["Box", "In/Out"]).as_deref(), Some("scans"));
    assert_eq!(list.unmatched(), vec![4]);
}

#[tokio::test]
async fn a_listed_folder_that_matches_nothing_stops_the_real_run() {
    let root = Root::new();
    let text = format!("{LIST}legal\tNo Such Folder\n");
    root.private("list.txt", &text);
    let fake = Fake::new();
    let got = import(&root.path(), &root.dry(), &fake, now()).await;
    let report = got.unwrap().0;
    assert!(!report.is_whole());
    let out = report.to_string();
    assert!(out.contains("nothing was opened or written; NOT COMPLETE\n"));
    assert!(out.ends_with("\nlisted folders that match nothing: lines 4"));
    let before = root.files();
    let e = root.refused(&fake, &root.args()).await;
    assert!(matches!(e, DriveError::Unmatched(1)) && e.is_refusal());
    assert_eq!(fake.calls("content"), 0);
    assert_eq!(root.files(), before);
}
