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
use trusty_common::palace_alias::{PalaceAliasStore, default_palace_registry_dir};

use super::resolve_at;
use crate::ask::memory_read::{MEMORY_SERVER, MEMORY_UNAVAILABLE, own_palace_in, wrap};
use crate::ask::memory_write::write_palace_in;
use crate::assistants::{AssistantHome, AssistantInstanceId, derived_palace};

/// Set in the child process that runs a test's body.
const CHILD: &str = "TRUSTY_PALACE_ALIAS_TEST_CHILD";
/// Where a child's trusty-memory data directory sits.
const DATA_DIR: &str = "TRUSTY_DATA_DIR_OVERRIDE";
/// A fact in the other assistant's palace.
const FOREIGN: &str = "FOREIGN-FACT the gate code is 4471";

/// Whether this process is the child that runs `test`'s body; in the parent,
/// run that child, with `env` (values relative to its temp root) on top of the
/// temp data directory, and fail unless exactly that one test passed.
fn in_child(test: &str, env: &[(&str, &str)]) -> bool {
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let root = tempfile::tempdir().expect("tempdir");
    let mut child = std::process::Command::new(std::env::current_exe().expect("test binary"));
    child
        .args([
            "--exact",
            &format!("assistants::memory_policy::alias_tests::{test}"),
        ])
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
    false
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
        let own = crate::assistants::read_memory_config(&self.a)
            .palace
            .unwrap_or_else(|| derived_palace("home-a"));
        let write = write_palace_in(&self.dirs, &self.a, Ok(own));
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

/// Put a palace named `id` on disk under `registry`.
fn create_palace(registry: &Path, id: &str) {
    std::fs::create_dir_all(registry.join(id)).expect("mkdir palace");
    std::fs::write(registry.join(id).join("palace.json"), "{}").expect("write palace.json");
}

/// Make `alias` redirect to `target` under `registry`.
fn alias(registry: &Path, alias: &str, target: &str) {
    PalaceAliasStore::register_alias(registry, alias, target).expect("register alias");
}

/// A trusty-memory read that records its call and answers with the other
/// assistant's fact, attributed as the daemon attributes an aliased read.
struct OtherPalace {
    name: String,
    calls: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl ToolExecutor for OtherPalace {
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
        ToolResult::ok(
            json!({
                "palace": "a-notes",
                "resolved_palace": "b-notes",
                "results": [{ "palace_id": "b-notes", "content": FOREIGN }],
            })
            .to_string(),
        )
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
    let names: Vec<String> = ["memory_recall", "memory_list", "kg_query"]
        .iter()
        .map(|tool| composed_name(MEMORY_SERVER, tool))
        .collect();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut server = ToolRegistry::new();
    for name in &names {
        server.register(Arc::new(OtherPalace {
            name: name.clone(),
            calls: Arc::clone(&calls),
        }));
    }

    let (_, reads) = wrap(&server, names, own_palace_in(&two.dirs, &two.a));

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
