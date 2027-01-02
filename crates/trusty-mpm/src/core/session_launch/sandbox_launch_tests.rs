//! Tests for the #10102 launch-time sandbox entry and the per-role record.
//!
//! #12077: the launch entry writes nothing; the #10102 tests drive the
//! retained `enforce_launch_sandbox`, which no launch calls. An opted-in
//! launch carries the policy inline instead.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tempfile::TempDir;

use super::super::sandbox_roles::record_path;
use super::super::{SandboxInputs, SandboxRole, SandboxSettingsError, project_policy};
use super::{
    apply_launch_sandbox, enforce_launch_sandbox, launch_sandbox_inputs, sandbox_role_for,
};
use crate::core::session_profile::SessionProfile;

/// A workspace and home under one temp dir, plus a tm-owned config dir.
struct Fx {
    _dir: TempDir,
    root: PathBuf,
    config: PathBuf,
}

impl Fx {
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canonical");
        std::fs::create_dir_all(root.join("ws/.claude")).expect("mkdir ws");
        let config = root.join("home/.trusty-tools/trusty-mpm/claude-config");
        Self {
            _dir: dir,
            root,
            config,
        }
    }

    fn inputs(&self, tmux: &str) -> SandboxInputs {
        let mut inputs = SandboxInputs::new(self.root.join("ws"), self.root.join("home"));
        inputs.tmux_socket = Some(PathBuf::from(tmux));
        inputs.mpm_socket = Some(self.root.join("trusty-mpm.sock"));
        inputs
    }

    fn project(&self) -> Value {
        read(&self.root.join("ws/.claude/settings.json"))
    }
}

fn read(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).expect("read")).expect("json")
}

fn sockets(settings: &Value) -> Vec<String> {
    settings
        .pointer("/sandbox/network/allowUnixSockets")
        .and_then(Value::as_array)
        .expect("allowUnixSockets")
        .iter()
        .map(|v| v.as_str().expect("text").to_owned())
        .collect()
}

fn refusal(result: Result<(), SandboxSettingsError>) -> String {
    match result {
        Err(SandboxSettingsError::Refused(why)) => why,
        other => panic!("the launch must be refused, got {other:?}"),
    }
}

/// #10102 criterion 2: no config dir means no launch, and nothing is written.
#[test]
fn a_launch_with_no_config_dir_is_refused() {
    let fx = Fx::new();
    let why = refusal(enforce_launch_sandbox(
        SandboxRole::Pm,
        &fx.inputs("/t/a"),
        None,
    ));
    assert!(
        why.contains("CLAUDE_CONFIG_DIR") && why.contains("tm doctor"),
        "{why}"
    );
    assert!(
        !fx.root.join("home/.claude").exists(),
        "no `~/.claude` write"
    );
    assert!(!fx.root.join("ws/.claude/settings.json").exists());
}

/// #10102 criterion 2: the operator's own `~/.claude` is never the user tier.
#[test]
fn a_launch_into_the_operators_claude_dir_is_refused() {
    let fx = Fx::new();
    let inputs = fx.inputs("/t/a");
    let operators = inputs.home.join(".claude");
    let why = refusal(enforce_launch_sandbox(
        SandboxRole::Pm,
        &inputs,
        Some(&operators),
    ));
    assert!(why.contains("tm-owned"), "{why}");
    assert!(!operators.join("settings.json").exists());
    let why = refusal(enforce_launch_sandbox(
        SandboxRole::Pm,
        &inputs,
        Some(Path::new("rel")),
    ));
    assert!(why.contains("absolute"), "{why}");
}

/// #10102: a good launch writes both tiers and they verify.
#[test]
fn a_launch_applies_and_verifies_the_policy() {
    let fx = Fx::new();
    let inputs = fx.inputs("/t/a");
    enforce_launch_sandbox(SandboxRole::Pm, &inputs, Some(&fx.config)).expect("applies");
    assert_eq!(fx.project().pointer("/sandbox/enabled"), Some(&json!(true)));
    let user = read(&fx.config.join("settings.json"));
    assert_eq!(
        user.pointer("/sandbox/network/strictAllowlist"),
        Some(&json!(true))
    );
    assert_eq!(sandbox_role_for(SessionProfile::Pm), SandboxRole::Pm);
    assert_eq!(
        sandbox_role_for(SessionProfile::Architect),
        SandboxRole::Architect
    );
    let resolved = launch_sandbox_inputs(&inputs.workspace, &inputs.home);
    assert_eq!(resolved.workspace, inputs.workspace);
    assert!(resolved.tmux_socket.is_some(), "the workspace tmux socket");
}

/// #12077: each sandboxed role allows exactly `trusty-mpm.sock` and the client
/// daemon sockets, plus the tmux socket for a PM only — never trusty-code, no
/// other file in a daemon's data dir, no data dir, none of the daemons kept
/// out, and never the default tmux server's socket or tmux's socket directory
/// (AC2). The refused set is checked first, so a policy that allows one of
/// them fails naming it.
#[test]
#[serial_test::serial]
fn a_launch_allows_exactly_the_client_daemon_sockets() {
    use crate::core::session_launch::tests::EnvVarGuard;
    let fx = Fx::new();
    let data = fx.root.join("data");
    let _data = EnvVarGuard::set(trusty_common::data_dir::DATA_DIR_OVERRIDE_ENV, &data);
    // Socket overrides would bypass the data-dir rule this test pins.
    let _cleared = [
        trusty_common::mpm_rpc::TRUSTY_MPM_SOCKET_ENV,
        trusty_common::memory_rpc::TRUSTY_MEMORY_SOCKET_ENV,
        trusty_common::search_rpc::TRUSTY_SEARCH_SOCKET_ENV,
        trusty_common::search_rpc::TRUSTY_SEARCH_DATA_DIR_ENV,
        trusty_agents_common::health::TRUSTY_AGENTS_SOCKET_ENV,
    ]
    .map(EnvVarGuard::clear);
    let home = fx.root.join("home");
    let mut inputs = launch_sandbox_inputs(&fx.root.join("ws"), &home);
    // An sccache server that is running must still stay out of both roles.
    let sccache = crate::core::sccache_socket::socket_path_at(&home);
    inputs.sccache_socket = Some(sccache.clone());
    let sock = |app: &str| data.join(app).join(format!("{app}.sock"));
    let tmux = inputs
        .tmux_socket
        .clone()
        .expect("the workspace tmux socket");
    let clients = [
        "trusty-mpm",
        "trusty-memory",
        "trusty-search",
        "trusty-analyze",
        "trusty-agents",
    ]
    .map(sock);
    let memory_dir = data.join("trusty-memory");
    let denied = [
        sock("trusty-code"),
        sock("trusty-secrets"),
        sock("trusty-events"),
        sock("trusty-console"),
        sock("trusty-embedderd"),
        sccache,
        memory_dir.join("palace.db"),
        memory_dir,
        data.clone(),
        // #12077 AC2: the default tmux server is shared by every session on
        // the host; neither its socket nor the directory holding it is allowed.
        tmux.with_file_name("default"),
        tmux.parent()
            .expect("tmux's socket directory")
            .to_path_buf(),
    ];
    for (role, with_tmux) in [(SandboxRole::Pm, true), (SandboxRole::Agent, false)] {
        let mut got = sockets(&project_policy(role, &inputs));
        got.sort();
        for path in &denied {
            assert!(
                !got.iter().any(|entry| path.starts_with(entry)),
                "{role:?}: `{}` must not be allowed: {got:?}",
                path.display()
            );
        }
        let mut want: Vec<String> = clients
            .iter()
            .chain(with_tmux.then_some(&tmux))
            .map(|p| p.display().to_string())
            .collect();
        want.sort();
        assert_eq!(got, want, "{role:?}: exactly the client sockets");
    }
}

/// The daemon sockets resolved under `data` only: the socket overrides are
/// cleared, so the data-dir rule decides every path (#12077).
fn sockets_under(data: &Path) -> Vec<crate::core::session_launch::tests::EnvVarGuard> {
    use crate::core::session_launch::tests::EnvVarGuard;
    let mut guards = vec![EnvVarGuard::set(
        trusty_common::data_dir::DATA_DIR_OVERRIDE_ENV,
        data,
    )];
    guards.extend(
        [
            trusty_common::mpm_rpc::TRUSTY_MPM_SOCKET_ENV,
            trusty_common::memory_rpc::TRUSTY_MEMORY_SOCKET_ENV,
            trusty_common::search_rpc::TRUSTY_SEARCH_SOCKET_ENV,
            trusty_common::search_rpc::TRUSTY_SEARCH_DATA_DIR_ENV,
            trusty_agents_common::health::TRUSTY_AGENTS_SOCKET_ENV,
        ]
        .map(EnvVarGuard::clear),
    );
    guards
}

/// #12077 AC5: Verify accepts exactly the `allowUnixSockets` entries tm
/// writes for an opted-in role, and refuses `allowAllUnixSockets`, an entry
/// tm did not add (trusty-code, sccache), a missing entry and a mistyped list.
#[test]
#[serial_test::serial]
fn verify_accepts_exactly_the_sockets_tm_writes_12077() {
    use crate::core::claude_sandbox::{inline_sandbox_settings, verify_unix_sockets};
    let fx = Fx::new();
    let data = fx.root.join("data");
    let _env = sockets_under(&data);
    let inputs = launch_sandbox_inputs(&fx.root.join("ws"), &fx.root.join("home"));
    for role in [SandboxRole::Pm, SandboxRole::Agent] {
        let payload = inline_sandbox_settings(role, &inputs);
        verify_unix_sockets(role, &inputs, &payload).expect("tm's own sockets verify");
        let network = |edit: &dyn Fn(&mut Value)| {
            let mut wrong = payload.clone();
            edit(&mut wrong["sandbox"]["network"]);
            verify_unix_sockets(role, &inputs, &wrong).map_err(|e| e.to_string())
        };
        let code = data.join("trusty-code/trusty-code.sock");
        let sccache = crate::core::sccache_socket::socket_path_at(&inputs.home);
        for extra in [code, sccache] {
            let why = network(&|n| {
                n["allowUnixSockets"]
                    .as_array_mut()
                    .expect("list")
                    .push(json!(extra.display().to_string()));
            })
            .expect_err("an entry tm did not add refuses");
            assert!(why.contains("tm did not add"), "{role:?}: {why}");
            assert!(why.contains("TM_CLAUDE_SANDBOX"), "{role:?}: {why}");
        }
        for (key, value) in [
            ("allowAllUnixSockets", json!(true)),
            ("allowAllUnixSockets", Value::Null),
            ("allowUnixSockets", json!("/tmp/a.sock")),
        ] {
            assert!(
                network(&|n| n[key] = value.clone()).is_err(),
                "{role:?}: `{key}: {value}` refuses"
            );
        }
        // #12077: an absent `allowAllUnixSockets` refuses like a wrong one.
        let why = network(&|n| {
            n.as_object_mut()
                .expect("network object")
                .remove("allowAllUnixSockets");
        })
        .expect_err("a missing `allowAllUnixSockets` refuses");
        assert!(why.contains("allowAllUnixSockets"), "{role:?}: {why}");
        let why = network(&|n| {
            n["allowUnixSockets"].as_array_mut().expect("list").pop();
        })
        .expect_err("a missing entry refuses");
        assert!(why.contains("lack"), "{role:?}: {why}");
    }
    let architect = inline_sandbox_settings(SandboxRole::Architect, &inputs);
    verify_unix_sockets(SandboxRole::Architect, &inputs, &architect)
        .expect("the unsandboxed Architect has no socket list to check");
}

/// #12077 AC5 Fail-Open Check: the owner carrier's lists union into the
/// opted-in payload, so a carrier socket tm did not add refuses the launch;
/// a clean carrier passes with exactly tm's sockets and
/// `allowAllUnixSockets: false`, even when the carrier asked for `true`.
#[test]
#[serial_test::serial]
fn a_carrier_socket_tm_did_not_add_refuses_the_opted_in_launch_12077() {
    use crate::core::architect_lockdown::Lockdown;
    let fx = Fx::new();
    let data = fx.root.join("data");
    let _env = sockets_under(&data);
    let ws = fx.root.join("ws");
    let home = fx.root.join("home");
    let payload = crate::core::claude_sandbox::opted_in_launch_sandbox(
        true,
        Some("1"), // #12077 AC3: on the workspace tmux server.
        SandboxRole::Pm,
        &ws,
        Some(&home),
    )
    .expect("not refused")
    .expect("an opted-in payload");
    let mut want = sockets(&project_policy(
        SandboxRole::Pm,
        &launch_sandbox_inputs(&ws, &home),
    ));
    want.sort();
    let carrier = fx.root.join("owner-settings.json");
    let argv = |body: Value| {
        std::fs::write(&carrier, body.to_string()).expect("write carrier");
        Lockdown::PRODUCTION
            .with_sandbox(Some(&payload))
            .settings_argv(SessionProfile::Pm, Some(&carrier))
    };
    let clean = argv(json!({"sandbox": {"network": {"allowAllUnixSockets": true}}}))
        .expect("tm's own sockets pass");
    let inline: Value = serde_json::from_str(&clean[1]).expect("inline JSON");
    let mut got = sockets(&inline);
    got.sort();
    assert_eq!(got, want, "exactly the sockets tm writes");
    assert_eq!(
        inline.pointer("/sandbox/network/allowAllUnixSockets"),
        Some(&json!(false))
    );
    let foreign = data.join("trusty-code/trusty-code.sock");
    let err = argv(json!({"sandbox": {"network": {
        "allowUnixSockets": [foreign.display().to_string()]
    }}}))
    .expect_err("a socket tm did not add refuses the launch");
    let why = err.to_string();
    assert!(
        why.contains("trusty-code.sock") && why.contains("refusing the launch"),
        "{why}"
    );
}

/// #12077: only an explicit `sandbox.enabled: false` skips the socket check;
/// a payload with `enabled` absent or mistyped refuses the launch.
#[test]
fn a_sandbox_payload_without_enabled_refuses_the_launch_12077() {
    use crate::core::architect_lockdown::Lockdown;
    let argv = |payload: Value| {
        Lockdown::PRODUCTION
            .with_sandbox(Some(&payload))
            .settings_argv(SessionProfile::Pm, None)
            .map_err(|e| e.to_string())
    };
    let network = json!({ "allowAllUnixSockets": false, "allowUnixSockets": [] });
    for sandbox in [
        json!({ "network": network.clone() }),
        json!({ "enabled": null, "network": network.clone() }),
        json!({ "enabled": "true", "network": network.clone() }),
    ] {
        let why = argv(json!({ "sandbox": sandbox })).expect_err("no explicit `enabled` refuses");
        assert!(why.contains("sandbox.enabled"), "{why}");
    }
    argv(json!({ "sandbox": { "enabled": false } })).expect("an explicit `false` is not checked");
    argv(json!({ "sandbox": { "enabled": true, "network": network.clone() } }))
        .expect("a sandboxing payload with tm's reach passes");
}

/// #12077 AC4: a daemon socket that does not resolve is left out of the
/// list, and the opted-in launch still goes ahead with the others.
#[test]
#[serial_test::serial]
fn an_unresolved_daemon_socket_is_left_out_without_refusing_12077() {
    use crate::core::session_launch::tests::EnvVarGuard;
    let fx = Fx::new();
    let data = fx.root.join("data");
    let _env = sockets_under(&data);
    // A relative search data dir is refused by its resolver (`search_dial_socket`).
    let _search = EnvVarGuard::set_str(
        trusty_common::search_rpc::TRUSTY_SEARCH_DATA_DIR_ENV,
        "relative/search",
    );
    assert!(trusty_common::search_rpc::search_dial_socket().is_err());
    let payload = crate::core::claude_sandbox::opted_in_launch_sandbox(
        true,
        Some("1"), // #12077 AC3: on the workspace tmux server.
        SandboxRole::Agent,
        &fx.root.join("ws"),
        Some(&fx.root.join("home")),
    )
    .expect("an unresolved socket does not refuse the launch")
    .expect("an opted-in payload");
    let sock = |app: &str| {
        data.join(app)
            .join(format!("{app}.sock"))
            .display()
            .to_string()
    };
    let mut got = sockets(&payload);
    got.sort();
    let mut want: Vec<String> = [
        "trusty-mpm",
        "trusty-memory",
        "trusty-analyze",
        "trusty-agents",
    ]
    .map(sock)
    .to_vec();
    want.sort();
    assert_eq!(got, want, "trusty-search is left out, the rest stay");
}

/// #10102 Fail-Open Check: a read-back that does not verify refuses the launch.
#[test]
fn a_verify_failure_refuses_the_launch() {
    let fx = Fx::new();
    std::fs::write(
        fx.root.join("ws/.claude/settings.local.json"),
        r#"{"sandbox":{"enabled":false}}"#,
    )
    .expect("write local");
    let why = refusal(enforce_launch_sandbox(
        SandboxRole::Pm,
        &fx.inputs("/t/a"),
        Some(&fx.config),
    ));
    assert!(why.contains("settings.local.json"), "{why}");
}

/// #10102 criterion 3: a PM and an agent launched into one workspace each
/// keep the other's entries — the PM's tmux socket survives the agent launch,
/// and the agent's target dir survives a PM relaunch.
#[test]
fn two_sandboxed_roles_in_one_workspace_keep_each_others_entries() {
    let fx = Fx::new();
    let pm = fx.inputs("/t/pm-socket");
    enforce_launch_sandbox(SandboxRole::Pm, &pm, Some(&fx.config)).expect("pm");
    let mut agent = fx.inputs("/t/unused");
    agent.cargo_target_dir = Some(fx.root.join("agent-target"));
    enforce_launch_sandbox(SandboxRole::Agent, &agent, Some(&fx.config)).expect("agent");
    enforce_launch_sandbox(SandboxRole::Pm, &pm, Some(&fx.config)).expect("pm again");
    let settings = fx.project();
    assert!(
        sockets(&settings).contains(&"/t/pm-socket".to_owned()),
        "{settings}"
    );
    let writes = settings
        .pointer("/sandbox/filesystem/allowWrite")
        .expect("allowWrite");
    assert!(
        writes
            .as_array()
            .expect("list")
            .contains(&json!(fx.root.join("agent-target").display().to_string())),
        "{writes}"
    );
    let record = read(&record_path(&pm.workspace));
    assert_eq!(record["pm"], project_policy(SandboxRole::Pm, &pm));
    assert_eq!(record["agent"], project_policy(SandboxRole::Agent, &agent));
}

/// #10102 criterion 3: an operator allow-list entry is still replaced — the
/// union is over tm's recorded roles, never the file's own lists.
#[test]
fn the_role_union_never_keeps_an_operator_socket() {
    let fx = Fx::new();
    std::fs::write(
        fx.root.join("ws/.claude/settings.json"),
        r#"{"sandbox":{"network":{"allowUnixSockets":["/op/sccache.sock"]}}}"#,
    )
    .expect("seed");
    let pm = fx.inputs("/t/pm-socket");
    enforce_launch_sandbox(SandboxRole::Pm, &pm, Some(&fx.config)).expect("pm");
    assert!(!sockets(&fx.project()).contains(&"/op/sccache.sock".to_owned()));
}

/// #10102 criterion 3: the Architect and a sandboxed role need opposite
/// `sandbox.enabled` values, so the second launch is refused and the first
/// role's policy is left intact, in either order.
#[test]
fn the_architect_and_a_sandboxed_role_never_overwrite_each_other() {
    let fx = Fx::new();
    let pm = fx.inputs("/t/pm-socket");
    enforce_launch_sandbox(SandboxRole::Pm, &pm, Some(&fx.config)).expect("pm");
    let why = refusal(enforce_launch_sandbox(
        SandboxRole::Architect,
        &pm,
        Some(&fx.config),
    ));
    assert!(
        why.contains("`pm` role") && why.contains("tm fleet init"),
        "{why}"
    );
    assert_eq!(fx.project().pointer("/sandbox/enabled"), Some(&json!(true)));

    let other = Fx::new();
    let arch = other.inputs("/t/a");
    enforce_launch_sandbox(SandboxRole::Architect, &arch, Some(&other.config)).expect("arch");
    refusal(enforce_launch_sandbox(
        SandboxRole::Agent,
        &arch,
        Some(&other.config),
    ));
    assert_eq!(
        other.project().pointer("/sandbox/enabled"),
        Some(&json!(false))
    );
}

/// #10102 criterion 4: the sccache client env reaches the Architect's settings
/// `env` block, and a sandboxed role keeps `RUSTC_WRAPPER` empty without it.
#[test]
fn only_the_architect_gets_the_sccache_client_env() {
    let fx = Fx::new();
    let mut inputs = fx.inputs("/t/a");
    let socket = fx.root.join("home/.trusty-mpm/sccache.sock");
    inputs.sccache_socket = Some(socket.clone());
    enforce_launch_sandbox(SandboxRole::Architect, &inputs, Some(&fx.config)).expect("arch");
    let env = fx.project()["env"].clone();
    assert_eq!(
        env["SCCACHE_SERVER_UDS"],
        json!(socket.display().to_string())
    );
    assert_eq!(env["SCCACHE_CLIENT_SIDE"], json!("1"));

    let pm = project_policy(SandboxRole::Pm, &inputs);
    assert_eq!(pm["env"], json!({ "RUSTC_WRAPPER": "" }));
}

/// #10102 fix round, Fail-Open Check: a corrupt role record refuses the
/// launch, naming the file, and never lets an Architect flip a PM's sandbox.
#[test]
fn a_corrupt_role_record_refuses_the_launch() {
    let fx = Fx::new();
    let pm = fx.inputs("/t/pm-socket");
    enforce_launch_sandbox(SandboxRole::Pm, &pm, Some(&fx.config)).expect("pm");
    let record = record_path(&pm.workspace);
    for corrupt in ["{not json", "[]"] {
        std::fs::write(&record, corrupt).expect("corrupt the record");
        match enforce_launch_sandbox(SandboxRole::Architect, &pm, Some(&fx.config)) {
            Err(SandboxSettingsError::Record { path, source }) => {
                assert_eq!(path, record);
                assert!(
                    source.to_string().contains("sandbox-roles.json"),
                    "{source}"
                );
            }
            other => panic!("{corrupt}: a corrupt record must refuse, got {other:?}"),
        }
        assert_eq!(fx.project().pointer("/sandbox/enabled"), Some(&json!(true)));
    }
}

/// #12077: a default launch, in every role, writes no sandbox key anywhere —
/// the project tier, the local override, the role record and the user tier
/// are left exactly as they were.
#[test]
fn a_default_launch_writes_no_sandbox_key_12077() {
    let fx = Fx::new();
    let project = fx.root.join("ws/.claude/settings.json");
    let local = fx.root.join("ws/.claude/settings.local.json");
    let user = fx.config.join("settings.json");
    std::fs::create_dir_all(&fx.config).expect("mkdir config");
    for (path, body) in [
        (&project, r#"{"theme":"dark"}"#),
        (&local, r#"{"model":"x"}"#),
        (&user, r#"{"theme":"light"}"#),
    ] {
        std::fs::write(path, body).expect("seed");
    }
    let inputs = fx.inputs("/t/a");
    for role in [SandboxRole::Pm, SandboxRole::Agent, SandboxRole::Architect] {
        apply_launch_sandbox(role, &inputs, Some(&fx.config), false)
            .expect("a launch is never refused");
    }
    assert_eq!(fx.project(), json!({ "theme": "dark" }));
    assert_eq!(read(&local), json!({ "model": "x" }));
    assert_eq!(read(&user), json!({ "theme": "light" }));
    assert!(
        !record_path(&inputs.workspace).exists(),
        "no sandbox-roles.json"
    );
}

/// #12077: the #10102 refusal is gone — no config dir, or the operator's own
/// `~/.claude`, no longer refuses the launch, and nothing lands in `~/.claude`.
#[test]
fn a_launch_with_no_config_dir_is_not_refused_12077() {
    let fx = Fx::new();
    let inputs = fx.inputs("/t/a");
    let operators = inputs.home.join(".claude");
    for dir in [None, Some(operators.as_path()), Some(Path::new("rel"))] {
        apply_launch_sandbox(SandboxRole::Pm, &inputs, dir, false).expect("not refused");
    }
    assert!(!operators.exists(), "no `~/.claude` write");
    assert!(!fx.root.join("ws/.claude/settings.json").exists());
}

/// #12077 (c): an opted-in PM launch carries its policy as ONE inline
/// `--settings` that allows `trusty-mpm.sock` and the four client daemon
/// sockets (memory, search, analyze, agents), never `trusty-code.sock`, holds
/// both tiers' sandbox keys, and writes no settings file.
#[test]
#[serial_test::serial]
fn an_opted_in_launch_puts_the_client_sockets_on_inline_settings_12077() {
    use crate::core::session_launch::tests::EnvVarGuard;
    let fx = Fx::new();
    let data = fx.root.join("data");
    let _data = EnvVarGuard::set(trusty_common::data_dir::DATA_DIR_OVERRIDE_ENV, &data);
    // Socket overrides would bypass the data-dir rule this test pins.
    let _cleared = [
        trusty_common::mpm_rpc::TRUSTY_MPM_SOCKET_ENV,
        trusty_common::memory_rpc::TRUSTY_MEMORY_SOCKET_ENV,
        trusty_common::search_rpc::TRUSTY_SEARCH_SOCKET_ENV,
        trusty_common::search_rpc::TRUSTY_SEARCH_DATA_DIR_ENV,
        trusty_agents_common::health::TRUSTY_AGENTS_SOCKET_ENV,
    ]
    .map(EnvVarGuard::clear);
    let ws = fx.root.join("ws");
    let home = fx.root.join("home");
    let payload = crate::core::claude_sandbox::opted_in_launch_sandbox(
        true,
        Some("1"), // #12077 AC3: on the workspace tmux server.
        SandboxRole::Pm,
        &ws,
        Some(&home),
    )
    .expect("not refused")
    .expect("an opted-in launch has a payload");
    let argv = crate::core::architect_lockdown::Lockdown::PRODUCTION
        .with_sandbox(Some(&payload))
        .settings_argv(SessionProfile::Pm, None)
        .expect("the argv builds");
    assert_eq!(argv.len(), 2, "one --settings pair: {argv:?}");
    assert_eq!(argv[0], "--settings");
    let inline: Value = serde_json::from_str(&argv[1]).expect("inline JSON, not a file path");
    let got = sockets(&inline);
    let sock = |app: &str| {
        data.join(app)
            .join(format!("{app}.sock"))
            .display()
            .to_string()
    };
    for app in [
        "trusty-mpm",
        "trusty-memory",
        "trusty-search",
        "trusty-analyze",
        "trusty-agents",
    ] {
        assert!(got.contains(&sock(app)), "{app} allowed: {got:?}");
    }
    assert!(
        !got.contains(&sock("trusty-code")),
        "trusty-code.sock stays out: {got:?}"
    );
    assert_eq!(inline.pointer("/sandbox/enabled"), Some(&json!(true)));
    assert_eq!(
        inline.pointer("/sandbox/network/strictAllowlist"),
        Some(&json!(true))
    );
    assert_eq!(inline.pointer("/env/RUSTC_WRAPPER"), Some(&json!("")));
    let env_vars = inline
        .pointer("/sandbox/credentials/envVars")
        .and_then(Value::as_array)
        .map(Vec::len);
    assert_eq!(env_vars, Some(11), "{inline}");
    let deny = inline
        .pointer("/permissions/deny")
        .and_then(Value::as_array);
    assert!(deny.is_some_and(|d| !d.is_empty()), "{inline}");
    for file in [
        ws.join(".claude/settings.json"),
        ws.join(".claude/settings.local.json"),
        home.join(".claude/settings.json"),
        fx.config.join("settings.json"),
        record_path(&ws),
    ] {
        assert!(!file.exists(), "{} was written", file.display());
    }
}

/// #12077 AC3: a launch from a worktree allows the tmux socket of its project
/// root's server, the server the launch creates the pane on; the worktree's
/// own hash names no server.
#[test]
#[serial_test::serial]
fn a_worktree_launch_allows_its_project_roots_tmux_socket_12077() {
    use crate::core::tmux_server::{ambient_socket_dir, server_socket_path, workspace_server_name};
    let fixture = crate::session_manager::worktree_git_fixture::GitWorktreeFixture::new();
    let worktree = fixture.add_worktree("pm-12077-sock");
    let fx = Fx::new();
    let inputs = launch_sandbox_inputs(&worktree, &fx.root.join("home"));
    let dir = ambient_socket_dir();
    assert_eq!(
        inputs.tmux_socket,
        Some(server_socket_path(
            &dir,
            &workspace_server_name(&fixture.repo)
        ))
    );
    assert_ne!(
        inputs.tmux_socket,
        Some(server_socket_path(&dir, &workspace_server_name(&worktree)))
    );
}

/// A store under `data/trusty-memory` with one palace, a backup and the
/// daemon's client files; returns the store dir (#14843).
fn memory_store_under(data: &Path) -> PathBuf {
    let store = data.join("trusty-memory");
    for rel in [
        "palaces/p/kg.redb",
        "backups/b/kg.redb",
        "trusty-memory.sock",
        "trusty-memory.sock.lock",
        "start.lock",
    ] {
        let path = store.join(rel);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        std::fs::write(path, b"").expect("write");
    }
    store
}

/// Every path entry an inline payload denies: the sandbox's `denyRead` and
/// `denyWrite`, and the path inside each `permissions.deny` rule.
fn denied_paths(payload: &Value) -> Vec<String> {
    let list = |pointer: &str| -> Vec<String> {
        payload
            .pointer(pointer)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    let mut out = list("/sandbox/filesystem/denyRead");
    out.extend(list("/sandbox/filesystem/denyWrite"));
    out
}

/// #14843: a worker's launch payload denies the trusty-memory store to the
/// sandbox and to the Read and Edit tools (an `Edit` rule covers Write),
/// under the `TRUSTY_DATA_DIR_OVERRIDE` set at launch, with and without the
/// opt-in; the daemon socket, its lock and `start.lock` stay reachable, and
/// the socket stays allowed.
/// Red before the fix: no launch denied the store.
#[test]
#[serial_test::serial]
fn a_worker_payload_denies_the_store_under_the_override_14843() {
    use crate::core::worker_sandbox::worker_launch_sandbox;
    let fx = Fx::new();
    let data = fx.root.join("data");
    let store = memory_store_under(&data);
    let _env = sockets_under(&data);
    let (ws, home) = (fx.root.join("ws"), fx.root.join("home"));
    let palaces = store.join("palaces").display().to_string();
    let backups = store.join("backups").display().to_string();
    for opted_in in [false, true] {
        let worker =
            worker_launch_sandbox(opted_in, Some("1"), &ws, Some(&home)).expect("a payload");
        for key in ["denyRead", "denyWrite"] {
            let list = worker
                .pointer(&format!("/sandbox/filesystem/{key}"))
                .and_then(Value::as_array)
                .expect("a list");
            for want in [&palaces, &backups] {
                assert!(
                    list.contains(&json!(want)),
                    "{opted_in} {key} lacks {want}: {list:?}"
                );
            }
        }
        let rules = worker
            .pointer("/permissions/deny")
            .and_then(Value::as_array)
            .expect("permissions.deny");
        for tool in ["Read", "Edit"] {
            let rule = format!("{tool}(/{palaces}/**)");
            assert!(rules.contains(&json!(rule)), "{opted_in} {rule}: {rules:?}");
        }
        let denied = denied_paths(&worker);
        for client in [
            "trusty-memory.sock",
            "trusty-memory.sock.lock",
            "start.lock",
            "",
        ] {
            let path = store.join(client);
            assert!(
                !denied.iter().any(|d| path.starts_with(d)),
                "{opted_in}: `{}` must stay reachable: {denied:?}",
                path.display()
            );
        }
        let socket = store.join("trusty-memory.sock").display().to_string();
        let all = worker.pointer("/sandbox/network/allowAllUnixSockets") == Some(&json!(true));
        assert!(
            all || sockets(&worker).contains(&socket),
            "{opted_in}: the socket"
        );
    }
}

/// #14843: the PM and agent roles are unchanged: neither payload names a
/// store path, under the same override and store.
/// Red before the fix: the agent role denied the store.
#[test]
#[serial_test::serial]
fn the_pm_and_agent_payloads_name_no_store_path_14843() {
    use crate::core::claude_sandbox::inline_sandbox_settings;
    let fx = Fx::new();
    let data = fx.root.join("data");
    let store = memory_store_under(&data);
    let _env = sockets_under(&data);
    let inputs = launch_sandbox_inputs(&fx.root.join("ws"), &fx.root.join("home"));
    let store_text = store.display().to_string();
    for role in [SandboxRole::Pm, SandboxRole::Agent] {
        let payload = inline_sandbox_settings(role, &inputs);
        assert!(
            !denied_paths(&payload)
                .iter()
                .any(|d| d.starts_with(&store_text)),
            "{role:?}: {payload}"
        );
        let rules = payload
            .pointer("/permissions/deny")
            .expect("permissions.deny");
        assert!(
            !rules.to_string().contains(&store_text),
            "{role:?}: {rules}"
        );
    }
}

/// #14843: an override under a symlinked parent, whose data dir does not
/// exist yet, denies the real path the seatbelt matches, in `denyRead`,
/// `denyWrite` and `permissions.deny`, never the symlinked spelling.
/// Red before the fix: a data dir that did not exist kept the link path.
#[test]
#[cfg(unix)]
#[serial_test::serial]
fn an_override_under_a_symlinked_parent_denies_the_real_path_14843() {
    use crate::core::worker_sandbox::worker_launch_sandbox;
    let fx = Fx::new();
    std::fs::create_dir_all(fx.root.join("real")).expect("mkdir");
    std::os::unix::fs::symlink(fx.root.join("real"), fx.root.join("link")).expect("symlink");
    let _env = sockets_under(&fx.root.join("link/data"));
    let (ws, home) = (fx.root.join("ws"), fx.root.join("home"));
    let agent = worker_launch_sandbox(false, None, &ws, Some(&home)).expect("a payload");
    let real = fx.root.join("real/data/trusty-memory/palaces");
    let real = real.display().to_string();
    let link = fx.root.join("link").display().to_string();
    for key in ["denyRead", "denyWrite"] {
        let list = agent
            .pointer(&format!("/sandbox/filesystem/{key}"))
            .and_then(Value::as_array)
            .expect("a list");
        assert!(list.contains(&json!(real)), "{key} lacks {real}: {list:?}");
        assert!(
            !list
                .iter()
                .any(|e| e.as_str().is_some_and(|p| p.starts_with(&link))),
            "{key} names the symlinked spelling: {list:?}"
        );
    }
    let rules = agent
        .pointer("/permissions/deny")
        .and_then(Value::as_array)
        .expect("permissions.deny");
    for rule in [format!("Read(/{real}/**)"), format!("Edit(/{real}/**)")] {
        assert!(rules.contains(&json!(rule)), "{rule}: {rules:?}");
    }
    assert!(
        !rules.iter().any(|r| r.to_string().contains(&link)),
        "{rules:?}"
    );
}
