//! Tests of the accepted list. Every name is invented. #14482

use super::*;

#[tokio::test]
async fn a_missing_or_changed_accepted_list_stops_the_run() {
    let root = Root::new();
    let fake = Fake::new();
    let good = root.accept(&fake, "yes.txt").await;
    let text = std::fs::read_to_string(root.beside("yes.txt")).unwrap();
    let calls = fake.calls("");
    let before = root.files();
    let refused = async |args: &ImportDriveArgs| {
        let got = super::super::import(&root.path(), args, &fake, now(), &setup()).await;
        let e = got.unwrap_err();
        assert!(matches!(e, DriveError::Accepted) && e.is_refusal(), "{e}");
        assert_counts_only(&e.to_string());
    };
    refused(&root.args()).await;
    let mut args = good.clone();
    args.accepted = Some(root.beside("other.txt"));
    refused(&args).await;
    let (rows, _) = text.split_at(text.find("seal\t").unwrap());
    for bad in [
        text.replace("left-out\tarchive", "new\tarchive"),
        text.replacen("new\t\tgoogle-doc", "new\t\tpdf", 1),
        text.replace("folder-box-1", "folder-old-1"),
        rows.to_string(),
        text.trim_end().to_string(),
        text.clone() + "new\t\tpdf\t\tfile-000009\t\t\tPlan\n",
        String::new(),
    ] {
        assert_ne!(bad, text);
        root.private("other.txt", &bad);
        refused(&args).await;
    }
    // The same text, but open to others.
    std::fs::write(root.beside("other.txt"), &text).unwrap();
    let open = PermissionsExt::from_mode(0o644);
    std::fs::set_permissions(root.beside("other.txt"), open).unwrap();
    refused(&args).await;
    // A leave-out list that was changed after the dry run.
    root.private("list.txt", &format!("{LIST}legal\tBox\n"));
    refused(&good).await;
    root.private("list.txt", LIST);
    assert_eq!(fake.calls(""), calls);
    assert_eq!(root.files(), before);

    // The unchanged one does it; the list of the real run is none to accept,
    // and it does not go over the accepted one.
    let mut args = good.clone();
    args.list_file = good.accepted.clone();
    let e = root.refused(&fake, &args).await;
    assert!(matches!(e, DriveError::ListFile));
    args.list_file = Some(root.beside("names.txt"));
    let got = import(&root.path(), &args, &fake, now()).await.unwrap();
    assert_eq!((got.0.new, got.1.is_none()), (2, true));
    let seal = got.0.seal.unwrap();
    assert_eq!(seal.len(), 12);
    assert!(text.contains(&format!("\nseal\t{seal}")));
    args.accepted = args.list_file.take();
    refused(&args).await;
}

#[tokio::test]
async fn a_file_that_is_not_in_the_accepted_list_waits() {
    let root = Root::new();
    let mut fake = Fake::new();
    fake.file("file-000006", "Plan", DocKind::Text, TOP, 8, "");
    let args = root.accept(&fake, "yes.txt").await;
    // A new file, a new name, and one that was shown as empty.
    fake.file("file-000031", "Plan", DocKind::Text, TOP, 9, "New.");
    fake.edit("file-000002").name = "Secret".into();
    fake.edit("file-000006").size = Some(5);
    fake.content
        .insert("file-000006".into(), Ok(b"Full.".to_vec()));
    // A new text in a file of the list is still that file.
    fake.edit("file-000001").modified += chrono::Duration::hours(1);
    fake.content
        .insert("file-000001".into(), Ok(b"Later.".to_vec()));
    let (report, stopped) = import(&root.path(), &args, &fake, now()).await.unwrap();
    assert!(stopped.is_none());
    assert_eq!((report.new, report.later), (1, 3));
    let line = "\nnot in the accepted list, for the next dry run: 3";
    assert!(report.to_string().contains(line));
    assert_counts_only(&report.to_string());
    assert_eq!(fake.calls("content"), 1);
    let entries = root.entries();
    assert!(entries.len() == 1 && entries[0].ends_with("\nLater.\n"));
    // The next dry run shows them.
    let args = root.accept(&fake, "yes.txt").await;
    let (report, _) = import(&root.path(), &args, &fake, now()).await.unwrap();
    assert_eq!((report.new, report.present, report.later), (3, 1, 0));
}

#[tokio::test]
async fn a_folder_with_another_path_than_accepted_stops_the_run() {
    let root = Root::new();
    let mut fake = Fake::new();
    fake.folder("folder-note1", "Notes", TOP);
    fake.folder("folder-note2", "Inner", "folder-note1");
    let text = DocKind::Text;
    fake.file("file-000006", "Plan", text, "folder-note2", 8, "Six.");
    let args = root.accept(&fake, "yes.txt").await;
    let before = root.files();
    fake.edit("folder-note1").name = "Legal".into();
    let e = root.refused(&fake, &args).await;
    assert!(matches!(e, DriveError::Moved(1)) && e.is_refusal(), "{e}");
    fake.edit("folder-note1").name = "Notes".into();
    fake.edit("folder-note2").parent = Some("folder-old-1".into());
    let e = root.refused(&fake, &args).await;
    assert!(matches!(e, DriveError::Moved(1)), "{e}");
    assert_eq!(fake.calls("content"), 0);
    assert_eq!(root.files(), before);
    // A folder that is gone with its file stops nothing.
    let gone = ["folder-note2", "file-000006"];
    fake.items.retain(|i| !gone.contains(&i.id.as_str()));
    let (report, stopped) = import(&root.path(), &args, &fake, now()).await.unwrap();
    assert!(stopped.is_none());
    assert_eq!(report.new, 2);
}
