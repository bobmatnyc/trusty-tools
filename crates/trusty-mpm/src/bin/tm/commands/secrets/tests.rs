//! Tests for `tm secrets` against an in-process trusty-secrets server (#7521).
//!
//! No test touches the OS Keychain, the real clipboard, or `~/.trusty-tools`:
//! the server serves a socket in a `TempDir` over two `MemoryBackend`s,
//! `keychain` and `spare` (the `copy` destination), its index and machine
//! config sit in the same `TempDir`, the machine config selects `keychain`
//! on every OS, every value source is a fixed string, and the client's spawn
//! program is a path that does not exist, so no real `trusty-secrets` runs.
//! Every run captures stdout, the error's `Display` and `Debug`, and TRACE
//! tracing, and [`Outcome::assert_no_value`] checks all four.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::Parser;
use tempfile::TempDir;
use tokio::sync::oneshot;
use trusty_secrets::server::{
    BackendFactory, OnDemandSecrets, ServerSettings, serve_with_agent_callers,
    serve_without_agent_callers,
};
use trusty_secrets::store::{ControlItem, MemoryBackend, SecretBackend};
use trusty_secrets::{BackendId, SecretKey, SecretsError, VaultName};

use super::*;
use crate::cli::{Cli, Command};

/// A value of 16 characters or more: only [`HEAD`] and [`END`] may ever be
/// printed (#10394).
const VALUE: &str = "sk-live-TAIL-7521-c0ffee";
/// The first 4 characters of [`VALUE`].
const HEAD: &str = "sk-l";
/// The last 5 characters of [`VALUE`].
const END: &str = "0ffee";
/// Everything between [`HEAD`] and [`END`]; no output may carry it.
const MIDDLE: &str = "ive-TAIL-7521-c";
/// A value of under 10 characters: no character of it may be printed.
const SHORT: &str = "Q7xZ-9wK";
/// The project vault of the fixture's `git@github.com:Acme/Web.git`.
const PROJECT_VAULT: &str = "trusty/acme/web";
/// The owner vault of the same remote.
const OWNER_VAULT: &str = "trusty/acme";
/// The harness machine config: selects the memory `keychain` on every OS.
const PINNED_MACHINE_CONFIG: &str = "secrets:\n  default_backend: keychain\n";

/// A value source that returns one fixed text.
struct Fixed(&'static str);

impl ValueSource for Fixed {
    fn read(&self) -> anyhow::Result<String> {
        Ok(self.0.to_owned())
    }
}

/// A served socket over two memory backends, in a temp dir.
struct Harness {
    tmp: TempDir,
    repo: PathBuf,
    keychain: Arc<MemoryBackend>,
    /// #7521: the second backend, `spare`, for `copy`.
    spare: Arc<MemoryBackend>,
    client: OnDemandSecrets,
    _shutdown: oneshot::Sender<()>,
}

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} failed");
}

/// A client whose spawn fallback can never start a real server.
fn client_at(tmp: &Path, socket: &Path) -> OnDemandSecrets {
    OnDemandSecrets::at(socket).with_program(tmp.join("no-such-trusty-secrets"))
}

/// A `keychain` double whose `set` sleeps before storing.
///
/// Why: #7524 P2-M1 — stands in for a vendor CLI write that outlasts the
/// client's old 30 s wait; this crate builds trusty-secrets without
/// `cli-backends`, so it has no `op` backend to slow down.
#[derive(Debug)]
struct SlowSet {
    inner: Arc<MemoryBackend>,
    delay: Duration,
}

impl SecretBackend for SlowSet {
    fn id(&self) -> BackendId {
        self.inner.id()
    }
    fn capabilities(&self) -> trusty_secrets::store::Capabilities {
        self.inner.capabilities()
    }
    fn get(
        &self,
        vault: &VaultName,
        key: &SecretKey,
    ) -> Result<Option<trusty_secrets::SecretValue>, SecretsError> {
        self.inner.get(vault, key)
    }
    fn set(
        &self,
        vault: &VaultName,
        key: &SecretKey,
        value: &trusty_secrets::SecretValue,
    ) -> Result<(), SecretsError> {
        std::thread::sleep(self.delay);
        self.inner.set(vault, key, value)
    }
    fn delete(&self, vault: &VaultName, key: &SecretKey) -> Result<bool, SecretsError> {
        self.inner.delete(vault, key)
    }
}

async fn harness() -> Harness {
    harness_slowed(Duration::ZERO).await
}

/// [`harness`], with every `keychain` write taking `set_delay` first.
async fn harness_slowed(set_delay: Duration) -> Harness {
    harness_with(set_delay, false).await
}

/// [`harness`] whose server judges every caller an agent (#10459).
async fn harness_agent() -> Harness {
    harness_with(Duration::ZERO, true).await
}

/// The harness; `agent` picks the server that judges every caller an agent.
async fn harness_with(set_delay: Duration, agent: bool) -> Harness {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).expect("mkdir repo");
    git(&repo, &["init", "-q"]);
    git(
        &repo,
        &["remote", "add", "origin", "git@github.com:Acme/Web.git"],
    );
    let settings = ServerSettings::new(
        tmp.path().join("run").join("s.sock"),
        tmp.path().join("index"),
        tmp.path().join("machine.yaml"),
        Duration::from_secs(60),
    );
    // #7521: with no machine config the server picks the build's default
    // backend — `keychain` on macOS, `file` elsewhere (#9326) — and this
    // factory serves no `file`. Pin `keychain`, the memory backend, so every
    // OS selects it.
    std::fs::write(&settings.machine_config, PINNED_MACHINE_CONFIG).expect("write machine.yaml");
    let pinned = trusty_secrets::store::config::load_machine_at(&settings.machine_config)
        .expect("load machine.yaml")
        .and_then(|m| m.default_backend);
    assert_eq!(
        pinned,
        Some(BackendId::keychain()),
        "the harness must pin the memory `keychain` backend on every OS"
    );
    let keychain = Arc::new(MemoryBackend::new());
    let spare = Arc::new(MemoryBackend::new());
    let (kc, sp) = (Arc::clone(&keychain), Arc::clone(&spare));
    let backends: BackendFactory = Arc::new(move |id: &BackendId| {
        let backend: Arc<dyn SecretBackend> = match id.as_str() {
            BackendId::KEYCHAIN if !set_delay.is_zero() => Arc::new(SlowSet {
                inner: Arc::clone(&kc),
                delay: set_delay,
            }),
            BackendId::KEYCHAIN => Arc::clone(&kc) as Arc<dyn SecretBackend>,
            "spare" => Arc::clone(&sp) as Arc<dyn SecretBackend>,
            _ => {
                return Err(SecretsError::UnknownBackend {
                    backend: id.to_string(),
                });
            }
        };
        Ok(backend)
    });
    let (tx, rx) = oneshot::channel::<()>();
    let socket = settings.socket.clone();
    // #10386: judge callers as people so this suite runs the same in CI and
    // in an agent session; #10459: or all as agents, for the agent arm.
    let shutdown = async move {
        let _ = rx.await;
    };
    if agent {
        tokio::spawn(serve_with_agent_callers(settings, backends, shutdown));
    } else {
        tokio::spawn(serve_without_agent_callers(settings, backends, shutdown));
    }
    let started = Instant::now();
    while !trusty_common::uds::socket_is_serving(&socket, Duration::from_millis(200)).await {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "socket never served"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let client = client_at(tmp.path(), &socket);
    Harness {
        tmp,
        repo,
        keychain,
        spare,
        client,
        _shutdown: tx,
    }
}

/// Collects every tracing line written while a verb runs.
#[derive(Clone, Default)]
struct LogSink(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log sink").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What one verb produced: stdout, the error (`{:#}` and `{:?}`), logs,
/// and the process exit status `run` would end with (#14103).
struct Outcome {
    out: String,
    err: Option<String>,
    logs: String,
    exit: i32,
}

impl Outcome {
    /// No text carries [`MIDDLE`] or any of [`SHORT`].
    fn assert_no_value(&self) {
        let err = self.err.as_deref().unwrap_or("");
        for (what, text) in [("stdout", &*self.out), ("error", err), ("logs", &self.logs)] {
            assert!(!text.contains(MIDDLE), "{what} carries the value: {text}");
            assert!(
                !text.contains(&SHORT[..4]),
                "{what} carries the short value: {text}"
            );
        }
    }

    fn err(&self) -> &str {
        self.err.as_deref().expect("the verb failed")
    }
}

/// Parse `tm secrets <args>` and run it in `project` against `client`.
async fn run_in(
    client: &OnDemandSecrets,
    project: &Path,
    clipboard: &'static str,
    stdin: &'static str,
    args: &[&str],
) -> Outcome {
    run_ci(client, project, clipboard, stdin, false, args).await
}

/// [`run_in`], as a CI run (`CI=true`) when `ci` is set.
async fn run_ci(
    client: &OnDemandSecrets,
    project: &Path,
    clipboard: &'static str,
    stdin: &'static str,
    ci: bool,
    args: &[&str],
) -> Outcome {
    let seam = assign::PRODUCTION;
    run_seam(client, project, (clipboard, stdin), ci, seam, args).await
}

/// The stack of the thread that parses the CLI (#11431).
const PARSE_STACK_BYTES: usize = 16 << 20;

/// [`run_ci`], with `assign`'s resolver and caller check from `seam` (#11015).
async fn run_seam(
    client: &OnDemandSecrets,
    project: &Path,
    (clipboard, stdin): (&'static str, &'static str),
    ci: bool,
    seam: assign::Seam<'_>,
    args: &[&str],
) -> Outcome {
    let argv: Vec<String> = ["tm", "secrets"]
        .into_iter()
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect();
    // #11431: the debug-build clap parse of the full `tm` CLI needs about 2 MiB
    // of stack, the whole of a test thread's default; parse on a thread of its own.
    let cli = std::thread::Builder::new()
        .stack_size(PARSE_STACK_BYTES)
        .spawn(move || Cli::try_parse_from(argv))
        .expect("spawn the parse thread")
        .join()
        .expect("the parse thread")
        .expect("parse");
    let Some(Command::Secrets { action }) = cli.command else {
        panic!("not a secrets command");
    };
    let sink = LogSink::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let ctx = Ctx {
        client,
        project,
        clipboard: &Fixed(clipboard),
        stdin: &Fixed(stdin),
        ci,
    };
    let mut out = Vec::new();
    let result = dispatch_with(&ctx, seam, action, &mut out).await;
    out.flush().expect("flush");
    let logs = String::from_utf8_lossy(&sink.0.lock().expect("log sink")).into_owned();
    let exit = exit::code_of(&result);
    let outcome = Outcome {
        out: String::from_utf8(out).expect("utf-8 stdout"),
        err: result.err().map(|e| format!("{e:#}\n{e:?}")),
        logs,
        exit,
    };
    outcome.assert_no_value();
    outcome
}

async fn run(h: &Harness, clipboard: &'static str, args: &[&str]) -> Outcome {
    run_in(&h.client, &h.repo, clipboard, "", args).await
}

/// Write `key` to the owner scope over the socket; the CLI never does.
async fn seed_owner(h: &Harness, key: &str, value: &str) {
    let ctx = Ctx {
        client: &h.client,
        project: &h.repo,
        clipboard: &Fixed(""),
        stdin: &Fixed(""),
        ci: false,
    };
    let params = serde_json::json!({ "vault": OWNER_VAULT, "key": key, "value": value });
    let _: serde_json::Value = ctx
        .call(trusty_secrets::api::methods::method::SET, params)
        .await
        .expect("owner-scope set");
}

/// Write `text` to `name` in the harness dir; the path as UTF-8.
fn env_file(h: &Harness, name: &str, text: &str) -> String {
    let path = h.tmp.path().join(name);
    std::fs::write(&path, text).expect("write env file");
    path.to_str().expect("utf-8 path").to_owned()
}

fn stored(backend: &MemoryBackend, vault: &str, key: &str) -> Option<String> {
    let vault = VaultName::new(vault).expect("vault");
    let key = SecretKey::new(key).expect("key");
    backend
        .get(&vault, &key)
        .expect("memory get")
        .map(|v| v.expose().to_owned())
}

#[test]
fn cli_parses_every_secrets_verb() {
    for args in [
        vec!["set", "K"],
        vec!["set", "K", "grp", "--value", "-"],
        // #14103: the bridge-script object.
        vec!["set", "K", "--json"],
        vec!["list"],
        vec!["remove", "K"],
        vec!["remove", "K", "grp"],
        vec!["import", ".env"],
        vec!["import", ".env", "grp"],
        // See G0b secrets JSON import.
        vec!["import", "c.json", "--format", "json"],
        vec!["import", "--google-oauth", "client.json", "grp"],
        vec!["copy", "--from", "keychain", "--to", "spare"],
        vec!["copy", "--from", "keychain", "--to", "spare", "A", "grp.B"],
        // #10998: a named source.
        vec![
            "copy",
            "--from",
            "keychain",
            "--to",
            "spare",
            "--from-service",
            "s",
            "--from-account",
            "a",
            "K",
        ],
        vec![
            "copy",
            "--from",
            "keychain",
            "--to",
            "spare",
            "--from-vault",
            "trusty/acme",
            "--from-key",
            "P",
            "K",
        ],
        vec!["doctor"],
        // #9072: the tier-3 grant client.
        vec!["resolve", "K"],
        // #11015: assign, with and without its options.
        vec!["assign", "trusty/acme:K", "--project", "acme/api"],
        vec![
            "assign",
            "secret://acme/K",
            "--project",
            "acme/api",
            "--as",
            "D",
            "--from-backend",
            "keychain",
            "--to-backend",
            "spare",
        ],
    ] {
        let argv = ["tm", "secrets"].into_iter().chain(args.iter().copied());
        let cli = Cli::try_parse_from(argv).unwrap_or_else(|e| panic!("{args:?}: {e}"));
        assert!(
            matches!(cli.command, Some(Command::Secrets { .. })),
            "{args:?}"
        );
    }
    // `set` needs a key.
    assert!(Cli::try_parse_from(["tm", "secrets", "set"]).is_err());
    // #7521: the owner scope is the console's (DOC-74 §15.3).
    for args in [
        vec!["set", "K", "--owner"],
        vec!["remove", "K", "--owner"],
        vec!["import", ".env", "--owner"],
        // `copy` needs both backends.
        vec!["copy", "--from", "keychain"],
        // #10998: each half of a named source needs the other, and the two
        // source forms exclude each other.
        vec![
            "copy",
            "--from",
            "keychain",
            "--to",
            "spare",
            "--from-service",
            "s",
            "K",
        ],
        vec![
            "copy",
            "--from",
            "keychain",
            "--to",
            "spare",
            "--from-key",
            "P",
            "K",
        ],
        vec![
            "copy",
            "--from",
            "keychain",
            "--to",
            "spare",
            "--from-service",
            "s",
            "--from-account",
            "a",
            "--from-vault",
            "trusty/acme",
            "--from-key",
            "P",
            "K",
        ],
        vec!["remove"],
        vec!["import"],
        vec!["resolve"],
        // #11015: assign needs SRC and --project.
        vec!["assign", "trusty/acme:K"],
        vec!["assign", "--project", "acme/api"],
    ] {
        let argv = ["tm", "secrets"].into_iter().chain(args.iter().copied());
        assert!(Cli::try_parse_from(argv).is_err(), "{args:?} parsed");
    }
}

#[test]
fn parsed_set_arguments_never_show_in_debug() {
    let key = format!("API_KEY:{VALUE}");
    let argv = ["tm", "secrets", "set", &key, VALUE, "--value", VALUE, VALUE];
    let cli = Cli::try_parse_from(argv).expect("parse");
    let debug = format!("{cli:?}");
    assert!(debug.contains("Secrets"), "{debug}");
    assert!(!debug.contains(MIDDLE), "Debug shows the value: {debug}");
}

/// Why: #10394 — the confirmation printed the first 8 characters; the
/// owner ruling of 2026-10-28 shows the first 4, the last 5 and the length.
/// Test: itself.
#[tokio::test]
async fn set_reads_the_clipboard_and_confirms_the_ruled_mask_only() {
    let h = harness().await;
    let first = run(&h, " sk-live-TAIL-7521-c0ffee\n", &["set", "API_KEY"]).await;
    assert_eq!(first.err, None);
    assert_eq!(
        first.out,
        format!("(new) secret set API_KEY: {HEAD}…{END} [24 chars]\n")
    );
    first.assert_no_value();
    assert_eq!(
        stored(&h.keychain, PROJECT_VAULT, "API_KEY").as_deref(),
        Some(VALUE)
    );

    let second = run(&h, "sk-live-TAIL-7521-c0ffee-v2", &["set", "API_KEY"]).await;
    assert_eq!(
        second.out,
        format!("(updated) secret set API_KEY: {HEAD}…ee-v2 [27 chars]\n")
    );
}

/// Why: #7524 P2-M1 — `tm secrets set` waited 30 s, so a backend write
/// that took longer was reported as "did not cross the socket" and then
/// committed. A write taking 31 s now reports its real outcome. Red while
/// the trusty-secrets client waited 30 s.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_slower_than_the_old_client_wait_reports_the_real_outcome() {
    let h = harness_slowed(Duration::from_secs(31)).await;
    let started = Instant::now();
    let outcome = run(&h, VALUE, &["set", "API_KEY"]).await;
    assert_eq!(outcome.err, None, "tm gave up before the server answered");
    assert!(started.elapsed() >= Duration::from_secs(31));
    assert_eq!(
        outcome.out,
        format!("(new) secret set API_KEY: {HEAD}…{END} [24 chars]\n")
    );
    assert_eq!(
        stored(&h.keychain, PROJECT_VAULT, "API_KEY").as_deref(),
        Some(VALUE)
    );
}

#[tokio::test]
async fn set_with_a_short_value_shows_only_its_length() {
    let h = harness().await;
    let outcome = run(&h, SHORT, &["set", "PIN"]).await;
    assert_eq!(outcome.out, "(new) secret set PIN: [8 chars]\n");
    assert_eq!(
        stored(&h.keychain, PROJECT_VAULT, "PIN").as_deref(),
        Some(SHORT)
    );
}

#[tokio::test]
async fn set_with_an_empty_clipboard_is_an_error_and_stores_nothing() {
    let h = harness().await;
    let outcome = run(&h, " \n\t", &["set", "API_KEY"]).await;
    assert!(
        outcome.err().contains("the clipboard is empty"),
        "{}",
        outcome.err()
    );
    assert_eq!(outcome.out, "");
    let piped = run(&h, VALUE, &["set", "API_KEY", "--value", "-"]).await;
    assert!(piped.err().contains("stdin is empty"), "{}", piped.err());
    assert!(h.keychain.is_empty());
}

#[tokio::test]
async fn set_refuses_a_value_on_the_command_line_without_echoing_it() {
    let h = harness().await;
    let in_key = format!("API_KEY:{VALUE}");
    for args in [
        vec!["set", "API_KEY", "grp", VALUE],
        vec!["set", "API_KEY", "--value", VALUE],
        vec!["set", in_key.as_str()],
        vec!["set", "API_KEY", VALUE],
    ] {
        let outcome = run(&h, VALUE, &args).await;
        assert!(outcome.err.is_some(), "{args:?} was accepted");
        assert_eq!(outcome.out, "", "{args:?}");
    }
    assert!(h.keychain.is_empty());
}

#[tokio::test]
async fn set_with_a_group_namespaces_the_key() {
    let h = harness().await;
    let outcome = run_in(
        &h.client,
        &h.repo,
        "",
        VALUE,
        &["set", "API_KEY", "stripe", "--value", "-"],
    )
    .await;
    assert_eq!(
        outcome.out,
        format!("(new) secret set stripe.API_KEY: {HEAD}…{END} [24 chars]\n")
    );
    let again = run(&h, VALUE, &["set", "API_KEY", "stripe"]).await;
    assert!(
        again
            .out
            .starts_with("(updated) secret set stripe.API_KEY: "),
        "{}",
        again.out
    );
    assert_eq!(
        stored(&h.keychain, PROJECT_VAULT, "stripe.API_KEY").as_deref(),
        Some(VALUE)
    );
    assert_eq!(stored(&h.keychain, PROJECT_VAULT, "API_KEY"), None);
    let dotted = run(&h, VALUE, &["set", "API_KEY", "a.b"]).await;
    assert!(
        dotted.err().contains("a group is 1 to 16"),
        "{}",
        dotted.err()
    );
}

#[tokio::test]
async fn list_prints_key_names_only() {
    let h = harness().await;
    run(&h, VALUE, &["set", "A_KEY"]).await;
    seed_owner(&h, "B_KEY", SHORT).await;
    let outcome = run(&h, "", &["list"]).await;
    assert_eq!(
        outcome.out,
        "trusty/acme/web (Project):\n  A_KEY\ntrusty/acme (Owner):\n  B_KEY\n"
    );
    assert!(!outcome.out.contains(HEAD) && !outcome.out.contains("chars"));
}

/// #10998: a key push-only for agents (as an agent's copy of a Keychain
/// item lands) is marked in `list`, with no value.
#[tokio::test]
async fn list_marks_a_push_only_key() {
    let h = harness().await;
    run(&h, VALUE, &["set", "A_KEY"]).await;
    let (vault, key) = (
        VaultName::new(PROJECT_VAULT).expect("vault"),
        SecretKey::new("A_KEY").expect("key"),
    );
    h.keychain
        .set_control_item(ControlItem::PushOnly, &vault, Some(&key), true)
        .expect("mark");
    let outcome = run(&h, "", &["list"]).await;
    assert_eq!(
        outcome.out,
        "trusty/acme/web (Project):\n  A_KEY (push-only for agents)\ntrusty/acme (Owner):\n  (no keys)\n"
    );
}

/// #7521: `remove` deletes from the project scope only, and a key it does
/// not hold exits 1 naming the key.
#[tokio::test]
async fn remove_deletes_a_project_key_and_fails_by_name_on_a_missing_one() {
    let h = harness().await;
    run(&h, VALUE, &["set", "API_KEY", "grp"]).await;
    seed_owner(&h, "B_KEY", SHORT).await;
    let removed = run(&h, "", &["remove", "API_KEY", "grp"]).await;
    assert_eq!(removed.err, None);
    assert_eq!(removed.out, "removed grp.API_KEY from trusty/acme/web\n");
    assert_eq!(stored(&h.keychain, PROJECT_VAULT, "grp.API_KEY"), None);

    let missing = run(&h, "", &["remove", "API_KEY", "grp"]).await;
    assert!(
        missing
            .err()
            .contains("grp.API_KEY is not in trusty/acme/web"),
        "{}",
        missing.err()
    );
    assert_eq!(missing.out, "");
    // An owner-scope key is out of reach: missing from the project scope.
    let owner = run(&h, "", &["remove", "B_KEY"]).await;
    assert!(
        owner.err().contains("B_KEY is not in trusty/acme/web"),
        "{}",
        owner.err()
    );
    assert_eq!(
        stored(&h.keychain, OWNER_VAULT, "B_KEY").as_deref(),
        Some(SHORT)
    );
}

/// #7521: `import` stores each entry in the project scope, names skipped
/// references, and prints no value and no mask.
#[tokio::test]
async fn import_loads_a_dotenv_file_and_prints_names_only() {
    let h = harness().await;
    let text = format!("# keys\nAPI_KEY={VALUE}\nexport PIN='{SHORT}'\nREF=secret://OTHER\n");
    let path = env_file(&h, "app.env", &text);
    let outcome = run(&h, "", &["import", &path]).await;
    assert_eq!(outcome.err, None);
    assert_eq!(
        outcome.out,
        "imported API_KEY (new)\nimported PIN (new)\nskipped REF (a secret:// reference)\n\
         trusty/acme/web: 2 imported, 1 skipped, 0 failed\n"
    );
    assert_eq!(
        stored(&h.keychain, PROJECT_VAULT, "API_KEY").as_deref(),
        Some(VALUE)
    );
    assert_eq!(
        stored(&h.keychain, PROJECT_VAULT, "PIN").as_deref(),
        Some(SHORT)
    );
    assert_eq!(stored(&h.keychain, PROJECT_VAULT, "REF"), None);
    assert_eq!(h.keychain.len(), 2, "nothing outside the project scope");
    assert!(std::path::Path::new(&path).exists(), "the file stays");

    let grouped = run(&h, "", &["import", &path, "app"]).await;
    assert!(
        grouped.out.starts_with("imported app.API_KEY (new)\n"),
        "{}",
        grouped.out
    );
    let again = run(&h, "", &["import", &path]).await;
    assert!(
        again.out.starts_with("imported API_KEY (updated)\n"),
        "{}",
        again.out
    );
}

/// #7521: a refused key fails the run by name; the other keys still land.
#[tokio::test]
async fn import_fails_by_name_on_a_refused_key_and_imports_the_rest() {
    let h = harness().await;
    let path = env_file(&h, "app.env", &format!("EMPTY=\nAPI_KEY={VALUE}\n"));
    let outcome = run(&h, "", &["import", &path]).await;
    assert!(
        outcome.out.starts_with("failed EMPTY: tm secrets: "),
        "{}",
        outcome.out
    );
    assert!(
        outcome.out.ends_with(
            "imported API_KEY (new)\ntrusty/acme/web: 1 imported, 0 skipped, 1 failed\n"
        ),
        "{}",
        outcome.out
    );
    assert!(
        outcome.err().contains("1 key(s) failed: EMPTY"),
        "{}",
        outcome.err()
    );
    assert_eq!(
        stored(&h.keychain, PROJECT_VAULT, "API_KEY").as_deref(),
        Some(VALUE)
    );
}

/// Why: #10459 — `import` is a loop over `secrets.set`, so under an agent a
/// key with no deny is stored and a denied key fails by name with the
/// server's fixed text; no value reaches the output. Red on 5ca52c46ad,
/// where every agent `set` was `agent_use_refused`.
/// Test: itself.
#[tokio::test]
async fn import_by_agent_caller_stores_undenied_keys_and_fails_denied_by_name() {
    let h = harness_agent().await;
    let vault = VaultName::new(PROJECT_VAULT).expect("vault");
    let denied = SecretKey::new("DENIED_KEY").expect("key");
    h.keychain
        .set_control_item(ControlItem::AgentDeny, &vault, Some(&denied), true)
        .expect("deny");
    let text = format!("API_KEY={VALUE}\nDENIED_KEY={SHORT}\n");
    let path = env_file(&h, "app.env", &text);
    let outcome = run(&h, "", &["import", &path]).await;
    assert!(
        outcome
            .out
            .starts_with("imported API_KEY (new)\nfailed DENIED_KEY: tm secrets: "),
        "{}",
        outcome.out
    );
    assert!(outcome.out.contains("per-key deny"), "{}", outcome.out);
    assert!(
        !outcome.out.contains(VALUE) && !outcome.out.contains(SHORT),
        "no value is printed"
    );
    assert_eq!(
        stored(&h.keychain, PROJECT_VAULT, "API_KEY").as_deref(),
        Some(VALUE)
    );
    assert_eq!(stored(&h.keychain, PROJECT_VAULT, "DENIED_KEY"), None);
}

/// #7521: a syntax error names the line number, never the line, and stores
/// nothing — not even the lines before it.
#[tokio::test]
async fn import_syntax_error_names_the_line_not_its_text() {
    let h = harness().await;
    let path = env_file(
        &h,
        "bad.env",
        &format!("GOOD={SHORT}\nLEAKY_NAME={VALUE}'x\n"),
    );
    let outcome = run(&h, "", &["import", &path]).await;
    let err = outcome.err();
    assert!(err.contains(".env line 2: "), "{err}");
    assert!(
        !err.contains("LEAKY_NAME"),
        "the error quotes the line: {err}"
    );
    assert!(!err.contains(HEAD), "the error quotes the line: {err}");
    assert_eq!(outcome.out, "");
    assert!(
        h.keychain.is_empty(),
        "a file that does not parse stores nothing"
    );

    let absent = h.tmp.path().join("absent.env");
    let absent = run(&h, "", &["import", absent.to_str().expect("utf-8")]).await;
    assert!(absent.err().contains("cannot read"), "{}", absent.err());
}

/// #7521: a bad group is refused before the file is read or a key is sent.
#[tokio::test]
async fn import_with_an_invalid_group_stores_nothing() {
    let h = harness().await;
    let path = env_file(&h, "app.env", &format!("API_KEY={VALUE}\n"));
    let outcome = run(&h, "", &["import", &path, "a.b"]).await;
    assert!(
        outcome.err().contains("a group is 1 to 16"),
        "{}",
        outcome.err()
    );
    assert_eq!(outcome.out, "");
    assert!(h.keychain.is_empty());
}

/// #7521: `copy` moves the named keys, or every project key, to the other
/// backend; the owner scope is not copied and no value is printed.
#[tokio::test]
async fn copy_moves_project_keys_between_backends_without_printing_them() {
    let h = harness().await;
    run(&h, VALUE, &["set", "API_KEY"]).await;
    run(&h, SHORT, &["set", "PIN"]).await;
    seed_owner(&h, "B_KEY", SHORT).await;

    let named = run(
        &h,
        "",
        &["copy", "--from", "keychain", "--to", "spare", "API_KEY"],
    )
    .await;
    assert_eq!(named.err, None);
    assert_eq!(
        named.out,
        "copied API_KEY\nkeychain -> spare: 1 copied, 0 not copied\n"
    );
    assert_eq!(stored(&h.spare, PROJECT_VAULT, "PIN"), None);

    let all = run(&h, "", &["copy", "--from", "keychain", "--to", "spare"]).await;
    assert_eq!(all.err, None);
    assert!(all.out.contains("copied API_KEY\n"), "{}", all.out);
    assert!(all.out.contains("copied PIN\n"), "{}", all.out);
    assert!(
        all.out
            .ends_with("keychain -> spare: 2 copied, 0 not copied\n"),
        "{}",
        all.out
    );
    assert_eq!(
        stored(&h.spare, PROJECT_VAULT, "API_KEY").as_deref(),
        Some(VALUE)
    );
    assert_eq!(
        stored(&h.spare, PROJECT_VAULT, "PIN").as_deref(),
        Some(SHORT)
    );
    assert_eq!(stored(&h.spare, OWNER_VAULT, "B_KEY"), None);
}

/// #7521: a key the source lacks is named and exits 1; a same-backend or
/// unknown-backend copy is refused.
#[tokio::test]
async fn copy_fails_by_name_on_a_missing_key() {
    let h = harness().await;
    run(&h, VALUE, &["set", "API_KEY"]).await;
    let args = [
        "copy", "--from", "keychain", "--to", "spare", "API_KEY", "NOPE",
    ];
    let outcome = run(&h, "", &args).await;
    assert_eq!(
        outcome.out,
        "copied API_KEY\nnot copied NOPE\nkeychain -> spare: 1 copied, 1 not copied\n"
    );
    assert!(
        outcome
            .err()
            .contains("1 key(s) not copied (absent from keychain, or refused by spare): NOPE"),
        "{}",
        outcome.err()
    );
    assert_eq!(stored(&h.spare, PROJECT_VAULT, "NOPE"), None);

    let same = run(&h, "", &["copy", "--from", "spare", "--to", "spare"]).await;
    assert!(same.err().contains("are the same"), "{}", same.err());
    let unknown = run(&h, "", &["copy", "--from", "keychain", "--to", "vault"]).await;
    assert!(
        unknown.err().contains("not available in this build"),
        "{}",
        unknown.err()
    );
}

/// #10998: a named source — here an owner-vault key — lands in the project
/// scope under the one KEY given; stdout, the error and the logs carry no
/// value (`run` checks all three), and the source keeps its value.
#[tokio::test]
async fn copy_named_moves_an_owner_key_without_printing_it() {
    let h = harness().await;
    seed_owner(&h, "GH_PAT", VALUE).await;
    let args = [
        "copy",
        "--from",
        "keychain",
        "--to",
        "spare",
        "--from-vault",
        OWNER_VAULT,
        "--from-key",
        "GH_PAT",
        "GITHUB_TOKEN",
    ];
    let outcome = run(&h, "", &args).await;
    assert_eq!(outcome.err, None);
    assert_eq!(
        outcome.out,
        "copied GITHUB_TOKEN\nkeychain -> spare: 1 copied, 0 not copied\n"
    );
    assert_eq!(
        stored(&h.spare, PROJECT_VAULT, "GITHUB_TOKEN").as_deref(),
        Some(VALUE)
    );
    assert_eq!(
        stored(&h.keychain, OWNER_VAULT, "GH_PAT").as_deref(),
        Some(VALUE)
    );
}

/// #10998: a named copy needs exactly one KEY (checked before any call), an
/// absent source key is the server's typed `not_found`, and a Keychain item
/// in trusty's own namespace is refused before any read. Each exits 1 and
/// writes nothing.
#[tokio::test]
async fn copy_named_needs_exactly_one_key_and_fails_on_a_missing_source() {
    let h = harness().await;
    let named = |keys: &'static [&'static str]| {
        let mut args = vec![
            "copy",
            "--from",
            "keychain",
            "--to",
            "spare",
            "--from-vault",
            OWNER_VAULT,
            "--from-key",
            "ABSENT",
        ];
        args.extend_from_slice(keys);
        args
    };
    let none = run(&h, "", &named(&[])).await;
    assert!(none.err().contains("exactly one KEY"), "{}", none.err());
    let two = run(&h, "", &named(&["A", "B"])).await;
    assert!(two.err().contains("exactly one KEY"), "{}", two.err());
    let missing = run(&h, "", &named(&["DEST"])).await;
    assert!(
        missing.err().contains("the key is not in that vault"),
        "{}",
        missing.err()
    );
    let trusty_item = [
        "copy",
        "--from",
        "keychain",
        "--to",
        "spare",
        "--from-service",
        PROJECT_VAULT,
        "--from-account",
        "API_KEY",
        "DEST",
    ];
    let refused = run(&h, "", &trusty_item).await;
    assert!(
        refused
            .err()
            .contains("do not match this method's request shape"),
        "{}",
        refused.err()
    );
    for name in ["A", "B", "DEST"] {
        assert_eq!(stored(&h.spare, PROJECT_VAULT, name), None, "{name}");
    }
}

#[tokio::test]
async fn doctor_reports_socket_and_backends_without_values() {
    let h = harness().await;
    run(&h, VALUE, &["set", "API_KEY"]).await;
    let outcome = run(&h, "", &["doctor"]).await;
    assert_eq!(outcome.err, None);
    let socket = h.client.socket().display().to_string();
    assert!(
        outcome.out.contains(&format!("socket {socket}: reachable")),
        "{}",
        outcome.out
    );
    assert!(
        outcome.out.contains("selected backend: keychain"),
        "{}",
        outcome.out
    );
    assert!(
        outcome
            .out
            .contains("backend keychain: available [READ, WRITE"),
        "{}",
        outcome.out
    );
    assert!(!outcome.out.contains(HEAD));

    // Outside a checkout: the project is reported, the socket still answers,
    // and the machine default's report exits non-zero (#7519 d4 Q4).
    let outside = h.tmp.path().join("plain");
    std::fs::create_dir(&outside).expect("mkdir");
    let bare = run_in(&h.client, &outside, "", "", &["doctor"]).await;
    assert!(bare.err().contains(PROJECT_NOT_JUDGED), "{}", bare.err());
    assert!(
        bare.out
            .starts_with("project: tm secrets: secrets.doctor: "),
        "{}",
        bare.out
    );
    assert!(bare.out.contains(": reachable"), "{}", bare.out);
}

/// The error a doctor run ends with when the server refused the project.
const PROJECT_NOT_JUDGED: &str = "the project was refused, so the report above is the machine \
     default's";

/// #7521: a remote off github.com is a project refusal like any other
/// (#9328's `remote_host_unsupported`), so doctor still reports the backends.
/// #7519 d4 Q4 (owner ruling): it keeps the `project:` line and the
/// machine default's report, and exits non-zero. Red while it exited 0.
#[tokio::test]
async fn doctor_reports_backends_when_the_remote_is_off_github() {
    let h = harness().await;
    let gitlab = h.tmp.path().join("gitlab");
    std::fs::create_dir(&gitlab).expect("mkdir gitlab");
    git(&gitlab, &["init", "-q"]);
    git(
        &gitlab,
        &["remote", "add", "origin", "https://gitlab.com/acme/app.git"],
    );
    let outcome = run_in(&h.client, &gitlab, "", "", &["doctor"]).await;
    assert!(
        outcome.err().contains(PROJECT_NOT_JUDGED),
        "{}",
        outcome.err()
    );
    assert!(
        outcome
            .out
            .starts_with("project: tm secrets: secrets.doctor: "),
        "{}",
        outcome.out
    );
    assert!(outcome.out.contains("github.com"), "{}", outcome.out);
    let socket = h.client.socket().display().to_string();
    assert!(
        outcome.out.contains(&format!("socket {socket}: reachable")),
        "{}",
        outcome.out
    );
    assert!(
        outcome
            .out
            .contains("backend keychain: available [READ, WRITE"),
        "{}",
        outcome.out
    );
    outcome.assert_no_value();
}

/// #7521: a server that refuses `secrets.doctor` answered, so the socket is
/// reachable; the refusal is the error.
#[tokio::test]
async fn doctor_reports_a_refusing_server_as_reachable() {
    let h = harness().await;
    std::fs::write(
        h.tmp.path().join("machine.yaml"),
        "secrets:\n  default_backend:\n    - not-a-backend-id\n",
    )
    .expect("write machine.yaml");
    let outcome = run(&h, "", &["doctor"]).await;
    let socket = h.client.socket().display().to_string();
    assert_eq!(outcome.out, format!("socket {socket}: reachable\n"));
    assert!(
        outcome.err().contains("config section is invalid"),
        "{}",
        outcome.err()
    );
}

/// #7521: a configured backend this build cannot open fails doctor after
/// the table.
#[tokio::test]
async fn doctor_fails_when_the_selected_backend_is_unavailable() {
    let h = harness().await;
    std::fs::write(
        h.tmp.path().join("machine.yaml"),
        "secrets:\n  default_backend: onepassword\n",
    )
    .expect("write machine.yaml");
    let outcome = run(&h, "", &["doctor"]).await;
    assert!(
        outcome.out.contains("selected backend: onepassword\n"),
        "{}",
        outcome.out
    );
    assert!(
        outcome.out.contains("backend keychain: available ["),
        "{}",
        outcome.out
    );
    // #7519 P4: the row names why; this build links no CLI backend.
    assert!(
        outcome
            .out
            .contains("backend onepassword: unavailable (not_compiled): "),
        "{}",
        outcome.out
    );
    assert!(
        outcome
            .err()
            .contains("the selected backend `onepassword` is unavailable"),
        "{}",
        outcome.err()
    );
}

/// #7519 P4: the table names each unavailable row's reason and fix, the
/// selected backend's posture, and 1Password headless readiness; an
/// available 1Password row with no token never reads as plain "available".
#[tokio::test]
async fn doctor_renders_reasons_posture_and_headless_readiness() {
    let h = harness().await;
    let outcome = run(&h, "", &["doctor"]).await;
    assert_eq!(outcome.err, None, "{}", outcome.out);
    for line in [
        "posture: keychain\n",
        "backend file: unavailable (not_compiled): ",
        "backend keeper: unavailable (not_compiled): ",
        "headless: 1Password service-account token at server start: no\n",
    ] {
        assert!(outcome.out.contains(line), "{line:?} in\n{}", outcome.out);
    }

    let report = |token: bool| -> trusty_secrets::server::DoctorResponse {
        serde_json::from_value(serde_json::json!({
            "socket": "/s", "index_root": "/i", "machine_config": "/m",
            "account_config": "/home/u/.trusty-tools/trusty-common/config.yaml",
            "project_root": null, "project_config": null,
            "selected_backend": "onepassword", "posture": "other",
            "backends": [
                {"id": "file", "available": true, "capabilities": ["READ"]},
                {"id": "onepassword", "available": true, "capabilities": ["READ", "WRITE"]},
                {"id": "keeper", "available": false, "capabilities": [],
                 "reason": "cli_not_installed", "detail": "`keeper` is not installed"},
            ],
            "headless": {"onepassword_token": token},
            "tools": [
                {"id": "bitwarden", "program": "bw", "installed": true, "path": "/usr/bin/bw"},
                {"id": "vault", "program": "vault", "installed": false},
            ],
        }))
        .expect("decode")
    };
    let mut out = Vec::new();
    doctor::render(&report(false), &mut out).expect("render");
    let text = String::from_utf8(out).expect("utf-8");
    assert!(text.contains("account machine config: /home/u/"), "{text}");
    assert!(
        text.contains("backend onepassword: available [READ, WRITE]; no service-account token"),
        "{text}"
    );
    assert!(
        text.contains("backend keeper: unavailable (cli_not_installed): `keeper` is not installed"),
        "{text}"
    );
    let mut out = Vec::new();
    doctor::render(&report(true), &mut out).expect("render");
    let text = String::from_utf8(out).expect("utf-8");
    assert!(
        text.contains("backend onepassword: available [READ, WRITE]\n"),
        "{text}"
    );
    assert!(text.contains("token at server start: yes\n"), "{text}");
    // #7519 P4: DOC-74 §7's tools, installed or not.
    assert!(
        text.ends_with(
            "tool bitwarden (bw): installed at /usr/bin/bw; no trusty-secrets backend\n\
             tools not installed: vault\n"
        ),
        "{text}"
    );
}

/// A doctor report selecting `selected`, with 1Password available and the
/// token's presence at server start `token`; `None` omits `headless`, as a
/// server older than #7519 P4 does.
fn ci_report(selected: &str, token: Option<bool>) -> trusty_secrets::server::DoctorResponse {
    let mut report = serde_json::json!({
        "socket": "/s", "index_root": "/i", "machine_config": "/m",
        "project_root": null, "project_config": null, "selected_backend": selected,
        "backends": [
            {"id": "keychain", "available": true, "capabilities": ["READ", "WRITE"]},
            {"id": "onepassword", "available": true, "capabilities": ["READ", "WRITE"]},
        ],
    });
    if let Some(token) = token {
        report["headless"] = serde_json::json!({"onepassword_token": token});
    }
    serde_json::from_value(report).expect("decode")
}

/// #7519 d4 Q2 (owner ruling): under `CI=true`, doctor exits non-zero when
/// the selected 1Password has no service-account token at server start.
/// Without CI, or with a token, or with another backend selected, it passes
/// as before. Red while CI was not read.
#[tokio::test]
async fn doctor_under_ci_fails_when_onepassword_has_no_headless_credential() {
    use doctor::{Judged, is_ci, verdict};
    let err = verdict(
        &ci_report("onepassword", Some(false)),
        Judged::Project,
        true,
    )
    .expect_err("CI with no token must fail");
    assert!(
        err.to_string().contains("OP_SERVICE_ACCOUNT_TOKEN"),
        "{err}"
    );
    for (selected, token, ci) in [
        ("onepassword", false, false),
        ("onepassword", true, true),
        ("keychain", false, true),
    ] {
        verdict(&ci_report(selected, Some(token)), Judged::Project, ci)
            .unwrap_or_else(|e| panic!("{selected} token={token} ci={ci}: {e}"));
    }
    // #7519 P4 critic: a server too old to report readiness fails closed.
    let old = ci_report("onepassword", None);
    assert_eq!(old.headless, None);
    verdict(&old, Judged::Project, true).expect_err("CI with no readiness reported must fail");
    for (value, ci) in [
        (Some("true"), true),
        (Some("TRUE"), true),
        (Some("1"), true),
        (Some("false"), false),
        (Some(""), false),
        (None, false),
    ] {
        assert_eq!(is_ci(value), ci, "{value:?}");
    }
    // A CI run on the Keychain still passes end to end.
    let h = harness().await;
    let outcome = run_ci(&h.client, &h.repo, "", "", true, &["doctor"]).await;
    assert_eq!(outcome.err, None, "{}", outcome.out);
}

#[tokio::test]
async fn every_verb_fails_without_a_value_when_the_socket_is_unreachable() {
    let h = harness().await;
    let dead = client_at(h.tmp.path(), &h.tmp.path().join("dead").join("s.sock"));
    let env = env_file(&h, "app.env", &format!("API_KEY={VALUE}\nPIN={SHORT}\n"));
    for args in [
        vec!["set", "API_KEY"],
        vec!["set", "PIN", "--value", "-"],
        vec!["list"],
        vec!["remove", "API_KEY"],
        vec!["import", env.as_str()],
        vec!["copy", "--from", "keychain", "--to", "spare"],
        vec!["doctor"],
    ] {
        let outcome = run_in(&dead, &h.repo, VALUE, SHORT, &args).await;
        assert!(
            outcome.err().contains("cannot start trusty-secrets"),
            "{args:?}: {}",
            outcome.err()
        );
    }
    let doctor = run_in(&dead, &h.repo, "", "", &["doctor"]).await;
    assert!(doctor.out.ends_with(": unreachable\n"), "{}", doctor.out);
    assert!(h.keychain.is_empty() && h.spare.is_empty());
}

// #11015: `tm secrets assign`, on this harness.
#[path = "assign_tests.rs"]
mod assign_tests;

// #14103: a mirrored `set`, over a canned-JSON fake socket.
#[path = "vault_cli_tests.rs"]
mod vault_cli_tests;

/// See G0b secrets JSON import: a nested `.json` file lands under
/// upper-snake names through the dotenv import's storage loop.
#[tokio::test]
async fn import_json_nested_file_stores_upper_snake_names() {
    let h = harness().await;
    let text = format!(r#"{{"db": {{"password": "{VALUE}", "port": 5432}}}}"#);
    let path = env_file(&h, "app.json", &text);
    let outcome = run(&h, "", &["import", &path]).await;
    assert_eq!(outcome.err, None);
    assert_eq!(
        outcome.out,
        "imported DB_PASSWORD (new)\nimported DB_PORT (new)\n\
         trusty/acme/web: 2 imported, 0 skipped, 0 failed\n"
    );
    assert_eq!(
        stored(&h.keychain, PROJECT_VAULT, "DB_PASSWORD").as_deref(),
        Some(VALUE)
    );
    // `--format json` reads a file of any extension as JSON.
    let other = env_file(&h, "app.txt", &text);
    let forced = run(&h, "", &["import", &other, "--format", "json"]).await;
    assert!(
        forced.out.contains("DB_PASSWORD (updated)"),
        "{}",
        forced.out
    );
}

/// See G0b secrets JSON import: both Google client shapes store three keys
/// under `google-oauth.<project_id>`; a missing field or an array stores
/// nothing and names the key or field only.
#[tokio::test]
async fn import_google_oauth_stores_one_group_per_project() {
    let h = harness().await;
    for (shape, name, flag) in [
        ("installed", "client.json", None),
        ("web", "client.txt", Some("--google-oauth")),
    ] {
        let text = format!(
            r#"{{"{shape}": {{"client_id": "1-{shape}.apps", "client_secret": "{VALUE}", "project_id": "proj-{shape}"}}}}"#
        );
        let path = env_file(&h, name, &text);
        let mut args = vec!["import", path.as_str()];
        args.extend(flag);
        let outcome = run(&h, "", &args).await;
        assert_eq!(outcome.err, None);
        let p = format!("google-oauth.proj-{shape}");
        assert_eq!(
            outcome.out,
            format!(
                "imported {p}.CLIENT_ID (new)\nimported {p}.CLIENT_SECRET (new)\n\
                 imported {p}.PROJECT_ID (new)\ntrusty/acme/web: 3 imported, 0 skipped, 0 failed\n"
            )
        );
        let secret = format!("{p}.CLIENT_SECRET");
        assert_eq!(
            stored(&h.keychain, PROJECT_VAULT, &secret).as_deref(),
            Some(VALUE)
        );
    }
    let missing = r#"{"web": {"client_id": "1", "project_id": "p-1"}}"#;
    let missing = env_file(&h, "m.json", missing);
    let refused = run(&h, "", &["import", &missing]).await;
    assert!(
        refused.err().contains("lacks a string `client_secret`"),
        "{}",
        refused.err()
    );
    let array = env_file(&h, "a.json", &format!(r#"{{"keys": ["{SHORT}"]}}"#));
    let refused = run(&h, "", &["import", &array]).await;
    assert!(
        refused.err().contains("KEYS is an array"),
        "{}",
        refused.err()
    );
    assert_eq!(h.keychain.len(), 6, "a refused file stores nothing");
}

/// See G0b secrets JSON import: a known value appears in no stdout, error
/// text (the CLI's stderr, `Display` and `Debug`) or TRACE log of any JSON
/// import run, stored or refused.
#[tokio::test]
async fn import_json_never_shows_a_value_in_any_output() {
    let h = harness().await;
    let files = [
        format!(r#"{{"a": {{"b": "{VALUE}"}}, "c": "{SHORT}"}}"#),
        format!(r#"{{"a": "{VALUE}", "bad": [1]}}"#),
        format!(r#"{{"a": "{VALUE}""#),
        format!(r#"{{"a": {VALUE}}}"#),
        format!(r#"{{"installed": {{"client_secret": "{VALUE}"}}}}"#),
    ];
    for (i, text) in files.iter().enumerate() {
        let path = env_file(&h, &format!("f{i}.json"), text);
        let outcome = run(&h, "", &["import", &path]).await;
        let err = outcome.err.clone().unwrap_or_default();
        let streams = [
            ("stdout", &outcome.out),
            ("stderr", &err),
            ("logs", &outcome.logs),
        ];
        for (what, shown) in streams {
            for value in [VALUE, SHORT, HEAD, END] {
                assert!(
                    !shown.contains(value),
                    "file {i}: {what} carries a value: {shown}"
                );
            }
        }
    }
}

// #10524: `unlock` and `lock`; they share this harness.
#[path = "unlock_tests.rs"]
mod unlock_tests;
