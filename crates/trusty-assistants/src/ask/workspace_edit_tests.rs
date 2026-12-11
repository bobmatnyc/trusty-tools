//! `workspace_edit` tests (#12453): bound account only, every write through
//! the real approval gate, the write rebuilt from the approved payload, and
//! read-back outcomes that never read as plain success.
//!
//! Why: every refusal here is fail-closed; each test checks the recording
//! fake saw no write (or only the expected one), so a branch that fell open
//! would show a call and the test would fail. The gate is the real
//! `propose` / `permission` on a temporary home; the owner's permission is
//! the owner's typed yes as the latest owner turn, reached through
//! `crate::ask::owner_turns::test_support`. Synthetic names only.
//! Test: this module IS the test.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::*;
use crate::ask::approval::store_path;
use crate::ask::gw_backend::BackendError;
use crate::ask::gw_backend::tests::{ALPHA_ACCOUNT, alpha_row, alpha_source};
use crate::ask::owner_turns::test_support::{engine_turn, log_owner_turn};
use crate::ask::owner_turns::{in_turn, plain_thread_id};
use crate::assistants::{AssistantHome, AssistantInstanceId};

const DOC: &str = "doc-synthetic-01";
const SHEET: &str = "sheet-synthetic-01";
/// The owner's message in the turn that asks for an edit.
const ASK: &str = "Please edit the synthetic file";
/// A `config.toml` with no `[gworkspace]` table.
const UNBOUND: &str = "id = \"alpha\"\n";

/// One call the fake received.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WsCall {
    pub op: &'static str,
    pub account: String,
    pub file_id: String,
    pub body: Value,
}

/// A Docs and Sheets backend that records every call and keeps one document
/// text and one written grid.
#[derive(Default)]
pub(crate) struct RecordingWorkspace {
    pub(crate) calls: Mutex<Vec<WsCall>>,
    pub(crate) doc: Mutex<String>,
    pub(crate) cells: Mutex<Value>,
    /// The answer to every write, when set.
    pub(crate) fail_write: Option<BackendError>,
    /// The answer to every read, when set.
    pub(crate) fail_read: Option<BackendError>,
    /// #12453: the answer to every read made after a write call, when set.
    pub(crate) fail_read_after_write: Option<BackendError>,
    /// Accept writes and change nothing.
    pub(crate) ignore_writes: bool,
    /// #12453: the answer to a replace, when set, after the replace is applied.
    pub(crate) replace_answer: Option<Value>,
}

impl RecordingWorkspace {
    fn with_doc(text: &str) -> Self {
        Self {
            doc: Mutex::new(text.to_string()),
            ..Self::default()
        }
    }

    fn calls(&self) -> Vec<WsCall> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    fn writes(&self) -> Vec<WsCall> {
        self.calls()
            .into_iter()
            .filter(|c| c.op.starts_with("write") || c.op == "append" || c.op == "replace")
            .collect()
    }

    fn record(&self, op: &'static str, account: &str, file_id: &str, body: Value) {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(WsCall {
                op,
                account: account.to_string(),
                file_id: file_id.to_string(),
                body,
            });
        }
    }

    /// The error the next read answers with, if any.
    fn read_error(&self) -> Option<BackendError> {
        match &self.fail_read {
            Some(e) => Some(e.clone()),
            None if self.writes().is_empty() => None,
            None => self.fail_read_after_write.clone(),
        }
    }

    fn text(&self) -> String {
        self.doc.lock().map(|d| d.clone()).unwrap_or_default()
    }

    fn set_text(&self, text: String) {
        if let Ok(mut doc) = self.doc.lock() {
            *doc = text;
        }
    }
}

fn doc_json(text: &str) -> Value {
    json!({"title": "Synthetic", "body": {"content": [
        {"paragraph": {"elements": [{"textRun": {"content": text}}]}}
    ]}})
}

#[async_trait::async_trait]
impl WorkspaceBackend for RecordingWorkspace {
    async fn get_document(&self, account: &str, id: &str) -> Result<Value, BackendError> {
        self.record("get_document", account, id, Value::Null);
        match self.read_error() {
            Some(e) => Err(e),
            None => Ok(doc_json(&self.text())),
        }
    }

    async fn append_text(
        &self,
        account: &str,
        id: &str,
        text: &str,
    ) -> Result<Value, BackendError> {
        self.record("append", account, id, json!({"text": text}));
        if let Some(e) = &self.fail_write {
            return Err(e.clone());
        }
        if !self.ignore_writes {
            let doc = self.text();
            let head = doc.strip_suffix('\n').unwrap_or(doc.as_str());
            self.set_text(format!("{head}{text}\n"));
        }
        Ok(json!({"documentId": id, "replies": [{}]}))
    }

    async fn replace_text(
        &self,
        account: &str,
        id: &str,
        find: &str,
        replace: &str,
    ) -> Result<Value, BackendError> {
        self.record(
            "replace",
            account,
            id,
            json!({"find": find, "replace": replace}),
        );
        if let Some(e) = &self.fail_write {
            return Err(e.clone());
        }
        let doc = self.text();
        let count = doc.matches(find).count();
        if !self.ignore_writes {
            self.set_text(doc.replace(find, replace));
        }
        if let Some(answer) = &self.replace_answer {
            return Ok(answer.clone());
        }
        Ok(json!({"replies": [{"replaceAllText": {"occurrencesChanged": count}}]}))
    }

    async fn read_values(
        &self,
        account: &str,
        id: &str,
        range: &str,
    ) -> Result<Value, BackendError> {
        self.record("read_values", account, id, json!({"range": range}));
        if let Some(e) = self.read_error() {
            return Err(e);
        }
        let cells = self.cells.lock().map(|c| c.clone()).unwrap_or_default();
        if cells.is_null() {
            return Ok(json!({"range": range}));
        }
        Ok(json!({"range": range, "values": cells}))
    }

    async fn write_values(
        &self,
        account: &str,
        id: &str,
        range: &str,
        values: Value,
    ) -> Result<Value, BackendError> {
        self.record(
            "write_values",
            account,
            id,
            json!({"range": range, "values": values}),
        );
        if let Some(e) = &self.fail_write {
            return Err(e.clone());
        }
        if !self.ignore_writes
            && let Ok(mut cells) = self.cells.lock()
        {
            *cells = values;
        }
        Ok(json!({"spreadsheetId": id, "updatedRange": range}))
    }
}

struct Rig {
    _accounts: tempfile::TempDir,
    _gate: tempfile::TempDir,
    scope: GateScope,
    tool: WorkspaceEditTool,
}

fn rig_with(
    accounts: &str,
    probe: Result<bool, &'static str>,
    fake: Arc<RecordingWorkspace>,
) -> Rig {
    let (dir, source) = alpha_source(accounts, probe);
    let gate = tempfile::tempdir().expect("tempdir");
    let scope = GateScope {
        home: gate.path().join("alpha"),
        instance: "alpha".into(),
        fallback_thread: thread(None),
    };
    let tool = WorkspaceEditTool::new(source, fake, scope.clone());
    Rig {
        _accounts: dir,
        _gate: gate,
        scope,
        tool,
    }
}

fn rig(fake: Arc<RecordingWorkspace>) -> Rig {
    rig_with(&alpha_row(""), Ok(true), fake)
}

/// The plain-ask thread of instance `alpha`, under window key `key`.
fn thread(key: Option<&str>) -> String {
    plain_thread_id(&AssistantInstanceId::new("alpha").expect("id"), key)
}

/// Run `args` in the engine turn of `thread` whose current owner message is
/// `text` (`None`: every owner message is already stored).
async fn say_in(
    tool: &WorkspaceEditTool,
    thread: &str,
    text: Option<&str>,
    args: Value,
) -> ToolResult {
    in_turn(engine_turn(thread, text), tool.execute(args)).await
}

/// [`say_in`] in the instance's plain-ask thread.
async fn say(tool: &WorkspaceEditTool, text: Option<&str>, args: Value) -> ToolResult {
    say_in(tool, &thread(None), text, args).await
}

/// The draft turn: propose `args` in the turn asking for the edit, then log
/// that turn as the engine does after the answer; the approval id.
async fn draft(rig: &Rig, args: Value) -> String {
    let answer = ok_json(&say(&rig.tool, Some(ASK), args).await);
    assert_eq!(answer["status"], "permission_needed", "{answer}");
    let id = answer["approval_id"].as_str().expect("id").to_string();
    log_owner_turn(&rig.scope.home, None, ASK, "Reply yes to make this edit.");
    id
}

/// The yes turn: `args` with `id`, run while the owner's bare yes is the
/// latest owner turn; then the turn is logged as the engine logs it.
async fn yes(rig: &Rig, args: Value, id: &str) -> ToolResult {
    let result = say(&rig.tool, Some("yes"), with_id(args, id)).await;
    log_owner_turn(&rig.scope.home, None, "yes", result.content());
    result
}

fn error_text(result: &ToolResult) -> String {
    assert!(result.is_error(), "expected an error, got {result:?}");
    result.content().to_string()
}

fn ok_json(result: &ToolResult) -> Value {
    assert!(!result.is_error(), "expected a result, got {result:?}");
    serde_json::from_str(result.content()).expect("json result")
}

fn append_args() -> Value {
    json!({"action": "append_doc", "file": DOC, "text": "Synthetic line.\n"})
}

fn with_id(mut args: Value, id: &str) -> Value {
    args["approval_id"] = json!(id);
    args
}

/// I: the tool registers under its const name and nothing else.
#[test]
fn register_workspace_edit_adds_exactly_the_named_tools() {
    let root = tempfile::tempdir().expect("tempdir");
    let id = AssistantInstanceId::new("alpha").expect("id");
    let home = AssistantHome::under(root.path().join("trusty-agents"), id);
    let mut registry = ToolRegistry::new();
    register_workspace_edit(&mut registry, &home);
    for name in WORKSPACE_EDIT_TOOLS {
        assert!(registry.contains(name), "{name}");
    }
    assert_eq!(registry.schemas().len(), WORKSPACE_EDIT_TOOLS.len());
}

/// A, F: ids from URLs, A1 ranges and write ranges have one canonical form.
#[test]
fn ranges_and_ids_have_one_canonical_form() {
    let url = format!("https://docs.google.com/document/d/{DOC}/edit?tab=t.0");
    assert_eq!(
        args::file_id(&url, args::FileKind::Doc),
        Ok(DOC.to_string())
    );
    let sheet_url = format!("https://docs.google.com/spreadsheets/d/{SHEET}/edit#gid=0");
    assert_eq!(
        args::file_id(&sheet_url, args::FileKind::Sheet),
        Ok(SHEET.to_string())
    );
    for bad in [
        format!("https://docs.google.com/spreadsheets/d/{SHEET}/edit"),
        format!("https://docs.google.com.example.com/document/d/{DOC}/edit"),
        "doc/../other".to_string(),
        "short".to_string(),
    ] {
        assert!(args::file_id(&bad, args::FileKind::Doc).is_err(), "{bad}");
    }
    let range = args::parse_range("'Q4 plan'!b2:c3").expect("range");
    assert_eq!(range.notation(), "'Q4 plan'!B2:C3");
    assert_eq!(args::parse_range("A1").expect("cell").notation(), "A1:A1");
    let grown = args::write_range(&args::parse_range("Sheet1!AA9").expect("cell"), 2, 3);
    assert_eq!(grown.expect("fits").notation(), "'Sheet1'!AA9:AC10");
    for bad in [
        "A",
        "A1:B",
        "B2:A1",
        "A0",
        "Sheet 1!A1",
        "'Q4!A1",
        "A1:Z1000",
    ] {
        let parsed = args::parse_range(bad).and_then(args::read_range);
        assert!(parsed.is_err(), "{bad}");
    }
}

/// F, fail-closed: each malformed call is refused before the account, the
/// gate or Google is reached; no gate store is created.
#[tokio::test]
async fn invalid_arguments_refuse_before_any_account_gate_or_google_call() {
    let fake = Arc::new(RecordingWorkspace::default());
    // An unbound account: a call that got past validation would say so.
    let rig = rig_with(UNBOUND, Ok(true), fake.clone());
    let long = "x".repeat(args::MAX_TEXT_CHARS + 1);
    let cases = [
        json!({}),
        json!({"action": "delete_doc", "file": DOC}),
        json!({"action": "read_doc"}),
        json!({"action": "read_doc", "file": "doc/../x"}),
        json!({"action": "read_doc", "file": DOC, "approval_id": "wa-1"}),
        json!({"action": "append_doc", "file": DOC}),
        json!({"action": "append_doc", "file": DOC, "text": "  "}),
        json!({"action": "append_doc", "file": DOC, "text": "\n"}),
        json!({"action": "append_doc", "file": DOC, "text": long}),
        json!({"action": "append_doc", "file": DOC, "text": "T", "share_with": "x"}),
        json!({"action": "append_doc", "file": DOC, "text": "T", "approval_id": "wa 1"}),
        json!({"action": "replace_doc", "file": DOC, "find": "", "replace": "R"}),
        json!({"action": "replace_doc", "file": DOC, "find": "F"}),
        json!({"action": "read_sheet", "file": SHEET, "range": "A:A"}),
        json!({"action": "write_sheet", "file": SHEET, "range": "A1", "values": []}),
        json!({"action": "write_sheet", "file": SHEET, "range": "A1", "values": [[1, 2], [3]]}),
        json!({"action": "write_sheet", "file": SHEET, "range": "A1", "values": [[null]]}),
        json!({"action": "write_sheet", "file": SHEET, "range": "A1", "values": [[["x"]]]}),
        json!({"action": "write_sheet", "file": SHEET, "range": "A1:B2", "values": [[1]]}),
        json!({"action": "write_sheet", "file": DOC, "range": "A1"}),
    ];
    for args in cases {
        // Inside an ask turn, so a call that reached the gate would record.
        let text = error_text(&say(&rig.tool, Some(ASK), args.clone()).await);
        assert!(
            text.starts_with(WORKSPACE_EDIT_TOOL_NAME),
            "{args} -> {text}"
        );
        assert!(
            !text.contains("no usable Google account"),
            "{args} -> {text}"
        );
    }
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    assert!(!store_path(&rig.scope.home).exists());
}

/// D, fail-closed: an account named by the model is refused, never sent.
#[tokio::test]
async fn a_model_supplied_account_is_refused_and_never_sent() {
    let fake = Arc::new(RecordingWorkspace::with_doc("Hello\n"));
    let rig = rig(fake.clone());
    for key in ["account", "calendar_id"] {
        let mut args = append_args();
        args[key] = json!("owner@example.com");
        let text = error_text(&say(&rig.tool, Some(ASK), args).await);
        assert!(text.contains("is not an argument"), "{text}");
    }
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    assert!(!store_path(&rig.scope.home).exists());
}

/// D, fail-closed: an unbound, blank, malformed, signed-out or unavailable
/// `[gworkspace]` binding refuses before any gate or Google call.
#[tokio::test]
async fn an_unusable_account_refuses_before_any_gate_or_google_call() {
    let one = alpha_row("");
    let cases = [
        (UNBOUND, Ok(true), "no gworkspace account bound"),
        (
            "[gworkspace]\naccount = \"  \"\n",
            Ok(true),
            "empty account",
        ),
        ("[gworkspace\n", Ok(true), "malformed"),
        (one.as_str(), Ok(false), "sign-in needed"),
        (
            one.as_str(),
            Err("the account store could not be read"),
            "unavailable",
        ),
    ];
    for (accounts, probe, cause) in cases {
        let fake = Arc::new(RecordingWorkspace::with_doc("Hello\n"));
        let rig = rig_with(accounts, probe, fake.clone());
        for args in [append_args(), json!({"action": "read_doc", "file": DOC})] {
            let text = error_text(&say(&rig.tool, Some(ASK), args).await);
            assert!(text.contains(cause), "{accounts}: {text}");
        }
        assert!(fake.calls().is_empty(), "{accounts}: {:?}", fake.calls());
        assert!(!store_path(&rig.scope.home).exists(), "{accounts}");
    }
}

/// C: the payload carries every write field and the account, rebuilds the
/// same write, and is identical for the same arguments.
#[test]
fn the_payload_round_trips_and_is_stable() {
    let ops = [
        parse_request(&append_args()).expect("append"),
        parse_request(&json!({"action": "replace_doc", "file": DOC, "find": "F", "replace": "R"}))
            .expect("replace"),
        parse_request(
            &json!({"action": "write_sheet", "file": SHEET, "range": "c3",
                              "values": [["=1+1", 2.5, true]]}),
        )
        .expect("write"),
    ];
    for request in ops {
        let EditRequest::Write { op, approval_id } = request else {
            panic!("a write");
        };
        assert_eq!(approval_id, None);
        let payload = op.payload(ALPHA_ACCOUNT);
        assert_eq!(payload["account"], ALPHA_ACCOUNT);
        assert_eq!(
            WriteOp::from_payload(&payload),
            Ok((ALPHA_ACCOUNT.to_string(), op.clone()))
        );
        assert_eq!(payload, op.payload(ALPHA_ACCOUNT));
    }
    let EditRequest::Write { op, .. } = parse_request(&json!({"action": "write_sheet",
        "file": SHEET, "range": "c3", "values": [["a"]]}))
    .expect("write") else {
        panic!("a write");
    };
    assert_eq!(op.payload(ALPHA_ACCOUNT)["range"], "C3:C3");
}

/// B, C: no approval id -> one proposal, the owner display, no Google call.
#[tokio::test]
async fn a_write_without_an_id_proposes_and_writes_nothing() {
    let fake = Arc::new(RecordingWorkspace::with_doc("Hello\n"));
    let rig = rig(fake.clone());
    let answer = ok_json(&say(&rig.tool, Some(ASK), append_args()).await);
    assert_eq!(answer["written"], false);
    assert_eq!(answer["kind"], KIND_DOC_APPEND);
    let display = answer["owner_display"].as_str().expect("display");
    for part in [DOC, ALPHA_ACCOUNT, "Synthetic line."] {
        assert!(display.contains(part), "{display}");
    }
    assert!(
        answer["note"]
            .as_str()
            .expect("note")
            .contains("Nothing was written")
    );
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    // #12453: the owner is shown every character the write would add.
    let long = format!("{}tail-past-2000", "y".repeat(4_990));
    let args = json!({"action": "append_doc", "file": DOC, "text": long.as_str()});
    let answer = ok_json(&say(&rig.tool, Some(ASK), args).await);
    let display = answer["owner_display"].as_str().expect("display");
    assert!(display.contains(long.as_str()), "{display}");
    assert!(!display.contains("characters; the first"), "{display}");
    // B: a read makes no gate call.
    let gate_before = std::fs::read(store_path(&rig.scope.home)).expect("store");
    let read = ok_json(
        &say(
            &rig.tool,
            Some(ASK),
            json!({"action": "read_doc", "file": DOC}),
        )
        .await,
    );
    assert_eq!(read["document_text"]["text"], "Hello\n");
    assert_eq!(
        std::fs::read(store_path(&rig.scope.home)).expect("store"),
        gate_before
    );
}

/// A, #12453: a replace and a sheet write longer than any display cut are
/// shown to the owner in full, every field, before the owner's yes.
#[tokio::test]
async fn the_owner_display_shows_every_character_of_a_long_write() {
    let fake = Arc::new(RecordingWorkspace::with_doc("Hello\n"));
    let rig = rig(fake.clone());
    let replace = format!("{}replace-tail", "r".repeat(4_990));
    let cell_a = format!("{}cell-a-tail", "a".repeat(1_990));
    let cell_b = format!("{}cell-b-tail", "b".repeat(1_990));
    let sheet = format!("https://docs.google.com/spreadsheets/d/{SHEET}/edit");
    let cases = [
        (
            json!({"action": "replace_doc", "file": DOC, "find": "Hello",
                   "replace": replace.as_str()}),
            vec![replace.clone()],
        ),
        (
            json!({"action": "write_sheet", "file": sheet, "range": "Data!A1",
                   "values": [[cell_a.as_str(), cell_b.as_str()]]}),
            vec![cell_a.clone(), cell_b.clone()],
        ),
    ];
    for (args, parts) in cases {
        let answer = ok_json(&say(&rig.tool, Some(ASK), args).await);
        assert_eq!(answer["status"], "permission_needed", "{answer}");
        let display = answer["owner_display"].as_str().expect("display");
        for part in &parts {
            assert!(display.contains(part.as_str()), "{display}");
        }
        assert!(!display.contains("characters; the first"), "{display}");
    }
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
}

/// C, E, G: an approved append runs once on the bound account, is verified,
/// and a second use of the same id writes nothing.
#[tokio::test]
async fn an_approved_append_is_written_once_and_verified() {
    let fake = Arc::new(RecordingWorkspace::with_doc("Hello\n"));
    let rig = rig(fake.clone());
    let id = draft(&rig, append_args()).await;
    let done = ok_json(&yes(&rig, append_args(), &id).await);
    assert_eq!(done["status"], "written_verified", "{done}");
    assert_eq!(done["verified"], true);
    assert_eq!(
        done["read_back"]["document_text"]["text"],
        "HelloSynthetic line.\n\n"
    );
    let writes = fake.writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(
        (writes[0].account.as_str(), writes[0].file_id.as_str()),
        (ALPHA_ACCOUNT, DOC)
    );
    assert_eq!(writes[0].body, json!({"text": "Synthetic line.\n"}));
    let again = error_text(&say(&rig.tool, None, with_id(append_args(), &id)).await);
    assert!(again.contains("already used"), "{again}");
    assert_eq!(fake.writes().len(), 1);
}

/// G, fail-closed: with no yes as the latest owner turn — none yet, another
/// message instead, or a message after the yes — the write is refused, no
/// backend write happens, and the permission is still unused.
#[tokio::test]
async fn a_write_without_the_owners_yes_is_refused_and_writes_nothing() {
    let fake = Arc::new(RecordingWorkspace::with_doc("Hello\n"));
    let rig = rig(fake.clone());
    let id = draft(&rig, append_args()).await;
    // No owner turn since the draft.
    let early = error_text(&say(&rig.tool, None, with_id(append_args(), &id)).await);
    assert!(early.contains("has not replied `yes`"), "{early}");
    // A turn that is not a yes.
    let other = error_text(&say(&rig.tool, Some("not yet"), with_id(append_args(), &id)).await);
    assert!(other.contains("not a single yes"), "{other}");
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
    // An owner turn after the yes revokes it.
    log_owner_turn(
        &rig.scope.home,
        None,
        "yes",
        "Writing failed before the gate.",
    );
    let late = say(&rig.tool, Some("wait"), with_id(append_args(), &id)).await;
    assert!(error_text(&late).contains("not a single yes"), "{late:?}");
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
}

/// G, fail-closed: a call outside an ask turn gets the fallback thread, which
/// the gate refuses on both calls; nothing is recorded or written. The same
/// call in the owner's yes turn then writes once, so the turn read reaches
/// the gate.
#[tokio::test]
async fn a_call_outside_an_ask_turn_proposes_and_writes_nothing() {
    let fake = Arc::new(RecordingWorkspace::with_doc("Hello\n"));
    let rig = rig(fake.clone());
    let proposed = error_text(&rig.tool.execute(append_args()).await);
    assert!(proposed.contains("not part of an ask turn"), "{proposed}");
    assert!(!store_path(&rig.scope.home).exists());
    let id = draft(&rig, append_args()).await;
    let outside = error_text(&rig.tool.execute(with_id(append_args(), &id)).await);
    assert!(
        outside.contains("permission refused") && outside.contains("not part of an ask turn"),
        "{outside}"
    );
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
    let done = ok_json(&yes(&rig, append_args(), &id).await);
    assert_eq!(done["status"], "written_verified", "{done}");
    assert_eq!(fake.writes().len(), 1);
}

/// C, G, fail-closed: every refusal of `permission` writes nothing.
#[tokio::test]
async fn refused_permissions_write_nothing() {
    let fake = Arc::new(RecordingWorkspace::with_doc("Hello\n"));
    let rig = rig(fake.clone());
    let id = draft(&rig, append_args()).await;
    let one_char = json!({"action": "append_doc", "file": DOC, "text": "Synthetic line!\n"});
    let replace = json!({"action": "replace_doc", "file": DOC, "find": "Hello", "replace": "Hi"});
    let cases = [
        (with_id(append_args(), "wa-0000000000"), "no write action"),
        (with_id(one_char, &id), "differs from the one proposed"),
        (with_id(replace, &id), "another kind of action"),
    ];
    // Each call runs in the owner's yes turn, which is not logged yet.
    for (args, cause) in cases {
        let text = error_text(&say(&rig.tool, Some("yes"), args.clone()).await);
        assert!(
            text.contains("not written") && text.contains(cause),
            "{args} -> {text}"
        );
    }
    let other_thread = thread(Some("other"));
    let text = error_text(
        &say_in(
            &rig.tool,
            &other_thread,
            Some("yes"),
            with_id(append_args(), &id),
        )
        .await,
    );
    assert!(text.contains("another thread"), "{text}");
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
    // The refusals consumed nothing: the right call still runs once.
    let done = ok_json(&yes(&rig, append_args(), &id).await);
    assert_eq!(done["status"], "written_verified");
    assert_eq!(fake.writes().len(), 1);
}

/// G, fail-closed: an unreadable gate store refuses both calls, and a failed
/// `propose` (store or blank thread) records and writes nothing.
#[tokio::test]
async fn gate_failures_write_nothing() {
    let fake = Arc::new(RecordingWorkspace::with_doc("Hello\n"));
    let rig = rig(fake.clone());
    std::fs::create_dir_all(store_path(&rig.scope.home)).expect("a directory at the store path");
    let proposed = error_text(&say(&rig.tool, Some(ASK), append_args()).await);
    assert!(proposed.contains("could not be recorded"), "{proposed}");
    let permitted = error_text(
        &say(
            &rig.tool,
            Some("yes"),
            with_id(append_args(), "wa-0000000000"),
        )
        .await,
    );
    assert!(permitted.contains("permission refused"), "{permitted}");
    let text = error_text(&say_in(&rig.tool, " ", Some(ASK), append_args()).await);
    assert!(text.contains("thread id is empty"), "{text}");
    // #12453: the one call is the file read that comes before `permission`.
    let ops: Vec<&str> = fake.calls().into_iter().map(|c| c.op).collect();
    assert_eq!(ops, ["get_document"], "{ops:?}");
}

/// E, G, fail-closed: a write that fails after the permission was consumed,
/// with an error proving nothing was applied, is "not written", names the
/// cause and says a new permission is needed; nothing is read back.
#[tokio::test]
async fn a_write_failure_after_permission_reports_the_permission_used() {
    // #12453: `Request` may have landed; it is covered by
    // `a_failed_write_call_is_read_back_and_reported_as_possibly_written`.
    for (error, cause) in [
        (BackendError::Rejected(403), "HTTP 403"),
        (BackendError::Client, "could not start"),
    ] {
        let fake = Arc::new(RecordingWorkspace {
            fail_write: Some(error),
            ..RecordingWorkspace::with_doc("Hello\n")
        });
        let rig = rig(fake.clone());
        let id = draft(&rig, append_args()).await;
        let text = error_text(&yes(&rig, append_args(), &id).await);
        for part in [
            "not written",
            cause,
            "permission was used",
            "new permission",
        ] {
            assert!(text.contains(part), "{text}");
        }
        assert_eq!(fake.writes().len(), 1);
        // #12453: the one read is the baseline taken before the write.
        let ops: Vec<&str> = fake.calls().into_iter().map(|c| c.op).collect();
        assert_eq!(ops, ["get_document", "append"], "no read-back: {ops:?}");
    }
}

/// E, #12453: a write call that fails without proving nothing was applied
/// is read back once and reported as possibly written, never "not written";
/// when the read-back fails too, the state is unknown and both causes named.
#[tokio::test]
async fn a_failed_write_call_is_read_back_and_reported_as_possibly_written() {
    let sheet = format!("https://docs.google.com/spreadsheets/d/{SHEET}/edit");
    // #12453: every write reads the file before the write, as its baseline.
    let cases: [(Value, &[&str]); 3] = [
        (append_args(), &["get_document", "append", "get_document"]),
        (
            json!({"action": "replace_doc", "file": DOC, "find": "Hello", "replace": "Hi"}),
            &["get_document", "replace", "get_document"],
        ),
        (
            json!({"action": "write_sheet", "file": sheet, "range": "Data!A1",
                   "values": [["x"]]}),
            &["read_values", "write_values", "read_values"],
        ),
    ];
    for (args, expected) in cases {
        let fake = Arc::new(RecordingWorkspace {
            fail_write: Some(BackendError::Request),
            ..RecordingWorkspace::with_doc("Hello\n")
        });
        let rig = rig(fake.clone());
        let id = draft(&rig, args.clone()).await;
        let done = ok_json(&yes(&rig, args, &id).await);
        assert_eq!(
            (
                done["status"].clone(),
                done["written"].clone(),
                done["verified"].clone()
            ),
            (json!("maybe_written"), json!("unknown"), json!(false)),
            "{done}"
        );
        assert_eq!(done["read_back_shows_change"], false, "{done}");
        let note = done["note"].as_str().expect("note");
        assert!(note.contains("MAY have been written"), "{done}");
        assert!(note.contains("request failed"), "{done}");
        assert!(!note.contains("not written"), "{done}");
        let ops: Vec<&str> = fake.calls().into_iter().map(|c| c.op).collect();
        assert_eq!(ops, expected, "{done}");
    }
    let fake = Arc::new(RecordingWorkspace {
        fail_write: Some(BackendError::Request),
        fail_read_after_write: Some(BackendError::Unexpected),
        ..RecordingWorkspace::with_doc("Hello\n")
    });
    let rig = rig(fake.clone());
    let id = draft(&rig, append_args()).await;
    let done = ok_json(&yes(&rig, append_args(), &id).await);
    assert_eq!(
        (done["status"].clone(), done["written"].clone()),
        (json!("state_unknown"), json!("unknown")),
        "{done}"
    );
    let note = done["note"].as_str().expect("note");
    for part in ["request failed", "unexpected response", "unknown"] {
        assert!(note.contains(part), "{done}");
    }
    assert!(!note.contains("not written"), "{done}");
}

/// E, fail-closed: a failed read-back and a read-back without the change are
/// distinct results, neither verified.
#[tokio::test]
async fn read_back_failures_are_never_plain_success() {
    let cases = [
        (
            RecordingWorkspace {
                fail_read_after_write: Some(BackendError::Request),
                ..RecordingWorkspace::with_doc("Hello\n")
            },
            "written_unverified",
        ),
        (
            RecordingWorkspace {
                ignore_writes: true,
                ..RecordingWorkspace::with_doc("Hello\n")
            },
            "written_not_confirmed",
        ),
    ];
    for (fake, status) in cases {
        let fake = Arc::new(fake);
        let rig = rig(fake.clone());
        let id = draft(&rig, append_args()).await;
        let done = ok_json(&yes(&rig, append_args(), &id).await);
        assert_eq!(done["status"], status, "{done}");
        assert_eq!(
            (done["written"].clone(), done["verified"].clone()),
            (json!(true), json!(false))
        );
        assert!(
            done["note"]
                .as_str()
                .expect("note")
                .contains("NOT verified"),
            "{done}"
        );
    }
}

/// E, #12453: an append is checked against the document read before the
/// write, so a document that already ended with the appended text passes
/// only when the append landed.
#[tokio::test]
async fn an_append_matching_the_old_end_is_verified_only_when_it_lands() {
    let args = json!({"action": "append_doc", "file": DOC, "text": "Done\n"});
    // Accepted but not applied; a failed call that did not land.
    let lost = [
        (
            RecordingWorkspace {
                ignore_writes: true,
                ..RecordingWorkspace::with_doc("Done\n")
            },
            "written_not_confirmed",
        ),
        (
            RecordingWorkspace {
                fail_write: Some(BackendError::Request),
                ..RecordingWorkspace::with_doc("Done\n")
            },
            "maybe_written",
        ),
    ];
    for (fake, status) in lost {
        let fake = Arc::new(fake);
        let rig = rig(fake.clone());
        let id = draft(&rig, args.clone()).await;
        let done = ok_json(&yes(&rig, args.clone(), &id).await);
        assert_eq!(done["status"], status, "{done}");
        assert_eq!(done["verified"], false, "{done}");
        assert_ne!(done["read_back_shows_change"], true, "{done}");
    }
    let fake = Arc::new(RecordingWorkspace::with_doc("Done\n"));
    let rig = rig(fake.clone());
    let id = draft(&rig, args.clone()).await;
    let done = ok_json(&yes(&rig, args, &id).await);
    assert_eq!(done["status"], "written_verified", "{done}");
    assert_eq!(
        done["read_back"]["document_text"]["text"], "DoneDone\n\n",
        "{done}"
    );
}

/// E, #12453: a replace is checked against the document read before the
/// write, so a document that already held `replace` passes only when the
/// replace landed.
#[tokio::test]
async fn a_replace_is_verified_only_against_the_text_before_it() {
    let count_one = json!({"replies": [{"replaceAllText": {"occurrencesChanged": 1}}]});
    // `replace` contains `find`; `find` absent and `replace` already present.
    let shapes = [
        ("Hello there\n", "Hello", "Hello there"),
        ("Hi\n", "Hello", "Hi"),
    ];
    for (doc, find, replace) in shapes {
        let args = json!({"action": "replace_doc", "file": DOC, "find": find, "replace": replace});
        // Accepted with a count but not applied; a failed call that did not land.
        let lost = [
            (
                RecordingWorkspace {
                    ignore_writes: true,
                    replace_answer: Some(count_one.clone()),
                    ..RecordingWorkspace::with_doc(doc)
                },
                "written_not_confirmed",
            ),
            (
                RecordingWorkspace {
                    fail_write: Some(BackendError::Request),
                    ..RecordingWorkspace::with_doc(doc)
                },
                "maybe_written",
            ),
        ];
        for (fake, status) in lost {
            let fake = Arc::new(fake);
            let rig = rig(fake.clone());
            let id = draft(&rig, args.clone()).await;
            let done = ok_json(&yes(&rig, args.clone(), &id).await);
            assert_eq!(done["status"], status, "{doc}: {done}");
            assert_eq!(done["verified"], false, "{doc}: {done}");
            assert_ne!(done["read_back_shows_change"], true, "{doc}: {done}");
        }
    }
    let args =
        json!({"action": "replace_doc", "file": DOC, "find": "Hello", "replace": "Hello there"});
    let fake = Arc::new(RecordingWorkspace::with_doc("Hello there\n"));
    let rig = rig(fake.clone());
    let id = draft(&rig, args.clone()).await;
    let done = ok_json(&yes(&rig, args, &id).await);
    assert_eq!(done["status"], "written_verified", "{done}");
    assert_eq!(
        done["read_back"]["document_text"]["text"], "Hello there there\n",
        "{done}"
    );
}

/// E, #12453: a sheet write is checked against the cells read before the
/// write; cells that already held the values are never verified, and a
/// failed call on them is never reported as written.
#[tokio::test]
async fn a_sheet_write_is_verified_only_against_the_cells_before_it() {
    let sheet = format!("https://docs.google.com/spreadsheets/d/{SHEET}/edit");
    let args = json!({"action": "write_sheet", "file": sheet, "range": "Data!A1",
                      "values": [["x", "y"]]});
    let held = || RecordingWorkspace {
        cells: Mutex::new(json!([["x", "y"]])),
        ..RecordingWorkspace::default()
    };
    // Accepted but not applied; a failed call; a write that landed on equal cells.
    let cases = [
        (
            RecordingWorkspace {
                ignore_writes: true,
                ..held()
            },
            "written_not_confirmed",
        ),
        (
            RecordingWorkspace {
                fail_write: Some(BackendError::Request),
                ..held()
            },
            "maybe_written",
        ),
        (held(), "written_not_confirmed"),
    ];
    for (fake, status) in cases {
        let fake = Arc::new(fake);
        let rig = rig(fake.clone());
        let id = draft(&rig, args.clone()).await;
        let done = ok_json(&yes(&rig, args.clone(), &id).await);
        assert_eq!(done["status"], status, "{done}");
        assert_eq!(done["verified"], false, "{done}");
        assert_ne!(done["read_back_shows_change"], true, "{done}");
        if status == "written_not_confirmed" {
            let note = done["note"].as_str().expect("note");
            assert!(note.contains("already held"), "{done}");
        } else {
            assert_eq!(done["written"], "unknown", "{done}");
        }
    }
    let fake = Arc::new(RecordingWorkspace {
        cells: Mutex::new(json!([["old", "y"]])),
        ..RecordingWorkspace::default()
    });
    let rig = rig(fake.clone());
    let id = draft(&rig, args.clone()).await;
    let done = ok_json(&yes(&rig, args, &id).await);
    assert_eq!(done["status"], "written_verified", "{done}");
    assert_eq!(done["read_back"]["values"], json!([["x", "y"]]), "{done}");
}

/// G, #12453, fail-closed: a file that cannot be read before the write is
/// never written, the answer says so in plain words, and the owner's
/// permission is not used: the same yes writes once when the file reads.
#[tokio::test]
async fn an_unreadable_file_before_a_write_writes_nothing_and_keeps_the_permission() {
    let sheet = format!("https://docs.google.com/spreadsheets/d/{SHEET}/edit");
    let cases = [
        (append_args(), "get_document"),
        (
            json!({"action": "replace_doc", "file": DOC, "find": "Hello", "replace": "Hi"}),
            "get_document",
        ),
        (
            json!({"action": "write_sheet", "file": sheet, "range": "Data!A1",
                   "values": [["x"]]}),
            "read_values",
        ),
    ];
    for (args, read) in cases {
        let fake = Arc::new(RecordingWorkspace {
            fail_read: Some(BackendError::Request),
            ..RecordingWorkspace::with_doc("Hello\n")
        });
        let rig = rig(fake.clone());
        let id = draft(&rig, args.clone()).await;
        let text = error_text(&yes(&rig, args.clone(), &id).await);
        for part in [
            "not written",
            "could not be read",
            "nothing was written",
            "permission was not used",
        ] {
            assert!(text.contains(part), "{text}");
        }
        let ops: Vec<&str> = fake.calls().into_iter().map(|c| c.op).collect();
        assert_eq!(ops, [read], "{text}");
        let healthy = Arc::new(RecordingWorkspace::with_doc("Hello\n"));
        let (_dir, source) = alpha_source(&alpha_row(""), Ok(true));
        let tool = WorkspaceEditTool::new(source, healthy.clone(), rig.scope.clone());
        let done = ok_json(&say(&tool, None, with_id(args, &id)).await);
        assert_eq!(done["status"], "written_verified", "{done}");
        assert_eq!(healthy.writes().len(), 1);
    }
}

/// C, E: a replace reports its count; no match is not written.
#[tokio::test]
async fn a_replace_reports_its_count_and_no_match_is_not_written() {
    let fake = Arc::new(RecordingWorkspace::with_doc("Draft one. Draft two.\n"));
    let rig = rig(fake.clone());
    let args = json!({"action": "replace_doc", "file": DOC, "find": "Draft", "replace": "Final"});
    let id = draft(&rig, args.clone()).await;
    let done = ok_json(&yes(&rig, args, &id).await);
    assert_eq!(
        (done["status"].clone(), done["replacements"].clone()),
        (json!("written_verified"), json!(2))
    );
    assert_eq!(
        fake.writes()[0].body,
        json!({"find": "Draft", "replace": "Final"})
    );
    let none = json!({"action": "replace_doc", "file": DOC, "find": "Absent", "replace": "X"});
    let id = draft(&rig, none.clone()).await;
    let done = ok_json(&yes(&rig, none, &id).await);
    assert_eq!(
        (done["status"].clone(), done["written"].clone()),
        (json!("no_match"), json!(false))
    );
}

/// E, #12453: a replace Google accepted with an answer that gives no count
/// (an empty body reads as `Null`) is read back and reported not confirmed,
/// never as no match.
#[tokio::test]
async fn a_replace_with_an_unreadable_answer_is_read_back_never_no_match() {
    for answer in [Value::Null, json!({"replies": [{}]})] {
        let fake = Arc::new(RecordingWorkspace {
            replace_answer: Some(answer.clone()),
            ..RecordingWorkspace::with_doc("Draft one.\n")
        });
        let rig = rig(fake.clone());
        let args =
            json!({"action": "replace_doc", "file": DOC, "find": "Draft", "replace": "Final"});
        let id = draft(&rig, args.clone()).await;
        let done = ok_json(&yes(&rig, args, &id).await);
        assert_eq!(
            (
                done["status"].clone(),
                done["written"].clone(),
                done["verified"].clone()
            ),
            (json!("written_not_confirmed"), json!(true), json!(false)),
            "{answer}: {done}"
        );
        assert_eq!(done["replacements"], Value::Null, "{done}");
        assert_eq!(
            done["read_back"]["document_text"]["text"], "Final one.\n",
            "{done}"
        );
        let note = done["note"].as_str().expect("note");
        assert!(!note.contains("nothing was changed"), "{done}");
        let ops: Vec<&str> = fake.calls().into_iter().map(|c| c.op).collect();
        let expected = ["get_document", "replace", "get_document"];
        assert_eq!(ops, expected, "{answer}");
    }
}

/// E, #12453: an explicit `replaceAllText` reply without a count is Google's
/// zero (it omits zero values): `no_match`, with no read-back.
#[tokio::test]
async fn an_empty_replace_reply_is_a_genuine_no_match() {
    let fake = Arc::new(RecordingWorkspace {
        replace_answer: Some(json!({"replies": [{"replaceAllText": {}}]})),
        ..RecordingWorkspace::with_doc("Hello\n")
    });
    let rig = rig(fake.clone());
    let args = json!({"action": "replace_doc", "file": DOC, "find": "Absent", "replace": "X"});
    let id = draft(&rig, args.clone()).await;
    let done = ok_json(&yes(&rig, args, &id).await);
    assert_eq!(
        (
            done["status"].clone(),
            done["written"].clone(),
            done["replacements"].clone()
        ),
        (json!("no_match"), json!(false), json!(0))
    );
    let ops: Vec<&str> = fake.calls().into_iter().map(|c| c.op).collect();
    assert_eq!(ops, ["get_document", "replace"]);
}

/// C, E, F: a sheet write goes to the canonical range from the approved
/// payload, keeps `=` text literal, and is verified against the read-back.
#[tokio::test]
async fn a_sheet_write_is_gated_rebuilt_from_the_payload_and_verified() {
    let fake = Arc::new(RecordingWorkspace::default());
    let rig = rig(fake.clone());
    let args = json!({"action": "write_sheet", "file": format!(
        "https://docs.google.com/spreadsheets/d/{SHEET}/edit"), "range": "Data!b2",
        "values": [["=1+1", 2.5], [true, ""]]});
    let id = draft(&rig, args.clone()).await;
    assert!(fake.calls().is_empty());
    let done = ok_json(&yes(&rig, args, &id).await);
    assert_eq!(done["status"], "written_verified", "{done}");
    let writes = fake.writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(
        (writes[0].account.as_str(), writes[0].file_id.as_str()),
        (ALPHA_ACCOUNT, SHEET)
    );
    assert_eq!(
        writes[0].body,
        json!({"range": "'Data'!B2:C3", "values": [["=1+1", 2.5], [true, ""]]})
    );
    assert!(run::grid_matches(&[vec![json!(2)]], &json!([[2.0]])));
    assert!(!run::grid_matches(&[vec![json!("a")]], &json!([])));
}

/// A: the document text covers paragraphs and table cells, in order.
#[test]
fn document_text_reads_paragraphs_and_tables() {
    let doc = json!({"body": {"content": [
        {"paragraph": {"elements": [{"textRun": {"content": "One\n"}}]}},
        {"table": {"tableRows": [{"tableCells": [{"content": [
            {"paragraph": {"elements": [{"textRun": {"content": "Cell\n"}}]}}
        ]}]}]}}
    ]}});
    assert_eq!(document_text(&doc).as_deref(), Some("One\nCell\n"));
    assert_eq!(document_text(&json!({"error": "x"})), None);
}

/// #13317: behind the approved-write wrapper the tool has no gate of its
/// own: an append writes once with no approval id and no approval-store
/// line, a stray `approval_id` writes nothing, and the schema offers none.
#[tokio::test]
async fn an_approved_workspace_edit_writes_once_without_its_own_gate() {
    let fake = Arc::new(RecordingWorkspace::with_doc("Hello\n"));
    let base = rig(fake.clone());
    let (_dir, source) = alpha_source(&alpha_row(""), Ok(true));
    let tool =
        WorkspaceEditTool::new(source, fake.clone(), base.scope.clone()).behind_approved_write();
    assert!(
        tool.schema()
            .pointer("/function/parameters/properties/approval_id")
            .is_none()
    );

    let mut stray = append_args();
    stray["approval_id"] = json!("ap-0000000000");
    assert!(tool.execute(stray).await.is_error());
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());

    let done = ok_json(&tool.execute(append_args()).await);
    assert_eq!(done["status"], "written_verified", "{done}");
    let writes = fake.writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(writes[0].account, ALPHA_ACCOUNT);
    assert!(!store_path(&base.scope.home).exists());
}
