//! #14103: `tm secrets set` against a mirrored daemon, `vault-preview` and
//! `vault-apply`, over a canned-JSON fake socket.
//!
//! Why: tm builds trusty-secrets without `cli-backends`, and the public test
//! server reads `mirror_onepassword` from the account's own machine file, so
//! no in-process server here can answer a mirrored `set` or a vault method
//! (both reach 1Password only on a `cli-backends` build). The fake answers
//! each method with a fixed JSON-RPC frame. It covers the CLI, its rendering
//! and its exit codes, not the daemon method; trusty-secrets'
//! `dual_write_tests.rs` covers that.
//! What: [`fake`] binds a hardened socket in a `TempDir` and answers each
//! request by method name; `secrets.scopes` always answers with the
//! fixture's project and owner vaults. Every request is recorded with its
//! `value` removed. No test touches the Keychain, `op` or a real secret.
//! Test: itself.

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use trusty_secrets::api::methods::method;

use super::*;

/// One method's canned answer: `{"result": ..}` or `{"error": ..}`.
type Answers = Vec<(&'static str, Value)>;

/// A socket that answers each method with a fixed frame.
struct FakeSocket {
    tmp: TempDir,
    client: OnDemandSecrets,
    /// Every request received, `params.value` removed.
    requests: Arc<Mutex<Vec<Value>>>,
}

impl FakeSocket {
    /// The method names received, in order.
    fn methods(&self) -> Vec<String> {
        self.requests
            .lock()
            .expect("requests")
            .iter()
            .map(|r| r["method"].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    /// Run `tm secrets <args>` with `clipboard` against this socket.
    async fn run(&self, clipboard: &'static str, args: &[&str]) -> Outcome {
        run_in(&self.client, self.tmp.path(), clipboard, "", args).await
    }
}

/// A successful answer.
fn ok(result: Value) -> Value {
    json!({ "result": result })
}

/// Serve `answers` on a fresh socket.
async fn fake(mut answers: Answers) -> FakeSocket {
    let tmp = TempDir::new().expect("tempdir");
    let dir = tmp.path().join("run");
    trusty_common::uds::prepare_socket_dir(&dir).expect("socket dir");
    let socket = dir.join("s.sock");
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind");
    answers.push((
        method::SCOPES,
        ok(json!({ "scopes": [
            { "kind": "project", "vault": PROJECT_VAULT },
            { "kind": "owner", "vault": OWNER_VAULT },
        ]})),
    ));
    let answers = Arc::new(answers);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (seen, answers) = (Arc::clone(&seen), Arc::clone(&answers));
            tokio::spawn(async move { answer(stream, &seen, &answers).await });
        }
    });
    let client = client_at(tmp.path(), &socket);
    FakeSocket {
        tmp,
        client,
        requests,
    }
}

/// Answer one connection; a probe that sends nothing gets nothing.
async fn answer(stream: tokio::net::UnixStream, seen: &Mutex<Vec<Value>>, answers: &Answers) {
    let (read, mut write) = stream.into_split();
    let mut line = String::new();
    if BufReader::new(read).read_line(&mut line).await.unwrap_or(0) == 0 {
        return;
    }
    let mut request: Value = serde_json::from_str(&line).expect("a JSON-RPC frame");
    if let Some(params) = request["params"].as_object_mut() {
        params.remove("value");
    }
    let name = request["method"].as_str().unwrap_or_default().to_owned();
    let mut frame = answers
        .iter()
        .find(|(m, _)| *m == name)
        .map(|(_, body)| body.clone())
        .unwrap_or_else(|| json!({ "error": { "code": -32601, "message": "no such method" } }));
    frame["jsonrpc"] = json!("2.0");
    frame["id"] = request["id"].clone();
    seen.lock().expect("requests").push(request);
    let _ = write.write_all(format!("{frame}\n").as_bytes()).await;
}

/// The daemon's `set` answer when 1Password does not open
/// (trusty-secrets `dual_write::set`, `Mirror::Unavailable`).
fn stopped_unavailable() -> Value {
    ok(json!({
        "outcome": "stopped",
        "masked": "",
        "backends": [
            { "backend": "keychain", "outcome": "skipped" },
            { "backend": "onepassword", "outcome": "failed", "reason": "unavailable" },
        ],
    }))
}

/// Why: #14103 — a stopped mirrored `set` printed `(stored) secret set K:`
/// and exited 0, though nothing was written. Red before the fix.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_stopped_prints_stopped_not_stored() {
    let fx = fake(vec![(method::SET, stopped_unavailable())]).await;
    let outcome = fx.run(VALUE, &["set", "K"]).await;
    assert!(!outcome.out.contains("(stored)"), "{}", outcome.out);
    let err = outcome
        .err
        .as_deref()
        .expect("a stopped set must not succeed");
    assert!(
        err.contains("(stopped) secret set K: nothing written"),
        "{err}"
    );
    assert_eq!(fx.methods(), [method::SCOPES, method::SET]);
}

/// The mask the daemon returns for [`VALUE`].
fn masked() -> String {
    format!("{HEAD}…{END} [24 chars]")
}

/// A `set` answer with `outcome`, per-store `rows` and the flag.
fn set_answer(outcome: &str, rows: Value, reconcile: bool) -> Value {
    ok(json!({
        "outcome": outcome,
        "masked": masked(),
        "backends": rows,
        "reconciliation_needed": reconcile,
    }))
}

/// Run a mirrored `tm secrets set K <extra>` against `answer`.
async fn set_with(answer: Value, extra: &[&str]) -> Outcome {
    let fx = fake(vec![(method::SET, answer)]).await;
    let args: Vec<&str> = ["set", "K"]
        .into_iter()
        .chain(extra.iter().copied())
        .collect();
    let outcome = fx.run(VALUE, &args).await;
    assert_eq!(fx.methods(), [method::SCOPES, method::SET]);
    outcome
}

/// `--help` text of `tm secrets <args>`.
fn help_of(args: &[&str]) -> String {
    let argv: Vec<String> = ["tm", "secrets"]
        .into_iter()
        .chain(args.iter().copied())
        .chain(["--help"])
        .map(str::to_owned)
        .collect();
    // #11431: the full `tm` parse needs a large stack.
    let parsed = std::thread::Builder::new()
        .stack_size(PARSE_STACK_BYTES)
        .spawn(move || Cli::try_parse_from(argv).map(|_| ()))
        .expect("spawn the parse thread")
        .join()
        .expect("the parse thread");
    let error = parsed.expect_err("--help ends the parse");
    assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelp);
    error.to_string()
}

/// Why: #14103 — success only when both stores confirm; each store has its
/// own line before the confirmation.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_mirrored_both_confirm_exits_0_and_lists_each_store() {
    let rows = json!([
        { "backend": "keychain", "outcome": "saved" },
        { "backend": "onepassword", "outcome": "saved" },
    ]);
    let outcome = set_with(set_answer("new", rows, false), &[]).await;
    assert_eq!(outcome.err, None);
    assert_eq!(outcome.exit, exit::OK);
    assert_eq!(
        outcome.out,
        format!(
            "keychain     saved\nonepassword  saved\n(new) secret set K: {}\n",
            masked()
        )
    );
}

/// Why: #14103 — a value already in both stores is a success.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_mirrored_exists_same_exits_0() {
    let rows = json!([
        { "backend": "keychain", "outcome": "exists_same" },
        { "backend": "onepassword", "outcome": "exists_same" },
    ]);
    let outcome = set_with(set_answer("updated", rows, false), &[]).await;
    assert_eq!(outcome.exit, exit::OK, "{:?}", outcome.err);
    assert!(
        outcome.out.contains("keychain     exists_same\n"),
        "{}",
        outcome.out
    );
    assert!(
        outcome
            .out
            .ends_with(&format!("(updated) secret set K: {}\n", masked()))
    );
}

/// Why: #14103 — a conflict names the store and says nothing was written
/// to it; exit 3 when the daemon does not also ask for reconciliation.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_mirrored_conflict_exits_3_names_store_and_writes_nothing_to_it() {
    let rows = json!([
        { "backend": "keychain", "outcome": "skipped" },
        { "backend": "onepassword", "outcome": "conflict", "reason": "reconciliation_needed" },
    ]);
    let outcome = set_with(set_answer("stopped", rows, false), &[]).await;
    assert_eq!(outcome.exit, exit::CONFLICT);
    assert!(
        outcome
            .out
            .contains("onepassword  conflict (reconciliation_needed)\n"),
        "{}",
        outcome.out
    );
    assert!(!outcome.out.contains("secret set K:"), "{}", outcome.out);
    let err = outcome.err();
    assert!(
        err.contains("(stopped) secret set K: nothing written"),
        "{err}"
    );
    assert!(err.contains("onepassword conflict"), "{err}");
}

/// Why: #14103 — the daemon's conflict answer carries
/// `reconciliation_needed`, which outranks the conflict: exit 4.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_reconciliation_needed_exits_4() {
    let rows = json!([
        { "backend": "keychain", "outcome": "skipped" },
        { "backend": "onepassword", "outcome": "conflict", "reason": "reconciliation_needed" },
    ]);
    let outcome = set_with(set_answer("stopped", rows, true), &[]).await;
    assert_eq!(outcome.exit, exit::RECONCILIATION_NEEDED);
    assert!(
        outcome.err().contains("reconcile by hand"),
        "{}",
        outcome.err()
    );
}

/// Why: #14103 — one store written and one failed is not a success: no
/// confirmation line, exit 5, and the summary counts the stores.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_mirrored_partial_failure_exits_5_and_not_success_line() {
    let rows = json!([
        { "backend": "keychain", "outcome": "saved" },
        { "backend": "onepassword", "outcome": "failed", "reason": "timeout" },
    ]);
    let outcome = set_with(set_answer("new", rows, false), &[]).await;
    assert_eq!(outcome.exit, exit::FAILED);
    assert_eq!(
        outcome.out,
        "keychain     saved\nonepassword  failed (timeout)\n"
    );
    let err = outcome.err();
    assert!(
        err.contains("secret set K: stored in 1 of 2 stores; onepassword failed (timeout)"),
        "{err}"
    );
}

/// Why: #14103 — a stopped set with no failed or conflicting store is
/// exit 6, never "stored".
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_stopped_prints_stopped_not_stored_exit_6() {
    let rows = json!([
        { "backend": "keychain", "outcome": "skipped" },
        { "backend": "onepassword", "outcome": "skipped" },
    ]);
    let outcome = set_with(set_answer("stopped", rows, false), &[]).await;
    assert_eq!(outcome.exit, exit::STOPPED);
    assert!(!outcome.out.contains("stored"), "{}", outcome.out);
    assert!(
        outcome
            .err()
            .contains("(stopped) secret set K: nothing written"),
        "{}",
        outcome.err()
    );
}

/// Why: #14103 — bridge scripts branch on the codes and their precedence
/// 4, 5, 3, 6, asserted on the rule and on `set --help`.
/// Test: itself.
#[test]
fn set_exit_precedence_is_4_5_3_6() {
    let row = |store: &str, outcome: &str| json!({ "backend": store, "outcome": outcome });
    let cases = [
        // (outcome, rows, reconciliation_needed, exit)
        (
            "stopped",
            json!([row("keychain", "failed"), row("onepassword", "conflict")]),
            true,
            4,
        ),
        (
            "stopped",
            json!([row("keychain", "failed"), row("onepassword", "conflict")]),
            false,
            5,
        ),
        (
            "stopped",
            json!([row("keychain", "skipped"), row("onepassword", "conflict")]),
            false,
            3,
        ),
        (
            "stopped",
            json!([row("keychain", "skipped"), row("onepassword", "skipped")]),
            false,
            6,
        ),
        (
            "new",
            json!([row("keychain", "saved"), row("onepassword", "skipped")]),
            false,
            5,
        ),
        (
            "new",
            json!([row("keychain", "saved"), row("onepassword", "saved")]),
            false,
            0,
        ),
        (
            "updated",
            json!([
                row("keychain", "updated"),
                row("onepassword", "exists_same")
            ]),
            false,
            0,
        ),
        ("new", json!([]), false, 0),
    ];
    for (outcome, rows, reconcile, code) in cases {
        let answer = set_answer(outcome, rows.clone(), reconcile);
        let response: trusty_secrets::api::methods::SetResponse =
            serde_json::from_value(answer["result"].clone()).expect("a SetResponse");
        assert_eq!(
            set_render::exit_for(&response),
            code,
            "{outcome} {rows} {reconcile}"
        );
    }
    let help = help_of(&["set"]);
    for line in [
        "0  every store confirmed",
        "3  a store holds a different value",
        "4  reconciliation_needed",
        "5  a store failed",
        "6  stopped",
        "1  client or daemon error",
        "2  usage error",
        "the first of 4, 5, 3, 6 wins",
    ] {
        assert!(help.contains(line), "set --help lacks {line:?}:\n{help}");
    }
}

/// Why: #14103 bridge contract — `--json` is one object with exactly the
/// ruled fields, wire names, and no mask or value.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_json_shape_matches_contract() {
    let rows = json!([
        { "backend": "keychain", "outcome": "saved" },
        { "backend": "onepassword", "outcome": "failed", "reason": "locked" },
    ]);
    let outcome = set_with(set_answer("new", rows.clone(), true), &["--json"]).await;
    assert_eq!(outcome.exit, exit::RECONCILIATION_NEEDED);
    let object: Value = serde_json::from_str(outcome.out.trim()).expect("one JSON object");
    assert_eq!(
        object,
        json!({
            "key": "K",
            "ok": false,
            "outcome": "new",
            "reconciliation_needed": true,
            "exit": 4,
            "backends": rows,
        })
    );
    for leak in [HEAD, END, "chars]"] {
        assert!(!outcome.out.contains(leak), "{}", outcome.out);
    }
}

/// Why: #14103 — a single-store daemon answer prints the pre-#14103 line.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_single_store_output_unchanged() {
    let h = harness().await;
    let outcome = run(&h, VALUE, &["set", "K"]).await;
    assert_eq!(outcome.err, None);
    assert_eq!(outcome.exit, exit::OK);
    assert_eq!(outcome.out, format!("(new) secret set K: {}\n", masked()));
}

/// Why: #14103 — `import` over a mirrored daemon must not count a stopped
/// set as imported.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_counts_a_stopped_mirrored_set_as_failed() {
    let fx = fake(vec![(method::SET, stopped_unavailable())]).await;
    let path = fx.tmp.path().join("a.env");
    std::fs::write(&path, format!("A={VALUE}\n")).expect("write env file");
    let path = path.to_str().expect("utf-8 path");
    let outcome = fx.run("", &["import", path]).await;
    assert_eq!(outcome.exit, exit::ERROR);
    assert!(
        outcome.out.contains(
            "failed A: (stopped) secret set A: nothing written; onepassword failed (unavailable)"
        ),
        "{}",
        outcome.out
    );
    assert!(
        outcome.out.contains("0 imported, 0 skipped, 1 failed"),
        "{}",
        outcome.out
    );
}

/// The preview the vault tests start from: one missing, one present row.
fn preview_answer() -> Value {
    ok(json!({
        "preview_id": "abc123",
        "rows": [
            { "vault": PROJECT_VAULT, "status": "missing", "item_count": 0 },
            { "vault": OWNER_VAULT, "status": "present", "item_count": 3 },
        ],
    }))
}

/// An apply answer with one row for the project vault.
fn apply_answer(result: &str, reason: Option<&str>) -> Value {
    let mut row = json!({ "vault": PROJECT_VAULT, "result": result });
    if let Some(reason) = reason {
        row["reason"] = json!(reason);
    }
    ok(json!({ "preview_id": "abc123", "rows": [row] }))
}

/// `vault-apply` of the project vault from preview `abc123`, plus `extra`.
const APPLY: [&str; 5] = [
    "vault-apply",
    "--preview-id",
    "abc123",
    "--vault",
    PROJECT_VAULT,
];

/// `APPLY` followed by `extra`.
fn apply_args<'a>(extra: &[&'a str]) -> Vec<&'a str> {
    APPLY.into_iter().chain(extra.iter().copied()).collect()
}

/// Why: #14103 — both vault verbs parse with their flags; `vault-apply`
/// needs a preview id and at least one `--vault`, and has no "all".
/// Test: itself.
#[test]
fn cli_parses_vault_preview_and_apply() {
    let parse = |args: Vec<&'static str>| {
        let argv: Vec<String> = ["tm", "secrets"]
            .into_iter()
            .chain(args)
            .map(str::to_owned)
            .collect();
        // #11431: the full `tm` parse needs a large stack.
        std::thread::Builder::new()
            .stack_size(PARSE_STACK_BYTES)
            .spawn(move || {
                Cli::try_parse_from(argv)
                    .map(|cli| matches!(cli.command, Some(Command::Secrets { .. })))
            })
            .expect("spawn the parse thread")
            .join()
            .expect("the parse thread")
    };
    for args in [
        vec!["vault-preview"],
        vec!["vault-preview", "--scope", "group", "--json"],
        apply_args(&["--yes"]),
        apply_args(&[
            "--vault",
            OWNER_VAULT,
            "--scope",
            "project",
            "--yes",
            "--json",
        ]),
        // Parses; the verb refuses it with exit 2.
        apply_args(&[]),
    ] {
        let secrets = parse(args.clone()).unwrap_or_else(|e| panic!("{args:?}: {e}"));
        assert!(secrets, "{args:?}");
    }
    for args in [
        vec!["vault-apply", "--preview-id", "abc123", "--yes"],
        vec!["vault-apply", "--vault", PROJECT_VAULT, "--yes"],
        vec!["vault-preview", "--scope", "all"],
    ] {
        assert!(parse(args.clone()).is_err(), "{args:?} parsed");
    }
    let preview = help_of(&["vault-preview"]);
    assert!(preview.contains("0  the preview was read"), "{preview}");
    let apply = help_of(&["vault-apply"]);
    for line in [
        "0  every selected vault was created",
        "5  a selected vault was not created",
        "1  client or daemon error",
        "2  usage error, including a missing --yes",
    ] {
        assert!(
            apply.contains(line),
            "vault-apply --help lacks {line:?}:\n{apply}"
        );
    }
}

/// Why: #14103 bridge contract — `vault-preview --json` gives the
/// `preview_id` that `vault-apply` sends back with exactly the named vault.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vault_preview_to_apply_contract() {
    let fx = fake(vec![
        (method::VAULT_PREVIEW, preview_answer()),
        (method::VAULT_APPLY, apply_answer("created", None)),
    ])
    .await;
    let preview = fx.run(VALUE, &["vault-preview", "--json"]).await;
    assert_eq!(preview.exit, exit::OK, "{:?}", preview.err);
    let object: Value = serde_json::from_str(preview.out.trim()).expect("one JSON object");
    assert_eq!(object, preview_answer()["result"]);
    let id = object["preview_id"].as_str().expect("a preview_id");

    let human = fx
        .run(VALUE, &["vault-preview", "--scope", "project"])
        .await;
    assert_eq!(
        human.out,
        format!(
            "preview abc123\n{PROJECT_VAULT}  missing  0 items\n{OWNER_VAULT}  present  3 items\n\
             create with: tm secrets vault-apply --preview-id abc123 --vault <NAME> --yes\n"
        )
    );

    let args = [
        "vault-apply",
        "--preview-id",
        id,
        "--vault",
        PROJECT_VAULT,
        "--yes",
        "--json",
    ];
    let applied = fx.run(VALUE, &args).await;
    assert_eq!(applied.exit, exit::OK, "{:?}", applied.err);
    let object: Value = serde_json::from_str(applied.out.trim()).expect("one JSON object");
    assert_eq!(
        object,
        json!({
            "preview_id": "abc123",
            "ok": true,
            "rows": [{ "vault": PROJECT_VAULT, "result": "created" }],
        })
    );
    assert_eq!(
        fx.methods(),
        [
            method::VAULT_PREVIEW,
            method::VAULT_PREVIEW,
            method::VAULT_APPLY
        ]
    );
    let requests = fx.requests.lock().expect("requests");
    assert_eq!(requests[0]["params"]["scope"], Value::Null);
    assert_eq!(requests[1]["params"]["scope"], json!("project"));
    let sent = &requests[2]["params"];
    assert_eq!(sent["preview_id"], json!("abc123"));
    assert_eq!(sent["vaults"], json!([PROJECT_VAULT]));
    assert_eq!(sent["confirm"], json!(true));
}

/// Why: #14103 — an apply whose preview went stale created nothing: exit 5
/// with the row's `stale_preview` reason.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vault_apply_stale_preview_exits_5_with_stale_preview_reason() {
    let answer = apply_answer("not_created", Some("stale_preview"));
    let fx = fake(vec![(method::VAULT_APPLY, answer)]).await;
    let outcome = fx.run(VALUE, &apply_args(&["--yes"])).await;
    assert_eq!(outcome.exit, exit::FAILED);
    assert_eq!(
        outcome.out,
        format!("{PROJECT_VAULT}  not_created (stale_preview)\n")
    );
    assert!(
        outcome
            .err()
            .contains("1 of 1 selected vault(s) not created"),
        "{}",
        outcome.err()
    );
}

/// Why: #14103 — without `--yes` nothing reaches the daemon: exit 2.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vault_apply_without_yes_exits_2_and_calls_nothing() {
    let fx = fake(vec![(method::VAULT_APPLY, apply_answer("created", None))]).await;
    let outcome = fx.run(VALUE, &apply_args(&[])).await;
    assert_eq!(outcome.exit, exit::USAGE);
    assert!(
        outcome.err().contains("--yes is required"),
        "{}",
        outcome.err()
    );
    assert_eq!(outcome.out, "");
    assert!(fx.methods().is_empty(), "{:?}", fx.methods());
}

/// Why: #14103 — the daemon refuses an apply while `vault_apply` is off in
/// the machine config; that is a daemon error, exit 1.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vault_apply_refused_without_machine_flag_exits_1() {
    let refusal = json!({ "error": {
        "code": -32078,
        "message": "this backend is not enabled",
        "data": { "kind": "backend_not_enabled" },
    }});
    let fx = fake(vec![(method::VAULT_APPLY, refusal)]).await;
    let outcome = fx.run(VALUE, &apply_args(&["--yes", "--json"])).await;
    assert_eq!(outcome.exit, exit::ERROR);
    assert_eq!(outcome.out, "");
    assert!(outcome.err().contains("not enabled"), "{}", outcome.err());
    assert_eq!(fx.methods(), [method::VAULT_APPLY]);
}

/// Why: #14103 — no vault verb output, and no `set --json` object, carries
/// any part of a value or its mask.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_vault_output_is_free_of_secret_values() {
    let rows = json!([
        { "backend": "keychain", "outcome": "saved" },
        { "backend": "onepassword", "outcome": "saved" },
    ]);
    let fx = fake(vec![
        (method::VAULT_PREVIEW, preview_answer()),
        (
            method::VAULT_APPLY,
            apply_answer("failed", Some("create_failed")),
        ),
        (method::SET, set_answer("new", rows, false)),
    ])
    .await;
    let runs: [&[&str]; 5] = [
        &["vault-preview"],
        &["vault-preview", "--json"],
        &APPLY,
        &[
            "vault-apply",
            "--preview-id",
            "abc123",
            "--vault",
            PROJECT_VAULT,
            "--yes",
        ],
        &["set", "K", "--json"],
    ];
    for args in runs {
        let outcome = fx.run(VALUE, args).await;
        let text = format!("{}\n{}", outcome.out, outcome.err.as_deref().unwrap_or(""));
        for leak in [HEAD, END, MIDDLE, VALUE] {
            assert!(!text.contains(leak), "{args:?} printed {leak:?}: {text}");
        }
    }
}
