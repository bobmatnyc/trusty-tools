//! Tests for `tm dbatg`: parsing, the daemon-down fallback and its
//! own-store rule, and the prototype's stdout.

use std::path::{Path, PathBuf};

use clap::Parser;
use serde_json::Value;
use trusty_architect::ledger::init_store;

use super::{Ctx, Outcome, execute, fallback_registry, stderr_text};
use crate::cli::{Cli, Command, DbatgArgs, DbatgVerb};

/// A project with store `pm-a` (code `th`) and goal `th-G01`.
fn project() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonical");
    init_store(
        &root.join("codes.json"),
        &root,
        "pm-a",
        "th",
        "2026-10-21T09:00Z",
        &|_| true,
    )
    .expect("init");
    (dir, root)
}

/// `tm dbatg <argv>` through the whole `tm` CLI: proves the wiring.
///
/// Parses on an 8 MiB thread, the stack the real `tm` main thread parses on;
/// the whole clap tree overflows a 2 MiB test thread in a debug build (see
/// run 44709752864).
fn tm_args(argv: &[&str]) -> DbatgArgs {
    let full: Vec<String> = ["tm", "dbatg"]
        .iter()
        .chain(argv)
        .map(|s| (*s).to_owned())
        .collect();
    let parsed = std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(move || Cli::try_parse_from(full).expect("parse").command)
        .expect("spawn")
        .join()
        .expect("join");
    match parsed {
        Some(Command::Dbatg(a)) => a,
        other => panic!("not dbatg: {other:?}"),
    }
}

/// `tm dbatg` alone, for the parser the fallback tests use.
#[derive(Parser)]
struct DbatgOnly {
    #[command(flatten)]
    args: DbatgArgs,
}

/// `argv` parsed as `tm dbatg` arguments.
///
/// See run 44709752864: building the whole `tm` clap tree takes ~2 MiB of
/// stack in a debug build, which overflowed the 2 MiB test thread; this
/// parses only the `dbatg` subtree.
fn args(argv: &[&str]) -> DbatgArgs {
    let full: Vec<&str> = ["dbatg"].iter().chain(argv).copied().collect();
    DbatgOnly::try_parse_from(full).expect("parse").args
}

/// Runs `argv` with no daemon at the socket, as session `own`, with the
/// daemon's code registry at `root/codes.json`.
async fn offline(root: &Path, own: Option<&str>, argv: &[&str], stdin: &str) -> Outcome {
    offline_with(root, own, Some(root.join("codes.json")), argv, stdin).await
}

/// [`offline`] with an explicit fallback registry.
async fn offline_with(
    root: &Path,
    own: Option<&str>,
    registry: Option<PathBuf>,
    argv: &[&str],
    stdin: &str,
) -> Outcome {
    let mut input = stdin.as_bytes();
    let ctx = Ctx {
        socket: root.join("no-daemon.sock"),
        cwd: root.to_path_buf(),
        own_session: own.map(str::to_owned),
        registry,
        stdin: &mut input,
    };
    execute(args(argv), ctx).await
}

fn state(root: &Path) -> Value {
    let text =
        std::fs::read_to_string(root.join(".trusty-mpm/dbatg/pm-a/state.json")).expect("state");
    serde_json::from_str(&text).expect("json")
}

#[test]
fn cli_parses_every_dbatg_verb() {
    let cases: [&[&str]; 7] = [
        &["init", "--code", "th"],
        &["add", "T", "--title", "t", "--goal", "th-G01"],
        &["update", "th-T01", "--status", "running", "--rank", "2"],
        &["close", "th-T01", "--outcome", "merged"],
        &["--session", "pm-a", "batch", "--file", "ops.json"],
        &["prune", "--dry-run", "--answered-hours", "48"],
        &["show", "--brief"],
    ];
    for argv in cases {
        let a = tm_args(argv);
        let ok = matches!(
            a.verb,
            DbatgVerb::Init { .. }
                | DbatgVerb::Add { .. }
                | DbatgVerb::Update { .. }
                | DbatgVerb::Close { .. }
                | DbatgVerb::Batch { .. }
                | DbatgVerb::Prune { .. }
                | DbatgVerb::Show { .. }
        );
        assert!(ok, "{argv:?}");
    }
}

/// The amendment: with no daemon, `add` writes once, in-process, and prints
/// the prototype's stdout; each verb keeps its exit code.
#[tokio::test]
async fn dbatg_cli_falls_back_in_process_when_the_daemon_is_down() {
    let (_dir, root) = project();
    let own = Some("pm-a");
    let out = offline(&root, own, &["add", "G", "--title", "lorem"], "").await;
    assert_eq!((out.stdout.as_str(), out.error), ("th-G01\n", None));
    let out = offline(
        &root,
        own,
        &[
            "add", "D", "--title", "q", "--goal", "th-G01", "--opts", "a*,b",
        ],
        "",
    )
    .await;
    assert_eq!(out.stdout, "th-D01\n");
    assert_eq!(
        state(&root)["items"][0]["opts"],
        serde_json::json!([{"l": "a", "rec": true}, {"l": "b", "rec": false}])
    );
    let out = offline(&root, own, &["batch"], r#"[{"op":"update","id":"th-D01","answer":"a"},{"op":"close","id":"th-D01","outcome":"done"}]"#).await;
    assert_eq!(out.stdout, "th-D01, th-D01\n");
    let out = offline(&root, own, &["prune"], "").await;
    // #12622: prune names its reason; the byte size is left unpinned.
    let p = &out.stdout;
    assert!(
        p.starts_with("nothing to prune: 0 open items and tasks; largest: th-G01 (")
            && p.ends_with(" B); close <id> to free space\n"),
        "{p:?}"
    );
    let out = offline(&root, own, &["show", "--brief"], "").await;
    assert_eq!(out.stdout, "TOP th-G01 lorem\n");
    let out = offline(
        &root,
        own,
        &["add", "T", "--title", "t", "--goal", "th-G09"],
        "",
    )
    .await;
    assert_eq!((out.stdout.as_str(), out.error.map(|e| e.0)), ("", Some(2)));
    let out = offline(&root, own, &["batch"], "not json").await;
    assert_eq!(out.error.map(|e| e.0), Some(2));
    assert_eq!(state(&root)["v"], 3);
}

/// The fallback writes only the caller's own store: another session's name
/// is refused with exit 2 (LDG-3.6, #9758) and nothing written, while a read
/// still answers.
#[tokio::test]
async fn dbatg_cli_fallback_refuses_another_sessions_store() {
    let (_dir, root) = project();
    let before = state(&root);
    let out = offline(
        &root,
        Some("pm-b"),
        &["--session", "pm-a", "add", "G", "--title", "x"],
        "",
    )
    .await;
    let (code, msg) = out.error.expect("refused");
    assert_eq!(code, 2, "{msg}");
    assert!(msg.contains("own store"), "{msg}");
    assert_eq!(state(&root), before);
    let out = offline(
        &root,
        Some("pm-b"),
        &["--session", "pm-a", "show", "--brief"],
        "",
    )
    .await;
    assert_eq!(out.stdout, "no open items\n");
    let out = offline(&root, None, &["add", "G", "--title", "x"], "").await;
    assert_eq!(out.error.map(|e| e.0), Some(2), "no session is refused");
}

/// Fail-open check (#9758): a process whose own session is unknown cannot
/// prove `--session` names its own store, so the write is refused (exit 2,
/// nothing written) and reports no success; a read still answers.
#[tokio::test]
async fn dbatg_cli_fallback_refuses_a_write_when_its_own_session_is_unknown() {
    let (_dir, root) = project();
    let before = std::fs::read(root.join(".trusty-mpm/dbatg/pm-a/state.json")).expect("state");
    let argv = ["--session", "pm-a", "add", "G", "--title", "x"];
    let out = offline(&root, None, &argv, "").await;
    assert_eq!(out.stdout, "", "a refused write printed an id");
    let (code, msg) = out
        .error
        .expect("an unprovable store was written in-process");
    assert_eq!(code, 2, "{msg}");
    assert!(msg.contains("own store"), "{msg}");
    let after = std::fs::read(root.join(".trusty-mpm/dbatg/pm-a/state.json")).expect("state");
    assert_eq!(after, before);
    assert!(!root.join(".trusty-mpm/dbatg/pm-a/outbox.jsonl").exists());
    let out = offline(&root, None, &["--session", "pm-a", "show", "--brief"], "").await;
    assert_eq!(out.stdout, "no open items\n");
}

/// Fail-open check (#9758): an in-process `init` registers its code only in
/// the daemon's registry. With that registry unknown it exits 3 and creates
/// neither the store nor a registry; with it known, it writes there.
#[tokio::test]
async fn dbatg_cli_fallback_init_writes_only_the_daemons_registry() {
    let (_dir, root) = project();
    let init = ["--session", "pm-c", "init", "--code", "tc"];
    let out = offline_with(&root, Some("pm-c"), None, &init, "").await;
    let (code, msg) = out.error.expect("init fell back to an unknown registry");
    assert_eq!((code, out.stdout.as_str()), (3, ""), "{msg}");
    assert!(msg.contains("code registry"), "{msg}");
    assert!(!root.join(".trusty-mpm/dbatg/pm-c").exists());
    let daemons = root.join("daemon-data").join("codes.json");
    let out = offline_with(&root, Some("pm-c"), Some(daemons.clone()), &init, "").await;
    assert_eq!((out.stdout.as_str(), out.error), ("initialised tc\n", None));
    let registry = std::fs::read_to_string(&daemons).expect("registry");
    assert!(registry.contains("\"tc\""), "{registry}");
    assert!(root.join(".trusty-mpm/dbatg/pm-c/state.json").exists());
}

/// #12622 criterion C: past the 8 KB bar `show` (plain, `--brief`, and on
/// another session's store) prints the size line on stderr and stdout
/// unchanged; under the bar stderr is empty.
#[tokio::test]
async fn dbatg_cli_show_warns_on_stderr_past_the_size_bar_only() {
    let (_dir, root) = project();
    let path = root.join(".trusty-mpm/dbatg/pm-a/state.json");
    let body = std::fs::read_to_string(&path)
        .expect("state")
        .trim_end()
        .to_owned();
    let line = "dbatg: SIZE: state.json 9000 B over the 8192 B bar; run prune\n";
    let cases: [(Option<&str>, &[&str]); 3] = [
        (Some("pm-a"), &["show"]),
        (Some("pm-a"), &["show", "--brief"]),
        (Some("pm-b"), &["--session", "pm-a", "show", "--brief"]),
    ];
    for (own, argv) in cases {
        std::fs::write(&path, &body).expect("reset");
        let under = offline(&root, own, argv, "").await;
        assert_eq!(under.error, None, "{argv:?}");
        assert_eq!(stderr_text(&under), "", "{argv:?}: warned under the bar");
        // Trailing spaces pad the store to 9000 B; JSON ignores them.
        std::fs::write(&path, format!("{body:<9000}")).expect("pad");
        let over = offline(&root, own, argv, "").await;
        assert_eq!(over.error, None, "{argv:?}");
        assert_eq!(over.stdout, under.stdout, "{argv:?}: stdout changed");
        assert_eq!(stderr_text(&over), line, "{argv:?}");
    }
}

/// A batch that brings an empty store near the 16 KB bar, and one that store
/// then refuses.
fn size_bar_ops() -> (Value, Value) {
    let mut ops = vec![serde_json::json!({"op": "add", "kind": "G", "title": "g"})];
    ops.extend((0..60).map(|i| {
        serde_json::json!({"op": "add", "kind": "D", "goal": "th-G01",
            "title": format!("open {i:02} {}", "t".repeat(100))})
    }));
    let seed = Value::Array(ops.clone());
    (seed, Value::Array(ops.split_off(41)))
}

/// #12622: the `close` command a size-bar refusal gives parses as
/// `tm dbatg` arguments once its placeholders are filled, so a required flag
/// it leaves out fails here; run as given, it closes the record.
#[tokio::test]
async fn dbatg_size_refusal_close_command_parses_and_runs() {
    let (_dir, root) = project();
    let own = Some("pm-a");
    let (seed, write) = size_bar_ops();
    let out = offline(&root, own, &["batch"], &seed.to_string()).await;
    assert_eq!(out.error, None);
    let out = offline(&root, own, &["batch"], &write.to_string()).await;
    let (_, msg) = out.error.expect("refused");
    let command = msg
        .split_once("run ")
        .and_then(|(_, rest)| rest.split_once(" on each"))
        .map(|(command, _)| command)
        .expect("a command in the refusal");
    let argv: Vec<&str> = command
        .split(' ')
        .map(|word| match word {
            "<id>" => "th-D01",
            "<text>" => "merged",
            _ => word,
        })
        .collect();
    let full: Vec<&str> = ["dbatg"].iter().chain(&argv).copied().collect();
    let verb = match DbatgOnly::try_parse_from(full) {
        Ok(only) => only.args.verb,
        Err(e) => panic!("{command:?} does not parse: {e}"),
    };
    assert!(matches!(verb, DbatgVerb::Close { .. }), "{command:?}");
    let out = offline(&root, own, &argv, "").await;
    assert_eq!((out.stdout.as_str(), out.error), ("th-D01\n", None));
}

/// #12622 criterion 3: the CLI (daemon up and down) and the MCP tool give the
/// same size-bar refusal, which names records of the store and leaves
/// `state.json` as it was.
#[tokio::test(flavor = "multi_thread")]
async fn dbatg_cli_and_mcp_give_the_same_size_refusal() {
    let (_dir, root) = project();
    let own = Some("pm-a");
    let (seed, write) = size_bar_ops();
    let out = offline(&root, own, &["batch"], &seed.to_string()).await;
    assert_eq!(out.error, None);
    let path = root.join(".trusty-mpm/dbatg/pm-a/state.json");
    let before = std::fs::read(&path).expect("state");

    let stdin = write.to_string();
    let (code, msg) = offline(&root, own, &["batch"], &stdin)
        .await
        .error
        .expect("refused");
    assert_eq!(code, 2, "{msg}");
    assert!(
        msg.contains("<text> on each, then repeat this write: th-D01 open ("),
        "{msg}"
    );
    let params = serde_json::json!({"op": "batch", "request_id": "r1", "ops": write,
        "store": {"project": root, "session": "pm-a"}});
    let mcp = trusty_mpm::mcp::dbatg_dispatch::try_dispatch("dbatg", &params)
        .await
        .expect("routed")
        .expect_err("refused");
    assert_eq!(mcp, format!("dbatg: {msg} (exit 2)"));
    let (socket, _stop) = daemon(&root).await;
    let mut input = stdin.as_bytes();
    let ctx = Ctx {
        socket,
        cwd: root.clone(),
        own_session: own.map(str::to_owned),
        registry: None,
        stdin: &mut input,
    };
    let up = execute(args(&["batch"]), ctx).await.error;
    assert_eq!(up, Some((2, msg)));
    assert_eq!(std::fs::read(&path).expect("state"), before);
}

/// The fallback registry is this process's only for its own default socket.
#[test]
fn dbatg_cli_fallback_registry_is_the_daemons_or_none() {
    let sock = PathBuf::from("/d/trusty-mpm/trusty-mpm.sock");
    let reg = PathBuf::from("/d/trusty-mpm/dbatg/codes.json");
    let pinned = PathBuf::from("/sandbox/data/trusty-mpm/trusty-mpm.sock");
    let cases = [
        (
            &sock,
            Some(sock.clone()),
            Some(reg.clone()),
            Some(reg.clone()),
        ),
        (&pinned, Some(sock.clone()), Some(reg.clone()), None),
        (&sock, None, Some(reg.clone()), None),
        (&sock, Some(sock.clone()), None, None),
    ];
    for (socket, default, registry, want) in cases {
        assert_eq!(
            fallback_registry(socket, default.clone(), registry.clone()),
            want,
            "{socket:?} {default:?} {registry:?}"
        );
    }
}

/// Runs `argv` against the daemon at `socket`, as session `own`.
async fn online(root: &Path, socket: PathBuf, own: Option<&str>, argv: &[&str]) -> Outcome {
    let mut input: &[u8] = b"";
    let ctx = Ctx {
        socket,
        cwd: root.to_path_buf(),
        own_session: own.map(str::to_owned),
        registry: Some(root.join("codes.json")),
        stdin: &mut input,
    };
    execute(args(argv), ctx).await
}

/// A real daemon serving its socket under `root`; dropping the sender stops it.
async fn daemon(root: &Path) -> (PathBuf, tokio::sync::oneshot::Sender<()>) {
    use std::sync::Arc;
    use trusty_mpm::core::paths::FrameworkPaths;
    use trusty_mpm::daemon::state::DaemonState;
    let state = Arc::new(DaemonState::with_paths(&FrameworkPaths::under(
        root.join("fw"),
    )));
    let socket = root.join("sock").join("trusty-mpm.sock");
    let bound = trusty_mpm::daemon::socket::bind(&socket)
        .await
        .expect("bind");
    let (stop, shutdown) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(trusty_mpm::daemon::socket::serve_until_shutdown(
        bound,
        state,
        async {
            let _ = shutdown.await;
        },
    ));
    for _ in 0..200 {
        let wait = std::time::Duration::from_millis(50);
        if trusty_common::uds::socket_is_serving(&socket, wait).await {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    (socket, stop)
}

/// LDG-3.6 check (#9758): a PM writing another session's store is refused
/// with the daemon up, before anything is sent, with the same exit code and
/// message as with the daemon down; its own store still writes.
#[tokio::test]
async fn a_pm_writing_another_sessions_store_is_refused_cli_daemon_up() {
    let (_dir, root) = project();
    let path = root.join(".trusty-mpm/dbatg/pm-a/state.json");
    let before = std::fs::read(&path).expect("state");
    let (socket, _stop) = daemon(&root).await;
    let argv = ["--session", "pm-a", "add", "G", "--title", "x"];
    let up = online(&root, socket.clone(), Some("pm-b"), &argv).await;
    assert_eq!(up.stdout, "", "a refused write printed an id");
    let (code, msg) = up.error.expect("the daemon wrote another session's store");
    assert_eq!(code, 2, "{msg}");
    assert!(msg.contains("own store"), "{msg}");
    let down = offline(&root, Some("pm-b"), &argv, "").await;
    assert_eq!(down.error, Some((code, msg)), "daemon down answers alike");
    let unknown = online(&root, socket.clone(), None, &argv).await;
    assert_eq!(unknown.error.map(|e| e.0), Some(2), "unknown own session");
    assert_eq!(std::fs::read(&path).expect("state"), before);
    let own = online(&root, socket, Some("pm-a"), &["add", "G", "--title", "y"]).await;
    assert_eq!((own.stdout.as_str(), own.error), ("th-G01\n", None));
}

/// #9758: a daemon older than `tm dbatg` answers method-not-found with no
/// `data.exit`. The CLI exits 3 (not 2, "refused input") with one line that
/// names `tm restart` and the request id, and no method list.
#[tokio::test]
async fn dbatg_cli_reports_a_daemon_predating_dbatg_as_exit_3() {
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use trusty_common::uds::server::RpcError;
    let (_dir, root) = project();
    // The client dials only a 0600 socket in a 0700 directory.
    let dir = root.join("old");
    std::fs::create_dir(&dir).expect("socket dir");
    std::fs::set_permissions(&dir, PermissionsExt::from_mode(0o700)).expect("chmod dir");
    let socket = dir.join("trusty-mpm.sock");
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
    std::fs::set_permissions(&socket, PermissionsExt::from_mode(0o600)).expect("chmod sock");
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (read, mut write) = stream.into_split();
            let mut line = String::new();
            let _ = BufReader::new(read).read_line(&mut line).await;
            let err = RpcError::method_not_found("mpm.dbatg.batch", &["mpm.ping", "mpm.status"]);
            let frame = serde_json::json!({"jsonrpc": "2.0", "id": 1, "error": err});
            let _ = write.write_all(format!("{frame}\n").as_bytes()).await;
        }
    });
    let argv = ["--request-id", "r-old", "add", "G", "--title", "x"];
    let out = online(&root, socket, Some("pm-a"), &argv).await;
    let (code, msg) = out.error.expect("an old daemon answered success");
    assert_eq!(code, 3, "{msg}");
    assert!(msg.contains("tm restart"), "{msg}");
    assert!(msg.contains("r-old"), "{msg}");
    assert!(!msg.contains("mpm.ping") && !msg.contains('\n'), "{msg}");
}

/// A daemon from before #12622 at a 0600 socket under `root/old-show`: it
/// answers every call with `reply` and nothing else.
fn text_only_daemon(root: &Path, reply: Value) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    // The client dials only a 0600 socket in a 0700 directory.
    let dir = root.join("old-show");
    std::fs::create_dir(&dir).expect("socket dir");
    std::fs::set_permissions(&dir, PermissionsExt::from_mode(0o700)).expect("chmod dir");
    let socket = dir.join("trusty-mpm.sock");
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
    std::fs::set_permissions(&socket, PermissionsExt::from_mode(0o600)).expect("chmod sock");
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (read, mut write) = stream.into_split();
            let mut line = String::new();
            let _ = BufReader::new(read).read_line(&mut line).await;
            let frame = serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": reply});
            let _ = write.write_all(format!("{frame}\n").as_bytes()).await;
        }
    });
    socket
}

/// #12622: the daemon's `show` reply carries only `text`, from an old daemon
/// and a new one alike; the CLI reads it and computes the size warning
/// itself, so stderr carries the size line past the 8 KB bar either way.
#[tokio::test(flavor = "multi_thread")]
async fn dbatg_cli_show_warns_from_a_text_only_daemon_reply() {
    let (_dir, root) = project();
    let path = root.join(".trusty-mpm/dbatg/pm-a/state.json");
    let body = std::fs::read_to_string(&path).expect("state");
    // Trailing spaces pad the store to 9000 B; JSON ignores them.
    std::fs::write(&path, format!("{:<9000}", body.trim_end())).expect("pad");
    let line = "dbatg: SIZE: state.json 9000 B over the 8192 B bar; run prune\n";
    let old = text_only_daemon(&root, serde_json::json!({"text": "TOP old"}));
    let out = online(&root, old, Some("pm-a"), &["show", "--brief"]).await;
    assert_eq!(out.error, None);
    assert_eq!(out.stdout, "TOP old\n");
    assert_eq!(stderr_text(&out), line, "old daemon");
    let (new, _stop) = daemon(&root).await;
    let out = online(&root, new, Some("pm-a"), &["show", "--brief"]).await;
    assert_eq!(out.error, None);
    let down = offline(&root, Some("pm-a"), &["show", "--brief"], "").await;
    assert_eq!(
        out.stdout, down.stdout,
        "the daemon's text is the in-process text"
    );
    assert_eq!(stderr_text(&out), line, "new daemon");
}

/// See run 44709752864: the fallback tests' parse and the in-process write
/// fit a 512 KiB stack, a quarter of the CI test thread.
#[test]
fn dbatg_cli_fallback_fits_a_small_test_stack() {
    let (_dir, root) = project();
    let out = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            rt.block_on(offline(
                &root,
                Some("pm-a"),
                &["add", "G", "--title", "x"],
                "",
            ))
        })
        .expect("spawn")
        .join()
        .expect("join");
    assert_eq!((out.stdout.as_str(), out.error), ("th-G01\n", None));
}
