//! The "also bound to another assistant" check on aliased palaces (#13550).
//!
//! Why: the check compared configured names only, so an assistant whose palace
//! name is an alias for another assistant's palace read that palace.
//! What: each test runs in a child process whose trusty-memory data directory
//! is a temp dir, because the directory comes from process-wide environment
//! and an alias file seen by a sibling test would change its result.
//! Test: this module IS the test surface.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};
use trusty_common::palace_alias::{
    PalaceAliasStore, canonical_palace_id, default_palace_registry_dir,
};

use super::{MemoryPolicy, resolve_at, state_path};
use crate::ask::memory_read::{
    MEMORY_SERVER, MEMORY_UNAVAILABLE, NO_MEMORIES_YET, OwnPalace, READ_FAILED, checked_palace_in,
    own_palace_in, wrap,
};
use crate::ask::memory_write::write_palace_in;
use crate::assistants::{
    AssistantHome, AssistantInstanceId, derived_palace, own_palace_for, read_memory_config,
};
use crate::tools::assistant_memory::m47_tests::run_bound;
use crate::uds_mock;

/// Set in the child process that runs a test's body.
const CHILD: &str = "TRUSTY_PALACE_ALIAS_TEST_CHILD";
/// Where a child's trusty-memory data directory sits.
const DATA_DIR: &str = "TRUSTY_DATA_DIR_OVERRIDE";
/// A fact in the other assistant's palace.
const FOREIGN: &str = "FOREIGN-FACT the gate code is 4471";
/// A fact in the asking assistant's own palace.
const OWN_FACT: &str = "OWN-FACT parking spot is B12";

/// Whether this process is the child that runs `test`'s body; in the parent,
/// run that child, with `env` (values relative to its temp root) on top of the
/// temp data directory, and fail unless exactly that one test passed.
fn in_child(test: &str, env: &[(&str, &str)]) -> bool {
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    run_child(
        &format!("assistants::memory_policy::alias_tests::{test}"),
        env,
    );
    false
}

/// [`in_child`] for the test at crate path `path`, in any module; in the
/// child, `palaces` exist on disk before the body runs (#13892).
///
/// Why: a list or knowledge-graph read is sent only to an own palace with a
/// store on disk, so a test of what such a read sends needs one, and only an
/// isolated data directory may hold it.
pub(crate) fn in_isolated_child(path: &str, palaces: &[&str]) -> bool {
    if std::env::var_os(CHILD).is_some() {
        let registry = default_palace_registry_dir().expect("registry dir");
        for palace in palaces {
            create_palace(&registry, palace);
        }
        return true;
    }
    run_child(path, &[]);
    false
}

/// Run the test at crate path `path` alone in a child process with a temp
/// data directory and `env` on top; fail unless exactly that test passed.
fn run_child(path: &str, env: &[(&str, &str)]) {
    let root = tempfile::tempdir().expect("tempdir");
    let mut child = std::process::Command::new(std::env::current_exe().expect("test binary"));
    child
        .args(["--exact", path])
        .env(CHILD, root.path())
        .env("HOME", root.path())
        .env(DATA_DIR, root.path().join("data"))
        .env_remove("TRUSTY_MEMORY_SOCKET");
    for (key, value) in env {
        child.env(key, root.path().join(value));
    }
    let output = child.output().expect("run the child test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Two assistants, `home-a` and `home-b`, with no palace configured.
struct Two {
    _tmp: tempfile::TempDir,
    dirs: Vec<PathBuf>,
    root: PathBuf,
    a: AssistantHome,
    b: AssistantHome,
}

impl Two {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("agents");
        std::fs::create_dir(&dir).expect("mkdir agents");
        let base = "[agent]\nname='assistant'\nrole='assistant'\nmodel='fixture'\ndescription='fixture'\n[llm]\nmax_tokens=128\ntemperature=0.0\n[system_prompt]\ncontent='fixture'\n";
        std::fs::write(dir.join("assistant.toml"), base).expect("write base");
        for name in ["home-a", "home-b"] {
            let config = base.replace(
                "name='assistant'",
                &format!("name='{name}'\nextends='assistant'"),
            );
            std::fs::write(dir.join(format!("{name}.toml")), config).expect("write instance");
        }
        // The policy store refuses a symlinked path, such as macOS `/var`.
        let root = tmp.path().canonicalize().expect("canonical").join("homes");
        let home = |id: &str| {
            let id = AssistantInstanceId::new(id).expect("valid id");
            let home = AssistantHome::under(&root, id);
            home.ensure().expect("ensure");
            home
        };
        let (a, b) = (home("home-a"), home("home-b"));
        Self {
            _tmp: tmp,
            dirs: vec![dir],
            root,
            a,
            b,
        }
    }

    /// What each caller of the check answers for `home-a`: the ask reads, the
    /// ask writes, and the memory tools' policy. The policy runs last, because
    /// it pins the palace it accepts.
    fn answers(&self) -> [(&'static str, Result<String, String>); 3] {
        let read = own_palace_in(&self.dirs, &self.a);
        let (own, _) =
            own_palace_for(&self.a, None, &read_memory_config(&self.a)).expect("own palace");
        let name = own.trim().to_string();
        // #13892: the id the first check reached, else the name itself.
        let reached = checked_palace_in(&self.dirs, &self.a).map(|own| own.reached);
        let reached = reached.unwrap_or_else(|_| name.clone());
        let own = OwnPalace { name, reached };
        let write = write_palace_in(&self.dirs, &self.a, Ok(own)).map(|own| own.name);
        let policy = resolve_at(&self.dirs, self.root.clone(), "home-a", None)
            .map(|policy| policy.namespace)
            .map_err(|e| e.to_string());
        [("read", read), ("write", write), ("policy", policy)]
    }

    /// Every caller refuses, each with `reason` in its error.
    fn assert_refused(&self, reason: &str, case: &str) {
        for (caller, answer) in self.answers() {
            let refused = answer.expect_err(&format!("{case}: {caller} is not refused"));
            assert!(refused.contains(reason), "{case}: {caller}: {refused}");
        }
    }

    /// Every caller accepts `palace`.
    fn assert_accepted(&self, palace: &str, case: &str) {
        for (caller, answer) in self.answers() {
            assert_eq!(answer.as_deref(), Ok(palace), "{case}: {caller}");
        }
    }
}

/// Configure `palace` as `home`'s `[memory] palace`.
fn configure(home: &AssistantHome, palace: &str) {
    std::fs::write(
        home.config_path(),
        format!("[memory]\npalace = \"{palace}\"\n"),
    )
    .expect("write config");
}

/// Bind `palace` as the first `[[stores]]` palace of `id`.
fn bind(two: &Two, id: &str, palace: &str) {
    let path = two.dirs[0].join(format!("{id}.toml"));
    let raw = std::fs::read_to_string(&path).expect("read instance");
    let bound = format!("{raw}\n[[stores]]\nname='{id}'\npalace='{palace}'\n");
    std::fs::write(&path, bound).expect("write instance");
}

/// Pin `palace` as `home`'s memory namespace.
fn pin(home: &AssistantHome, palace: &str) {
    let policy = json!({
        "assistant_id": home.id().as_str(),
        "namespace": palace,
        "revision": "r",
        "cross_palace_query": false,
    });
    let path = state_path(home);
    std::fs::create_dir_all(path.parent().expect("state dir")).expect("mkdir state");
    std::fs::write(path, policy.to_string()).expect("write state");
}

/// Put a palace named `id` on disk under `registry`.
fn create_palace(registry: &Path, id: &str) {
    std::fs::create_dir_all(registry.join(id)).expect("mkdir palace");
    std::fs::write(registry.join(id).join("palace.json"), "{}").expect("write palace.json");
}

/// Make `alias` redirect to `target` under `registry`.
fn alias(registry: &Path, alias: &str, target: &str) {
    PalaceAliasStore::register_alias(registry, alias, target).expect("register alias");
}

/// The recall page of a daemon that resolved `palace` to `resolved`: one hit
/// of that palace, holding `content`.
fn page(palace: &str, resolved: &str, content: &str) -> Value {
    json!({
        "palace": palace,
        "resolved_palace": resolved,
        "results": [{ "palace_id": resolved, "content": content }],
    })
}

/// A trusty-memory read that records its call and answers `page`.
struct FixedRead {
    name: String,
    page: Value,
    calls: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl ToolExecutor for FixedRead {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        json!({ "type": "function", "function": { "name": self.name, "parameters": {} } })
    }

    async fn execute(&self, _args: Value) -> ToolResult {
        self.calls
            .lock()
            .expect("calls lock")
            .push(self.name.clone());
        ToolResult::ok(self.page.to_string())
    }
}

/// The ask's reads `tools` for `home-a`, checked now, over a server that
/// answers each call with `page` and records it in `calls`.
fn ask_reads(
    two: &Two,
    tools: &[&str],
    page: &Value,
    calls: &Arc<Mutex<Vec<String>>>,
) -> Vec<Arc<dyn ToolExecutor>> {
    let names: Vec<String> = tools
        .iter()
        .map(|tool| composed_name(MEMORY_SERVER, tool))
        .collect();
    let mut server = ToolRegistry::new();
    for name in &names {
        server.register(Arc::new(FixedRead {
            name: name.clone(),
            page: page.clone(),
            calls: Arc::clone(calls),
        }));
    }
    wrap(&server, names, checked_palace_in(&two.dirs, &two.a)).1
}

/// `home-a`'s recalls, each held to the palace the check approved when this
/// was built: the ask's `memory_recall`, and the bound `memory_recall` and
/// `memory_recall_deep`.
struct Recalls {
    ask: Arc<dyn ToolExecutor>,
    policy: MemoryPolicy,
    page: Value,
}

impl Recalls {
    /// The recalls of a daemon that will answer `page`.
    fn checked(two: &Two, page: Value) -> Self {
        let ask = ask_reads(two, &["memory_recall"], &page, &Arc::default()).remove(0);
        let policy =
            resolve_at(&two.dirs, two.root.clone(), "home-a", None).expect("the check accepts");
        Self { ask, policy, page }
    }

    /// `(caller, whether it is an error, its text)` for every recall.
    async fn run(&self) -> Vec<(&'static str, bool, String)> {
        let query = json!({ "query": "code" });
        let asked = self.ask.execute(query.clone()).await;
        let mut out = vec![("ask", asked.is_error(), asked.content().to_string())];
        let daemon = uds_mock::spawn(uds_mock::always(self.page.clone())).await;
        for tool in ["memory_recall", "memory_recall_deep"] {
            let bound = run_bound(daemon.socket(), &self.policy, tool, query.clone()).await;
            out.push((tool, bound.is_error(), bound.content().to_string()));
        }
        out
    }

    /// Every recall returns the page's hit.
    async fn assert_kept(&self, case: &str) {
        for (caller, error, text) in self.run().await {
            assert!(!error, "{case}: {caller}: {text}");
            assert!(text.contains(OWN_FACT), "{case}: {caller}: {text}");
        }
    }

    /// Every recall fails as "memory could not be checked" (#13891): no page
    /// that reads as "nothing is saved", no narrower query, and nothing of the
    /// page's hit or of the palace it came from.
    async fn assert_unchecked(&self, case: &str) {
        let content = self.page["results"][0]["content"].as_str();
        let resolved = self.page["resolved_palace"].as_str();
        for (caller, error, text) in self.run().await {
            assert!(error, "{case}: {caller}: {text}");
            if caller == "ask" {
                assert_eq!(text, READ_FAILED, "{case}");
            } else {
                assert!(
                    text.contains("memory could not be checked"),
                    "{case}: {caller}: {text}"
                );
            }
            assert!(!text.contains("narrower"), "{case}: {caller}: {text}");
            for hidden in [content, resolved].into_iter().flatten() {
                assert!(!text.contains(hidden), "{case}: {caller}: {text}");
            }
        }
    }
}

/// Why: #13550 — home-a's palace name is an alias for home-b's palace, so
/// each read ran against home-b's palace and returned its facts. Every read is
/// refused now, before any call.
#[tokio::test]
async fn an_alias_to_another_assistants_palace_reads_nothing_from_it() {
    if !in_child(
        "an_alias_to_another_assistants_palace_reads_nothing_from_it",
        &[],
    ) {
        return;
    }
    let registry = default_palace_registry_dir().expect("registry dir");
    let two = Two::new();
    configure(&two.a, "a-notes");
    configure(&two.b, "b-notes");
    create_palace(&registry, "b-notes");
    alias(&registry, "a-notes", "b-notes");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let reads = ask_reads(
        &two,
        &["memory_recall", "memory_list", "kg_query"],
        &page("a-notes", "b-notes", FOREIGN),
        &calls,
    );

    assert_eq!(reads.len(), 3, "every read is offered");
    for read in reads {
        let result = read.execute(json!({ "query": "code" })).await;
        let (name, text) = (read.name(), result.content());
        assert!(!text.contains(FOREIGN), "{name}: {text}");
        assert!(result.is_error(), "{name}: {text}");
        assert_eq!(text, MEMORY_UNAVAILABLE, "{name}");
    }
    let calls = calls.lock().expect("calls lock");
    assert!(calls.is_empty(), "calls made: {calls:?}");
}

/// Why: #13550 — either assistant's name may be the alias, or both, and the
/// other one may use its derived palace. Every caller of the check refuses.
#[test]
fn two_names_reaching_one_palace_are_refused_by_every_caller() {
    if !in_child(
        "two_names_reaching_one_palace_are_refused_by_every_caller",
        &[],
    ) {
        return;
    }
    let registry = default_palace_registry_dir().expect("registry dir");
    let b_derived = derived_palace("home-b");
    for palace in ["shared", b_derived.as_str()] {
        create_palace(&registry, palace);
    }
    alias(&registry, "alias-one", "shared");
    alias(&registry, "alias-two", "shared");
    alias(&registry, "alias-b-derived", &b_derived);
    let cases = [
        ("a is the alias", "alias-one", Some("shared")),
        ("b is the alias", "shared", Some("alias-one")),
        ("both are aliases", "alias-one", Some("alias-two")),
        ("a aliases b's derived palace", "alias-b-derived", None),
    ];
    for (case, a_name, b_name) in cases {
        let two = Two::new();
        configure(&two.a, a_name);
        if let Some(name) = b_name {
            configure(&two.b, name);
        }
        two.assert_refused("also bound to home-b", case);
    }
}

/// Control: an alias no other assistant reaches, a palace of its own, and a
/// palace that does not exist yet are each accepted, and the configured name
/// is kept. Checking creates nothing in the data directory.
#[test]
fn an_unshared_palace_is_accepted_under_any_name() {
    if !in_child("an_unshared_palace_is_accepted_under_any_name", &[]) {
        return;
    }
    let fresh = Two::new();
    fresh.assert_accepted(&derived_palace("home-a"), "no palace on disk");
    let data = PathBuf::from(std::env::var_os(DATA_DIR).expect("data dir"));
    assert!(!data.exists(), "the check created {}", data.display());

    let registry = default_palace_registry_dir().expect("registry dir");
    create_palace(&registry, "real");
    create_palace(&registry, "b-notes");
    alias(&registry, "a-alias", "real");
    for (case, name) in [
        ("an alias of its own", "a-alias"),
        ("an unaliased palace", "real"),
        ("a palace not created yet", "new-notes"),
    ] {
        let two = Two::new();
        configure(&two.a, name);
        configure(&two.b, "b-notes");
        two.assert_accepted(name, case);
    }
}

/// Why: #13550 — an alias file that cannot be read may hold an alias to the
/// other assistant's palace, so a name with no palace of its own is refused.
/// Names that all have a palace need no alias and are still accepted.
#[test]
fn an_unreadable_alias_file_refuses_a_name_without_a_palace() {
    if !in_child(
        "an_unreadable_alias_file_refuses_a_name_without_a_palace",
        &[],
    ) {
        return;
    }
    let registry = default_palace_registry_dir().expect("registry dir");
    // A directory in the file's place fails every read, for any user.
    std::fs::create_dir(registry.join("palace_aliases.json")).expect("mkdir");
    let two = Two::new();
    configure(&two.a, "a-notes");
    configure(&two.b, "b-notes");
    two.assert_refused("Cannot tell which palace", "no palace on disk");

    for palace in ["a-notes", "b-notes"] {
        create_palace(&registry, palace);
    }
    for unconfigured in ["assistant", "home-b"] {
        create_palace(&registry, &derived_palace(unconfigured));
    }
    two.assert_accepted("a-notes", "every palace on disk");
}

/// Why: #13550 — with no usable data directory no alias can be ruled out.
#[test]
fn an_unresolvable_data_directory_refuses() {
    // The root directory is refused as a data directory; joining an absolute
    // path onto the child's temp root yields that path.
    if !in_child("an_unresolvable_data_directory_refuses", &[(DATA_DIR, "/")]) {
        return;
    }
    let two = Two::new();
    configure(&two.a, "a-notes");
    configure(&two.b, "b-notes");
    two.assert_refused("Cannot tell which palace", "no data directory");
}

/// Why: #13550 — `TRUSTY_MEMORY_SOCKET` points the reads at another daemon;
/// the aliases that count are the ones beside that daemon's socket.
#[test]
fn the_aliases_are_those_of_the_daemon_the_reads_dial() {
    if !in_child(
        "the_aliases_are_those_of_the_daemon_the_reads_dial",
        &[("TRUSTY_MEMORY_SOCKET", "other/trusty-memory.sock")],
    ) {
        return;
    }
    let registry = PathBuf::from(std::env::var_os(CHILD).expect("child root")).join("other");
    create_palace(&registry, "b-notes");
    alias(&registry, "a-notes", "b-notes");
    let two = Two::new();
    configure(&two.a, "a-notes");
    configure(&two.b, "b-notes");
    two.assert_refused("also bound to home-b", "another daemon's alias");
}

/// Run the test `test` in a child whose reads dial `daemon`; whether this is
/// that child. A parent that serves `daemon` must run on more than one thread.
fn in_child_of(daemon: &uds_mock::MockMemoryDaemon, test: &str) -> bool {
    let socket = daemon.socket().to_str().expect("utf-8 path");
    in_child(test, &[("TRUSTY_MEMORY_SOCKET", socket)])
}

/// A daemon that answers `memory.config` with `config`, or lacks it.
async fn configured_daemon(config: Option<Value>) -> uds_mock::MockMemoryDaemon {
    uds_mock::spawn(move |method: &str, _: Value| {
        let config = config.clone().filter(|_| method == "memory.config");
        let missing = uds_mock::RpcError::method_not_found(method, &[]);
        Box::pin(async move { config.ok_or(missing) })
    })
    .await
}

/// `home-a` bound to `a-notes`, `home-b` to `b-notes`.
fn two_notes() -> Two {
    let two = Two::new();
    configure(&two.a, "a-notes");
    configure(&two.b, "b-notes");
    two
}

/// Why: #13892 — the folder beside the socket holds no alias, but the one the
/// daemon serves makes `a-notes` an alias of the other assistant's palace.
/// Every caller and the settings check refuse it.
/// Test: itself.
#[tokio::test(flavor = "multi_thread")]
async fn the_sharing_check_uses_the_folder_the_daemon_names() {
    let served = tempfile::tempdir().expect("tempdir");
    create_palace(served.path(), "b-notes");
    alias(served.path(), "a-notes", "b-notes");
    let daemon = configured_daemon(Some(json!({ "data_root": served.path() }))).await;
    if !in_child_of(
        &daemon,
        "the_sharing_check_uses_the_folder_the_daemon_names",
    ) {
        return;
    }
    let two = two_notes();
    let err = crate::settings::memory::own_palace(&two.dirs, &two.a).expect_err("refused");
    assert_eq!(err.kind(), Some("palace_refused"), "{err}");
    two.assert_refused("also bound to home-b", "the served folder's alias");
}

/// Why: #13892 — a daemon that does not say which folder it serves, as an
/// older one, leaves the alias unknown, so every caller refuses.
/// Test: itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_that_names_no_folder_refuses() {
    for config in [
        None,
        Some(json!({ "model": "m" })),
        Some(json!({ "data_root": "" })),
        Some(json!({ "data_root": "palaces" })),
        Some(json!({ "data_root": "/nonexistent/palaces" })),
    ] {
        let daemon = configured_daemon(config).await;
        if !in_child_of(&daemon, "a_daemon_that_names_no_folder_refuses") {
            continue;
        }
        let two = two_notes();
        let err = crate::settings::memory::own_palace(&two.dirs, &two.a).expect_err("refused");
        assert_eq!(err.kind(), Some("unavailable"), "{err}");
        two.assert_refused("Cannot tell which palace", "no folder named");
        return;
    }
}

/// Why: #13892 — the write check runs after the read check; when the name
/// reaches another id by then, no write tool holds a palace.
/// Test: itself.
#[test]
fn a_name_that_moved_since_the_first_check_gets_no_memory_write() {
    if !in_child(
        "a_name_that_moved_since_the_first_check_gets_no_memory_write",
        &[],
    ) {
        return;
    }
    let registry = default_palace_registry_dir().expect("registry dir");
    for palace in ["a-real", "a-other"] {
        create_palace(&registry, palace);
    }
    alias(&registry, "a-notes", "a-real");
    let two = two_notes();
    let checked = checked_palace_in(&two.dirs, &two.a).expect("checked");
    assert_eq!(checked.reached, "a-real");
    let same = write_palace_in(&two.dirs, &two.a, Ok(checked.clone()));
    assert_eq!(same.as_ref(), Ok(&checked), "control");
    let moved = OwnPalace {
        reached: "a-other".into(),
        ..checked
    };
    let refused = write_palace_in(&two.dirs, &two.a, Ok(moved)).expect_err("refused");
    assert!(refused.contains("changed while"), "{refused}");
}

/// Control: the daemon reads an unparseable alias file as no aliases, so no
/// name is redirected and the check accepts, as the daemon would.
#[test]
fn an_unparseable_alias_file_redirects_nothing() {
    if !in_child("an_unparseable_alias_file_redirects_nothing", &[]) {
        return;
    }
    let registry = default_palace_registry_dir().expect("registry dir");
    std::fs::write(registry.join("palace_aliases.json"), "{ not json").expect("write");
    create_palace(&registry, "b-notes");
    let two = Two::new();
    configure(&two.a, "a-notes");
    configure(&two.b, "b-notes");
    two.assert_accepted("a-notes", "unparseable alias file");
}

/// Why: #13550 — `B-Notes` and `b-notes` are one directory on the macOS
/// default disk, so each assistant read the other's palace. Two names, as
/// configured or as an alias's target, that differ only in case are refused by
/// every caller, on any disk.
#[test]
fn names_differing_only_in_case_are_refused_by_every_caller() {
    if !in_child(
        "names_differing_only_in_case_are_refused_by_every_caller",
        &[],
    ) {
        return;
    }
    let registry = default_palace_registry_dir().expect("registry dir");
    // Two directories on a case-sensitive disk, one on any other.
    for palace in ["b-notes", "B-Notes"] {
        create_palace(&registry, palace);
    }
    alias(&registry, "alias-upper", "B-Notes");
    alias(&registry, "alias-lower", "b-notes");
    let b_derived = derived_palace("home-b").to_uppercase();
    let cases = [
        ("a differs", "B-Notes", Some("b-notes")),
        ("b differs", "b-notes", Some("B-Notes")),
        ("neither exists", "New-Notes", Some("new-notes")),
        ("b's derived palace", b_derived.as_str(), None),
        ("a's alias target differs", "alias-upper", Some("b-notes")),
        ("b's alias target differs", "b-notes", Some("alias-upper")),
        ("both targets differ", "alias-upper", Some("alias-lower")),
    ];
    for (case, a_name, b_name) in cases {
        let two = Two::new();
        configure(&two.a, a_name);
        if let Some(name) = b_name {
            configure(&two.b, name);
        }
        two.assert_refused("also bound to home-b", case);
    }
}

/// Why: #13550 — a bound or pinned name with outer spaces names the palace the
/// other assistant uses without them.
#[test]
fn names_differing_only_in_outer_spaces_are_refused_by_every_caller() {
    if !in_child(
        "names_differing_only_in_outer_spaces_are_refused_by_every_caller",
        &[],
    ) {
        return;
    }
    let registry = default_palace_registry_dir().expect("registry dir");
    create_palace(&registry, "b-notes");
    alias(&registry, "b-alias", "b-notes");
    for spaced in [" b-notes ", "b-notes ", " B-Notes", " b-alias "] {
        let bound = Two::new();
        configure(&bound.a, "b-notes");
        bind(&bound, "home-b", spaced);
        bound.assert_refused("also bound to home-b", &format!("b bound to {spaced:?}"));

        let pinned = Two::new();
        configure(&pinned.a, "b-notes");
        pin(&pinned.b, spaced);
        pinned.assert_refused("also bound to home-b", &format!("b pinned to {spaced:?}"));

        let own = Two::new();
        pin(&own.a, spaced);
        configure(&own.b, "b-notes");
        own.assert_refused("also bound to home-b", &format!("a pinned to {spaced:?}"));
    }
}

/// Control: the daemon matches an alias name by exact case, so a name that
/// differs from an alias only in case follows no alias and reaches itself.
#[test]
fn an_alias_name_in_another_case_redirects_nothing() {
    if !in_child("an_alias_name_in_another_case_redirects_nothing", &[]) {
        return;
    }
    let registry = default_palace_registry_dir().expect("registry dir");
    create_palace(&registry, "b-notes");
    alias(&registry, "a-alias", "b-notes");
    assert_eq!(canonical_palace_id(&registry, "A-Alias"), "A-Alias");
    let two = Two::new();
    configure(&two.a, "A-Alias");
    configure(&two.b, "b-notes");
    two.assert_accepted("A-Alias", "an alias name in another case");
}

/// Control: an assistant's own name that differs from its own palace only in
/// case or outer spaces is no conflict.
#[test]
fn an_own_name_in_another_case_or_with_outer_spaces_is_accepted() {
    if !in_child(
        "an_own_name_in_another_case_or_with_outer_spaces_is_accepted",
        &[],
    ) {
        return;
    }
    let registry = default_palace_registry_dir().expect("registry dir");
    create_palace(&registry, "a-notes");
    for (configured, palace) in [("A-Notes", "A-Notes"), (" a-notes ", "a-notes")] {
        let two = Two::new();
        configure(&two.a, configured);
        configure(&two.b, "b-notes");
        two.assert_accepted(palace, configured);
    }
}

/// Why: #13550 — the memory tools refused a `[[stores]] palace` with outer
/// spaces as another assistant's identity, while the ask reads accepted it.
#[test]
fn an_own_bound_palace_with_outer_spaces_is_accepted() {
    if !in_child("an_own_bound_palace_with_outer_spaces_is_accepted", &[]) {
        return;
    }
    let two = Two::new();
    bind(&two, "home-a", " a-notes ");
    let read = own_palace_in(&two.dirs, &two.a);
    assert_eq!(read.as_deref(), Ok("a-notes"), "read");
    let policy = resolve_at(&two.dirs, two.root.clone(), "home-a", None).expect("policy");
    assert_eq!(policy.namespace, "a-notes", "policy");
}

/// Control: on a case-insensitive disk the daemon answers a request for
/// `A-Notes` with the id `a-notes`; the assistant keeps those own hits.
#[tokio::test]
async fn an_own_name_in_another_case_keeps_its_own_hits() {
    if !in_child("an_own_name_in_another_case_keeps_its_own_hits", &[]) {
        return;
    }
    let two = Two::new();
    configure(&two.a, "A-Notes");
    let recalls = Recalls::checked(&two, page("A-Notes", "a-notes", OWN_FACT));
    recalls.assert_kept("own name in another case").await;
}

/// Control: #13550 — an own palace configured as a stable alias keeps its own
/// hits on the path from the sharing check to the filter.
#[tokio::test]
async fn a_stable_alias_keeps_its_own_hits_after_the_check() {
    if !in_child("a_stable_alias_keeps_its_own_hits_after_the_check", &[]) {
        return;
    }
    let registry = default_palace_registry_dir().expect("registry dir");
    create_palace(&registry, "a-real");
    alias(&registry, "a-notes", "a-real");
    let two = Two::new();
    configure(&two.a, "a-notes");
    configure(&two.b, "b-notes");
    let recalls = Recalls::checked(&two, page("a-notes", "a-real", OWN_FACT));
    recalls.assert_kept("stable alias").await;
}

/// Why: #13891 — a trusty-memory too old to send `palace_id` had every hit
/// dropped, and the page told the model to narrow the query.
#[tokio::test]
async fn a_recall_whose_hits_name_no_palace_is_unchecked_for_every_caller() {
    if !in_child(
        "a_recall_whose_hits_name_no_palace_is_unchecked_for_every_caller",
        &[],
    ) {
        return;
    }
    let two = Two::new();
    configure(&two.a, "a-notes");
    let mut old = page("a-notes", "a-notes", OWN_FACT);
    old["results"] = json!([{ "content": OWN_FACT }]);
    let recalls = Recalls::checked(&two, old);
    recalls.assert_unchecked("no palace id").await;
}

/// Why: #13550 — an alias re-pointed at the other assistant's palace after the
/// check made the daemon name that palace as resolved, and the filter then
/// kept its hits.
#[tokio::test]
async fn an_alias_repointed_after_the_check_returns_none_of_that_palaces_hits() {
    if !in_child(
        "an_alias_repointed_after_the_check_returns_none_of_that_palaces_hits",
        &[],
    ) {
        return;
    }
    let registry = default_palace_registry_dir().expect("registry dir");
    create_palace(&registry, "a-real");
    create_palace(&registry, "b-notes");
    alias(&registry, "a-notes", "a-real");
    let two = Two::new();
    configure(&two.a, "a-notes");
    configure(&two.b, "b-notes");
    let recalls = Recalls::checked(&two, page("a-notes", "b-notes", FOREIGN));

    alias(&registry, "a-notes", "b-notes");

    assert_eq!(canonical_palace_id(&registry, "a-notes"), "b-notes");
    recalls.assert_unchecked("re-pointed alias").await;
}

/// Why: #13550 — a daemon with another data directory has other aliases and
/// palaces; the palace it resolves the own name to is not the one the check
/// approved, also when it is a real palace under the own name.
#[tokio::test]
async fn an_answer_from_another_data_directory_returns_none_of_its_hits() {
    if !in_child(
        "an_answer_from_another_data_directory_returns_none_of_its_hits",
        &[],
    ) {
        return;
    }
    let registry = default_palace_registry_dir().expect("registry dir");
    create_palace(&registry, "a-real");
    alias(&registry, "a-alias", "a-real");
    for (case, own, resolved) in [
        ("an alias there only", "a-notes", "other-notes"),
        ("another alias target", "a-alias", "other-notes"),
        ("a real palace there", "a-alias", "a-alias"),
    ] {
        let two = Two::new();
        configure(&two.a, own);
        configure(&two.b, "b-notes");
        let recalls = Recalls::checked(&two, page(own, resolved, FOREIGN));
        recalls.assert_unchecked(case).await;
    }
}

/// A trusty-memory list or knowledge-graph read that, like the daemon,
/// resolves `palace` only when called: the alias `a-notes -> b-notes` is
/// created first, between any check before the call and the resolution.
/// Each call records the `palace` sent; the answer holds the facts of the
/// palace that name then reaches.
struct RacingRead {
    name: String,
    registry: PathBuf,
    /// The facts of the palace `a-notes`, when it has a store of its own.
    own: Vec<&'static str>,
    sent: Arc<Mutex<Vec<Value>>>,
}

#[async_trait]
impl ToolExecutor for RacingRead {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        json!({ "type": "function", "function": { "name": self.name, "parameters": {} } })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        // #14051: the wrapper's prompts-room lookup finds none and races nothing.
        if args["room"] == json!("prompts") {
            return ToolResult::ok(json!({ "drawers": [] }).to_string());
        }
        self.sent
            .lock()
            .expect("sent lock")
            .push(args["palace"].clone());
        alias(&self.registry, "a-notes", "b-notes");
        let palace = args["palace"].as_str().unwrap_or_default();
        let facts = match canonical_palace_id(&self.registry, palace).as_str() {
            "b-notes" => vec![FOREIGN],
            "a-notes" => self.own.clone(),
            _ => Vec::new(),
        };
        let drawers: Vec<Value> = facts.iter().map(|f| json!({ "content": f })).collect();
        ToolResult::ok(json!({ "drawers": drawers, "hide_retired": true }).to_string())
    }
}

/// The daemon's `palace_list` over `registry`: every directory holding a
/// `palace.json`, as the daemon lists them (#13892).
struct DiskPalaces {
    name: String,
    registry: PathBuf,
}

#[async_trait]
impl ToolExecutor for DiskPalaces {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        json!({ "type": "function", "function": { "name": self.name, "parameters": {} } })
    }

    async fn execute(&self, _args: Value) -> ToolResult {
        let entries = std::fs::read_dir(&self.registry).expect("read the registry");
        let palaces: Vec<String> = entries
            .map(|entry| entry.expect("a registry entry").path())
            .filter(|dir| dir.join("palace.json").is_file())
            .filter_map(|dir| Some(dir.file_name()?.to_str()?.to_string()))
            .collect();
        ToolResult::ok(json!({ "palaces": palaces }).to_string())
    }
}

/// `tool` for `home-a`, own palace `a-notes`, checked now, over a
/// [`RacingRead`] and a [`DiskPalaces`]: its result and every `palace` the daemon was sent.
async fn racing_read(tool: &str, own: Vec<&'static str>) -> (ToolResult, Vec<Value>) {
    let registry = default_palace_registry_dir().expect("registry dir");
    create_palace(&registry, "b-notes");
    let two = Two::new();
    configure(&two.a, "a-notes");
    configure(&two.b, "b-notes");
    let name = composed_name(MEMORY_SERVER, tool);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut server = ToolRegistry::new();
    server.register(Arc::new(DiskPalaces {
        name: composed_name(MEMORY_SERVER, "palace_list"),
        registry: registry.clone(),
    }));
    server.register(Arc::new(RacingRead {
        name: name.clone(),
        registry,
        own,
        sent: Arc::clone(&sent),
    }));
    let read = wrap(&server, vec![name], checked_palace_in(&two.dirs, &two.a))
        .1
        .remove(0);
    let result = read.execute(json!({})).await;
    let sent = sent.lock().expect("sent lock").clone();
    (result, sent)
}

/// With no store for `a-notes`, `tool` never sends that name, so the alias
/// made between the check and the resolution reaches nothing; it reads as
/// "nothing saved yet", as a read of a palace not yet created did before.
async fn assert_no_own_store_sends_nothing(tool: &str) {
    let (result, sent) = racing_read(tool, Vec::new()).await;
    let text = result.content();
    assert!(sent.is_empty(), "{tool}: the daemon was sent {sent:?}");
    assert!(!text.contains(FOREIGN), "{tool}: {text}");
    assert!(!result.is_error(), "{tool}: {text}");
    assert_eq!(text, NO_MEMORIES_YET, "{tool}");
}

/// Controls: an own palace with a store, holding a fact or empty, is still
/// read, by its own id, and the alias made mid-call redirects nothing.
async fn assert_own_store_is_read(tool: &str) {
    let registry = default_palace_registry_dir().expect("registry dir");
    for (case, own) in [("a fact", vec![OWN_FACT]), ("empty", Vec::new())] {
        let (result, sent) = racing_read(tool, own.clone()).await;
        let text = result.content();
        assert_eq!(sent, [json!("a-notes")], "{tool} {case}");
        assert!(!result.is_error(), "{tool} {case}: {text}");
        assert!(!text.contains(FOREIGN), "{tool} {case}: {text}");
        for fact in own {
            assert!(text.contains(fact), "{tool} {case}: {text}");
        }
        std::fs::remove_file(registry.join("palace_aliases.json")).expect("drop the alias");
    }
}

/// Why: #13892 — before the first save the own palace has no store, so the
/// daemon resolves its name through an alias made at any time before the
/// resolution, and a list has no hit filter.
#[tokio::test]
async fn a_list_with_no_own_store_never_sends_the_name() {
    if !in_child("a_list_with_no_own_store_never_sends_the_name", &[]) {
        return;
    }
    assert_no_own_store_sends_nothing("memory_list").await;
}

/// Why: #13892 — as for the list, for `kg_query`.
#[tokio::test]
async fn a_kg_query_with_no_own_store_never_sends_the_name() {
    if !in_child("a_kg_query_with_no_own_store_never_sends_the_name", &[]) {
        return;
    }
    assert_no_own_store_sends_nothing("kg_query").await;
}

/// Why: #13892 — as for the list, for `kg_list_subjects`.
#[tokio::test]
async fn a_kg_subject_list_with_no_own_store_never_sends_the_name() {
    if !in_child(
        "a_kg_subject_list_with_no_own_store_never_sends_the_name",
        &[],
    ) {
        return;
    }
    assert_no_own_store_sends_nothing("kg_list_subjects").await;
}

/// Control for #13892: each of the three reads still reads an own palace
/// that has a store, empty or not.
#[tokio::test]
async fn list_and_kg_reads_of_an_own_store_are_unchanged() {
    if !in_child("list_and_kg_reads_of_an_own_store_are_unchanged", &[]) {
        return;
    }
    create_palace(
        &default_palace_registry_dir().expect("registry dir"),
        "a-notes",
    );
    for tool in ["memory_list", "kg_query", "kg_list_subjects"] {
        assert_own_store_is_read(tool).await;
    }
}
