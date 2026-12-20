//! #13766: a stale `include_paths` is cleared, its index is filled, and an
//! empty index over a folder with documents is reported. Every call goes to
//! the fake daemon in `super::tests`; folders are temporary.

use super::repair::Own;
use super::tests::{Daemon, fake, store};
use crate::runner::log::InstanceLog;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use trusty_common::search_rpc;

const SET: &str = "search.index.config.set";
const TICK: Duration = Duration::from_millis(5);

/// An index an older `ta` registered at `root`, narrowed to `include`.
fn narrowed(root: &Path, include: Value) -> Daemon {
    Daemon {
        listed: Some(json!({"id": "assistant-okg-twin", "root_path": root})),
        config: json!({
            "extensions": ["md"],
            "exclude_globs": ["_sources/**", "_state/**"],
            "include_paths": include,
        }),
        chunks: Some(0),
        ..Daemon::default()
    }
}

/// A folder whose one document sits outside `notes/`.
fn folder() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "sources/a.md", "# A\n");
    tmp
}

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The params of every `method` call so far.
fn sent(daemon: &Arc<Mutex<Daemon>>, method: &str) -> Vec<Value> {
    let d = daemon.lock().unwrap();
    d.calls
        .iter()
        .filter(|(m, _)| m == method)
        .map(|(_, params)| params.clone())
        .collect()
}

/// One config write clearing the list, then one reindex, and it is not forced.
fn assert_corrected_once(daemon: &Arc<Mutex<Daemon>>) {
    let sets = sent(daemon, SET);
    assert_eq!(sets.len(), 1, "{sets:?}");
    assert_eq!(sets[0]["body"], json!({"include_paths": []}));
    let reindexes = sent(daemon, search_rpc::METHOD_INDEX_REINDEX);
    assert_eq!(reindexes.len(), 1, "{reindexes:?}");
    assert_ne!(reindexes[0]["body"]["force"], json!(true));
    let d = daemon.lock().unwrap();
    assert_eq!(d.config["include_paths"], json!([]));
}

#[tokio::test]
async fn bind_clears_the_legacy_include_paths_and_reindexes_once() {
    let tmp = folder();
    let (mock, daemon) = fake(tmp.path(), narrowed(tmp.path(), json!(["notes"]))).await;
    let store = store(tmp.path());
    super::at(mock.socket(), &store, true).await.unwrap();
    assert_corrected_once(&daemon);
    // The fill the bind asked for is done, so the next start asks for nothing.
    let started = super::check_at_start(mock.socket(), &store, TICK)
        .await
        .unwrap();
    assert_eq!(started["connected"], json!(true), "{started}");
    assert_corrected_once(&daemon);
}

#[tokio::test]
async fn bind_with_wrong_extensions_too_never_forces_the_reindex() {
    let tmp = folder();
    let mut old = narrowed(tmp.path(), json!(["notes"]));
    old.config["extensions"] = json!([]);
    let (mock, daemon) = fake(tmp.path(), old).await;
    super::at(mock.socket(), &store(tmp.path()), true)
        .await
        .unwrap();
    let reindexes = sent(&daemon, search_rpc::METHOD_INDEX_REINDEX);
    assert_eq!(reindexes.len(), 1, "{reindexes:?}");
    assert_ne!(reindexes[0]["body"]["force"], json!(true));
    let d = daemon.lock().unwrap();
    assert_eq!(d.config["include_paths"], json!([]));
    assert_eq!(d.config["extensions"], json!(["md"]));
}

#[tokio::test]
async fn start_clears_the_legacy_include_paths_and_a_second_start_is_quiet() {
    let tmp = folder();
    let (mock, daemon) = fake(tmp.path(), narrowed(tmp.path(), json!(["notes"]))).await;
    for _ in 0..2 {
        let started = super::check_at_start(mock.socket(), &store(tmp.path()), TICK)
            .await
            .unwrap();
        assert_eq!(started["connected"], json!(true), "{started}");
        assert_corrected_once(&daemon);
    }
}

#[tokio::test]
async fn an_empty_folder_is_corrected_once_and_not_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let (mock, daemon) = fake(tmp.path(), narrowed(tmp.path(), json!(["notes"]))).await;
    for _ in 0..2 {
        daemon.lock().unwrap().chunks = Some(0);
        let started = super::check_at_start(mock.socket(), &store(tmp.path()), TICK)
            .await
            .unwrap();
        assert_eq!(started["connected"], json!(true), "{started}");
        assert_corrected_once(&daemon);
    }
}

/// Guards behaviour that must stay: `ta` never wrote these values.
#[tokio::test]
async fn any_other_include_paths_value_is_kept() {
    for kept in [json!(["private"]), json!(["notes", "plans"]), json!([])] {
        let tmp = folder();
        let mut index = narrowed(tmp.path(), kept.clone());
        index.chunks = Some(4);
        let (mock, daemon) = fake(tmp.path(), index).await;
        let store = store(tmp.path());
        super::at(mock.socket(), &store, true).await.unwrap();
        super::check_at_start(mock.socket(), &store, TICK)
            .await
            .unwrap();
        assert_eq!(daemon.lock().unwrap().config["include_paths"], kept);
        assert!(sent(&daemon, SET).is_empty());
        assert!(sent(&daemon, search_rpc::METHOD_INDEX_REINDEX).is_empty());
    }
}

#[tokio::test]
async fn start_changes_nothing_on_a_foreign_root() {
    let (tmp, foreign) = (folder(), folder());
    let (mock, daemon) = fake(tmp.path(), narrowed(foreign.path(), json!(["notes"]))).await;
    let started = super::check_at_start(mock.socket(), &store(tmp.path()), TICK).await;
    assert!(started.is_err(), "{started:?}");
    let calls = daemon.lock().unwrap().calls.clone();
    assert!(
        calls
            .iter()
            .all(|(method, _)| method == search_rpc::METHOD_INDEXES_LIST),
        "{calls:?}"
    );
}

#[tokio::test]
async fn start_never_creates_an_unregistered_index() {
    let tmp = folder();
    let (mock, daemon) = fake(tmp.path(), Daemon::default()).await;
    let started = super::check_at_start(mock.socket(), &store(tmp.path()), TICK)
        .await
        .unwrap();
    assert_eq!(started["connected"], json!(false), "{started}");
    assert!(sent(&daemon, search_rpc::METHOD_INDEX_CREATE).is_empty());
}

/// Why: `include_paths` already reads cleared after the first start, so only
/// the pending mark can say that the index was never filled.
/// What: the first start ends after the write in three ways, with an empty
/// index and with one holding three chunks of `notes/`; the second start asks
/// for the reindex without a second write, and the third asks for nothing.
#[tokio::test]
async fn an_interrupted_correction_is_filled_by_a_later_start() {
    type Break = fn(&mut Daemon);
    let breaks: [(&str, Break); 3] = [
        ("stopped after the write", |d| d.lose_set_replies = 1),
        ("reindex refused", |d| {
            d.refuse = Some((search_rpc::METHOD_INDEX_REINDEX, 1));
        }),
        ("reindex never ran", |d| d.drop_reindexes = 1),
    ];
    for (name, interrupt) in breaks {
        for held in [0, 3] {
            let tmp = folder();
            let mut index = narrowed(tmp.path(), json!(["notes"]));
            index.chunks = Some(held);
            interrupt(&mut index);
            let (mock, daemon) = fake(tmp.path(), index).await;
            let store = store(tmp.path());
            let _ = super::check_at_start(mock.socket(), &store, TICK).await;
            assert_eq!(daemon.lock().unwrap().chunks, Some(held), "{name}");
            super::check_at_start(mock.socket(), &store, TICK)
                .await
                .unwrap();
            assert_eq!(daemon.lock().unwrap().chunks, Some(7), "{name}, {held}");
            assert_eq!(sent(&daemon, SET).len(), 1, "{name}");
            let asked = sent(&daemon, search_rpc::METHOD_INDEX_REINDEX).len();
            super::check_at_start(mock.socket(), &store, TICK)
                .await
                .unwrap();
            let after = sent(&daemon, search_rpc::METHOD_INDEX_REINDEX).len();
            assert_eq!(after, asked, "{name}: a filled index is left alone");
        }
    }
}

#[tokio::test]
async fn a_failed_config_write_asks_for_no_reindex_and_is_retried() {
    let tmp = folder();
    let mut index = narrowed(tmp.path(), json!(["notes"]));
    index.refuse = Some((SET, 1));
    let (mock, daemon) = fake(tmp.path(), index).await;
    let store = store(tmp.path());
    let first = super::check_at_start(mock.socket(), &store, TICK).await;
    assert!(first.is_err(), "{first:?}");
    assert!(sent(&daemon, search_rpc::METHOD_INDEX_REINDEX).is_empty());
    super::check_at_start(mock.socket(), &store, TICK)
        .await
        .unwrap();
    let d = daemon.lock().unwrap();
    assert_eq!(d.config["include_paths"], json!([]));
    assert_eq!(d.chunks, Some(7));
}

#[tokio::test]
async fn start_with_no_search_daemon_is_an_error_not_a_hang() {
    let tmp = folder();
    let socket = tmp.path().join("absent.sock");
    let started = super::check_at_start(&socket, &store(tmp.path()), TICK).await;
    assert!(started.is_err(), "{started:?}");
}

/// A status read (`create` off) of an index in `state` with `chunks`.
async fn observed(root: &Path, include: Value, state: &'static str, chunks: u64) -> Value {
    let mut index = narrowed(root, include);
    (index.state, index.chunks) = (Some(state), Some(chunks));
    let (mock, _daemon) = fake(root, index).await;
    super::at(mock.socket(), &store(root), false).await.unwrap()
}

#[tokio::test]
async fn an_empty_index_over_documents_is_not_connected_and_says_why() {
    let tmp = folder();
    for include in [json!([]), json!(["notes"])] {
        let seen = observed(tmp.path(), include, "ready", 0).await;
        assert_eq!(seen["connected"], json!(false), "{seen}");
        let reason = seen["reason"].as_str().unwrap();
        assert!(reason.contains("holds no documents"), "{reason}");
    }
}

/// Guards what must not be reported as an empty index.
#[tokio::test]
async fn an_index_with_nothing_missing_is_not_reported_empty() {
    let tmp = folder();
    let seen = observed(tmp.path(), json!([]), "ready", 3).await;
    assert_eq!(seen["connected"], json!(true), "{seen}");
    let seen = observed(tmp.path(), json!([]), "indexing", 0).await;
    assert!(
        !seen["reason"].as_str().unwrap().contains("no documents"),
        "{seen}"
    );
    // The allowlist a user set admits none of the folder's files.
    let seen = observed(tmp.path(), json!(["private"]), "ready", 0).await;
    assert_eq!(seen["connected"], json!(true), "{seen}");

    // Files the index never admits: bookkeeping, pruned, ignored, blank, not Markdown.
    let tmp = tempfile::tempdir().unwrap();
    let seen = observed(tmp.path(), json!([]), "ready", 0).await;
    assert_eq!(seen["connected"], json!(true), "{seen}");
    for (rel, text) in [
        ("_sources/ledger.md", "x"),
        ("nested/_state/log.md", "x"),
        ("node_modules/a/readme.md", "x"),
        (".gitignore", "drafts/\n"),
        ("drafts/a.md", "x"),
        ("blank.md", ""),
        ("a.txt", "x"),
    ] {
        write(tmp.path(), rel, text);
    }
    let seen = observed(tmp.path(), json!([]), "ready", 0).await;
    assert_eq!(seen["connected"], json!(true), "{seen}");
}

#[cfg(unix)]
#[tokio::test]
async fn an_unreadable_folder_is_not_taken_for_an_empty_one() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = folder();
    let locked = tmp.path().join("sources");
    let mode = |m| std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o000);
    let seen = observed(tmp.path(), json!([]), "ready", 0).await;
    mode(0o755);
    assert_eq!(seen["connected"], json!(false), "{seen}");
    let reason = seen["reason"].as_str().unwrap();
    assert!(reason.contains("could not be read"), "{reason}");
}

#[test]
fn a_start_logs_every_result_but_a_healthy_one() {
    assert_eq!(
        super::at_start::problem(&Ok(json!({"connected": true}))),
        None
    );
    let empty = Ok(json!({"connected": false, "reason": "holds no documents"}));
    assert_eq!(
        super::at_start::problem(&empty).unwrap(),
        "holds no documents"
    );
    let absent = super::at_start::problem(&Err(anyhow::anyhow!("no daemon"))).unwrap();
    assert!(absent.contains("no daemon") && absent.contains("next start"));
}

const QUERY: &str = "search.query";
const MARK: &str = "_state/search-reindex-pending.json";

/// [`narrowed`] to the legacy list, and not in the daemon's memory.
fn parked(root: &Path) -> Daemon {
    Daemon {
        parked: true,
        ..narrowed(root, json!(["notes"]))
    }
}

/// One daemon start over the one index at `root`.
async fn start(socket: &Path, root: &Path) {
    let own = Own {
        store: store(root),
        log: Arc::new(InstanceLog::stderr()),
    };
    super::at_start::run(socket, vec![own], TICK).await;
}

#[tokio::test]
async fn a_start_loads_and_corrects_a_parked_legacy_index() {
    let tmp = folder();
    let index = Daemon {
        loading: 2,
        ..parked(tmp.path())
    };
    let (mock, daemon) = fake(tmp.path(), index).await;
    start(mock.socket(), tmp.path()).await;
    assert_corrected_once(&daemon);
    assert_eq!(sent(&daemon, QUERY).len(), 3);
    assert_eq!(daemon.lock().unwrap().chunks, Some(7));
    // Parked again: the next start corrects nothing a second time.
    daemon.lock().unwrap().parked = true;
    start(mock.socket(), tmp.path()).await;
    assert_corrected_once(&daemon);
}

/// What: the load takes longer than the 3 s every other call gets.
#[tokio::test]
async fn a_bind_loads_and_corrects_a_parked_legacy_index() {
    let tmp = folder();
    let index = Daemon {
        load_takes: Duration::from_millis(3_300),
        ..parked(tmp.path())
    };
    let (mock, daemon) = fake(tmp.path(), index).await;
    let bound = super::at(mock.socket(), &store(tmp.path()), true).await;
    assert!(
        sent(&daemon, search_rpc::METHOD_INDEX_CREATE).is_empty(),
        "a parked index is registered"
    );
    assert_eq!(bound.unwrap()["connected"], json!(true));
    assert_corrected_once(&daemon);
}

/// Why: search starts a walk of its own when it loads an index with 0 chunks,
/// its status does not show that walk, and it refuses a settings write and a
/// reindex until the walk ended.
/// What: the write is the first to be refused, or the reindex when only that
/// is still owed.
#[tokio::test]
async fn a_walk_search_started_at_the_load_is_waited_out() {
    let cases = [(false, true), (true, true), (false, false), (true, false)];
    for (bind, stale) in cases {
        let tmp = folder();
        let mut index = Daemon {
            running: 2,
            ..parked(tmp.path())
        };
        if !stale {
            index.config["include_paths"] = json!([]);
            write(tmp.path(), MARK, "{}");
        }
        let (mock, daemon) = fake(tmp.path(), index).await;
        if bind {
            let bound = super::status(Some(mock.socket()), &store(tmp.path()), true).await;
            assert_eq!(bound["connected"], json!(true), "{bound}");
        } else {
            start(mock.socket(), tmp.path()).await;
        }
        let calls = |method| sent(&daemon, method).len();
        let seen = (calls(SET), calls(search_rpc::METHOD_INDEX_REINDEX));
        let expected = if stale { (3, 1) } else { (0, 3) };
        assert_eq!(seen, expected, "bind: {bind}, stale: {stale}");
        let d = daemon.lock().unwrap();
        assert_eq!(d.chunks, Some(7), "bind: {bind}, stale: {stale}");
        assert_eq!(d.config["include_paths"], json!([]));
    }
}

/// What: search never stops refusing, so the bind's five writes run out.
#[tokio::test]
async fn a_settings_write_refused_to_the_end_keeps_the_correction_owed() {
    let tmp = folder();
    let index = Daemon {
        running: usize::MAX,
        ..parked(tmp.path())
    };
    let (mock, daemon) = fake(tmp.path(), index).await;
    let store = store(tmp.path());
    let bound = super::status(Some(mock.socket()), &store, true).await;
    assert_eq!(bound["connected"], json!(false), "{bound}");
    assert_eq!(sent(&daemon, SET).len(), 5);
    assert!(sent(&daemon, search_rpc::METHOD_INDEX_REINDEX).is_empty());
    assert!(tmp.path().join(MARK).exists());
    daemon.lock().unwrap().running = 0;
    start(mock.socket(), tmp.path()).await;
    let d = daemon.lock().unwrap();
    assert_eq!(d.config["include_paths"], json!([]));
    assert_eq!(d.chunks, Some(7));
}

#[tokio::test]
async fn a_start_adds_the_missing_exclusions_in_the_same_write() {
    let tmp = folder();
    let mut index = narrowed(tmp.path(), json!(["notes"]));
    index.config["exclude_globs"] = json!(["drafts/**", "_state/**"]);
    let (mock, daemon) = fake(tmp.path(), index).await;
    for _ in 0..2 {
        start(mock.socket(), tmp.path()).await;
        let sets = sent(&daemon, SET);
        assert_eq!(sets.len(), 1, "{sets:?}");
        assert_eq!(
            sets[0]["body"],
            json!({
                "include_paths": [],
                "exclude_globs": ["drafts/**", "_state/**", "_sources/**"],
            })
        );
    }
}

#[tokio::test]
async fn a_parked_index_with_a_foreign_root_is_never_loaded() {
    let (tmp, foreign) = (folder(), folder());
    let (mock, daemon) = fake(tmp.path(), parked(foreign.path())).await;
    let store = store(tmp.path());
    let started = super::check_at_start(mock.socket(), &store, TICK).await;
    assert!(started.is_err(), "{started:?}");
    assert!(super::at(mock.socket(), &store, true).await.is_err());
    start(mock.socket(), tmp.path()).await;
    let calls = daemon.lock().unwrap().calls.clone();
    assert!(
        calls
            .iter()
            .all(|(method, _)| method == search_rpc::METHOD_INDEXES_LIST),
        "{calls:?}"
    );
}

#[tokio::test]
async fn a_load_that_fails_or_is_too_slow_is_retried_at_the_next_start() {
    for (name, refuse, loading) in [
        ("fails", Some((QUERY, 1)), 0),
        ("too slow", None, usize::MAX),
    ] {
        let tmp = folder();
        let index = Daemon {
            refuse,
            loading,
            ..parked(tmp.path())
        };
        let (mock, daemon) = fake(tmp.path(), index).await;
        let first = super::check_at_start(mock.socket(), &store(tmp.path()), TICK).await;
        assert!(first.is_err(), "{name}: {first:?}");
        let logged = super::at_start::problem(&first).unwrap();
        assert!(logged.contains("next start"), "{name}: {logged}");
        assert!(sent(&daemon, SET).is_empty(), "{name}");
        daemon.lock().unwrap().loading = 0;
        start(mock.socket(), tmp.path()).await;
        assert_corrected_once(&daemon);
    }
}

/// A status read (`create` off) never loads, and never says unregistered.
#[tokio::test]
async fn a_status_read_of_a_parked_index_does_not_load_it() {
    let tmp = folder();
    let (mock, daemon) = fake(tmp.path(), parked(tmp.path())).await;
    let seen = super::at(mock.socket(), &store(tmp.path()), false)
        .await
        .unwrap();
    assert_eq!(seen["connected"], json!(false), "{seen}");
    let reason = seen["reason"].as_str().unwrap();
    assert!(!reason.contains("not been registered"), "{reason}");
    assert!(sent(&daemon, QUERY).is_empty());
}

/// An index whose load failed for good is in neither list of the catalogue.
#[tokio::test]
async fn an_index_search_could_not_restore_is_not_called_unregistered() {
    let tmp = folder();
    let index = Daemon {
        refuse: Some((search_rpc::METHOD_INDEX_STATUS, 1)),
        ..Daemon::default()
    };
    let (mock, _daemon) = fake(tmp.path(), index).await;
    let started = super::check_at_start(mock.socket(), &store(tmp.path()), TICK).await;
    let logged = super::at_start::problem(&started).unwrap();
    assert!(logged.contains("refused"), "{logged}");
    assert!(!logged.contains("not been registered"), "{logged}");
}

/// What: trusty-search's registry file shows the parked index's list, so a
/// start loads it only for the legacy list or for a reindex still owed.
#[tokio::test]
async fn a_parked_index_that_needs_nothing_is_not_loaded() {
    use trusty_search::service::persistence::{PersistedIndex, save_index_registry_at};
    for (include, owed, loads) in [
        (vec![], false, 0),
        (vec!["private".to_owned()], false, 0),
        (vec!["notes".to_owned()], false, 1),
        (vec![], true, 1),
    ] {
        let tmp = folder();
        let index = Daemon {
            parked: true,
            ..narrowed(tmp.path(), json!(include))
        };
        let (mock, daemon) = fake(tmp.path(), index).await;
        let mut row = PersistedIndex::new("assistant-okg-twin", tmp.path());
        row.include_paths = include.clone();
        let registry = mock.socket().with_file_name("indexes.toml");
        save_index_registry_at(&registry, &[row]).unwrap();
        if owed {
            write(tmp.path(), MARK, "{}");
        }
        start(mock.socket(), tmp.path()).await;
        let queries = sent(&daemon, QUERY).len();
        assert_eq!(queries, loads, "{include:?}, owed {owed}");
        let filled = daemon.lock().unwrap().chunks;
        assert_eq!(filled, Some(7 * loads as u64), "{include:?}, owed {owed}");
    }
}

#[tokio::test]
async fn a_new_index_over_documents_is_filled_by_one_reindex() {
    let tmp = folder();
    let (mock, daemon) = fake(tmp.path(), Daemon::default()).await;
    let store = store(tmp.path());
    super::at(mock.socket(), &store, true).await.unwrap();
    for _ in 0..2 {
        let reindexes = sent(&daemon, search_rpc::METHOD_INDEX_REINDEX);
        assert_eq!(reindexes.len(), 1, "{reindexes:?}");
        assert_ne!(reindexes[0]["body"]["force"], json!(true));
        let started = super::check_at_start(mock.socket(), &store, TICK)
            .await
            .unwrap();
        assert_eq!(started["connected"], json!(true), "{started}");
    }
}

/// Guards what must stay: there is nothing to fill it with.
#[tokio::test]
async fn a_new_index_over_an_empty_folder_asks_for_no_reindex() {
    let tmp = tempfile::tempdir().unwrap();
    let (mock, daemon) = fake(tmp.path(), Daemon::default()).await;
    let bound = super::at(mock.socket(), &store(tmp.path()), true).await;
    assert_eq!(bound.unwrap()["connected"], json!(true));
    assert!(sent(&daemon, search_rpc::METHOD_INDEX_REINDEX).is_empty());
}

#[tokio::test]
async fn an_interrupted_first_fill_is_completed_by_a_later_start() {
    let reindex = search_rpc::METHOD_INDEX_REINDEX;
    for (name, refuse, drop_reindexes) in
        [("refused", Some((reindex, 1)), 0), ("never ran", None, 1)]
    {
        let tmp = folder();
        let index = Daemon {
            refuse,
            drop_reindexes,
            ..Daemon::default()
        };
        let (mock, daemon) = fake(tmp.path(), index).await;
        let _ = super::at(mock.socket(), &store(tmp.path()), true).await;
        assert_eq!(daemon.lock().unwrap().chunks, Some(0), "{name}");
        start(mock.socket(), tmp.path()).await;
        assert_eq!(daemon.lock().unwrap().chunks, Some(7), "{name}");
    }
}

/// When the fake's first walk ended, and a time before it began.
const ENDED: &str = "2026-01-01T00:01:01Z";
const EARLIER: &str = "2026-01-01T00:00:59.5Z";

/// The status's `stages` after a walk.
fn lexical(completed_at: Value, files: Value, chunks: Value) -> Value {
    json!({"lexical": {"status": "ready", "completed_at": completed_at,
        "files": files, "chunks": chunks}})
}

/// Why: search reports all of these as `ready` with no error.
/// What: a reindex stopped at the memory limit, one aborted since the watcher
/// wrote meanwhile, and replies that lack a field or hold an odd one. The mark
/// stays, the same start asks for nothing more, and the next one fills.
#[tokio::test]
async fn a_reindex_that_did_not_complete_is_still_owed() {
    for held in [0, 3] {
        let ended = || json!(ENDED);
        for (name, seen, stages) in [
            (
                "stopped part way",
                json!(305),
                lexical(ended(), json!(128), json!(127)),
            ),
            (
                "stopped after the last file",
                json!(45),
                lexical(ended(), json!(45), json!(44)),
            ),
            (
                "stopped before the first file",
                json!(305),
                lexical(ended(), json!(0), json!(held)),
            ),
            (
                "aborted",
                json!(3),
                lexical(json!(EARLIER), json!(3), json!(held)),
            ),
            (
                "no end",
                json!(1),
                lexical(Value::Null, json!(1), json!(held)),
            ),
            (
                "odd end",
                json!(1),
                lexical(json!("soon"), json!(1), json!(held)),
            ),
            (
                "no seen",
                Value::Null,
                lexical(ended(), json!(1), json!(held)),
            ),
            (
                "no files",
                json!(1),
                lexical(ended(), Value::Null, json!(held)),
            ),
            (
                "odd chunks",
                json!(1),
                lexical(ended(), json!(1), json!("3")),
            ),
            ("no stages", json!(1), Value::Null),
        ] {
            let case = format!("{name}, {held} chunks");
            let tmp = folder();
            let mut index = narrowed(tmp.path(), json!(["notes"]));
            index.chunks = Some(held);
            index.barren = Some(json!({"last_walk_files_seen": seen, "stages": stages}));
            let (mock, daemon) = fake(tmp.path(), index).await;
            let asked = || sent(&daemon, search_rpc::METHOD_INDEX_REINDEX).len();
            start(mock.socket(), tmp.path()).await;
            assert!(tmp.path().join(MARK).exists(), "{case}");
            assert_eq!(asked(), 1, "{case}");
            daemon.lock().unwrap().barren = None;
            for _ in 0..2 {
                start(mock.socket(), tmp.path()).await;
                assert_eq!(daemon.lock().unwrap().chunks, Some(7), "{case}");
                assert!(!tmp.path().join(MARK).exists(), "{case}");
                assert_eq!(asked(), 2, "{case}");
            }
        }
    }
}

/// Why: the watcher changes the chunk count after the walk counted it.
/// What: a bind asked for the fill and left the mark; fewer chunks at the next
/// start cost one more reindex, more chunks none, and no later start asks.
#[tokio::test]
async fn an_index_the_watcher_changed_is_not_reindexed_at_every_start() {
    for (chunks, reindexes) in [(4, 2), (9, 1)] {
        let tmp = folder();
        let (mock, daemon) = fake(tmp.path(), narrowed(tmp.path(), json!(["notes"]))).await;
        let bound = super::at(mock.socket(), &store(tmp.path()), true).await;
        assert!(bound.is_ok(), "{bound:?}");
        assert!(tmp.path().join(MARK).exists());
        for _ in 0..3 {
            daemon.lock().unwrap().chunks = Some(chunks);
            start(mock.socket(), tmp.path()).await;
            let asked = sent(&daemon, search_rpc::METHOD_INDEX_REINDEX).len();
            assert_eq!(asked, reindexes, "{chunks} chunks");
            assert!(!tmp.path().join(MARK).exists(), "{chunks} chunks");
        }
    }
}

/// Why: search counts a file it cannot read as seen and never as done, so a
/// completed reindex stays short by it for ever.
#[tokio::test]
async fn a_file_search_cannot_read_does_not_keep_the_reindex_owed() {
    let tmp = folder();
    std::fs::write(tmp.path().join("sources/latin.md"), b"caf\xe9\n").unwrap();
    let mut index = narrowed(tmp.path(), json!(["notes"]));
    index.chunks = Some(7);
    index.barren = Some(json!({
        "last_walk_files_seen": 2,
        "stages": lexical(json!(ENDED), json!(1), json!(7)),
    }));
    let (mock, daemon) = fake(tmp.path(), index).await;
    for _ in 0..2 {
        start(mock.socket(), tmp.path()).await;
        assert_corrected_once(&daemon);
        assert!(!tmp.path().join(MARK).exists());
    }
}

/// What: the one document is blank, so the walk reads it and gives no chunk.
#[tokio::test]
async fn a_clean_walk_with_no_chunks_ends_the_job_and_is_still_reported() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "sources/blank.md", "  \n");
    let mut index = narrowed(tmp.path(), json!(["notes"]));
    index.barren = Some(json!({
        "last_walk_files_seen": 1,
        "stages": lexical(json!(ENDED), json!(1), json!(0)),
    }));
    let (mock, daemon) = fake(tmp.path(), index).await;
    for _ in 0..2 {
        let started = super::check_at_start(mock.socket(), &store(tmp.path()), TICK)
            .await
            .unwrap();
        assert_eq!(started["connected"], json!(false), "{started}");
        let reason = started["reason"].as_str().unwrap();
        assert!(reason.contains("holds no documents"), "{reason}");
        assert_corrected_once(&daemon);
    }
}

/// Guards what must stay: none of these walks filled the index.
#[tokio::test]
async fn a_walk_that_did_not_end_cleanly_does_not_end_the_job() {
    let lexical = |files: u64| lexical(json!(ENDED), json!(files), json!(0));
    for (name, left) in [
        (
            "failed",
            json!({"last_walk_files_seen": 1, "stages": lexical(1), "last_walk_error": "x"}),
        ),
        (
            "refused",
            json!({"last_walk_files_seen": 1, "stages": lexical(1), "status": "degraded"}),
        ),
        (
            "saw no files",
            json!({"last_walk_files_seen": 0, "stages": lexical(0)}),
        ),
        (
            "stopped part way",
            json!({"last_walk_files_seen": 1, "stages": lexical(0)}),
        ),
        (
            "says nothing",
            json!({"last_walk_files_seen": null, "stages": null}),
        ),
    ] {
        let tmp = folder();
        let mut index = narrowed(tmp.path(), json!(["notes"]));
        index.barren = Some(left);
        let (mock, daemon) = fake(tmp.path(), index).await;
        start(mock.socket(), tmp.path()).await;
        assert_eq!(daemon.lock().unwrap().chunks, Some(0), "{name}");
        daemon.lock().unwrap().barren = None;
        start(mock.socket(), tmp.path()).await;
        assert_eq!(daemon.lock().unwrap().chunks, Some(7), "{name}");
    }
}

/// What [`many`] holds about one index.
#[derive(Default)]
struct Held {
    root: std::path::PathBuf,
    include: Vec<String>,
    chunks: u64,
    walks: usize,
    /// `indexing` status reads still to answer.
    busy: usize,
    /// Status reads fail once its reindex was accepted.
    dies: bool,
    /// Listed under `parked`, and every query answers `index_loading`.
    stuck: bool,
    /// Settings writes and reindexes are refused for ever: search walks it on
    /// its own account.
    walked: bool,
}

/// A daemon over several indexes, and the ids in the order it accepted their
/// reindex. A request while another index is being built is recorded as such,
/// and so are each query and each refusal of a `walked` index.
async fn many(
    held: Vec<(&str, Held)>,
) -> (
    crate::uds_mock::MockMemoryDaemon,
    Arc<Mutex<Vec<String>>>,
    Vec<Own>,
) {
    use crate::uds_mock::RpcError;
    use std::collections::BTreeMap;
    let owns = held
        .iter()
        .map(|(id, index)| Own {
            store: crate::knowledge::ProtectedStore {
                index_id: (*id).into(),
                ..store(&index.root)
            },
            log: Arc::new(InstanceLog::stderr()),
        })
        .collect();
    let order = Arc::new(Mutex::new(Vec::new()));
    let seen = order.clone();
    let held: BTreeMap<String, Held> = held.into_iter().map(|(id, h)| (id.into(), h)).collect();
    let held = Mutex::new(held);
    let mock = crate::uds_mock::spawn(move |method, params| {
        let mut held = held.lock().unwrap();
        let id = params["index_id"].as_str().unwrap_or_default().to_owned();
        let overlaps = held.iter().any(|(other, h)| *other != id && h.busy > 0);
        let reply = match method {
            search_rpc::METHOD_INDEXES_LIST => {
                let list = |stuck: bool| -> Vec<Value> {
                    let rows = held.iter().filter(|(_, h)| h.stuck == stuck);
                    rows.map(|(id, h)| json!({"id": id, "root_path": h.root}))
                        .collect()
                };
                Ok(json!({"indexes": list(false), "parked": list(true)}))
            }
            QUERY => {
                seen.lock().unwrap().push(format!("load {id}"));
                Err(RpcError::new(-32002, "index_loading"))
            }
            search_rpc::METHOD_INDEX_STATUS if held[&id].stuck => {
                Err(RpcError::new(-32002, "index_not_resident"))
            }
            "search.index.config.get" => {
                Ok(json!({"extensions": ["md"], "include_paths": held[&id].include}))
            }
            SET | search_rpc::METHOD_INDEX_REINDEX if held[&id].walked => {
                seen.lock().unwrap().push(format!("refused {id}"));
                let words = if method == SET {
                    "a reindex or component catch-up is already in progress for index"
                } else {
                    "reindex_already_running: a reindex is already running"
                };
                Err(RpcError::new(-32009, words))
            }
            SET => {
                held.get_mut(&id).unwrap().include.clear();
                Ok(json!({"persisted": true}))
            }
            search_rpc::METHOD_INDEX_REINDEX => {
                let note = if overlaps { "overlaps " } else { "" };
                seen.lock().unwrap().push(format!("{note}{id}"));
                let index = held.get_mut(&id).unwrap();
                (index.busy, index.walks, index.chunks) = (3, index.walks + 1, 7);
                Ok(json!({"queued": true}))
            }
            search_rpc::METHOD_INDEX_STATUS => {
                let index = held.get_mut(&id).unwrap();
                if index.dies && index.walks > 0 {
                    Err(RpcError::new(-32050, "no answer"))
                } else {
                    let state = if index.busy > 0 { "indexing" } else { "ready" };
                    index.busy = index.busy.saturating_sub(1);
                    Ok(json!({
                        "root_path": index.root,
                        "status": state,
                        "chunk_count": index.chunks,
                        "last_walk_started_at": format!("2026-01-01T00:{:02}:00Z", index.walks),
                        "last_walk_files_seen": 1,
                        "stages": {"lexical": {
                            "status": "ready",
                            "completed_at": format!("2026-01-01T00:{:02}:01Z", index.walks),
                            "files": 1,
                            "chunks": index.chunks,
                        }},
                    }))
                }
            }
            _ => Ok(json!({})),
        };
        Box::pin(async move { reply })
    })
    .await;
    (mock, order, owns)
}

fn legacy(root: &Path) -> Held {
    Held {
        root: root.into(),
        include: vec!["notes".into()],
        ..Held::default()
    }
}

/// What: the ids sort against the size order, so only the sizes can give it;
/// the healthy index gets no reindex, and the unmeasurable one is last.
#[cfg(unix)]
#[tokio::test]
async fn a_start_corrects_the_smallest_folder_first_one_at_a_time() {
    use std::os::unix::fs::PermissionsExt;
    let [big, small, healthy, locked] = std::array::from_fn(|_| folder());
    write(big.path(), "sources/long.md", &"word ".repeat(500));
    // Neither counts towards the size of `small`.
    write(small.path(), "_sources/raw.md", &"word ".repeat(5000));
    write(small.path(), "sources/b.txt", &"word ".repeat(5000));
    let sources = locked.path().join("sources");
    let mode = |m| std::fs::set_permissions(&sources, std::fs::Permissions::from_mode(m)).unwrap();
    let filled = Held {
        root: healthy.path().into(),
        chunks: 9,
        ..Held::default()
    };
    let (mock, order, owns) = many(vec![
        ("assistant-okg-a-locked", legacy(locked.path())),
        ("assistant-okg-b-big", legacy(big.path())),
        ("assistant-okg-c-healthy", filled),
        ("assistant-okg-d-small", legacy(small.path())),
    ])
    .await;
    mode(0o000);
    super::at_start::run(mock.socket(), owns, TICK).await;
    mode(0o755);
    assert_eq!(
        *order.lock().unwrap(),
        [
            "assistant-okg-d-small",
            "assistant-okg-b-big",
            "assistant-okg-a-locked"
        ]
    );
}

#[tokio::test]
async fn an_unseen_end_stops_the_remaining_corrections() {
    let (first, second) = (folder(), folder());
    write(second.path(), "sources/b.md", "more");
    let dying = Held {
        dies: true,
        ..legacy(first.path())
    };
    let (mock, order, owns) = many(vec![
        ("assistant-okg-first", dying),
        ("assistant-okg-second", legacy(second.path())),
    ])
    .await;
    super::at_start::run(mock.socket(), owns, TICK).await;
    assert_eq!(*order.lock().unwrap(), ["assistant-okg-first"]);
}

/// What: a load given up on may still run, so no second one is started.
#[tokio::test]
async fn a_load_with_no_end_leaves_the_rest_to_the_next_start() {
    let (first, second) = (folder(), folder());
    write(second.path(), "sources/b.md", "more");
    let stuck = |root: &Path| Held {
        stuck: true,
        ..legacy(root)
    };
    let (mock, order, owns) = many(vec![
        ("assistant-okg-a-second", stuck(second.path())),
        ("assistant-okg-b-first", stuck(first.path())),
    ])
    .await;
    super::at_start::run(mock.socket(), owns, TICK).await;
    let mut order = order.lock().unwrap().clone();
    order.dedup();
    assert_eq!(order, ["load assistant-okg-b-first"]);
}

/// Why: the wait for a walk of search's own had no end at a start (#13766).
/// What: search refuses the settings write, or the reindex when only that is
/// owed, for ever. The start outlasts a walk of 30 minutes, then keeps the
/// mark, logs one line and corrects the next index. The clock moves 1 s at a
/// time, less than the 3 s a call may take; the loop never idles, so the
/// paused clock never jumps while a call is under way.
#[tokio::test(start_paused = true)]
async fn a_start_stops_waiting_for_a_walk_that_does_not_end() {
    use tokio::time::{Instant, advance};
    let logs = crate::test_env::CaptureWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter("warn")
        .with_writer(logs.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    tracing::callsite::rebuild_interest_cache();
    for stale in [true, false] {
        let (first, second) = (folder(), folder());
        write(second.path(), "sources/b.md", "more");
        let mut walked = Held {
            walked: true,
            ..legacy(first.path())
        };
        if !stale {
            walked.include.clear();
            write(first.path(), MARK, "{}");
        }
        let name = format!("assistant-okg-{stale}-walked");
        let (mock, order, owns) = many(vec![
            (&name, walked),
            ("assistant-okg-second", legacy(second.path())),
        ])
        .await;
        let mut refused = None;
        let clock = async {
            for _ in 0..12 * 60 * 60 {
                for _ in 0..50 {
                    tokio::task::yield_now().await;
                }
                if !order.lock().unwrap().is_empty() {
                    refused.get_or_insert_with(Instant::now);
                }
                advance(Duration::from_secs(1)).await;
            }
        };
        tokio::select! {
            () = super::at_start::run(mock.socket(), owns, Duration::from_secs(5)) => {}
            () = clock => panic!("stale: {stale}: still waiting after 12 h"),
        }
        let waited = refused.expect("a refusal").elapsed();
        assert!(waited > Duration::from_secs(1800), "{waited:?}");
        assert!(first.path().join(MARK).exists(), "stale: {stale}");
        let mut order = order.lock().unwrap().clone();
        order.dedup();
        assert_eq!(
            order,
            [format!("refused {name}"), "assistant-okg-second".into()]
        );
        let logs = logs.contents();
        let lines: Vec<&str> = logs
            .lines()
            .filter(|line| line.contains(&name) && line.contains("next start"))
            .collect();
        assert_eq!(lines.len(), 1, "{logs}");
        assert!(lines[0].contains("still runs another reindex"), "{logs}");
    }
}
