//! #13766 against a real trusty-search, in a sandbox of the test's own.
//!
//! Why: `super::repair_tests` fakes the daemon, so it cannot show how a real
//! one answers while it loads, walks or stops at its memory limit.
//! What: each test starts the `trusty-search` that `TA_13766_SEARCH_BIN` names,
//! by default the one on PATH, through `scripts/sandbox_search_daemon.sh`, in a
//! new directory under `/tmp`, and dials only the socket in there. No socket
//! can be passed in, so the live daemon is out of reach. The launcher wants
//! `trusty-embedderd` beside that binary.
//! Run, with a copy of a fastembed cache, since the daemon may write to it:
//! `TA_13766_MODEL_CACHE=<copy> cargo test -p trusty-assistants --lib --
//! --ignored --nocapture --test-threads=1 live_a_`.

use super::load::Registration;
use super::repair::check_at_start;
use crate::knowledge::ProtectedStore;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use trusty_common::search_rpc;
use trusty_search::allowlist::{AllowlistConfig, AllowlistEntry, SensitiveClass};
use trusty_search::service::rpc::{error, reads};

/// As `super::at_start` polls.
const EVERY: Duration = Duration::from_secs(5);

/// How long the retries after a memory stop may take: search refuses them for
/// 300 s, and the rest is for the reindexes.
const RETRY_LIMIT: Duration = Duration::from_secs(480);

/// Well over the 500 ms search's watcher waits before it reads a changed file.
const WATCHER: Duration = Duration::from_secs(3);

/// The new text of a changed document.
const CHANGED: &str = "Changed text of the first note.";

struct Sandbox {
    dir: tempfile::TempDir,
    launcher: Option<Child>,
}

impl Sandbox {
    async fn start() -> Self {
        // Under /tmp: a longer directory breaks the socket's length limit.
        let dir = tempfile::Builder::new()
            .prefix("ta-13766-")
            .tempdir_in("/tmp")
            .unwrap();
        let mut sandbox = Self {
            dir,
            launcher: None,
        };
        sandbox.up().await;
        sandbox
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn data(&self) -> PathBuf {
        self.root().join("data/trusty-search")
    }

    /// The sandbox's socket.
    fn socket(&self) -> PathBuf {
        let socket = self.data().join("trusty-search.sock");
        assert!(socket.starts_with(Path::new("/tmp").canonicalize().unwrap()));
        socket
    }

    fn script() -> Command {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        Command::new(root.join("../../scripts/sandbox_search_daemon.sh"))
    }

    async fn up(&mut self) {
        let log = std::fs::File::options()
            .create(true)
            .append(true)
            .open(self.root().join("daemon.log"))
            .unwrap();
        let mut script = Self::script();
        if let Some(bin) = std::env::var_os("TA_13766_SEARCH_BIN") {
            script.arg("--bin").arg(bin);
        }
        let child = script
            .arg("--model-cache")
            .arg(std::env::var_os("TA_13766_MODEL_CACHE").expect("TA_13766_MODEL_CACHE"))
            .arg("--dir")
            .arg(self.root())
            .env("TRUSTY_EMBEDDER", "stdio")
            .env("RUST_LOG", "info")
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        self.launcher = Some(child);
        for _ in 0..240 {
            let listed = json!({"details":true});
            let method = search_rpc::METHOD_INDEXES_LIST;
            if super::call(&self.socket(), method, listed).await.is_ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("the sandbox daemon never answered:\n{}", self.log(""));
    }

    fn down(&mut self) {
        if let Some(mut launcher) = self.launcher.take() {
            let stop = Self::script().arg("--stop").arg(self.root()).status();
            println!("sandbox stop: {stop:?}");
            let _ = launcher.wait();
        }
    }

    async fn call(&self, method: &str, params: Value) -> Value {
        let reply = super::call(&self.socket(), method, params).await;
        reply.unwrap_or_else(|e| panic!("{method}: {e:#}\n{}", self.log("")))
    }

    /// An index with the legacy list over `files` documents in `sources/` and
    /// `notes` in `notes/`; not walked yet.
    async fn legacy(&self, name: &str, files: usize, notes: usize) -> ProtectedStore {
        let root = self.root().join("docs").join(name);
        for (tree, count) in [("sources", files), ("notes", notes)] {
            for n in 0..count {
                let (path, text) = document(tree, n);
                let path = root.join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, format!("# Item {n}\n\n{text}\n")).unwrap();
            }
        }
        // Files with no text, and the bookkeeping folder a used OKG has.
        std::fs::write(root.join("sources/blank.md"), "").unwrap();
        std::fs::write(root.join("sources/space.md"), " \n").unwrap();
        std::fs::create_dir_all(root.join("_state")).unwrap();
        let store = ProtectedStore {
            root,
            index_id: format!("assistant-okg-{name}"),
            protected: true,
        };
        let allowed = self.data().join("allowlist.toml");
        let mut policy = AllowlistConfig::load_from(&allowed).unwrap();
        policy.upsert(AllowlistEntry {
            path: store.root.clone(),
            // The sandbox is under `/tmp`, which search refuses by default.
            allow_sensitive_path: true,
            sensitive_classes: vec![SensitiveClass::PathPrefix],
            ..Default::default()
        });
        policy.save_to(&allowed).unwrap();
        self.call(
            search_rpc::METHOD_INDEX_CREATE,
            json!({"id":store.index_id,"root_path":store.root,"follow_links":false,
                "exclude_globs":super::OKG_EXCLUDE_GLOBS,"extensions":["md"],
                "include_paths":["notes"]}),
        )
        .await;
        store
    }

    async fn status(&self, store: &ProtectedStore) -> Value {
        // As `super::repair` does, outlast a read a busy daemon answers late.
        for _ in 0..11 {
            match super::index_status(&self.socket(), store).await {
                Ok(status) => return status,
                Err(e) => println!("status read failed: {e:#}"),
            }
        }
        super::index_status(&self.socket(), store).await.unwrap()
    }

    /// The status once no reindex runs; `ta` cannot see search's own walk.
    async fn settled(&self, store: &ProtectedStore) -> Value {
        loop {
            let status = self.status(store).await;
            if status["status"] != "indexing" {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Wait until the watcher ended `passes` first passes over the index, one
    /// per load.
    async fn watched(&self, store: &ProtectedStore, passes: usize) {
        for _ in 0..1200 {
            let log = self.log(&store.index_id);
            if log.matches("a dropped-event rescan").count() >= passes {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("no first pass:\n{}", self.log(&store.index_id));
    }

    async fn include_paths(&self, store: &ProtectedStore) -> Value {
        let config = super::config(&self.socket(), store).await.unwrap();
        config["include_paths"].clone()
    }

    /// Every chunk of the index, as its file and its text.
    ///
    /// What: pages with a cursor, which reads the corpus on disk. The other
    /// listing and a search read a map in memory, and a discarded reindex
    /// leaves its chunks in there (#13894).
    async fn held(&self, store: &ProtectedStore) -> Vec<(PathBuf, String)> {
        let (mut held, mut after) = (Vec::new(), String::new());
        loop {
            let page = search_rpc::call_at(
                &self.socket(),
                reads::METHOD_CHUNKS_LIST,
                json!({"index_id":store.index_id,"after":after,"limit":1000}),
                Duration::from_secs(30),
            )
            .await
            .unwrap();
            for chunk in page["chunks"].as_array().unwrap() {
                let field = |key: &str| chunk[key].as_str().unwrap().to_owned();
                held.push((field("file").into(), field("content")));
            }
            match page["next_cursor"].as_str() {
                Some(next) => after = next.to_owned(),
                None => return held,
            }
        }
    }

    /// Give the first note, which the index holds, the text [`CHANGED`], and
    /// keep search's watcher from taking it before a reindex does.
    ///
    /// What: writes through a hard link outside the document folder, so that
    /// inotify names a path search does not watch. FSEvents names the watched
    /// one, but not before the file is closed or cut: keep the returned handle
    /// until the last check. The new text has more lines, so its chunk gets
    /// another id and cannot just overwrite the old one.
    async fn change_unseen(&self, store: &ProtectedStore) -> std::fs::File {
        let (path, old) = document("notes", 0);
        let link = self.root().join(format!("{}.md", store.index_id));
        std::fs::hard_link(store.root.join(&path), &link).unwrap();
        // The new link may itself raise an event for the old path.
        tokio::time::sleep(WATCHER).await;
        let text = format!("# Item 0\n\n{CHANGED}\n\nOne more line.\n");
        let mut note = std::fs::File::options().write(true).open(link).unwrap();
        // Over the old text, so none of it may stick out.
        assert!(text.len() as u64 >= note.metadata().unwrap().len());
        note.write_all(text.as_bytes()).unwrap();
        tokio::time::sleep(WATCHER).await;
        let held = self.held(store).await;
        assert!(
            holds(&held, &path, &old) && !holds(&held, &path, CHANGED),
            "set-up: the index does not hold just the old text of the note: {held:?}\n{}",
            self.log(&store.index_id)
        );
        note
    }

    /// One more start, as `ta` makes it, and whether the mark was gone while
    /// search still ran the reindex.
    async fn start_again(&self, store: &ProtectedStore) -> (anyhow::Result<Value>, bool) {
        let socket = self.socket();
        let start = check_at_start(&socket, store, Duration::from_millis(200));
        tokio::pin!(start);
        let mut early = false;
        loop {
            tokio::select! {
                result = &mut start => return (result, early),
                () = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
            // `start` does not go on during these two reads.
            early |= !owed(store) && self.status(store).await["status"] == "indexing";
        }
    }

    /// The daemon's log lines that hold `what`.
    fn log(&self, what: &str) -> String {
        let log = std::fs::read_to_string(self.root().join("daemon.log")).unwrap_or_default();
        let lines: Vec<&str> = log.lines().filter(|line| line.contains(what)).collect();
        lines.join("\n")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        self.down();
    }
}

/// Document `n` of `tree`: its path in the folder, and text no other one has.
fn document(tree: &str, n: usize) -> (PathBuf, String) {
    let path = format!("{tree}/g{}/item-{n}.md", n / 100);
    (
        path.into(),
        format!("Generated text number {n} in {tree} for a test."),
    )
}

/// Whether one of the chunks is of the document `path` and has `text`.
fn holds(held: &[(PathBuf, String)], path: &Path, text: &str) -> bool {
    held.iter()
        .any(|(file, content)| file.ends_with(path) && content.contains(text))
}

/// Whether search refused a reindex since it stopped the last one at the
/// memory limit.
fn cooling(failure: &anyhow::Error) -> bool {
    failure
        .downcast_ref::<search_rpc::SearchRpcError>()
        .is_some_and(|e| e.code == error::CODE_TOO_MANY_REQUESTS)
}

fn owed(store: &ProtectedStore) -> bool {
    store
        .root
        .join("_state/search-reindex-pending.json")
        .exists()
}

/// The fields of `status` that tell how the last walk ended.
fn ending(status: &Value) -> Value {
    let mut seen = serde_json::Map::new();
    for key in [
        "status",
        "chunk_count",
        "last_walk_files_seen",
        "last_walk_error",
        "last_walk_started_at",
        "last_indexed",
        "promotion_deferred",
        "walk_truncated_by_budget",
        "degraded_reason",
        "stuck_mid_walk",
    ] {
        seen.insert(key.into(), status[key].clone());
    }
    seen.insert("lexical".into(), status["stages"]["lexical"].clone());
    Value::Object(seen)
}

/// Why: a load makes search walk an index with 0 chunks by itself, and it
/// refuses a config write during that walk.
/// What: eight parked legacy indexes over folders of four sizes, half of
/// them corrected by a start and half by a bind. Each must lose the list in
/// one go; a start must also fill the index, a bind only asks for that.
#[tokio::test]
#[ignore = "needs trusty-search on PATH and TA_13766_MODEL_CACHE; see the file's head"]
async fn live_a_parked_empty_index_is_corrected_in_one_go() {
    let mut sandbox = Sandbox::start().await;
    let mut stores = Vec::new();
    for (n, files) in [20, 300, 1000, 2000].into_iter().enumerate() {
        for way in ["start", "bind"] {
            let store = sandbox.legacy(&format!("{way}-{n}"), files, 0).await;
            stores.push((way, files, store));
        }
    }
    sandbox.down();
    sandbox.up().await;
    let socket = sandbox.socket();
    let listed = sandbox
        .call(search_rpc::METHOD_INDEXES_LIST, json!({"details":true}))
        .await;
    println!("listing after the restart: {listed:#}");
    let (mut wrong, mut lost, mut aborted) = (Vec::new(), Vec::new(), Vec::new());
    for (way, files, store) in &stores {
        // Search runs one background walk at a time: let the last one end.
        tokio::time::sleep(Duration::from_secs(3)).await;
        let held = super::registered(&socket, store).await.unwrap();
        assert_eq!(held, Registration::Parked);
        let begun = Instant::now();
        let result = match *way {
            "start" => check_at_start(&socket, store, EVERY).await,
            _ => super::at(&socket, store, true).await,
        };
        let case = format!("{way}, {files} files");
        println!("\n== {case}, {:?}", begun.elapsed());
        match &result {
            Ok(value) => println!("ok: connected={}", value["connected"]),
            Err(e) => println!("error: {e:?}"),
        }
        let status = sandbox.settled(store).await;
        let include = sandbox.include_paths(store).await;
        println!("include_paths={include} owed={}", owed(store));
        println!("after: {}", ending(&status));
        let log = sandbox.log(&store.index_id);
        println!("{log}");
        if log.contains("ABORTING incremental reindex") {
            aborted.push(case.clone());
        }
        if result.is_err() || include != json!([]) {
            wrong.push(case);
        } else if unfilled(&status, *files) && (*way == "start" || !owed(store)) {
            lost.push(case);
        }
        if unfilled(&status, *files) {
            // What search's watcher adds with nobody asking.
            tokio::time::sleep(Duration::from_secs(10)).await;
            let alone = &sandbox.status(store).await["chunk_count"];
            println!("after 10 s more: {alone} chunks, owed={}", owed(store));
            let next = check_at_start(&socket, store, EVERY).await;
            println!("next start: {:?}", next.map(|v| v["connected"].clone()));
            let status = sandbox.settled(store).await;
            println!("owed={} {}", owed(store), ending(&status));
        }
    }
    for (way, files, store) in &stores {
        let chunks = &sandbox.status(store).await["chunk_count"];
        println!("at the end: {way}, {files} files, {chunks} chunks");
    }
    sandbox.down();
    println!("reindex aborted: {aborted:?}");
    println!("not corrected: {wrong:?}; unfilled: {lost:?}");
    assert!(wrong.is_empty() && lost.is_empty());
}

/// Why: an index with some chunks gets no walk at its load, so the correction's
/// reindex meets the watcher's first pass, and search aborts a reindex when the
/// watcher writes meanwhile.
/// What: twelve parked legacy indexes that hold three chunks of `notes/`. How
/// many one start or bind fills is printed, not asserted. An index left
/// unfilled must still be owed. After the watcher's pass, a second start must
/// fill it and end the job, and a third must ask for nothing.
#[tokio::test]
#[ignore = "needs trusty-search on PATH and TA_13766_MODEL_CACHE; see the file's head"]
async fn live_a_parked_index_with_chunks_is_filled_by_the_second_start() {
    let mut sandbox = Sandbox::start().await;
    let mut stores = Vec::new();
    for (n, files) in [40, 300, 1000, 40, 300, 1000].into_iter().enumerate() {
        for way in ["start", "bind"] {
            let store = sandbox.legacy(&format!("{way}-{n}"), files, 3).await;
            sandbox.watched(&store, 1).await;
            let params = json!({"index_id":store.index_id,"body":{"force":false}});
            sandbox.call(search_rpc::METHOD_INDEX_REINDEX, params).await;
            let status = sandbox.settled(&store).await;
            assert_eq!(status["chunk_count"], json!(3));
            stores.push((way, files, store));
        }
    }
    sandbox.down();
    sandbox.up().await;
    let socket = sandbox.socket();
    let (mut wrong, mut filled, mut aborted) = (Vec::new(), Vec::new(), Vec::new());
    for (n, (way, files, store)) in stores.iter().enumerate() {
        let case = format!("{n}: {way}, {files} files");
        println!("\n== {case}");
        let held = super::registered(&socket, store).await.unwrap();
        assert_eq!(held, Registration::Parked);
        let result = match *way {
            "start" => check_at_start(&socket, store, EVERY).await,
            _ => super::at(&socket, store, true).await,
        };
        println!("first: {:?}", result.map(|v| v["connected"].clone()));
        let status = sandbox.settled(store).await;
        println!("owed={} {}", owed(store), ending(&status));
        let runs = || {
            let log = sandbox.log(&store.index_id);
            let count = |what| log.matches(what).count();
            (
                count("ABORTING incremental reindex"),
                count("reindex complete: index="),
            )
        };
        if runs().0 > 0 {
            aborted.push(case.clone());
        }
        if !unfilled(&status, files + 3) {
            filled.push(case.clone());
        } else if !owed(store) {
            wrong.push(format!("{case}: unfilled and no longer owed"));
        }
        // What search's watcher adds with nobody asking.
        let waited = Instant::now();
        sandbox.watched(store, 2).await;
        let alone = &sandbox.status(store).await["chunk_count"];
        println!(
            "watcher done {:?} later: {alone} chunks, owed={}",
            waited.elapsed(),
            owed(store)
        );
        for later in ["second", "third"] {
            let before = runs();
            let next = check_at_start(&socket, store, EVERY).await;
            println!("{later}: {:?}", next.map(|v| v["connected"].clone()));
            println!("runs (aborted, complete): {before:?} then {:?}", runs());
            let status = sandbox.settled(store).await;
            println!("owed={} {}", owed(store), ending(&status));
            if owed(store) || unfilled(&status, files + 3) {
                wrong.push(format!("{case}: not filled by the {later} start"));
            }
            if later == "third" && before != runs() {
                wrong.push(format!("{case}: reindexed again"));
            }
        }
        println!("{}", sandbox.log(&store.index_id));
    }
    sandbox.down();
    println!("filled at once: {filled:?}");
    println!("reindex aborted: {aborted:?}");
    println!("wrong: {wrong:?}");
    assert!(wrong.is_empty());
}

/// Why: search reports an index whose reindex it stopped at its memory limit
/// as ready; the reindex is then still owed. A search without #13888 also
/// skips the files of the discarded batch in the next reindex, and reports
/// ready with matching counts.
/// What: the limit is set to 1 MB over the sandbox's socket, so every run
/// stops after its first batch of 128 files. The mark must outlive that, and
/// the 300 s for which search refuses the next reindex. `ta` has no timer for
/// the retry, so the test repeats the start until search accepts it, with no
/// limit and without a restart, which would hide the fault. Then every
/// document must have its chunk: those in `sources/`, new to the index, and a
/// note changed before the stop. Its old text must be gone; that is the last
/// assertion, and it fails until #13894 is fixed.
#[tokio::test]
#[ignore = "needs trusty-search on PATH and TA_13766_MODEL_CACHE; see the file's head"]
async fn live_a_reindex_stopped_at_the_memory_limit_is_still_owed() {
    let mut sandbox = Sandbox::start().await;
    let socket = sandbox.socket();
    let every = Duration::from_millis(200);
    let (mut lost, mut unstopped) = (Vec::new(), Vec::new());
    let (mut stopped, mut unmarked, mut discarded) = (Vec::new(), Vec::new(), Vec::new());
    let mut open_notes = Vec::new();
    for (name, files, notes) in [
        ("held", 300, 3),
        ("held-small", 40, 3),
        ("empty", 300, 0),
        ("empty-small", 40, 0),
    ] {
        let store = sandbox.legacy(name, files, notes).await;
        sandbox.watched(&store, 1).await;
        if notes > 0 {
            // The few chunks an older `ta` got from `notes/`.
            let params = json!({"index_id":store.index_id,"body":{"force":false}});
            sandbox.call(search_rpc::METHOD_INDEX_REINDEX, params).await;
        }
        println!("\n== {name}: {files} files in sources/, {notes} in notes/");
        println!("before: {}", ending(&sandbox.settled(&store).await));
        assert_eq!(sandbox.held(&store).await.len(), notes, "set-up: {name}");
        if notes > 0 {
            open_notes.push(sandbox.change_unseen(&store).await);
        }
        let limit = |mb: Value| json!({"index_memory_limit_mb":mb});
        let set = sandbox.call("search.config.set", limit(json!(1))).await;
        println!("limit: {set}");
        let result = check_at_start(&socket, &store, every).await;
        println!("start: {:?}", result.map(|v| v["connected"].clone()));
        let status = sandbox.settled(&store).await;
        sandbox.call("search.config.set", limit(Value::Null)).await;
        println!("after: {}", ending(&status));
        println!("owed={}", owed(&store));
        if unfilled(&status, files) && !owed(&store) {
            lost.push(name);
        }
        let log = sandbox.log(&store.index_id);
        if !log.contains("memory_limit_hit=true") {
            unstopped.push(name);
        }
        println!("{log}");
        if !owed(&store) {
            unmarked.push(name);
        }
        // The limit can also stop a run before its first batch.
        if log
            .lines()
            .any(|line| line.contains("memory_limit_hit=true") && !line.contains(" indexed_new=0 "))
        {
            discarded.push(name);
        }
        stopped.push((name, files, notes, store));
    }
    println!("not stopped: {unstopped:?}; unfilled and no longer owed: {lost:?}");
    assert!(unstopped.is_empty() && lost.is_empty());
    assert!(
        unmarked.is_empty(),
        "no longer owed after the stop: {unmarked:?}"
    );
    println!("stopped after a batch: {discarded:?}");
    assert!(
        discarded.iter().any(|name| name.starts_with("held")),
        "set-up: no run over a changed note stopped after a batch, run the test again"
    );

    let begun = Instant::now();
    let (mut refused, mut early) = (BTreeSet::new(), BTreeSet::new());
    while stopped.iter().any(|(.., store)| owed(store)) && begun.elapsed() < RETRY_LIMIT {
        for (name, .., store) in &stopped {
            // Also keeps the index in use: search drops the map #13894 is
            // about after 300 s without use.
            sandbox.held(store).await;
            if !owed(store) {
                continue;
            }
            let (result, gone) = sandbox.start_again(store).await;
            let refusal = result.as_ref().is_err_and(cooling);
            if refusal {
                refused.insert(*name);
            } else {
                let result = result.map(|v| v["connected"].clone());
                println!("{name}: {result:?} after {:?}", begun.elapsed());
            }
            if gone || refusal && !owed(store) {
                early.insert(*name);
            }
        }
        tokio::time::sleep(EVERY).await;
    }
    let (mut unfinished, mut missing, mut outdated) = (Vec::new(), Vec::new(), Vec::new());
    for (name, files, notes, store) in &stopped {
        println!("\n== {name}, owed={}", owed(store));
        println!("{}", ending(&sandbox.settled(store).await));
        println!("{}", sandbox.log(&store.index_id));
        if owed(store) {
            unfinished.push(*name);
        }
        let held = sandbox.held(store).await;
        let sources = (0..*files).map(|n| document("sources", n));
        let kept = (1..*notes).map(|n| document("notes", n));
        let (changed, old) = document("notes", 0);
        if *notes > 0 {
            if !holds(&held, &changed, CHANGED) {
                missing.push(format!("{name}: the changed note"));
            }
            if holds(&held, &changed, &old) {
                outdated.push(*name);
            }
        }
        let gone: Vec<_> = sources
            .chain(kept)
            .filter(|(path, text)| !holds(&held, path, text))
            .map(|(path, _)| path)
            .collect();
        if let Some(first) = gone.first() {
            let count = gone.len();
            missing.push(format!("{name}: {count} documents, first {first:?}"));
        }
    }
    drop(open_notes);
    sandbox.down();
    println!("refused: {refused:?}; cleared early: {early:?}; still owed: {unfinished:?}");
    println!("without chunks: {missing:?}; old text left: {outdated:?}");
    assert_eq!(
        refused.len(),
        stopped.len(),
        "set-up: search refused only {refused:?} after the stop"
    );
    assert!(
        early.is_empty(),
        "the mark went before the retry was complete: {early:?}"
    );
    assert!(
        unfinished.is_empty(),
        "still owed {RETRY_LIMIT:?} after the stop: {unfinished:?}"
    );
    assert!(
        missing.is_empty(),
        "documents without chunks after the retry (#13888): {missing:?}"
    );
    // Last, and alone: fails until #13894 is fixed.
    assert!(
        outdated.is_empty(),
        "the old text of a changed note is still indexed (#13894): {outdated:?}"
    );
}

/// Whether the index holds fewer chunks than its folder has documents.
fn unfilled(status: &Value, files: usize) -> bool {
    status["chunk_count"].as_u64() < Some(files as u64)
}
