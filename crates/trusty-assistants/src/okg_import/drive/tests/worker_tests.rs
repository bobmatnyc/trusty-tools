//! Tests of the reader process, with a shell in its place. #14482

use super::*;
use crate::okg_import::drive::extract::{DAMAGED, PASSWORD, TOO_LARGE};
use crate::okg_import::drive::worker::{Bad, CRASHED, TOO_HEAVY, TOO_LONG};

/// What `reader` makes of a file with one line.
async fn read(reader: &Reader) -> Result<String, Bad> {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "a line\n").unwrap();
    reader.text(file.path()).await
}

#[tokio::test]
async fn a_crash_or_a_kill_costs_one_file() {
    let good = read(&shell("/bin/cat \"$0\"")).await;
    assert_eq!(good.as_deref(), Ok("a line\n"));
    for (script, want) in [
        ("exit 41", Bad::Held(DAMAGED)),
        ("exit 42", Bad::Held(PASSWORD)),
        ("exit 43", Bad::Held(TOO_LARGE)),
        // A panic, a signal, and an output that is no text.
        ("/bin/cat \"$0\"; exit 101", Bad::Broke(CRASHED)),
        ("kill -9 $$", Bad::Broke(CRASHED)),
        ("printf '\\377'", Bad::Broke(CRASHED)),
    ] {
        assert_eq!(read(&shell(script)).await, Err(want), "{script}");
    }
    let mut none = shell("");
    none.program = "/no/such/reader".into();
    assert_eq!(read(&none).await, Err(Bad::NoReader));
}

#[tokio::test]
async fn a_reader_over_its_time_or_memory_is_killed() {
    let pid = tempfile::NamedTempFile::new().unwrap();
    let script = format!("echo $$ > {}; exec /bin/sleep 15", pid.path().display());
    let gone = || {
        let pid = std::fs::read_to_string(pid.path()).unwrap();
        let mut ask = std::process::Command::new("/bin/sh");
        ask.args(["-c", &format!("kill -0 {}", pid.trim())]);
        !ask.stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    let mut slow = shell(&script);
    slow.limit = Duration::from_secs(2);
    assert_eq!(read(&slow).await, Err(Bad::Broke(TOO_LONG)));
    assert!(gone());
    // Every process holds more than nothing.
    let mut heavy = shell(&script);
    heavy.memory_mb = 0;
    heavy.limit = Duration::from_secs(10);
    assert_eq!(read(&heavy).await, Err(Bad::Broke(TOO_HEAVY)));
}

#[tokio::test]
async fn the_reader_gets_no_environment_and_gives_no_text_in_an_error() {
    assert!(std::env::var_os("HOME").is_some());
    let got = read(&shell("echo \"${HOME:-none}\"")).await;
    assert_eq!(got.as_deref(), Ok("none\n"));
    let e = read(&shell("/bin/cat \"$0\"; /bin/cat \"$0\" >&2; exit 9")).await;
    assert!(!format!("{e:?}").contains("a line"));
}

#[tokio::test]
async fn a_file_that_broke_its_reader_is_not_opened_again() {
    let root = Root::new();
    let mut fake = Fake::new();
    let pdf = DocKind::Pdf;
    fake.file("file-000006", "Plan", pdf, TOP, 8, "bad");
    fake.file("file-000007", "Plan", pdf, TOP, 9, "Seven.");
    let mut setup = setup();
    setup.reader = shell("/usr/bin/grep -q bad \"$0\" && kill -9 $$; /bin/cat \"$0\"");
    let run = async |fake: &Fake, args: &ImportDriveArgs| {
        let got = import_with(&root.path(), args, fake, now(), &setup).await;
        let (report, stopped) = got.unwrap();
        assert!(stopped.is_none(), "{stopped:?}");
        let held: usize = report.held.values().sum();
        (report.new, held, fake.calls("content file-000006"))
    };
    let args = root.args();
    // The run goes on after the crash.
    assert_eq!(run(&fake, &args).await, (3, 1, 1));
    let before = root.files();
    assert_eq!(run(&fake, &args).await, (0, 1, 1));
    assert_eq!(root.files(), before);
    let again = ImportDriveArgs {
        try_again: true,
        ..args.clone()
    };
    assert_eq!(run(&fake, &again).await, (0, 1, 2));
    // A new version is a new chance.
    fake.edit("file-000006").modified += chrono::Duration::hours(1);
    fake.content
        .insert("file-000006".into(), Ok(b"Good.".to_vec()));
    assert_eq!(run(&fake, &args).await, (1, 0, 3));
}

#[tokio::test]
async fn a_reader_that_does_not_start_blames_no_file() {
    let root = Root::new();
    let mut fake = Fake::new();
    fake.file("file-000006", "Plan", DocKind::Pdf, TOP, 8, "Six.");
    let mut none = setup();
    none.reader.program = "/no/such/reader".into();
    let args = root.args();
    let got = import_with(&root.path(), &args, &fake, now(), &none).await;
    let stopped = got.unwrap().1.unwrap();
    assert!(matches!(stopped, DriveError::NoReader));
    let report = root.run(&fake).await;
    assert_eq!((report.new, report.present), (1, 2));
}
