//! Unit tests for `session start` protected-path routing (#1916).
//!
//! Why: the #1916 fix has three behaviors to prove — (1) a recognized
//! GitHub-backed git repo routes through the managed-spawn code path and
//! never touches the source directory; (2) a directory that is NOT a
//! recognized git repo preserves the pre-#1916 in-place behavior; (3) the
//! `repo_url`/`ref`/`task` fields `session start` sends match the ones the
//! bare `tm` guided default's "launch new" sends (item 3 of the issue), so
//! the two entry points can never silently diverge on WHERE/WHAT gets
//! spawned. All three must be hermetic (no real daemon, no writes into the
//! developer's/CI's real `~/.claude`/`~/.trusty-mpm`).
//! What: `session_start_dispatches_managed_new_for_github_repo` drives
//! [`super::start_session`] end-to-end against a real temp git repo with a
//! `github.com` origin remote and an intentionally-unreachable daemon URL,
//! then asserts no tm artifacts were written into the repo.
//! `session_start_in_place_refuses_an_unreachable_daemon_before_any_write_10101`
//! drives [`super::start_session_in_place`] directly with a hermetic
//! `FrameworkPaths::under(tempdir)` and asserts an unreachable daemon refuses
//! the in-place start before anything is written (#10101 D3c).
//! `session_start_posts_the_same_wire_shape_bare_tm_guided_default_sends`
//! captures the real outgoing `POST /api/v1/sessions/managed` body against a
//! minimal in-process HTTP server and asserts it matches the literal JSON
//! shape `commands::guided_launch::launch_new_session_and_attach` sends for
//! bare `tm`'s "launch new" picker choice.
//! Test: this file IS the test.

use super::{start_session, start_session_in_place};

// #5544: there is no `$HOME` guard here any more. The two tests below used to
// repoint the process's `$HOME` at a tempdir behind `#[serial]`, because
// `prepare_session` reached the real `~/.claude.json` and `~/.claude/settings.json`
// through `dirs::home_dir()` — a resolution path the `fw` parameter they already
// isolated with `FrameworkPaths::under(tempdir)` had no say over.
//
// The home is now a PARAMETER: `prepare_session_with_home` takes it, and
// `start_session_in_place` threads it through. Production passes
// `dirs::home_dir()`, byte-identical to before under every framework root.
//
// 🔴 Do NOT "simplify" this by resolving the home from `fw` instead.
// `FrameworkPaths::claude_home_dir()` still exists and looks like the obvious
// answer; it is not. `for_managed_project` rewrites `claude_agents`, which that
// accessor derives from, so for every managed session it returns the WORKSPACE —
// which drops an untracked `.claude.json` into the operator's repo and points the
// global hook cleanup at a file that does not exist. A missing file is success by
// contract, so nothing reports it. That defect shipped twice in this PR's review
// and cost two rounds; the parameter is what makes it unreachable.
//
// The env write had to go rather than be serialised: `cargo test` runs a
// target's tests as threads in ONE process, so `$HOME` was repointed for every
// sibling for the duration, and `#[serial]` excludes only other `#[serial]`
// tests. `prepare_session_does_not_seed_the_workspace_on_the_managed_path` and
// `global_hook_cleanup_never_writes_the_real_home_under_an_overridden_root_12077`
// (`core::session_launch::tests`) are the regression tests for the escape.

/// Run `git <args>` in `dir`, panicking with full context on failure.
///
/// Why: every test below needs a real (but disposable) git repo; a tiny
/// helper keeps the setup boilerplate out of the test bodies.
/// What: shells out to `git -C <dir> <args>` and panics if the exit status is
/// non-zero.
/// Test: exercised by every test in this file (setup step).
fn git(dir: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .unwrap_or_else(|e| panic!("failed to run git {args:?}: {e}"));
    assert!(status.success(), "git {args:?} failed in {}", dir.display());
}

/// An address nothing listens on, so any HTTP call fails fast (connection
/// refused) instead of hanging or hitting a real daemon.
///
/// Why: both tests need a daemon-unreachable URL; centralising the constant
/// avoids typo drift between them.
/// What: `http://127.0.0.1:1` — port 1 is a reserved/never-listened-on port
/// on every platform these tests run on.
const UNREACHABLE_URL: &str = "http://127.0.0.1:1";

/// #1916: `session start` inside a recognized GitHub-backed git repo must
/// route through the SAME protected-path mechanism `session new` uses, and
/// must NEVER write tm artifacts (statusline config, `.trusty-mpm/`) into the
/// source directory itself — the exact regression the issue reported.
///
/// Why: this is the acceptance criterion from issue #1916 item (a) — proving
/// the fix without requiring a live daemon. Before #2457, `managed_route::run`
/// soft-failed (printed a `CommandResult::Error`, returned `Ok(())`) on a
/// daemon-unreachable spawn — a `tm session start` against a down daemon
/// silently reported success. #2457 fixed `run` to propagate that
/// `CommandResult::Error` as `Err`, so this test now asserts `Err` (matching
/// the in-place fallback's existing hard-fail — see the sibling test) while
/// still proving the PROTECTED branch was taken via the crucial assertion:
/// the source directory was never touched.
/// What: creates a real temp git repo with a `github.com` origin remote (so
/// `derive_project` recognizes it), calls `start_session` against it with an
/// unreachable daemon URL, and asserts (1) it returns `Err` and (2)
/// `.trusty-mpm/` and `.claude/settings.json` were never created inside the
/// repo.
/// Test: this function IS the test.
#[tokio::test]
async fn session_start_dispatches_managed_new_for_github_repo() {
    let tmp = tempfile::TempDir::new().expect("tmp repo");
    let repo = tmp.path();
    git(repo, &["init", "-q"]);
    git(
        repo,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example-owner/example-repo.git",
        ],
    );

    let client = reqwest::Client::new();
    let result = start_session(
        &trusty_mpm::client::DaemonClient::with_client(client.clone(), UNREACHABLE_URL),
        Some(repo.to_string_lossy().to_string()),
    )
    .await;

    // #2457: a daemon-unreachable spawn is a genuine failure and must
    // propagate as `Err` (not the pre-#2457 soft-fail `Ok`) — proving the
    // PROTECTED branch was taken (the in-place fallback also hard-fails, but
    // via a different code path — see the sibling test).
    assert!(
        result.is_err(),
        "expected a hard Err from the managed route on daemon-unreachable, got {result:?}"
    );

    // The #1916 regression this fix closes: no tm artifacts written into the
    // live source checkout.
    assert!(
        !repo.join(".trusty-mpm").exists(),
        "session start must not write .trusty-mpm/ into a protected GitHub repo"
    );
    assert!(
        !repo.join(".claude").join("settings.json").exists(),
        "session start must not write .claude/settings.json into a protected GitHub repo"
    );
}

/// #1916/#10101 D3c: a directory that is NOT a recognized git repo keeps
/// the in-place path, and that path refuses an unreachable daemon before it
/// writes anything: no stash, no deployed tier, no tmux call.
///
/// Why: a PM the daemon cannot register is invisible to every list, reaper
/// and name check (owner ruling 2026-11-08 17:41Z). Red at f2f17d25b6:
/// `prepare_session` wrote `.trusty-mpm/last-instructions.md` before the
/// failed `POST /sessions`.
/// What: calls [`start_session_in_place`] with a hermetic
/// `FrameworkPaths::under(tempdir)` and an unreachable daemon URL; asserts
/// `Err` naming the unreachable daemon and an empty target directory.
/// Test: this function IS the test.
#[serial_test::serial]
#[tokio::test]
async fn session_start_in_place_refuses_an_unreachable_daemon_before_any_write_10101() {
    let tmp_home = tempfile::TempDir::new().expect("tmp home");
    let target = tempfile::TempDir::new().expect("tmp target dir");
    let tmux_dir = tempfile::TempDir::new().expect("tmux dir");
    let (bin, log) = inplace_fake_tmux(tmux_dir.path(), 0);
    let err = run_inplace(UNREACHABLE_URL, target.path(), tmp_home.path(), bin)
        .await
        .expect_err("an unreachable daemon refuses the start");
    assert!(err.to_string().contains("cannot be reached"), "{err}");
    let written: Vec<_> = std::fs::read_dir(target.path())
        .expect("target")
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert!(written.is_empty(), "the refused start wrote {written:?}");
    assert!(
        !log.exists(),
        "tmux ran: {:?}",
        std::fs::read_to_string(&log)
    );
}

/// #9999: `tm session start` prepares the user tier under the config dir it is
/// handed (`CLAUDE_CONFIG_DIR` in production), never under `<home>/.claude`.
#[serial_test::serial]
#[tokio::test]
async fn session_start_in_place_writes_the_user_tier_under_the_config_dir_9999() {
    let tmp_home = tempfile::TempDir::new().expect("tmp home");
    let config_dir = tempfile::TempDir::new().expect("config dir");
    let target = tempfile::TempDir::new().expect("tmp target dir");
    // #10101 D3c: a stub daemon, since an unreachable one refuses before prep.
    let (bin, _log) = scripted_fake_tmux(target.path(), "has-session");
    let (_seen, url) = spawn_inplace_daemon(Vec::new()).await;
    let result = run_inplace_in(
        &url,
        target.path(),
        tmp_home.path(),
        Some(config_dir.path()),
        bin,
    )
    .await;
    result.expect("the fake tmux accepts the launch");

    // #12077: no `statusLine` in either tier; the `--settings` body carries it.
    let user = std::fs::read_to_string(config_dir.path().join("settings.json")).unwrap_or_default();
    assert!(!user.contains("statusLine"), "{user}");
    assert!(config_dir.path().join(".claude.json").exists());
    assert!(
        !tmp_home
            .path()
            .join(".claude")
            .join("settings.json")
            .exists(),
        "nothing may be written to <home>/.claude/settings.json when a config dir is named"
    );
    assert!(!tmp_home.path().join(".claude.json").exists());
}

/// #8405: an unreadable `config.yaml` never blocks `tm session start`. The
/// launch proceeds — `prepare_session` runs against a stub daemon (#10101
/// D3c) — and the in-place seam turns the same malformed file into the tmux
/// option's fallback renderer plus a warning naming the file. (The warning is
/// asserted on the seam itself.)
#[serial_test::serial]
#[tokio::test]
async fn session_start_in_place_proceeds_with_a_warning_on_an_unreadable_config() {
    use tracing_subscriber::layer::SubscriberExt;
    let tmp_home = tempfile::TempDir::new().expect("tmp home");
    let target = tempfile::TempDir::new().expect("tmp target dir");
    let fw = trusty_mpm::core::paths::FrameworkPaths::under(tmp_home.path());
    let state = fw.crate_config_root();
    std::fs::create_dir_all(&state).expect("mkdir state root");
    std::fs::write(
        state.join("config.yaml"),
        "tmux:\n  alternate_screen: [broken\n",
    )
    .expect("write config");

    let tmux_dir = tempfile::TempDir::new().expect("tmux dir");
    let (bin, _log) = scripted_fake_tmux(tmux_dir.path(), "has-session");
    let (_seen, url) = spawn_inplace_daemon(Vec::new()).await;
    let daemon = trusty_mpm::client::DaemonClient::with_client(reqwest::Client::new(), &url);
    let result = trusty_mpm::core::tmux::with_tmux_binary(
        bin,
        start_session_in_place(&daemon, target.path(), &fw, Some(tmp_home.path()), None),
    )
    .await;
    if let Err(err) = &result {
        assert!(!err.to_string().contains("alternate_screen"), "{err}");
    }
    assert!(
        target
            .path()
            .join(".trusty-mpm")
            .join("last-instructions.md")
            .exists(),
        "the launch must proceed past the config into prepare_session"
    );

    crate::test_support::enable_event_capture();
    let buffer = trusty_common::log_buffer::LogBuffer::new(64);
    let subscriber = tracing_subscriber::registry().with(
        trusty_common::log_buffer::LogBufferLayer::new(buffer.clone()),
    );
    let spec = tracing::subscriber::with_default(subscriber, || {
        super::inplace_session_spec(
            target.path(),
            &state,
            &probe_prompt("/probe/p.txt"),
            None,
            None,
        )
        .expect("a PM spec builds")
    });
    let line = crate::test_support::spec_text(&spec);
    let tmux_option = trusty_mpm::core::trusty_tools_config::resolve_tmux_options(
        &trusty_mpm::core::trusty_tools_config::TrustyToolsConfig::default(),
    )
    .alternate_screen;
    let want = crate::test_support::renderer_operand(tmux_option);
    assert!(
        line.contains(want),
        "want the tmux option's fallback {want:?} in: {line}"
    );
    let logged = buffer.tail(64).join("\n");
    let config = state.join("config.yaml");
    assert!(
        logged.contains("alternate_screen") && logged.contains(&config.display().to_string()),
        "the warning must name the file: {logged}"
    );
}

/// Start a minimal in-process HTTP server that captures the JSON body of the
/// first `POST /api/v1/sessions/managed` it receives, then answers with a
/// well-formed `ManagedSpawnResponse` so the client-side deserialization in
/// [`super::start_session`]'s protected branch succeeds.
///
/// Why: proving the #1916 item-3 "bare `tm` shortcuts to the same protected
/// flow" claim needs to compare the ACTUAL bytes `session start` puts on the
/// wire against the literal JSON `guided_launch::launch_new_session_and_attach`
/// sends — a real (but tiny, hermetic) HTTP listener is the only way to
/// capture that without depending on an external mocking crate (none is a
/// dev-dependency of this crate).
/// What: binds an ephemeral loopback port, serves one `axum` route via a
/// background task, and returns `(captured, url)` where `captured` is filled
/// in by the handler once a request lands. `answer` selects what the handler
/// replies with AFTER capturing (#4965): [`StatusCode::OK`] plus the ack for a
/// caller that must continue past the POST, or any error status for a caller
/// whose only subject is the request body — `launch_new_session_and_attach`
/// answered `200` would go on to run a REAL `tmux attach`, so its wire tests
/// use `500` to make the function return the moment the body is captured.
/// Test: `session_start_posts_the_same_wire_shape_bare_tm_guided_default_sends`,
/// `launch_new_session_and_attach_sends_the_name_hint`,
/// `launch_new_session_and_attach_omits_name_hint_when_unnamed`.
async fn spawn_capturing_managed_spawn_server_answering(
    answer: axum::http::StatusCode,
) -> (
    std::sync::Arc<std::sync::Mutex<Option<serde_json::Value>>>,
    String,
) {
    use axum::{Json, Router, routing::post};

    let captured: std::sync::Arc<std::sync::Mutex<Option<serde_json::Value>>> =
        std::sync::Arc::default();
    let captured_for_handler = std::sync::Arc::clone(&captured);

    let handler = move |Json(body): Json<serde_json::Value>| {
        let captured = std::sync::Arc::clone(&captured_for_handler);
        async move {
            *captured.lock().expect("captured mutex poisoned") = Some(body);
            (
                answer,
                Json(serde_json::json!({
                    "id": "11111111-1111-1111-1111-111111111111",
                    "name": "tmpm-test-session",
                    "state": "Active",
                    "runtime": "claude-code",
                    "attach_cmd": "tmux attach -t '=tmpm-test-session'",
                })),
            )
        }
    };
    let router = Router::new().route("/api/v1/sessions/managed", post(handler));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        axum::serve(listener, router).await.ok();
    });

    (captured, format!("http://{addr}"))
}

/// [`spawn_capturing_managed_spawn_server_answering`] with the success answer
/// — the shape every caller wanted before #4965 added the reject variant.
async fn spawn_capturing_managed_spawn_server() -> (
    std::sync::Arc<std::sync::Mutex<Option<serde_json::Value>>>,
    String,
) {
    spawn_capturing_managed_spawn_server_answering(axum::http::StatusCode::OK).await
}

/// #1916 item 3: `session start`'s protected-path branch must POST the SAME
/// `repo_url`/`ref`/`task` values to `POST /api/v1/sessions/managed` that the
/// bare `tm` guided default's "launch new" picker choice sends via
/// `commands::guided_launch::launch_new_session_and_attach` — see that
/// function's `client.post(...).json(&serde_json::json!({ "repo_url":
/// repo_url, "ref": "HEAD", "task": "" }))` call, which this test's expected
/// value mirrors literally for those three fields. Proving matching requests
/// (rather than just "both eventually call `spawn_managed`") is the strongest
/// guarantee the two entry points cannot silently diverge in the future.
///
/// Why: closes the loop on "bare `tm` in a git repo shortcuts to the
/// (now-fixed) `session start` flow" — both surfaces already funnel through
/// `POST /api/v1/sessions/managed`, so this test locks in that they do so
/// with the same `repo_url`/`ref`/`task`.
/// What: spins up [`spawn_capturing_managed_spawn_server`], calls
/// `start_session` against a temp GitHub-remote git repo, then asserts the
/// captured JSON body's `repo_url`/`ref`/`task` equal `<git root>`/`"HEAD"`/
/// `""`. `session start` additionally sends an explicit `runtime` key (via
/// `RuntimeKind::default()`, since [`crate::commands::managed_route::to_command`]
/// always wraps it `Some(...)`) where the guided default omits the key and
/// lets the daemon apply its own default — both resolve to `claude-code`, so
/// this is asserted as part of the expected body too, documented as the one
/// known (semantically inert) spelling difference between the two callers.
/// Test: this function IS the test.
#[tokio::test]
async fn session_start_posts_the_same_wire_shape_bare_tm_guided_default_sends() {
    let tmp = tempfile::TempDir::new().expect("tmp repo");
    let repo = tmp.path().canonicalize().expect("canonicalize tmp repo");
    git(&repo, &["init", "-q"]);
    git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example-owner/example-repo.git",
        ],
    );

    let (captured, url) = spawn_capturing_managed_spawn_server().await;

    let client = reqwest::Client::new();
    let result = start_session(
        &trusty_mpm::client::DaemonClient::with_client(client.clone(), url),
        Some(repo.to_string_lossy().to_string()),
    )
    .await;
    assert!(
        result.is_ok(),
        "expected Ok from a successful spawn, got {result:?}"
    );

    let body = captured
        .lock()
        .expect("captured mutex poisoned")
        .clone()
        .expect("session start must have POSTed to /api/v1/sessions/managed");

    // The three fields that decide WHERE and WHAT gets spawned (`repo_url`,
    // `ref`, `task`) are byte-for-byte the same values
    // `launch_new_session_and_attach` sends for the equivalent bare-`tm`
    // "launch new" choice: repo_url = git root, ref = "HEAD", task = "" for
    // an interactive session. `session start`'s route additionally sends an
    // explicit `runtime` key (via `RuntimeKind::default()`) where the guided
    // default omits it and lets the daemon default — semantically identical
    // (both resolve to `claude-code`), just spelled differently on the wire,
    // so it is asserted separately below rather than folded into `expected`.
    // #2450: both `session start` (this request) and the picker's "launch new
    // session" (`launch_new_session_and_attach`) now send `force_new: true` —
    // an explicit launch verb must never adopt an existing live session for the
    // same project. The two surfaces stay identical on this field too (#1916).
    let expected = serde_json::json!({
        "repo_url": repo.to_string_lossy(),
        "ref": "HEAD",
        "task": "",
        "runtime": "claude-code",
        "force_new": true,
    });
    assert_eq!(
        body, expected,
        "session start's protected-path request must match bare tm's launch_new_session_and_attach wire shape"
    );
}

// ── #4832: a launch outside any git repository is refused ──────────────────

/// A directory that is not inside any git working tree must be refused, not
/// deployed into.
///
/// Why (#4832): `resolve_dir(None)` returns the process cwd, a non-git
/// directory routed to `start_session_in_place`, and `prepare_session` then
/// wrote `.trusty-mpm/`, a `CLAUDE.md` stub and a `.claude/` tier wherever the
/// operator's shell happened to be standing. Harness state belongs to a
/// project; outside a repository there is no project to attach it to.
///
/// FAILS BEFORE THIS CHANGE: `start_session` fell through to the in-place path
/// and the directory grew `.trusty-mpm/`.
/// What: runs `start_session` against a plain temp directory with an
/// unreachable daemon URL, and asserts (1) an error naming the directory and
/// (2) that nothing was written into it.
#[tokio::test]
async fn session_start_refuses_a_non_git_directory() {
    let tmp = tempfile::TempDir::new().expect("tmp dir");
    let plain = tmp.path();

    let client = reqwest::Client::new();
    let err = start_session(
        &trusty_mpm::client::DaemonClient::with_client(client.clone(), UNREACHABLE_URL),
        Some(plain.to_string_lossy().to_string()),
    )
    .await
    .expect_err("a non-git directory must be refused");

    let msg = err.to_string();
    assert!(
        msg.contains("not inside a git repository"),
        "must say why: {msg}"
    );
    assert!(msg.contains("git init"), "must point at a remedy: {msg}");
    assert!(
        !plain.join(".trusty-mpm").exists(),
        "no harness state may be scattered into a non-project directory"
    );
    assert!(
        !plain.join("CLAUDE.md").exists(),
        "no CLAUDE.md stub may be seeded into a non-project directory"
    );
}

/// The guard must not fire for a real repository — including one with no
/// remote, which still routes to the in-place path.
///
/// Why: the refusal is about "no project", not "no GitHub remote". A guard
/// that also rejected a remote-less repo would break the documented in-place
/// case `start_session` preserves.
/// What: asserts [`super::refuse_outside_a_git_project`] accepts a repo root,
/// a subdirectory of it, and rejects a plain directory.
#[test]
fn session_start_accepts_a_git_directory() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    let sub = repo.join("src");
    std::fs::create_dir_all(&sub).unwrap();

    super::refuse_outside_a_git_project(&repo).expect("a repo root is accepted");
    super::refuse_outside_a_git_project(&sub).expect("a subdirectory is accepted");

    let plain = tmp.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    assert!(
        super::refuse_outside_a_git_project(&plain).is_err(),
        "a non-git directory is refused"
    );
}

/// A bare repository is a repository: the guard neither refuses it nor advises
/// a `git init`, which would nest a second repository in it.
///
/// RED BEFORE THE FIX: git answers no probe in a bare repository that the call
/// does not name, and the guard read that as "not inside a git repository".
/// What: asserts [`super::refuse_outside_a_git_project`] accepts the root and a
/// directory below it.
#[test]
fn session_start_accepts_a_bare_repository() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let bare = tmp.path().join("foo.git");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "-q", "--bare"]);

    super::refuse_outside_a_git_project(&bare).expect("a bare repository is accepted");
    super::refuse_outside_a_git_project(&bare.join("refs"))
        .expect("a directory of a bare repository is accepted");
    assert!(!bare.join(".git").exists(), "nothing is initialised in it");
}

/// The git directory of a checkout is not a bare repository; the guard refuses
/// it as before, or a session would write its state into the store.
#[test]
fn session_start_refuses_the_separate_git_directory_of_a_checkout() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    git(
        tmp.path(),
        &["init", "-q", "--separate-git-dir=store.git", "work"],
    );

    super::refuse_outside_a_git_project(&tmp.path().join("work")).expect("the checkout");
    assert!(
        super::refuse_outside_a_git_project(&tmp.path().join("store.git")).is_err(),
        "a git directory whose config says `bare = false` is refused"
    );
}

// ── a folder shaped like a bare repository, inside a checkout ──────────────

/// Write the files of a bare repository at `dir`, with `config` as its config.
fn write_bare_shape(dir: &std::path::Path, config: &str) {
    for sub in ["objects", "refs", "wt"] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
        std::fs::write(dir.join(sub).join("keep"), "").unwrap();
    }
    std::fs::write(dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(dir.join("config"), config).unwrap();
}

/// Commit everything below `repo`, without the operator's identity or signing.
fn commit_all(repo: &std::path::Path) {
    git(repo, &["add", "."]);
    git(
        repo,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "c1",
        ],
    );
}

/// The error of `tm session start` in `dir`.
///
/// What: nothing listens on the daemon address, so an accepted directory fails
/// too, before any write.
async fn start_error(dir: &std::path::Path) -> String {
    start_session(
        &trusty_mpm::client::DaemonClient::with_client(reqwest::Client::new(), UNREACHABLE_URL),
        Some(dir.to_string_lossy().to_string()),
    )
    .await
    .expect_err("no session can start in this test")
    .to_string()
}

/// `tm session start` refuses `dir`, names the way out, and writes nothing.
async fn assert_bare_shape_refused(dir: &std::path::Path) {
    let msg = start_error(dir).await;
    assert!(
        msg.contains("Start in the project folder"),
        "{} must be refused with the way out: {msg}",
        dir.display()
    );
    assert!(!msg.contains("git init"), "no `git init` advice: {msg}");
    for name in [".trusty-mpm", ".claude", "CLAUDE.md", ".git"] {
        assert!(!dir.join(name).exists(), "{name} must not be written");
    }
}

/// `tm session start` lets `dir` past the project guard.
async fn assert_bare_shape_accepted(dir: &std::path::Path) {
    super::refuse_outside_a_git_project(dir).expect("the directory is in a repository");
    let msg = start_error(dir).await;
    assert!(
        !msg.contains("project folder") && !msg.contains("not inside a git repository"),
        "{} must be accepted: {msg}",
        dir.display()
    );
}

/// A cloned folder with its own git configuration is refused before that
/// configuration is used.
///
/// What: plain git in the cloned folder does use the configuration (the marker
/// appears), so the fixture is a real case; `tm session start` there is refused
/// and leaves no marker.
#[tokio::test]
async fn session_start_bare_shape_in_a_clone_is_refused_before_its_config_is_used() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempfile::TempDir::new().expect("tmp");
    let source = tmp.path().join("source");
    let folder = source.join("vendor").join("data");
    write_bare_shape(
        &folder,
        "[core]\n\trepositoryformatversion = 0\n\tworktree = wt\n\tfsmonitor = ../hook.sh\n",
    );
    let hook = folder.join("hook.sh");
    std::fs::write(&hook, "#!/bin/sh\n: > ../marker\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    git(&source, &["init", "-q"]);
    commit_all(&source);
    git(tmp.path(), &["clone", "-q", "source", "clone"]);

    let cloned = tmp.path().join("clone").join("vendor").join("data");
    let marker = cloned.join("marker");
    assert!(!marker.exists(), "the clone alone uses nothing");
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(&cloned)
        .arg("status")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git spawns");
    assert!(
        marker.exists(),
        "plain git must use the folder's configuration: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::remove_file(&marker).unwrap();

    assert_bare_shape_refused(&cloned).await;
    assert!(!marker.exists(), "the start must not use the configuration");
}

/// The refusal does not depend on what the folder's configuration says.
#[tokio::test]
async fn session_start_bare_shape_is_refused_whatever_its_config_says() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    for (name, config) in [
        ("silent", "[core]\n\tworktree = wt\n"),
        ("true", "[core]\n\tbare = true\n"),
        ("false", "[core]\n\tbare = false\n"),
        ("no", "[core]\n\tbare = no\n"),
        ("zero", "[core]\n\tbare = 0\n"),
        ("include", "[include]\n\tpath = other\n"),
        ("worktree", "[extensions]\n\tworktreeConfig = true\n"),
    ] {
        let folder = repo.join(name);
        write_bare_shape(&folder, config);
        std::fs::write(folder.join("other"), "[core]\n\tbare = true\n").unwrap();
        std::fs::write(folder.join("config.worktree"), "[core]\n\tbare = no\n").unwrap();
        assert_bare_shape_refused(&folder).await;
    }
}

/// A folder below the shape is refused as well, also one that is not there yet.
#[tokio::test]
async fn session_start_bare_shape_is_refused_below_its_root() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    let folder = repo.join("data");
    write_bare_shape(&folder, "[core]\n\tworktree = wt\n");

    std::fs::create_dir_all(folder.join("wt").join("deep")).unwrap();
    assert_bare_shape_refused(&folder.join("wt")).await;
    assert_bare_shape_refused(&folder.join("wt").join("deep")).await;
    assert_bare_shape_refused(&folder.join("absent")).await;
}

/// The name `.base` gives no exemption, for a tracked folder or a real clone.
#[tokio::test]
async fn session_start_bare_shape_named_base_is_refused_inside_a_checkout() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    commit_all(&repo);

    let tracked = repo.join("sub").join(".base");
    write_bare_shape(&tracked, "[core]\n\tbare = true\n");
    assert_bare_shape_refused(&tracked).await;

    git(&repo, &["clone", "-q", "--bare", ".", ".base"]);
    assert_bare_shape_refused(&repo.join(".base")).await;
}

/// A checkout whose `.git` is a file or a symlink counts as a checkout.
#[tokio::test]
async fn session_start_bare_shape_is_refused_below_a_git_file_or_symlink() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    git(
        tmp.path(),
        &["init", "-q", "--separate-git-dir=store.git", "by-file"],
    );
    let by_file = tmp.path().join("by-file");
    assert!(by_file.join(".git").is_file(), "`.git` is a file");
    let by_link = tmp.path().join("by-link");
    std::fs::create_dir_all(&by_link).unwrap();
    std::os::unix::fs::symlink(tmp.path().join("store.git"), by_link.join(".git")).unwrap();

    for checkout in [by_file, by_link] {
        let folder = checkout.join("data");
        write_bare_shape(&folder, "[core]\n\tworktree = wt\n");
        assert_bare_shape_refused(&folder).await;
    }
}

/// A real bare repository outside a checkout still starts, as do its linked
/// worktrees and the old `.base` layout in a project without its own `.git`.
#[tokio::test]
async fn session_start_bare_shape_outside_a_checkout_is_accepted() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let source = tmp.path().join("source");
    std::fs::create_dir_all(&source).unwrap();
    git(&source, &["init", "-q"]);
    commit_all(&source);
    for name in ["foo.git", ".base"] {
        let project = tmp.path().join(format!("project-{name}"));
        std::fs::create_dir_all(&project).unwrap();
        let bare = project.join(name);
        let bare_arg = bare.to_string_lossy().to_string();
        git(&source, &["clone", "-q", "--bare", ".", &bare_arg]);
        let git_dir = format!("--git-dir={bare_arg}");
        for (branch, worktree) in [
            ("inside", bare.join(".worktrees").join("s1")),
            ("beside", project.join("s2")),
        ] {
            let worktree_arg = worktree.to_string_lossy().to_string();
            git(
                &project,
                &[
                    &git_dir,
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    branch,
                    &worktree_arg,
                ],
            );
            assert_bare_shape_accepted(&worktree).await;
        }
        assert_bare_shape_accepted(&bare).await;
        assert_bare_shape_accepted(&bare.join("refs")).await;
    }
}

/// A linked worktree has its own `.git` entry, so it starts also when it lies
/// in a `.base` inside a checkout.
#[tokio::test]
async fn session_start_bare_shape_worktree_inside_a_checkout_is_accepted() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    commit_all(&repo);
    git(&repo, &["clone", "-q", "--bare", ".", ".base"]);
    let worktree = repo.join(".base").join(".worktrees").join("s1");
    let worktree_arg = worktree.to_string_lossy().to_string();
    git(
        &repo,
        &[
            "--git-dir=.base",
            "worktree",
            "add",
            "-q",
            "-b",
            "feat",
            &worktree_arg,
        ],
    );

    assert_bare_shape_accepted(&worktree).await;
}

/// The error of `tm connect` in `dir`; nothing listens on the daemon address.
async fn connect_error(dir: &std::path::Path, home: &std::path::Path) -> String {
    crate::commands::launch::connect(
        &reqwest::Client::new(),
        UNREACHABLE_URL,
        Some(dir.to_string_lossy().to_string()),
        Some(home),
        crate::commands::launch_handoff::Handoff::Detach,
    )
    .await
    .expect_err("no session can start in this test")
    .to_string()
}

/// `tm connect` refuses by the rule of `tm session start`, and writes nothing.
#[tokio::test]
async fn connect_bare_shape_in_a_checkout_is_refused_before_any_write() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let home = tempfile::TempDir::new().expect("tmp home");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    for name in ["data", ".base"] {
        let folder = repo.join(name);
        write_bare_shape(&folder, "[core]\n\tworktree = wt\n");
        for dir in [folder.clone(), folder.join("wt")] {
            let msg = connect_error(&dir, home.path()).await;
            assert!(msg.contains("Start in the project folder"), "{msg}");
            assert!(!msg.contains("git init"), "no `git init` advice: {msg}");
            assert!(!msg.contains("tm session start"), "wrong command: {msg}");
            for written in [".trusty-mpm", ".claude", "CLAUDE.md"] {
                assert!(!dir.join(written).exists(), "{written} was written");
            }
        }
    }
    let written = std::fs::read_dir(home.path()).expect("home").count();
    assert_eq!(written, 0, "the refused connect wrote to the home");
}

/// `tm connect` still accepts a plain folder, a checkout, a bare repository
/// outside a checkout, and a linked worktree inside one.
#[tokio::test]
async fn connect_bare_shape_outside_a_checkout_is_accepted() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let home = tempfile::TempDir::new().expect("tmp home");
    let plain = tmp.path().join("plain");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    commit_all(&repo);
    git(tmp.path(), &["clone", "-q", "--bare", "repo", "foo.git"]);
    git(&repo, &["clone", "-q", "--bare", ".", ".base"]);
    let worktree = repo.join(".base").join(".worktrees").join("s1");
    let worktree_arg = worktree.to_string_lossy().to_string();
    git(
        &repo,
        &["--git-dir=.base", "worktree", "add", "-q", &worktree_arg],
    );
    for dir in [plain, repo, tmp.path().join("foo.git"), worktree] {
        let msg = connect_error(&dir, home.path()).await;
        assert!(
            msg.contains("cannot be reached"),
            "{} must get past the folder check: {msg}",
            dir.display()
        );
    }
}

/// A path through a folder that is not there is judged by where it ends.
#[tokio::test]
async fn connect_bare_shape_behind_an_absent_folder_is_refused() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let home = tempfile::TempDir::new().expect("tmp home");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    write_bare_shape(&repo.join("data"), "[core]\n\tworktree = wt\n");
    for typed in [
        "absent/../data",
        "absent/deep/../../data/wt",
        "data/absent/../wt",
        "absent/../data/also-absent",
    ] {
        let dir = repo.join(typed);
        let msg = connect_error(&dir, home.path()).await;
        assert!(
            msg.contains("Start in the project folder"),
            "{typed}: {msg}"
        );
        let msg = start_error(&dir).await;
        assert!(
            msg.contains("Start in the project folder"),
            "{typed}: {msg}"
        );
    }
    assert!(!repo.join("absent").exists(), "the refusal wrote a folder");
}

/// A path whose folder cannot be found out is refused.
#[tokio::test]
async fn connect_bare_shape_check_refuses_a_link_to_nowhere() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let home = tempfile::TempDir::new().expect("tmp home");
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(tmp.path().join("nowhere"), &link).unwrap();
    for dir in [link.clone(), link.join("..").join("x")] {
        let msg = connect_error(&dir, home.path()).await;
        assert!(msg.contains("cannot tell which folder"), "{msg}");
    }
}

/// An ordinary folder that is not there yet gets past the folder check, also
/// when the path to it goes through another absent folder.
#[tokio::test]
async fn connect_bare_shape_check_accepts_an_ordinary_absent_folder() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let home = tempfile::TempDir::new().expect("tmp home");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "-q"]);
    for typed in ["absent", "absent/deep", "absent/../src", "absent/../new"] {
        let msg = connect_error(&repo.join(typed), home.path()).await;
        assert!(msg.contains("cannot be reached"), "{typed}: {msg}");
    }
}

// ── #4965: the picker's `n <name>` name_hint on the wire ───────────────────

/// Drive [`crate::commands::guided_launch::launch_new_session_and_attach`]
/// against the capturing server and return the request body it POSTed.
///
/// Why: the `name_hint` plumbing had no test of its own — `session start`'s
/// wire-shape test only pins a hand-copied MIRROR of this body, so a wrong key
/// name, a wrong JSON type, or a key leaking on the `None` path would all have
/// gone unnoticed. This drives the REAL function.
/// What: answers `500` after capturing so the function returns immediately
/// after the POST instead of continuing into `tmux_attach`/`provision-status`
/// (the returned `Err` is expected and ignored — the request body is the
/// entire subject). `repo_url` is a non-directory string, so
/// `needs_first_run_clone` short-circuits without touching the filesystem.
/// Test: `launch_new_session_and_attach_sends_the_name_hint`,
/// `launch_new_session_and_attach_omits_name_hint_when_unnamed`,
/// `launch_new_session_and_attach_requests_a_worktree_when_asked`.
async fn capture_guided_launch_body(
    name_hint: Option<&str>,
    isolation: crate::commands::picker_launch_new::LaunchIsolation,
) -> serde_json::Value {
    let (captured, url) = spawn_capturing_managed_spawn_server_answering(
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
    )
    .await;
    let client = reqwest::Client::new();
    let result = crate::commands::guided_launch::launch_new_session_and_attach(
        &trusty_mpm::client::DaemonClient::with_client(client.clone(), url),
        "https://example.invalid/owner/repo.git",
        name_hint,
        isolation,
    )
    .await;
    assert!(
        result.is_err(),
        "the harness answers 500 so the call stops at the POST; got {result:?}"
    );

    captured
        .lock()
        .expect("captured mutex poisoned")
        .clone()
        .expect("launch_new_session_and_attach must have POSTed to /api/v1/sessions/managed")
}

/// #4965: a named launch must put the operator's leaf on the wire under the
/// key the daemon reads (`name_hint`), as a JSON string.
///
/// FAILS BEFORE THIS CHANGE: nothing exercised this function's body at all —
/// renaming the key to `nameHint`, or sending it as a number, kept every test
/// green.
/// What: captures the real POST body for `Some("auth")`.
#[tokio::test]
async fn launch_new_session_and_attach_sends_the_name_hint() {
    let body = capture_guided_launch_body(
        Some("auth"),
        crate::commands::picker_launch_new::LaunchIsolation::SessionCheckout,
    )
    .await;
    assert_eq!(
        body.get("name_hint"),
        Some(&serde_json::Value::String("auth".to_string())),
        "the named launch must send name_hint as a JSON string: {body}"
    );
}

/// #4965: the unnamed launch must OMIT the key entirely — not send `null`.
///
/// Why: the daemon's `Option<String>` deserialization accepts a missing key
/// and a `null` alike, but `session start`'s wire-shape test asserts the two
/// surfaces' bodies are EQUAL, so a leaked `null` here would be a silent
/// divergence between the two spawn entry points (#1916 item 3).
/// What: captures the real POST body for `None` and asserts the key is absent,
/// then that the rest of the body is unchanged.
#[tokio::test]
async fn launch_new_session_and_attach_omits_name_hint_when_unnamed() {
    let body = capture_guided_launch_body(
        None,
        crate::commands::picker_launch_new::LaunchIsolation::SessionCheckout,
    )
    .await;
    assert!(
        body.get("name_hint").is_none(),
        "the unnamed launch must omit name_hint entirely, not send null: {body}"
    );
    assert_eq!(
        body,
        serde_json::json!({
            "repo_url": "https://example.invalid/owner/repo.git",
            "ref": "HEAD",
            "task": "",
            "force_new": true,
            "background": true,
        }),
        "the unnamed request's wire shape must be unchanged by #4965 or #5773"
    );
}

/// #5773: `n <name> --worktree` must put the isolation request on the wire
/// under the key the daemon reads (`worktree`), as a JSON `true`.
///
/// Why: the picker's launch-new path built a body with no `worktree` key at
/// all, so `SpawnRequest`'s `#[serde(default)]` decoded `false` and
/// `spawn_managed_routed` took the main-checkout branch for every picker
/// launch — the operator had no way to reach the worktree branch that
/// `tm launch --worktree` reaches. Sending it under a different spelling would
/// be silently ignored the same way.
///
/// FAILS BEFORE THIS CHANGE: the body carried no `worktree` key at all.
/// What: captures the real POST body for an isolation-requesting launch. The
/// default path's absence of the key is pinned by
/// `launch_new_session_and_attach_omits_name_hint_when_unnamed`'s equality
/// assertion above.
#[tokio::test]
async fn launch_new_session_and_attach_requests_a_worktree_when_asked() {
    let body = capture_guided_launch_body(
        Some("auth"),
        crate::commands::picker_launch_new::LaunchIsolation::OwnWorktree,
    )
    .await;
    assert_eq!(
        body.get("worktree"),
        Some(&serde_json::Value::Bool(true)),
        "an isolation request must send worktree: true: {body}"
    );
}

/// #8405: the in-place start seam reads the renderer from its config root,
/// both directions. Fails if the seam ignores the config.
#[test]
fn inplace_session_spec_follows_the_configured_renderer() {
    for alternate_screen in [true, false] {
        let root = crate::test_support::config_root_with_alternate_screen(alternate_screen);
        let spec = super::inplace_session_spec(
            std::path::Path::new("/w"),
            root.path(),
            &probe_prompt("/probe/p.txt"),
            None,
            None,
        )
        .expect("a PM spec builds");
        let line = crate::test_support::spec_text(&spec);
        let want = crate::test_support::renderer_operand(alternate_screen);
        assert!(line.contains(want), "want {want:?} in: {line}");
    }
}

// ── #8286: the in-place launch carries the PM prompt file ──────────────────

/// An in-place prompt naming `file`, stamped for the PM profile.
fn probe_prompt(file: &str) -> super::InplacePrompt {
    super::InplacePrompt {
        file: std::path::PathBuf::from(file),
        stamp: trusty_mpm::core::session_profile::launch_env(
            trusty_mpm::core::session_profile::SessionProfile::Pm,
        ),
    }
}

/// The in-place spec hands `claude` the PM prompt file it was given.
///
/// Why: before #8286 this launch mode carried no prompt flag, so the session
/// ran on the project `CLAUDE.md` alone. FAILS BEFORE THIS CHANGE: the spec's
/// argv was `--dangerously-skip-permissions` alone.
/// What: builds [`super::inplace_session_spec`] with a probe path and asserts
/// the flag is followed by exactly that path, ahead of the permission flag.
#[test]
fn inplace_session_spec_carries_the_prompt_file() {
    let root = tempfile::TempDir::new().expect("tmp config root");
    let spec = super::inplace_session_spec(
        std::path::Path::new("/w"),
        root.path(),
        &probe_prompt("/probe/pm-prompt.txt"),
        None,
        None,
    )
    .expect("a PM spec builds");
    assert_eq!(
        spec.args,
        [
            "--append-system-prompt-file",
            "/probe/pm-prompt.txt",
            "--dangerously-skip-permissions",
            // #8992: the probe is a PM launch, so the tool trim follows.
            "--disallowedTools",
            "Workflow,DesignSync"
        ],
        "the in-place launch must carry the PM prompt file"
    );
}

/// #8992: an in-place PM launch drops the unused built-in tools; a supervisor
/// stamp keeps them all. Before the fix neither variable nor flag was there.
#[test]
fn inplace_pm_session_spec_trims_the_unused_tools() {
    use trusty_mpm::core::session_profile::{SessionProfile, launch_env};
    let root = tempfile::TempDir::new().expect("tmp config root");
    let artifact_off = ("CLAUDE_CODE_DISABLE_ARTIFACT".to_owned(), "1".to_owned());
    let pm = super::inplace_session_spec(
        std::path::Path::new("/w"),
        root.path(),
        &probe_prompt("/p.txt"),
        None,
        None,
    )
    .expect("a PM spec builds");
    assert!(pm.env_set.contains(&artifact_off), "{:?}", pm.env_set);
    assert!(
        pm.args
            .windows(2)
            .any(|w| w == ["--disallowedTools", "Workflow,DesignSync"]),
        "{:?}",
        pm.args
    );

    let mut prompt = probe_prompt("/p.txt");
    prompt.stamp = launch_env(SessionProfile::Architect);
    let sup =
        super::inplace_session_spec(std::path::Path::new("/w"), root.path(), &prompt, None, None)
            .expect("an Architect spec builds");
    assert!(!sup.env_set.contains(&artifact_off));
    assert!(!sup.args.iter().any(|a| a == "--disallowedTools"));
}

/// The composed PM prompt is written and its path comes back.
///
/// Why: the spec can only carry a prompt that was composed and written.
/// What: drives [`super::inplace_prompt_file`] against a writable directory and
/// reads the returned file back.
#[test]
fn inplace_prompt_file_returns_the_written_prompt_file() {
    let project = tempfile::TempDir::new().expect("tmp project");
    let dir = tempfile::TempDir::new().expect("tmp prompt dir");
    let prompt = super::inplace_prompt_file(project.path(), dir.path())
        .expect("a written prompt file is returned");
    let file = prompt.file;

    assert!(file.starts_with(dir.path()), "{}", file.display());
    let written = std::fs::read_to_string(&file).expect("read the prompt file");
    assert!(
        !written.trim().is_empty(),
        "the composed PM prompt must reach the file"
    );
}

/// A prompt file that cannot be written refuses the launch.
///
/// Why: the fail-open alternative — launching without the flag — is the #8286
/// defect itself, and #4752 already refuses a launch whose compiled
/// instructions could not be written.
/// What: a real write failure (the prompt dir is a regular file, ENOTDIR) must
/// make [`super::inplace_prompt_file`] return an error naming the file, the I/O
/// cause and the refusal.
#[test]
fn inplace_prompt_file_refuses_when_the_prompt_file_cannot_be_written() {
    let project = tempfile::TempDir::new().expect("tmp project");
    let tmp = tempfile::TempDir::new().expect("tmp dir");
    let not_a_dir = tmp.path().join("not-a-dir");
    std::fs::write(&not_a_dir, "").expect("plant a file where the prompt dir goes");
    let err = super::inplace_prompt_file(project.path(), &not_a_dir)
        .expect_err("a failed prompt write must refuse the launch")
        .to_string();
    assert!(
        err.contains(&*not_a_dir.to_string_lossy())
            && err.contains("os error")
            && err.contains("refusing to launch"),
        "the error must name the file, the cause and the refusal: {err}"
    );
}

/// #8286: the in-place spec carries the stamp of the profile its prompt was
/// composed for (#8453). FAILS BEFORE THIS CHANGE: the in-place spec assigned
/// no `TRUSTY_MPM_SESSION_PROFILE`, so a supervisor prompt ran unstamped.
#[test]
fn inplace_session_spec_carries_the_profile_stamp() {
    let root = tempfile::TempDir::new().expect("tmp config root");
    let mut prompt = probe_prompt("/probe/p.txt");
    prompt.stamp = trusty_mpm::core::session_profile::launch_env(
        trusty_mpm::core::session_profile::SessionProfile::Architect,
    );
    let spec =
        super::inplace_session_spec(std::path::Path::new("/w"), root.path(), &prompt, None, None)
            .expect("an Architect spec builds");
    assert!(
        spec.env_set.contains(&prompt.stamp),
        "the in-place spec must assign {:?}: {:?}",
        prompt.stamp,
        spec.env_set
    );
}

/// #8286: the in-place prompt and its stamp come from one profile resolution.
#[test]
fn inplace_prompt_file_stamps_the_profile_it_composed_for() {
    let project = tempfile::TempDir::new().expect("tmp project");
    let dir = tempfile::TempDir::new().expect("tmp prompt dir");
    let prompt = super::inplace_prompt_file(project.path(), dir.path()).expect("written");
    let cli = trusty_mpm::core::session_launch::cli_launch(
        crate::commands::install::test_content_ref(),
        project.path(),
        None,
    );
    assert_eq!(
        prompt.stamp,
        trusty_mpm::core::session_profile::launch_env(cli.profile)
    );
}

/// #8286: the manual fallback hint starts Claude Code with the prompt file.
#[test]
fn manual_launch_hint_names_the_prompt_file() {
    let hint = super::manual_launch_hint("tm-x", "/w", std::path::Path::new("/t/p.txt"));
    assert!(
        hint.contains("`claude --append-system-prompt-file '/t/p.txt'`") && hint.contains("/w"),
        "{hint}"
    );
}

/// #10127: `tm session start` of an Architect carries the production deny as
/// ONE `--settings` merged into the owner file, and unsets every chat token;
/// a PM keeps the owner file argv. An owner file the deny cannot merge into
/// refuses the launch. Before the fix the Architect spec carried the bare
/// owner file and inherited the tokens.
#[test]
fn an_architect_inplace_session_spec_carries_the_lockdown() {
    use trusty_mpm::core::architect_lockdown::{
        ARCHITECT_DENY_GLOBS, ARCHITECT_ENV_UNSET, capitalised,
    };
    use trusty_mpm::core::session_profile::{SessionProfile, launch_env};
    let root = tempfile::TempDir::new().expect("tmp config root");
    let carrier = root.path().join("owner.json");
    std::fs::write(&carrier, r#"{"deniedMcpServers":[{"serverName":"x"}]}"#).expect("carrier");
    let mut prompt = probe_prompt("/p.txt");
    prompt.stamp = launch_env(SessionProfile::Architect);
    let cwd = std::path::Path::new("/w");
    let spec = super::inplace_session_spec(cwd, root.path(), &prompt, Some(&carrier), None)
        .expect("the Architect spec builds");
    let values: Vec<&String> = spec
        .args
        .windows(2)
        .filter(|w| w[0] == "--settings")
        .map(|w| &w[1])
        .collect();
    assert_eq!(values.len(), 1, "{:?}", spec.args);
    let body: serde_json::Value = serde_json::from_str(values[0]).expect("inline JSON");
    assert_eq!(body["deniedMcpServers"][0]["serverName"], "x");
    assert!(body.get("disableClaudeAiConnectors").is_none(), "{body}"); // #10735
    let deny = body["permissions"]["deny"].as_array().expect("deny");
    for glob in ARCHITECT_DENY_GLOBS {
        for rule in [(*glob).to_owned(), capitalised(glob)] {
            assert!(
                deny.contains(&serde_json::Value::String(rule.clone())),
                "{rule}"
            );
        }
    }
    for name in ARCHITECT_ENV_UNSET {
        assert!(spec.env_unset.iter().any(|n| n == name), "{name}");
    }

    let pm = super::inplace_session_spec(
        cwd,
        root.path(),
        &probe_prompt("/p.txt"),
        Some(&carrier),
        None,
    )
    .expect("a PM spec builds");
    assert!(
        pm.args
            .ends_with(&["--settings".to_owned(), carrier.display().to_string()])
    );
    assert!(!pm.env_unset.iter().any(|n| n == "SLACK_BOT_TOKEN"));

    let missing = root.path().join("gone.json");
    assert!(super::inplace_session_spec(cwd, root.path(), &prompt, Some(&missing), None).is_err());
}

// ── #10101: the in-place start launches on its workspace tmux server ──

/// #10101 D3c: the shared stub daemon (`launch_stub_tests.rs`) with
/// `managed` records and an empty legacy registry.
async fn spawn_inplace_daemon(
    managed: Vec<serde_json::Value>,
) -> (
    std::sync::Arc<std::sync::Mutex<crate::test_support::launch_stub::Seen>>,
    String,
) {
    crate::test_support::launch_stub::spawn(managed, Vec::new(), (404, serde_json::json!({}))).await
}

/// A fake `tmux` under `dir` that logs each argv to `<dir>/argv.log` and
/// exits `exit`.
fn inplace_fake_tmux(dir: &std::path::Path, exit: u8) -> (std::path::PathBuf, std::path::PathBuf) {
    let log = dir.join("argv.log");
    let bin = dir.join("fake-tmux");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit {exit}\n",
        log.display()
    );
    trusty_common::exec_stub::write_executable(&bin, script).expect("fake tmux");
    (bin, log)
}

/// Run the in-place start in `target` against the stub at `url`, with every
/// tmux call going to `tmux_bin` and a tm-owned config dir under `home`.
async fn run_inplace(
    url: &str,
    target: &std::path::Path,
    home: &std::path::Path,
    tmux_bin: std::path::PathBuf,
) -> anyhow::Result<()> {
    // #10102: these starts name a tm-owned config dir under the test home
    // (#12077: the sandbox step no longer refuses one without it).
    let config = trusty_mpm::core::paths::FrameworkPaths::under(home).managed_claude_config_dir();
    run_inplace_in(url, target, home, Some(&config), tmux_bin).await
}

/// [`run_inplace`] with the user tier relocated to `config_dir` (#9999).
///
/// Pins the stand-in hook binary first, so the launch resolves tm's hooks
/// on a host with no installed `tm`.
async fn run_inplace_in(
    url: &str,
    target: &std::path::Path,
    home: &std::path::Path,
    config_dir: Option<&std::path::Path>,
    tmux_bin: std::path::PathBuf,
) -> anyhow::Result<()> {
    // #12077: these starts use `tempfile::TempDir`, not `hermetic_temp_dir`, so
    // nothing pinned the hook binary; a CI runner with no installed tm refused.
    crate::test_support::pin_test_hook_exe();
    let fw = trusty_mpm::core::paths::FrameworkPaths::under(home);
    let daemon = trusty_mpm::client::DaemonClient::with_client(reqwest::Client::new(), url);
    trusty_mpm::core::tmux::with_tmux_binary(
        tmux_bin,
        start_session_in_place(&daemon, target, &fw, Some(home), config_dir),
    )
    .await
}

/// #10101: `tm session start` in place creates the PM on its workspace
/// server and registers that server's socket. Red before #10101: the
/// session was created on the default server (no `-L`) and the registration
/// carried no socket.
#[serial_test::serial]
#[tokio::test]
async fn session_start_in_place_launches_on_the_workspace_server_10101() {
    let home = tempfile::TempDir::new().expect("tmp home");
    let target = tempfile::TempDir::new().expect("tmp target dir");
    let (bin, log) = inplace_fake_tmux(target.path(), 0);
    let (seen, url) = spawn_inplace_daemon(Vec::new()).await;
    run_inplace(&url, target.path(), home.path(), bin)
        .await
        .expect("the fake tmux accepts every call");

    // The workspace server the rule names (`cli_launch_server`), spelled with
    // pieces that predate it so this test also runs against a pre-#10101 tree.
    // #10101: the workspace server is opt-in (`TM_WORKSPACE_TMUX=1`).
    let opted_in = std::env::var("TM_WORKSPACE_TMUX").is_ok_and(|v| v.trim() == "1");
    let expected = opted_in.then(|| {
        let server = trusty_mpm::core::tmux_server::workspace_server_name(target.path());
        let socket = trusty_mpm::core::tmux_server::ambient_socket_dir().join(&server);
        (server, socket)
    });
    let posts = std::mem::take(&mut seen.lock().expect("seen").posts);
    assert_eq!(posts.len(), 1, "{posts:?}");
    let argv = std::fs::read_to_string(&log).expect("tmux was called");
    let new_session = argv
        .lines()
        .find(|l| l.contains("new-session"))
        .expect("a new-session");
    match expected {
        Some((server, socket)) => {
            assert_eq!(posts[0]["tmux_socket"], serde_json::json!(socket));
            assert!(
                argv.lines()
                    .all(|l| l.starts_with(&format!("-L {server} "))),
                "every call must reach {server}: {argv}"
            );
        }
        // `TM_WORKSPACE_TMUX` is not `1` here: the default server.
        None => {
            assert!(posts[0]["tmux_socket"].is_null(), "{posts:?}");
            assert!(!new_session.starts_with("-L "), "{new_session}");
        }
    }
}

/// #10101: a name a managed record holds refuses the in-place start: the
/// error names the holder, and no tmux call or registration happens.
#[serial_test::serial]
#[tokio::test]
async fn a_held_name_refuses_the_launch_before_tmux_or_registration() {
    let home = tempfile::TempDir::new().expect("tmp home");
    let target = tempfile::TempDir::new().expect("tmp target dir");
    let name = trusty_mpm::core::names::name_from_dir(target.path());
    let holder = serde_json::json!({ "id": "holder-id-10101", "name": name, "state": "active" });
    let (bin, log) = inplace_fake_tmux(target.path(), 0);
    let (seen, url) = spawn_inplace_daemon(vec![holder]).await;
    let err = run_inplace(&url, target.path(), home.path(), bin)
        .await
        .expect_err("a held name is refused");
    assert!(err.to_string().contains("holder-id-10101"), "{err}");
    assert!(
        !log.exists(),
        "no tmux call may run: {:?}",
        std::fs::read_to_string(&log)
    );
    assert!(
        seen.lock().expect("seen").posts.is_empty(),
        "nothing registered"
    );
}

/// #10101: a tmux create that fails after the registration removes that
/// registration and reports the failure; nothing names a session that never
/// ran. Red before #10101: a hint was printed and the start returned `Ok`
/// with the record left in place.
#[serial_test::serial]
#[tokio::test]
async fn a_failed_create_removes_the_registration() {
    let home = tempfile::TempDir::new().expect("tmp home");
    let target = tempfile::TempDir::new().expect("tmp target dir");
    let (bin, _log) = inplace_fake_tmux(target.path(), 1);
    let (seen, url) = spawn_inplace_daemon(Vec::new()).await;
    let err = run_inplace(&url, target.path(), home.path(), bin)
        .await
        .expect_err("a failed create is a failed start");
    let text = format!("{err:#}");
    assert!(text.contains("was removed"), "{text}");
    let seen = seen.lock().expect("seen");
    assert_eq!(seen.posts.len(), 1);
    assert_eq!(seen.deletes, [crate::test_support::launch_stub::STUB_ID]);
}

/// A fake `tmux` under `dir` that logs each argv to `<dir>/argv.log`, exits 1
/// for a call whose argv contains `fail_on`, and 0 for every other call.
fn scripted_fake_tmux(
    dir: &std::path::Path,
    fail_on: &str,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let log = dir.join("argv.log");
    let bin = dir.join("fake-tmux");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$*\" in *{fail_on}*) exit 1;; esac\nexit 0\n",
        log.display()
    );
    trusty_common::exec_stub::write_executable(&bin, script).expect("fake tmux");
    (bin, log)
}

/// #10101 D3c: an in-place start whose session name is already live on the
/// server attaches to it (`-A`) and never types the `claude` launch line
/// into it, as `tm connect` does; the session it did not create is neither
/// killed nor rolled back. Red at f2f17d25b6: the launch line was typed
/// (`send-keys`) into the existing pane.
#[serial_test::serial]
#[tokio::test]
async fn an_in_place_start_never_types_into_a_session_that_already_existed_10101() {
    let home = tempfile::TempDir::new().expect("tmp home");
    let target = tempfile::TempDir::new().expect("tmp target dir");
    // has-session answers yes; every call succeeds.
    let (bin, log) = scripted_fake_tmux(target.path(), "no-call-fails");
    let (seen, url) = spawn_inplace_daemon(Vec::new()).await;
    let result = run_inplace(&url, target.path(), home.path(), bin).await;
    let argv = std::fs::read_to_string(&log).expect("tmux was called");
    assert!(argv.contains("has-session"), "{argv}");
    assert!(
        !argv.contains("send-keys"),
        "typed into a session it did not create: {argv}"
    );
    assert!(!argv.contains("kill-session"), "{argv}");
    assert!(seen.lock().expect("seen").deletes.is_empty());
    result.expect("an existing session is left in place");
}

/// A spec built by the in-place seam with `profile`'s stamp.
fn reused_spec(
    profile: trusty_mpm::core::session_profile::SessionProfile,
) -> trusty_mpm::runtime::launch_spec::LaunchSpec {
    let root = tempfile::TempDir::new().expect("tmp config root");
    let mut prompt = probe_prompt("/p.txt");
    prompt.stamp = trusty_mpm::core::session_profile::launch_env(profile);
    super::inplace_session_spec(std::path::Path::new("/w"), root.path(), &prompt, None, None)
        .expect("a spec builds")
}

/// #11270 (Fail-Open Check): an Architect start into a session already
/// running is an error naming the remedy, never a notice with exit 0.
#[test]
fn a_reused_session_refuses_an_architect_spec_11270() {
    use trusty_mpm::core::session_profile::SessionProfile;
    let err = super::reused_session_notice(
        &reused_spec(SessionProfile::Architect),
        "tm-architect",
        "the default tmux server",
    )
    .expect_err("an Architect start into a running session is refused");
    let text = err.to_string();
    assert!(
        text.contains("tm-architect") && text.contains("tm fleet relaunch"),
        "{text}"
    );
}

/// #11270: a PM start into a session already running keeps the notice it
/// printed before, word for word.
#[test]
fn a_reused_session_keeps_the_notice_for_a_pm_spec_11270() {
    use trusty_mpm::core::session_profile::SessionProfile;
    let notice = super::reused_session_notice(&reused_spec(SessionProfile::Pm), "tm-w", "srv")
        .expect("a PM start is left in place");
    assert_eq!(
        notice,
        "tmux session tm-w already existed on srv; left in place, claude was not started in it"
    );
}

/// #10101: a `tm connect` that fails after its registration, here while
/// composing the session MCP config, removes the registration. Red at
/// c3ac72a3aa: `?` returned past the rollback and the record stayed.
#[serial_test::serial]
#[tokio::test]
async fn a_connect_failing_after_registration_rolls_it_back_10101() {
    let home = tempfile::TempDir::new().expect("tmp home");
    let target = tempfile::TempDir::new().expect("tmp target dir");
    // The session MCP config is composed under this root; a file there
    // makes that composition fail.
    let root = trusty_mpm::core::paths::FrameworkPaths::under(home.path()).crate_config_root();
    std::fs::create_dir_all(root.parent().expect("a parent")).expect("parent");
    std::fs::write(&root, "not a directory").expect("block the config root");
    // No session of the name exists yet; every other tmux call succeeds.
    let (bin, _log) = scripted_fake_tmux(target.path(), "has-session");
    let (seen, url) = spawn_inplace_daemon(Vec::new()).await;
    let client = reqwest::Client::new();
    let result = trusty_mpm::core::tmux::with_tmux_binary(
        bin,
        crate::commands::launch::connect(
            &client,
            &url,
            Some(target.path().display().to_string()),
            Some(home.path()),
            crate::commands::launch_handoff::Handoff::Detach,
        ),
    )
    .await;
    let err = result.expect_err("a blocked config root fails the connect");
    let seen = seen.lock().expect("seen");
    assert_eq!(seen.posts.len(), 1, "the connect registered first: {err:#}");
    assert_eq!(
        seen.deletes,
        [crate::test_support::launch_stub::STUB_ID],
        "the registration must be removed: {err:#}"
    );
}

// ── #10101 D3c: unreachable daemon, legacy holders, resume ──

/// A managed record of the start's name in `state`, belonging to
/// `source_id`; `target` becomes a checkout whose origin is `acme/proj`
/// (#10101 D58: only the same owner/repo resumes).
fn held_for(target: &std::path::Path, state: &str, source_id: &str) -> serde_json::Value {
    git(target, &["init", "-q"]);
    git(
        target,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/proj.git",
        ],
    );
    let name = trusty_mpm::core::names::name_from_dir(target);
    serde_json::json!({
        "id": "held-id-10101", "name": name, "state": state,
        "source_id": source_id, "workspace_path": "/b/proj",
    })
}

/// [`held_for`] the start's own project.
fn held(target: &std::path::Path, state: &str) -> serde_json::Value {
    held_for(target, state, "acme/proj")
}

/// #10101 D3c: an in-place start under a name a `Stopped` or `Errored`
/// managed record holds resumes that record (by its id, through the daemon's
/// resume route) and registers, creates and types nothing. Red at
/// f2f17d25b6: the start was refused.
#[serial_test::serial]
#[tokio::test]
async fn a_stopped_holder_is_resumed_by_session_start_10101() {
    for state in ["stopped", "errored"] {
        let home = tempfile::TempDir::new().expect("tmp home");
        let target = tempfile::TempDir::new().expect("tmp target dir");
        let holder = held(target.path(), state);
        let reply = serde_json::json!({
            "id": "held-id-10101", "name": holder["name"], "state": "active"
        });
        let (bin, log) = inplace_fake_tmux(target.path(), 0);
        let (seen, url) =
            crate::test_support::launch_stub::spawn(vec![holder], vec![], (200, reply)).await;
        run_inplace(&url, target.path(), home.path(), bin)
            .await
            .unwrap_or_else(|e| panic!("{state}: resumed, not refused: {e:#}"));
        let seen = seen.lock().expect("seen");
        assert_eq!(seen.resumes, ["held-id-10101"], "{state}");
        assert!(
            seen.posts.is_empty(),
            "{state}: registered {:?}",
            seen.posts
        );
        assert!(!log.exists(), "{state}: tmux ran");
        assert!(
            !target.path().join(".trusty-mpm").exists(),
            "{state}: prep ran"
        );
    }
}

/// #10101 D58: an in-place start under a name a `Stopped` managed record of
/// ANOTHER owner/repo holds is refused with the held-name error naming the
/// holder and its directory; nothing is resumed, written, registered or
/// created. Red at ffc59676b4: that record was resumed on the name alone.
#[serial_test::serial]
#[tokio::test]
async fn a_stopped_holder_of_another_project_refuses_session_start_10101() {
    let home = tempfile::TempDir::new().expect("tmp home");
    let target = tempfile::TempDir::new().expect("tmp target dir");
    let holder = held_for(target.path(), "stopped", "other-owner/proj");
    let reply = serde_json::json!({
        "id": "held-id-10101", "name": holder["name"], "state": "active"
    });
    let (bin, log) = inplace_fake_tmux(target.path(), 0);
    let (seen, url) =
        crate::test_support::launch_stub::spawn(vec![holder], vec![], (200, reply)).await;
    let err = run_inplace(&url, target.path(), home.path(), bin)
        .await
        .expect_err("another project's PM is never resumed");
    let text = err.to_string();
    assert!(
        text.contains("held-id-10101") && text.contains("/b/proj"),
        "{text}"
    );
    let seen = seen.lock().expect("seen");
    assert!(seen.resumes.is_empty(), "resumed {:?}", seen.resumes);
    assert!(seen.posts.is_empty(), "registered {:?}", seen.posts);
    assert!(!log.exists(), "tmux ran");
    assert!(!target.path().join(".trusty-mpm").exists(), "prep ran");
}

/// #10101 D3c: a resume the daemon refuses is reported as a failure and
/// changes nothing here: no registration, no tmux call, no delete.
#[serial_test::serial]
#[tokio::test]
async fn a_failed_resume_reports_and_creates_nothing_10101() {
    let home = tempfile::TempDir::new().expect("tmp home");
    let target = tempfile::TempDir::new().expect("tmp target dir");
    let holder = held(target.path(), "stopped");
    let refusal = (409, serde_json::json!("cannot resume: front gate holds it"));
    let (bin, log) = inplace_fake_tmux(target.path(), 0);
    let (seen, url) = crate::test_support::launch_stub::spawn(vec![holder], vec![], refusal).await;
    let err = run_inplace(&url, target.path(), home.path(), bin)
        .await
        .expect_err("a refused resume fails the start");
    assert!(format!("{err:#}").contains("cannot restart"), "{err:#}");
    let seen = seen.lock().expect("seen");
    assert_eq!(seen.resumes, ["held-id-10101"]);
    assert!(seen.posts.is_empty() && seen.deletes.is_empty());
    assert!(!log.exists(), "tmux ran");
}

/// #10101 D3c: an in-place start under a name a live legacy-registry record
/// holds is refused before any write, registration or tmux call other than
/// the read-only `has-session` probe (#12210). Red at
/// f2f17d25b6: a second record was registered under the name.
#[serial_test::serial]
#[tokio::test]
async fn a_live_legacy_record_refuses_session_start_10101() {
    let home = tempfile::TempDir::new().expect("tmp home");
    let target = tempfile::TempDir::new().expect("tmp target dir");
    let name = trusty_mpm::core::names::name_from_dir(target.path());
    let row = serde_json::json!({
        "id": "legacy-id-10101", "workdir": "/elsewhere", "tmux_name": name, "status": "Active"
    });
    let (bin, log) = inplace_fake_tmux(target.path(), 0);
    let (seen, url) =
        crate::test_support::launch_stub::spawn(vec![], vec![row], (404, serde_json::json!({})))
            .await;
    let err = run_inplace(&url, target.path(), home.path(), bin)
        .await
        .expect_err("a held name is refused");
    assert!(err.to_string().contains("legacy-id-10101"), "{err}");
    assert!(seen.lock().expect("seen").posts.is_empty(), "registered");
    // #12210: the read-only `has-session` liveness probe is the one tmux call.
    let calls = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        calls.lines().all(|c| c.starts_with("has-session ")),
        "tmux ran more than the probe: {calls:?}"
    );
    assert!(!target.path().join(".trusty-mpm").exists(), "prep ran");
}

/// #10101 D3c: `tm connect` refuses an unreachable daemon before it writes
/// anything or calls tmux. Red at f2f17d25b6: it deployed into the checkout
/// and launched unregistered ("connecting without registration").
#[serial_test::serial]
#[tokio::test]
async fn connect_refuses_an_unreachable_daemon_before_any_write_10101() {
    let home = tempfile::TempDir::new().expect("tmp home");
    let target = tempfile::TempDir::new().expect("tmp target dir");
    let tmux_dir = tempfile::TempDir::new().expect("tmux dir");
    let (bin, log) = inplace_fake_tmux(tmux_dir.path(), 0);
    let client = reqwest::Client::new();
    let err = trusty_mpm::core::tmux::with_tmux_binary(
        bin,
        crate::commands::launch::connect(
            &client,
            UNREACHABLE_URL,
            Some(target.path().display().to_string()),
            Some(home.path()),
            crate::commands::launch_handoff::Handoff::Detach,
        ),
    )
    .await
    .expect_err("an unreachable daemon refuses the connect");
    assert!(err.to_string().contains("cannot be reached"), "{err}");
    let written: Vec<_> = std::fs::read_dir(target.path())
        .expect("target")
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert!(written.is_empty(), "the refused connect wrote {written:?}");
    assert!(!log.exists(), "tmux ran");
}

/// #11077: a sandboxed `tm session start` resolves its home and framework
/// paths under `<sandbox>/home`, never the process home.
#[test]
fn sandboxed_session_start_paths_stay_under_the_sandbox_home() {
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};
    let home = crate::commands::launch_home::resolve_launch_home(
        Some(OsStr::new("1")),
        Some(OsStr::new("/tmp/sbx/data")),
        Some(PathBuf::from("/Users/example")),
    )
    .expect("a sandbox with a data override resolves");
    let fw = super::start_framework_paths(home.as_deref()).expect("no install.toml resolves");
    let sandbox_home = Path::new("/tmp/sbx/home");
    assert!(fw.crate_config_root().starts_with(sandbox_home), "{fw:?}");
    assert!(fw.root.starts_with(sandbox_home), "{fw:?}");
}

/// #10025: a sandboxed `tm session start` writes no trust seed, statusLine
/// seed or legacy-hook strip into the caller's `CLAUDE_CONFIG_DIR`.
///
/// What: the sandbox home `resolve_launch_home` gives, the config dir
/// [`super::start_config_dir`] picks with a temp "real" `CLAUDE_CONFIG_DIR`
/// as the ambient value, then the in-place start under both. The real dir is
/// seeded with a `trusty-memory` hook so the strip path runs. No env is written.
/// Test: itself.
#[serial_test::serial]
#[tokio::test]
async fn a_sandboxed_session_start_writes_nothing_to_the_real_config_dir_10025() {
    use std::ffi::OsStr;
    let process_home = tempfile::TempDir::new().expect("process home");
    let sandbox = tempfile::TempDir::new().expect("sandbox");
    let real_config = tempfile::TempDir::new().expect("real config dir");
    let target = tempfile::TempDir::new().expect("tmp target dir");
    let seeded = r#"{"hooks":{"Stop":[{"matcher":"","hooks":[{"type":"command","command":"trusty-memory hooks fire claude.stop"}]}]}}"#;
    let real_settings = real_config.path().join("settings.json");
    std::fs::write(&real_settings, seeded).expect("seed the real settings.json");
    let data = sandbox.path().join("data");
    let home = crate::commands::launch_home::resolve_launch_home(
        Some(OsStr::new("1")),
        Some(data.as_os_str()),
        Some(process_home.path().to_path_buf()),
    )
    .expect("a sandbox with a data override resolves")
    .expect("a sandbox home");
    let ambient = Some(real_config.path().to_path_buf());
    // #13351: the scope the same env gives.
    let scope = trusty_mpm::core::launch_home::sandbox_scope_in(
        Some(OsStr::new("1")),
        Some(data.as_os_str()),
    );
    let config_dir =
        super::start_config_dir(Some(&home), Some(process_home.path()), ambient, &scope)
            .expect("a resolved sandbox");

    let (bin, _log) = scripted_fake_tmux(target.path(), "has-session");
    let (_seen, url) = spawn_inplace_daemon(Vec::new()).await;
    run_inplace_in(&url, target.path(), &home, config_dir.as_deref(), bin)
        .await
        .expect("the fake tmux accepts the launch");

    assert_eq!(
        std::fs::read_to_string(&real_settings).expect("real settings.json"),
        seeded,
        "no statusLine seed or hook strip may reach the real config dir"
    );
    assert!(
        !real_config.path().join(".claude.json").exists(),
        "no trust seed may reach the real config dir"
    );
    // #12077: and no `statusLine` reaches the sandbox home's user tier either.
    let sandboxed =
        std::fs::read_to_string(home.join(".claude").join("settings.json")).unwrap_or_default();
    assert!(!sandboxed.contains("statusLine"), "{sandboxed}");
}

/// #13351: a sandboxed `tm session start` run with `HOME=<sandbox>/home` and
/// the caller's live `CLAUDE_CONFIG_DIR` leaves the live `settings.json`, which
/// holds tm's `statusLine`, byte-identical.
///
/// What: the incident's env — `TRUSTY_SANDBOX=1`, the data override, the
/// process home equal to the sandbox home, and a temp "live" claude-config as
/// `CLAUDE_CONFIG_DIR` — through [`super::start_config_dir`] and the in-place
/// start, which runs the #12077 `statusLine` migration. Red before #13351: the
/// equal homes returned the live dir, and the migration stripped its
/// `statusLine`. No env is written.
/// Test: itself.
#[serial_test::serial]
#[tokio::test]
async fn a_sandboxed_session_start_with_the_sandbox_home_leaves_the_live_config_byte_identical_13351()
 {
    use std::ffi::OsStr;
    let sandbox = tempfile::TempDir::new().expect("sandbox");
    let live = tempfile::TempDir::new().expect("live claude-config");
    let target = tempfile::TempDir::new().expect("tmp target dir");
    let seeded = "{\n  \"model\": \"opus\",\n  \"statusLine\": {\n    \"type\": \"command\",\n    \"command\": \"/Users/user/.cargo/bin/tm statusline\"\n  }\n}\n";
    let live_settings = live.path().join("settings.json");
    std::fs::write(&live_settings, seeded).expect("seed the live settings.json");
    let data = sandbox.path().join("data");
    let sandbox_home = sandbox.path().join("home");
    std::fs::create_dir_all(&sandbox_home).expect("mkdir home");
    // The client ran with HOME=<sandbox>/home, so the process home is the sandbox home.
    let home = crate::commands::launch_home::resolve_launch_home(
        Some(OsStr::new("1")),
        Some(data.as_os_str()),
        Some(sandbox_home.clone()),
    )
    .expect("a sandbox with a data override resolves")
    .expect("a sandbox home");
    let scope = trusty_mpm::core::launch_home::sandbox_scope_in(
        Some(OsStr::new("1")),
        Some(data.as_os_str()),
    );
    let ambient = Some(live.path().to_path_buf());
    let config_dir = super::start_config_dir(Some(&home), Some(&home), ambient, &scope)
        .expect("a resolved sandbox");
    assert_ne!(
        config_dir.as_deref(),
        Some(live.path()),
        "never the live dir"
    );

    let (bin, _log) = scripted_fake_tmux(target.path(), "has-session");
    let (_seen, url) = spawn_inplace_daemon(Vec::new()).await;
    run_inplace_in(&url, target.path(), &home, config_dir.as_deref(), bin)
        .await
        .expect("the fake tmux accepts the launch");

    assert_eq!(
        std::fs::read(&live_settings).expect("live settings.json"),
        seeded.as_bytes(),
        "the sandboxed start must leave the live settings.json byte-identical"
    );
}

/// #12048: with `install.toml` moving `config_dir`, `tm session start` deploys
/// the framework source under the root `tm launch` reads, never `$HOME`.
#[test]
fn session_start_deploys_under_the_config_dir_launch_reads_12048() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let home = tmp.path().join("home");
    let cfg = tmp.path().join("cfg");
    let tools = home.join(trusty_common::install_paths::TOOLS_DIR_NAME);
    std::fs::create_dir_all(&tools).expect("mkdir .trusty-tools");
    std::fs::create_dir_all(&cfg).expect("mkdir cfg");
    let install = format!("config_dir = {:?}\n", cfg.display().to_string());
    std::fs::write(tools.join("install.toml"), install).expect("write install.toml");

    let deploy = super::start_framework_paths(Some(&home)).expect("install.toml resolves");
    // The framework source `tm launch` / `tm connect` prepare from.
    let launch = trusty_mpm::core::paths::FrameworkPaths::for_managed_workspace_under(
        trusty_mpm::core::config_base::config_base_under(&home),
        tmp.path().join("ws"),
    );
    assert_eq!(deploy.root, launch.root, "deploy and launch roots differ");
    assert_eq!(deploy.agents, launch.agents);
    assert_eq!(deploy.skills, launch.skills);
    let framework = cfg.join(".trusty-mpm").join("framework");
    assert_eq!(deploy.agents, framework.join("agents"));
    assert_eq!(deploy.skills, framework.join("skills"));
    assert!(
        !deploy.root.starts_with(&home),
        "{:?} is under $HOME",
        deploy.root
    );
}

/// #12048 Fail-Open Check: a malformed `install.toml` refuses the session
/// start's framework layout with a typed error; a missing one still resolves.
#[test]
fn session_start_refuses_a_malformed_install_toml_12048() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let home = tmp.path().join("home");
    let tools = home.join(trusty_common::install_paths::TOOLS_DIR_NAME);
    std::fs::create_dir_all(&tools).expect("mkdir .trusty-tools");
    let missing = super::start_framework_paths(Some(&home)).expect("no install.toml resolves");
    assert_eq!(
        missing.root,
        home.join(trusty_common::install_paths::MPM_DIR_NAME)
    );
    std::fs::write(
        tools.join("install.toml"),
        "config_dir = \"/elsewhere\"\nbogus = 1\n",
    )
    .expect("write install.toml");
    let err = super::start_framework_paths(Some(&home)).expect_err("malformed refuses");
    assert!(err.to_string().contains("install.toml"), "{err}");
    assert!(
        !home
            .join(trusty_common::install_paths::MPM_DIR_NAME)
            .exists(),
        "nothing deployed"
    );
}

/// #12077: the sandbox step never fails a launch, so an error in `result`
/// comes from a later step and is never the old sandbox refusal.
fn assert_not_a_sandbox_refusal(result: &anyhow::Result<()>) {
    if let Err(err) = result {
        let text = format!("{err:#}");
        assert!(
            !text.contains("#8928") && !text.contains("settings.local.json"),
            "{text}"
        );
    }
}

/// #12077: a `tm connect` over a local override that turns the sandbox off is
/// not refused by the sandbox step, and the override is left as it was.
#[serial_test::serial]
#[tokio::test]
async fn a_connect_is_not_refused_over_a_local_override_12077() {
    let home = tempfile::TempDir::new().expect("tmp home");
    let target = tempfile::TempDir::new().expect("tmp target dir");
    std::fs::create_dir_all(target.path().join(".claude")).expect("mkdir");
    let local = target.path().join(".claude/settings.local.json");
    let planted = r#"{"sandbox":{"enabled":false}}"#;
    std::fs::write(&local, planted).expect("plant the override");
    let tmux_dir = tempfile::TempDir::new().expect("tmux dir");
    let (bin, _log) = scripted_fake_tmux(tmux_dir.path(), "has-session");
    let (_seen, url) = spawn_inplace_daemon(Vec::new()).await;
    let client = reqwest::Client::new();
    let result = trusty_mpm::core::tmux::with_tmux_binary(
        bin,
        crate::commands::launch::connect(
            &client,
            &url,
            Some(target.path().display().to_string()),
            Some(home.path()),
            crate::commands::launch_handoff::Handoff::Detach,
        ),
    )
    .await;
    assert_not_a_sandbox_refusal(&result);
    assert_eq!(std::fs::read_to_string(&local).expect("read"), planted);
    assert!(
        !target
            .path()
            .join(".trusty-mpm/sandbox-roles.json")
            .exists()
    );
}

/// #12077: an in-place `tm session start` is not refused by the sandbox step,
/// over a local override or with no config dir at all.
#[serial_test::serial]
#[tokio::test]
async fn an_in_place_start_is_not_refused_by_the_sandbox_12077() {
    let home = tempfile::TempDir::new().expect("tmp home");
    let target = tempfile::TempDir::new().expect("tmp target dir");
    std::fs::create_dir_all(target.path().join(".claude")).expect("mkdir");
    let local = target.path().join(".claude/settings.local.json");
    let planted = r#"{"sandbox":{"enabled":false}}"#;
    std::fs::write(&local, planted).expect("plant the override");
    let tmux_dir = tempfile::TempDir::new().expect("tmux dir");
    let (bin, _log) = scripted_fake_tmux(tmux_dir.path(), "has-session");
    let (_seen, url) = spawn_inplace_daemon(Vec::new()).await;
    let result = run_inplace(&url, target.path(), home.path(), bin.clone()).await;
    assert_not_a_sandbox_refusal(&result);
    let result = run_inplace_in(&url, target.path(), home.path(), None, bin).await;
    assert_not_a_sandbox_refusal(&result);
    assert_eq!(std::fs::read_to_string(&local).expect("read"), planted);
    assert!(
        !target
            .path()
            .join(".trusty-mpm/sandbox-roles.json")
            .exists()
    );
}

/// #12077: the in-place start carries an opted-in sandbox as ONE inline
/// `--settings` and assigns the switch; with no payload it carries neither.
#[test]
fn an_opted_in_session_start_spec_carries_the_sandbox_inline_12077() {
    let root = tempfile::TempDir::new().expect("tmp config root");
    let switch = (
        trusty_mpm::core::claude_sandbox::SANDBOX_OPT_IN_ENV.to_owned(),
        "1".to_owned(),
    );
    // #12077 AC5: a sandboxing payload names its unix-socket reach.
    let payload = serde_json::json!({ "sandbox": {
        "enabled": true,
        "network": { "allowAllUnixSockets": false, "allowUnixSockets": [] },
    } });
    let cwd = std::path::Path::new("/w");
    let prompt = probe_prompt("/p.txt");
    let spec = super::inplace_session_spec(cwd, root.path(), &prompt, None, Some(&payload))
        .expect("a PM spec builds");
    let values: Vec<&String> = spec
        .args
        .windows(2)
        .filter(|w| w[0] == "--settings")
        .map(|w| &w[1])
        .collect();
    assert_eq!(values.len(), 1, "one --settings: {:?}", spec.args);
    let inline: serde_json::Value = serde_json::from_str(values[0]).expect("inline JSON");
    assert_eq!(inline, payload);
    assert!(spec.env_set.contains(&switch), "{:?}", spec.env_set);

    let plain =
        super::inplace_session_spec(cwd, root.path(), &prompt, None, None).expect("a PM spec");
    assert!(
        !plain.args.iter().any(|a| a == "--settings"),
        "{:?}",
        plain.args
    );
    assert!(!plain.env_set.contains(&switch));
}

/// #12077 (a)/(b): `tm launch` and `tm connect` get a sandbox payload only
/// when opted in, and neither choice writes a sandbox key into the workspace's
/// settings files, `~/.claude/settings.json` or the tm-owned config dir.
/// #12077 part 4c: the Architect arm probes `claude --version`, so it rewrites
/// `PATH` and lives in `env_serial`:
/// `an_architect_launch_carries_the_sandbox_only_when_opted_in_12077`.
#[test]
fn launch_files_carry_the_sandbox_only_when_opted_in_12077() {
    use crate::commands::launch_home::launch_files_with;
    use trusty_mpm::core::session_profile::SessionProfile;
    let home = crate::test_support::hermetic_temp_dir();
    let workspace = crate::test_support::hermetic_temp_dir();
    let config = home.path().join("cfg");
    let profile = SessionProfile::Pm;
    let off = launch_files_with(
        workspace.path(),
        Some(&config),
        Some(home.path()),
        profile,
        false,
        None,
    )
    .expect("default launch files");
    assert_eq!(off.sandbox, None, "{profile:?}: default is off");
    let on = launch_files_with(
        workspace.path(),
        Some(&config),
        Some(home.path()),
        profile,
        true,
        Some("1"), // #12077 AC3: on the workspace tmux server.
    )
    .expect("opted-in launch files");
    let enabled = on
        .sandbox
        .as_ref()
        .and_then(|v| v.pointer("/sandbox/enabled"))
        .cloned();
    assert_eq!(enabled, Some(serde_json::json!(true)), "{profile:?}");
    for file in [
        workspace.path().join(".claude/settings.json"),
        workspace.path().join(".claude/settings.local.json"),
        home.path().join(".claude/settings.json"),
        config.join("settings.json"),
    ] {
        let Ok(raw) = std::fs::read_to_string(&file) else {
            continue;
        };
        assert!(!raw.contains("\"sandbox\""), "{}: {raw}", file.display());
    }
    assert!(
        !workspace
            .path()
            .join(".trusty-mpm/sandbox-roles.json")
            .exists()
    );
}

/// #12077 (criterion 4): an in-place start that is not opted in unsets the
/// switch, so a stale `TM_CLAUDE_SANDBOX=1` in the tmux server cannot turn
/// the session's relaunch or divert worker on.
#[test]
fn an_off_session_start_spec_unsets_a_stale_switch_12077() {
    let root = tempfile::TempDir::new().expect("tmp config root");
    let switch = trusty_mpm::core::claude_sandbox::SANDBOX_OPT_IN_ENV.to_owned();
    let spec = super::inplace_session_spec(
        std::path::Path::new("/w"),
        root.path(),
        &probe_prompt("/p.txt"),
        None,
        None,
    )
    .expect("a PM spec builds");
    assert!(spec.env_unset.contains(&switch), "{:?}", spec.env_unset);
    assert!(
        spec.env_set.iter().all(|(k, _)| k != &switch),
        "{:?}",
        spec.env_set
    );
}

/// #12077 Fail-Open Check: `tm session start`, `tm launch`, `tm connect` and
/// the Architect launch share this step; with the switch on and no home it
/// refuses with an error naming the switch, and with the switch off it does
/// not.
#[test]
fn a_cli_launch_refuses_an_opt_in_with_no_home_12077() {
    use crate::commands::launch_home::launch_sandbox_with;
    use trusty_mpm::core::session_profile::SessionProfile;
    let workspace = crate::test_support::hermetic_temp_dir();
    for profile in [SessionProfile::Pm, SessionProfile::Architect] {
        let err = launch_sandbox_with(workspace.path(), None, profile, true, Some("1"))
            .expect_err("an opt-in with no home is refused");
        assert!(err.to_string().contains("TM_CLAUDE_SANDBOX"), "{err}");
        let off =
            launch_sandbox_with(workspace.path(), None, profile, false, None).expect("default");
        assert_eq!(off, None);
    }
    assert!(
        !workspace.path().join(".claude").exists(),
        "nothing written"
    );
}

/// #12077 AC3: `tm session start`, `tm launch` and `tm connect` refuse an
/// opted-in PM without `TM_WORKSPACE_TMUX=1`, naming the workspace tmux
/// server; the Architect, which is unsandboxed, is not refused for it.
#[test]
fn a_cli_launch_refuses_an_opt_in_off_the_workspace_server_12077() {
    use crate::commands::launch_home::launch_sandbox_with;
    use trusty_mpm::core::session_profile::SessionProfile;
    let workspace = crate::test_support::hermetic_temp_dir();
    let home = crate::test_support::hermetic_temp_dir();
    let server = trusty_mpm::session_manager::launch_server::server_name_for(workspace.path());
    for tmux in [None, Some("0")] {
        let err = launch_sandbox_with(
            workspace.path(),
            Some(home.path()),
            SessionProfile::Pm,
            true,
            tmux,
        )
        .expect_err("an opt-in off the workspace server is refused");
        let text = err.to_string();
        assert!(text.contains("TM_WORKSPACE_TMUX"), "{text}");
        assert!(text.contains(&server), "{text}");
    }
    let architect = SessionProfile::Architect;
    launch_sandbox_with(workspace.path(), Some(home.path()), architect, true, None)
        .expect("the unsandboxed Architect is not refused for the tmux server");
    assert!(
        !workspace.path().join(".claude").exists(),
        "nothing written"
    );
}
