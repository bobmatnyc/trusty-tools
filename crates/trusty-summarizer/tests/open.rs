//! `open`, the one document read call (#13630): each acceptance criterion
//! of the issue, through the library and through the CLI.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use serde_json::Value;
use trusty_summarizer::open::{Form, OpenOptions, ReadResult, Reader, check_roots};
use trusty_summarizer::{
    BackendRegistry, Config, Converters, InferenceBackend, InferenceRequest, InferenceResponse,
    Result, Usage,
};

/// A model stand-in that counts its calls and takes `delay` per call.
struct SlowCounter {
    calls: Arc<AtomicUsize>,
    delay: Duration,
}

impl InferenceBackend for SlowCounter {
    fn complete(&self, request: &InferenceRequest) -> Result<InferenceResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        Ok(InferenceResponse {
            text: format!("MODEL summary of {} chars", request.input.chars().count()),
            usage: Usage::default(),
            latency: self.delay,
        })
    }
}

/// A reader whose summary backend is `SlowCounter`, cache under `dir`,
/// limit `limit` tokens.
fn reader(dir: &Path, calls: &Arc<AtomicUsize>, delay: Duration, limit: usize) -> Reader {
    let mut registry = BackendRegistry::with_builtins();
    let counter = Arc::clone(calls);
    registry
        .register_inference("test-slow", move |_| {
            Ok(Arc::new(SlowCounter {
                calls: Arc::clone(&counter),
                delay,
            }) as Arc<dyn InferenceBackend>)
        })
        .unwrap();
    let mut config = Config::default();
    config.summary.backend = "test-slow".into();
    config.cache.dir = Some(dir.join("cache"));
    config.read.full_max_tokens = limit;
    Reader::new(config, registry, Converters::with_builtins()).unwrap()
}

/// A Markdown document of `sections` headed sections.
fn document(dir: &Path, name: &str, sections: usize) -> PathBuf {
    let mut text = String::new();
    for i in 1..=sections {
        text += &format!(
            "# Section {i}\n\nThe protocol sends frame {i} to the server, which answers it.\n\n"
        );
    }
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    path
}

fn no_queue(_: &Path) -> std::io::Result<()> {
    panic!("no build may be queued here")
}

/// #13630: a spawn seam that fails, for the `queue()` error arm.
fn failing_queue(_: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other("spawn refused by the test"))
}

/// A model stand-in that always fails.
struct Failing;

impl InferenceBackend for Failing {
    fn complete(&self, _: &InferenceRequest) -> Result<InferenceResponse> {
        Err(trusty_summarizer::Error::Backend {
            backend: "test-fail".into(),
            message: "the test backend is down".into(),
            usage: None,
        })
    }
}

/// An API key variable no test sets.
const UNSET_KEY: &str = "TRUSTY_SUMMARIZER_TEST_13630_UNSET_KEY";

/// A reader whose summary backend always fails, cache under `dir`, limit 50
/// tokens.
fn failing_reader(dir: &Path) -> Reader {
    let mut registry = BackendRegistry::with_builtins();
    registry
        .register_inference("test-fail", |_| {
            Ok(Arc::new(Failing) as Arc<dyn InferenceBackend>)
        })
        .unwrap();
    let mut config = Config::default();
    config.summary.backend = "test-fail".into();
    config.cache.dir = Some(dir.join("cache"));
    config.read.full_max_tokens = 50;
    Reader::new(config, registry, Converters::with_builtins()).unwrap()
}

/// #13630: the counting `reader`, with its backend naming [`UNSET_KEY`] as
/// its `api_key_env`, so a model call would show in `calls`.
fn counting_no_key_reader(dir: &Path, calls: &Arc<AtomicUsize>) -> Reader {
    let mut registry = BackendRegistry::with_builtins();
    let counter = Arc::clone(calls);
    registry
        .register_inference("test-slow", move |_| {
            Ok(Arc::new(SlowCounter {
                calls: Arc::clone(&counter),
                delay: Duration::ZERO,
            }) as Arc<dyn InferenceBackend>)
        })
        .unwrap();
    let mut config = Config::default();
    config.summary.backend = "test-slow".into();
    config.cache.dir = Some(dir.join("cache"));
    config.read.full_max_tokens = 50;
    let mut options = toml::Table::new();
    options.insert("api_key_env".into(), UNSET_KEY.into());
    config.backends.insert("test-slow".into(), options);
    Reader::new(config, registry, Converters::with_builtins()).unwrap()
}

/// A reader whose remote backend's key variable is unset, cache under `dir`,
/// limit 50 tokens.
fn no_key_reader(dir: &Path) -> Reader {
    let toml = format!(
        "[summary]\nbackend = \"remote\"\n[cache]\ndir = \"{}\"\n[read]\nfull_max_tokens = 50\n\
         [backends.remote]\ntype = \"openai\"\nbase_url = \"http://127.0.0.1:9/v1\"\n\
         model = \"m\"\napi_key_env = \"{UNSET_KEY}\"\n",
        dir.join("cache").display()
    );
    let path = dir.join("config.toml");
    std::fs::write(&path, toml).unwrap();
    let (config, _) = Config::load(Some(&path)).unwrap();
    Reader::new(
        config,
        BackendRegistry::with_builtins(),
        Converters::with_builtins(),
    )
    .unwrap()
}

fn chat() -> OpenOptions {
    OpenOptions {
        cached_only: true,
        ..OpenOptions::default()
    }
}

#[test]
fn small_document_is_full_text_with_no_model_call() {
    let tmp = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let r = reader(tmp.path(), &calls, Duration::ZERO, 8_000);
    let doc = document(tmp.path(), "small.md", 3);
    let got = r.open(&doc, &OpenOptions::default(), &no_queue).unwrap();
    assert_eq!(got.form, Form::Full);
    assert_eq!(
        got.text.as_deref(),
        Some(std::fs::read_to_string(&doc).unwrap().as_str())
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "a small read called a model"
    );
    // Every result carries path, title, content hash and token count.
    assert_eq!(got.path, doc.canonicalize().unwrap().display().to_string());
    assert_eq!(got.title.as_deref(), Some("Section 1"));
    assert!(got.hash.as_deref().unwrap().starts_with("sha256:"));
    assert!(got.tokens_est.unwrap() > 0);
    // #13630: single 8,000 limit (D7s)
    assert_eq!(got.full_max_tokens, 8_000);
    assert!(got.summary.is_none() && got.outline.is_none());
}

#[test]
fn large_document_returns_summary_and_outline_then_hits() {
    let tmp = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let r = reader(tmp.path(), &calls, Duration::ZERO, 50);
    let doc = document(tmp.path(), "large.md", 12);
    let first = r.open(&doc, &OpenOptions::default(), &no_queue).unwrap();
    assert_eq!(first.form, Form::Summary);
    assert!(
        first
            .summary
            .as_deref()
            .unwrap()
            .starts_with("MODEL summary")
    );
    let outline = first.outline.as_ref().unwrap();
    assert_eq!(outline.len(), 12);
    assert!(outline.iter().all(|e| e.lines.is_some()), "{outline:?}");
    assert!(first.text.is_none());
    let again = r.open(&doc, &OpenOptions::default(), &no_queue).unwrap();
    assert_eq!(again.summary, first.summary);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the second read missed the cache"
    );
}

/// Why: two agents opening one large document at once paid for two summaries.
/// What: two reads released together make exactly one model call, and both
/// get its summary.
/// Test: This is the test.
#[test]
fn simultaneous_reads_make_one_model_call() {
    let tmp = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let doc = document(tmp.path(), "large.md", 12);
    // Each reader is its own instance, as two processes would be.
    let readers: Vec<Reader> = (0..2)
        .map(|_| reader(tmp.path(), &calls, Duration::from_millis(400), 50))
        .collect();
    let barrier = Arc::new(Barrier::new(2));
    let results: Vec<ReadResult> = std::thread::scope(|s| {
        let handles: Vec<_> = readers
            .iter()
            .map(|r| {
                let (barrier, doc) = (Arc::clone(&barrier), doc.clone());
                s.spawn(move || {
                    barrier.wait();
                    r.open(&doc, &OpenOptions::default(), &no_queue).unwrap()
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "two reads, two model calls"
    );
    assert!(results.iter().all(|r| r.form == Form::Summary));
    assert_eq!(results[0].summary, results[1].summary);
}

#[test]
fn not_ready_returns_the_outline_and_queues_one_build() {
    let tmp = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let r = reader(tmp.path(), &calls, Duration::ZERO, 50);
    let doc = document(tmp.path(), "large.md", 12);
    let queued = AtomicUsize::new(0);
    let queue = |p: &Path| {
        assert_eq!(p, doc.canonicalize().unwrap());
        queued.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };
    let chat = OpenOptions {
        cached_only: true,
        ..OpenOptions::default()
    };
    let first = r.open(&doc, &chat, &queue).unwrap();
    assert_eq!(first.form, Form::NotReady);
    assert_eq!(first.build_queued, Some(true));
    assert_eq!(first.outline.as_ref().unwrap().len(), 12);
    assert!(first.summary.is_none() && first.text.is_none());
    let second = r.open(&doc, &chat, &queue).unwrap();
    assert_eq!(second.form, Form::NotReady);
    assert_eq!(second.build_queued, Some(false));
    assert_eq!(queued.load(Ordering::SeqCst), 1, "a build per read");
    assert_eq!(calls.load(Ordering::SeqCst), 0, "not_ready called a model");
    // The queued build (a plain read) fills the cache; chat then hits it.
    r.open(&doc, &OpenOptions::default(), &no_queue).unwrap();
    let ready = r.open(&doc, &chat, &queue).unwrap();
    assert_eq!(ready.form, Form::Summary);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(queued.load(Ordering::SeqCst), 1);
}

#[test]
fn an_edit_makes_one_new_summary_and_the_old_is_not_served() {
    let tmp = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let r = reader(tmp.path(), &calls, Duration::ZERO, 50);
    let doc = document(tmp.path(), "large.md", 12);
    let before = r.open(&doc, &OpenOptions::default(), &no_queue).unwrap();
    let mut text = std::fs::read_to_string(&doc).unwrap();
    text += "# Section 13\n\nAn added frame, with a longer answer than the others.\n";
    std::fs::write(&doc, text).unwrap();
    let after = r.open(&doc, &OpenOptions::default(), &no_queue).unwrap();
    assert_ne!(after.hash, before.hash);
    assert_ne!(after.summary, before.summary, "the old summary was served");
    assert_eq!(after.outline.as_ref().unwrap().len(), 13);
    let repeat = r.open(&doc, &OpenOptions::default(), &no_queue).unwrap();
    assert_eq!(repeat.summary, after.summary);
    assert_eq!(calls.load(Ordering::SeqCst), 2, "one new summary per edit");
}

/// Fail-open check: a build that fails (backend down) degrades to the
/// outline, and says so; it never reads as a summary.
#[test]
fn a_failed_build_gives_the_outline_alone_and_says_why() {
    let tmp = tempfile::tempdir().unwrap();
    let r = failing_reader(tmp.path());
    let doc = document(tmp.path(), "large.md", 12);
    let got = r.open(&doc, &OpenOptions::default(), &no_queue).unwrap();
    assert_eq!(got.form, Form::Outline);
    assert!(got.summary.is_none());
    assert_eq!(got.outline.as_ref().unwrap().len(), 12);
    let reason = got.reason.unwrap();
    assert_eq!(reason.kind, "backend_failed");
    assert!(
        reason.message.contains("test backend is down"),
        "{}",
        reason.message
    );
}

/// #13630 (Architect 13:45Z): a plain (non-chat) read with the backend's key
/// unset answers not_ready with reason no_api_key and the outline, makes no
/// model call and queues nothing; it never answers `outline`.
#[test]
fn a_plain_read_with_no_key_is_not_ready_with_no_model_call() {
    let tmp = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let r = counting_no_key_reader(tmp.path(), &calls);
    let doc = document(tmp.path(), "large.md", 12);
    for _ in 0..2 {
        let got = r.open(&doc, &OpenOptions::default(), &no_queue).unwrap();
        assert_eq!(got.form, Form::NotReady);
        assert_eq!(got.build_queued, Some(false));
        assert!(got.summary.is_none());
        assert_eq!(got.outline.as_ref().unwrap().len(), 12);
        let reason = got.reason.expect("a reason");
        // A second read is no_api_key too, not build_backoff: no build ran.
        assert_eq!(reason.kind, "no_api_key", "{}", reason.message);
        assert!(reason.message.contains(UNSET_KEY), "{}", reason.message);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0, "a model call was made");
    // The real openai backend with no key: the same answer, no build.
    let got = no_key_reader(tmp.path())
        .open(&doc, &OpenOptions::default(), &no_queue)
        .unwrap();
    assert_eq!(got.form, Form::NotReady);
    assert_eq!(got.reason.unwrap().kind, "no_api_key");
}

/// #13630 (critic MEDIUM, resource pileup): with no key a background child
/// can only fail, and its failure cleared the queued marker, so every chat
/// read spawned another. N chat reads with no key spawn no child.
#[test]
fn chat_reads_with_no_key_spawn_no_child() {
    let tmp = tempfile::tempdir().unwrap();
    let r = no_key_reader(tmp.path());
    let doc = document(tmp.path(), "large.md", 12);
    let spawned = AtomicUsize::new(0);
    let queue = |_: &Path| {
        spawned.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };
    for _ in 0..5 {
        let got = r.open(&doc, &chat(), &queue).unwrap();
        // #13630 (Architect 13:45Z): no key is not_ready, never outline.
        assert_eq!(got.form, Form::NotReady);
        assert_eq!(got.build_queued, Some(false));
        assert_eq!(got.outline.as_ref().unwrap().len(), 12);
        let reason = got.reason.expect("a reason");
        assert_eq!(reason.kind, "no_api_key", "{}", reason.message);
        assert!(reason.message.contains(UNSET_KEY));
    }
    assert_eq!(spawned.load(Ordering::SeqCst), 0, "a child was spawned");
}

/// #13630 (critic MEDIUM, fail-open): a spawn that fails is `queue_failed`
/// with its detail, never a bare `build_queued: false` that reads as
/// "already queued". The marker is cleared, so the next read queues.
#[test]
fn a_failed_spawn_is_queue_failed_with_its_detail() {
    let tmp = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let r = reader(tmp.path(), &calls, Duration::ZERO, 50);
    let doc = document(tmp.path(), "large.md", 12);
    let failed = r.open(&doc, &chat(), &failing_queue).unwrap();
    assert_eq!(failed.form, Form::NotReady);
    assert_eq!(failed.build_queued, Some(false));
    let reason = failed.reason.expect("a reason");
    assert_eq!(reason.kind, "queue_failed");
    assert!(
        reason.message.contains("spawn refused by the test"),
        "{}",
        reason.message
    );
    let ok = |_: &Path| Ok(());
    let queued = r.open(&doc, &chat(), &ok).unwrap();
    assert_eq!(queued.build_queued, Some(true));
    assert_eq!(queued.reason.unwrap().kind, "queued");
    let again = r.open(&doc, &chat(), &no_queue).unwrap();
    assert_eq!(again.build_queued, Some(false));
    assert_eq!(again.reason.unwrap().kind, "already_queued");
}

/// #13630 (critic MEDIUM, fail-open): a queued marker that cannot be written
/// is `queue_failed` with its detail, and nothing is spawned.
#[test]
fn a_failed_marker_is_queue_failed_with_its_detail() {
    let tmp = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let r = reader(tmp.path(), &calls, Duration::ZERO, 50);
    let doc = document(tmp.path(), "large.md", 12);
    // The seam: a file where the markers' directory must go.
    let v1 = tmp.path().join("cache").join("v1");
    std::fs::create_dir_all(&v1).unwrap();
    std::fs::write(v1.join("locks"), "not a directory").unwrap();
    let got = r.open(&doc, &chat(), &no_queue).unwrap();
    assert_eq!(got.form, Form::NotReady);
    assert_eq!(got.build_queued, Some(false));
    let reason = got.reason.expect("a reason");
    assert_eq!(reason.kind, "queue_failed");
    assert!(
        reason.message.contains("queued marker"),
        "{}",
        reason.message
    );
}

/// #13630 (critic MEDIUM, resource pileup): a background build that failed
/// for a reason other than a missing key starts a back-off; chat reads of the
/// same document version spawn no new child inside it.
#[test]
fn a_failed_build_is_not_respawned_inside_the_back_off() {
    let tmp = tempfile::tempdir().unwrap();
    let r = failing_reader(tmp.path());
    let doc = document(tmp.path(), "large.md", 12);
    let spawned = AtomicUsize::new(0);
    let queue = |_: &Path| {
        spawned.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };
    let first = r.open(&doc, &chat(), &queue).unwrap();
    assert_eq!(first.build_queued, Some(true));
    // The child: a plain read, whose build fails.
    let child = r.open(&doc, &OpenOptions::default(), &no_queue).unwrap();
    assert_eq!(child.form, Form::Outline);
    for _ in 0..3 {
        let got = r.open(&doc, &chat(), &queue).unwrap();
        assert_eq!(
            spawned.load(Ordering::SeqCst),
            1,
            "a failed build respawned"
        );
        assert_eq!(got.form, Form::NotReady);
        assert_eq!(got.build_queued, Some(false));
        let reason = got.reason.expect("a reason");
        assert_eq!(reason.kind, "build_backoff");
        assert!(
            reason.message.contains("test backend is down"),
            "{}",
            reason.message
        );
    }
}

/// #13630 (Architect 13:45Z): a symlink is served only when its resolved
/// target is inside the same index's root. `--root` carries only the read's
/// own index, so another index's root is outside like any other directory.
#[test]
fn symlinks_are_served_only_into_the_same_index_root() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("index-a");
    let other_index = tmp.path().join("index-b");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&other_index).unwrap();
    let in_root = document(&root, "in.md", 1);
    let outside = document(tmp.path(), "out.md", 1);
    let in_other = document(&other_index, "b.md", 1);
    let link = |name: &str, target: &Path| {
        let l = root.join(name);
        std::os::unix::fs::symlink(target, &l).unwrap();
        l
    };
    let to_in_root = link("to-in.md", &in_root);
    let to_outside = link("to-out.md", &outside);
    let to_other_index = link("to-b.md", &in_other);
    let roots = vec![root.clone()];
    // In-root link, in-root target: served, as its target's real path.
    let real = check_roots(&to_in_root, &roots).unwrap();
    assert_eq!(real, in_root.canonicalize().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let r = reader(tmp.path(), &calls, Duration::ZERO, 8_000);
    let opts = OpenOptions {
        roots,
        cached_only: false,
    };
    assert_eq!(
        r.open(&to_in_root, &opts, &no_queue).unwrap().form,
        Form::Full
    );
    // In-root link to an outside target, or to another index's root: refused.
    for l in [&to_outside, &to_other_index] {
        let e = r.open(l, &opts, &no_queue).unwrap_err();
        assert_eq!(e.kind(), "outside_root", "{}", l.display());
    }
}

#[test]
fn paths_outside_the_roots_are_refused_symlinks_included() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("index");
    std::fs::create_dir(&root).unwrap();
    let inside = document(&root, "in.md", 1);
    let outside = document(tmp.path(), "out.md", 1);
    let link = root.join("link.md");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let roots = vec![root.clone()];
    assert!(check_roots(&inside, &roots).is_ok());
    for path in [outside.clone(), link, root.join("../out.md")] {
        let e = check_roots(&path, &roots).unwrap_err();
        assert_eq!(e.kind(), "outside_root", "{}", path.display());
    }
    // A sibling directory sharing the root's name prefix is outside too.
    let sibling = tmp.path().join("index-other");
    std::fs::create_dir(&sibling).unwrap();
    let e = check_roots(&document(&sibling, "x.md", 1), &roots).unwrap_err();
    assert_eq!(e.kind(), "outside_root");
    // The reader refuses before it reads anything.
    let calls = Arc::new(AtomicUsize::new(0));
    let r = reader(tmp.path(), &calls, Duration::ZERO, 8_000);
    let opts = OpenOptions {
        roots,
        cached_only: false,
    };
    assert_eq!(
        r.open(&outside, &opts, &no_queue).unwrap_err().kind(),
        "outside_root"
    );
}

#[test]
fn reader_unavailable_is_its_own_form() {
    let r = ReadResult::reader_unavailable("/a/b.pdf", "reader_missing", "not on PATH");
    let v = serde_json::to_value(&r).unwrap();
    assert_eq!(v["form"], "reader_unavailable");
    for key in ["path", "title", "hash", "tokens_est"] {
        assert!(v.get(key).is_some(), "{key} missing: {v}");
    }
    assert_eq!(v["reason"]["kind"], "reader_missing");
}

/// The CLI: one JSON object, refusals exit 2, and a small read starts no
/// warm server.
#[test]
fn cli_open_serves_small_text_without_a_warm_server_and_refuses_outside_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let runtime = tmp.path().join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    std::fs::write(tmp.path().join("config.toml"), "").unwrap();
    let doc = document(tmp.path(), "small.md", 2);
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_trusty-summarizer"))
            .args(args)
            .env("TRUSTY_SUMMARIZER_CONFIG", tmp.path().join("config.toml"))
            .env("TRUSTY_SUMMARIZER_CACHE_DIR", tmp.path().join("cache"))
            .env("TRUSTY_SUMMARIZER_RUNTIME_DIR", &runtime)
            // #13629: no session, so no row reaches the operator's ledger.
            .env_remove(trusty_summarizer::savings::SESSION_ENV)
            .env(
                "TRUSTY_SUMMARIZER_USAGE_LOG",
                tmp.path().join("usage.jsonl"),
            )
            .output()
            .unwrap()
    };
    let out = run(&["open", doc.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["form"], "full");
    assert_eq!(v["full_max_tokens"], 8_000);
    assert!(v["elapsed_ms"].is_u64());
    assert_eq!(
        std::fs::read_dir(&runtime).unwrap().count(),
        0,
        "open started the warm server"
    );
    let other = tmp.path().join("elsewhere");
    std::fs::create_dir(&other).unwrap();
    let out = run(&[
        "open",
        "--root",
        other.to_str().unwrap(),
        doc.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(2));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["error"]["kind"], "outside_root");
    // `size` names the same limit.
    let out = run(&["size", doc.to_str().unwrap()]);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["full_max_tokens"], 8_000);
    assert_eq!(v["fits"], true);
}

/// A converter that returns fixed text for the `pdf` format.
struct FakePdf(String);

impl trusty_summarizer::Converter for FakePdf {
    fn name(&self) -> &str {
        "fake-pdf"
    }
    fn convert(&self, _: &trusty_summarizer::ConvertInput<'_>) -> Result<String> {
        Ok(self.0.clone())
    }
}

/// Text of at least `target` estimated tokens, and the smallest such text.
fn text_of_tokens(target: usize) -> String {
    let mut text = String::new();
    let mut i = 0;
    while trusty_summarizer::tokens::estimate_tokens(&text) < target {
        i += 1;
        text += &format!("# Part {i}\n\nThe server answers frame {i} of the protocol.\n\n");
    }
    text
}

// #13630: single 8,000 limit (D7s): a PDF has no limit of its own.
#[test]
fn a_pdf_between_4000_and_8000_tokens_is_full_and_just_over_8000_is_not() {
    assert_eq!(Config::default().read.full_max_tokens, 8_000);
    let tmp = tempfile::tempdir().unwrap();
    let pdf = tmp.path().join("report.pdf");
    std::fs::write(&pdf, b"%PDF-1.7 stand-in").unwrap();
    let run = |text: String, cached_only: bool| {
        let mut registry = BackendRegistry::with_builtins();
        registry
            .register_inference("test-slow", |_| {
                Ok(Arc::new(SlowCounter {
                    calls: Arc::new(AtomicUsize::new(0)),
                    delay: Duration::ZERO,
                }) as Arc<dyn InferenceBackend>)
            })
            .unwrap();
        let mut config = Config::default();
        config.summary.backend = "test-slow".into();
        config.cache.dir = Some(tmp.path().join(format!("cache-{}", text.len())));
        let mut converters = Converters::with_builtins();
        converters.register("pdf", Arc::new(FakePdf(text)));
        let r = Reader::new(config, registry, converters).unwrap();
        let opts = OpenOptions {
            cached_only,
            ..OpenOptions::default()
        };
        r.open(&pdf, &opts, &|_: &Path| Ok(())).unwrap()
    };
    // Between the old 4,000 PDF limit and the single 8,000 limit: full text.
    let mid = text_of_tokens(6_000);
    let got = run(mid.clone(), false);
    let est = got.tokens_est.unwrap();
    assert!((4_000..=8_000).contains(&est), "{est}");
    assert_eq!(got.form, Form::Full);
    assert_eq!(got.text.as_deref(), Some(mid.as_str()));
    // Just over 8,000, nothing cached, chat read: not_ready, no full text.
    let over = text_of_tokens(8_001);
    let got = run(over, true);
    assert!(got.tokens_est.unwrap() > 8_000);
    assert_eq!(got.form, Form::NotReady);
    assert!(got.text.is_none());
}
