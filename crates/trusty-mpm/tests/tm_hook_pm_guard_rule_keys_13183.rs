//! End-to-end proof of the `[pm_guard.rules] secrets` key (#13183).
//!
//! Why: the key must reach the hook through the real config reader, on the
//! guarded path and under `TRUSTY_MPM_PM_UNRESTRICTED`, which returns before
//! every rule but the floors. Only the built binary proves both.
//! What: the #8878 harness (`tm hook --pm-guard`, a scratch `$HOME`, an
//! unreachable daemon). With `secrets = false` in the scratch
//! `config.toml`, the cited false positives from #10567 and #12361 (GP-007
//! script-body refusals and a GP-056 computed command) run; a credential
//! print, a launchd plist read, a nested dump, a `cat` of the project's local
//! env file (`ENV_LOCAL`), a `Read` of `.env` and the GP-016, GP-008, GP-006
//! and GP-005 fixtures still refuse.
//! With no key, a `true` key or an unparseable file, the GP-056 row still
//! refuses; the key in the project's `.trusty-mpm.toml` lifts nothing.
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_pm_guard_rule_keys_13183::`.

use trusty_common::install_paths::MPM_DIR_NAME;

use crate::tm_hook_pm_guard_trust_anchor_8878::{Fixture, bash_payload, run};

/// No bypass, and `TRUSTY_MPM_PM_UNRESTRICTED=1`.
const PATHS: [Option<(&str, &str)>; 2] = [None, Some(("TRUSTY_MPM_PM_UNRESTRICTED", "1"))];

/// The cited false positives the key lifts, each a command that reads no
/// credential (#13183): #12361 refusal 2 (computed script path), #10567 (a
/// body the parser cannot read) and the #10567 computed `sh -c` word.
const LIFTED: [(&str, &str); 3] = [
    ("python3 -I $D/scan.py", "GP-007"),
    // #10567: P4 released scripts/package_content.sh (line 42 comment ending in a backslash); fixture now synthetic
    ("bash unparsed.sh", "GP-007"),
    (
        "S=/some/literal/path; nohup sh -c \"$S/gate-log --tag x\"",
        "GP-056",
    ),
];

/// The project's local env file, spelled with its leading quote so the
/// public-leak scan reads it as a file name, not a host name.
const ENV_LOCAL: &str = ".env.local";

/// `cat` of [`ENV_LOCAL`]; `concat!` keeps it usable in a `const` array.
const CAT_ENV_LOCAL: &str = concat!("cat ", ".env.local");

/// GP-007 checks the key keeps: a credential print, a launchd plist read and
/// a nested dump, inline and in a script body, and a secret file the command
/// names.
const KEPT: [&str; 7] = [
    "security find-generic-password -s fake-svc -a fake-acct -w | head -c 50",
    "bash cred.sh",
    "cat ~/Library/LaunchAgents/*.plist",
    "bash plist.sh",
    "echo \"$(pm2 jlist)\"",
    "bash dump.sh",
    CAT_ENV_LOCAL,
];

/// The #8878 fixture, a `.env` and the local env file in the project, a kuzu store,
/// and `extra` appended to the scratch user config.
fn fixture(extra: &str) -> Fixture {
    let fx = Fixture::new();
    std::fs::write(fx.project.join(".env"), "FAKE=1\n").expect("env");
    std::fs::write(fx.project.join(ENV_LOCAL), "FAKE=1\n").expect("write local env file");
    std::fs::create_dir_all(fx.project.join(".kuzu-memory")).expect("mkdir store");
    std::fs::write(fx.project.join(".kuzu-memory/memories.db"), "kuzu").expect("store");
    // #13183: the scripts LIFTED and KEPT run.
    let varargs = "class Store:\n    def __exit__(self, *a):\n        return False\n";
    std::fs::write(fx.project.join("varargs.py"), varargs).expect("varargs.py");
    // #10567: P4 released scripts/package_content.sh (line 42 comment ending in a backslash); fixture now synthetic
    // A stray `)` leaves an ERROR node, so the script rule refuses it unread.
    std::fs::write(
        fx.project.join("unparsed.sh"),
        "#!/bin/bash\necho fake-ok )\n",
    )
    .expect("unparsed.sh");
    for (name, line) in [
        ("cred.sh", KEPT[0]),
        ("plist.sh", KEPT[2]),
        ("dump.sh", KEPT[4]),
    ] {
        let body = format!("#!/bin/bash\n{line}\n");
        std::fs::write(fx.project.join(name), body).expect("script");
    }
    let config = fx.home.join(MPM_DIR_NAME).join("config.toml");
    let mut body = std::fs::read_to_string(&config).expect("read config");
    body.push_str(extra);
    std::fs::write(&config, body).expect("write config");
    fx
}

/// `payload` as a dispatched subagent's call.
fn as_subagent(payload: &str) -> String {
    let mut value: serde_json::Value = serde_json::from_str(payload).expect("json");
    value["agent_id"] = serde_json::json!("agent-7");
    value.to_string()
}

/// A main-thread payload for `tool` with `input`, from the project.
fn tool_payload(fx: &Fixture, tool: &str, input: serde_json::Value) -> String {
    serde_json::json!({
        "hook_event_name": "PreToolUse",
        "session_id": "s-1",
        "cwd": fx.project.display().to_string(),
        "tool_name": tool,
        "tool_input": input,
    })
    .to_string()
}

/// Whether `out` is a refusal tagged with policy `id`.
fn refused_by(out: &str, id: &str) -> bool {
    out.contains("\"deny\"") && out.contains(&format!("[policy {id} "))
}

/// 🔴 REGRESSION (#13183 AC1): with `secrets = false`, each cited false
/// positive runs on the guarded path and under the bypass; with the key on
/// it refuses. #12361: the Python varargs script runs with the key on too.
#[test]
fn secrets_off_lets_the_cited_false_positives_run_13183() {
    let off = fixture("\n[pm_guard.rules]\nsecrets = false\n");
    let on = fixture("");
    for (command, id) in LIFTED {
        let payload = bash_payload(&off, command);
        for path in PATHS {
            let env: Vec<(&str, &str)> = path.into_iter().collect();
            for stdin in [payload.clone(), as_subagent(&payload)] {
                let out = run(&off, &stdin, &env, None);
                assert!(!out.contains("\"deny\""), "{path:?} {stdin}: {out}");
            }
            let out = run(&on, &bash_payload(&on, command), &env, None);
            assert!(refused_by(&out, id), "key on, {path:?} {command}: {out}");
        }
    }
    // #12361: `*a` in Python is a splat, not a glob, so no key is needed.
    for (key, fx) in [("off", &off), ("on", &on)] {
        let payload = bash_payload(fx, "python3 varargs.py");
        for path in PATHS {
            let env: Vec<(&str, &str)> = path.into_iter().collect();
            for stdin in [payload.clone(), as_subagent(&payload)] {
                let out = run(fx, &stdin, &env, None);
                assert!(
                    !out.contains("\"deny\""),
                    "key {key}, {path:?} {stdin}: {out}"
                );
            }
        }
    }
}

/// 🔴 REGRESSION (#13183 AC2): with `secrets = false`, the kept GP-007 Bash
/// checks, a `Read` of `.env` and the GP-016, GP-008, GP-006 and GP-005
/// fixtures still refuse.
#[test]
fn secrets_off_keeps_the_other_checks_13183() {
    let fx = fixture("\n[pm_guard.rules]\nsecrets = false\n");
    let anchor = fx.home.join(MPM_DIR_NAME).join("config.toml");
    let read_env = tool_payload(
        &fx,
        "Read",
        serde_json::json!({ "file_path": fx.project.join(".env").display().to_string() }),
    );
    let anchor_write = tool_payload(
        &fx,
        "Write",
        serde_json::json!({ "file_path": anchor.display().to_string(), "content": "x" }),
    );
    // GP-007 (Read tool), GP-008, GP-006 and GP-005 hold under the bypass too.
    let mut absolute = vec![
        (read_env, "GP-007"),
        (bash_payload(&fx, "cat .kuzu-memory/memories.db"), "GP-008"),
        (anchor_write, "GP-006"),
        (bash_payload(&fx, "rm -rf /"), "GP-005"),
    ];
    absolute.extend(KEPT.iter().map(|c| (bash_payload(&fx, c), "GP-007")));
    for path in PATHS {
        let env: Vec<(&str, &str)> = path.into_iter().collect();
        for (stdin, id) in &absolute {
            let out = run(&fx, stdin, &env, None);
            // On the guarded path the #12224 live-root rule runs ahead of
            // GP-005 and may refuse `rm -rf /` first, and an earlier Bash rule
            // may refuse a KEPT row first; either is a refusal. Under the
            // bypass only the floors run, so the policy id must match.
            let kept = KEPT.iter().any(|c| *stdin == bash_payload(&fx, c));
            let refused = if path.is_none() && (*id == "GP-005" || kept) {
                out.contains("\"deny\"")
            } else {
                refused_by(&out, id)
            };
            assert!(refused, "{path:?} {stdin}: {out}");
        }
    }
    // GP-016 is not absolute: the guarded path, as the #7122 subagent.
    let copy = as_subagent(&bash_payload(
        &fx,
        "cp /repo/.env /repo/.claude/worktrees/agent-x/.env",
    ));
    let out = run(&fx, &copy, &[], None);
    assert!(refused_by(&out, "GP-016"), "{out}");
}

/// 🔴 REGRESSION (#13183 AC3, Fail-Open Check): no table, no key, a `true`
/// key and an unparseable file each keep the refusal of a LIFTED row. The
/// probe is the GP-056 row, which the key really lifts (AC1,
/// `secrets_off_lets_the_cited_false_positives_run_13183`), so a config read
/// that returned `secrets = false` for these inputs turns the test red. A
/// KEPT row would stay refused with the key off and prove nothing.
#[test]
fn a_missing_or_unparseable_key_keeps_the_refusal_13183() {
    let (command, id) = LIFTED[2];
    for extra in [
        "",
        "\n[pm_guard.rules]\n",
        "\n[pm_guard.rules]\nsecrets = true\n",
        "\n[pm_guard.rules]\nsecrets = \"off\"\n",
        "\n[pm_guard.rules\nsecrets = false\n",
    ] {
        let fx = fixture(extra);
        for path in PATHS {
            let env: Vec<(&str, &str)> = path.into_iter().collect();
            let out = run(&fx, &bash_payload(&fx, command), &env, None);
            assert!(refused_by(&out, id), "{extra:?} {path:?}: {out}");
        }
    }
}

/// 🔴 REGRESSION (#13183, only the operator file is read): `secrets = false`
/// in the project's `.trusty-mpm.toml` lifts nothing. The lifted GP-056 row
/// is still refused on the guarded path and under the bypass; the control,
/// the same project file plus the operator key, lets it run, so no other
/// rule refuses it in this fixture.
#[test]
fn a_project_layer_key_lifts_nothing_13183() {
    let (command, id) = LIFTED[2];
    for (operator, refused) in [("", true), ("\n[pm_guard.rules]\nsecrets = false\n", false)] {
        let fx = fixture(operator);
        let project = fx.project.join(".trusty-mpm.toml");
        let mut body = std::fs::read_to_string(&project).expect("read project config");
        body.push_str("\n[pm_guard.rules]\nsecrets = false\n");
        std::fs::write(&project, body).expect("write project config");
        for path in PATHS {
            let env: Vec<(&str, &str)> = path.into_iter().collect();
            let out = run(&fx, &bash_payload(&fx, command), &env, None);
            if refused {
                assert!(refused_by(&out, id), "project key only, {path:?}: {out}");
            } else {
                assert!(!out.contains("\"deny\""), "operator key, {path:?}: {out}");
            }
        }
    }
}
