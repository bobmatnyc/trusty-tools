//! #13766: a stale `include_paths` is cleared with no reindex, and an empty
//! index over a folder with documents is reported until its rebuild. Every
//! call goes to the fake daemon in `super::tests`; folders are temporary.

use super::at_start::Own;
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

/// No reindex request reached the search stand-in.
fn assert_no_reindex(daemon: &Arc<Mutex<Daemon>>) {
    let reindexes = sent(daemon, search_rpc::METHOD_INDEX_REINDEX);
    assert!(reindexes.is_empty(), "{reindexes:?}");
}

/// One config write clearing the list, and no reindex.
fn assert_cleared_once(daemon: &Arc<Mutex<Daemon>>) {
    let sets = sent(daemon, SET);
    assert_eq!(sets.len(), 1, "{sets:?}");
    assert_eq!(sets[0]["body"], json!({"include_paths": []}));
    assert_no_reindex(daemon);
    let d = daemon.lock().unwrap();
    assert_eq!(d.config["include_paths"], json!([]));
}

/// The index reads as not connected until the owner's rebuild.
fn assert_needs_rebuild(seen: &Value) {
    assert_eq!(seen["connected"], json!(false), "{seen}");
    let reason = seen["reason"].as_str().unwrap();
    assert!(reason.contains("needs a rebuild"), "{reason}");
    let command = super::repair::rebuild_command("assistant-okg-twin");
    assert!(
        reason.contains(&format!("run `{command}`")),
        "the status must name the rebuild command: {reason}"
    );
}

/// The command in the text has the arguments that trusty-search's own test
/// `reindex_flag_alone_targets_the_registered_root` runs through its real
/// binary, whose `clap` type this crate cannot reach.
#[test]
fn the_rebuild_command_is_one_the_search_cli_accepts() {
    let command = super::repair::rebuild_command("ID");
    let args: Vec<&str> = command.split(' ').collect();
    let run = format!("&[{:?}, {:?}, INDEX_A]", args[1], args[2]);
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../trusty-search/tests/reindex_quantize_env_conflict_8737.rs");
    let source = std::fs::read_to_string(source).unwrap();
    assert!(
        args[0] == "trusty-search" && args[3..] == ["ID"] && source.contains(&run),
        "trusty-search's CLI test does not run this command: {command}"
    );
}

#[tokio::test]
async fn bind_clears_the_legacy_include_paths_and_starts_no_reindex() {
    let tmp = folder();
    let (mock, daemon) = fake(tmp.path(), narrowed(tmp.path(), json!(["notes"]))).await;
    let store = store(tmp.path());
    let bound = super::at(mock.socket(), &store, true).await.unwrap();
    assert_needs_rebuild(&bound);
    assert_cleared_once(&daemon);
    // The list is cleared, so the next start writes nothing either.
    let started = super::check_at_start(mock.socket(), &store, TICK)
        .await
        .unwrap();
    assert_needs_rebuild(&started);
    assert_cleared_once(&daemon);
}

#[tokio::test]
async fn start_clears_the_legacy_include_paths_and_a_second_start_is_quiet() {
    let tmp = folder();
    let (mock, daemon) = fake(tmp.path(), narrowed(tmp.path(), json!(["notes"]))).await;
    for _ in 0..2 {
        let started = super::check_at_start(mock.socket(), &store(tmp.path()), TICK)
            .await
            .unwrap();
        assert_needs_rebuild(&started);
        assert_cleared_once(&daemon);
    }
    // The owner's rebuild fills it; the next start finds it healthy.
    daemon.lock().unwrap().chunks = Some(7);
    let started = super::check_at_start(mock.socket(), &store(tmp.path()), TICK)
        .await
        .unwrap();
    assert_eq!(started["connected"], json!(true), "{started}");
    assert_cleared_once(&daemon);
}

#[tokio::test]
async fn an_empty_folder_is_corrected_once_and_not_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let (mock, daemon) = fake(tmp.path(), narrowed(tmp.path(), json!(["notes"]))).await;
    for _ in 0..2 {
        let started = super::check_at_start(mock.socket(), &store(tmp.path()), TICK)
            .await
            .unwrap();
        assert_eq!(started["connected"], json!(true), "{started}");
        assert_cleared_once(&daemon);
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
        assert_no_reindex(&daemon);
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

#[tokio::test]
async fn a_failed_config_write_asks_for_no_reindex_and_is_retried() {
    let tmp = folder();
    let mut index = narrowed(tmp.path(), json!(["notes"]));
    index.refuse = Some((SET, 1));
    let (mock, daemon) = fake(tmp.path(), index).await;
    let store = store(tmp.path());
    let first = super::check_at_start(mock.socket(), &store, TICK).await;
    assert!(first.is_err(), "{first:?}");
    super::check_at_start(mock.socket(), &store, TICK)
        .await
        .unwrap();
    assert_eq!(daemon.lock().unwrap().config["include_paths"], json!([]));
    assert_no_reindex(&daemon);
}

/// What: search walks an index with 0 chunks by itself after the load, and
/// answers a conflict until that walk ends.
#[tokio::test]
async fn a_correction_refused_by_a_running_walk_is_tried_again() {
    let tmp = folder();
    let index = Daemon {
        walking_sets: 2,
        ..parked(tmp.path())
    };
    let (mock, daemon) = fake(tmp.path(), index).await;
    start(mock.socket(), tmp.path()).await;
    let left = daemon.lock().unwrap().config["include_paths"].clone();
    assert_eq!(
        left,
        json!([]),
        "two conflicts must not stop the correction"
    );
    assert_eq!(sent(&daemon, SET).len(), 3, "two refused writes, then one");
    assert_eq!(sent(&daemon, QUERY).len(), 1, "one query loads the index");
    assert_no_reindex(&daemon);
}

#[tokio::test]
async fn a_conflict_past_the_bound_is_reported_as_refused() {
    let tmp = folder();
    let mut index = narrowed(tmp.path(), json!(["notes"]));
    index.walking_sets = usize::MAX;
    let (mock, daemon) = fake(tmp.path(), index).await;
    let started = super::check_at_start(mock.socket(), &store(tmp.path()), TICK).await;
    let logged = super::at_start::problem(&started).unwrap();
    assert!(
        logged.contains("the correction was refused"),
        "a conflict past the bound must be logged as refused: {logged}"
    );
    assert!(!logged.contains("not checked"), "{logged}");
    let tries = super::repair::CLEAR_TRIES as usize;
    assert_eq!(sent(&daemon, SET).len(), tries, "one write for each try");
    let kept = daemon.lock().unwrap().config["include_paths"].clone();
    assert_eq!(kept, json!(["notes"]));
    assert_no_reindex(&daemon);
}

#[tokio::test]
async fn a_refusal_other_than_a_conflict_is_not_tried_again() {
    let tmp = folder();
    let mut index = narrowed(tmp.path(), json!(["notes"]));
    index.refuse = Some((SET, usize::MAX));
    let (mock, daemon) = fake(tmp.path(), index).await;
    let started = super::check_at_start(mock.socket(), &store(tmp.path()), TICK).await;
    let logged = super::at_start::problem(&started).unwrap();
    assert!(
        logged.contains("the correction was refused"),
        "a refused write must be logged as refused: {logged}"
    );
    let writes = sent(&daemon, SET).len();
    assert_eq!(writes, 1, "only a conflict is tried again");
}

/// One start whose first write meets a walk; `meanwhile` happens in the wait.
async fn changed_in_the_wait(
    root: &Path,
    meanwhile: fn(&mut Daemon),
) -> (anyhow::Result<Value>, Arc<Mutex<Daemon>>) {
    let mut index = narrowed(root, json!(["notes"]));
    index.walking_sets = 1;
    index.meanwhile = Some(meanwhile);
    let (mock, daemon) = fake(root, index).await;
    let started = super::check_at_start(mock.socket(), &store(root), TICK).await;
    (started, daemon)
}

#[tokio::test]
async fn a_value_set_during_the_wait_is_kept() {
    let tmp = folder();
    let (started, daemon) = changed_in_the_wait(tmp.path(), |d| {
        d.config["include_paths"] = json!(["private"]);
    })
    .await;
    let kept = daemon.lock().unwrap().config["include_paths"].clone();
    assert_eq!(kept, json!(["private"]), "a value set in the wait is kept");
    assert_eq!(sent(&daemon, SET).len(), 1, "no write after the change");
    started.expect("a start that finds the value changed is no failure");
}

#[tokio::test]
async fn an_index_that_changes_root_during_the_wait_is_not_written() {
    let tmp = folder();
    let (started, daemon) = changed_in_the_wait(tmp.path(), |d| {
        d.listed = Some(json!({"id": "assistant-okg-twin", "root_path": "/"}));
    })
    .await;
    let writes = sent(&daemon, SET).len();
    assert_eq!(writes, 1, "an index with another root must not be written");
    let error = format!("{:#}", started.expect_err("another root is an error"));
    assert!(
        error.contains("another root"),
        "the error must name the changed root: {error}"
    );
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
        assert_needs_rebuild(&seen);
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
    assert!(
        !reason.contains(&tmp.path().display().to_string()),
        "the reason must name no local path: {reason}"
    );
}

#[test]
fn a_start_logs_every_result_but_a_healthy_one() {
    assert_eq!(
        super::at_start::problem(&Ok(json!({"connected": true}))),
        None
    );
    let empty = Ok(json!({"connected": false, "reason": "needs a rebuild"}));
    assert_eq!(super::at_start::problem(&empty).unwrap(), "needs a rebuild");
    let absent = super::at_start::problem(&Err(anyhow::anyhow!("no daemon"))).unwrap();
    assert!(absent.contains("no daemon") && absent.contains("next start"));
}

const QUERY: &str = "search.query";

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
    assert_cleared_once(&daemon);
    assert_eq!(sent(&daemon, QUERY).len(), 3);
    assert_eq!(daemon.lock().unwrap().chunks, Some(0));
    // Parked again: the next start corrects nothing a second time.
    daemon.lock().unwrap().parked = true;
    start(mock.socket(), tmp.path()).await;
    assert_cleared_once(&daemon);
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
    assert_needs_rebuild(&bound.unwrap());
    assert_cleared_once(&daemon);
}

/// Guards that a start adds no setting: the exclusions a bind completes
/// (#10740) are not written at a start.
#[tokio::test]
async fn a_start_writes_only_the_cleared_include_paths() {
    let tmp = folder();
    let mut index = narrowed(tmp.path(), json!(["notes"]));
    index.config["exclude_globs"] = json!(["drafts/**"]);
    let (mock, daemon) = fake(tmp.path(), index).await;
    for _ in 0..2 {
        start(mock.socket(), tmp.path()).await;
        assert_cleared_once(&daemon);
    }
    let d = daemon.lock().unwrap();
    assert_eq!(d.config["exclude_globs"], json!(["drafts/**"]));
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
        assert_cleared_once(&daemon);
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
/// start loads it only for the legacy list.
#[tokio::test]
async fn a_parked_index_that_needs_nothing_is_not_loaded() {
    use trusty_search::service::persistence::{PersistedIndex, save_index_registry_at};
    for (include, loads) in [
        (vec![], 0),
        (vec!["private".to_owned()], 0),
        (vec!["notes".to_owned()], 1),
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
        start(mock.socket(), tmp.path()).await;
        assert_eq!(sent(&daemon, QUERY).len(), loads, "{include:?}");
        assert_eq!(sent(&daemon, SET).len(), loads, "{include:?}");
        assert_no_reindex(&daemon);
    }
}

/// Guards what must stay: a bind creates the index and asks for no reindex;
/// one over documents reads as not connected until its rebuild.
#[tokio::test]
async fn a_new_index_asks_for_no_reindex() {
    let empty = tempfile::tempdir().unwrap();
    let (mock, daemon) = fake(empty.path(), Daemon::default()).await;
    let bound = super::at(mock.socket(), &store(empty.path()), true).await;
    assert_eq!(bound.unwrap()["connected"], json!(true));
    assert_no_reindex(&daemon);

    let tmp = folder();
    let (mock, daemon) = fake(tmp.path(), Daemon::default()).await;
    let bound = super::at(mock.socket(), &store(tmp.path()), true).await;
    assert_needs_rebuild(&bound.unwrap());
    assert_no_reindex(&daemon);
}
