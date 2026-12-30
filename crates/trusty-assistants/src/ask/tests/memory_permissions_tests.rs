//! The manifest's memory permissions on the ask path (#12453 G3).
//!
//! Why: the agent manifest decides whether an assistant may change its
//! memory, but the ask offered the write tools by the turn's origin alone, so
//! an assistant without `memory.write` could still save on an owner turn.
//! What: real owner-channel asks through `memory_write_tests::ask`, each with
//! its home's manifest installed through `test_seam`, against the
//! `slot_daemon` mock. Every refusal also checks that the daemon holds no
//! drawer.
//! Test: this module IS the test surface.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use trusty_code::tools::{ToolRegistry, ToolResult};

use super::memory_change_tests::Rig;
use super::memory_read_tests::{assert_logged, assert_plain_error, with_error_log};
use super::memory_write_tests::{ask, holds_any_write, holds_writes, home, rows, say_yes};
use crate::ask::AskOrigin;
use crate::ask::approval::store_path;
use crate::ask::memory_read::{checked_palace_of, own_palace_of};
use crate::ask::memory_write::{self, MEMORY_WRITE_TOOLS, TEST_SOCKET};
use crate::ask::owner_turns::in_turn;
use crate::ask::owner_turns::test_support::engine_turn;
use crate::ask::tools::memory_permissions::test_seam;
use crate::assistants::AssistantHome;
use crate::test_env::bundled_agents_dir;
use crate::tools::assistant_memory::m47_tests::{Drawers, mock_id, slot_daemon};

/// The owner's terminal.
const CLI: Option<AskOrigin> = Some(AskOrigin::Cli);

/// The one instance these tests ask.
const ID: &str = "home-a";

/// A fact; no log line of a refusal may carry it.
const FACT: &str = "the daughter is Ada";

/// The agents directory under `tmp`, holding `ID`'s manifest whose `[tools]`
/// table is `tools`.
fn manifest(tmp: &tempfile::TempDir, tools: &str) -> PathBuf {
    let dir = tmp.path().canonicalize().expect("canonical").join("agents");
    std::fs::create_dir_all(&dir).expect("agents dir");
    let raw = format!(
        "[agent]\nname='{ID}'\nrole='assistant'\nmodel='fixture'\ndescription='Synthetic'\n\
         [llm]\nmax_tokens=128\ntemperature=0.0\n[system_prompt]\ncontent='Synthetic'\n\
         [tools]\n{tools}\n"
    );
    std::fs::write(dir.join(format!("{ID}.toml")), raw).expect("write manifest");
    dir
}

/// Whether `offered` holds `tool`.
fn offers(offered: &[String], tool: &str) -> bool {
    offered.iter().any(|name| name == tool)
}

/// Asserts no logged memory tool error carries [`FACT`].
fn assert_fact_not_logged(log: &str) {
    let leaked = log
        .lines()
        .filter(|l| l.contains("ask: memory tool error"))
        .any(|l| l.contains(FACT));
    assert!(!leaked, "the fact was logged:\n{log}");
}

/// Why: G3 — a manifest granting `memory.read` but not `memory.write` gets
/// no save or forget on an owner turn; the read `memory_list` stays, and a
/// save the model makes anyway reaches no tool and writes nothing.
#[tokio::test]
async fn an_owner_turn_without_memory_write_gets_no_write_tool() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, ID);
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let dir = manifest(&tmp, "scopes=['memory.read']");
    let _seam = test_seam::install(&a, vec![dir]);
    let save = [("memory_remember", json!({ "text": FACT }))];

    let (offered, results) = ask(&tmp, &a, CLI, false, daemon.socket(), &save).await;

    assert!(!offers(&offered, "memory_remember"), "{offered:?}");
    assert!(!offers(&offered, "memory_forget"), "{offered:?}");
    assert!(
        offers(&offered, "memory_list"),
        "the read stays: {offered:?}"
    );
    assert!(results[0].contains("no schema registered"), "{results:?}");
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));
}

/// Why: G3 control — a manifest granting both scopes and naming the three
/// tools gets all of them on an owner turn, and a save is stored.
#[tokio::test]
async fn an_owner_turn_with_memory_write_gets_the_write_tools_and_saves() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, ID);
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let tools = "allow=['memory_remember','memory_list','memory_forget']\n\
                 scopes=['memory.read','memory.write']";
    let _seam = test_seam::install(&a, vec![manifest(&tmp, tools)]);
    let save = [("memory_remember", json!({ "text": FACT }))];

    let (offered, results) = ask(&tmp, &a, CLI, false, daemon.socket(), &save).await;

    assert!(holds_writes(&offered), "{offered:?}");
    assert!(!results[0].contains("nothing was saved"), "{results:?}");
    let texts: Vec<String> = rows(&drawers).into_iter().map(|(_, text)| text).collect();
    assert_eq!(texts, vec![FACT.to_string()]);
}

/// Why: #12453 (Architect ruling) — a manifest whose allow list has only the
/// old `memory_write` entry keeps `memory_remember` and `memory_forget` on an
/// owner turn, and `memory_list` by its read scope, as before the manifest
/// checks; a save still passes the scope and the mutation guard and is stored.
#[tokio::test]
async fn the_old_memory_write_entry_keeps_remember_list_and_forget() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, ID);
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let tools = "allow=['memory_write']\nscopes=['memory.read','memory.write']";
    let _seam = test_seam::install(&a, vec![manifest(&tmp, tools)]);
    let save = [("memory_remember", json!({ "text": FACT }))];

    let (offered, _) = ask(&tmp, &a, CLI, false, daemon.socket(), &save).await;

    assert!(holds_writes(&offered), "{offered:?}");
    let texts: Vec<String> = rows(&drawers).into_iter().map(|(_, text)| text).collect();
    assert_eq!(texts, vec![FACT.to_string()]);
}

/// Why: G3 — with an allow list set, a memory write it does not name is not
/// offered even when the scope is granted; a glob names every match. #12453
/// (Architect ruling): the list gates writes only, so `memory_list`, a read,
/// stays with `memory.read` though the list does not name it. #14748: a
/// `memory_forget` grant does not grant `memory_remember`.
#[tokio::test]
async fn a_memory_tool_missing_from_tools_allow_is_not_offered() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, ID);
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let scopes = "scopes=['memory.read','memory.write']";
    let dir = manifest(&tmp, &format!("allow=['memory_forget']\n{scopes}"));
    let _seam = test_seam::install(&a, vec![dir]);

    let (offered, _) = ask(&tmp, &a, CLI, false, daemon.socket(), &[]).await;
    assert!(!offers(&offered, "memory_remember"), "{offered:?}");
    assert!(offers(&offered, "memory_forget"), "{offered:?}");
    assert!(offers(&offered, "memory_list"), "a read: {offered:?}");

    manifest(&tmp, &format!("allow=['memory_*']\n{scopes}"));
    let (offered, _) = ask(&tmp, &a, CLI, false, daemon.socket(), &[]).await;
    assert!(holds_writes(&offered), "{offered:?}");
}

/// Why: G3 — the knowledge mutation guard is taken before a save; when it
/// refuses, the save is refused plainly, nothing is stored, and the logged
/// reason carries no memory text.
#[tokio::test]
async fn a_refusing_mutation_guard_stops_the_write() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, ID);
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let dir = manifest(&tmp, "scopes=['memory.read','memory.write']");
    // The guard's lock file is a directory, so the guard cannot be taken.
    std::fs::create_dir_all(dir.join(format!("{ID}.mutation.lock"))).expect("lock dir");
    let _seam = test_seam::install(&a, vec![dir]);
    let save = [("memory_remember", json!({ "text": FACT }))];

    let ((offered, results), flags, log) =
        with_error_log(ask(&tmp, &a, CLI, false, daemon.socket(), &save)).await;

    assert!(holds_writes(&offered), "the grant holds: {offered:?}");
    let said = assert_plain_error(&results[0], flags[0], &[], "mutation guard");
    assert!(said.contains("nothing was saved"), "{said}");
    assert_logged(&log, "mutation guard refused");
    assert_fact_not_logged(&log);
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));
}

/// Why: G3 fail closed — a manifest that does not parse, or none at all,
/// grants no memory tool: no write and no list.
#[tokio::test]
async fn an_invalid_or_missing_manifest_gets_no_memory_tool() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, ID);
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let dir = manifest(&tmp, "scopes=['memory.read','memory.write']");
    let _seam = test_seam::install(&a, vec![dir.clone()]);
    let save = [("memory_remember", json!({ "text": FACT }))];

    std::fs::write(dir.join(format!("{ID}.toml")), "[agent\nname = ").expect("break it");
    let (offered, _) = ask(&tmp, &a, CLI, false, daemon.socket(), &save).await;
    assert!(!holds_any_write(&offered), "invalid: {offered:?}");

    std::fs::remove_file(dir.join(format!("{ID}.toml"))).expect("remove it");
    let (offered, _) = ask(&tmp, &a, CLI, false, daemon.socket(), &save).await;
    assert!(!holds_any_write(&offered), "missing: {offered:?}");
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));
}

/// One call of `tool` with `args` to a registry holding every own-memory
/// tool, dispatched in the owner's own turn whatever the manifest grants; its
/// result and the log.
async fn forced(a: &AssistantHome, socket: &Path, tool: &str, args: Value) -> (ToolResult, String) {
    let mut registry = ToolRegistry::new();
    memory_write::register(&mut registry, a, checked_palace_of(a), MEMORY_WRITE_TOOLS);
    let words = format!("Remember: {FACT}");
    let turn = engine_turn("ta-ask:home-a", Some(words.as_str()));
    let call = registry.dispatch(tool, args);
    let scoped = TEST_SOCKET.scope(socket.to_path_buf(), call);
    let (result, _, log) = with_error_log(in_turn(turn, scoped)).await;
    (result, log)
}

/// Why: G3 — a memory tool registered for a manifest that does not grant it,
/// called inside the owner's own turn, is refused by its own check: a save
/// or a forget without `memory.write`, a list without `memory.read`, a save
/// or a forget the allow list does not name (#14748: nor `memory_remember`),
/// and a write with no manifest to guard. Each
/// answer is plain words, the drawers are unchanged, and the reason is
/// logged without the fact.
#[tokio::test]
async fn a_forced_call_to_a_refused_memory_tool_writes_nothing() {
    let only_list = "allow=['memory_list']\nscopes=['memory.read','memory.write']";
    let save = json!({ "text": FACT });
    let cases: [(Option<&str>, &str, Value, &str); 6] = [
        (
            Some("scopes=['memory.read']"),
            "memory_remember",
            save.clone(),
            "does not grant memory.write",
        ),
        (
            Some("scopes=['memory.read']"),
            "memory_forget",
            json!({ "drawer_id": mock_id(0) }),
            "does not grant memory.write",
        ),
        (
            Some("scopes=['memory.write']"),
            "memory_list",
            json!({}),
            "does not grant memory.read",
        ),
        (
            Some(only_list),
            "memory_remember",
            save.clone(),
            "[tools].allow does not name memory_remember",
        ),
        (
            Some(only_list),
            "memory_forget",
            json!({ "drawer_id": mock_id(0) }),
            "[tools].allow does not name memory_forget",
        ),
        (
            None,
            "memory_remember",
            save,
            "the assistant manifest is unavailable",
        ),
    ];
    for (tools, tool, args, detail) in cases {
        let tmp = tempfile::tempdir().expect("tempdir");
        let a = home(&tmp, ID);
        let own = own_palace_of(&a).expect("own palace");
        let kept = (own, mock_id(0), None, "kept".to_string());
        let drawers: Drawers = Arc::new(Mutex::new(vec![kept]));
        let daemon = slot_daemon(drawers.clone()).await;
        let dir = match tools {
            Some(tools) => manifest(&tmp, tools),
            None => {
                let dir = tmp.path().canonicalize().expect("canonical").join("agents");
                std::fs::create_dir_all(&dir).expect("an empty agents dir");
                dir
            }
        };
        let _seam = test_seam::install(&a, vec![dir]);
        let before = rows(&drawers);

        let (result, log) = forced(&a, daemon.socket(), tool, args).await;

        assert_plain_error(result.content(), result.is_error(), &[], detail);
        assert_logged(&log, detail);
        assert_fact_not_logged(&log);
        assert_eq!(rows(&drawers), before, "{tool}: {detail}");
    }
}

/// The owner's message before a held change; it states no fact, so a save
/// of [`FACT`] waits for his yes.
const ASKED: &str = "Tell me about my meeting room.";

/// Asserts that `rig`'s yes changes nothing because of `detail`, a refusal of
/// the grant or the guard: the plain reply, the daemon still holding `held`,
/// the question not used up, and the reason logged without the fact.
async fn assert_yes_refused(rig: &Rig, held: &[&str], detail: &str) {
    let (answer, _, log) = with_error_log(rig.yes()).await;
    assert!(
        answer.starts_with("I'm not allowed to change my memory now"),
        "{answer}"
    );
    assert!(answer.contains("nothing was"), "{answer}");
    assert_eq!(rig.texts(), held);
    let store = std::fs::read_to_string(store_path(rig.home.path())).expect("store");
    assert!(!store.contains("\"consumed\""), "{store}");
    assert_logged(&log, detail);
    assert_fact_not_logged(&log);
}

/// Why: #12453 review — a held save passed the grant check when it was
/// asked; the grant revoked before the owner's yes stores nothing.
#[tokio::test]
async fn a_save_whose_grant_is_revoked_before_the_yes_stores_nothing() {
    let rig = Rig::holding(&[]).await;
    let both = "scopes=['memory.read','memory.write']";
    let _seam = test_seam::install(&rig.home, vec![manifest(&rig.tmp, both)]);
    let save = [("memory_remember", json!({ "text": FACT }))];
    rig.ask(AskOrigin::Cli, None, ASKED, &save).await;
    let store = std::fs::read_to_string(store_path(rig.home.path())).expect("store");
    assert!(store.contains(FACT), "the save is held: {store}");
    assert!(rig.texts().is_empty());

    manifest(&rig.tmp, "scopes=['memory.read']");

    assert_yes_refused(&rig, &[], "does not grant memory.write").await;
}

/// Why: #12453 review — a forget deletes only after the owner's yes; the
/// allow list naming neither `memory_forget` nor `memory_remember` (#14748)
/// by then deletes nothing.
#[tokio::test]
async fn a_forget_whose_grant_is_revoked_before_the_yes_deletes_nothing() {
    let rig = Rig::holding(&[FACT]).await;
    let both = "scopes=['memory.read','memory.write']";
    let _seam = test_seam::install(&rig.home, vec![manifest(&rig.tmp, both)]);
    let forget = [("memory_forget", json!({ "drawer_id": mock_id(0) }))];
    rig.ask(AskOrigin::Cli, None, ASKED, &forget).await;
    assert_eq!(rig.texts(), [FACT]);

    manifest(&rig.tmp, &format!("allow=['memory_list']\n{both}"));

    let detail = "[tools].allow does not name memory_forget";
    assert_yes_refused(&rig, &[FACT], detail).await;
}

/// Why: #12453 review — the delete after the yes runs under the mutation
/// guard; a guard that cannot be taken then deletes nothing.
#[tokio::test]
async fn a_guard_refusing_at_the_yes_changes_nothing() {
    let rig = Rig::holding(&[FACT]).await;
    let dir = manifest(&rig.tmp, "scopes=['memory.read','memory.write']");
    let _seam = test_seam::install(&rig.home, vec![dir.clone()]);
    let forget = [("memory_forget", json!({ "drawer_id": mock_id(0) }))];
    rig.ask(AskOrigin::Cli, None, ASKED, &forget).await;
    assert_eq!(rig.texts(), [FACT]);

    // The question's own guard left a lock file; a directory there refuses.
    let lock = dir.join(format!("{ID}.mutation.lock"));
    if lock.is_file() {
        std::fs::remove_file(&lock).expect("remove the lock file");
    }
    std::fs::create_dir_all(&lock).expect("lock dir");

    assert_yes_refused(&rig, &[FACT], "mutation guard refused").await;
}

/// Why: #14748 — the shipped `assistant` base and flat `izzie.toml` name
/// `memory_remember` but not `memory_forget`. Until the manifest rollout that
/// grant keeps both on an owner turn, and a save that `replaces` a drawer
/// corrects it after the owner's yes, with the guard and grants read again.
/// What: each shipped manifest is read from the checkout's roster and placed
/// in the test's own agents directory, so the guard's lock file lands there.
/// G3 with #13138: a correction needing a forget grant the manifest lacks is
/// unreachable while this grant holds; restore that refusal test at #14748.
#[tokio::test]
async fn the_shipped_assistant_and_izzie_manifests_keep_forget_and_the_correction() {
    let shipped: [(&str, &[&str]); 2] = [
        (
            "assistant",
            &["assistant/agent.toml", "assistant/persona.md"],
        ),
        ("izzie", &["izzie.toml"]),
    ];
    for (id, files) in shipped {
        let tmp = tempfile::tempdir().expect("tempdir");
        let a = home(&tmp, id);
        let own = own_palace_of(&a).expect("own palace");
        let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
        let daemon = slot_daemon(drawers.clone()).await;
        let dir = tmp.path().canonicalize().expect("canonical").join("agents");
        for file in files {
            let placed = dir.join(file);
            std::fs::create_dir_all(placed.parent().expect("a parent")).expect("agents dir");
            let raw = std::fs::read(bundled_agents_dir().join(file)).expect("a shipped file");
            std::fs::write(&placed, raw).expect("place the shipped file");
        }
        let _seam = test_seam::install(&a, vec![dir]);
        let first = [("memory_remember", json!({ "text": "Daughter is Ann" }))];

        let (offered, _) = ask(&tmp, &a, CLI, false, daemon.socket(), &first).await;
        assert!(offers(&offered, "memory_remember"), "{id}: {offered:?}");
        assert!(offers(&offered, "memory_forget"), "{id}: {offered:?}");

        let old = drawers.lock().expect("lock")[0].1.clone();
        let fix = [(
            "memory_remember",
            json!({ "text": "Daughter is Anna", "replaces": [old] }),
        )];
        let (_, results) = ask(&tmp, &a, CLI, false, daemon.socket(), &fix).await;
        assert!(
            !results[0].contains("nothing was saved"),
            "{id}: {results:?}"
        );
        say_yes(&tmp, &a, daemon.socket()).await;
        let only_new = vec![(own, "Daughter is Anna".to_string())];
        assert_eq!(rows(&drawers), only_new, "{id}");
    }
}
