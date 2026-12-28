//! Tests of whole runs, their reports and their undo. Every name is invented.
//! #14482

use super::*;

#[tokio::test]
async fn a_dry_run_counts_and_downloads_nothing() {
    let root = Root::new();
    let mut fake = Fake::new();
    let big = DocKind::Pdf;
    fake.file("file-000006", "Plan", big, TOP, 8, "x");
    fake.edit("file-000006").size = Some(MAX_CONTENT as u64 + 1);
    fake.file("file-000007", "Plan", DocKind::Markdown, TOP, 8, "");
    fake.file("file-000008", "Plan", big, TOP, 9, "x");
    let before = root.files();
    let got = import(&root.path(), &root.dry(), &fake, now()).await;
    let (report, stopped) = got.unwrap();
    assert!(stopped.is_none() && report.is_whole());
    assert_eq!(
        report.to_string(),
        "okg import-drive: dry run, nothing was opened or written\n\
         files: found=8 left_out=3 taken=5\n\
         entries: new=3 changed=0 present=0 held=2 failed=0 left_alone=0\n\
         to import: 1 google-doc\n\
         to import: 1 pdf\n\
         to import: 1 text\n\
         left out: 2 files, archive\n\
         left out: 1 files, unseen-folder\n\
         held: 1 files, no readable text (empty or a scan)\n\
         held: 1 files, too large\n\
         not known before the import: which of the 1 pdf files are scans\n\
         warning: more than 10 percent of the files are in folders that do not lead to \
         the top of the own Drive"
    );
    assert_counts_only(&report.to_string());
    assert_eq!(fake.calls("content"), 0);
    assert_eq!(root.files(), before);
}

#[tokio::test]
async fn the_documents_become_entries() {
    let root = Root::new();
    let mut fake = Fake::new();
    let report = root.run(&fake).await;
    assert_eq!((report.files, report.new, report.present), (5, 2, 0));
    assert!(report.to_string().starts_with("okg import-drive: done\n"));
    assert_counts_only(&report.to_string());
    let entries = root.entries();
    assert_eq!(entries.len(), 2);
    let plan = entries.iter().find(|e| e.contains("\nOne.\n")).unwrap();
    for line in [
        "type: Document",
        "title: Plan",
        "document_kind: google-doc",
        "source_item_id: file-000001",
        "trust: untrusted-external",
    ] {
        assert!(plan.contains(line), "{line} in {plan}");
    }
    assert!(crate::okg_read::Okg::open(&root.path(), "one").is_ok());

    // A second run opens no file and writes nothing.
    let before = root.files();
    let asked = fake.calls("content");
    let report = root.run(&fake).await;
    assert_eq!((report.new, report.changed, report.present), (0, 0, 2));
    assert_eq!(report.undo, None);
    assert_eq!(fake.calls("content"), asked);
    assert_eq!(root.files(), before);

    // A changed file replaces the text; an entry edited by hand stays.
    let edited = root.path().join("one/okg/documents");
    for (path, text) in &before {
        if path.starts_with(&edited) && text.ends_with(b"\nTwo.\n") {
            std::fs::write(path, [text.as_slice(), b"My note.\n"].concat()).unwrap();
        }
    }
    for id in ["file-000001", "file-000002"] {
        fake.edit(id).modified += chrono::Duration::hours(1);
        fake.content.insert(id.into(), Ok(b"Later.".to_vec()));
    }
    let report = root.run(&fake).await;
    assert_eq!((report.changed, report.left.len()), (1, 1));
    assert_eq!(fake.calls("content"), asked + 1);
    let entries = root.entries();
    assert!(entries.iter().any(|e| e.ends_with("\nLater.\n")));
    assert!(entries.iter().any(|e| e.ends_with("\nTwo.\nMy note.\n")));
}

#[tokio::test]
async fn another_account_is_refused_before_any_call() {
    let root = Root::new();
    let fake = Fake::new();
    let mut args = root.args();
    args.account = "home".into();
    let e = root.refused(&fake, &args).await;
    assert!(matches!(
        e,
        DriveError::Refused(ImportMailError::OtherAccount)
    ));
    args = root.args();
    args.instance = "two".into();
    let e = root.refused(&fake, &args).await;
    assert!(matches!(
        e,
        DriveError::Refused(ImportMailError::UnknownInstance)
    ));
    // The same sign-in at another assistant.
    root.assistant("two", TABLE);
    let e = root.refused(&fake, &root.args()).await;
    assert!(matches!(e, DriveError::Refused(ImportMailError::Taken(_))));
    assert!(e.is_refusal());
    assert_eq!(fake.calls(""), 0);
    // After an import the source list alone tells whose account it is.
    root.assistant("two", "");
    root.run(&fake).await;
    root.assistant("two", &TABLE.replace("work", "work-again"));
    args.account = "work-again".into();
    let e = root.refused(&fake, &args).await;
    assert!(matches!(e, DriveError::Refused(ImportMailError::Taken(_))));
}

#[tokio::test]
async fn the_drive_of_another_address_is_refused_before_the_first_listing() {
    let root = Root::new();
    let mut fake = Fake::new();
    fake.address = "bea@example.com".into();
    let before = root.files();
    let e = root.refused(&fake, &root.args()).await;
    assert!(matches!(e, DriveError::WrongAccount) && e.is_refusal());
    assert_counts_only(&e.to_string().replace("[okg.import]", ""));
    assert_eq!(*fake.calls.lock().unwrap(), vec!["address".to_string()]);
    assert_eq!(root.files(), before);
}

#[tokio::test]
async fn a_failed_file_is_counted_and_the_run_goes_on() {
    let root = Root::new();
    let mut fake = Fake::new();
    let kind = DocKind::Text;
    for (id, answer) in [
        ("file-000011", Err(ReadError::Refused)),
        ("file-000012", Err(ReadError::Limited(503))),
        ("file-000013", Err(ReadError::TooLarge)),
        ("file-000014", Err(ReadError::Missing)),
        ("file-000015", Ok(b"caf\xe9".to_vec())),
        ("file-000016", Ok(b"Last.".to_vec())),
    ] {
        fake.file(id, "Plan", kind, TOP, 10, "x");
        fake.content.insert(id.into(), answer);
    }
    let mut args = root.args();
    args.list_file = Some(root.beside("names.txt"));
    let got = import(&root.path(), &args, &fake, now()).await;
    let (report, stopped) = got.unwrap();
    assert!(stopped.is_none() && !report.is_whole());
    assert_eq!((report.new, report.failed), (3, 2));
    assert_eq!(report.held.values().sum::<usize>(), 3);
    let out = report.to_string();
    assert!(out.starts_with("okg import-drive: NOT COMPLETE\n"));
    assert_counts_only(&out);
    let names = std::fs::read_to_string(root.beside("names.txt")).unwrap();
    assert_eq!(names.matches("\nfailed\t").count(), 2);
    assert_eq!(names.matches("\nheld\t").count(), 3);
    // They are asked for again, and the good ones are not.
    let asked = fake.calls("content");
    fake.content
        .insert("file-000011".into(), Ok(b"Now.".to_vec()));
    assert_eq!(root.run(&fake).await.new, 1);
    assert_eq!(fake.calls("content"), asked + 5);
}

#[tokio::test]
async fn a_lost_sign_in_or_a_row_of_failures_stops_the_run() {
    let stop = |e: ReadError, before: usize| async move {
        let root = Root::new();
        let mut fake = Fake::new();
        for n in 0..12 {
            let id = format!("file-1000{n:02}");
            fake.file(&id, "Plan", DocKind::Text, TOP, 10, "x");
            fake.content.insert(id, Err(e));
        }
        let got = import(&root.path(), &root.args(), &fake, now()).await;
        let (report, stopped) = got.unwrap();
        // What was written before the stop stays and can be taken back.
        assert_eq!((report.new, root.entries().len()), (2, 2));
        assert!(report.undo.is_some());
        assert_eq!(fake.calls("content"), 2 + before, "{e}");
        let stopped = stopped.unwrap();
        assert!(!stopped.is_refusal());
        stopped
    };
    let e = stop(ReadError::SignIn, 1).await;
    assert!(matches!(e, DriveError::Google(ReadError::SignIn)));
    let e = stop(ReadError::Limited(429), 1).await;
    assert!(matches!(e, DriveError::Google(ReadError::Limited(429))));
    let e = stop(ReadError::Network, MOST_FAILURES).await;
    assert!(matches!(e, DriveError::TooManyFailures));
}

#[tokio::test]
async fn the_private_list_names_every_file_and_is_private() {
    let root = Root::new();
    let fake = Fake::new();
    let path = root.beside("names.txt");
    let mut args = root.dry();
    args.list_file = Some(path.clone());
    // Twice: the list of an earlier run gives way.
    for _ in 0..2 {
        import(&root.path(), &args, &fake, now()).await.unwrap();
        let names = std::fs::read_to_string(&path).unwrap();
        assert_eq!(names.lines().count(), 7);
        let id = "file-000004\tfolder-deep1\tBox / Old / Deep\tAged\n";
        let row = format!("left-out\tarchive\tcsv\t2026-06-02T09:00:00Z\t{id}");
        assert!(names.contains(&row), "{names}");
        assert!(names.contains("new\t\tgoogle-doc\t"));
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    // Any other file, the leave-out list above all, is not overwritten.
    let asked = fake.calls("");
    std::os::unix::fs::symlink(&path, root.beside("link.txt")).unwrap();
    for name in ["list.txt", "link.txt", "none/names.txt"] {
        args.list_file = Some(root.beside(name));
        let e = root.refused(&fake, &args).await;
        assert!(matches!(e, DriveError::ListFile), "{name}: {e}");
    }
    assert_eq!(fake.calls(""), asked);
    assert_eq!(
        std::fs::read_to_string(root.beside("list.txt")).unwrap(),
        LIST
    );
}

#[tokio::test]
async fn an_undo_needs_no_google() {
    let root = Root::new();
    let mut fake = Fake::new();
    let at = now() + chrono::Duration::hours(1);
    let e = undo(&root.path(), &root.args(), "documents-0-0", at);
    assert!(matches!(e, Err(DriveError::NoSuchRun)));
    assert!(!root.path().join("one/okg").exists());
    root.run(&fake).await;
    let old = root.entries();
    fake.edit("file-000001").modified += chrono::Duration::hours(1);
    let later = Ok(b"Later.".to_vec());
    fake.content.insert("file-000001".into(), later);
    fake.file("file-000009", "New", DocKind::Text, TOP, 11, "New.");
    let got = import(&root.path(), &root.args(), &fake, at).await;
    let name = got.unwrap().0.undo.unwrap();
    assert_ne!(root.entries(), old);
    let done = undo(&root.path(), &root.args(), &name, at).unwrap();
    assert_eq!((done.restored, done.removed, done.left), (1, 1, 0));
    assert_eq!(root.entries(), old);
    let e = undo(&root.path(), &root.args(), "documents-0-0", at);
    assert!(matches!(e, Err(DriveError::NoSuchRun)));
}

/// The command line: no list, no run; an undo stands alone.
#[test]
fn the_leave_out_list_is_a_must() {
    use clap::Parser;
    #[derive(Parser)]
    struct Line {
        #[command(flatten)]
        args: ImportDriveArgs,
    }
    let parse = |words: &str| Line::try_parse_from(format!("ta {words}").split(' '));
    assert!(parse("one --account work").is_err());
    assert!(parse("one --account work --dry-run").is_err());
    assert!(parse("one --leave-out list.txt").is_err());
    // A real run needs the list that was accepted; the two modes exclude
    // each other.
    let real = "one --account work --leave-out list.txt";
    assert!(parse(real).is_err());
    assert!(parse(&format!("{real} --accepted yes.txt")).is_ok());
    assert!(parse(&format!("{real} --accepted yes.txt --dry-run")).is_err());
    assert!(parse(&format!("{real} --remove-left-out yes.txt")).is_ok());
    assert!(parse("one --account work --remove-left-out yes.txt").is_err());
    let got = parse("one --account work --leave-out list.txt --dry-run").unwrap();
    assert!(got.args.dry_run);
    assert!(parse("one --account work --undo documents-1-0").is_ok());
    assert!(parse("one --account work --undo documents-1-0 --dry-run").is_err());
}
