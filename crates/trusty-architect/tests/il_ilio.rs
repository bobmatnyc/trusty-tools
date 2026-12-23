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
//! `apply_new_detail_escapes_and_the_fenced_command_hint`,
//! `new_d_ledger_opts_keep_label_and_rec_true_only` (#12294), and the #13005 reject cases
//! (`check_prints_every_grammar_reject_and_the_planning_lines`, `dry_run_refusals_report_through_the_reject_path`,
//! `rejects_are_logged_to_metrics`, `a_repeated_field_is_labelled`,
//! `a_block_option_with_a_semicolon_or_alone_is_refused`, `a_length_refusal_is_classed_long`,
//! `a_3k_session_record_is_accepted`, `a_dashboard_refusal_writes_nothing`;
//! `tests/fixtures/il/generate_13005.py`).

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

/// The text `generate_13005.py` writes for its `big` state: `base_datg` with a parked
/// padding goal inserted before the `]` that closes `"goals"`.
fn big_state() -> String {
    let base = read(&fixture("base_datg"), "state.json");
    let at = base.find("\"goals\":[").unwrap();
    let at = at + base[at..].find(']').unwrap();
    let pad = format!(
        "{{\"id\":\"fx-G0z\",\"rank\":9,\"title\":\"Padding goal\",\"finish\":\"{}\",\"status\":\"parked\",\"maps\":\"\"}}",
        "f".repeat(66_000)
    );
    format!("{},{pad}{}", &base[..at], &base[at..])
}

/// The text `generate_13005.py` writes for its `session3k` state: `base_datg` with twelve
/// 200-character refs inserted after the session's one `spec` ref (about 3 KB of session).
fn session_3k_state() -> String {
    let base = read(&fixture("base_datg"), "state.json");
    let spec = r#"{"key":"spec","value":"local/briefs/spec.md"}"#;
    let at = base.find(spec).unwrap() + spec.len();
    let pad: String = (0..12)
        .map(|i| format!(r#",{{"key":"p{i:02}","value":"{}"}}"#, "v".repeat(200)))
        .collect();
    format!("{}{pad}{}", &base[..at], &base[at..])
}

/// Why: #13005 pins each reject difference on what `ilio.py` printed at the freeze.
/// What: replays every case of `reject_parity_13005.json` tagged `gap`, each on a fresh
/// rig, and collects one line per step whose stdout or exit code (and, with `metrics`,
/// whose `metrics.jsonl`) differs from the recording.
fn replay_13005(gap: i64, metrics: bool) -> Vec<String> {
    let doc: serde_json::Value =
        serde_json::from_str(&read(&fixture("."), "reject_parity_13005.json")).unwrap();
    let mut bad = Vec::new();
    let mut seen = 0;
    for (name, case) in doc["cases"].as_object().unwrap() {
        if case["gap"].as_i64() != Some(gap) {
            continue;
        }
        seen += 1;
        let r = rig();
        if case["state"] == "big" {
            fs::write(datg_dir(&r.project).join("state.json"), big_state()).unwrap();
        }
        if case["state"] == "session3k" {
            fs::write(datg_dir(&r.project).join("state.json"), session_3k_state()).unwrap();
        }
        for (n, s) in case["steps"].as_array().unwrap().iter().enumerate() {
            let (verb, text, at) = (
                s[0].as_str().unwrap(),
                s[1].as_str().unwrap(),
                s[2].as_i64().unwrap(),
            );
            let out = run_at(&["ilio", verb], text, &r.env, at);
            let got = (out.stdout.as_str(), i64::from(out.code));
            let want = (s[3].as_str().unwrap(), s[4].as_i64().unwrap());
            if got != want {
                bad.push(format!(
                    "{name} step {n}: got {got:?}\n   want {want:?}\n   stderr {:?}",
                    out.stderr
                ));
            }
            if metrics {
                let have = fs::read_to_string(r.ilio.join("metrics.jsonl")).ok();
                if have.as_deref() != s[5].as_str() {
                    bad.push(format!(
                        "{name} step {n}: metrics.jsonl {have:?}\n   want {:?}",
                        s[5]
                    ));
                }
            }
        }
    }
    assert!(seen > 0, "no #13005 case for gap {gap}");
    bad
}

/// Why: #13005 gap 1: `ilio.py` prints every grammar reject and then the planning
/// lines (`check_all`), not only the first grammar reject.
/// What: the gap-1 cases of `reject_parity_13005.json` (`generate_13005.py`, freeze `8f07e79e0f`).
/// Test: this test.
#[test]
fn check_prints_every_grammar_reject_and_the_planning_lines() {
    let bad = replay_13005(1, false);
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Why: #13005 gap 2: the dry run of the apply path (datg's own field and owner-text
/// checks, then the commit on a copy of the ledger) refuses through `IL-REJECT`, rc 1.
/// What: the gap-2 cases: a bare command in a D detail (check), a command in an A title
/// (apply), a state over the 64 KiB bar (check, then apply), and a D with two or no
/// recommended options (`DASH`, check then apply).
/// Test: this test.
#[test]
fn dry_run_refusals_report_through_the_reject_path() {
    let bad = replay_13005(2, false);
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Why: #13005: a `DASH` refusal of `apply` leaves the ledger as it was, as `ilio.py`
/// refuses before `dashboard_create` and `write_ops_ev`.
/// What: the `apply --no-dashboard` step (the flag the Python caller passes, `mod.rs`)
/// of `new_d_two_recommended` and `new_d_no_recommended` exits 1 with an
/// `IL-REJECT DASH new:` line and `state.json` is byte-for-byte unchanged.
/// Test: this test.
#[test]
fn a_dashboard_refusal_writes_nothing() {
    let doc: serde_json::Value =
        serde_json::from_str(&read(&fixture("."), "reject_parity_13005.json")).unwrap();
    for name in ["new_d_two_recommended", "new_d_no_recommended"] {
        let r = rig();
        let state = datg_dir(&r.project).join("state.json");
        let before = fs::read(&state).unwrap();
        let step = &doc["cases"][name]["steps"][1];
        assert_eq!(step[0], "apply", "{name}");
        // #13005: without the flag the port refuses every D before writing, so only
        // `--no-dashboard` shows whether the DASH reject stops the write.
        let out = run_at(
            &["ilio", "apply", "--no-dashboard"],
            step[1].as_str().unwrap(),
            &r.env,
            step[2].as_i64().unwrap(),
        );
        let wrote = fs::read(&state).unwrap() != before;
        assert_eq!(
            (out.code, wrote),
            (1, false),
            "{name}: exit {} wrote={wrote} stdout {:?} stderr {:?}",
            out.code,
            out.stdout,
            out.stderr
        );
        assert!(
            out.stdout.starts_with("IL-REJECT DASH new: "),
            "{name}: {}",
            out.stdout
        );
    }
}

/// Why: #13005 gap 3: `ilio.py` writes one `reject` metrics row per reject line of
/// `check` and `apply`, so rejects per day can be counted.
/// What: the gap-3 case; after each step `metrics.jsonl` equals the recording.
/// Test: this test.
#[test]
fn rejects_are_logged_to_metrics() {
    let bad = replay_13005(3, true);
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Why: #13005 gap 4: a field that repeats names its line, `pct[2]`, as `ilio.py` does.
/// What: the gap-4 cases.
/// Test: this test.
#[test]
fn a_repeated_field_is_labelled() {
    let bad = replay_13005(4, false);
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Why: #13005 gap 6: datg's `_check_opts` refuses a label with `;` and a single option;
/// through a block line that is `IL-REJECT OPTS new: ...`.
/// What: the gap-6 cases (the datg CLI side is pinned by `golden_steps_match_python_byte_for_byte`).
/// Test: this test.
#[test]
fn a_block_option_with_a_semicolon_or_alone_is_refused() {
    let bad = replay_13005(6, false);
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Why: #13005 gap 7: a datg length refusal (`<name> must be ... <= N chars (got M)`)
/// is `LONG <field>: <got> > <cap>`, as `ilio.py` `_problem` (`LIM_MSG`) classes it.
/// What: the gap-7 cases: `remaining`, an `act:` goal and a `new:` done_when over their caps.
/// Test: this test.
#[test]
fn a_length_refusal_is_classed_long() {
    let bad = replay_13005(7, false);
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Why: #13005 fix round: the dry run now reaches datg's session cap, and the freeze's
/// cap is 8192 B (D9v), so a session record of about 3 KB must pass `check` and `apply`.
/// What: the `session_record_3k_accepted` case (`generate_13005.py`, `session3k` state).
/// Test: this test.
#[test]
fn a_3k_session_record_is_accepted() {
    let bad = replay_13005(8, false);
    assert!(bad.is_empty(), "{}", bad.join("\n"));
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
    // #12294: the ledger stores no desc and no rec:false (Architect 06fd9c9f8e).
    assert_eq!(
        d.get("opts").unwrap().dump(),
        r#"[{"l":"Fast","rec":true},{"l":"Slow"}]"#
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
        r#"[{"l":"yes","rec":true},{"l":"no"}]"#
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
/// expected text is what `ilio.py` printed at the Architect baseline `57cb71a473`; #12294: the row
/// is `ilio.log_warnings` at `8f07e79e0f` (one per block), and a second `check` adds none.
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
    // #12294: one row per block, keyed by its hash (Architect d6e298de5f; `ilio.log_warnings` at 8f07e79e0f).
    let want = "{\"ts\": \"2026-11-28T21:06:40Z\", \"event\": \"warn\", \"verb\": \"check\", \"session\": \"tm-architect\", \
         \"valid\": true, \"code\": \"LONG\", \"field\": \"next\", \"lines\": [\"next\"], \"block\": \"e95d130ee946d708\", \
         \"chars\": 339, \"fields\": 4}\n";
    assert_eq!(rows, want);
    // #12294: a second verb on the same block warns on stderr but logs no second row.
    let again = run_at(&["ilio", "check"], &block(300), &r.env, NOW);
    assert_eq!(again.stderr, "IL-WARN LONG next: 300 > 240\n");
    let rows = fs::read_to_string(r.ilio.join("metrics.jsonl")).unwrap();
    assert_eq!(rows, want);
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
/// detail goes to the dashboard item only). A command in an A title is refused by the dry run,
/// exit 1 with an `IL-REJECT` line, as the Python refuses it (#13005).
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
    // #13005: the dry run refuses it as the Python does (rc 1, IL-REJECT on stdout; case new_a_command_in_title_apply).
    assert_eq!(refused.code, 1, "{}", refused.stderr);
    assert_eq!(
        refused.stdout,
        "IL-REJECT APPLY new: title holds a command outside a copy block: \"Run: cargo test -p widget first\" (put it alone in a ``` fenced block); in a new: line ~~~ is a fence, backslash-n a newline\n"
    );
    assert_eq!(
        fs::read(dir.join("state.json")).unwrap(),
        before,
        "nothing written"
    );
}

/// Why: #12294: ledger size; the ledger item keeps `l` and `rec: true` only, while the
/// dashboard item still gets each `desc` from the in-flight op (Architect `06fd9c9f8e`).
/// What: the planned `new: D` op keeps every `desc` and `rec` (what `dashboard_doc` reads);
/// `apply --no-dashboard` stores `[{"l":"Wait"},{"l":"Ship it","rec":true}]`, as
/// `test_new_d_ledger_opts_keep_label_and_rec_true_only` pins for the Python. Fails on the
/// pre-change port, which stored the planned options unchanged.
/// Test: this test.
#[test]
fn new_d_ledger_opts_keep_label_and_rec_true_only() {
    let r = rig();
    let dir = datg_dir(&r.project);
    let detail = "First sentence of the context is here.\\nSecond sentence carries more of the detail.\\n~~~\\nsample output line\\n~~~\\nThird sentence closes the paragraph for the rule.";
    let block = format!(
        "```il\ntask: fx-T01\ndone: asked\npct: 20\nnew: D \"Pick\" detail=\"{detail}\" opts \"Wait :: Hold until the gate clears.\"|\"Ship it :: Merge now and watch CI.\"*\nnext: wait\n```\n"
    );
    let st = Json::parse(&read(&dir, "state.json")).unwrap();
    let planned =
        trusty_architect::il::ilio::apply::plan(&block, &st, "tm-architect", NOW, true).unwrap();
    assert!(planned.problems.is_empty(), "{:?}", planned.problems);
    let op = planned.ops.iter().find(|o| o.s("title") == "Pick").unwrap();
    let in_flight = Json::parse(
        r#"[{"l":"Wait","desc":"Hold until the gate clears.","rec":false},{"l":"Ship it","desc":"Merge now and watch CI.","rec":true}]"#,
    )
    .unwrap();
    assert_eq!(op.get("opts"), Some(&in_flight));
    let ok = run_at(&["ilio", "apply", "--no-dashboard"], &block, &r.env, NOW);
    assert_eq!(ok.code, 0, "{}", ok.stderr);
    let st = Json::parse(&read(&dir, "state.json")).unwrap();
    let d = st
        .arr("items")
        .iter()
        .find(|i| i.s("title") == "Pick")
        .unwrap();
    let stored = Json::parse(r#"[{"l":"Wait"},{"l":"Ship it","rec":true}]"#).unwrap();
    assert_eq!(d.get("opts"), Some(&stored));
}
