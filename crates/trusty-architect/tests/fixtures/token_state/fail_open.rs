//! The Fail-Open regression of the token ledger state.
//!
//! Why: `TokenLedger::new` loaded a corrupt or unknown-version state as an
//! empty ledger, and its next save replaced the file: every stored offset
//! and row was lost. These tests use only the API that predates S2
//! (`ShadowRoot`, `TokenLedger::new`, `refresh`, `save_shadow`,
//! `try_save_shadow`), so they also compile against 1353a2b533, where
//! `a_corrupt_state_is_never_replaced` fails.
//! What: included by tests/token_state_migration.rs. To see it red, copy
//! this file to `tests/fail_open_red.rs` at 1353a2b533 and run
//! `cargo test -p trusty-architect --test fail_open_red`.
//! `a_damaged_entry_is_never_replaced` fails on 3bf22fc800 the same way
//! (a wrong-typed field read as its default, then saved over).
//! Test: `a_corrupt_state_is_never_replaced`, `a_damaged_entry_is_never_replaced`,
//! `a_failed_write_leaves_the_state`.

use std::path::Path;

use trusty_architect::tasks::track::shadow::ShadowRoot;
use trusty_architect::tasks::track::token_ledger::TokenLedger;

const NOW: f64 = 1_795_219_200.0;
const TURN: &str = r#"{"type":"assistant","timestamp":"2026-11-20T23:00:01Z","message":{"id":"m1","usage":{"input_tokens":1,"output_tokens":2}}}"#;

/// One main transcript with one turn under `base`.
fn transcript(base: &Path) {
    let p = base.join("proj").join("s1.jsonl");
    std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    std::fs::write(&p, format!("{TURN}\n")).expect("transcript");
}

/// A trial store under `root` whose token state holds `bytes`.
fn store_with(root: &Path, bytes: &[u8]) -> ShadowRoot {
    let shadow = ShadowRoot::new(root);
    std::fs::create_dir_all(shadow.dir()).expect("shadow dir");
    std::fs::write(shadow.token_state(), bytes).expect("state");
    shadow
}

/// A state the ledger cannot read stays byte for byte, through a refresh
/// that counts a turn (its throttled save) and a forced save; the forced
/// save answers the load error. Red before S2: the refresh's save replaced
/// each of these with the empty ledger plus the new turn.
#[test]
fn a_corrupt_state_is_never_replaced() {
    let cases: [(&str, &str); 5] = [
        ("truncated", r#"{"v":1,"files":{"#),
        ("not json", "garbage"),
        ("unknown version", r#"{"v":2,"files":{},"rows":{}}"#),
        ("no version", r#"{"files":{},"rows":{}}"#),
        ("files not an object", r#"{"v":1,"files":[],"rows":{}}"#),
    ];
    for (name, bytes) in cases {
        let tmp = tempfile::tempdir().expect("tmp");
        let base = tmp.path().join("tx");
        transcript(&base);
        let shadow = store_with(tmp.path(), bytes.as_bytes());
        let mut led = TokenLedger::new(&base, Some(shadow.clone()), Box::new(|| NOW));
        assert!(led.refresh(None), "{name}: the turn is counted in memory");
        led.save_shadow(true);
        let forced = led.try_save_shadow(true);
        assert!(
            forced.is_err(),
            "{name}: a forced save answers the load error"
        );
        let err = forced.err().unwrap_or_default();
        assert!(err.contains("task-tokens-state.json"), "{name}: {err}");
        assert_eq!(
            std::fs::read(shadow.token_state()).expect("state"),
            bytes.as_bytes(),
            "{name}: the state is unchanged"
        );
    }
}

/// A v1 state that parses but has a wrong-typed or missing field the
/// script reads stays byte for byte, and a forced save answers the error.
/// Red on 3bf22fc800: each field read as its default (0, null, `[]`) and
/// the refresh's save replaced the state.
#[test]
fn a_damaged_entry_is_never_replaced() {
    let ok = r#""ino":null,"kind":"main","last":[],"off":0"#;
    let entries = [
        (
            "off a string",
            r#""ino":null,"kind":"main","last":[],"off":"ten""#,
        ),
        (
            "off negative",
            r#""ino":null,"kind":"main","last":[],"off":-1"#,
        ),
        ("no ino", r#""kind":"main","last":[],"off":0"#),
        (
            "ino a string",
            r#""ino":"7","kind":"main","last":[],"off":0"#,
        ),
        ("no last", r#""ino":null,"kind":"main","off":0"#),
        (
            "mtime a string",
            r#""ino":null,"kind":"main","last":[],"mtime":"1","off":0"#,
        ),
        (
            "hi null",
            r#""hi":null,"ino":null,"kind":"main","last":[],"off":0"#,
        ),
        (
            "cur float",
            r#""cur":[1.5,"t"],"ino":null,"kind":"main","last":[],"off":0"#,
        ),
        (
            "tl entry bad",
            r#""ino":null,"kind":"main","last":[],"off":0,"tl":[[1]]"#,
        ),
        (
            "bound a string",
            r#""bound":"yes","ino":null,"kind":"sub","last":[],"off":0"#,
        ),
    ];
    let mut cases: Vec<(String, String)> = entries
        .iter()
        .map(|(name, e)| {
            let st = format!(r#"{{"files":{{"/nowhere/a.jsonl":{{{e}}}}},"rows":{{}},"v":1}}"#);
            ((*name).to_owned(), st)
        })
        .collect();
    for (name, row) in [
        ("row of strings", r#"["1",0,0,0,0,1,0]"#),
        ("row too short", "[1,2]"),
        ("row an object", "{}"),
    ] {
        let st = format!(
            r#"{{"files":{{"/nowhere/a.jsonl":{{{ok}}}}},"rows":{{"2026-11-20T23|s|t|unknown":{row}}},"v":1}}"#
        );
        cases.push((name.to_owned(), st));
    }
    for (name, bytes) in &cases {
        let tmp = tempfile::tempdir().expect("tmp");
        let base = tmp.path().join("tx");
        transcript(&base);
        let shadow = store_with(tmp.path(), bytes.as_bytes());
        let mut led = TokenLedger::new(&base, Some(shadow.clone()), Box::new(|| NOW));
        assert!(led.refresh(None), "{name}: the turn is counted in memory");
        assert!(
            led.try_save_shadow(true).is_err(),
            "{name}: the save answers the load error"
        );
        assert_eq!(
            std::fs::read(shadow.token_state()).expect("state"),
            bytes.as_bytes(),
            "{name}: the state is unchanged"
        );
    }
}

/// A save whose temp file cannot be written answers the error and leaves
/// the stored state as it was (true before S2 too).
#[test]
fn a_failed_write_leaves_the_state() {
    let tmp = tempfile::tempdir().expect("tmp");
    let base = tmp.path().join("tx");
    transcript(&base);
    let good = br#"{"files":{},"rows":{},"v":1}"#;
    let shadow = store_with(tmp.path(), good);
    let blocker = format!(
        "{}.{}.tmp",
        shadow.token_state().display(),
        std::process::id()
    );
    std::fs::create_dir_all(&blocker).expect("a directory where the temp file goes");
    let mut led = TokenLedger::new(&base, Some(shadow.clone()), Box::new(|| NOW));
    assert!(led.refresh(None));
    assert!(led.try_save_shadow(true).is_err(), "the write fails");
    assert_eq!(
        std::fs::read(shadow.token_state()).expect("state"),
        good,
        "the state is unchanged"
    );
}
