//! `ta settings memory` (#14068) against a mock daemon and temp homes.
//!
//! What: [`daemon`] lists, cuts and reads as trusty-memory does: `memory_list`
//! honours `room`, `limit` and `hide_retired`, and withholds rows past 48 KiB
//! unless `full` is set (`crates/trusty-memory/src/tools/byte_cap.rs`). The
//! palace cases run in a child process with its own data directory.

use std::sync::{Arc, Mutex};

use trusty_common::palace_alias::{PalaceAliasStore, default_palace_registry_dir};

use super::*;
use crate::assistants::AssistantInstanceId;
use crate::assistants::memory_policy::alias_tests::in_isolated_child;
use crate::uds_mock::{self, MockMemoryDaemon, RpcError};

const PALACE: &str = "owner-profile";
const FACT: &str = "Prefers short replies";
const FACT_ID: &str = "7b0c1f2e-0000-4000-8000-000000000001";
const PROMPT: &str = "SECRET-PROMPT text";
/// The daemon's default reply limit.
const REPLY_BYTES: usize = 48 * 1024;
const LONG: Duration = Duration::from_secs(20);

/// Id, room and text of one stored drawer; [`TAGGED`] is a room whose drawers
/// carry the captured-prompt tag.
type Stored = (String, &'static str, String);

const TAGGED: &str = "tagged";

fn fact() -> Stored {
    (FACT_ID.into(), "general", FACT.into())
}

fn prompt_id(n: usize) -> String {
    format!("7b0c1f2e-0000-4000-9000-{n:012x}")
}

/// `n` prompts, which a list returns before the facts after them.
fn prompts(n: usize) -> Vec<Stored> {
    (0..n)
        .map(|i| (prompt_id(i), "prompts", format!("{PROMPT} {i}")))
        .collect()
}

/// How a [`daemon`] differs from trusty-memory.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Normal,
    /// The prompts lookup is cut whatever it asks for.
    CutLookup,
    /// Captures one more prompt after the first lookup.
    CapturesMidway,
}

async fn daemon(stored: Vec<Stored>, mode: Mode) -> MockMemoryDaemon {
    let stored = Arc::new(Mutex::new(stored));
    uds_mock::spawn(move |method: &str, params: Value| {
        let (stored, method) = (Arc::clone(&stored), method.to_owned());
        Box::pin(async move {
            let mut stored = stored.lock().map_err(|_| RpcError::internal("poisoned"))?;
            let view = |d: &Stored| {
                let tag = if d.1 == TAGGED { "prompt-capture" } else { "t" };
                json!({"drawer_id": d.0, "content": d.2, "tags": ["session:x", tag],
                       "created_at": "2026-12-01T10:00:00+00:00", "drawer_type": "fact",
                       "fact_key": null, "expires_at": null})
            };
            match method.as_str() {
                "palace_list" => Ok(json!({ "palaces": [PALACE] })),
                "memory.drawer_get" => {
                    let id = params["drawer_id"].as_str().unwrap_or_default();
                    let found = stored.iter().find(|d| d.0 == id).map(view);
                    Ok(json!({"palace_id": params["palace_id"], "drawer_id": id,
                              "found": found.is_some(), "drawer": found}))
                }
                "memory_list" => {
                    let room = params["room"].as_str();
                    let limit = params["limit"].as_u64().unwrap_or(50);
                    let mut rows: Vec<Value> = stored
                        .iter()
                        .filter(|d| room.is_none_or(|room| room == d.1))
                        .take(usize::try_from(limit).unwrap_or(usize::MAX))
                        .map(view)
                        .collect();
                    let mut left = REPLY_BYTES;
                    let all = rows.len();
                    if params["full"] != json!(true) {
                        rows.retain(|r| {
                            let size = r.to_string().len();
                            let fits = size <= left;
                            left = if fits { left - size } else { 0 };
                            fits
                        });
                    }
                    let mut cut = rows.len() < all;
                    if room == Some("prompts") {
                        if mode == Mode::CutLookup {
                            rows.truncate(1);
                            cut = true;
                        }
                        if mode == Mode::CapturesMidway && all == 0 {
                            stored.insert(0, (prompt_id(0), "prompts", PROMPT.into()));
                        }
                    }
                    let mut reply = json!({ "palace": params["palace"], "drawers": rows });
                    if cut {
                        reply["truncated"] = json!(true);
                    }
                    if params["hide_retired"] == json!(true) {
                        reply["hide_retired"] = json!(true);
                    }
                    Ok(reply)
                }
                _ => Err(RpcError::method_not_found(&method, &[])),
            }
        })
    })
    .await
}

async fn list_of(daemon: &MockMemoryDaemon) -> Result<Value, SettingsError> {
    list_at(daemon.socket(), "izzie", PALACE, LONG).await
}

async fn get_of(daemon: &MockMemoryDaemon, id: &str) -> Result<Value, SettingsError> {
    let id = Uuid::parse_str(id).expect("uuid");
    get_at(daemon.socket(), "izzie", PALACE, id, LONG).await
}

fn previews(list: &Value) -> Vec<&str> {
    let rows = list["drawers"].as_array().expect("drawers");
    rows.iter().filter_map(|r| r["preview"].as_str()).collect()
}

#[tokio::test]
async fn a_list_shows_own_drawers_and_no_prompt() {
    let mut stored = prompts(3);
    stored.push(fact());
    for mode in [Mode::Normal, Mode::CapturesMidway] {
        let stored = match mode {
            Mode::CapturesMidway => vec![fact()],
            _ => stored.clone(),
        };
        let list = list_of(&daemon(stored, mode).await).await.expect("a list");
        assert_eq!(previews(&list), [FACT], "{list}");
        assert_eq!(list["state"], "ok", "{list}");
        assert_eq!(list["palace"], PALACE);
        assert!(!list.to_string().contains(PROMPT), "{list}");
    }
}

#[tokio::test]
async fn empty_and_truncated_lists_say_so() {
    let only_prompts = list_of(&daemon(prompts(2), Mode::Normal).await)
        .await
        .expect("a list");
    assert_eq!(only_prompts["state"], "empty", "{only_prompts}");
    assert_eq!(only_prompts["drawers"], json!([]));

    let facts = |n: usize| -> Vec<Stored> {
        let mut stored = prompts(2);
        stored.extend((0..n).map(|i| {
            let id = format!("7b0c1f2e-0000-4000-8000-{i:012x}");
            (id, "general", "é".repeat(PREVIEW_CHARS + 1))
        }));
        stored
    };
    for (n, state) in [(LIST_LIMIT, "ok"), (LIST_LIMIT + 1, "truncated")] {
        let list = list_of(&daemon(facts(n), Mode::Normal).await)
            .await
            .expect("a list");
        assert_eq!(list["state"], state, "{n} facts");
        let shown = previews(&list);
        assert_eq!(shown.len(), LIST_LIMIT, "{n} facts");
        assert_eq!(shown[0], format!("{}…", "é".repeat(PREVIEW_CHARS)));
    }
}

/// The room's reply is far past the daemon's limit. Needs the whole-room
/// lookup of #14051; without it both reads are refused as unavailable.
#[tokio::test]
async fn a_prompts_room_above_the_reply_limit_hides_every_prompt_and_shows_the_rest() {
    let mut stored = prompts(2000);
    let size: usize = stored.iter().map(|d| d.2.len() + d.0.len()).sum();
    assert!(size > REPLY_BYTES, "the room must not fit one reply");
    stored.push(fact());
    let daemon = daemon(stored, Mode::Normal).await;
    let list = list_of(&daemon).await.expect("a list");
    assert_eq!(previews(&list), [FACT]);
    assert_eq!(list["state"], "ok");
    let read = get_of(&daemon, FACT_ID).await.expect("a drawer");
    assert_eq!(read["drawer"]["content"], FACT);
    let last = get_of(&daemon, &prompt_id(1999)).await.expect_err("hidden");
    assert_eq!(last.kind(), Some("not_found"), "{last}");
}

/// A lookup that is cut gives no exclusion set, so nothing is shown.
#[tokio::test]
async fn a_cut_prompts_lookup_shows_nothing() {
    let mut stored = prompts(3);
    stored.push(fact());
    let daemon = daemon(stored, Mode::CutLookup).await;
    for refused in [
        list_of(&daemon).await,
        get_of(&daemon, FACT_ID).await,
        get_of(&daemon, &prompt_id(2)).await,
    ] {
        let err = refused.expect_err("nothing is shown");
        assert_eq!(err.kind(), Some("unavailable"), "{err}");
    }
}

#[tokio::test]
async fn a_drawer_opens_by_id() {
    let read = get_of(&daemon(vec![fact()], Mode::Normal).await, FACT_ID)
        .await
        .expect("a drawer");
    assert_eq!(read["instance"], "izzie");
    assert_eq!(read["drawer"]["drawer_id"], FACT_ID);
    assert_eq!(read["drawer"]["content"], FACT);
}

#[tokio::test]
async fn a_prompts_drawer_reads_as_an_absent_one() {
    let daemon = daemon(prompts(1), Mode::Normal).await;
    let prompt = get_of(&daemon, &prompt_id(0)).await.expect_err("hidden");
    let absent = get_of(&daemon, FACT_ID).await.expect_err("absent");
    assert_eq!(prompt.kind(), Some("not_found"), "{prompt}");
    assert_eq!(prompt.to_string(), absent.to_string());
}

#[tokio::test]
async fn a_captured_prompt_outside_the_prompts_room_is_not_shown() {
    let tagged = (prompt_id(0), TAGGED, PROMPT.to_owned());
    let daemon = daemon(vec![tagged, fact()], Mode::Normal).await;
    let read = get_of(&daemon, &prompt_id(0)).await;
    let absent = get_of(&daemon, &prompt_id(1)).await.expect_err("absent");
    let list = list_of(&daemon).await.expect("a list");
    // Both reads are named, so one failure shows which of them is open.
    let read = read.map_err(|e| (e.kind(), e.to_string()));
    let hidden = Err((Some("not_found"), absent.to_string()));
    assert_eq!((read, previews(&list)), (hidden, vec![FACT]));
    assert_eq!(list["state"], "ok", "{list}");
}

/// Every failure of either verb has its own kind, is never a list, and says
/// nothing the daemon sent.
#[tokio::test]
async fn each_failure_is_its_own_error_and_carries_no_memory_text() {
    async fn check(socket: &Path, budget: Duration, kind: &str, case: &str) {
        let id = Uuid::parse_str(FACT_ID).expect("uuid");
        for answer in [
            list_at(socket, "izzie", PALACE, budget).await,
            get_at(socket, "izzie", PALACE, id, budget).await,
        ] {
            let err = answer.expect_err(case);
            assert_eq!(err.kind(), Some(kind), "{case}: {err}");
            assert!(!err.to_string().contains(PROMPT), "{case}: {err}");
        }
    }
    let nowhere = Path::new("/nonexistent/memory.sock");
    check(nowhere, LONG, "unavailable", "no daemon").await;

    let failing =
        uds_mock::spawn(|_: &str, _: Value| Box::pin(async { Err(RpcError::internal(PROMPT)) }))
            .await;
    check(failing.socket(), LONG, "unavailable", "a daemon error").await;

    let none = uds_mock::spawn(uds_mock::always(json!({ "palaces": ["other"] }))).await;
    check(none.socket(), LONG, "palace_missing", "no palace").await;

    // The palace is listed, and every later reply lacks its fields.
    let odd = json!({ "palaces": [PALACE], "note": PROMPT });
    let odd = uds_mock::spawn(uds_mock::always(odd)).await;
    check(odd.socket(), LONG, "unavailable", "an unreadable reply").await;

    let slow = uds_mock::spawn(|_: &str, _: Value| {
        Box::pin(async {
            tokio::time::sleep(LONG).await;
            Ok(json!({}))
        })
    })
    .await;
    let short = Duration::from_millis(200);
    check(slow.socket(), short, "timeout", "a slow daemon").await;
}

/// Homes `home-a` and `home-b`; `home-a` is bound to `palace`.
fn homes(palace: &str) -> (tempfile::TempDir, Vec<PathBuf>, AssistantHome) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("agents");
    std::fs::create_dir(&dir).expect("mkdir agents");
    let base = "[agent]\nname='assistant'\nrole='assistant'\nmodel='fixture'\ndescription='fixture'\n[llm]\nmax_tokens=128\ntemperature=0.0\n[system_prompt]\ncontent='fixture'\n";
    std::fs::write(dir.join("assistant.toml"), base).expect("write base");
    for name in ["home-a", "home-b"] {
        let named = format!("name='{name}'\nextends='assistant'");
        let config = base.replace("name='assistant'", &named);
        std::fs::write(dir.join(format!("{name}.toml")), config).expect("write instance");
    }
    // The policy store refuses a symlinked path, such as macOS `/var`.
    let root = tmp.path().canonicalize().expect("canonical").join("homes");
    let home = |id: &str| {
        let home = AssistantHome::under(&root, AssistantInstanceId::new(id).expect("id"));
        home.ensure().expect("ensure");
        home
    };
    let (a, _b) = (home("home-a"), home("home-b"));
    std::fs::write(
        a.config_path(),
        format!("[memory]\npalace = \"{palace}\"\n"),
    )
    .expect("write config");
    (tmp, vec![dir], a)
}

/// [`homes`] with `config` as the `config.toml` of `home-b`, which keeps its
/// agent config only when `agent` is set.
fn homes_beside(
    palace: &str,
    config: &str,
    agent: bool,
) -> (tempfile::TempDir, Vec<PathBuf>, AssistantHome) {
    let (tmp, dirs, a) = homes(palace);
    let root = a.path().parent().expect("root");
    let b = AssistantHome::under(root, AssistantInstanceId::new("home-b").expect("id"));
    assert!(b.instructions_path().is_file(), "`ta list` shows home-b");
    std::fs::write(b.config_path(), config).expect("write config");
    if !agent {
        std::fs::remove_file(dirs[0].join("home-b.toml")).expect("remove agent config");
    }
    (tmp, dirs, a)
}

/// Every path under `dir`, sorted.
fn tree(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            found.extend(tree(&path));
        }
        found.push(path);
    }
    found.sort();
    found
}

#[test]
fn a_shared_palace_is_accepted_and_nothing_is_written() {
    if !in_isolated_child(
        "settings::memory::tests::a_shared_palace_is_accepted_and_nothing_is_written",
        &[PALACE],
    ) {
        return;
    }
    let (tmp, dirs, home) = homes(PALACE);
    let before = tree(tmp.path());
    assert_eq!(own_palace(&dirs, &home).expect("accepted"), PALACE);
    assert_eq!(tree(tmp.path()), before, "a read wrote a file");
}

#[test]
fn another_assistants_palace_is_refused() {
    if !in_isolated_child(
        "settings::memory::tests::another_assistants_palace_is_refused",
        &[],
    ) {
        return;
    }
    let (_tmp, dirs, home) = homes(&crate::assistants::derived_palace("home-b"));
    let err = own_palace(&dirs, &home).expect_err("refused");
    assert_eq!(err.kind(), Some("palace_refused"), "{err}");
}

#[test]
fn a_palace_bound_to_a_home_without_an_agent_config_is_refused() {
    if !in_isolated_child(
        "settings::memory::tests::a_palace_bound_to_a_home_without_an_agent_config_is_refused",
        &[PALACE],
    ) {
        return;
    }
    let config = format!("[memory]\npalace = \"{PALACE}\"\n");
    let (_tmp, dirs, home) = homes_beside(PALACE, &config, false);
    let err = own_palace(&dirs, &home).expect_err("refused");
    assert_eq!(err.to_string(), refusal(NOT_OWN));
}

#[test]
fn an_alias_bound_to_a_home_without_an_agent_config_is_refused() {
    if !in_isolated_child(
        "settings::memory::tests::an_alias_bound_to_a_home_without_an_agent_config_is_refused",
        &[PALACE],
    ) {
        return;
    }
    let registry = default_palace_registry_dir().expect("registry");
    PalaceAliasStore::register_alias(&registry, "other-name", PALACE).expect("alias");
    for (own, other) in [(PALACE, "other-name"), ("other-name", PALACE)] {
        let config = format!("[memory]\npalace = \"{other}\"\n");
        let (_tmp, dirs, home) = homes_beside(own, &config, false);
        let err = own_palace(&dirs, &home).expect_err(own);
        assert_eq!(err.to_string(), refusal(NOT_OWN), "{own}");
    }
}

#[test]
fn another_homes_unreadable_binding_is_refused() {
    if !in_isolated_child(
        "settings::memory::tests::another_homes_unreadable_binding_is_refused",
        &[PALACE],
    ) {
        return;
    }
    for agent in [false, true] {
        let (_tmp, dirs, home) = homes_beside(PALACE, "[memory\npalace = ", agent);
        let err = own_palace(&dirs, &home).expect_err("refused");
        assert_eq!(err.to_string(), refusal(UNREADABLE), "agent: {agent}");
    }
}

/// The positive control of the three refusals above.
#[test]
fn the_own_palace_is_served_beside_a_home_without_a_palace() {
    if !in_isolated_child(
        "settings::memory::tests::the_own_palace_is_served_beside_a_home_without_a_palace",
        &[PALACE],
    ) {
        return;
    }
    let (_tmp, dirs, home) = homes_beside(PALACE, "id = \"home-b\"\n", false);
    assert_eq!(own_palace(&dirs, &home).expect("accepted"), PALACE);
}

/// Why: #14335 — a fault outside `[memory]` hides no claim, so the palace
/// named beside it is refused and any other is served.
#[test]
fn a_fault_in_an_unrelated_section_of_another_home_is_no_refusal() {
    if !in_isolated_child(
        "settings::memory::tests::a_fault_in_an_unrelated_section_of_another_home_is_no_refusal",
        &[PALACE],
    ) {
        return;
    }
    for fault in [
        "[architect]\nauthority = \"boss\"\n",
        "[ask]\nmax_turns = \"many\"\n",
    ] {
        let config = format!("[memory]\npalace = \"b-notes\"\n\n{fault}");
        for agent in [false, true] {
            let (_tmp, dirs, home) = homes_beside(PALACE, &config, agent);
            assert_eq!(own_palace(&dirs, &home).expect(fault), PALACE);
            let (_tmp, dirs, home) = homes_beside("b-notes", &config, agent);
            own_palace(&dirs, &home).expect_err(fault);
        }
    }
}

/// Pin `namespace` in `home-b`, beside `home`, as written for `owner`.
fn pin_beside(home: &AssistantHome, owner: &str, namespace: &str) {
    let root = home.path().parent().expect("root");
    let b = AssistantHome::under(root, AssistantInstanceId::new("home-b").expect("id"));
    let pin = json!({ "assistant_id": owner, "namespace": namespace, "revision": "r" });
    let path = memory_policy::state_path(&b);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, pin.to_string()).expect("write pin");
}

/// Why: #14335 — a pin that disagrees with the bound palace claims both
/// names. The agent config is no assistant's, so only this check sees it.
#[test]
fn a_conflicting_pin_claims_both_names_and_no_other() {
    if !in_isolated_child(
        "settings::memory::tests::a_conflicting_pin_claims_both_names_and_no_other",
        &[PALACE],
    ) {
        return;
    }
    for (own, served) in [(PALACE, true), ("b-pinned", false), ("b-bound", false)] {
        let (_tmp, dirs, home) = homes_beside(own, "id = \"home-b\"\n", false);
        let stores = "[[stores]]\nname = \"home-b\"\npalace = \"b-bound\"\n";
        std::fs::write(dirs[0].join("home-b.toml"), stores).expect("write stores");
        pin_beside(&home, "home-b", "b-pinned");
        assert_eq!(own_palace(&dirs, &home).is_ok(), served, "{own}");
    }
}

/// Why: #14335 — a home copied from this assistant carries its pin, which
/// binds nothing there, so the original's memory is still shown.
#[test]
fn a_copied_homes_foreign_pin_claims_nothing() {
    if !in_isolated_child(
        "settings::memory::tests::a_copied_homes_foreign_pin_claims_nothing",
        &[PALACE],
    ) {
        return;
    }
    let (_tmp, dirs, home) = homes_beside(PALACE, "id = \"home-b\"\n", false);
    pin_beside(&home, "home-a", PALACE);
    assert_eq!(own_palace(&dirs, &home).expect("accepted"), PALACE);
}

/// What the owner reads for a palace refused because of `reason`.
fn refusal(reason: &'static str) -> String {
    SettingsError::PalaceRefused(reason).to_string()
}

#[test]
fn the_supervisors_palace_is_refused_by_name_and_by_alias() {
    if !in_isolated_child(
        "settings::memory::tests::the_supervisors_palace_is_refused_by_name_and_by_alias",
        &["supervisor", "fleet"],
    ) {
        return;
    }
    let registry = default_palace_registry_dir().expect("registry");
    // `helper` reaches the supervisor; `architect` was renamed to `fleet`.
    PalaceAliasStore::register_alias(&registry, "helper", "supervisor").expect("alias");
    PalaceAliasStore::register_alias(&registry, "architect", "fleet").expect("alias");
    for name in ["supervisor", "Supervisor", "architect", "helper", "fleet"] {
        let (_tmp, dirs, home) = homes(name);
        let err = own_palace(&dirs, &home).expect_err(name);
        assert_eq!(err.kind(), Some("palace_refused"), "{name}: {err}");
    }
}
