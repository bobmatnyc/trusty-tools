use super::*;

#[tokio::test]
async fn top_level_default_client_is_bounded_against_a_stalled_daemon() {
    // Why: issue #2517 — the top-level `tm` CLI (`bin/tm/main.rs`) used to
    // mint its own bare, unbounded `reqwest::Client::new()` instead of
    // reusing `DaemonClient`'s bounded client, so `tm status` against a
    // daemon that accepts the TCP connection but never answers hung for the
    // OS-level socket timeout (observed 55.63s live-verify) instead of the
    // intended ~10s request bound. `main.rs` now calls
    // `client::http_client::default_client()` directly — the SAME function
    // `DaemonClient::new` calls — so this test exercises the real
    // production bounds (not `config`'s scaled-down test bounds) end-to-end
    // against a stalled listener, pinning that the public wrapper is not
    // accidentally an unbounded client in disguise.
    // What: builds a client via `default_client()`, issues a GET against a
    // `TcpListener` that accepts but never answers, and asserts the call
    // errors comfortably within the 10s production request bound.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind stalling listener");
    let addr = listener.local_addr().expect("read local_addr");

    let client = default_client();
    let url = format!("http://{addr}/");

    let start = std::time::Instant::now();
    let result = client.get(&url).send().await;
    let elapsed = start.elapsed();

    // `listener` stays alive (dropped at function end) for the whole
    // request so the connection stalls rather than being refused outright.
    assert!(result.is_err(), "expected the stalled request to time out");
    assert!(
        elapsed < std::time::Duration::from_secs(15),
        "request took {elapsed:?}, expected it to be bounded by the ~10s production \
         timeout, not the OS-level socket timeout (issue #2517 regression)"
    );
}

#[test]
fn base_url_is_stored() {
    let client = DaemonClient::new("http://127.0.0.1:7880");
    assert_eq!(client.base_url(), "http://127.0.0.1:7880");
}

#[test]
fn with_client_reuses_passed_client() {
    // Why: callers that configured a `reqwest::Client` (TLS/timeout/proxy/pool)
    // must keep that configuration; `with_client` adopts the passed client
    // verbatim instead of minting a fresh default one.
    let configured = reqwest::Client::new();
    let client = DaemonClient::with_client(configured, "http://127.0.0.1:7880");
    assert_eq!(client.base_url(), "http://127.0.0.1:7880");
}

#[test]
fn set_base_url_repoints_client() {
    // Why: a long-lived UI must follow the daemon to a new ephemeral port
    // after a restart; `set_base_url` is what makes that re-pointing possible.
    let mut client = DaemonClient::new("http://127.0.0.1:7880");
    client.set_base_url("http://127.0.0.1:54321");
    assert_eq!(client.base_url(), "http://127.0.0.1:54321");
}

#[tokio::test]
async fn launch_session_errors_when_daemon_unreachable() {
    // Why: `/connect <dir>` launches via `launch_session`; when the daemon is
    // unreachable (port 0 never connects) the error must surface rather than
    // proceeding to spawn tmux against an unregistered session.
    // #8545: pinned to a temp home so any prep that did run could never reach
    // the operator's.
    let home = crate::test_support::hermetic_temp_dir();
    let client = DaemonClient::new("http://127.0.0.1:0").with_home(home.path());
    let result = client.launch_session("/tmp/no-such-project").await;
    assert!(result.is_err(), "expected launch to fail with no daemon");
}

/// #8719: an unreachable daemon fails the launch BEFORE session prep, so
/// neither the project nor the home gains a file.
#[tokio::test]
async fn launch_session_writes_nothing_when_daemon_unreachable() {
    let home = crate::test_support::hermetic_temp_dir();
    let project = crate::test_support::hermetic_temp_dir();
    let client = DaemonClient::new("http://127.0.0.1:0").with_home(home.path());
    let workdir = project.path().to_string_lossy().into_owned();
    let result = client.launch_session(&workdir).await;
    assert!(result.is_err(), "expected launch to fail with no daemon");
    for (what, dir) in [("project", project.path()), ("home", home.path())] {
        let written: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(
            written.is_empty(),
            "{what} gained {written:?} on a failed launch"
        );
    }
}

/// Make `checkout/data` a folder with the layout of a bare repository; with
/// `in_checkout`, `checkout` gets a `.git` entry.
fn bare_shape_below(checkout: &std::path::Path, in_checkout: bool) -> std::path::PathBuf {
    let folder = checkout.join("data");
    for sub in ["objects", "refs"] {
        std::fs::create_dir_all(folder.join(sub)).unwrap();
    }
    std::fs::write(folder.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    if in_checkout {
        std::fs::create_dir(checkout.join(".git")).unwrap();
    }
    folder
}

/// The TUI `/launch` refuses a bare-shaped folder inside a checkout and
/// writes nothing to it or to the home.
#[tokio::test]
async fn launch_session_bare_shape_in_a_checkout_is_refused() {
    let home = crate::test_support::hermetic_temp_dir();
    let checkout = crate::test_support::hermetic_temp_dir();
    let folder = bare_shape_below(checkout.path(), true);
    let client = DaemonClient::new("http://127.0.0.1:0").with_home(home.path());
    for dir in [folder.clone(), folder.join("refs")] {
        let err = client.launch_session(&dir.to_string_lossy()).await;
        let msg = err.expect_err("the folder is refused").to_string();
        assert!(msg.contains("Start in the project folder"), "{msg}");
        assert!(!dir.join(".trusty-mpm").exists(), "prep ran");
    }
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
}

/// The TUI `/connect` refuses the same folder.
#[tokio::test]
async fn connect_session_bare_shape_in_a_checkout_is_refused() {
    let home = crate::test_support::hermetic_temp_dir();
    let checkout = crate::test_support::hermetic_temp_dir();
    let folder = bare_shape_below(checkout.path(), true);
    let client = DaemonClient::new("http://127.0.0.1:0").with_home(home.path());
    for dir in [folder.clone(), folder.join("refs")] {
        let err = client.connect_session(&dir.to_string_lossy()).await;
        let msg = err.expect_err("the folder is refused").to_string();
        assert!(msg.contains("Start in the project folder"), "{msg}");
    }
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
}

/// Outside a checkout, both get past the folder check to the daemon.
#[tokio::test]
async fn client_session_bare_shape_outside_a_checkout_is_accepted() {
    let home = crate::test_support::hermetic_temp_dir();
    let parent = crate::test_support::hermetic_temp_dir();
    let folder = bare_shape_below(parent.path(), false);
    let workdir = folder.to_string_lossy().into_owned();
    let client = DaemonClient::new("http://127.0.0.1:0").with_home(home.path());
    for result in [
        client.launch_session(&workdir).await,
        client.connect_session(&workdir).await,
    ] {
        let msg = result.expect_err("no daemon answers").to_string();
        assert!(!msg.contains("project folder"), "{msg}");
    }
}

/// #8719: with a reachable daemon, prep runs — under the pinned home — before
/// the tmux step; a failed tmux create is reported as such.
///
/// Why: restores the coverage the pre-#8719 unreachable-daemon test gave (prep
/// lands under `with_home`, never the operator's home), now that an unreachable
/// daemon stops the launch before prep.
/// What: a fake listener answers `GET /health` and `POST /sessions` with 200;
/// a fake `tmux` exits 1 inside a `with_tmux_binary` scope, so no real tmux
/// server is touched.
#[tokio::test]
async fn launch_session_prepares_under_the_pinned_home_before_tmux() {
    use std::future::IntoFuture as _;

    let router = axum::Router::new()
        .route("/health", axum::routing::get(|| async { "ok" }))
        // #10101 D3c: the name rule reads both registries first.
        .route(
            "/api/v1/sessions/managed",
            axum::routing::get(|| async { axum::Json(serde_json::json!({"sessions": []})) }),
        )
        .route(
            "/sessions",
            axum::routing::post(|| async {
                axum::Json(serde_json::json!({"name": "tm-8719-fake"}))
            })
            .get(|| async { axum::Json(serde_json::json!({"sessions": []})) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, router).into_future());

    let bin_dir = tempfile::tempdir().unwrap();
    let tmux = bin_dir.path().join("fake-tmux");
    // See #10248
    trusty_common::exec_stub::write_executable(
        &tmux,
        "#!/bin/sh\necho 'fake tmux refuses' >&2\nexit 1\n",
    )
    .unwrap();

    let home = crate::test_support::hermetic_temp_dir();
    let project = crate::test_support::hermetic_temp_dir();
    let workdir = project.path().to_string_lossy().into_owned();
    let client = DaemonClient::new(format!("http://{addr}")).with_home(home.path());
    let result = crate::core::tmux::with_tmux_binary(tmux, client.launch_session(&workdir)).await;

    let err = result.expect_err("a failed tmux create must fail the launch");
    assert!(
        err.to_string()
            .contains("failed to create tmux session tm-8719-fake"),
        "{err}"
    );
    // Prep's trust seed and agent deploy land under the pinned home.
    for written in [".claude.json", ".claude"] {
        assert!(
            home.path().join(written).exists(),
            "prep did not write {written} under the pinned home"
        );
    }
}

/// #9999: `session_connect`'s prep seeds the user tier's trust under the config dir —
/// `CLAUDE_CONFIG_DIR` in production, pinned here — never `<home>/.claude`.
#[tokio::test]
async fn launch_session_writes_the_user_tier_under_the_config_dir_9999() {
    use std::future::IntoFuture as _;

    let router = axum::Router::new()
        .route("/health", axum::routing::get(|| async { "ok" }))
        // #10101 D3c: the name rule reads both registries first.
        .route(
            "/api/v1/sessions/managed",
            axum::routing::get(|| async { axum::Json(serde_json::json!({"sessions": []})) }),
        )
        .route(
            "/sessions",
            axum::routing::post(|| async {
                axum::Json(serde_json::json!({"name": "tm-9999-fake"}))
            })
            .get(|| async { axum::Json(serde_json::json!({"sessions": []})) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, router).into_future());
    let bin_dir = tempfile::tempdir().unwrap();
    let tmux = bin_dir.path().join("fake-tmux");
    // See #10248
    trusty_common::exec_stub::write_executable(&tmux, "#!/bin/sh\nexit 1\n").unwrap();

    let home = crate::test_support::hermetic_temp_dir();
    let config_dir = crate::test_support::hermetic_temp_dir();
    let project = crate::test_support::hermetic_temp_dir();
    let workdir = project.path().to_string_lossy().into_owned();
    let client = DaemonClient::new(format!("http://{addr}"))
        .with_home(home.path())
        .with_claude_config_dir(config_dir.path());
    let result = crate::core::tmux::with_tmux_binary(tmux, client.launch_session(&workdir)).await;
    assert!(result.is_err(), "the fake tmux ends this launch");

    // #12077: no `statusLine` in either tier; the `--settings` body carries it.
    let user = std::fs::read_to_string(config_dir.path().join("settings.json")).unwrap_or_default();
    assert!(!user.contains("statusLine"), "{user}");
    assert!(config_dir.path().join(".claude.json").exists());
    assert!(!home.path().join(".claude").join("settings.json").exists());
    assert!(!home.path().join(".claude.json").exists());
}

/// #13351: the TUI `/launch` in a sandbox, with the caller's live config dir as
/// `CLAUDE_CONFIG_DIR`, leaves that dir byte-identical; an unknown sandbox dir
/// refuses the launch before prep.
///
/// What: `launch_session` under a pinned home outside the sandbox, the live
/// dir pinned as the config dir and a [`crate::core::launch_home::SandboxScope`]
/// pinned. Red before #13351 round 2: the launch took the pinned (live) dir
/// unchecked, so prep wrote the trust seed into the live `.claude.json`.
/// Test: itself.
#[tokio::test]
async fn launch_session_in_a_sandbox_leaves_the_live_config_dir_byte_identical_13351() {
    use crate::core::launch_home::SandboxScope;
    let bin_dir = tempfile::tempdir().unwrap();
    let tmux = bin_dir.path().join("fake-tmux");
    // See #10248
    trusty_common::exec_stub::write_executable(&tmux, "#!/bin/sh\nexit 1\n").unwrap();
    let home = crate::test_support::hermetic_temp_dir();
    let live = crate::test_support::hermetic_temp_dir();
    let sandbox = crate::test_support::hermetic_temp_dir();
    let sandbox = std::fs::canonicalize(sandbox.path()).unwrap();
    let project = crate::test_support::hermetic_temp_dir();
    let workdir = project.path().to_string_lossy().into_owned();
    let seeded = "{\n  \"model\": \"opus\"\n}\n";
    std::fs::write(live.path().join("settings.json"), seeded).unwrap();
    std::fs::write(live.path().join(".claude.json"), seeded).unwrap();
    let url = spawn_launch_stub_12048().await;
    let client_in = |scope: SandboxScope| {
        DaemonClient::new(url.clone())
            .with_home(home.path())
            .with_claude_config_dir(live.path())
            .with_sandbox_scope(scope)
    };

    let scope = SandboxScope::Root(sandbox.clone());
    let ours = scope.claude_config_dir().expect("a sandbox config dir");
    let client = client_in(scope);
    let result = crate::core::tmux::with_tmux_binary(tmux.clone(), client.launch_session(&workdir));
    assert!(result.await.is_err(), "the fake tmux ends this launch");
    for file in ["settings.json", ".claude.json"] {
        assert_eq!(
            std::fs::read(live.path().join(file)).unwrap(),
            seeded.as_bytes(),
            "{file}"
        );
    }
    assert!(
        ours.join(".claude.json").exists(),
        "the trust seed lands in the sandbox"
    );

    let client = client_in(SandboxScope::Unresolved("no data dir".to_owned()));
    let result = crate::core::tmux::with_tmux_binary(tmux, client.launch_session(&workdir)).await;
    let err = result.expect_err("an unknown sandbox dir refuses the launch");
    assert!(err.to_string().contains("sandbox dir is unknown"), "{err}");
    assert_eq!(
        std::fs::read(live.path().join(".claude.json")).unwrap(),
        seeded.as_bytes()
    );
    assert!(
        !home.path().join(".claude.json").exists(),
        "nothing written under the home"
    );
}

/// Every file under `dir`, with its bytes (#13351).
fn tree_bytes_13351(
    dir: &std::path::Path,
) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        for path in std::fs::read_dir(&cur)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
        {
            if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                stack.push(path);
            } else {
                out.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
    }
    out
}

/// Seed the live `<home>/.trusty-tools/trusty-mpm/claude-config` as an
/// operator's real home holds it; returns that dir (#13351).
fn seed_live_home_13351(home: &std::path::Path) -> std::path::PathBuf {
    let live = crate::core::trusty_tools_config::managed_claude_config_dir_at(home);
    for sub in ["agents", "skills/operator-skill"] {
        std::fs::create_dir_all(live.join(sub)).unwrap();
    }
    std::fs::write(live.join("agents/operator-agent.md"), "operator agent\n").unwrap();
    std::fs::write(
        live.join("skills/operator-skill/SKILL.md"),
        "operator skill\n",
    )
    .unwrap();
    std::fs::write(live.join("settings.json"), "{\n  \"model\": \"opus\"\n}\n").unwrap();
    std::fs::write(live.join(".claude.json"), "{}\n").unwrap();
    live
}

/// A fake `tmux` that exits 1, inside the returned temp dir (#13351).
fn failing_tmux_13351() -> (tempfile::TempDir, std::path::PathBuf) {
    let bin_dir = tempfile::tempdir().unwrap();
    let tmux = bin_dir.path().join("fake-tmux");
    // See #10248
    trusty_common::exec_stub::write_executable(&tmux, "#!/bin/sh\nexit 1\n").unwrap();
    (bin_dir, tmux)
}

/// #13351: a sandboxed TUI `/launch` takes its home from the sandbox, so the
/// whole real home — including the live claude-config dir nested under it, as
/// in production — is byte-identical afterwards.
///
/// What: the pinned home stands in for the process home and holds the live
/// `<home>/.trusty-tools/trusty-mpm/claude-config`, also pinned as the config
/// dir. Red before #13351 PR 2: `launch_session` built `FrameworkPaths` from
/// that home, so prep deployed the bundled agents and skills into the live
/// `agents/` and `skills/`, and nothing landed under `<sandbox>/home`.
/// Test: itself.
#[tokio::test]
async fn a_sandboxed_launch_deploys_nothing_under_the_real_home_13351() {
    use crate::core::launch_home::SandboxScope;
    let (_bin_dir, tmux) = failing_tmux_13351();
    let home = crate::test_support::hermetic_temp_dir();
    let live = seed_live_home_13351(home.path());
    // #13351: the whole real home, not only the claude-config subtree.
    let before = tree_bytes_13351(home.path());
    let sandbox = crate::test_support::hermetic_temp_dir();
    let sandbox = std::fs::canonicalize(sandbox.path()).unwrap();
    let project = crate::test_support::hermetic_temp_dir();
    let workdir = project.path().to_string_lossy().into_owned();
    let url = spawn_launch_stub_12048().await;
    let client = DaemonClient::new(url)
        .with_home(home.path())
        .with_claude_config_dir(&live)
        .with_sandbox_scope(SandboxScope::Root(sandbox.clone()));

    let result = crate::core::tmux::with_tmux_binary(tmux, client.launch_session(&workdir));
    assert!(result.await.is_err(), "the fake tmux ends this launch");
    assert_eq!(
        tree_bytes_13351(home.path()),
        before,
        "the real home changed"
    );
    assert!(
        sandbox.join("home").join(".trusty-mpm").exists(), // path-literal: allow (#13351 test asserts the sandbox home)
        "prep ran under the sandbox home"
    );
}

/// #13351: a sandboxed TUI `/connect` writes its `--settings` body under
/// `<sandbox>/home`, so the whole real home is byte-identical afterwards.
///
/// What: the same pinned real home and sandbox scope as the `/launch` test;
/// `/connect` runs no prep. It writes two things under a home: the
/// `--settings` body `client_prompt_spec` provisions, and, once tmux created
/// the session, the launch spec `send_client_spec` writes. The stub refuses
/// the registration, so this test covers the body only; the launch spec is
/// `a_sandboxed_launch_spec_lands_under_the_sandbox_home_13351`. Red while
/// `connect_session` passed the pinned real home: the body landed in that
/// home's session-settings dir and the snapshot gained a file.
/// Test: itself.
#[tokio::test]
async fn a_sandboxed_connect_writes_nothing_under_the_real_home_13351() {
    use crate::core::launch_home::SandboxScope;
    let (_bin_dir, tmux) = failing_tmux_13351();
    let home = crate::test_support::hermetic_temp_dir();
    let live = seed_live_home_13351(home.path());
    let before = tree_bytes_13351(home.path());
    let sandbox = crate::test_support::hermetic_temp_dir();
    let sandbox = std::fs::canonicalize(sandbox.path()).unwrap();
    let project = crate::test_support::hermetic_temp_dir();
    let workdir = project.path().to_string_lossy().into_owned();
    let url = spawn_launch_stub_12048().await;
    let client = DaemonClient::new(url)
        .with_home(home.path())
        .with_claude_config_dir(&live)
        .with_sandbox_scope(SandboxScope::Root(sandbox.clone()));

    let result = crate::core::tmux::with_tmux_binary(tmux, client.connect_session(&workdir));
    assert!(result.await.is_err(), "the stub refuses the registration");
    assert_eq!(
        tree_bytes_13351(home.path()),
        before,
        "the real home changed"
    );
    let ours = crate::core::paths::FrameworkPaths::try_under_home(sandbox.join("home"))
        .expect("no install.toml in the sandbox home")
        .crate_config_root()
        .join(crate::core::launch_policy::carrier::SESSION_SETTINGS_DIR);
    assert!(ours.exists(), "no settings body under {}", ours.display());
}

/// A fake `tmux` that logs every argv to `argv.log` and exits 0, both inside
/// the returned temp dir (#13351).
fn logging_tmux_13351() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let bin_dir = tempfile::tempdir().unwrap();
    let log = bin_dir.path().join("argv.log");
    let tmux = bin_dir.path().join("fake-tmux");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
        log.display()
    );
    // See #10248
    trusty_common::exec_stub::write_executable(&tmux, script).unwrap();
    (bin_dir, tmux, log)
}

/// #13351: the launch spec a sandboxed TUI `/launch` or `/connect` writes
/// once tmux created the session lands under `<sandbox>/home`, so the whole
/// real home is byte-identical; an unknown sandbox dir writes nothing and
/// types nothing.
///
/// What: `send_client_spec` for a PM spec with a fake tmux that succeeds, so
/// the spec is written, the line typed and the call answers `Ok`. Red while
/// `send_client_spec` took the pinned real home: the spec landed in that
/// home's `launch-specs` dir and the snapshot gained a file.
/// Test: itself.
#[serial_test::serial]
#[tokio::test]
async fn a_sandboxed_launch_spec_lands_under_the_sandbox_home_13351() {
    use crate::core::launch_home::SandboxScope;
    let (_bin_dir, tmux, log) = logging_tmux_13351();
    let home = crate::test_support::hermetic_temp_dir();
    let live = seed_live_home_13351(home.path());
    let before = tree_bytes_13351(home.path());
    let sandbox = crate::test_support::hermetic_temp_dir();
    let sandbox = std::fs::canonicalize(sandbox.path()).unwrap();
    let scope = SandboxScope::Root(sandbox.clone());
    let sandbox_home = scope.launch_home(None).unwrap().expect("a sandbox home");
    let spec = crate::runtime::launch_spec::LaunchSpec {
        session_id: String::new(),
        launch_id: String::new(),
        cwd: sandbox.clone(),
        program: "claude".to_owned(),
        args: Vec::new(),
        env_unset: Vec::new(),
        env_set: Vec::new(),
    };
    let client_in = |scope: SandboxScope| {
        DaemonClient::new("http://127.0.0.1:1")
            .with_home(home.path())
            .with_claude_config_dir(&live)
            .with_sandbox_scope(scope)
    };

    let client = client_in(scope);
    crate::core::tmux::with_tmux_binary(tmux.clone(), async {
        client.send_client_spec(None, "tm-sbx-13351", &spec)
    })
    .await
    .expect("the fake tmux accepts the launch");
    assert!(
        std::fs::read_to_string(&log).unwrap().contains("send-keys"),
        "the launch line was typed"
    );
    assert_eq!(
        tree_bytes_13351(home.path()),
        before,
        "the real home changed"
    );
    let ours = crate::runtime::cli_launch::spec_dir(Some(&sandbox_home)).expect("a spec dir");
    assert!(
        std::fs::read_dir(&ours).is_ok_and(|mut d| d.next().is_some()),
        "no launch spec under {}",
        ours.display()
    );

    std::fs::remove_file(&log).unwrap();
    let client = client_in(SandboxScope::Unresolved("no data dir".to_owned()));
    let err = crate::core::tmux::with_tmux_binary(tmux, async {
        client.send_client_spec(None, "tm-sbx-13351", &spec)
    })
    .await
    .expect_err("an unknown sandbox dir refuses the launch spec");
    assert!(err.to_string().contains("sandbox dir is unknown"), "{err}");
    assert!(!log.exists(), "tmux ran for a refused launch spec");
    assert_eq!(tree_bytes_13351(home.path()), before);
}

/// #13351: a TUI `/connect` with an unknown sandbox dir refuses before any
/// write: no prompt-spec body, no daemon call, no tmux call, and the whole
/// real home byte-identical.
///
/// What: `connect_session` under [`crate::core::launch_home::SandboxScope::Unresolved`]
/// with a pinned real home and a logging fake tmux, against a daemon URL
/// nothing listens on. Coverage for the refusal at the top of
/// `connect_session`; red if that refusal falls back to the pinned home,
/// since the `--settings` body then lands in the real home.
/// Test: itself.
#[tokio::test]
async fn a_connect_with_an_unknown_sandbox_dir_refuses_before_any_write_13351() {
    use crate::core::launch_home::SandboxScope;
    let (_bin_dir, tmux, log) = logging_tmux_13351();
    let home = crate::test_support::hermetic_temp_dir();
    let live = seed_live_home_13351(home.path());
    let before = tree_bytes_13351(home.path());
    let project = crate::test_support::hermetic_temp_dir();
    let workdir = project.path().to_string_lossy().into_owned();
    let client = DaemonClient::new("http://127.0.0.1:1")
        .with_home(home.path())
        .with_claude_config_dir(&live)
        .with_sandbox_scope(SandboxScope::Unresolved("no data dir".to_owned()));

    let result = crate::core::tmux::with_tmux_binary(tmux, client.connect_session(&workdir));
    let err = result
        .await
        .expect_err("an unknown sandbox dir refuses the connect");
    let text = err.to_string();
    assert!(text.contains("refusing to connect"), "{text}");
    assert!(text.contains("sandbox dir is unknown"), "{text}");
    assert!(!log.exists(), "tmux ran for a refused connect");
    assert_eq!(
        tree_bytes_13351(home.path()),
        before,
        "the real home changed"
    );
}

/// #13351: a TUI `/launch` with an unknown sandbox dir refuses before the
/// daemon is asked anything, since the name rule can resume a stopped session.
///
/// What: `launch_session` under [`crate::core::launch_home::SandboxScope::Unresolved`]
/// against a daemon URL nothing listens on. Red while the refusal sat after
/// the health probe and the name rule: the error was the failed probe.
/// Test: itself.
#[tokio::test]
async fn a_launch_with_an_unknown_sandbox_dir_refuses_before_any_daemon_call_13351() {
    use crate::core::launch_home::SandboxScope;
    let (_bin_dir, tmux, log) = logging_tmux_13351();
    let home = crate::test_support::hermetic_temp_dir();
    let live = seed_live_home_13351(home.path());
    let before = tree_bytes_13351(home.path());
    let project = crate::test_support::hermetic_temp_dir();
    let workdir = project.path().to_string_lossy().into_owned();
    let client = DaemonClient::new("http://127.0.0.1:1")
        .with_home(home.path())
        .with_claude_config_dir(&live)
        .with_sandbox_scope(SandboxScope::Unresolved("no data dir".to_owned()));

    let result = crate::core::tmux::with_tmux_binary(tmux, client.launch_session(&workdir));
    let err = result
        .await
        .expect_err("an unknown sandbox dir refuses the launch");
    let text = err.to_string();
    assert!(text.contains("sandbox dir is unknown"), "{text}");
    assert!(!log.exists(), "tmux ran for a refused launch");
    assert_eq!(
        tree_bytes_13351(home.path()),
        before,
        "the real home changed"
    );
}

/// The [`spawn_launch_stub_12048`] daemon, counting every request (#13351).
async fn counting_stub_13351() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::future::IntoFuture as _;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let empty = || async { axum::Json(serde_json::json!({"sessions": []})) };
    let router = axum::Router::new()
        .route("/health", axum::routing::get(|| async { "ok" }))
        .route("/api/v1/sessions/managed", axum::routing::get(empty))
        .route("/sessions", axum::routing::get(empty))
        .layer(axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                seen.fetch_add(1, Ordering::SeqCst);
                next.run(req)
            },
        ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, router).into_future());
    (format!("http://{addr}"), hits)
}

/// Write `<sandbox>/home/.trusty-tools/install.toml` naming `config_dir` (#13351).
fn sandbox_install_toml_13351(sandbox: &std::path::Path, config_dir: &std::path::Path) {
    let tools = sandbox
        .join("home")
        .join(trusty_common::install_paths::TOOLS_DIR_NAME);
    std::fs::create_dir_all(&tools).unwrap();
    let install = format!("config_dir = {:?}\n", config_dir.display().to_string());
    std::fs::write(tools.join("install.toml"), install).unwrap();
}

/// Run `/launch` and `/connect` in `sandbox`; each must be refused with a text
/// naming `led_out`, with no daemon or tmux call and `live` byte-identical
/// (#13351).
async fn refused_out_of_the_sandbox_13351(
    sandbox: &std::path::Path,
    live: &std::path::Path,
    led_out: &std::path::Path,
) {
    use crate::core::launch_home::SandboxScope;
    let (_bin_dir, tmux, log) = logging_tmux_13351();
    let home = crate::test_support::hermetic_temp_dir();
    let project = crate::test_support::hermetic_temp_dir();
    let workdir = project.path().to_string_lossy().into_owned();
    let (url, hits) = counting_stub_13351().await;
    let client = DaemonClient::new(url)
        .with_home(home.path())
        .with_sandbox_scope(SandboxScope::Root(sandbox.to_path_buf()));
    let before = tree_bytes_13351(live);
    for action in ["launch", "connect"] {
        let result = crate::core::tmux::with_tmux_binary(tmux.clone(), async {
            match action {
                "launch" => client.launch_session(&workdir).await,
                _ => client.connect_session(&workdir).await,
            }
        })
        .await;
        assert_eq!(tree_bytes_13351(live), before, "{action}: outside changed");
        let calls = hits.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(calls, 0, "{action}: the daemon was called");
        let text = result.expect_err("a path that leads out").to_string();
        assert!(
            text.contains(&format!("refusing to {action}")),
            "{action}: {text}"
        );
        assert!(
            text.contains(&led_out.display().to_string()),
            "{action}: {text}"
        );
        assert!(!text.contains("sandbox dir is unknown"), "{action}: {text}");
        assert!(!log.exists(), "{action}: tmux ran");
    }
}

/// #13351: a sandboxed TUI `/launch` or `/connect` whose sandbox `install.toml`
/// names a `config_dir` outside the sandbox is refused before any daemon call.
///
/// Red before the fix: `/launch` probed the daemon and deployed into that dir.
/// Test: itself.
#[tokio::test]
async fn a_sandboxed_launch_and_connect_refuse_a_config_dir_outside_the_sandbox_13351() {
    let live = crate::test_support::hermetic_temp_dir();
    let live = std::fs::canonicalize(live.path()).unwrap();
    std::fs::write(live.join("operator.txt"), "operator\n").unwrap();
    let sandbox = crate::test_support::hermetic_temp_dir();
    let sandbox = std::fs::canonicalize(sandbox.path()).unwrap();
    sandbox_install_toml_13351(&sandbox, &live);
    refused_out_of_the_sandbox_13351(&sandbox, &live, &live).await;
}

/// #13351: `/connect` alone, against a config dir outside the sandbox, writes
/// no `--settings` body there.
///
/// Red before the fix: the body landed in that dir before the first daemon
/// call. Separate from the `/launch` test, whose loop stops at `/launch`.
/// Test: itself.
#[tokio::test]
async fn a_sandboxed_connect_writes_nothing_to_a_config_dir_outside_13351() {
    use crate::core::launch_home::SandboxScope;
    let (_bin_dir, tmux) = failing_tmux_13351();
    let live = crate::test_support::hermetic_temp_dir();
    let live = std::fs::canonicalize(live.path()).unwrap();
    let sandbox = crate::test_support::hermetic_temp_dir();
    let sandbox = std::fs::canonicalize(sandbox.path()).unwrap();
    sandbox_install_toml_13351(&sandbox, &live);
    let home = crate::test_support::hermetic_temp_dir();
    let project = crate::test_support::hermetic_temp_dir();
    let workdir = project.path().to_string_lossy().into_owned();
    let client = DaemonClient::new("http://127.0.0.1:1")
        .with_home(home.path())
        .with_sandbox_scope(SandboxScope::Root(sandbox));
    let result = crate::core::tmux::with_tmux_binary(tmux, client.connect_session(&workdir));
    let err = result.await.expect_err("the config dir leads out");
    assert!(
        tree_bytes_13351(&live).is_empty(),
        "the outside dir changed"
    );
    assert!(
        err.to_string().contains(&live.display().to_string()),
        "{err}"
    );
}

/// #13351: a claude-config dir under the sandbox home that links out refuses
/// `/launch` before the daemon is asked anything, since the name rule can
/// resume a stopped session and answer `Ok`.
///
/// Red before the fix: the refusal followed the health probe and the name rule.
/// Test: itself.
#[cfg(unix)]
#[tokio::test]
async fn a_sandbox_claude_config_that_links_out_refuses_before_any_daemon_call_13351() {
    let live = crate::test_support::hermetic_temp_dir();
    let live = std::fs::canonicalize(live.path()).unwrap();
    let sandbox = crate::test_support::hermetic_temp_dir();
    let sandbox = std::fs::canonicalize(sandbox.path()).unwrap();
    let ours =
        crate::core::trusty_tools_config::managed_claude_config_dir_at(&sandbox.join("home"));
    std::fs::create_dir_all(ours.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&live, &ours).unwrap();
    refused_out_of_the_sandbox_13351(&sandbox, &live, &ours).await;
}

/// #13351: a `<sandbox>/home` that links out is refused as a path that leads
/// out, naming it, never as an unknown sandbox dir.
///
/// Red before the fix: every refusal read "the sandbox dir is unknown".
/// Test: itself.
#[cfg(unix)]
#[tokio::test]
async fn a_sandbox_home_that_links_out_is_named_in_the_refusal_13351() {
    let live = crate::test_support::hermetic_temp_dir();
    let live = std::fs::canonicalize(live.path()).unwrap();
    let sandbox = crate::test_support::hermetic_temp_dir();
    let sandbox = std::fs::canonicalize(sandbox.path()).unwrap();
    let home = sandbox.join("home");
    std::os::unix::fs::symlink(&live, &home).unwrap();
    refused_out_of_the_sandbox_13351(&sandbox, &live, &home).await;
}

/// #13351: a config dir inside the sandbox but beside `home`, as
/// `sandbox_daemon.sh --config-dir` sets up, stays allowed: `/launch` deploys
/// there.
///
/// Test: itself.
#[tokio::test]
async fn a_sandbox_config_dir_beside_home_is_allowed_13351() {
    use crate::core::launch_home::SandboxScope;
    let (_bin_dir, tmux) = failing_tmux_13351();
    let sandbox = crate::test_support::hermetic_temp_dir();
    let sandbox = std::fs::canonicalize(sandbox.path()).unwrap();
    let cfg = sandbox.join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    sandbox_install_toml_13351(&sandbox, &cfg);
    let home = crate::test_support::hermetic_temp_dir();
    let project = crate::test_support::hermetic_temp_dir();
    let workdir = project.path().to_string_lossy().into_owned();
    let client = DaemonClient::new(spawn_launch_stub_12048().await)
        .with_home(home.path())
        .with_sandbox_scope(SandboxScope::Root(sandbox.clone()));
    let result = crate::core::tmux::with_tmux_binary(tmux, client.launch_session(&workdir)).await;
    let err = result.expect_err("the fake tmux ends this launch");
    assert!(
        err.to_string().contains("failed to create tmux session"),
        "{err}"
    );
    assert!(
        cfg.join(crate::core::paths::FRAMEWORK_DIR_NAME).exists(),
        "prep ran under the config dir"
    );
    assert!(tree_bytes_13351(home.path()).is_empty());
}

/// A stub daemon answering the launch's `/health`, name-rule and register calls.
async fn spawn_launch_stub_12048() -> String {
    use std::future::IntoFuture as _;
    let router = axum::Router::new()
        .route("/health", axum::routing::get(|| async { "ok" }))
        .route(
            "/api/v1/sessions/managed",
            axum::routing::get(|| async { axum::Json(serde_json::json!({"sessions": []})) }),
        )
        .route(
            "/sessions",
            axum::routing::post(|| async {
                axum::Json(serde_json::json!({"name": "tm-12048-fake"}))
            })
            .get(|| async { axum::Json(serde_json::json!({"sessions": []})) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, router).into_future());
    format!("http://{addr}")
}

/// Run `launch_session` under a pinned `home` whose `install.toml` is `install`,
/// with a fake `tmux` that exits 1. Returns the launch result.
async fn launch_under_install_toml_12048(
    home: &std::path::Path,
    install: &str,
) -> anyhow::Result<String> {
    let tools = home.join(trusty_common::install_paths::TOOLS_DIR_NAME);
    std::fs::create_dir_all(&tools).unwrap();
    std::fs::write(tools.join("install.toml"), install).unwrap();
    let url = spawn_launch_stub_12048().await;
    let bin_dir = tempfile::tempdir().unwrap();
    let tmux = bin_dir.path().join("fake-tmux");
    // See #10248
    trusty_common::exec_stub::write_executable(&tmux, "#!/bin/sh\nexit 1\n").unwrap();
    let project = crate::test_support::hermetic_temp_dir();
    let workdir = project.path().to_string_lossy().into_owned();
    let client = DaemonClient::new(url).with_home(home);
    crate::core::tmux::with_tmux_binary(tmux, client.launch_session(&workdir)).await
}

/// #12048: the TUI launch (`session_connect`) deploys under the `install.toml`
/// `config_dir` `tm launch` reads, never `<home>/.trusty-mpm`.
#[tokio::test]
async fn launch_session_deploys_under_the_config_dir_launch_reads_12048() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let home = tmp.path().join("home");
    let cfg = tmp.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let install = format!("config_dir = {:?}\n", cfg.display().to_string());
    let result = launch_under_install_toml_12048(&home, &install).await;
    assert!(result.is_err(), "the fake tmux ends this launch");
    assert!(
        cfg.join(".trusty-mpm").exists(),
        "prep wrote nothing under the config dir"
    );
    assert!(
        !home
            .join(trusty_common::install_paths::MPM_DIR_NAME)
            .exists(),
        "prep deployed under <home>/.trusty-mpm"
    );
}

/// #12077: the TUI launch writes its one `--settings` body under the pinned
/// home's state root — the `install.toml` `config_dir` here — never under the
/// process home, which the #8545 fence guards.
#[tokio::test]
async fn launch_session_writes_the_settings_body_under_the_pinned_home_12077() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let home = tmp.path().join("home");
    let cfg = tmp.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let install = format!("config_dir = {:?}\n", cfg.display().to_string());
    let result = launch_under_install_toml_12048(&home, &install).await;
    assert!(result.is_err(), "the fake tmux ends this launch");
    let state_root = crate::core::paths::FrameworkPaths::try_under_home(&home)
        .expect("a well-formed install.toml")
        .crate_config_root();
    assert!(state_root.starts_with(&cfg), "{}", state_root.display());
    let dir = state_root.join(crate::core::launch_policy::carrier::SESSION_SETTINGS_DIR);
    let bodies: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("no settings body under {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    let body: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&bodies[0]).unwrap()).unwrap();
    assert!(body.get("outputStyle").is_some(), "{body}");
}

/// #12048 Fail-Open Check: a malformed `install.toml` refuses the TUI launch
/// before prep deploys anything under `<home>`.
#[tokio::test]
async fn launch_session_refuses_a_malformed_install_toml_12048() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let home = tmp.path().join("home");
    let install = "config_dir = \"/elsewhere\"\nbogus = 1\n";
    let err = launch_under_install_toml_12048(&home, install)
        .await
        .expect_err("a malformed install.toml refuses the launch");
    assert!(err.to_string().contains("install.toml"), "{err}");
    for written in [".trusty-mpm", ".claude", ".claude.json"] {
        assert!(!home.join(written).exists(), "prep wrote <home>/{written}");
    }
}

#[tokio::test]
async fn connect_session_errors_when_daemon_unreachable() {
    // Why: `tm connect` registers via `POST /api/v1/sessions/connect`
    // before touching tmux; when the daemon POST fails the error must
    // surface rather than proceeding to spawn tmux against an
    // unregistered session.
    let client = DaemonClient::new("http://127.0.0.1:0");
    let result = client.connect_session("/tmp/no-such-project").await;
    assert!(result.is_err(), "expected connect to fail with no daemon");
}

/// Spawn the daemon's real HTTP API on a random loopback port, rooted in a
/// throwaway temp directory with an isolated (empty) managed-session store.
///
/// Why: mirrors `client::executor::tests::spawn_test_daemon` — a real bind is
/// needed to prove `spawn_managed_session` reads the response BODY (via
/// [`super::error::response_or_body_error`]), not just the status line.
async fn spawn_test_daemon() -> String {
    spawn_test_daemon_with_state().await.0
}

/// [`spawn_test_daemon`], also handing back the `DaemonState` it serves (#7877).
///
/// Why: a refusal that depends on the store's CONTENTS cannot be provoked
/// through the API alone — the collision needs two records seeded first.
async fn spawn_test_daemon_with_state()
-> (String, std::sync::Arc<crate::daemon::state::DaemonState>) {
    use std::future::IntoFuture as _;

    use crate::daemon::{api, state::DaemonState};
    let root = tempfile::tempdir().unwrap().keep();
    let state = std::sync::Arc::new(DaemonState::with_root_isolated_managed(root).await);
    let router = api::router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, router).into_future());
    (format!("http://{addr}"), state)
}

/// A #3764 guard refusal reaches the CLI as its REASON, over a non-500 status.
///
/// Why (#7877): the refusal used to be a 500 whose body `error_for_status`
/// discarded, so `tm sessions decommission` printed "HTTP status server error
/// (500 …)" and the operator learned neither that this was a legitimate refusal
/// nor which sibling session caused it. Both halves of the fix are exercised
/// here over a real socket: the daemon answers 409, and this client turns that
/// body into the error message.
/// Test: this function IS the test.
#[tokio::test]
async fn decommission_conflict_surfaces_the_guard_reason() {
    use crate::session_manager::{ManagedSessionId, ManagedSessionState, SessionRecord};

    let (url, state) = spawn_test_daemon_with_state().await;
    let mgr = state.session_manager().await;
    let shared = std::path::PathBuf::from("/tmp/trusty-mpm-7877-shared-workspace");
    let sibling = ManagedSessionId::new();
    let target = ManagedSessionId::new();
    for id in [sibling, target] {
        let record = SessionRecord {
            context_usage: None,
            parent_session_id: None,
            tmux_session_id: None,
            id,
            tmux_name: format!("tm-7877-client-{id}"),
            cwd: shared.clone(),
            task: "task".into(),
            state: ManagedSessionState::Active,
            created_at: chrono::Utc::now(),
            last_activity_at: None,
            workspace_path: Some(shared.clone()),
            repo_url: None,
            branch: None,
            pending_decision: None,
            proposed_default: None,
            pending_decision_id: None,
            last_answer: None,
            blocked_prompt: None,
            correlation: Default::default(),
            runtime: Default::default(),
            ephemeral: false,
            workspace_owned: false,
            source_id: None,
            conversation: Default::default(),
            claude_session_id: None,
            scrollback_path: None,
            last_cwd: None,
            deliverable_id: None,
            pane_id: None,
            tmux_server: None,
            tmux_socket: None,
            injection_status: Default::default(),
            worktree_owner: None,
            terminal_at: None,
            stop_cause: None,
            kind: Default::default(),
            claude_sandbox: false,
            sandbox_not_enforcing: None,
        };
        mgr.store
            .write()
            .await
            .upsert(record)
            .await
            .expect("seed record");
    }

    let client = DaemonClient::new(url);
    let err = client
        .decommission_managed_session(&target.to_string())
        .await
        .expect_err("a sibling Active session claiming the same workspace must refuse");
    let msg = err.to_string();
    assert!(
        msg.contains(&sibling.to_string()),
        "the guard's reason must reach the CLI naming the blocking session, got: {msg}"
    );
    // #7660: `(500` / `server error` is how `error_for_status` renders a 500;
    // a bare "500" also matched the random UUIDs in the reason.
    assert!(
        !msg.contains("(500") && !msg.contains("server error"),
        "a guard refusal must never look like a server fault, got: {msg}"
    );
}

/// #2457 follow-up to #2496: a rejected spawn must surface the daemon's body
/// message, not collapse to a bare "404 Not Found" the way `error_for_status`
/// alone would. No project is registered for `repo_url` here, so the daemon's
/// deliverable pre-check (`validate_deliverable_scope`, run BEFORE any
/// provisioning) rejects with `DaemonError::ProjectNotFoundForRepoUrl` — a 404
/// whose body names the offending repo_url.
#[tokio::test]
async fn spawn_managed_session_surfaces_daemon_error_body() {
    let url = spawn_test_daemon().await;
    let client = DaemonClient::new(url);
    let req = ManagedSpawnRequest {
        repo_url: "https://github.com/acme/unregistered".to_string(),
        git_ref: "main".to_string(),
        task: "do it".to_string(),
        name_hint: None,
        runtime: None,
        inject_task: None,
        deliverable_id: Some("11111111-1111-1111-1111-111111111111".to_string()),
        force_new: false,
        claude_sandbox: false,
        session_kind: None,
    };
    let err = client
        .spawn_managed_session(&req)
        .await
        .expect_err("no project is registered for this repo_url");
    let msg = err.to_string();
    assert!(
        msg.contains("acme/unregistered") || msg.contains("unregistered"),
        "error should carry the daemon's body message, not just the bare status: {msg}"
    );
    assert!(msg.contains("404"), "{msg}");
}

#[test]
fn session_row_deserializes_tmux_name() {
    let json = serde_json::json!({
        "id": "abcd1234-5678-90ab-cdef-1234567890ab",
        "workdir": "/tmp/proj",
        "status": "Active",
        "active_delegations": 1,
        "tmux_name": "tmpm-quiet-falcon"
    });
    let row: SessionRow = serde_json::from_value(json).unwrap();
    assert_eq!(row.tmux_name, "tmpm-quiet-falcon");
}

#[test]
fn session_row_defaults_tmux_name_when_absent() {
    let json = serde_json::json!({
        "id": "abcd1234-5678-90ab-cdef-1234567890ab",
        "workdir": "/tmp/proj",
        "status": "Active"
    });
    let row: SessionRow = serde_json::from_value(json).unwrap();
    assert_eq!(row.tmux_name, "");
    assert_eq!(row.last_seen.secs_since_epoch, 0);
}

#[test]
fn events_deserialize_from_record_shape() {
    let json = serde_json::json!({
        "session": "abcd1234-5678-90ab-cdef-1234567890ab",
        "event": "PreToolUse",
        "at": "2024-01-01T00:00:00Z",
        "payload": {}
    });
    let row: EventRow = serde_json::from_value(json).unwrap();
    assert_eq!(row.event, crate::core::hook::HookEvent::PreToolUse);
    assert_eq!(row.at, "2024-01-01T00:00:00Z");
}

#[test]
fn events_default_payload_when_absent() {
    let json = serde_json::json!({
        "session": "abcd1234-5678-90ab-cdef-1234567890ab",
        "event": "Stop",
        "at": "2024-01-01T00:00:00Z"
    });
    let row: EventRow = serde_json::from_value(json).unwrap();
    assert!(row.payload.is_null());
}

#[test]
fn breakers_deserialize_from_api_shape() {
    let json = serde_json::json!({
        "agent": "research",
        "breaker": { "state": "closed", "consecutive_failures": 0 }
    });
    #[derive(serde::Deserialize)]
    struct WireBreaker {
        state: String,
        consecutive_failures: u32,
    }
    #[derive(serde::Deserialize)]
    struct WireRow {
        agent: String,
        breaker: WireBreaker,
    }
    let row: WireRow = serde_json::from_value(json).unwrap();
    assert_eq!(row.agent, "research");
    assert_eq!(row.breaker.state, "closed");
    assert_eq!(row.breaker.consecutive_failures, 0);
}

#[test]
fn tmux_session_row_accepts_name() {
    // The snapshot helper joins a `lines` array; the name parse is exercised
    // here directly on both wire shapes.
    let obj = serde_json::json!({"name": "tmpm-quiet-falcon"});
    assert_eq!(
        obj.get("name").and_then(|v| v.as_str()),
        Some("tmpm-quiet-falcon")
    );
    let plain = serde_json::json!("external-shell");
    assert_eq!(plain.as_str(), Some("external-shell"));
}

#[test]
fn snapshot_text_handles_each_shape() {
    assert_eq!(snapshot_text(&serde_json::json!("plain")), "plain");
    assert_eq!(
        snapshot_text(&serde_json::json!({"content": "from content"})),
        "from content"
    );
    assert_eq!(
        snapshot_text(&serde_json::json!({"lines": ["a", "b"]})),
        "a\nb"
    );
}

#[test]
fn pair_request_deserializes() {
    let json = serde_json::json!({"code": "A4X9KZ", "expires_in_seconds": 300});
    let req: PairRequest = serde_json::from_value(json).unwrap();
    assert_eq!(req.code, "A4X9KZ");
    assert_eq!(req.expires_in_seconds, 300);
}

#[test]
fn pair_confirm_deserializes_failure() {
    let json = serde_json::json!({"success": false, "error": "invalid or expired code"});
    let confirm: PairConfirm = serde_json::from_value(json).unwrap();
    assert!(!confirm.success);
    assert_eq!(confirm.error.as_deref(), Some("invalid or expired code"));
    assert_eq!(confirm.chat_id, None);
}

#[test]
fn llm_chat_message_round_trips() {
    // A ChatMessage serializes to the `{role, content}` wire shape the
    // daemon expects and deserializes back unchanged.
    let msg = ChatMessage {
        role: "user".into(),
        content: "hello".into(),
    };
    let json = serde_json::to_value(&msg).unwrap();
    assert_eq!(json["role"], "user");
    assert_eq!(json["content"], "hello");
    let back: ChatMessage = serde_json::from_value(json).unwrap();
    assert_eq!(back, msg);
}

#[test]
fn chat_message_constructors_set_role() {
    assert_eq!(ChatMessage::user("x").role, "user");
    assert_eq!(ChatMessage::assistant("y").role, "assistant");
    assert_eq!(ChatMessage::user("x").content, "x");
}

#[test]
fn llm_chat_response_deserializes() {
    // The `POST /llm/chat` response carries the reply and updated history.
    let json = serde_json::json!({
        "reply": "hi there",
        "history": [
            { "role": "user", "content": "hello" },
            { "role": "assistant", "content": "hi there" },
        ],
    });
    let outcome: LlmChatOutcome = serde_json::from_value(json).unwrap();
    assert_eq!(outcome.reply, "hi there");
    assert_eq!(outcome.history.len(), 2);
    assert_eq!(outcome.history[1].role, "assistant");
}

#[test]
fn coordinator_context_deserializes() {
    // The `GET /api/v1/sessions/context` snapshot carries the session
    // summaries; the daemon's `recent_events` field is ignored.
    let json = serde_json::json!({
        "sessions": [{
            "id": "00000000-0000-0000-0000-000000000000",
            "name": "tmpm-aipowerranking",
            "prefix": "aipowerranking",
            "workdir": "/tmp/proj",
            "status": "Active",
            "active_delegations": 3,
            "recent_output": ["building…"],
        }],
        "recent_events": [],
        "generated_at": "2026-05-19T00:00:00Z",
    });
    let context: CoordinatorContext = serde_json::from_value(json).unwrap();
    assert_eq!(context.sessions.len(), 1);
    assert_eq!(context.sessions[0].prefix, "aipowerranking");
    assert_eq!(context.sessions[0].active_delegations, 3);
    // This payload is what an OLDER daemon (pre-#1275) emits — no summary
    // fields. `#[serde(default)]` makes the client tolerant: absent → None/false.
    assert_eq!(context.sessions[0].last_summary, None);
    assert!(!context.sessions[0].summarizing);
}

#[test]
fn coordinator_session_carries_summary_fields() {
    // A current daemon (#1275) emits `last_summary` + `summarizing`; the client
    // deserializes both so the TUI can render the bullet and blink (DOC-16 §6.2).
    let json = serde_json::json!({
        "sessions": [{
            "id": "00000000-0000-0000-0000-000000000000",
            "name": "tmpm-aipowerranking",
            "prefix": "aipowerranking",
            "workdir": "/tmp/proj",
            "status": "Active",
            "active_delegations": 0,
            "recent_output": [],
            "last_summary": "Writing the parser tests",
            "summarizing": true,
        }],
    });
    let context: CoordinatorContext = serde_json::from_value(json).unwrap();
    assert_eq!(
        context.sessions[0].last_summary.as_deref(),
        Some("Writing the parser tests")
    );
    assert!(context.sessions[0].summarizing);
}

#[test]
fn coordinator_chat_outcome_deserializes() {
    // A routed-command outcome carries the session name and pane output.
    let json = serde_json::json!({
        "reply": "Sent to tmpm-foo: run tests",
        "routed_to_session": "tmpm-foo",
        "command_output": "tests passed",
    });
    let outcome: CoordinatorChatOutcome = serde_json::from_value(json).unwrap();
    assert_eq!(outcome.routed_to_session.as_deref(), Some("tmpm-foo"));
    assert_eq!(outcome.command_output.as_deref(), Some("tests passed"));

    // A plain LLM reply omits the routing fields.
    let json = serde_json::json!({ "reply": "two sessions are active" });
    let outcome: CoordinatorChatOutcome = serde_json::from_value(json).unwrap();
    assert_eq!(outcome.reply, "two sessions are active");
    assert!(outcome.routed_to_session.is_none());
    // Additive action-path fields default to None when absent.
    assert!(outcome.actions_taken.is_none());
    assert!(outcome.conv_id.is_none());
}

#[test]
fn coordinator_chat_outcome_deserializes_actions() {
    // The action-capable path returns the audit trail and the conversation id.
    let json = serde_json::json!({
        "reply": "ran a health check and listed the fleet",
        "actions_taken": ["sessions.health", "sessions.list"],
        "conv_id": "conv-42",
    });
    let outcome: CoordinatorChatOutcome = serde_json::from_value(json).unwrap();
    assert_eq!(
        outcome.actions_taken.as_deref(),
        Some(["sessions.health".to_string(), "sessions.list".to_string()].as_slice())
    );
    assert_eq!(outcome.conv_id.as_deref(), Some("conv-42"));
}

#[test]
fn coordinator_chat_serializes_actions_flag() {
    // The request body must carry the `actions` boolean so the daemon can route
    // the action-capable SM branch; history is threaded through verbatim.
    let history = [ChatMessage::user("hi"), ChatMessage::assistant("hello")];
    let body = coordinator_chat_body("spin up a session", &history, true);
    assert_eq!(body["message"], "spin up a session");
    assert_eq!(body["actions"], true);
    assert_eq!(body["history"][0]["role"], "user");
    assert_eq!(body["history"][1]["content"], "hello");

    // The passive path serializes `actions: false`.
    let passive = coordinator_chat_body("just chatting", &[], false);
    assert_eq!(passive["actions"], false);
}

#[test]
fn pair_status_deserializes() {
    let json = serde_json::json!({"paired": true, "chat_id": 12345678});
    let status: PairStatus = serde_json::from_value(json).unwrap();
    assert!(status.paired);
    assert_eq!(status.chat_id, Some(12345678));
}

#[test]
fn catalog_stale_health_body_wire_shape() {
    // The HR-3 `catalog_stale` flag must round-trip from the `/health` body, and
    // a body MISSING the field (an older daemon) must default to `false` so
    // `DaemonClient::catalog_stale` degrades to "no updates" instead of erroring.
    // This mirrors the private `HealthBody` the client parses.
    #[derive(serde::Deserialize)]
    struct HealthBody {
        #[serde(default)]
        catalog_stale: bool,
    }

    let stale: HealthBody =
        serde_json::from_value(serde_json::json!({"status":"ok","catalog_stale":true})).unwrap();
    assert!(stale.catalog_stale);

    let fresh: HealthBody =
        serde_json::from_value(serde_json::json!({"status":"ok","catalog_stale":false})).unwrap();
    assert!(!fresh.catalog_stale);

    // Legacy daemon: no `catalog_stale` field present → defaults to false.
    let legacy: HealthBody = serde_json::from_value(serde_json::json!({"status":"ok"})).unwrap();
    assert!(!legacy.catalog_stale, "missing field defaults to false");
}

// ── Managed session-manager wire-shape round-trips ─────────────────────────────

#[test]
fn managed_session_summary_deserializes() {
    // A full summary round-trips; the optional fields are also tolerant of being
    // absent (an older/leaner daemon) via `#[serde(default)]`.
    let json = serde_json::json!({
        "id": "00000000-0000-0000-0000-000000000001",
        "name": "tmpm-brave-otter",
        "state": "running",
        "workspace_path": "/tmp/ws",
        "repo_url": "https://example.com/r.git",
        "branch": "main",
        "created_at": "2026-06-19T00:00:00Z",
        "last_activity_at": "2026-06-19T01:00:00Z",
        "pending_decision": "overwrite?",
        "proposed_default": "yes",
        "source_id": "owner/repo",
    });
    let s: ManagedSessionSummary = serde_json::from_value(json).unwrap();
    assert_eq!(s.id, "00000000-0000-0000-0000-000000000001");
    assert_eq!(s.name, "tmpm-brave-otter");
    assert_eq!(s.state, "running");
    assert_eq!(s.created_at.as_deref(), Some("2026-06-19T00:00:00Z"));
    assert_eq!(s.pending_decision.as_deref(), Some("overwrite?"));
    // source_id round-trips (#1730).
    assert_eq!(s.source_id.as_deref(), Some("owner/repo"));

    // Minimal body: only the always-present fields.
    let lean = serde_json::json!({"id": "x", "name": "n", "state": "stopped"});
    let s: ManagedSessionSummary = serde_json::from_value(lean).unwrap();
    assert_eq!(s.id, "x");
    assert!(s.workspace_path.is_none());
    // An absent `created_at` deserializes to `None`, not an empty string.
    assert!(s.created_at.is_none());
    assert!(s.pending_decision.is_none());
    // An absent `source_id` defaults to None (legacy sessions without it).
    assert!(s.source_id.is_none());
}

/// #5899: the decommission response's workspace verdict must survive the client
/// round-trip, and an absent verdict must stay distinguishable from `false`.
///
/// The keys asserted here are `daemon::managed_routes::DecommissionResponse`'s own
/// serde output — the flattened summary plus `workspace_removed` /
/// `workspace_path_was`. Before this type existed the body was decoded into
/// [`ManagedSessionSummary`], which has nowhere for either field to land, so serde
/// dropped both and the CLI had nothing left to report.
#[test]
fn decommission_outcome_round_trips_daemon_response() {
    let removed = serde_json::json!({
        "id": "00000000-0000-0000-0000-000000000001",
        "name": "tmpm-brave-otter",
        "state": "decommissioned",
        "workspace_path": serde_json::Value::Null,
        "workspace_removed": true,
        "workspace_path_was": "/tmp/base/.worktrees/abc",
    });
    let o: ManagedDecommissionOutcome = serde_json::from_value(removed).unwrap();
    assert_eq!(o.summary.id, "00000000-0000-0000-0000-000000000001");
    assert_eq!(o.summary.state, "decommissioned");
    assert_eq!(o.workspace_removed, Some(true));
    assert_eq!(
        o.workspace_path_was.as_deref(),
        Some("/tmp/base/.worktrees/abc")
    );

    // The error arm: the daemon says it removed nothing.
    let kept = serde_json::json!({
        "id": "x", "name": "n", "state": "decommissioned", "workspace_removed": false
    });
    let o: ManagedDecommissionOutcome = serde_json::from_value(kept).unwrap();
    assert_eq!(o.workspace_removed, Some(false));
    assert!(o.workspace_path_was.is_none());

    // An older daemon that reports no verdict must NOT read as `false`, which
    // would assert "still on disk" the client cannot know.
    let silent = serde_json::json!({"id": "x", "name": "n", "state": "decommissioned"});
    let o: ManagedDecommissionOutcome = serde_json::from_value(silent).unwrap();
    assert_eq!(o.workspace_removed, None);
}

/// #5899: a field the daemon adds later must be retained, not silently dropped.
///
/// This is the class of bug, not just the instance: the client discarded
/// `workspace_removed` because its target type had no field for it, and serde says
/// nothing when that happens. Unmodelled keys now land in `unrecognized`, where the
/// executor logs them and this test can see them.
#[test]
fn decommission_outcome_keeps_unmodelled_daemon_fields() {
    let body = serde_json::json!({
        "id": "x",
        "name": "n",
        "state": "decommissioned",
        "workspace_removed": false,
        "workspace_removal_error": "worktree holds uncommitted work",
    });
    let o: ManagedDecommissionOutcome = serde_json::from_value(body).unwrap();
    assert_eq!(o.workspace_removed, Some(false));
    assert_eq!(
        o.unrecognized
            .get("workspace_removal_error")
            .and_then(|v| v.as_str()),
        Some("worktree holds uncommitted work"),
        "an unmodelled daemon field must be retained, not dropped: {:?}",
        o.unrecognized
    );
    // Fields the client DOES model are consumed by their own fields, so they must
    // not also show up as unrecognized.
    for modelled in ["id", "name", "state", "workspace_removed"] {
        assert!(
            !o.unrecognized.contains_key(modelled),
            "{modelled} is modelled and must not be collected as unrecognized"
        );
    }
}

#[test]
fn managed_session_summary_carries_the_kind() {
    use crate::session_manager::SessionKind;
    // #8942: the daemon's summary serializes the record kind, and the client
    // reads it back; a pre-#8942 daemon omits it.
    let record: crate::session_manager::SessionRecord = serde_json::from_value(serde_json::json!({
        "id": "00000000-0000-0000-0000-000000000001", "task": "t", "tmux_name": "tm-arch",
        "cwd": "/tmp", "state": "active", "created_at": "2026-09-30T00:00:00Z",
        "kind": "supervisor",
    }))
    .unwrap();
    let summary = crate::daemon::managed_routes::summary::record_to_summary(&record);
    let wire = serde_json::to_value(summary).unwrap();
    let s: ManagedSessionSummary = serde_json::from_value(wire).unwrap();
    assert_eq!(s.kind, Some(SessionKind::Architect));

    let omitted = serde_json::json!({"id": "x", "name": "n", "state": "stopped"});
    let s: ManagedSessionSummary = serde_json::from_value(omitted).unwrap();
    assert_eq!(s.kind, None);
}

/// #10476: the client reads the daemon's `parent_session_id`, and a row from a
/// parentless session or an older daemon reads `None`.
#[test]
fn managed_summary_deserializes_with_and_without_parent() {
    let with = serde_json::json!({
        "id": "x", "name": "n", "state": "active",
        "parent_session_id": "00000000-0000-0000-0000-000000000001",
    });
    let s: ManagedSessionSummary = serde_json::from_value(with).unwrap();
    assert_eq!(
        s.parent_session_id.as_deref(),
        Some("00000000-0000-0000-0000-000000000001")
    );

    let omitted = serde_json::json!({"id": "x", "name": "n", "state": "active"});
    let s: ManagedSessionSummary = serde_json::from_value(omitted).unwrap();
    assert_eq!(s.parent_session_id, None);
}

/// #2595: `unresumable` must round-trip when present, and default `false`
/// (never spuriously flag a session dead) when an older daemon omits it.
#[test]
fn managed_session_summary_deserializes_unresumable_flag() {
    let with_flag = serde_json::json!({
        "id": "x", "name": "n", "state": "stopped", "unresumable": true
    });
    let s: ManagedSessionSummary = serde_json::from_value(with_flag).unwrap();
    assert!(s.unresumable, "unresumable: true must deserialize to true");

    let omitted = serde_json::json!({"id": "x", "name": "n", "state": "stopped"});
    let s: ManagedSessionSummary = serde_json::from_value(omitted).unwrap();
    assert!(
        !s.unresumable,
        "an older daemon omitting `unresumable` must default to false"
    );
}

/// #3034: `slot`/`deleted` must round-trip when present, and default to
/// `0`/`false` (never a spurious tombstone) when an older daemon omits them.
#[test]
fn managed_session_summary_deserializes_slot_and_deleted() {
    let with_fields = serde_json::json!({
        "id": "x", "name": "n", "state": "deleted", "slot": 3, "deleted": true
    });
    let s: ManagedSessionSummary = serde_json::from_value(with_fields).unwrap();
    assert_eq!(s.slot, 3);
    assert!(s.deleted);

    let omitted = serde_json::json!({"id": "x", "name": "n", "state": "stopped"});
    let s: ManagedSessionSummary = serde_json::from_value(omitted).unwrap();
    assert_eq!(
        s.slot, 0,
        "an older daemon omitting `slot` must default to 0"
    );
    assert!(
        !s.deleted,
        "an older daemon omitting `deleted` must default to false"
    );
}

/// #2444: `stale_assets` must round-trip when present, and default `false`
/// (never spuriously flag a session stale) when an older daemon omits it.
#[test]
fn managed_session_summary_deserializes_stale_assets_flag() {
    let with_flag = serde_json::json!({
        "id": "x", "name": "n", "state": "active", "stale_assets": true
    });
    let s: ManagedSessionSummary = serde_json::from_value(with_flag).unwrap();
    assert!(
        s.stale_assets,
        "stale_assets: true must deserialize to true"
    );

    let omitted = serde_json::json!({"id": "x", "name": "n", "state": "active"});
    let s: ManagedSessionSummary = serde_json::from_value(omitted).unwrap();
    assert!(
        !s.stale_assets,
        "an older daemon omitting `stale_assets` must default to false"
    );
}

/// #4322: `stale_assets_unchecked` must round-trip when present, and default
/// `false` when omitted — the polarity that matters for wire compatibility.
/// An OLDER daemon probed every meaningful state, so its (field-less)
/// responses ARE authoritative verdicts; defaulting to `false` is what keeps a
/// new client from painting `[assets ?]` across every row it serves.
#[test]
fn managed_session_summary_defaults_stale_assets_unchecked_false() {
    let with_flag = serde_json::json!({
        "id": "x", "name": "n", "state": "stopped", "stale_assets_unchecked": true
    });
    let s: ManagedSessionSummary = serde_json::from_value(with_flag).unwrap();
    assert!(
        s.stale_assets_unchecked,
        "stale_assets_unchecked: true must deserialize to true"
    );

    let omitted = serde_json::json!({"id": "x", "name": "n", "state": "stopped"});
    let s: ManagedSessionSummary = serde_json::from_value(omitted).unwrap();
    assert!(
        !s.stale_assets_unchecked,
        "an older daemon omitting `stale_assets_unchecked` probed everything — \
         its verdicts must stay authoritative, not be repainted as unknown"
    );
}

#[test]
fn managed_list_response_deserializes() {
    let json = serde_json::json!({
        "sessions": [
            {"id": "a", "name": "tmpm-a", "state": "running"},
            {"id": "b", "name": "tmpm-b", "state": "stopped"},
        ],
    });
    let body: ManagedListResponse = serde_json::from_value(json).unwrap();
    assert_eq!(body.sessions.len(), 2);
    assert_eq!(body.sessions[1].name, "tmpm-b");

    // An empty / absent `sessions` array defaults to empty.
    let empty: ManagedListResponse = serde_json::from_value(serde_json::json!({})).unwrap();
    assert!(empty.sessions.is_empty());
}

#[test]
fn managed_spawn_request_serializes() {
    // The `git_ref` field must serialize under the wire key `ref`, and absent
    // optionals must be omitted so the daemon sees them as null/defaulted.
    let req = ManagedSpawnRequest {
        repo_url: "https://example.com/r.git".to_string(),
        git_ref: "main".to_string(),
        task: "do the thing".to_string(),
        name_hint: Some("tmpm-custom".to_string()),
        runtime: Some("tcode".to_string()),
        inject_task: None,
        deliverable_id: Some("11111111-1111-1111-1111-111111111111".to_string()),
        force_new: false,
        claude_sandbox: false,
        session_kind: None,
    };
    let v = serde_json::to_value(&req).unwrap();
    assert_eq!(v["ref"], "main");
    assert_eq!(v["repo_url"], "https://example.com/r.git");
    assert_eq!(v["name_hint"], "tmpm-custom");
    assert_eq!(v["runtime"], "tcode");
    assert_eq!(
        v["deliverable_id"], "11111111-1111-1111-1111-111111111111",
        "Some(deliverable_id) must serialize as its string value"
    );
    assert!(v.get("git_ref").is_none(), "must use wire key `ref`");

    let bare = ManagedSpawnRequest {
        repo_url: "r".to_string(),
        git_ref: "r".to_string(),
        task: "t".to_string(),
        name_hint: None,
        runtime: None,
        inject_task: None,
        deliverable_id: None,
        force_new: false,
        claude_sandbox: false,
        session_kind: None,
    };
    let v = serde_json::to_value(&bare).unwrap();
    assert!(v.get("name_hint").is_none(), "None name_hint is omitted");
    assert!(v.get("runtime").is_none(), "None runtime is omitted");
    assert!(
        v.get("inject_task").is_none(),
        "None inject_task is omitted"
    );
    assert!(
        v.get("deliverable_id").is_none(),
        "None deliverable_id is omitted (#2379, same additive pattern as inject_task)"
    );
    assert!(
        v.get("session_kind").is_none(),
        "None session_kind is omitted (#14699): the daemon records pm"
    );
    assert!(
        v.get("force_new").is_none(),
        "false force_new is omitted (#2450) so the wire matches the pre-existing shape"
    );
}

#[test]
fn managed_spawn_response_deserializes() {
    let json = serde_json::json!({
        "id": "id-1",
        "name": "tmpm-x",
        "state": "running",
        "created_at": "2026-06-19T00:00:00Z",
        "attach_cmd": "tmux attach-session -t '=tmpm-x'",
        "runtime": "claude-code",
    });
    let r: ManagedSpawnResponse = serde_json::from_value(json).unwrap();
    assert_eq!(r.id, "id-1");
    assert_eq!(r.created_at.as_deref(), Some("2026-06-19T00:00:00Z"));
    assert_eq!(r.attach_cmd, "tmux attach-session -t '=tmpm-x'");
    assert_eq!(r.runtime, "claude-code");

    // An absent `created_at` deserializes to `None`, while `attach_cmd` and
    // `runtime` remain plain strings defaulting to empty.
    let lean = serde_json::json!({"id": "id-2", "name": "tmpm-y", "state": "running"});
    let r: ManagedSpawnResponse = serde_json::from_value(lean).unwrap();
    assert!(r.created_at.is_none());
    assert_eq!(r.attach_cmd, "");
    assert_eq!(r.runtime, "");
}

#[test]
fn managed_adopt_request_serializes() {
    // Required fields are always present; absent optionals are omitted so the
    // daemon defaults them (#1433).
    let req = ManagedAdoptRequest {
        tmux_name: "tmpm-hand-started".to_string(),
        cwd: "/Users/op/work/proj".to_string(),
        task: Some("drive it".to_string()),
        runtime: Some("claude-code".to_string()),
    };
    let v = serde_json::to_value(&req).unwrap();
    assert_eq!(v["tmux_name"], "tmpm-hand-started");
    assert_eq!(v["cwd"], "/Users/op/work/proj");
    assert_eq!(v["task"], "drive it");
    assert_eq!(v["runtime"], "claude-code");

    let bare = ManagedAdoptRequest {
        tmux_name: "my-cli-session".to_string(),
        cwd: "/x".to_string(),
        task: None,
        runtime: None,
    };
    let v = serde_json::to_value(&bare).unwrap();
    assert_eq!(v["tmux_name"], "my-cli-session");
    assert!(v.get("task").is_none(), "None task is omitted");
    assert!(v.get("runtime").is_none(), "None runtime is omitted");
}

#[test]
fn managed_adopt_response_deserializes() {
    let json = serde_json::json!({
        "id": "id-9",
        "name": "tmpm-hand-started",
        "state": "active",
        "cwd": "/Users/op/work/proj",
        "runtime": "claude-code",
        "attach_cmd": "tmux attach-session -t '=tmpm-hand-started'",
    });
    let r: ManagedAdoptResponse = serde_json::from_value(json).unwrap();
    assert_eq!(r.id, "id-9");
    assert_eq!(r.name, "tmpm-hand-started");
    assert_eq!(r.state, "active");
    assert_eq!(r.cwd, "/Users/op/work/proj");
    assert_eq!(r.runtime, "claude-code");
    assert_eq!(r.attach_cmd, "tmux attach-session -t '=tmpm-hand-started'");

    // A lean response (only id/name/state) still deserializes; the defaulted
    // string fields fall back to empty.
    let lean = serde_json::json!({"id": "id-10", "name": "x", "state": "active"});
    let r: ManagedAdoptResponse = serde_json::from_value(lean).unwrap();
    assert_eq!(r.cwd, "");
    assert_eq!(r.runtime, "");
    assert_eq!(r.attach_cmd, "");
}

#[test]
fn managed_send_and_answer_round_trip() {
    let v = serde_json::to_value(ManagedSendInputRequest {
        text: "hello".to_string(),
        origin: crate::client::SendAs::Relay,
    })
    .unwrap();
    assert_eq!(v["text"], "hello");
    // #12897: the origin goes on the wire in lowercase.
    assert_eq!(v["origin"], "relay");
    let owner = serde_json::to_value(ManagedSendInputRequest {
        text: "hello".to_string(),
        origin: crate::client::SendAs::Owner,
    })
    .unwrap();
    assert_eq!(owner["origin"], "owner");
    let sent: ManagedSendInputResponse =
        serde_json::from_value(serde_json::json!({"sent": true, "tmux_name": "tmpm-x"})).unwrap();
    assert!(sent.sent);
    assert_eq!(sent.tmux_name, "tmpm-x");
    assert_eq!(sent.warning, None);

    let v = serde_json::to_value(ManagedAnswerRequest {
        answer: "yes".to_string(),
    })
    .unwrap();
    assert_eq!(v["answer"], "yes");
    let answered: ManagedAnswerResponse =
        serde_json::from_value(serde_json::json!({"injected": true, "tmux_name": "tmpm-x"}))
            .unwrap();
    assert!(answered.injected);
}

#[test]
fn managed_attach_cmd_response_deserializes() {
    let r: ManagedAttachCmdResponse = serde_json::from_value(
        serde_json::json!({"attach_cmd": "tmux attach-session -t '=tmpm-x'"}),
    )
    .unwrap();
    assert_eq!(r.attach_cmd, "tmux attach-session -t '=tmpm-x'");
}

#[test]
fn managed_activity_response_deserializes() {
    // Both with and without the optional classifier overlay.
    let json = serde_json::json!({
        "raw_pane": "line1\nline2",
        "runtime_active": true,
        "state": "working",
        "summary": "running tests",
        "confidence": 0.8_f32,
        "cache_hit": false,
        "input_tokens": 10,
        "output_tokens": 5,
        "latency_ms": 42,
        "total_input_tokens": 100,
        "total_output_tokens": 50,
        "classification": "working",
        "pending_decision": "overwrite?",
        "proposed_default": "yes",
    });
    let a: ManagedActivityResponse = serde_json::from_value(json).unwrap();
    assert_eq!(a.state, "working");
    assert!(a.runtime_active);
    assert_eq!(a.classification.as_deref(), Some("working"));
    assert_eq!(a.pending_decision.as_deref(), Some("overwrite?"));

    // No classifier ran: `classification` null, raw pane still present.
    let json = serde_json::json!({
        "raw_pane": "pane",
        "runtime_active": false,
        "state": "unknown",
        "summary": "",
        "confidence": 0.0_f32,
        "cache_hit": false,
        "input_tokens": 0,
        "output_tokens": 0,
        "latency_ms": 0,
        "total_input_tokens": 0,
        "total_output_tokens": 0,
        "classification": null,
    });
    let a: ManagedActivityResponse = serde_json::from_value(json).unwrap();
    assert_eq!(a.raw_pane, "pane");
    assert!(a.classification.is_none());
    assert!(a.pending_decision.is_none());
}

#[test]
fn managed_session_urls_use_managed_route_family() {
    // The managed methods build URLs off the `/api/v1/sessions/managed` base and
    // must NOT collide with the legacy `resume_session` route (`/sessions/{id}/
    // resume`). This guards the route family contract that STUI/TELUI converge on.
    let client = DaemonClient::new("http://127.0.0.1:7880");
    assert_eq!(client.base_url(), "http://127.0.0.1:7880");
    // Construct the same format strings the methods use, to lock the shape.
    let base = client.base_url();
    assert_eq!(
        format!("{base}/api/v1/sessions/managed/{id}/resume", id = "abc"),
        "http://127.0.0.1:7880/api/v1/sessions/managed/abc/resume"
    );
    // The legacy method targets a different path; the two never overlap.
    assert_eq!(
        format!("{base}/sessions/{id}/resume", id = "abc"),
        "http://127.0.0.1:7880/sessions/abc/resume"
    );
}

#[test]
fn health_snapshot_deserializes() {
    // The `/health` body deserializes into HealthSnapshot; the catalog flags
    // and `version` (issue #2332) default when absent so an older daemon
    // returning only `status` still parses.
    let full: HealthSnapshot = serde_json::from_value(serde_json::json!({
        "status": "ok",
        "catalog_stale": true,
        "catalog_unknown": false,
        "catalog_changes": ["agents/foo"],
        "version": "0.42.0",
        "supervised": false,
        "pid": 98606,
        "unsupervised_forced": true,
    }))
    .expect("full health body parses");
    assert_eq!(full.status, "ok");
    assert!(full.catalog_stale);
    assert!(!full.catalog_unknown);
    assert_eq!(full.version, "0.42.0");
    // #4230: the orphan-daemon signals must survive the client round-trip — the
    // `supervised` flag was already on the wire (#2486) and simply never parsed
    // on this side; `pid` and `unsupervised_forced` are new.
    assert_eq!(
        full.supervised,
        Some(false),
        "supervised:false must deserialize as Some(false)"
    );
    assert_eq!(full.pid, Some(98606));
    assert!(full.unsupervised_forced);

    let minimal: HealthSnapshot =
        serde_json::from_value(serde_json::json!({ "status": "ok" })).expect("minimal body parses");
    assert_eq!(minimal.status, "ok");
    assert!(!minimal.catalog_stale);
    assert!(!minimal.catalog_unknown);
    assert_eq!(minimal.version, "", "older daemon omitting version → empty");
    assert!(
        !minimal.unsupervised_forced,
        "absent force flag reads as not-forced"
    );
}

/// #4230 review: a daemon whose `/health` predates `supervised` must be
/// DISTINGUISHABLE from one that reports `true`. A `bool` with a `true` default
/// collapsed "cannot tell" into "fine" — a two-state answer to a three-state
/// question — and let the verdict return `Ok` on a daemon it knew nothing about.
#[test]
fn health_snapshot_supervised_is_none_when_absent() {
    let minimal: HealthSnapshot =
        serde_json::from_value(serde_json::json!({ "status": "ok" })).expect("minimal body parses");
    assert_eq!(
        minimal.supervised, None,
        "absent supervised field must be None, not a defaulted bool"
    );
}

/// #7822: a daemon predating `build_id` must parse, yielding `""` — the value
/// the staleness check reads as "cannot tell whether this build is current"
/// rather than as a match on the version string alone.
#[test]
fn health_snapshot_build_id_is_empty_when_absent() {
    let minimal: HealthSnapshot =
        serde_json::from_value(serde_json::json!({ "status": "ok" })).expect("minimal body parses");
    assert_eq!(minimal.build_id, "");

    let full: HealthSnapshot = serde_json::from_value(serde_json::json!({
        "status": "ok",
        "build_id": "1757731440:74125312",
    }))
    .expect("body with the field parses");
    assert_eq!(full.build_id, "1757731440:74125312");
}

/// #4230: an older daemon omits `pid`, so the authoritative PID comparison is
/// unavailable and the verdict must fall back rather than compare against a
/// fabricated zero.
#[test]
fn health_snapshot_pid_is_none_when_absent() {
    let minimal: HealthSnapshot =
        serde_json::from_value(serde_json::json!({ "status": "ok" })).expect("minimal body parses");
    assert_eq!(minimal.pid, None);
}

/// #8058: `degraded` is how a daemon says it has parked a subsystem, and a
/// daemon predating the field must still parse — as "nothing suspended", which
/// is also what a healthy daemon sends.
#[test]
fn health_snapshot_degraded_defaults_to_empty() {
    let minimal: HealthSnapshot =
        serde_json::from_value(serde_json::json!({ "status": "ok" })).expect("minimal body parses");
    assert!(minimal.degraded.is_empty());

    let suspended: HealthSnapshot = serde_json::from_value(serde_json::json!({
        "status": "ok",
        "degraded": ["pr-cleanup sweep suspended: run `gh auth login`"],
    }))
    .expect("body with the field parses");
    assert_eq!(suspended.degraded.len(), 1);
    assert!(suspended.degraded[0].contains("gh auth login"));
}

/// `alive` is the liveness signal: absent (an older daemon) reads `true`, and a
/// degraded daemon still reports itself alive.
/// Test: this test.
#[test]
fn health_snapshot_alive_defaults_true() {
    let old: HealthSnapshot =
        serde_json::from_value(serde_json::json!({ "status": "ok" })).expect("old body parses");
    assert!(old.alive);
    let degraded: HealthSnapshot = serde_json::from_value(serde_json::json!({
        "status": "degraded",
        "alive": true,
        "degraded": ["trusty-search: timeout"],
    }))
    .expect("degraded body parses");
    assert!(degraded.alive);
    assert_eq!(degraded.status, "degraded");
}

/// #9007: the count is `None` for a daemon predating it, so a client cannot
/// read an absent count as zero.
#[test]
fn health_snapshot_unbound_delegations_is_none_when_absent() {
    let minimal: HealthSnapshot =
        serde_json::from_value(serde_json::json!({ "status": "ok" })).expect("minimal parses");
    assert_eq!(minimal.unbound_delegations, None);
    assert_eq!(minimal.unbound_delegations_error, None);
    let wire: HealthSnapshot = serde_json::from_value(serde_json::json!({
        "status": "ok",
        "unbound_delegations": 2,
        "unbound_delegations_error": "sealed",
    }))
    .expect("body with the fields parses");
    assert_eq!(wire.unbound_delegations, Some(2));
    assert_eq!(wire.unbound_delegations_error.as_deref(), Some("sealed"));
}

/// #4469: an older daemon that does not publish `launchd_supervision` must
/// parse, yielding the empty string rather than a hard error.
///
/// Why: the field is new; a newer client talking to an older daemon must fall
/// back to the `supervised` bool rather than failing to parse `/health` at all.
/// Test: this test.
#[test]
fn health_snapshot_launchd_supervision_defaults_to_empty() {
    let minimal: HealthSnapshot =
        serde_json::from_value(serde_json::json!({ "status": "ok" })).expect("minimal body parses");
    assert_eq!(minimal.launchd_supervision, "");

    let full: HealthSnapshot = serde_json::from_value(serde_json::json!({
        "status": "ok",
        "launchd_supervision": "unknown",
    }))
    .expect("body with the field parses");
    assert_eq!(full.launchd_supervision, "unknown");
}

/// Why (#5007): the daemon discloses a degraded store on the list response, and
/// every client that renders a listing reads it from this shared type. It must
/// deserialize when present and default to `None` against an older daemon that
/// never sends it — otherwise upgrading the CLI ahead of the daemon breaks
/// `tm ls` outright.
/// What: asserts both directions.
/// Test: this test.
#[test]
fn managed_list_response_carries_store_health_when_degraded() {
    let json = serde_json::json!({
        "sessions": [],
        "store_health": {
            "message": "/x/sessions.json is corrupt",
            "corrupt": true,
            "observed_at": "2026-08-06T09:01:17Z",
        },
    });
    let body: ManagedListResponse = serde_json::from_value(json).unwrap();
    let health = body.store_health.expect("store_health must deserialize");
    assert!(health.corrupt);
    assert_eq!(health.message, "/x/sessions.json is corrupt");

    let older: ManagedListResponse =
        serde_json::from_value(serde_json::json!({"sessions": []})).unwrap();
    assert!(
        older.store_health.is_none(),
        "a daemon that omits the field must still deserialize"
    );
}

/// Why (#10101): `sent: false` from the command route is a failure for every
/// caller; a body from an older daemon with no `sent` field is not.
/// Test: itself.
#[test]
fn command_delivery_refuses_an_undelivered_command_10101() {
    let not_sent = serde_json::json!({"sent": false, "send_error": "socket gone"});
    let err = command_delivery(&not_sent).expect_err("not sent");
    assert!(err.to_string().contains("socket gone"), "{err}");
    assert!(command_delivery(&serde_json::json!({"sent": true})).is_ok());
    assert!(command_delivery(&serde_json::json!({"output": ""})).is_ok());
}

/// #12077 (d): the spawn request names the sandbox opt-in only when it is on,
/// so a default request is byte-identical to before, and the daemon reads an
/// absent field as off.
#[test]
fn spawn_request_carries_the_sandbox_opt_in_only_when_set_12077() {
    let mut req = ManagedSpawnRequest {
        repo_url: "/r".to_string(),
        git_ref: "main".to_string(),
        task: "t".to_string(),
        name_hint: None,
        runtime: None,
        inject_task: None,
        deliverable_id: None,
        force_new: false,
        claude_sandbox: false,
        session_kind: None,
    };
    let off = serde_json::to_value(&req).unwrap();
    assert!(off.get("claude_sandbox").is_none(), "{off}");
    req.claude_sandbox = true;
    let on = serde_json::to_value(&req).unwrap();
    assert_eq!(on["claude_sandbox"], serde_json::json!(true));
    #[cfg(feature = "daemon")]
    {
        use crate::daemon::managed_routes::SpawnRequest;
        let daemon: SpawnRequest = serde_json::from_value(on).unwrap();
        assert!(daemon.claude_sandbox);
        let legacy: SpawnRequest = serde_json::from_value(off).unwrap();
        assert!(!legacy.claude_sandbox, "an absent field is off");
    }
}
