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

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::json;
use trusty_code::tools::ToolRegistry;

use super::memory_read_tests::{assert_logged, assert_plain_error, with_error_log};
use super::memory_write_tests::{ask, holds_any_write, holds_writes, home, rows};
use crate::ask::AskOrigin;
use crate::ask::memory_read::checked_palace_of;
use crate::ask::memory_write::{self, MEMORY_WRITE_TOOLS, TEST_SOCKET};
use crate::ask::owner_turns::in_turn;
use crate::ask::owner_turns::test_support::engine_turn;
use crate::ask::tools::memory_permissions::test_seam;
use crate::tools::assistant_memory::m47_tests::{Drawers, slot_daemon};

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
/// old `memory_write` entry keeps `memory_remember`, `memory_list` and
/// `memory_forget` on an owner turn, as before the manifest checks; a save
/// still passes the scope and the mutation guard and is stored.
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

/// Why: G3 — with an allow list set, a memory tool it does not name is not
/// offered even when the scope is granted; a glob names every match.
#[tokio::test]
async fn a_memory_tool_missing_from_tools_allow_is_not_offered() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, ID);
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let scopes = "scopes=['memory.read','memory.write']";
    let dir = manifest(&tmp, &format!("allow=['memory_remember']\n{scopes}"));
    let _seam = test_seam::install(&a, vec![dir]);

    let (offered, _) = ask(&tmp, &a, CLI, false, daemon.socket(), &[]).await;
    assert!(offers(&offered, "memory_remember"), "{offered:?}");
    assert!(!offers(&offered, "memory_forget"), "{offered:?}");
    assert!(!offers(&offered, "memory_list"), "{offered:?}");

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

/// Why: G3 — a write tool registered for a manifest that does not grant
/// `memory.write`, called inside the owner's own turn, is refused by its own
/// check: plain words, nothing stored, the reason logged without the fact.
#[tokio::test]
async fn a_forced_call_to_a_refused_memory_tool_writes_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, ID);
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let _seam = test_seam::install(&a, vec![manifest(&tmp, "scopes=['memory.read']")]);
    let mut registry = ToolRegistry::new();
    memory_write::register(&mut registry, &a, checked_palace_of(&a), MEMORY_WRITE_TOOLS);
    let words = format!("Remember: {FACT}");
    let turn = engine_turn("ta-ask:home-a", Some(words.as_str()));
    let call = registry.dispatch("memory_remember", json!({ "text": FACT }));

    let (result, _, log) = with_error_log(in_turn(
        turn,
        TEST_SOCKET.scope(daemon.socket().to_path_buf(), call),
    ))
    .await;

    let said = assert_plain_error(result.content(), result.is_error(), &[], "memory.write");
    assert!(said.contains("nothing was saved"), "{said}");
    assert_logged(&log, "does not grant memory.write");
    assert_fact_not_logged(&log);
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));
}

/// Why: G3 with #13138 — a save that names drawers it corrects removes them,
/// so without the forget grant it is refused before any write.
#[tokio::test]
async fn a_correction_without_the_forget_grant_is_refused_before_any_write() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, ID);
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let tools = "allow=['memory_remember','memory_list']\nscopes=['memory.read','memory.write']";
    let _seam = test_seam::install(&a, vec![manifest(&tmp, tools)]);
    let id = crate::tools::assistant_memory::m47_tests::mock_id(1);
    let save = [("memory_remember", json!({ "text": FACT, "replaces": [id] }))];

    let ((_, results), flags, log) =
        with_error_log(ask(&tmp, &a, CLI, false, daemon.socket(), &save)).await;

    let said = assert_plain_error(&results[0], flags[0], &[], "correction");
    assert!(said.contains("nothing was saved"), "{said}");
    assert_logged(&log, "a correction removes drawers");
    assert_fact_not_logged(&log);
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));
}
