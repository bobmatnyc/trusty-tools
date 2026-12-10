//! End-to-end proof of the `[pm_guard.rules] secrets` key (#13183).
//!
//! Why: the key must reach the hook through the real config reader, on the
//! guarded path and under `TRUSTY_MPM_PM_UNRESTRICTED`, which returns before
//! every rule but the floors. Only the built binary proves both.
//! What: the #8878 harness (`tm hook --pm-guard`, a scratch `$HOME`, an
//! unreachable daemon). With `secrets = false` in the scratch
//! `config.toml`, a GP-007 Bash read and a GP-056 computed command run; a
//! `Read` of `.env` and the GP-016, GP-008, GP-006 and GP-005 fixtures still
//! refuse. With no key, a `true` key or an unparseable file, the GP-007 Bash
//! read still refuses.
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_pm_guard_rule_keys_13183::`.

use trusty_common::install_paths::MPM_DIR_NAME;

use crate::tm_hook_pm_guard_trust_anchor_8878::{Fixture, bash_payload, run};

/// No bypass, and `TRUSTY_MPM_PM_UNRESTRICTED=1`.
const PATHS: [Option<(&str, &str)>; 2] = [None, Some(("TRUSTY_MPM_PM_UNRESTRICTED", "1"))];

/// The Bash commands the key lifts: a GP-007 file read and a GP-056 computed
/// command word.
const LIFTED: [(&str, &str); 2] = [
    ("cat .env.local", "GP-007"),
    ("S=/opt/t && bash -c \"$S/run\"", "GP-056"),
];

/// The #8878 fixture, a `.env` and `.env.local` in the project, a kuzu store,
/// and `extra` appended to the scratch user config.
fn fixture(extra: &str) -> Fixture {
    let fx = Fixture::new();
    std::fs::write(fx.project.join(".env"), "FAKE=1\n").expect("env");
    std::fs::write(fx.project.join(".env.local"), "FAKE=1\n").expect("env.local");
    std::fs::create_dir_all(fx.project.join(".kuzu-memory")).expect("mkdir store");
    std::fs::write(fx.project.join(".kuzu-memory/memories.db"), "kuzu").expect("store");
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

/// 🔴 REGRESSION (#13183 AC1): with `secrets = false`, each lifted command
/// runs on the guarded path and under the bypass; with the key on it refuses.
#[test]
fn secrets_off_lets_the_lifted_bash_commands_run_13183() {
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
}

/// 🔴 REGRESSION (#13183 AC2): with `secrets = false`, a `Read` of `.env` and
/// the GP-016, GP-008, GP-006 and GP-005 fixtures still refuse.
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
    let absolute = [
        (read_env, "GP-007"),
        (bash_payload(&fx, "cat .kuzu-memory/memories.db"), "GP-008"),
        (anchor_write, "GP-006"),
        (bash_payload(&fx, "rm -rf /"), "GP-005"),
    ];
    for path in PATHS {
        let env: Vec<(&str, &str)> = path.into_iter().collect();
        for (stdin, id) in &absolute {
            let out = run(&fx, stdin, &env, None);
            // On the guarded path the #12224 live-root rule runs ahead of
            // GP-005 and may refuse `rm -rf /` first; either is a refusal.
            let refused = if path.is_none() && *id == "GP-005" {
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
/// key and an unparseable file each keep the GP-007 Bash refusal.
#[test]
fn a_missing_or_unparseable_key_keeps_the_refusal_13183() {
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
            let out = run(&fx, &bash_payload(&fx, "cat .env.local"), &env, None);
            assert!(refused_by(&out, "GP-007"), "{extra:?} {path:?}: {out}");
        }
    }
}
