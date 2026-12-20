//! The handoff ledger (#11650 item 4).

use std::sync::Arc;

use super::super::ledger::{LEDGER_RECORD_VERSION, LockedJsonl, NO_COMPLETION};
use super::super::{HandoffError, Ledger, LedgerRecord, Outcome, Target, TmSessionUse};
use super::home;

fn intent(key: &str, target: Target, task: &str) -> LedgerRecord {
    LedgerRecord::Intent {
        v: LEDGER_RECORD_VERSION,
        key: key.into(),
        at: "2026-11-23T00:00:00Z".into(),
        target,
        task: task.into(),
        managed_session_id: None,
    }
}

fn done(key: &str, result: Outcome) -> LedgerRecord {
    LedgerRecord::Done {
        v: LEDGER_RECORD_VERSION,
        key: key.into(),
        at: "2026-11-23T00:00:01Z".into(),
        result,
    }
}

fn line(record: &LedgerRecord) -> String {
    format!("{}\n", serde_json::to_string(record).expect("json"))
}

/// Why: the ledger is append-only jsonl in the instance's store and reads
/// back what was written; the tm session id is recorded there.
/// Test: itself.
#[tokio::test]
async fn records_round_trip_through_the_file() {
    let (_root, home) = home();
    let path = Ledger::path_for(&home);
    assert_eq!(path, home.stores_dir().join("handoffs.jsonl"));
    {
        let mut ledger = Ledger::open(&path).await.expect("open");
        ledger
            .append(intent("k1", Target::Tm, "t"))
            .expect("intent");
        ledger
            .append(done(
                "k1",
                Outcome::Dispatched {
                    handle: "tm-1".into(),
                    tm_session: Some(TmSessionUse::Created),
                },
            ))
            .expect("done");
    }
    let raw = std::fs::read_to_string(&path).expect("read");
    assert_eq!(raw.lines().count(), 2, "{raw}");
    assert!(
        raw.lines()
            .next()
            .expect("first")
            .contains(r#""kind":"intent""#)
    );

    let ledger = Ledger::open(&path).await.expect("reopen");
    let entry = ledger.entries().remove("k1").expect("k1");
    assert_eq!((entry.target, entry.task.as_str()), (Target::Tm, "t"));
    assert!(matches!(entry.outcome, Outcome::Dispatched { ref handle, .. } if handle == "tm-1"));
    assert_eq!(ledger.tm_session().as_deref(), Some("tm-1"));
}

/// Why: item 4 — a crash after the intent and before a handle exists must
/// read as `outcome_unknown`, never as success.
/// Test: itself.
#[tokio::test]
async fn an_intent_without_completion_reads_outcome_unknown() {
    let (_root, home) = home();
    let path = Ledger::path_for(&home);
    std::fs::create_dir_all(home.stores_dir()).expect("stores");
    let body = [
        line(&intent("a", Target::Tc, "x")),
        line(&done("a", Outcome::Failed { error: "e".into() })),
        line(&intent("a", Target::Tc, "x")),
        line(&intent("b", Target::Tm, "y")),
    ]
    .concat();
    std::fs::write(&path, body).expect("write");
    let entries = Ledger::open(&path).await.expect("open").entries();
    for key in ["a", "b"] {
        assert_eq!(
            entries[key].outcome,
            Outcome::OutcomeUnknown {
                error: NO_COMPLETION.into()
            },
            "{key}"
        );
    }
}

/// Why: a crash mid-append leaves an unterminated line; it is moved aside so
/// later appends stay whole, and a torn completion leaves its key unknown.
/// Test: itself.
#[tokio::test]
async fn a_torn_last_line_is_quarantined() {
    let (_root, home) = home();
    let path = Ledger::path_for(&home);
    std::fs::create_dir_all(home.stores_dir()).expect("stores");
    let first = line(&intent("k", Target::Tc, "x"));
    let torn = r#"{"kind":"done","v":1,"key":"k","at":"t","result":{"outcome":"dispa"#;
    std::fs::write(&path, format!("{first}{torn}")).expect("write");

    let mut ledger = Ledger::open(&path).await.expect("open");
    assert!(matches!(
        ledger.entries()["k"].outcome,
        Outcome::OutcomeUnknown { .. }
    ));
    assert_eq!(std::fs::read_to_string(&path).expect("read"), first);
    let quarantined: Vec<_> = std::fs::read_dir(home.stores_dir())
        .expect("dir")
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
        .collect();
    assert_eq!(quarantined.len(), 1);
    assert_eq!(
        std::fs::read_to_string(quarantined[0].path()).expect("q"),
        torn
    );
    ledger
        .append(intent("k2", Target::Tm, "y"))
        .expect("append");
    drop(ledger);
    assert_eq!(
        Ledger::open(&path).await.expect("reopen").entries().len(),
        2
    );
}

/// Why: corruption before the last line is not a crash artefact; it stops
/// the handoff and the file is left alone.
/// Test: itself.
#[tokio::test]
async fn a_bad_middle_line_is_an_error() {
    let (_root, home) = home();
    let path = Ledger::path_for(&home);
    std::fs::create_dir_all(home.stores_dir()).expect("stores");
    let body = format!("not json\n{}", line(&intent("k", Target::Tc, "x")));
    std::fs::write(&path, &body).expect("write");
    let err = Ledger::open(&path).await.expect_err("corrupt");
    assert!(
        matches!(err, HandoffError::CorruptLedger { line: 1, .. }),
        "{err:?}"
    );
    assert_eq!(std::fs::read_to_string(&path).expect("read"), body);
}

/// Why: item 4 — concurrent writers are safe: each holds the lock while it
/// appends, so every line stays whole.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_appends_keep_every_line_whole() {
    let (_root, home) = home();
    let path = Arc::new(Ledger::path_for(&home));
    let tasks: Vec<_> = (0..16)
        .map(|i| {
            let path = Arc::clone(&path);
            tokio::spawn(async move {
                let mut ledger = Ledger::open(&path).await.expect("open");
                ledger
                    .append(intent(&format!("k{i}"), Target::Tc, &"x".repeat(4096)))
                    .expect("append");
            })
        })
        .collect();
    for task in tasks {
        task.await.expect("join");
    }
    assert_eq!(Ledger::open(&path).await.expect("open").entries().len(), 16);
}

fn resolved(key: &str) -> LedgerRecord {
    LedgerRecord::Resolved {
        v: LEDGER_RECORD_VERSION,
        key: key.into(),
        at: "2026-11-23T00:00:02Z".into(),
        note: Some("checked by hand".into()),
    }
}

/// Why: #12453 — a resolved key stops counting as open; a later intent for
/// the same key (a retry) opens it again.
/// Test: itself.
#[tokio::test]
async fn a_resolution_folds_into_the_entry() {
    let (_root, home) = home();
    let path = Ledger::path_for(&home);
    std::fs::create_dir_all(home.stores_dir()).expect("stores");
    let dispatched = Outcome::Dispatched {
        handle: "tc-1".into(),
        tm_session: None,
    };
    let body = [
        line(&intent("a", Target::Tc, "x")),
        line(&done("a", dispatched.clone())),
        line(&resolved("a")),
        line(&resolved("ghost")),
    ]
    .concat();
    std::fs::write(&path, &body).expect("seed");
    let ledger = Ledger::open(&path).await.expect("open");
    let entries = ledger.entries();
    let a = entries.get("a").expect("a");
    assert_eq!(a.resolved.as_deref(), Some("2026-11-23T00:00:02Z"));
    assert_eq!(a.outcome, dispatched);
    assert!(
        !entries.contains_key("ghost"),
        "a resolution alone makes no key"
    );
    drop(ledger);
    std::fs::write(&path, [body, line(&intent("a", Target::Tc, "x"))].concat()).expect("seed");
    let ledger = Ledger::open(&path).await.expect("reopen");
    assert_eq!(
        ledger.entries()["a"].resolved,
        None,
        "a retry reopens the key"
    );
}

/// Why: #12453 — the ask path reads the ledger while a handoff may hold its
/// lock or be mid-append; the read must neither wait, nor truncate a tail a
/// live writer is still finishing.
/// Test: itself.
#[tokio::test]
async fn a_snapshot_ignores_a_torn_tail_and_never_truncates() {
    let (_root, home) = home();
    let path = Ledger::path_for(&home);
    assert!(
        Ledger::snapshot(&path)
            .expect("absent")
            .entries()
            .is_empty()
    );
    std::fs::create_dir_all(home.stores_dir()).expect("stores");
    let body = format!(
        "{}{}{{\"kind\":\"done\",\"v\":1,\"ke",
        line(&intent("a", Target::Tm, "x")),
        line(&intent("b", Target::Tc, "y"))
    );
    std::fs::write(&path, &body).expect("seed");
    // Held by a "handoff": the snapshot must not wait for it.
    let held = Ledger::open(&path).await;
    let snapshot = Ledger::snapshot(&path).expect("snapshot");
    assert_eq!(snapshot.open_delegations().len(), 2);
    drop(held);
    // `open` quarantined the torn tail; reseed and check the snapshot alone.
    std::fs::write(&path, &body).expect("reseed");
    Ledger::snapshot(&path).expect("snapshot");
    assert_eq!(
        std::fs::read_to_string(&path).expect("read"),
        body,
        "never truncated"
    );
    let bad = format!("{}not json\n", line(&intent("a", Target::Tm, "x")));
    std::fs::write(&path, bad).expect("seed bad");
    assert!(matches!(
        Ledger::snapshot(&path).unwrap_err(),
        HandoffError::CorruptLedger { line: 2, .. }
    ));
}

/// #13784: a rewrite leaves exactly the kept lines, owner-only, with no
/// temporary file, and the same handle still appends to the file at the path.
/// Test: itself.
#[tokio::test]
async fn a_rewrite_keeps_only_the_named_lines() {
    use std::os::unix::fs::PermissionsExt;
    let (_root, home) = home();
    let path = Ledger::path_for(&home);
    let mut log = LockedJsonl::<LedgerRecord>::open(&path)
        .await
        .expect("open");
    for key in ["a", "b", "c"] {
        log.append(intent(key, Target::Tc, "x")).expect("append");
    }
    let keep = vec![intent("b", Target::Tc, "x")];
    log.rewrite(keep.clone()).expect("rewrite");
    assert_eq!(log.records(), keep.as_slice());
    log.append(intent("d", Target::Tc, "x")).expect("append");
    drop(log);

    let want = [line(&keep[0]), line(&intent("d", Target::Tc, "x"))].concat();
    assert_eq!(std::fs::read_to_string(&path).expect("read"), want);
    let mode = std::fs::metadata(&path).expect("meta").permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let files = std::fs::read_dir(home.stores_dir()).expect("dir").count();
    assert_eq!(files, 1, "a temporary file was left behind");
}

/// #13784: an opener that waited on the file a rewrite replaced reads, and
/// appends to, the new file; on the old one its line would be lost.
/// Test: itself.
#[test]
fn a_waiter_on_a_rewritten_file_reads_the_new_one() {
    let (_root, home) = home();
    let path = Ledger::path_for(&home);
    let mut log = LockedJsonl::<LedgerRecord>::open_blocking(&path).expect("open");
    log.append(intent("a", Target::Tc, "x")).expect("append");
    // The waiter's handle on the file that is about to be replaced.
    let old = std::fs::File::open(&path).expect("old handle");
    assert!(old.try_lock().is_err(), "the store is not locked");

    let (started, waiting) = std::sync::mpsc::channel();
    let at = path.clone();
    let waiter = std::thread::spawn(move || {
        started.send(()).expect("started");
        let mut log = LockedJsonl::<LedgerRecord>::open_blocking(&at).expect("reopen");
        log.append(intent("late", Target::Tc, "x")).expect("append");
    });
    waiting.recv().expect("the waiter started");
    log.rewrite(vec![intent("kept", Target::Tc, "x")])
        .expect("rewrite");
    drop(log);
    waiter.join().expect("waiter");

    let log = LockedJsonl::<LedgerRecord>::open_blocking(&path).expect("open");
    let want = [
        intent("kept", Target::Tc, "x"),
        intent("late", Target::Tc, "x"),
    ];
    assert_eq!(log.records(), want);
}
