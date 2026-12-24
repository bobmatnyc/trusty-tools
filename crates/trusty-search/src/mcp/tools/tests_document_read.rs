//! `document_read` (#13630): the pinned-index scope check, the
//! trusty-summarizer child it runs, and the `reader_unavailable` fallback.
//!
//! Why: a read must never leave the session's own index — not through an
//! explicit `index_id`, a `..`, or a symlink — and a missing reader must say
//! so rather than look like a document or take Search down with it.
//! What: a recording mock daemon answers `search.index.status` with each
//! index's roots; a shell script stands in for `trusty-summarizer`, logging
//! its arguments, so each test can tell whether the reader ran at all.
//! Test: this file.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::test_daemon::{last_params, methods, recording_daemon, refusal, MockDaemon};
use super::tests::req;
use super::{error_codes, McpServer};

/// Two throwaway indexes, `a` and `b`, each with one document, and a
/// stand-in reader that logs its arguments.
struct Fixture {
    tmp: tempfile::TempDir,
    reader: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        for index in ["a", "b"] {
            let root = tmp.path().join(index);
            std::fs::create_dir(&root).expect("root");
            std::fs::write(root.join("doc.md"), "# Doc\n\ntext\n").expect("doc");
        }
        let reader = script(
            tmp.path(),
            "reader",
            &format!(
                "printf '%s\\n' \"$@\" > '{}'\n\
                 for a; do last=$a; done\n\
                 printf '{{\"form\":\"full\",\"path\":\"%s\",\"title\":\"Doc\",\"hash\":\"sha256:0\",\
                 \"tokens_est\":3,\"full_max_tokens\":8000,\"text\":\"text\",\"elapsed_ms\":1}}\\n' \"$last\"\n",
                tmp.path().join("args").display()
            ),
        );
        Fixture { tmp, reader }
    }

    fn root(&self, index: &str) -> PathBuf {
        self.tmp.path().join(index)
    }

    /// The reader's arguments, or `None` when it never ran.
    fn reader_args(&self) -> Option<Vec<String>> {
        let text = std::fs::read_to_string(self.tmp.path().join("args")).ok()?;
        Some(text.lines().map(str::to_string).collect())
    }

    /// A mock daemon whose index `id`'s status names its root, and whose
    /// `search.index.file.status` holds only that root's `doc.md` (by real
    /// path), the way a gitignored or excluded file is absent from an index.
    async fn daemon(&self) -> (MockDaemon, super::test_daemon::Calls) {
        let roots: Vec<(String, String, String)> = ["a", "b"]
            .iter()
            .map(|i| {
                let held = self.root(i).join("doc.md").canonicalize().expect("real");
                (
                    i.to_string(),
                    self.root(i).display().to_string(),
                    held.display().to_string(),
                )
            })
            .collect();
        recording_daemon(move |method, params| {
            let id = params["index_id"].as_str().unwrap_or_default();
            match (method, roots.iter().find(|(i, _, _)| i == id)) {
                ("search.index.status", Some((_, root, _))) => {
                    Ok(json!({ "index_id": id, "root_path": root, "roots": [root] }))
                }
                ("search.index.file.status", Some((_, _, held))) => {
                    let path = params["body"]["path"].as_str().unwrap_or_default();
                    let present = path == held;
                    Ok(json!({
                        "index_id": id,
                        "path": path,
                        "present": present,
                        "chunk_count": usize::from(present),
                    }))
                }
                _ => Ok(json!({})),
            }
        })
        .await
    }

    fn server(&self, daemon: &MockDaemon, pin: Option<&str>, reader: &Path) -> McpServer {
        let server = daemon.server().with_summarizer_bin(reader);
        match pin {
            Some(p) => server.with_pinned_index(p),
            None => server,
        }
    }
}

/// Writes an executable `#!/bin/sh` script.
fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}")).expect("script");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

/// The tool's JSON answer, or the error message.
async fn read(server: &McpServer, args: Value) -> Result<Value, String> {
    let resp = server.dispatch(req("document_read", args)).await;
    if let Some(e) = resp.error {
        assert_eq!(e.code, error_codes::INVALID_PARAMS, "{}", e.message);
        return Err(e.message);
    }
    let result = resp.result.expect("a result");
    let text = result["content"][0]["text"].as_str().expect("text content");
    Ok(serde_json::from_str(text).expect("JSON body"))
}

#[tokio::test]
async fn reads_a_document_in_the_pinned_index() {
    let f = Fixture::new();
    let (daemon, calls) = f.daemon().await;
    let server = f.server(&daemon, Some("a"), &f.reader);
    let real = f.root("a").join("doc.md").canonicalize().expect("real");
    // Relative to the index's root, and absolute.
    for path in ["doc.md".to_string(), real.display().to_string()] {
        let got = read(&server, json!({ "path": path })).await.expect("read");
        assert_eq!(got["form"], "full");
        assert_eq!(got["path"], real.display().to_string());
    }
    let args = f.reader_args().expect("the reader ran");
    assert_eq!(
        args,
        [
            "open".to_string(),
            "--root".into(),
            f.root("a").display().to_string(),
            real.display().to_string()
        ]
    );
    assert_eq!(methods(&calls)[0], "search.index.status");
    // The pin named explicitly is the same scope.
    read(
        &server,
        json!({ "path": "doc.md", "index_id": "a", "cached_only": true }),
    )
    .await
    .expect("read");
    assert!(f
        .reader_args()
        .expect("ran")
        .contains(&"--cached-only".into()));
}

#[tokio::test]
async fn no_pin_is_refused() {
    let f = Fixture::new();
    let (daemon, calls) = f.daemon().await;
    let server = f.server(&daemon, None, &f.reader);
    for args in [
        json!({ "path": f.root("a").join("doc.md") }),
        json!({ "path": f.root("a").join("doc.md"), "index_id": "a" }),
    ] {
        let e = read(&server, args).await.expect_err("an unpinned read");
        assert!(e.contains("pinned to no index"), "{e}");
    }
    assert!(f.reader_args().is_none(), "the reader ran");
    assert!(methods(&calls).is_empty());
}

/// #13630 (critic HIGH): a `cached_only` that is not a JSON bool was read as
/// `false`, so `"true"` ran a model inside a chat turn. It is refused, and
/// the reader never runs.
#[tokio::test]
async fn a_cached_only_that_is_not_a_bool_is_refused() {
    let f = Fixture::new();
    let (daemon, _calls) = f.daemon().await;
    let server = f.server(&daemon, Some("a"), &f.reader);
    for bad in [json!("true"), json!(1), Value::Null] {
        let e = read(&server, json!({ "path": "doc.md", "cached_only": bad }))
            .await
            .expect_err("a non-bool cached_only was accepted");
        assert!(e.contains("cached_only must be a boolean"), "{e}");
    }
    assert!(f.reader_args().is_none(), "the reader ran");
}

/// Owner acceptance note: a read from the other index is refused, even after
/// that index's summary cache is warm. The refusal comes before the reader
/// runs, so no cache state of index `b` can matter.
#[tokio::test]
async fn another_index_id_is_refused_even_when_warm() {
    let f = Fixture::new();
    let (daemon, calls) = f.daemon().await;
    // Warm index b: its own pinned session reads its document.
    let b = f.server(&daemon, Some("b"), &f.reader);
    read(&b, json!({ "path": "doc.md" }))
        .await
        .expect("b's own read");
    std::fs::remove_file(f.tmp.path().join("args")).expect("reset");
    // #13630: b's own read also asks whether b holds the file; count from here.
    let warmed = methods(&calls).len();
    let a = f.server(&daemon, Some("a"), &f.reader);
    let e = read(&a, json!({ "path": "doc.md", "index_id": "b" }))
        .await
        .expect_err("index b from a session pinned to a");
    assert!(e.contains("not this session's pinned index 'a'"), "{e}");
    // No parent fallback: b's absolute path is outside a's roots.
    let e = read(&a, json!({ "path": f.root("b").join("doc.md") }))
        .await
        .expect_err("b's document from a");
    assert!(e.contains("outside the index's roots"), "{e}");
    assert!(f.reader_args().is_none(), "the reader ran");
    assert!(methods(&calls)[warmed..]
        .iter()
        .all(|m| m == "search.index.status"));
}

#[tokio::test]
async fn paths_outside_the_index_are_refused_symlinks_included() {
    let f = Fixture::new();
    let (daemon, _calls) = f.daemon().await;
    let server = f.server(&daemon, Some("a"), &f.reader);
    let secret = f.tmp.path().join("secret.md");
    std::fs::write(&secret, "secret").expect("secret");
    std::os::unix::fs::symlink(&secret, f.root("a").join("link.md")).expect("link");
    for path in [
        "link.md".to_string(),
        "../secret.md".to_string(),
        secret.display().to_string(),
    ] {
        let e = read(&server, json!({ "path": path }))
            .await
            .expect_err("an escape");
        assert!(e.contains("outside the index's roots"), "{path}: {e}");
    }
    assert!(f.reader_args().is_none(), "the reader ran");
}

/// #13630 (critic HIGH): a file under the pinned index's root that the index
/// does not hold (gitignored, glob-excluded, or never indexed) is refused
/// before the reader runs. The index is asked about the real path, so a
/// symlink or `..` form reaches no more than the plain path does.
#[tokio::test]
async fn a_file_the_index_does_not_hold_is_refused() {
    let f = Fixture::new();
    let (daemon, calls) = f.daemon().await;
    let server = f.server(&daemon, Some("a"), &f.reader);
    let a = f.root("a");
    std::fs::write(a.join(".env.local"), "TOKEN=x\n").expect("env");
    std::fs::create_dir(a.join(".git")).expect(".git");
    std::fs::write(a.join(".git").join("config"), "[core]\n").expect("config");
    std::fs::write(a.join("notes.md"), "# never indexed\n").expect("notes");
    std::fs::create_dir(a.join("sub")).expect("sub");
    std::os::unix::fs::symlink(a.join(".env.local"), a.join("alias.md")).expect("link");
    let env_real = a.join(".env.local").canonicalize().expect("real");
    for path in [
        ".env.local".to_string(),
        env_real.display().to_string(),
        ".git/config".to_string(),
        "notes.md".to_string(),
        "alias.md".to_string(),
        "sub/../.env.local".to_string(),
    ] {
        let e = read(&server, json!({ "path": path }))
            .await
            .expect_err("a file the index does not hold was served");
        assert!(e.contains("is not in index 'a'"), "{path}: {e}");
    }
    assert!(f.reader_args().is_none(), "the reader ran");
    // The last form, `sub/../.env.local`, was asked about by its real path.
    let asked = last_params(&calls, "search.index.file.status").expect("the index was asked");
    assert_eq!(
        asked,
        json!({ "index_id": "a", "body": { "path": env_real.display().to_string() } })
    );
}

/// #13630: a membership lookup that fails, or answers without `present`,
/// refuses the read; it never falls through to an unchecked read.
#[tokio::test]
async fn a_failed_membership_lookup_refuses_the_read() {
    let f = Fixture::new();
    let root = f.root("a").display().to_string();
    let (daemon, calls) = recording_daemon(move |method, _params| match method {
        "search.index.status" => Ok(json!({ "index_id": "a", "root_path": root, "roots": [root] })),
        _ => Err(refusal(
            500,
            &json!({ "error": "file_status_failed", "message": "corpus read failed" }),
        )),
    })
    .await;
    let server = f.server(&daemon, Some("a"), &f.reader);
    let resp = server
        .dispatch(req("document_read", json!({ "path": "doc.md" })))
        .await;
    assert!(resp.result.is_none(), "{:?}", resp.result);
    assert!(resp.error.is_some(), "a failed lookup answered no error");
    assert_eq!(
        methods(&calls),
        ["search.index.status", "search.index.file.status"]
    );
    // A reply with no `present` is no proof the index holds the file.
    let root = f.root("a").display().to_string();
    let (daemon, _calls) = recording_daemon(move |method, _params| match method {
        "search.index.status" => Ok(json!({ "index_id": "a", "root_path": root, "roots": [root] })),
        _ => Ok(json!({})),
    })
    .await;
    let server = f.server(&daemon, Some("a"), &f.reader);
    let e = read(&server, json!({ "path": "doc.md" }))
        .await
        .expect_err("a lookup with no answer was treated as held");
    assert!(e.contains("is not in index 'a'"), "{e}");
    assert!(f.reader_args().is_none(), "the reader ran");
}

/// #13630 (Architect 13:45Z): a symlink is served only when its resolved
/// target is inside the pinned index's own root: a link to an in-root
/// target is read as that target; a link out of the tree, or into another
/// index's root, is refused before the reader runs.
#[tokio::test]
async fn symlinks_are_served_only_into_the_same_index_root() {
    let f = Fixture::new();
    let (daemon, _calls) = f.daemon().await;
    let server = f.server(&daemon, Some("a"), &f.reader);
    let outside = f.tmp.path().join("outside.md");
    std::fs::write(&outside, "outside").expect("outside");
    let a = f.root("a");
    std::os::unix::fs::symlink(a.join("doc.md"), a.join("to-in.md")).expect("link");
    std::os::unix::fs::symlink(&outside, a.join("to-out.md")).expect("link");
    std::os::unix::fs::symlink(f.root("b").join("doc.md"), a.join("to-b.md")).expect("link");
    for path in ["to-out.md", "to-b.md"] {
        let e = read(&server, json!({ "path": path }))
            .await
            .expect_err("an escape");
        assert!(e.contains("outside the index's roots"), "{path}: {e}");
    }
    assert!(f.reader_args().is_none(), "the reader ran");
    let real = a.join("doc.md").canonicalize().expect("real");
    let got = read(&server, json!({ "path": "to-in.md" }))
        .await
        .expect("an in-root link is served");
    assert_eq!(got["path"], real.display().to_string());
    let args = f.reader_args().expect("the reader ran");
    assert_eq!(args.last(), Some(&real.display().to_string()));
}

/// Fail-open check: with no reader the answer is `reader_unavailable`, never
/// an empty document or a silent success, and Search goes on serving.
#[tokio::test]
async fn a_missing_reader_is_reader_unavailable_and_search_keeps_working() {
    let f = Fixture::new();
    let (daemon, _calls) = f.daemon().await;
    let missing = f.tmp.path().join("no-such-trusty-summarizer");
    let server = f.server(&daemon, Some("a"), &missing);
    let got = read(&server, json!({ "path": "doc.md" }))
        .await
        .expect("an answer");
    assert_eq!(got["form"], "reader_unavailable");
    assert_eq!(got["reason"]["kind"], "reader_missing");
    for key in ["path", "title", "hash", "tokens_est"] {
        assert!(got.get(key).is_some(), "{key}: {got}");
    }
    assert!(got.get("text").is_none() && got.get("summary").is_none());
    let status = server.dispatch(req("index_status", json!({}))).await;
    assert!(status.error.is_none(), "{:?}", status.error);
}

/// Fail-open check: a reader that crashes or prints no read result is
/// `reader_unavailable`; the reader's own refusal stays a refusal.
#[tokio::test]
async fn a_reader_that_answers_badly_is_reader_unavailable() {
    let f = Fixture::new();
    let (daemon, _calls) = f.daemon().await;
    let broken = script(
        f.tmp.path(),
        "broken",
        "echo 'panicked at x' >&2\necho garbage\nexit 101\n",
    );
    let server = f.server(&daemon, Some("a"), &broken);
    let got = read(&server, json!({ "path": "doc.md" }))
        .await
        .expect("an answer");
    assert_eq!(got["form"], "reader_unavailable");
    assert_eq!(got["reason"]["kind"], "reader_failed");
    assert!(
        got["reason"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("panicked at x"),
        "{got}"
    );
    let refusing = script(
        f.tmp.path(),
        "refusing",
        "echo '{\"path\":\"x\",\"error\":{\"kind\":\"outside_root\",\"message\":\"x is outside\"}}'\nexit 2\n",
    );
    let server = f.server(&daemon, Some("a"), &refusing);
    let e = read(&server, json!({ "path": "doc.md" }))
        .await
        .expect_err("a refusal");
    assert!(e.contains("outside_root"), "{e}");
}

#[tokio::test]
async fn a_slow_reader_times_out_as_reader_unavailable() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(tmp.path().join("doc.md"), "x").expect("doc");
    let slow = script(tmp.path(), "slow", "exec sleep 30\n");
    let real = tmp.path().join("doc.md").canonicalize().expect("real");
    let limit = std::time::Duration::from_millis(300);
    let got = super::document_read::run_reader(&slow, &[], &real, false, limit)
        .await
        .expect("an answer");
    assert_eq!(got["form"], "reader_unavailable");
    assert_eq!(got["reason"]["kind"], "reader_timeout");
}
