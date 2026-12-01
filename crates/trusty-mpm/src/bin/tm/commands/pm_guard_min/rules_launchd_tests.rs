//! #12419: rule 1 protects tm's own launchd jobs,
//! `~/Library/LaunchAgents/com.trusty.*.plist`, not every LaunchAgents file.
//! #12420: the bound Architect's main thread may write those plists.

use serde_json::json;
use tempfile::TempDir;

use super::super::{Outcome, decide, refusal_reason};
use super::*;
use crate::commands::pm_guard_architect_reason::architect_main_thread;
use crate::commands::pm_guard_trust_anchor::HookEnv;
use crate::commands::pm_guard_trust_anchor::tests::{
    Fixture, allowlist, bound_env, fixture, pm_env, spoof_env, table,
};
use serde_json::Value;
use trusty_mpm::core::config::MpmConfig;

/// A scratch home holding `~/Library/LaunchAgents`; the session runs there.
fn home() -> (TempDir, GuardEnv) {
    let h = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(h.path().join("Library/LaunchAgents")).expect("mkdir");
    std::fs::write(h.path().join("job.plist"), "<plist/>").expect("write");
    let env = GuardEnv {
        home: h.path().to_path_buf(),
        project_dir: None,
        cwd: h.path().to_path_buf(),
        r5_allow: Vec::new(),
        architect: false,
        binding: Binding::unbound(),
    };
    (h, env)
}

fn rule(cmd: &str, env: &GuardEnv) -> Option<&'static str> {
    evaluate("Bash", &json!({ "command": cmd }), env)
        .0
        .map(|h| h.rule)
}

/// #12419: a third-party job install (the logged install step's file name,
/// home path sanitised), its edits, and a backup of a trusty job are allowed.
#[test]
fn a_launch_agent_outside_the_trusty_jobs_is_writable_12419() {
    let (_h, env) = home();
    for cmd in [
        "cp job.plist ~/Library/LaunchAgents/com.mpm-utils.evo-mux.plist",
        "cp job.plist $HOME/Library/LaunchAgents/com.mpm-utils.evo-mux.plist",
        "mv job.plist ~/Library/LaunchAgents/com.mpm-utils.evo-mux.plist",
        // #12419 fix round: plutil writing to a separate file or stdout.
        "plutil -replace KeepAlive -bool true -o out.plist ~/Library/LaunchAgents/com.mpm-utils.evo-mux.plist",
        // #12419 fix round: the third-party job refused live (placeholder name).
        "cp job.plist ~/Library/LaunchAgents/com.example.cto.plist",
        "cp ~/Library/LaunchAgents/com.trusty.console.plist ~/Library/LaunchAgents/com.trusty.console.plist.bak-1",
        "echo x > ~/Library/LaunchAgents/com.vendor.agent.plist",
        "cp job.plist ~/Library/LaunchAgents/com.vendor.*.plist",
    ] {
        assert_eq!(rule(cmd, &env), None, "{cmd}");
    }
    for name in ["com.mpm-utils.evo-mux.plist", "com.example.cto.plist"] {
        let write = json!({
            "file_path": env.home.join("Library/LaunchAgents").join(name),
            "content": "<plist/>",
        });
        assert_eq!(evaluate("Write", &write, &env).0, None, "{name}");
    }
}

/// #12419: every write shape onto a trusty job plist stays refused, through
/// `~`, `$HOME`, a case change, and a glob whose literal ends could name one.
#[test]
fn a_trusty_launch_agent_write_is_still_refused_12419() {
    let (_h, env) = home();
    for cmd in [
        "echo x > ~/Library/LaunchAgents/com.trusty.console.plist",
        "echo x > $HOME/Library/LaunchAgents/com.trusty.console.plist",
        "plutil -replace KeepAlive -bool true ~/Library/LaunchAgents/com.trusty.console.plist",
        "plutil -extract ProgramArguments json $HOME/Library/LaunchAgents/com.trusty.console.plist",
        "perl -pi -e s/a/b/ ~/Library/LaunchAgents/com.trusty.console.plist",
        "cp job.plist ~/Library/LaunchAgents/com.trusty.console.plist",
        "mv job.plist $HOME/Library/LaunchAgents/com.trusty.console.plist",
        "cp job.plist ~/Library/LaunchAgents/COM.Trusty.Console.PLIST",
        "cp job.plist ~/Library/LaunchAgents/com.trusty.*.plist",
        "cp job.plist ~/Library/LaunchAgents/com.trusty*",
        "cp job.plist ~/Library/LaunchAgents/*.plist",
    ] {
        assert_eq!(rule(cmd, &env), Some("R1"), "{cmd}");
    }
    let write = json!({
        "file_path": env.home.join("Library/LaunchAgents/com.trusty.console.plist"),
        "content": "<plist/>",
    });
    assert_eq!(
        evaluate("Write", &write, &env).0.map(|h| h.rule),
        Some("R1")
    );
}

/// #8439: plutil with an editing verb
/// and no `-o` rewrites its plist in place, which truncated live third-party
/// jobs, so it is refused for every `*.plist`; a read or a separate output is
/// allowed.
#[test]
fn plutil_rewriting_any_plist_in_place_is_refused_12419() {
    let (_h, env) = home();
    for cmd in [
        "plutil -extract Label raw ~/Library/LaunchAgents/com.example.a.plist",
        "plutil -extract Label raw ~/Library/Preferences/com.example.plist",
        "plutil -extract Label raw $HOME/Library/Preferences/com.example.plist",
        "plutil -replace KeepAlive -bool true ~/Library/LaunchAgents/com.mpm-utils.evo-mux.plist",
        "plutil -insert Label -string x job.plist",
        "plutil -remove Label job.PLIST",
        "plutil -convert xml1 ~/Library/Preferences/com.example.plist",
        "sudo plutil -extract Label raw /Library/LaunchDaemons/com.example.d.plist",
    ] {
        assert_eq!(rule(cmd, &env), Some("R1"), "{cmd}");
    }
    for cmd in [
        "plutil -extract Label raw -o - ~/Library/LaunchAgents/com.example.a.plist",
        "plutil -extract Label raw -o out.txt ~/Library/Preferences/com.example.plist",
        "plutil -convert json -o - ~/Library/Preferences/com.example.plist",
        "plutil -p ~/Library/LaunchAgents/com.example.a.plist",
        "plutil -lint ~/Library/LaunchAgents/com.example.a.plist",
        "plutil -extract Label raw notes.txt",
    ] {
        assert_eq!(rule(cmd, &env), None, "{cmd}");
    }
}

/// #12419 fix round: APFS folds non-ASCII letters (`ſ` U+017F to `s`, the
/// Kelvin sign U+212A to `k`), so a LaunchAgents file name that is not pure
/// ASCII could open a trusty job and is refused.
#[test]
fn a_non_ascii_launch_agent_name_is_refused_12419() {
    let (_h, env) = home();
    for name in [
        "com.tru\u{17F}ty.mpm.plist",
        "com.trusty.mpm.pli\u{17F}t",
        "com.\u{212A}eeper.plist",
    ] {
        let cmd = format!("cp job.plist ~/Library/LaunchAgents/{name}");
        assert_eq!(rule(&cmd, &env), Some("R1"), "{cmd}");
        let write = json!({
            "file_path": env.home.join("Library/LaunchAgents").join(name),
            "content": "<plist/>",
        });
        assert_eq!(
            evaluate("Write", &write, &env).0.map(|h| h.rule),
            Some("R1"),
            "{name}"
        );
    }
}

/// #12419 fix round: a directory spelling the filesystem may resolve to the
/// real LaunchAgents (`LaunchAgentſ` on APFS, a case variant) is judged as it.
#[test]
fn a_folded_launch_agents_dir_is_refused_12419() {
    let (_h, env) = home();
    for dir in ["Library/LaunchAgent\u{17F}", "library/launchagents"] {
        let cmd = format!("cp job.plist ~/{dir}/com.trusty.mpm.plist");
        assert_eq!(rule(&cmd, &env), Some("R1"), "{cmd}");
        let write = json!({
            "file_path": env.home.join(dir).join("com.trusty.mpm.plist"),
            "content": "<plist/>",
        });
        assert_eq!(
            evaluate("Write", &write, &env).0.map(|h| h.rule),
            Some("R1"),
            "{dir}"
        );
    }
}

/// #12419 fix round: a non-ASCII directory that is not the LaunchAgents
/// directory adds no refusal, for any file name.
#[test]
fn a_non_ascii_dir_outside_the_launch_agents_is_writable_12419() {
    let (h, env) = home();
    std::fs::create_dir_all(h.path().join("tmp/caf\u{e9}")).expect("mkdir");
    std::fs::create_dir_all(h.path().join("Library/Caf\u{e9}s")).expect("mkdir");
    for cmd in [
        "echo x > ~/tmp/caf\u{e9}/x.txt",
        "cp job.plist ~/tmp/caf\u{e9}/com.trusty.mpm.plist",
        "cp job.plist ~/tmp/caf\u{e9}/na\u{ef}ve.plist",
        "cp job.plist ~/Library/Caf\u{e9}s/com.trusty.mpm.plist",
    ] {
        assert_eq!(rule(cmd, &env), None, "{cmd}");
    }
    let write = json!({
        "file_path": env.home.join("tmp/caf\u{e9}/x.txt"),
        "content": "x",
    });
    assert_eq!(evaluate("Write", &write, &env).0, None);
}

/// #12419 fix round: a directory the guard cannot stat could be the
/// LaunchAgents directory, so a trusty job name there is refused.
#[test]
fn an_unstatable_launch_agent_dir_is_refused_12419() {
    use std::os::unix::fs::PermissionsExt;
    let (h, env) = home();
    let locked = h.path().join("Library/locked");
    std::fs::create_dir_all(locked.join("sub")).expect("mkdir");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    let verdict = rule(
        "cp job.plist ~/Library/locked/sub/com.trusty.mpm.plist",
        &env,
    );
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    assert_eq!(verdict, Some("R1"));
}

/// #12420: the trust-anchor fixture's home with `~/Library/LaunchAgents`, and
/// a `job.plist` in its working directory.
fn bound_home() -> Fixture {
    let fx = fixture();
    std::fs::create_dir_all(fx.home.join("Library/LaunchAgents")).expect("mkdir");
    std::fs::write(fx.cwd.join("job.plist"), "<plist/>").expect("write");
    fx
}

/// A [`GuardEnv`] whose binding runs the real identity predicate,
/// `architect_main_thread`, over `payload`, `hook` and `config`.
fn env_bound(
    fx: &Fixture,
    payload: Value,
    hook: HookEnv,
    config: impl Fn() -> MpmConfig + 'static,
) -> GuardEnv {
    GuardEnv {
        home: fx.home.clone(),
        project_dir: Some(fx.project.clone()),
        cwd: fx.cwd.clone(),
        r5_allow: Vec::new(),
        architect: true,
        binding: Binding::new(move || {
            architect_main_thread(&payload, &hook, &config).map_err(|why| why.to_string())
        }),
    }
}

/// The main-thread payload the binding is judged on.
fn main_thread() -> Value {
    json!({ "session_id": "s-12420" })
}

/// Every shape the Architect uses to edit a trusty job plist.
const TRUSTY_EDITS: [&str; 5] = [
    "cp job.plist ~/Library/LaunchAgents/com.trusty.console.plist",
    "mv job.plist $HOME/Library/LaunchAgents/com.trusty.console.plist",
    "echo x > ~/Library/LaunchAgents/com.trusty.mpm.plist",
    "cp job.plist ~/Library/LaunchAgents/com.trusty.*.plist",
    "plutil -replace KeepAlive -bool true -o ~/Library/LaunchAgents/com.trusty.mpm.plist job.plist",
];

/// The rule-1 hit's fact for `cmd`, or `None` when rule 1 allows.
fn r1_fact(cmd: &str, env: &GuardEnv) -> Option<Value> {
    let (hit, _) = evaluate("Bash", &json!({ "command": cmd }), env);
    hit.filter(|h| h.rule == "R1").map(|h| h.fact)
}

/// #12420 (owner decision on #12309): the bound Architect's main thread may
/// write a trusty job plist, by Bash or an edit tool. Every other anchor, and
/// `plutil` rewriting in place (#8439), stay refused for it.
#[test]
fn the_bound_architect_may_write_a_trusty_launch_agent_12420() {
    let fx = bound_home();
    let config = allowlist(&fx);
    let env = env_bound(&fx, main_thread(), bound_env(&fx), move || config.clone());
    for cmd in TRUSTY_EDITS {
        assert_eq!(r1_fact(cmd, &env), None, "{cmd}");
    }
    let write = json!({
        "file_path": fx.home.join("Library/LaunchAgents/com.trusty.console.plist"),
        "content": "<plist/>",
    });
    assert_eq!(evaluate("Write", &write, &env).0, None);
    assert!(r1_fact("echo x > ~/.claude/settings.json", &env).is_some());
    let in_place =
        "plutil -replace KeepAlive -bool true ~/Library/LaunchAgents/com.trusty.mpm.plist";
    let fact = r1_fact(in_place, &env).expect("plutil in place stays refused");
    assert_eq!(fact["in_place"], "plutil");
}

/// #12420: the bound Architect's exemption covers the pure-ASCII
/// `com.trusty.*` names in the real LaunchAgents directory only; a non-ASCII
/// lookalike name, or a folded directory spelling APFS may resolve to the
/// real one (#12419), stays refused for it.
#[test]
fn a_non_ascii_trusty_lookalike_stays_refused_for_the_bound_architect_12420() {
    let fx = bound_home();
    let config = allowlist(&fx);
    let env = env_bound(&fx, main_thread(), bound_env(&fx), move || config.clone());
    let targets = [
        "Library/LaunchAgents/com.tru\u{17F}ty.mpm.plist",
        "Library/LaunchAgents/com.trusty.mpm.pli\u{17F}t",
        "Library/LaunchAgents/com.\u{212A}eeper.plist",
        "Library/LaunchAgent\u{17F}/com.trusty.mpm.plist",
        "library/launchagents/com.trusty.mpm.plist",
    ];
    let real = std::fs::canonicalize(fx.home.join("Library/LaunchAgents")).expect("real");
    for target in targets {
        // A spelling the filesystem itself resolves to the real directory
        // (APFS) is the real directory; elsewhere it is a lookalike.
        let dir = fx.home.join(target);
        let lookalike = std::fs::canonicalize(dir.parent().expect("dir")).ok()
            != Some(real.clone())
            || !target.rsplit('/').next().is_some_and(str::is_ascii);
        let want = lookalike.then_some("R1");
        let cmd = format!("cp job.plist ~/{target}");
        assert_eq!(r1_fact(&cmd, &env).is_some(), lookalike, "{cmd}");
        let write = json!({ "file_path": dir, "content": "<plist/>" });
        assert_eq!(
            evaluate("Write", &write, &env).0.map(|h| h.rule),
            want,
            "{target}"
        );
    }
}

/// #12420: an unbound session, a spoofed Architect with no launch record, a
/// session the allowlist does not back, and a subagent of the bound Architect
/// (by `agent_id` and by `CLAUDE_MPM_SUB_AGENT`) are each still refused, and
/// the deny names the identity check that failed.
#[test]
fn a_trusty_launch_agent_stays_refused_for_every_other_caller_12420() {
    let fx = bound_home();
    let (granted, ungranted) = (allowlist(&fx), MpmConfig::default);
    let mut agent = main_thread();
    agent["agent_id"] = json!("agent-7");
    let callers: [(&str, GuardEnv); 5] = [
        ("unbound PM", {
            let config = granted.clone();
            env_bound(&fx, main_thread(), pm_env(&fx), move || config.clone())
        }),
        ("Architect with no launch record", {
            let config = granted.clone();
            env_bound(&fx, main_thread(), spoof_env(&fx), move || config.clone())
        }),
        (
            "not allow-listed",
            env_bound(&fx, main_thread(), bound_env(&fx), ungranted),
        ),
        ("subagent by agent_id", {
            let config = granted.clone();
            env_bound(&fx, agent, bound_env(&fx), move || config.clone())
        }),
        ("subagent by env", {
            let config = granted.clone();
            let hook = HookEnv {
                sub_agent: true,
                ..bound_env(&fx)
            };
            env_bound(&fx, main_thread(), hook, move || config.clone())
        }),
    ];
    for (caller, env) in &callers {
        for cmd in TRUSTY_EDITS {
            let fact = r1_fact(cmd, env).unwrap_or_else(|| panic!("{caller}: {cmd}"));
            assert!(fact["architect_binding"].is_string(), "{caller}: {cmd}");
        }
    }
    let fact = r1_fact(TRUSTY_EDITS[0], &callers[3].1).expect("subagent refused");
    let line = json!({ "fact": fact });
    let reason = refusal_reason(&line);
    assert!(reason.contains("only the bound Architect"), "{reason}");
    assert!(reason.contains("subagent"), "{reason}");
}

/// #12420 fail-closed: a process-table error while resolving the binding, a
/// binding never supplied, and a panic in the check each keep the refusal. A
/// write off the trusty job plists never runs the check.
#[test]
fn a_binding_error_keeps_the_trusty_launch_agent_refused_12420() {
    let fx = bound_home();
    let config = allowlist(&fx);
    let no_table = HookEnv {
        claude: table(Vec::new()),
        ..bound_env(&fx)
    };
    let env = env_bound(&fx, main_thread(), no_table, move || config.clone());
    let unbound = GuardEnv {
        binding: Binding::unbound(),
        ..env.clone()
    };
    for env in [&env, &unbound] {
        for cmd in TRUSTY_EDITS {
            assert!(r1_fact(cmd, env).is_some(), "{cmd}");
        }
    }
    let panics = move |_: &Value, _: &std::path::Path| GuardEnv {
        binding: Binding::new(|| panic!("binding check failed")),
        ..unbound.clone()
    };
    let raw = |cmd: &str| {
        json!({ "session_id": "s-12420", "tool_name": "Bash", "tool_input": { "command": cmd } })
            .to_string()
            .into_bytes()
    };
    let Outcome::Refuse(line) = decide(Some(&raw(TRUSTY_EDITS[0])), Some(&fx.home), &panics) else {
        panic!("a panicking binding check must refuse");
    };
    assert_eq!(line["fact"]["error"], "panic");
    assert_eq!(
        decide(Some(&raw("echo x > notes.txt")), Some(&fx.home), &panics),
        Outcome::Allow,
        "the check runs only for a trusty job plist"
    );
}
