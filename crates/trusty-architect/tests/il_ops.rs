//! The `datg` verbs end to end: resolution, ids, notify, usage errors, the binary.
//!
//! Why: the golden test proves bytes for one scripted session. These tests pin the
//! behaviours it cannot: state-directory resolution through the CLI, id recycling,
//! the escalation hand-off, usage errors (exit 2, nothing written), the verbs that
//! are not ported, and that the real binary agrees with the in-process run.
//! What: one test per behaviour, all on a copy of the fixture ledger.
//! Test: `session_flag_and_state_dir_pick_the_directory`, `closed_ids_are_reused`,
//! `act_records_without_bumping_the_version`, `notify_failure_is_logged_and_not_fatal`,
//! `notify_is_skipped_loudly_without_a_command`, `frozen_clock_variable_warns_on_stderr`, `usage_errors_exit_two_and_write_nothing`,
//! `unported_verbs_are_refused`, `binary_round_trip`, `batch_input_must_be_a_list`,
//! `update_dash_relinks_a_d_or_a_item`, `stored_opts_drop_desc_and_rec_false`,
//! `readers_take_a_missing_rec_as_false`.

mod il_support;

use std::fs;

use il_support::*;
use trusty_architect::il::{Env, Json};

const NOW: i64 = 1_795_900_000;

fn v_of(dir: &std::path::Path) -> i64 {
    Json::parse(&read(dir, "state.json"))
        .unwrap()
        .i("v")
        .unwrap()
}

#[test]
fn session_flag_and_state_dir_pick_the_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("p");
    let p = project.to_str().unwrap();
    let env = Env::bare(tmp.path());
    let init = run_at(
        &[
            "datg",
            "--project",
            p,
            "--session",
            "pm-1",
            "init",
            "--code",
            "pm",
        ],
        "",
        &env,
        NOW,
    );
    assert_eq!(
        (init.code, init.stdout.as_str()),
        (0, "initialised pm\n"),
        "{}",
        init.stderr
    );
    assert!(project.join(".trusty-mpm/datg/pm-1/state.json").is_file());
    let again = run_at(
        &[
            "datg",
            "--project",
            p,
            "--session",
            "pm-1",
            "init",
            "--code",
            "pm",
        ],
        "",
        &env,
        NOW,
    );
    assert_eq!(
        (again.code, again.stderr.as_str()),
        (2, "datg: state.json exists; init refuses to overwrite\n")
    );
    let exact = tmp.path().join("exact");
    let ex = run_at(
        &[
            "datg",
            "--state-dir",
            exact.to_str().unwrap(),
            "init",
            "--code",
            "ex",
        ],
        "",
        &env,
        NOW,
    );
    assert_eq!(ex.code, 0, "{}", ex.stderr);
    assert!(exact.join("state.json").is_file());
    // $DATG_SESSION selects the per-PM directory only when it already holds a state.json.
    let via_env = env.clone().with("DATG_SESSION", "pm-1");
    let brief = run_at(
        &["datg", "--project", p, "show", "--brief"],
        "",
        &via_env,
        NOW,
    );
    assert_eq!(
        (brief.code, brief.stdout.as_str()),
        (0, "no open items\n"),
        "{}",
        brief.stderr
    );
    let bad = run_at(
        &["datg", "--project", p, "--session", "bad/name", "show"],
        "",
        &env,
        NOW,
    );
    assert_eq!(
        (bad.code, bad.stderr.as_str()),
        (2, "datg: bad session name 'bad/name'\n")
    );
}

#[test]
fn closed_ids_are_reused() {
    let tmp = tempfile::tempdir().unwrap();
    let project = project_with(tmp.path(), &fixture("base_datg"));
    let p = project.to_str().unwrap();
    let env = Env::bare(tmp.path());
    let add = |title: &str| {
        run_at(
            &[
                "datg",
                "--project",
                p,
                "add",
                "T",
                "--title",
                title,
                "--goal",
                "fx-G01",
                "--done-when",
                "x",
            ],
            "",
            &env,
            NOW,
        )
    };
    let first = add("first").stdout;
    let close = run_at(
        &[
            "datg",
            "--project",
            p,
            "close",
            first.trim(),
            "--outcome",
            "verified",
        ],
        "",
        &env,
        NOW,
    );
    assert_eq!(close.code, 0, "{}", close.stderr);
    let state = Json::parse(&read(&datg_dir(&project), "state.json")).unwrap();
    // The pointer moved past the closed id, so the next add does not recycle it yet...
    assert_ne!(add("second").stdout, first);
    // ...but an explicit id may reuse an archived one (ids cycle).
    let reuse = run_at(
        &[
            "datg",
            "--project",
            p,
            "add",
            "T",
            "--title",
            "third",
            "--goal",
            "fx-G01",
            "--done-when",
            "x",
            "--id",
            first.trim(),
        ],
        "",
        &env,
        NOW,
    );
    assert_eq!(
        reuse.stdout,
        first,
        "{} / next pointer {:?}",
        reuse.stderr,
        state.get("next").map(Json::dump)
    );
}

#[test]
fn act_records_without_bumping_the_version() {
    let tmp = tempfile::tempdir().unwrap();
    let project = project_with(tmp.path(), &fixture("base_datg"));
    let dir = datg_dir(&project);
    let (v, state) = (v_of(&dir), fs::read(dir.join("state.json")).unwrap());
    let out = run_at(
        &[
            "datg",
            "--project",
            project.to_str().unwrap(),
            "act",
            "--who",
            "w",
            "--what",
            "did a thing",
        ],
        "",
        &Env::bare(tmp.path()),
        NOW,
    );
    assert_eq!((out.code, out.stdout.as_str()), (0, "act recorded\n"));
    assert_eq!(v_of(&dir), v);
    assert_eq!(
        fs::read(dir.join("state.json")).unwrap(),
        state,
        "state.json is untouched"
    );
    assert!(
        read(&dir, "log.jsonl")
            .lines()
            .last()
            .unwrap()
            .contains("\"what\":\"did a thing\"")
    );
}

#[test]
fn notify_failure_is_logged_and_not_fatal() {
    let tmp = tempfile::tempdir().unwrap();
    let project = project_with(tmp.path(), &fixture("base_datg"));
    let dir = datg_dir(&project);
    let env = Env::bare(tmp.path()).with("DATG_NOTIFY_CMD", "/usr/bin/false");
    let out = run_at(
        &[
            "datg",
            "--project",
            project.to_str().unwrap(),
            "update",
            "fx-D01",
            "--esc",
            "architect",
        ],
        "",
        &env,
        NOW,
    );
    assert_eq!(
        (out.code, out.stdout.as_str()),
        (0, "fx-D01\n"),
        "{}",
        out.stderr
    );
    assert!(
        out.stderr
            .contains("datg: pm-notify failed for fx-D01 (exit 1"),
        "{}",
        out.stderr
    );
    let last = read(&dir, "log.jsonl").lines().last().unwrap().to_owned();
    assert!(
        last.contains("\"kind\":\"notify_failure\"")
            && last.contains("fx-D01 pm-notify failed: exit 1"),
        "{last}"
    );
    let esc = Json::parse(&read(&dir, "state.json")).unwrap();
    assert_eq!(
        esc.arr("items")
            .iter()
            .find(|i| i.s("id") == "fx-D01")
            .unwrap()
            .s("esc"),
        "architect",
        "the escalation itself is recorded"
    );
}

#[test]
fn notify_is_skipped_loudly_without_a_command() {
    let tmp = tempfile::tempdir().unwrap();
    let project = project_with(tmp.path(), &fixture("base_datg"));
    let out = run_at(
        &[
            "datg",
            "--project",
            project.to_str().unwrap(),
            "update",
            "fx-D01",
            "--esc",
            "architect",
        ],
        "",
        &Env::bare(tmp.path()),
        NOW,
    );
    assert_eq!(out.code, 0);
    assert!(
        out.stderr
            .contains("pm-notify failed for fx-D01 (DATG_NOTIFY_CMD is not set"),
        "{}",
        out.stderr
    );
    // The skip is recorded in the log like any failed notify, not only printed.
    let dir = datg_dir(&project);
    let last = read(&dir, "log.jsonl").lines().last().unwrap().to_owned();
    assert!(
        last.contains("\"kind\":\"notify_failure\"")
            && last.contains("fx-D01 pm-notify skipped: DATG_NOTIFY_CMD unset"),
        "{last}"
    );
}

#[test]
fn frozen_clock_variable_warns_on_stderr() {
    let tmp = tempfile::tempdir().unwrap();
    let project = project_with(tmp.path(), &fixture("base_datg"));
    let p = project.to_str().unwrap();
    let out = run_bin(
        &["datg", "--project", p, "show", "--brief"],
        "",
        &[],
        Some(NOW),
    );
    assert_eq!(out.code, 0);
    assert!(
        out.stderr
            .contains("warning: TRUSTY_IL_NOW is set; the clock is frozen at"),
        "{}",
        out.stderr
    );
    let live = run_bin(&["datg", "--project", p, "show", "--brief"], "", &[], None);
    assert!(!live.stderr.contains("TRUSTY_IL_NOW"), "{}", live.stderr);
}

#[test]
fn usage_errors_exit_two_and_write_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let project = project_with(tmp.path(), &fixture("base_datg"));
    let dir = datg_dir(&project);
    let before = (read(&dir, "state.json"), read(&dir, "log.jsonl"));
    let p = project.to_str().unwrap();
    let env = Env::bare(tmp.path());
    for args in [
        vec!["datg", "--project", p],
        vec!["datg", "--project", p, "add", "X", "--title", "t"],
        vec![
            "datg",
            "--project",
            p,
            "add",
            "T",
            "--rank",
            "x",
            "--title",
            "t",
        ],
        vec!["datg", "--project", p, "add", "T", "--nope"],
        vec!["datg", "--project", p, "update"],
        vec!["datg", "--project", p, "close", "fx-T01"],
        vec!["datg", "--project", p, "remind-done", "fx-T01", "x"],
        vec!["datg", "--project", p, "session", "get"],
        vec!["datg", "--project", p, "frobnicate"],
        vec!["nope"],
    ] {
        let out = run_at(&args, "", &env, NOW);
        assert_eq!(out.code, 2, "{args:?}: {}", out.stderr);
        assert!(!out.stderr.is_empty() && out.stdout.is_empty(), "{args:?}");
    }
    assert_eq!((read(&dir, "state.json"), read(&dir, "log.jsonl")), before);
}

#[test]
fn unported_verbs_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let project = project_with(tmp.path(), &fixture("base_datg"));
    let p = project.to_str().unwrap();
    for verb in ["hook", "check-dispatch", "stamp"] {
        let out = run_at(
            &["datg", "--project", p, verb],
            "{}",
            &Env::bare(tmp.path()),
            NOW,
        );
        assert_eq!(out.code, 2);
        assert!(
            out.stderr.contains(&format!("{verb} is not ported")),
            "{}",
            out.stderr
        );
    }
}

#[test]
fn batch_input_must_be_a_list() {
    let tmp = tempfile::tempdir().unwrap();
    let project = project_with(tmp.path(), &fixture("base_datg"));
    let p = project.to_str().unwrap();
    let env = Env::bare(tmp.path());
    let obj = run_at(&["datg", "--project", p, "batch"], "{}", &env, NOW);
    assert_eq!(
        (obj.code, obj.stderr.as_str()),
        (2, "datg: batch input must be a JSON list\n")
    );
    let junk = run_at(&["datg", "--project", p, "batch"], "[1", &env, NOW);
    assert!(
        junk.code == 2 && junk.stderr.contains("batch input is not JSON"),
        "{}",
        junk.stderr
    );
    let not_op = run_at(&["datg", "--project", p, "batch"], "[1]", &env, NOW);
    assert_eq!(
        (not_op.code, not_op.stderr.as_str()),
        (2, "datg: each operation must be an object\n")
    );
    let unknown = run_at(
        &["datg", "--project", p, "batch"],
        r#"[{"op":"zap"}]"#,
        &env,
        NOW,
    );
    assert_eq!(
        (unknown.code, unknown.stderr.as_str()),
        (2, "datg: unknown operation 'zap'\n")
    );
}

/// Why: #12294: ilio relinks a D/A ledger item to the surviving dashboard twin
/// with an `update` op carrying `dash` (Architect `05bfbca1fc`).
/// What: `datg batch` with that op on a copy of `base_datg`; the expected
/// stdout, stderr, exit code and stored `dash` are what `datg.py batch` printed
/// and wrote at Architect `8f07e79e0f` (`FROZEN_EPOCH=1795900000`). Before the
/// change the key was ignored: the D kept no `dash` and the T update exited 0.
/// Test: this test.
#[test]
fn update_dash_relinks_a_d_or_a_item() {
    let cases: [(&str, &str, &str, i32, Option<&str>); 5] = [
        ("fx-D02", r#"" D77 ""#, "", 0, Some("D77")),
        ("fx-A01", r#""B12""#, "", 0, Some("B12")),
        ("fx-T01", r#""D77""#, "datg: dash applies to D/A\n", 2, None),
        (
            "fx-D02",
            r#""""#,
            "datg: dash must be one line, <= 30 chars, non-empty (got 0)\n",
            2,
            None,
        ),
        (
            "fx-D02",
            r#""xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx""#,
            "datg: dash must be one line, <= 30 chars, non-empty (got 31)\n",
            2,
            None,
        ),
    ];
    for (id, dash, stderr, code, stored) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let project = project_with(tmp.path(), &fixture("base_datg"));
        let p = project.to_str().unwrap();
        let env = Env::bare(tmp.path());
        let ops = format!(r#"[{{"op": "update", "id": "{id}", "dash": {dash}}}]"#);
        let out = run_at(&["datg", "--project", p, "batch"], &ops, &env, NOW);
        let stdout = if code == 0 {
            format!("{id}\n")
        } else {
            String::new()
        };
        assert_eq!(
            (out.stdout.as_str(), out.stderr.as_str(), out.code),
            (stdout.as_str(), stderr, code),
            "{id} dash={dash}"
        );
        let dir = datg_dir(&project);
        let st = Json::parse(&read(&dir, "state.json")).unwrap();
        let item = st
            .arr("items")
            .iter()
            .chain(st.arr("tasks"))
            .find(|o| o.s("id") == id);
        assert_eq!(
            item.and_then(|o| o.get("dash")).and_then(Json::as_str),
            stored,
            "{id} dash={dash}"
        );
        assert_eq!(v_of(&dir), if code == 0 { 26 } else { 25 }, "{id}");
    }
}

#[test]
fn binary_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("p");
    let p = project.to_str().unwrap();
    let run = |args: &[&str], stdin: &str| run_bin(args, stdin, &[], Some(NOW));
    let a = run(&["datg", "--project", p, "init", "--code", "bn"], "");
    assert_eq!(
        (a.code, a.stdout.as_str()),
        (0, "initialised bn\n"),
        "{}",
        a.stderr
    );
    let g = run(
        &["datg", "--project", p, "add", "G", "--title", "Goal one"],
        "",
    );
    assert_eq!(g.stdout, "bn-G01\n");
    let t = run(
        &[
            "datg",
            "--project",
            p,
            "add",
            "T",
            "--title",
            "Do it",
            "--goal",
            "bn-G01",
            "--done-when",
            "done",
        ],
        "",
    );
    assert_eq!(t.stdout, "bn-T01\n");
    let digest = run(&["datg", "--project", p, "digest", "--no-log"], "");
    assert!(
        digest
            .stdout
            .starts_with("IL DIGEST bn (bn) v3 written_at=2026-11-28T21:06Z IL=fresh"),
        "{}",
        digest.stdout
    );
    let fresh = run_bin(&["datg", "--project", p, "fresh"], "", &[], Some(NOW + 30));
    assert_eq!((fresh.code, fresh.stdout.starts_with("fresh: ")), (0, true));
    let ilio = run_bin(&["ilio", "check"], "x", &[("ILIO_PROJECT", p)], Some(NOW));
    assert_eq!(
        (ilio.code, ilio.stdout.as_str()),
        (
            1,
            "IL-REJECT NO-BLOCK il: end the turn with one ```il fenced block\n"
        )
    );
    let usage = run(&[], "");
    assert_eq!(usage.code, 2);
    // The same session in process gives the same bytes.
    let tmp2 = tempfile::tempdir().unwrap();
    let p2 = tmp2.path().join("p");
    let env = Env::bare(tmp2.path());
    let q = p2.to_str().unwrap();
    run_at(
        &["datg", "--project", q, "init", "--code", "bn"],
        "",
        &env,
        NOW,
    );
    run_at(
        &["datg", "--project", q, "add", "G", "--title", "Goal one"],
        "",
        &env,
        NOW,
    );
    run_at(
        &[
            "datg",
            "--project",
            q,
            "add",
            "T",
            "--title",
            "Do it",
            "--goal",
            "bn-G01",
            "--done-when",
            "done",
        ],
        "",
        &env,
        NOW,
    );
    assert_eq!(
        read(&datg_dir(&project), "state.json"),
        read(&datg_dir(&p2), "state.json")
    );
    assert_eq!(
        read(&datg_dir(&project), "log.jsonl"),
        read(&datg_dir(&p2), "log.jsonl")
    );
}

/// `datg batch` adding one D on a copy of `base_datg`; the project dir and the item written.
fn add_d_with_opts(tmp: &std::path::Path, opts: &str) -> (std::path::PathBuf, Json) {
    let project = project_with(tmp, &fixture("base_datg"));
    let env = Env::bare(tmp);
    let ops = format!(
        r#"[{{"op": "add", "kind": "D", "title": "Pick a path", "goal": "fx-G01", "opts": {opts}}}]"#
    );
    let out = run_at(
        &["datg", "--project", project.to_str().unwrap(), "batch"],
        &ops,
        &env,
        NOW,
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    let st = Json::parse(&read(&datg_dir(&project), "state.json")).unwrap();
    let item = st
        .arr("items")
        .iter()
        .find(|i| i.s("title") == "Pick a path")
        .cloned()
        .unwrap();
    (project, item)
}

/// Why: #12294: ledger size; a stored option is `{l}` or `{l, rec: true}` (Architect `06fd9c9f8e`).
/// What: a batch add whose options carry `desc` and `rec: false` stores neither, as
/// `datg.py` at that freeze does; options already in the ledger keep both, because
/// only `_check_opts` (a new item) slims them. Fails on the pre-change port, which
/// stored the options as given.
/// Test: this test.
#[test]
fn stored_opts_drop_desc_and_rec_false() {
    let tmp = tempfile::tempdir().unwrap();
    let opts = r#"[{"l": "A", "desc": "Do it now and watch CI.", "rec": true},
        {"l": "B", "desc": "Wait for the gate.", "rec": false}]"#;
    let (project, item) = add_d_with_opts(tmp.path(), opts);
    let want = Json::parse(r#"[{"l":"A","rec":true},{"l":"B"}]"#).unwrap();
    assert_eq!(item.get("opts"), Some(&want));
    let text = read(&datg_dir(&project), "state.json");
    assert!(!text.contains("\"desc\""), "{text}");
    let base = Json::parse(&read(&fixture("base_datg"), "state.json")).unwrap();
    let st = Json::parse(&text).unwrap();
    let mut old_rec_false = 0;
    for b in base.arr("items") {
        let Some(now) = st.arr("items").iter().find(|i| i.s("id") == b.s("id")) else {
            continue;
        };
        assert_eq!(now.get("opts"), b.get("opts"), "{}", b.s("id"));
        old_rec_false += b
            .arr("opts")
            .iter()
            .filter(|o| o.get("rec") == Some(&Json::Bool(false)))
            .count();
    }
    assert!(
        old_rec_false > 0,
        "no old-format option was kept to compare"
    );
}

/// Why: #12294: a slimmed option has no `rec`, which every reader takes as false.
/// What: `datg digest` names the one `rec: true` option of an item whose other
/// option has no `rec`, as `test_readers_take_a_missing_rec_as_false` pins for the Python.
/// Test: this test.
#[test]
fn readers_take_a_missing_rec_as_false() {
    let tmp = tempfile::tempdir().unwrap();
    let (project, item) = add_d_with_opts(tmp.path(), r#"[{"l": "A"}, {"l": "B", "rec": true}]"#);
    let env = Env::bare(tmp.path());
    let p = project.to_str().unwrap();
    let args = [
        "datg",
        "--project",
        p,
        "digest",
        "--no-log",
        "--max-tokens",
        "3000",
    ];
    let out = run_at(&args, "", &env, NOW + 60);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let line = format!("  {} [open] Pick a path | rec: B", item.s("id"));
    assert!(out.stdout.lines().any(|l| l == line), "{}", out.stdout);
}
