//! #13766 against a real trusty-search, in a sandbox of the test's own.
//!
//! Why: `super::repair_tests` fakes the daemon, so it cannot show how a real
//! one answers while it loads, walks or stops at its memory limit.
//! What: each test starts the `trusty-search` on PATH through
//! `scripts/sandbox_search_daemon.sh`, in a new directory under `/tmp`, and
//! dials only the socket in there. No socket can be passed in, so the live
//! daemon is out of reach.
//! Run, with a copy of a fastembed cache, since the daemon may write to it:
//! `TA_13766_MODEL_CACHE=<copy> cargo test -p trusty-assistants --lib --
//! --ignored --nocapture --test-threads=1 live_a_`.

use super::load::Registration;
use super::repair::check_at_start;
use crate::knowledge::ProtectedStore;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use trusty_common::search_rpc;
use trusty_search::allowlist::{AllowlistConfig, AllowlistEntry, SensitiveClass};

/// As `super::at_start` polls.
const EVERY: Duration = Duration::from_secs(5);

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
        let child = Self::script()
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
                let folder = root.join(tree).join(format!("g{}", n / 100));
                std::fs::create_dir_all(&folder).unwrap();
                let text = format!("# Item {n}\n\nGenerated text number {n} for a test.\n");
                std::fs::write(folder.join(format!("item-{n}.md")), text).unwrap();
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
/// as ready; the reindex is then still owed.
/// What: the limit is set to 1 MB over the sandbox's socket, so every run
/// stops after its first batch of 128 files. The mark must outlive that.
#[tokio::test]
#[ignore = "needs trusty-search on PATH and TA_13766_MODEL_CACHE; see the file's head"]
async fn live_a_reindex_stopped_at_the_memory_limit_is_still_owed() {
    let mut sandbox = Sandbox::start().await;
    let socket = sandbox.socket();
    let every = Duration::from_millis(200);
    let (mut lost, mut unstopped) = (Vec::new(), Vec::new());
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
        let next = check_at_start(&socket, &store, every).await;
        println!("next start, no limit: {next:?}");
    }
    sandbox.down();
    println!("not stopped: {unstopped:?}; unfilled and no longer owed: {lost:?}");
    assert!(unstopped.is_empty() && lost.is_empty());
}

/// Whether the index holds fewer chunks than its folder has documents.
fn unfilled(status: &Value, files: usize) -> bool {
    status["chunk_count"].as_u64() < Some(files as u64)
}
