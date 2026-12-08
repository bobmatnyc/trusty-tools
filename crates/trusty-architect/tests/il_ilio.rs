//! `ilio` beyond the golden steps: more `check` blocks, D/A items, collapse refusals.
//!
//! Why: `tests/il_golden.rs` replays one scripted session. These tests cover the
//! block grammar on cases the script does not reach (the table is the Python's own
//! output, `tests/fixtures/il/generate_checks.py`) and the arms that exist only in the
//! port: the dashboard boundary of `apply`, a missing `ILIO_PROJECT`, and the
//! collapse invariant.
//! What: table-driven `check`, `apply` with and without `--no-dashboard`, collapse
//! against a `last-apply.json` newer than the session record, and a dry run.
//! Test: `check_matches_python_on_more_blocks`, `apply_matches_python_on_more_blocks`,
//! `apply_new_decision_and_action_need_the_dashboard_flag`,
//! `collapse_refuses_a_stale_session_record`, `collapse_dry_run_writes_no_epoch`,
//! `ilio_needs_a_project`, `ilio_check_warns_on_a_long_line_and_refuses_over_400`,
//! `apply_new_detail_escapes_and_the_fenced_command_hint`.

mod il_support;

use std::fs;
use std::path::PathBuf;

use il_support::*;
use trusty_architect::il::{Env, Json};

const NOW: i64 = 1_795_900_000;

struct Rig {
    _tmp: tempfile::TempDir,
    project: PathBuf,
    ilio: PathBuf,
    env: Env,
}

fn rig() -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let project = project_with(tmp.path(), &fixture("base_datg"));
    let ilio = tmp.path().join("ilio");
    fs::create_dir_all(&ilio).unwrap();
    fs::copy(fixture("ilio/r-library.json"), ilio.join("r-library.json")).unwrap();
    let env = Env::bare(tmp.path())
        .with("ILIO_PROJECT", project.to_str().unwrap())
        .with("ILIO_DIR", ilio.to_str().unwrap())
        .with("ILIO_WHO", "tm-architect");
    Rig {
        _tmp: tmp,
        project,
        ilio,
        env,
    }
}

#[test]
fn check_matches_python_on_more_blocks() {
    let r = rig();
    let cases: serde_json::Value =
        serde_json::from_str(&read(&fixture("."), "check_cases.json")).unwrap();
    for (name, v) in cases.as_object().unwrap() {
        let (text, stdout, code) = (
            v[0].as_str().unwrap(),
            v[1].as_str().unwrap(),
            v[2].as_i64().unwrap(),
        );
        let out = run_at(&["ilio", "check"], text, &r.env, NOW);
        assert_eq!(
            (out.stdout.as_str(), i64::from(out.code)),
            (stdout, code),
            "{name}"
        );
    }
}

/// Why: `apply` refuses a block line with `IL-REJECT <code> <field>` on stdout and exit 1,
/// and an unchanged `pct` passes while the task keeps a stored `remaining` (#12294).
/// What: each case of `apply_cases.json` replays its `ilio apply` blocks in order on a
/// fresh copy of `base_datg`; stdout and the exit code are what `ilio.py` printed at the
/// Architect freeze `2b2096bf06` (`tests/fixtures/il/generate_checks.py`).
/// Test: this test.
#[test]
fn apply_matches_python_on_more_blocks() {
    let cases: serde_json::Value =
        serde_json::from_str(&read(&fixture("."), "apply_cases.json")).unwrap();
    for (name, seq) in cases.as_object().unwrap() {
        let r = rig();
        for (n, v) in seq.as_array().unwrap().iter().enumerate() {
            let (text, stdout, code) = (
                v[0].as_str().unwrap(),
                v[1].as_str().unwrap(),
                v[2].as_i64().unwrap(),
            );
            let at = NOW + 60 * i64::try_from(n).unwrap();
            let out = run_at(&["ilio", "apply"], text, &r.env, at);
            assert_eq!(
                (out.stdout.as_str(), i64::from(out.code)),
                (stdout, code),
                "{name} block {n}: {}",
                out.stderr
            );
        }
    }
}

#[test]
fn apply_new_decision_and_action_need_the_dashboard_flag() {
    let r = rig();
    let dir = datg_dir(&r.project);
    let detail = "This is the first sentence of the plain context. Here is the second sentence with more words in it. \
                  And a third sentence closes the paragraph so the rule is met.";
    let block = format!(
        "```il\ntask: fx-T01\ndone: asked\npct: 20\nnew: D \"Which way now?\" detail=\"{detail}\" opts \"Fast :: ship it this week with the shortcut\"*|\"Slow :: do it properly next month\"\nnew: A \"Bob: approve it\" opts yes*|no\nnext: wait\n```\n"
    );
    let before = fs::read(dir.join("state.json")).unwrap();
    let refused = run_at(&["ilio", "apply"], &block, &r.env, NOW);
    assert_eq!(refused.code, 2);
    assert!(
        refused.stderr.contains("needs a dashboard item first")
            && refused.stderr.starts_with("ilio: "),
        "{}",
        refused.stderr
    );
    assert_eq!(
        fs::read(dir.join("state.json")).unwrap(),
        before,
        "refused before any write"
    );
    let ok = run_at(&["ilio", "apply", "--no-dashboard"], &block, &r.env, NOW);
    assert_eq!(
        (ok.code, ok.stdout.as_str()),
        (0, "wrote 4 op(s)\n"),
        "{}",
        ok.stderr
    );
    let st = Json::parse(&read(&dir, "state.json")).unwrap();
    let d = st
        .arr("items")
        .iter()
        .find(|i| i.s("title") == "Which way now?")
        .unwrap();
    assert_eq!(
        d.get("opts").unwrap().dump(),
        r#"[{"l":"Fast","desc":"ship it this week with the shortcut","rec":true},{"l":"Slow","desc":"do it properly next month","rec":false}]"#
    );
    assert!(
        d.get("dash").is_none(),
        "no dashboard link without the dashboard store"
    );
    let a = st
        .arr("items")
        .iter()
        .find(|i| i.s("title") == "Bob: approve it")
        .unwrap();
    assert_eq!(
        a.get("opts").unwrap().dump(),
        r#"[{"l":"yes","rec":true},{"l":"no","rec":false}]"#
    );
    let again = run_at(
        &["ilio", "apply", "--no-dashboard"],
        &block.replace("pct: 20", "pct: 25"),
        &r.env,
        NOW + 60,
    );
    assert_eq!(
        again.stdout, "wrote 2 op(s)\n",
        "the same new lines add nothing the second time: {}",
        again.stderr
    );
}

#[test]
fn collapse_refuses_a_stale_session_record() {
    let r = rig();
    fs::write(r.ilio.join("last-apply.json"), "{\"epoch\": 9999999999}").unwrap();
    let dir = datg_dir(&r.project);
    let before = fs::read(dir.join("state.json")).unwrap();
    let out = run_at(&["ilio", "collapse", "--dry-run"], "", &r.env, NOW);
    assert_eq!(out.code, 1);
    assert!(
        out.stdout
            .starts_with("INVARIANT FAILED: session record older than the last applied turn"),
        "{}",
        out.stdout
    );
    assert_eq!(fs::read(dir.join("state.json")).unwrap(), before);
    assert!(!r.ilio.join("epoch.json").exists());
}

#[test]
fn collapse_dry_run_writes_no_epoch() {
    let r = rig();
    let out = run_at(&["ilio", "collapse", "--dry-run"], "", &r.env, NOW);
    assert_eq!(
        (out.code, out.stdout.starts_with("invariant ok: ")),
        (0, true),
        "{}",
        out.stdout
    );
    assert!(!r.ilio.join("epoch.json").exists());
    let real = run_at(&["ilio", "collapse"], "", &r.env, NOW);
    assert_eq!(real.code, 0, "{}", real.stderr);
    assert!(read(&r.ilio, "epoch.json").starts_with("{\"epoch\": 1, \"at\": "));
}

#[test]
fn ilio_needs_a_project() {
    let tmp = tempfile::tempdir().unwrap();
    let out = run_at(&["ilio", "table"], "", &Env::bare(tmp.path()), NOW);
    assert_eq!(out.code, 2);
    assert!(
        out.stderr.contains("ILIO_PROJECT is not set"),
        "{}",
        out.stderr
    );
    let missing = run_at(
        &["ilio", "table"],
        "",
        &Env::bare(tmp.path()).with("ILIO_PROJECT", tmp.path().to_str().unwrap()),
        NOW,
    );
    assert_eq!(missing.code, 2);
    assert!(
        missing.stderr.contains("state.json missing; run init"),
        "{}",
        missing.stderr
    );
}

/// Why: #12502: a 241-400 character IL line is accepted with an `IL-WARN LONG`
/// stderr line and a `warn` metrics row; only a line over 400 is refused.
/// What: `ilio check` on a `next:` line of 300 and of 401 characters; the
/// expected text is what `ilio.py` printed at the Architect baseline `57cb71a473`.
/// Test: this test.
#[test]
fn ilio_check_warns_on_a_long_line_and_refuses_over_400() {
    let r = rig();
    let block = |n: usize| {
        format!(
            "```il\ntask: fx-T01\ndone: x\npct: 1\nnext: {}\n```\n",
            "n".repeat(n - 6)
        )
    };
    let warn = run_at(&["ilio", "check"], &block(300), &r.env, NOW);
    assert_eq!(
        (warn.stdout.as_str(), warn.stderr.as_str(), warn.code),
        ("OK\n", "IL-WARN LONG next: 300 > 240\n", 0)
    );
    let rows = fs::read_to_string(r.ilio.join("metrics.jsonl")).unwrap();
    assert_eq!(
        rows,
        "{\"ts\": \"2026-11-28T21:06:40Z\", \"event\": \"warn\", \"verb\": \"check\", \"session\": \"tm-architect\", \
         \"valid\": true, \"code\": \"LONG\", \"field\": \"next\", \"chars\": 339, \"fields\": 4}\n"
    );
    let refused = run_at(&["ilio", "check"], &block(401), &r.env, NOW);
    assert_eq!(
        (
            refused.stdout.as_str(),
            refused.stderr.as_str(),
            refused.code
        ),
        ("IL-REJECT LONG next: 401 > 400\n", "", 1)
    );
}

/// Why: a one-line `new:` carries a multi-line D detail, and a command in an owner item is refused (#12294).
/// What: `ilio.py` `plan_new` at the Architect freeze `2b2096bf06` turns a backslash-n in `detail=`
/// into a newline and `~~~` into a code fence before the D rules run; the planned op's detail is
/// the Python's own (`plan_block`). The sentences of this detail count only after the conversion,
/// so the apply passes only with it. The ledger item keeps no detail, as the Python's does (the
/// detail goes to the dashboard item only). The refusal of a command in an A title is the port's
/// write-time one (#13005).
/// Test: this test; `check_matches_python_on_more_blocks` (case new_d_detail_escapes).
#[test]
fn apply_new_detail_escapes_and_the_fenced_command_hint() {
    let r = rig();
    let dir = datg_dir(&r.project);
    let detail = "First sentence of the context is here.\\nSecond sentence carries more of the detail.\\n~~~\\nsample output line\\n~~~\\nThird sentence closes the paragraph for the rule.";
    let block = format!(
        "```il\ntask: fx-T01\ndone: asked\npct: 20\nnew: D \"Which output format?\" detail=\"{detail}\" opts \"Plain :: keep it short\"*|\"Rich :: add colour\"\nnext: wait\n```\n"
    );
    let st = Json::parse(&read(&dir, "state.json")).unwrap();
    let planned =
        trusty_architect::il::ilio::apply::plan(&block, &st, "tm-architect", NOW, true).unwrap();
    assert!(planned.problems.is_empty(), "{:?}", planned.problems);
    let op = planned
        .ops
        .iter()
        .find(|o| o.s("title") == "Which output format?")
        .unwrap();
    assert_eq!(
        op.s("detail"),
        "First sentence of the context is here.\nSecond sentence carries more of the detail.\n```\nsample output line\n```\nThird sentence closes the paragraph for the rule."
    );
    let ok = run_at(&["ilio", "apply", "--no-dashboard"], &block, &r.env, NOW);
    assert_eq!(ok.code, 0, "{}", ok.stderr);
    let st = Json::parse(&read(&dir, "state.json")).unwrap();
    let d = st
        .arr("items")
        .iter()
        .find(|i| i.s("title") == "Which output format?")
        .unwrap();
    assert!(d.get("detail").is_none(), "the ledger item keeps no detail");
    let before = fs::read(dir.join("state.json")).unwrap();
    let cmd = "```il\ntask: fx-T01\ndone: asked again\npct: 25\nnew: A \"Run: cargo test -p widget first\" opts yes*|no\nnext: wait\n```\n";
    let refused = run_at(&["ilio", "apply", "--no-dashboard"], cmd, &r.env, NOW + 60);
    // See #13005: the Python refuses at planning time (rc 1, IL-REJECT on stdout)
    assert_eq!(refused.code, 2, "{}", refused.stdout);
    assert_eq!(
        refused.stderr,
        "ilio: title holds a command outside a copy block: \"Run: cargo test -p widget first\" (put it alone in a ``` fenced block); in a new: line ~~~ is a fence, backslash-n a newline\n"
    );
    assert_eq!(
        fs::read(dir.join("state.json")).unwrap(),
        before,
        "nothing written"
    );
}
