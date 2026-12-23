//! A shared set's server that did not connect is retried on a later ask
//! (#14134).
//!
//! Why: at login trusty-memory's handshake missed its bound, and every ask of
//! the daemon ran without memory until a restart.
//! What: real stdio fake servers from a temp `servers.toml` that log each
//! start to a file; a 1 s handshake bound and a zero or one-hour backoff, so
//! nothing waits on the production 10 s bound or 30 s wait. The backoff
//! arithmetic is checked on synthetic instants.
//! Test: this module IS the test surface.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::mcp_startup_tests::{answering_server, counting_server, servers_toml, spawn_count};
use super::{Scripted, instance, text};
use crate::ask::shared_mcp::{Backoff, McpRetryPolicy};
use crate::ask::{AskEngine, SharedMcp};

const MEMORY_TOOL: &str = "mcp__trusty-memory__memory_recall";
const SEARCH_TOOL: &str = "mcp__trusty-search__search";

/// A 1 s handshake bound; each failed server is due again after `wait`.
fn policy(wait: Duration) -> McpRetryPolicy {
    McpRetryPolicy {
        first: wait,
        cap: wait,
        handshake: Duration::from_secs(1),
    }
}

/// A server that logs each start to `spawns`; on its first start it runs
/// `first` (a hang or an exit), on every later one it answers with `tool`
/// after `delay_secs`.
fn first_start_fails(spawns: &Path, tool: &str, first: &str, delay_secs: u32) -> String {
    let body = answering_server(tool, delay_secs);
    let body = body.trim_start_matches("#!/bin/sh\n");
    let log = spawns.display();
    format!(
        "#!/bin/sh\necho spawned >> '{log}'\nif [ \"$(wc -l < '{log}')\" -le 1 ]; then {first}; fi\n{body}"
    )
}

/// A server that logs each start to `spawns` and exits before the handshake.
fn dead_server(spawns: &Path) -> String {
    format!(
        "#!/bin/sh\necho spawned >> '{}'\nexit 0\n",
        spawns.display()
    )
}

/// The tool names of the current set in `shared`, and its unconnected servers.
fn current(shared: &SharedMcp) -> (Vec<String>, Vec<String>) {
    let cell = shared.cell();
    let slot = cell.get().expect("the set was loaded");
    let set = slot.current();
    (set.diagnostics().tools.clone(), set.unconnected().to_vec())
}

/// #14134 (a): trusty-memory's first handshake times out at load; the next
/// ask retries it and the model request carries its tool. Asks after that
/// never start it again. Fails on the code before #14134, which kept the
/// set of the first load for the daemon's life.
#[cfg(unix)]
#[tokio::test]
async fn a_server_that_times_out_first_joins_a_later_ask() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let log = tmp.path().join("trusty-memory.spawns");
    let toml = servers_toml(
        tmp.path(),
        &[(
            "trusty-memory",
            first_start_fails(&log, "memory_recall", "sleep 30", 0),
        )],
    );
    let shared = SharedMcp::with_retry_policy(policy(Duration::ZERO));
    let llm = Arc::new(Scripted::new(vec![text("one"), text("two")]));
    let engine = AskEngine::new(home, llm.clone())
        .with_mcp_config(toml)
        .with_shared_mcp(shared.clone());

    engine.start_mcp().await;
    let (tools, unconnected) = current(&shared);
    assert!(tools.is_empty(), "the first handshake timed out: {tools:?}");
    assert_eq!(unconnected, ["trusty-memory"]);

    engine.ask("first").await.expect("the first ask answers");
    engine.ask("second").await.expect("the second ask answers");

    let requests = llm.requests();
    assert_eq!(requests.len(), 2, "one model request per ask");
    for request in &requests {
        let tools = serde_json::to_string(&request.tools).expect("serialise tools");
        assert!(
            tools.contains(MEMORY_TOOL),
            "the retried server is offered: {tools}"
        );
    }
    assert_eq!(
        spawn_count(&log),
        2,
        "one timed-out start, one retry, and no start after it connected",
    );
    assert!(current(&shared).1.is_empty(), "nothing is left to retry");
}

/// #14134 (b): a server that never answers is retried no sooner than its
/// wait; with a one-hour wait, three asks start it no second time, and each
/// still runs with the healthy server.
#[cfg(unix)]
#[tokio::test]
async fn a_dead_server_is_not_retried_before_its_wait() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let dead = tmp.path().join("trusty-memory.spawns");
    let toml = servers_toml(
        tmp.path(),
        &[
            ("trusty-memory", dead_server(&dead)),
            ("trusty-search", answering_server("search", 0)),
        ],
    );
    let shared = SharedMcp::with_retry_policy(policy(Duration::from_secs(3600)));
    let llm = Arc::new(Scripted::new(vec![text("1"), text("2"), text("3")]));
    let engine = AskEngine::new(home, llm.clone())
        .with_mcp_config(toml)
        .with_shared_mcp(shared.clone());

    engine.start_mcp().await;
    for question in ["one", "two", "three"] {
        engine.ask(question).await.expect("the ask answers");
    }

    assert_eq!(spawn_count(&dead), 1, "no retry before the wait is over");
    for request in llm.requests() {
        let tools = serde_json::to_string(&request.tools).expect("serialise tools");
        assert!(
            tools.contains(SEARCH_TOOL),
            "the healthy server stays: {tools}"
        );
        assert!(
            !tools.contains(MEMORY_TOOL),
            "the dead server is not offered: {tools}"
        );
    }
    assert_eq!(current(&shared).1, ["trusty-memory"], "still to be retried");
}

/// #14134 (c): with every ask allowed to retry, the dead server is retried
/// but the connected one is started once, and every request carries its tool.
#[cfg(unix)]
#[tokio::test]
async fn a_connected_server_is_never_spawned_again() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let dead = tmp.path().join("trusty-memory.spawns");
    let healthy = tmp.path().join("trusty-search.spawns");
    let toml = servers_toml(
        tmp.path(),
        &[
            ("trusty-memory", dead_server(&dead)),
            ("trusty-search", counting_server(&healthy, "search", 0)),
        ],
    );
    let shared = SharedMcp::with_retry_policy(policy(Duration::ZERO));
    let llm = Arc::new(Scripted::new(vec![text("1"), text("2"), text("3")]));
    let engine = AskEngine::new(home, llm.clone())
        .with_mcp_config(toml)
        .with_shared_mcp(shared.clone());

    engine.start_mcp().await;
    for question in ["one", "two", "three"] {
        engine.ask(question).await.expect("the ask answers");
    }

    assert_eq!(
        spawn_count(&healthy),
        1,
        "the connected server is never re-spawned"
    );
    assert!(spawn_count(&dead) >= 2, "the dead server was retried");
    for request in llm.requests() {
        let tools = serde_json::to_string(&request.tools).expect("serialise tools");
        assert!(
            tools.contains(SEARCH_TOOL),
            "the connected server stays: {tools}"
        );
    }
}

/// #14134: two asks arriving together while a server is due run one retry;
/// the second goes on with the current set instead of starting it again.
#[cfg(unix)]
#[tokio::test]
async fn concurrent_asks_run_one_retry() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let log = tmp.path().join("trusty-memory.spawns");
    // First start exits; every later one answers after 1 s, so the retry is
    // still running when the second caller arrives.
    let body = first_start_fails(&log, "memory_recall", "exit 0", 1);
    let toml = servers_toml(tmp.path(), &[("trusty-memory", body)]);
    let mut slow = policy(Duration::ZERO);
    slow.handshake = Duration::from_secs(5);
    let shared = SharedMcp::with_retry_policy(slow);
    let llm = Arc::new(Scripted::new(vec![]));
    let engine = AskEngine::new(home, llm)
        .with_mcp_config(toml)
        .with_shared_mcp(shared.clone());
    let root = engine.project_root().expect("project root");

    engine.start_mcp().await;
    assert_eq!(spawn_count(&log), 1);
    let (a, b) = tokio::join!(engine.mcp_tools(&root), engine.mcp_tools(&root));
    let (a, b) = (a.expect("first caller"), b.expect("second caller"));

    assert_eq!(spawn_count(&log), 2, "one retry for two concurrent callers");
    let offered = |set: &crate::ask::shared_mcp::LoadedMcp| {
        set.diagnostics().tools.iter().any(|t| t == MEMORY_TOOL)
    };
    assert!(
        offered(&a) || offered(&b),
        "the retrying caller has the tool"
    );
    let after = engine.mcp_tools(&root).await.expect("a later caller");
    assert!(offered(&after), "a later caller has the tool");
    assert_eq!(
        spawn_count(&log),
        2,
        "a connected server is not started again"
    );
}

/// Rewrite `toml` to name one trusty-search server, `script`, spawned with
/// `serve --index <index>`.
fn search_on_index(toml: &Path, script: &Path, index: &str) {
    let body = format!(
        "[[servers]]\nname = \"trusty-search\"\n[servers.transport]\ntype = \"stdio\"\n\
         command = {:?}\nargs = [\"serve\", \"--index\", {index:?}]\n",
        script.display().to_string(),
    );
    std::fs::write(toml, body).expect("write servers.toml");
}

/// #14134 / #13633 M2: trusty-search misses its handshake at load under
/// `--index a`; the file is then rewritten to `--index b`, and the retry
/// spawns it on `b`. The ask must not hold searches to `a`: the two reads
/// differ, so the pin is `None` and every search is refused. Fails on
/// c7b6a4c712, whose merge kept the first load's pin.
#[cfg(unix)]
#[tokio::test]
async fn a_retried_search_server_on_another_index_refuses_every_search() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let log = tmp.path().join("trusty-search.spawns");
    let toml = servers_toml(
        tmp.path(),
        &[(
            "trusty-search",
            first_start_fails(&log, "search", "sleep 30", 0),
        )],
    );
    let script = tmp.path().join("trusty-search.sh");
    search_on_index(&toml, &script, "a");
    let shared = SharedMcp::with_retry_policy(policy(Duration::ZERO));
    let llm = Arc::new(Scripted::new(vec![text("one")]));
    let engine = AskEngine::new(home, llm.clone())
        .with_mcp_config(&toml)
        .with_shared_mcp(shared.clone());

    engine.start_mcp().await;
    let first = shared.cell().get().expect("the set was loaded").current();
    assert_eq!(first.unconnected(), ["trusty-search"]);
    assert_eq!(
        first.search_pin(),
        Some("a"),
        "the load's pin is read from the file"
    );

    search_on_index(&toml, &script, "b");
    engine.ask("search okg").await.expect("the ask answers");

    assert_eq!(spawn_count(&log), 2, "the retry spawned the server");
    let after = shared.cell().get().expect("the set was loaded").current();
    assert!(after.unconnected().is_empty(), "the retry connected");
    assert_eq!(
        after.search_pin(),
        None,
        "the server now runs on `b`; a pin of `a` would let unnamed searches reach `b`",
    );
}

/// #14134 Fail-Open Check, the `Err` arm of the retry: the `[mcp]` table no
/// longer parses when a retry is due, so `load_mcp` refuses it. The load
/// answers with the old set, the server stays unconnected, and its wait
/// doubles. `mcp_tools` is called directly: an ask's own config read
/// refuses such a table before the load (see `a_malformed_mcp_table_refuses_the_mcp_load`).
#[cfg(unix)]
#[tokio::test]
async fn a_refused_retry_keeps_the_set_and_doubles_the_wait() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let config = home.config_path();
    let dead = tmp.path().join("trusty-memory.spawns");
    let toml = servers_toml(
        tmp.path(),
        &[
            ("trusty-memory", dead_server(&dead)),
            ("trusty-search", answering_server("search", 0)),
        ],
    );
    let first = Duration::from_millis(100);
    let mut retry = policy(first);
    retry.cap = Duration::from_secs(60);
    let shared = SharedMcp::with_retry_policy(retry);
    let engine = AskEngine::new(home, Arc::new(Scripted::new(vec![])))
        .with_mcp_config(&toml)
        .with_shared_mcp(shared.clone());
    let root = engine.project_root().expect("project root");

    engine.start_mcp().await;
    assert_eq!(spawn_count(&dead), 1);
    tokio::time::sleep(first + Duration::from_millis(50)).await;
    std::fs::write(&config, "[mcp]\nservers = \"not-a-list\"\n").expect("write config");
    let refused_from = Instant::now();
    let set = engine
        .mcp_tools(&root)
        .await
        .expect("a refused retry is no refused load");

    let tools = &set.diagnostics().tools;
    assert!(
        tools.iter().any(|t| t == SEARCH_TOOL),
        "the old set: {tools:?}"
    );
    assert!(
        !tools.iter().any(|t| t == MEMORY_TOOL),
        "nothing joined: {tools:?}"
    );
    assert_eq!(spawn_count(&dead), 1, "the refused retry spawned nothing");
    assert_eq!(current(&shared).1, ["trusty-memory"], "still to be retried");
    let cell = shared.cell();
    let slot = cell.get().expect("the set was loaded");
    let (next_at, delay) = slot.wait_of("trusty-memory").expect("a wait");
    assert_eq!(delay, first * 2, "the wait doubled");
    assert!(
        next_at >= refused_from + first * 2,
        "not due again before first * 2",
    );
}

/// #14134: each wait is due no sooner than it says, doubles after each
/// failure up to the cap, and a settled server is not due.
#[test]
fn the_wait_doubles_up_to_the_cap() {
    let policy = McpRetryPolicy {
        first: Duration::from_secs(10),
        cap: Duration::from_secs(40),
        handshake: Duration::from_secs(1),
    };
    let names = ["m".to_string()];
    let t0 = Instant::now();
    let at = |secs: u64| t0 + Duration::from_secs(secs);
    let mut backoff = Backoff::new(policy, &names, t0);

    assert!(
        backoff.due(&names, at(9)).is_empty(),
        "not before the first wait"
    );
    assert_eq!(backoff.due(&names, at(10)), names);
    assert_eq!(backoff.failed("m", at(10)), Duration::from_secs(20));
    assert!(
        backoff.due(&names, at(29)).is_empty(),
        "not before the doubled wait"
    );
    assert_eq!(backoff.due(&names, at(30)), names);
    assert_eq!(backoff.failed("m", at(30)), Duration::from_secs(40));
    assert_eq!(
        backoff.failed("m", at(70)),
        Duration::from_secs(40),
        "capped"
    );
    backoff.settled("m");
    assert!(
        backoff.due(&names, at(1000)).is_empty(),
        "a server seen afresh waits its first wait",
    );
}
