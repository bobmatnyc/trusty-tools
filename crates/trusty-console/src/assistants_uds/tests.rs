//! Rules and the trusty-assistants contract (#11747).
//!
//! The contract tests read trusty-assistants' sources at test time, the way
//! `analyze_uds::tests` reads trusty-analyze's: the console has no Cargo edge
//! on it (ruling Df0), so a changed declaration there fails here instead.

use std::path::{Path, PathBuf};

use serde_json::json;

use super::routes::{DEFAULT_TURN_LIMIT, MAX_TURN_LIMIT, parse_limit};
use super::turns::{TURN_LOG_FILE, TURN_RECORD_VERSION, read_tail, read_tail_window};
use super::*;

/// `crates/<rel>` in the running checkout.
fn source(rel: &str) -> (PathBuf, String) {
    // #9298: the running checkout, not the one that built this binary.
    let path = trusty_common::test_harness::test_repo_root()
        .expect("the running checkout's workspace root")
        .join("crates")
        .join(rel);
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    (path, text)
}

/// Assert `needle` appears in the source at `rel`.
fn declares(rel: &str, needle: &str) {
    let (path, text) = source(rel);
    assert!(
        text.contains(needle),
        "`{needle}` is not in {} — trusty-assistants changed it; update the console mirror",
        path.display()
    );
}

/// The `pub <field>: <type>` lines of `pub struct <name> {…}` in `text`.
fn struct_fields(path: &Path, text: &str, name: &str) -> Vec<String> {
    let start = text
        .find(&format!("pub struct {name} {{"))
        .unwrap_or_else(|| panic!("no `pub struct {name}` in {}", path.display()));
    let body = &text[start..];
    let end = body.find("\n}").expect("struct closes");
    body[..end]
        .lines()
        .map(str::trim)
        .filter_map(|l| l.strip_prefix("pub "))
        .filter(|l| !l.starts_with("struct"))
        .map(|l| l.trim_end_matches(',').to_owned())
        .collect()
}

const DAEMON: &str = "trusty-assistants/src/ask/daemon/mod.rs";
const TURN_LOG: &str = "trusty-assistants/src/ask/turn_log.rs";
const HOME: &str = "trusty-assistants/src/assistants/home.rs";
const INSTANCE: &str = "trusty-assistants/src/assistants/instance.rs";
const HEALTH: &str = "trusty-agents-common/src/health.rs";
const ASK_CONFIG: &str = "trusty-assistants/src/ask/config.rs";
const SAVE_MARKDOWN: &str = "trusty-assistants/src/ask/save_markdown.rs";
const OWNER_TURNS: &str = "trusty-assistants/src/ask/owner_turns.rs";
// #13525: the reply-draft structs `AskReply::drafts` carries.
const REPLY_DRAFTS: &str = "trusty-assistants/src/ask/reply_drafts.rs";
const REPLY_DRAFT_RULES: &str = "trusty-assistants/src/ask/reply_drafts/filter.rs";

#[test]
fn the_mirrored_constants_match_the_source() {
    declares(
        DAEMON,
        &format!("pub const PROTOCOL_VERSION: u32 = {PROTOCOL_VERSION};"),
    );
    // #12453: a request without a kind goes at the oldest version.
    declares(
        DAEMON,
        &format!("pub const MIN_PROTOCOL_VERSION: u32 = {MIN_PROTOCOL_VERSION};"),
    );
    declares(
        DAEMON,
        "pub fn request_protocol(kind: Option<AskKind>) -> u32 {\n    if kind.is_some() {\n        PROTOCOL_VERSION\n    } else {\n        MIN_PROTOCOL_VERSION\n    }\n}",
    );
    // #12832 Dc4: a files session goes at version 4, under ta's thread-id rule.
    declares(
        DAEMON,
        &format!("pub const FILES_PROTOCOL_VERSION: u32 = {FILES_PROTOCOL_VERSION};"),
    );
    // #12975: the verified owner's `chat` ask goes at version 5, with the flag.
    declares(
        DAEMON,
        &format!("pub const OWNER_PROTOCOL_VERSION: u32 = {OWNER_PROTOCOL_VERSION};"),
    );
    declares(
        DAEMON,
        "#[serde(default, skip_serializing_if = \"Option::is_none\")]\n    pub owner_channel: Option<bool>,",
    );
    // #14811: a spoken ask goes at version 9, the flag omitted when absent.
    declares(
        DAEMON,
        &format!("pub const SPOKEN_PROTOCOL_VERSION: u32 = {SPOKEN_PROTOCOL_VERSION};"),
    );
    declares(
        DAEMON,
        "skip_serializing_if = \"Option::is_none\"\n    )]\n    pub spoken: Option<bool>,",
    );
    // #14811: the typed or spoken mark, and its two wire values.
    declares(
        DAEMON,
        "skip_serializing_if = \"Option::is_none\"\n    )]\n    pub input: Option<TurnInput>,",
    );
    declares(
        "trusty-assistants/src/ask/spoken.rs",
        "#[serde(rename_all = \"snake_case\")]\npub enum TurnInput {\n    /// The owner typed the turn.\n    Typed,\n    /// The owner spoke the turn.\n    Spoken,\n}",
    );
    // #14811: the feature the status route passes through.
    declares(
        "trusty-assistants/src/ask/daemon/status.rs",
        &format!(
            "pub const SPOKEN_TURN_FEATURE: &str = \"{}\";",
            status_route::SPOKEN_TURN_FEATURE
        ),
    );
    declares(
        "trusty-assistants/src/ask/daemon/status.rs",
        &format!(
            "pub const STATUS_PROTOCOL_VERSION: u32 = {};",
            status_route::STATUS_PROTOCOL_VERSION
        ),
    );
    declares(
        SAVE_MARKDOWN,
        "let hex = raw.strip_prefix(\"thr_\").unwrap_or_default();\n        if hex.len() == 16 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {",
    );
    declares(
        SAVE_MARKDOWN,
        "#[serde(try_from = \"String\", into = \"String\")]\npub struct FilesSession(String);",
    );
    declares(
        HOME,
        &format!("pub const ASSISTANTS_DIR_ENV: &str = \"{ASSISTANTS_DIR_ENV}\";"),
    );
    declares(
        HOME,
        &format!("pub const LEGACY_ASSISTANTS_DIR_ENV: &str = \"{LEGACY_ASSISTANTS_DIR_ENV}\";"),
    );
    declares(
        HOME,
        &format!("pub const ASSISTANTS_DIR_NAME: &str = \"{ASSISTANTS_DIR_NAME}\";"),
    );
    declares(
        HOME,
        &format!("pub const INSTRUCTIONS_FILE: &str = \"{INSTRUCTIONS_FILE}\";"),
    );
    declares(
        HOME,
        &format!("pub const STORES_DIR: &str = \"{}\";", turns::STORES_DIR),
    );
    declares(
        TURN_LOG,
        &format!("pub const TURN_LOG_FILE: &str = \"{TURN_LOG_FILE}\";"),
    );
    declares(
        TURN_LOG,
        &format!("pub const TURN_RECORD_VERSION: u32 = {TURN_RECORD_VERSION};"),
    );
    declares(
        HEALTH,
        &format!("pub const AGENTS_APP_NAME: &str = \"{AGENTS_APP_NAME}\";"),
    );
    declares(
        INSTANCE,
        &format!("const MAX_ID_LEN: usize = {MAX_ID_LEN};"),
    );
    declares(
        INSTANCE,
        "c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.')",
    );
    // #14124: the instance the ask route refuses as `relay_only`.
    declares(
        INSTANCE,
        &format!("pub const RELAY_ONLY_ID: &str = \"{RELAY_ONLY_ID}\";"),
    );
    // #12453: the stop marker the ask route refuses on.
    declares(
        "trusty-assistants/src/lifecycle/mod.rs",
        &format!("pub const STOPPED_FILE: &str = \"{STOPPED_FILE}\";"),
    );
    // #11748: the reply cap is the daemon's own line cap, 1 MiB.
    assert_eq!(ask::MAX_REPLY_BYTES, 1024 * 1024);
    declares(DAEMON, "pub const MAX_LINE_BYTES: u64 = 1024 * 1024;");
    // #11748: the client keeps its write half open; EOF cancels the ask.
    declares(DAEMON, "keeps its write half OPEN");
    // #12453: the window-thread key rule the route checks for a 400.
    declares(
        OWNER_TURNS,
        &format!(
            "pub const MAX_THREAD_KEY_LEN: usize = {};",
            ask_body::MAX_THREAD_KEY_LEN
        ),
    );
    declares(
        OWNER_TURNS,
        ".all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')",
    );
}

/// #11748 review (ruling (a)): the 503 hint names a verb `ta` accepts, which
/// runs a daemon that stays while its terminal holds stdin.
#[test]
fn the_daemon_hint_names_the_real_verb() {
    declares(
        DAEMON,
        &format!("pub const DAEMON_VERB: &str = \"{DAEMON_VERB}\";"),
    );
    declares(
        "trusty-assistants/Cargo.toml",
        &format!("[[bin]]\nname = \"{TA_BIN_NAME}\"\npath = \"src/main.rs\""),
    );
    // `ta ask-daemon <instance>`: the verb routes, and the id is the next argument.
    declares(
        "trusty-assistants/src/cli.rs",
        "Some(crate::ask::daemon::DAEMON_VERB) => Command::AskDaemon,",
    );
    declares(
        "trusty-assistants/src/cli.rs",
        "let Some(id) = args.get(2) else {",
    );
    declares(
        "trusty-assistants/src/ask/daemon/run.rs",
        "daemon run by hand from a terminal stays until that terminal closes stdin",
    );
    let id = InstanceId::parse("izzie").expect("id");
    assert!(
        daemon_hint(&id).contains("`ta ask-daemon izzie`"),
        "{}",
        daemon_hint(&id)
    );
}

#[test]
fn the_wire_structs_match_the_source() {
    let (path, text) = source(DAEMON);
    assert_eq!(
        struct_fields(&path, &text, "AskRequest"),
        // #12633: #12624 added `usage_log`; #12453 added `kind`.
        // #12453 M23: `thread`, sent at protocol 3; the console sends none.
        // #12832 Dc4: `files_session`, sent at protocol 4; mirrored.
        // #12453: `origin`; #12975: the console sends `chat` for every ask
        // (#13140) and never `cli`, the daemon's typed `ta ask` channel.
        [
            "protocol: u32",
            "question: String",
            "usage_log: Option<PathBuf>",
            "kind: Option<AskKind>",
            "thread: Option<ThreadRef>",
            "files_session: Option<FilesSession>",
            "thread_key: Option<String>",
            "origin: Option<AskOrigin>",
            // #12975: the verified owner's flag, read at protocol 5; the
            // console sends it, with `chat`, only for the verified owner.
            "owner_channel: Option<bool>",
            // #12945: display only; the console checks it before forwarding.
            "client_surface: Option<ClientSurface>",
            // #14098: the step lines, asked only with `X-TA-Progress: 1`.
            "progress: Option<bool>",
            // Reply ratings: digests and helpfulness only, omitted when empty.
            "reply_feedback: Vec<(String, bool)>",
            // #14330: upload names, sent at protocol 7, omitted when empty.
            "attachments: Vec<AttachmentName>",
            // #14811: the spoken marker, sent at protocol 9, omitted when absent.
            "spoken: Option<bool>",
            // #14811: the typed or spoken mark, sent at protocol 9.
            "input: Option<TurnInput>"
        ]
    );
    // #12453: `kind` is omitted when `None`, so a plain ask keeps its bytes.
    let (config_path, config) = source(ASK_CONFIG);
    let kind_field = "#[serde(default, skip_serializing_if = \"Option::is_none\")]\n    pub kind: Option<AskKind>,";
    assert!(
        text.contains(kind_field),
        "`{kind_field}` is not in {}",
        path.display()
    );
    for needle in [
        "#[serde(rename_all = \"lowercase\")]\npub enum AskKind {",
        // #13525: `digest`, the kind the console forwards from the page.
        "    #[default]\n    Ask,\n    /// A brief.\n    Brief,\n    /// #13525: a thread digest that may draft replies: the everyday model,\n    /// and no send, draft-creating or handoff tool for any origin.\n    Digest,",
        "    #[serde(rename = \"shortcut_result\")]\n    ShortcutResult,\n}",
    ] {
        assert!(
            config.contains(needle),
            "`{needle}` is not in {}",
            config_path.display()
        );
    }
    assert_eq!(
        struct_fields(&path, &text, "AskReply"),
        [
            "protocol: u32",
            "daemon_pid: u32",
            "outcome: ReplyOutcome",
            "files: Vec<String>",
            // #13525: the answer's reply drafts, mirrored as `ReplyDraft`.
            "drafts: Vec<ReplyDraft>"
        ]
    );
    // #13525: omitted when empty, and the draft shape the console mirrors.
    assert!(
        text.contains(
            "#[serde(default, skip_serializing_if = \"Vec::is_empty\")]\n    pub drafts: Vec<ReplyDraft>,"
        ),
        "`drafts` is not omitted when empty in {}",
        path.display()
    );
    let (drafts_path, drafts) = source(REPLY_DRAFTS);
    for (name, fields) in [
        (
            "ReplyDraft",
            &[
                "text: String",
                "source: DraftSource",
                "flags: Vec<DraftFlag>",
            ][..],
        ),
        (
            "DraftSource",
            &["thread_id: Option<String>", "message_ids: Vec<String>"][..],
        ),
        (
            "DraftFlag",
            &[
                "start: usize",
                "end: usize",
                "rule: FlagRule",
                "matched: String",
            ][..],
        ),
    ] {
        assert_eq!(struct_fields(&drafts_path, &drafts, name), fields, "{name}");
    }
    assert!(
        drafts.contains("#[serde(rename = \"match\")]\n    pub matched: String,"),
        "`match` is not the wire name of `matched` in {}",
        drafts_path.display()
    );
    // The console mirrors `rule` as a string: a rule name the engine adds still passes.
    declares(
        REPLY_DRAFT_RULES,
        "#[serde(rename_all = \"snake_case\")]\npub enum FlagRule {",
    );
    // #12832 Dc4: both new fields are omitted when empty, both ways.
    for field in [
        "#[serde(default, skip_serializing_if = \"Option::is_none\")]\n    pub files_session: Option<FilesSession>,",
        "#[serde(default, skip_serializing_if = \"Vec::is_empty\")]\n    pub files: Vec<String>,",
    ] {
        assert!(
            text.contains(field),
            "`{field}` is not in {}",
            path.display()
        );
    }
    for needle in [
        "#[serde(tag = \"outcome\", rename_all = \"snake_case\")]\npub enum ReplyOutcome {",
        "Answer { answer: String },",
        "kind: ReplyErrorKind,\n        message: String,",
        "#[serde(rename_all = \"snake_case\")]\npub enum ReplyErrorKind {",
        "    ProtocolMismatch,\n",
        "    BadRequest,\n",
        // #14330: a refused file, shown to the owner.
        "    Attachment,\n",
        "    Ask,\n}",
        "data_dir.join(format!(\"trusty-agents-{id}.sock\"))",
    ] {
        assert!(
            text.contains(needle),
            "`{needle}` is not in {}",
            path.display()
        );
    }
}

/// #14330: the version, the count and the name rule of attached files, and
/// that a request without files keeps its bytes, are the daemon's own.
#[test]
fn the_attachment_contract_matches_the_source() {
    const INPUT: &str = "trusty-assistants/src/ask/attachments_input.rs";
    declares(
        DAEMON,
        &format!("pub const ATTACHMENTS_PROTOCOL_VERSION: u32 = {ATTACHMENTS_PROTOCOL_VERSION};"),
    );
    declares(
        DAEMON,
        "#[serde(default, skip_serializing_if = \"Vec::is_empty\")]\n    pub attachments: Vec<AttachmentName>,",
    );
    declares(
        INPUT,
        &format!(
            "pub const MAX_ATTACHMENTS_PER_ASK: usize = {};",
            ask_body::MAX_ATTACHMENTS_PER_ASK
        ),
    );
    for rule in [
        "raw.strip_prefix(\"att_\").and_then(|r| r.split_once('-'))",
        "if hex.len() == 16",
        "hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))",
        "(1..=100).contains(&name.len())",
        "b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b' ' | b'-')",
    ] {
        declares(INPUT, rule);
    }
    assert_eq!(attachments_protocol(&[]), MIN_PROTOCOL_VERSION);
}

#[test]
fn the_turn_record_fields_match_the_source() {
    let (path, text) = source(TURN_LOG);
    assert!(text.contains("#[serde(deny_unknown_fields)]\npub struct TurnRecord {"));
    assert_eq!(
        struct_fields(&path, &text, "TurnRecord"),
        [
            "v: u32",
            "at: String",
            "asked_at: Option<String>",
            "question: String",
            "answer: String",
            "thread_key: Option<String>",
            "turn_id: Option<String>",
            "origin: Option<AskOrigin>",
            // #14330: held in memory only; no line carries it (below).
            "attachments: Vec<AttachmentNote>"
        ]
    );
    // #14330: a line for a turn with files has the fields of any other line.
    assert!(text.contains("#[serde(skip)]\n    pub attachments: Vec<AttachmentNote>,"));
    // See #12453 R2: a line without `turn_id` keeps its old bytes, both ways.
    assert!(text.contains(
        "#[serde(default, skip_serializing_if = \"Option::is_none\")]\n    pub turn_id: Option<String>,"
    ));
    // #13112: a line without `asked_at` keeps its old bytes, both ways.
    assert!(text.contains(
        "#[serde(default, skip_serializing_if = \"Option::is_none\")]\n    pub asked_at: Option<String>,"
    ));
    // #12453: an unkeyed line keeps its old bytes.
    assert!(text.contains(
        "#[serde(default, skip_serializing_if = \"Option::is_none\")]\n    pub thread_key: Option<String>,"
    ));
    // #13138: a line without `origin` keeps its old bytes, both ways.
    assert!(text.contains(
        "#[serde(default, skip_serializing_if = \"Option::is_none\")]\n    pub origin: Option<AskOrigin>,"
    ));
}

/// #12975: `cli` is the daemon's typed `ta ask` owner channel, which grants
/// on a typed yes alone; the console mirror cannot name it, so no console
/// code can send it, and a `cli` value never reads back as a console origin.
#[test]
fn the_console_origin_cannot_name_cli() {
    assert!(serde_json::from_str::<AskOrigin>("\"cli\"").is_err());
    assert_eq!(
        serde_json::from_str::<AskOrigin>("\"chat\"").expect("chat parses"),
        AskOrigin::Chat
    );
}

/// #12975: the console's `AskOrigin` declares `Chat` and nothing else; a
/// variant added back here fails, whatever its serde name.
#[test]
fn the_console_origin_mirror_has_no_cli_variant() {
    let (path, text) = source("trusty-console/src/assistants_uds/mod.rs");
    let start = text
        .find("pub enum AskOrigin {")
        .unwrap_or_else(|| panic!("no `pub enum AskOrigin` in {}", path.display()));
    let body = &text[start..];
    let end = body.find("\n}").expect("enum closes");
    let variants: Vec<&str> = body[..end]
        .lines()
        .skip(1)
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("//") && !l.starts_with('#'))
        .collect();
    assert_eq!(variants, ["Chat,"], "{}", path.display());
}

/// AC4: the JSON shape is pinned as literals; a change on either side fails.
#[test]
fn the_wire_shapes_are_pinned() {
    assert_eq!(PROTOCOL_VERSION, 2);
    assert_eq!(request_protocol(None), 1);
    assert_eq!(request_protocol(Some(AskKind::Brief)), 2);
    let req = AskRequest {
        protocol: request_protocol(None),
        question: "q".into(),
        usage_log: None,
        kind: None,
        files_session: None,
        thread_key: None,
        client_surface: None,
        reply_feedback: Vec::new(),
        origin: None,
        owner_channel: None,
        progress: None,
        attachments: Vec::new(),
        spoken: None,
        input: None,
    };
    assert_eq!(
        serde_json::to_value(&req).expect("ser"),
        json!({"protocol": 1, "question": "q"})
    );
    // #12945: a checked surface goes as `client_surface`.
    let surfaced = AskRequest {
        client_surface: Some("tui".into()),
        ..req
    };
    assert_eq!(
        serde_json::to_value(&surfaced).expect("ser"),
        json!({"protocol": 1, "question": "q", "client_surface": "tui"})
    );
    // #12975: the verified owner goes as `"origin": "chat"` plus
    // `"owner_channel": true` at protocol 5, which the daemon runs as its
    // `chat_owner` channel; `cli` stays the daemon's typed `ta ask` only.
    assert_eq!(OWNER_PROTOCOL_VERSION, 5);
    let owner = AskRequest {
        protocol: OWNER_PROTOCOL_VERSION,
        origin: Some(AskOrigin::Chat),
        owner_channel: Some(true),
        client_surface: None,
        ..surfaced
    };
    assert_eq!(
        serde_json::to_string(&owner).expect("ser"),
        r#"{"protocol":5,"question":"q","origin":"chat","owner_channel":true}"#
    );
    // #13140: a non-owner ask goes as `"origin": "chat"`, which the daemon
    // declares and which is not its owner channel; #12975: no flag key.
    let chat = AskRequest {
        protocol: request_protocol(None),
        owner_channel: None,
        ..owner
    };
    assert_eq!(
        serde_json::to_value(&chat).expect("ser"),
        json!({"protocol": 1, "question": "q", "origin": "chat"})
    );
    // #14811: a spoken ask goes as `"spoken": true` at protocol 9.
    assert_eq!(SPOKEN_PROTOCOL_VERSION, 9);
    assert_eq!((spoken_protocol(true), spoken_protocol(false)), (9, 1));
    let spoken = AskRequest {
        protocol: SPOKEN_PROTOCOL_VERSION,
        spoken: Some(true),
        ..chat
    };
    assert_eq!(
        serde_json::to_string(&spoken).expect("ser"),
        r#"{"protocol":9,"question":"q","origin":"chat","spoken":true}"#
    );
    // #14811: the mark goes as `"input"` at protocol 9, after `spoken`.
    let typed = AskRequest {
        spoken: None,
        input: Some(TurnInput::Typed),
        ..spoken.clone()
    };
    assert_eq!(
        serde_json::to_string(&typed).expect("ser"),
        r#"{"protocol":9,"question":"q","origin":"chat","input":"typed"}"#
    );
    let said = AskRequest {
        input: Some(TurnInput::Spoken),
        ..spoken
    };
    assert_eq!(
        serde_json::to_string(&said).expect("ser"),
        r#"{"protocol":9,"question":"q","origin":"chat","spoken":true,"input":"spoken"}"#
    );
    // #12975: `cli` stays the daemon's value for `ta ask`; the console has
    // no `Cli` (`the_console_origin_cannot_name_cli`).
    declares(
        OWNER_TURNS,
        "#[serde(rename_all = \"snake_case\")]\npub enum AskOrigin {\n    /// `ta ask` at the owner's terminal: the owner channel.\n    Cli,",
    );
    declares(OWNER_TURNS, "    Chat,\n");
    // #12975: the daemon's owner channels are `cli` and its own `chat_owner`.
    declares(
        OWNER_TURNS,
        "matches!(origin, Some(Self::Cli | Self::ChatOwner))",
    );
    let answer = AskReply {
        protocol: 1,
        daemon_pid: 7,
        outcome: ReplyOutcome::Answer { answer: "a".into() },
        files: vec![],
        drafts: vec![],
    };
    assert_eq!(
        serde_json::to_value(&answer).expect("ser"),
        json!({"protocol": 1, "daemon_pid": 7, "outcome": "answer", "answer": "a"})
    );
    let refused: AskReply = serde_json::from_value(json!({
        "protocol": 1, "daemon_pid": 7, "outcome": "error",
        "kind": "protocol_mismatch", "message": "m"
    }))
    .expect("de");
    assert_eq!(
        refused.outcome,
        ReplyOutcome::Error {
            kind: ReplyErrorKind::ProtocolMismatch,
            message: "m".into()
        }
    );
    for (kind, text) in [
        (ReplyErrorKind::BadRequest, "bad_request"),
        (ReplyErrorKind::Ask, "ask"),
        (ReplyErrorKind::Attachment, "attachment"),
    ] {
        assert_eq!(serde_json::to_value(kind).expect("ser"), json!(text));
    }
    for (kind, text) in [
        (AskKind::Ask, "ask"),
        (AskKind::Brief, "brief"),
        (AskKind::ShortcutResult, "shortcut_result"),
    ] {
        assert_eq!(serde_json::to_value(kind).expect("ser"), json!(text));
    }
}

/// #12633: a request without `usage_log` keeps the pre-#12624 bytes, so an
/// older daemon parses it, and a line without the field still parses here.
#[test]
fn a_request_without_a_usage_log_keeps_the_old_wire_shape() {
    let req = AskRequest {
        protocol: request_protocol(None),
        question: "q".into(),
        usage_log: None,
        kind: None,
        files_session: None,
        thread_key: None,
        client_surface: None,
        reply_feedback: Vec::new(),
        origin: None,
        owner_channel: None,
        progress: None,
        attachments: Vec::new(),
        spoken: None,
        input: None,
    };
    let line = serde_json::to_string(&req).expect("ser");
    assert_eq!(line, r#"{"protocol":1,"question":"q"}"#);
    let back: AskRequest = serde_json::from_str(&line).expect("de");
    assert_eq!(back, req);
    let with: AskRequest =
        serde_json::from_value(json!({"protocol": 1, "question": "q", "usage_log": "/u.jsonl"}))
            .expect("de");
    assert_eq!(with.usage_log.as_deref(), Some(Path::new("/u.jsonl")));
    // #12453: a request with a kind parses too.
    let brief: AskRequest =
        serde_json::from_value(json!({"protocol": 2, "question": "q", "kind": "brief"}))
            .expect("de");
    assert_eq!(brief.kind, Some(AskKind::Brief));
}

/// #12832 Dc4: a thread id rides at version 4 as `files_session`; anything
/// else is refused before it reaches the wire; a reply's files parse.
#[test]
fn a_files_session_goes_at_version_4_and_a_bad_one_is_refused() {
    let session = FilesSession::parse("thr_0123456789abcdef").expect("a thread id");
    assert_eq!(sent_protocol(None), 1);
    assert_eq!(sent_protocol(Some(&session)), 4);
    let req = AskRequest {
        protocol: sent_protocol(Some(&session)),
        question: "q".into(),
        usage_log: None,
        kind: None,
        files_session: Some(session),
        thread_key: None,
        client_surface: None,
        reply_feedback: Vec::new(),
        origin: None,
        owner_channel: None,
        progress: None,
        attachments: Vec::new(),
        spoken: None,
        input: None,
    };
    let wire = json!({"protocol": 4, "question": "q", "files_session": "thr_0123456789abcdef"});
    assert_eq!(serde_json::to_value(&req).expect("ser"), wire);
    assert_eq!(serde_json::from_value::<AskRequest>(wire).expect("de"), req);
    for bad in [
        "",
        "thr_",
        "thr_0123456789ABCDEF",
        "thr_0123456789abcde",
        "thr_0123456789abcdef0",
        "ta-ask:izzie",
        "thr_../../etc/passw",
        "x_0123456789abcdef",
    ] {
        assert!(FilesSession::parse(bad).is_err(), "{bad}");
        let line = json!({"protocol": 4, "question": "q", "files_session": bad});
        assert!(serde_json::from_value::<AskRequest>(line).is_err(), "{bad}");
    }
    let reply: AskReply = serde_json::from_value(json!({
        "protocol": 4, "daemon_pid": 7, "outcome": "answer", "answer": "a",
        "files": ["article.md", "teaser.md"]
    }))
    .expect("de");
    assert_eq!(reply.files, ["article.md", "teaser.md"]);
}

#[test]
fn the_socket_path_follows_the_ta_spelling() {
    let id = InstanceId::parse("izzie").expect("valid");
    assert_eq!(
        socket_path_in(Path::new("/data"), &id),
        Path::new("/data/trusty-agents-izzie.sock")
    );
}

#[test]
fn instance_ids_follow_the_ta_rule() {
    for ok in ["izzie", "bob-kb", "a.b_c-1", "x"] {
        assert!(InstanceId::parse(ok).is_ok(), "{ok}");
    }
    let long = "a".repeat(65);
    for bad in [
        "",
        ".",
        "..",
        "../etc",
        "a/b",
        "a\\b",
        "OKG",
        "Bob",
        " izzie",
        "a b",
        "---",
        "a%2f",
        long.as_str(),
    ] {
        assert!(InstanceId::parse(bad).is_err(), "{bad:?} must be refused");
    }
}

#[test]
fn the_root_resolves_like_ta() {
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        move |k: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == k)
                .map(|(_, v)| std::ffi::OsString::from(v))
        }
    };
    assert_eq!(
        root_from(env(&[
            ("TA_ASSISTANTS_DIR", "/a"),
            ("TAGENT_ASSISTANTS_DIR", "/b"),
            ("HOME", "/h")
        ])),
        Ok(PathBuf::from("/a"))
    );
    assert_eq!(
        root_from(env(&[
            ("TA_ASSISTANTS_DIR", ""),
            ("TAGENT_ASSISTANTS_DIR", "/b")
        ])),
        Ok(PathBuf::from("/b"))
    );
    assert_eq!(
        root_from(env(&[("HOME", "/h")])),
        Ok(PathBuf::from("/h/trusty-agents"))
    );
    assert!(root_from(env(&[])).is_err());
}

#[test]
fn limit_defaults_clamps_and_refuses() {
    assert_eq!(parse_limit(None), Ok(DEFAULT_TURN_LIMIT));
    assert_eq!(parse_limit(Some("5")), Ok(5));
    assert_eq!(parse_limit(Some("100000")), Ok(MAX_TURN_LIMIT));
    assert!(parse_limit(Some("0")).is_err());
    assert!(parse_limit(Some("-1")).is_err());
    assert!(parse_limit(Some("ten")).is_err());
}

fn line(n: usize) -> String {
    format!(r#"{{"v":1,"at":"t{n}","question":"q{n}","answer":"a{n}"}}"#)
}

#[test]
fn the_tail_is_the_newest_records() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir.path().join(TURN_LOG_FILE);
    let body: String = (1..=5).map(|n| line(n) + "\n").collect();
    std::fs::write(&log, body).expect("write");
    let tail = read_tail(&log, 2).expect("read");
    let ats: Vec<_> = tail.turns.iter().map(|t| t.at.as_str()).collect();
    assert_eq!(ats, ["t4", "t5"]);
    assert_eq!((tail.total, tail.skipped), (5, 0));
    let missing = read_tail(&dir.path().join("absent.jsonl"), 2).expect("read");
    assert_eq!(
        (missing.turns.len(), missing.total, missing.skipped),
        (0, 0, 0)
    );
}

#[test]
fn a_bad_line_is_counted_not_fatal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir.path().join(TURN_LOG_FILE);
    let body = format!(
        "{}\nnot json\n\n{}\n{}\n{}",
        line(1),
        r#"{"v":2,"at":"x","question":"q","answer":"a"}"#,
        r#"{"v":1,"at":"x","question":"q","answer":"a","extra":1}"#,
        line(2),
    );
    let mut bytes = body.into_bytes();
    bytes.extend_from_slice(b"\n\xff\xfe\n");
    std::fs::write(&log, bytes).expect("write");
    let tail = read_tail(&log, 10).expect("read");
    let ats: Vec<_> = tail.turns.iter().map(|t| t.at.as_str()).collect();
    assert_eq!(ats, ["t1", "t2"]);
    assert_eq!((tail.total, tail.skipped), (2, 5));
}

/// #13138: a line `ta` wrote with `origin` is kept, not skipped as an
/// unknown field; #13140: a `chat` line too. #13112: an ordinary turn is
/// served with no `origin`, so no line carries one.
#[test]
fn a_line_with_an_origin_is_kept_not_skipped() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir.path().join(TURN_LOG_FILE);
    let body = format!(
        "{}\n{}\n{}\n",
        line(1),
        r#"{"v":1,"at":"t2","question":"q","answer":"a","origin":"cli"}"#,
        r#"{"v":1,"at":"t3","question":"q","answer":"a","origin":"chat"}"#
    );
    std::fs::write(&log, body).expect("write");
    let tail = read_tail(&log, 10).expect("read");
    assert_eq!((tail.total, tail.skipped), (3, 0));
    let origins: Vec<_> = tail.turns.iter().map(|t| t.origin.as_deref()).collect();
    assert_eq!(origins, [None, None, None]);
    let served = serde_json::to_value(&tail.turns).expect("serialize");
    assert!(served[1].get("origin").is_none(), "{served}");
    assert_eq!(served[1]["at"], "t2", "{served}");
}

/// See #12453 R2: a line `ta` wrote with a `turn_id`, or an older one with
/// `null`, is kept, not skipped as an unknown field.
#[test]
fn a_line_with_a_turn_id_is_kept_not_skipped() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir.path().join(TURN_LOG_FILE);
    let body = format!(
        "{}\n{}\n{}\n",
        line(1),
        r#"{"v":1,"at":"t2","question":"q","answer":"a","turn_id":"7f1c0b9e-1d2a-4e1b-9a3c-2b4d6e8f0a1c","origin":"cli"}"#,
        r#"{"v":1,"at":"t3","question":"q","answer":"a","turn_id":null}"#
    );
    std::fs::write(&log, body).expect("write");
    let tail = read_tail(&log, 10).expect("read");
    assert_eq!((tail.total, tail.skipped), (3, 0));
    let ats: Vec<_> = tail.turns.iter().map(|t| t.at.as_str()).collect();
    assert_eq!(ats, ["t1", "t2", "t3"]);
}

/// #11747: a cut window drops its first, partial line uncounted, and a window
/// starting exactly on a line boundary keeps that line.
#[test]
fn the_window_drops_its_first_partial_line() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir.path().join(TURN_LOG_FILE);
    let body: String = (1..=9).map(|n| line(n) + "\n").collect();
    let width = (line(1).len() + 1) as u64;
    std::fs::write(&log, &body).expect("write");

    let ats = |t: &super::turns::TurnTail| -> Vec<String> {
        t.turns.iter().map(|t| t.at.clone()).collect()
    };
    let mid = read_tail_window(&log, 10, 2 * width + 5).expect("read");
    assert_eq!(ats(&mid), ["t8", "t9"]);
    assert_eq!((mid.total, mid.skipped, mid.truncated), (2, 0, true));

    let exact = read_tail_window(&log, 10, 3 * width).expect("read");
    assert_eq!(ats(&exact), ["t7", "t8", "t9"]);
    assert_eq!((exact.total, exact.skipped, exact.truncated), (3, 0, true));

    let tiny = read_tail_window(&log, 10, 4).expect("read");
    assert_eq!((tiny.total, tiny.skipped, tiny.truncated), (0, 0, true));

    let whole = read_tail_window(&log, 10, 9 * width).expect("read");
    assert_eq!((whole.total, whole.skipped, whole.truncated), (9, 0, false));
}

const LEDGER: &str = "trusty-assistants/src/handoff/ledger.rs";
const HANDOFF: &str = "trusty-assistants/src/handoff/mod.rs";

/// #12453: the ledger file, version, record tags and fields the console folds
/// are `ta`'s own; a change there fails here.
#[test]
fn the_ledger_mirror_matches_the_source() {
    declares(
        LEDGER,
        &format!(
            "pub const LEDGER_FILE: &str = \"{}\";",
            handoffs::LEDGER_FILE
        ),
    );
    declares(
        LEDGER,
        &format!(
            "pub const LEDGER_RECORD_VERSION: u32 = {};",
            handoffs::LEDGER_RECORD_VERSION
        ),
    );
    declares(LEDGER, "home.stores_dir().join(LEDGER_FILE)");
    for needle in [
        "#[serde(tag = \"kind\", rename_all = \"snake_case\")]\npub enum LedgerRecord {",
        // #13648: `Intent` gained an optional `managed_session_id`; the
        // console ignores it (`a_tc_intent_with_a_managed_session_id_is_read`).
        "    Intent {\n        v: u32,\n        key: String,\n        at: String,\n        target: Target,\n        task: String,\n        /// #13648: the tc managed session id (a UUID) this key dispatches\n        /// under; `None` on tm, Architect and rows written before it.\n        #[serde(default, skip_serializing_if = \"Option::is_none\")]\n        managed_session_id: Option<String>,\n    },",
        "    Done {\n        v: u32,\n        key: String,\n        at: String,\n        result: Outcome,\n    },",
        "#[serde(tag = \"outcome\", rename_all = \"snake_case\")]\npub enum Outcome {",
        "    Dispatched {",
        "    Failed { error: String },",
        "    OutcomeUnknown { error: String },",
        // The fold: the first intent keeps target and task; a later one reopens.
        ".and_modify(|e| {",
        "e.outcome = open.clone();",
        // #12453 R11: a resolution is a third record kind; the console reads it
        // and ignores it, since it serves dispatch state only.
        "    Resolved {\n        v: u32,\n        key: String,\n        at: String,\n        #[serde(default, skip_serializing_if = \"Option::is_none\")]\n        note: Option<String>,\n    },",
        // #12797: J6 added `CancelIntent` and `Cancelled`, J7 `NotifyIntent` and
        // `Notified`; the mirror parses each and serves none of them.
        "    CancelIntent { v: u32, key: String, at: String },",
        "    Cancelled { v: u32, key: String, at: String },",
        "    NotifyIntent {\n        v: u32,\n        key: String,\n        at: String,\n        text: String,\n    },",
        "    Notified { v: u32, key: String, at: String },",
        "Self::Intent { v, .. }\n            | Self::Done { v, .. }\n            | Self::Resolved { v, .. }\n            | Self::CancelIntent { v, .. }\n            | Self::Cancelled { v, .. }\n            | Self::NotifyIntent { v, .. }\n            | Self::Notified { v, .. } => *v,",
        // #12453 (critic): an open intent reads `OutcomeUnknown` in `ta`.
        "let open = Outcome::OutcomeUnknown {",
        "A completion with no intent before it is\n    /// ignored.",
    ] {
        declares(LEDGER, needle);
    }
    // #12453 M22: `Target` gained `Architect`; the console's `Harness` mirrors it.
    declares(
        HANDOFF,
        "#[serde(rename_all = \"snake_case\")]\npub enum Target {\n    /// trusty-mpm, through its durable managed session.\n    Tm,\n    /// trusty-code, through `task.run`.\n    Tc,\n    /// The Architect, through `architect_send`; only `ta approve` sends to it.\n    // #12453 M22\n    Architect,\n}",
    );
}

/// #13648: a tc intent carrying `managed_session_id` is a valid record to the
/// console's reader, not a skipped line; the reader does not serve the id.
#[test]
fn a_tc_intent_with_a_managed_session_id_is_read() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = dir.path().join(handoffs::LEDGER_FILE);
    let line = format!(
        r#"{{"kind":"intent","v":{},"key":"k1","at":"2026-12-01T10:00:00+00:00","target":"tc","task":"summarise the notes","managed_session_id":"0b7e6f2a-3c1d-4e5f-9a8b-7c6d5e4f3a2b"}}"#,
        handoffs::LEDGER_RECORD_VERSION
    );
    std::fs::write(&ledger, line + "\n").expect("write");
    let list = handoffs::read_ledger(&ledger)
        .expect("read")
        .expect("the ledger exists");
    assert_eq!((list.skipped, list.truncated), (0, false));
    assert_eq!(
        list.tasks,
        [handoffs::Task {
            key: "k1".into(),
            harness: handoffs::Harness::Tc,
            at: "2026-12-01T10:00:00+00:00".into(),
            outcome: handoffs::TaskOutcome::Pending,
            title: "summarise the notes".into(),
        }]
    );
}

/// #12453 (D6 open): the title is at most 60 characters, cut between chars.
#[test]
fn a_task_title_is_cut_on_a_char_boundary() {
    assert_eq!(handoffs::TITLE_MAX_CHARS, 60);
    assert_eq!(handoffs::task_title("short"), "short");
    assert_eq!(handoffs::task_title(&"é".repeat(70)), "é".repeat(60));
    assert_eq!(handoffs::task_title(&"x".repeat(60)), "x".repeat(60));
}

const PLAN_MOD: &str = "trusty-assistants/src/plan/mod.rs";
const PLAN_CLI: &str = "trusty-assistants/src/plan/cli.rs";
const PLAN_RULE: &str = "trusty-assistants/src/plan/rule.rs";

/// #12865: the `ta plan` surface the plan routes run — the refusal status,
/// the flags `add_args` emits, the rule shape `RuleBody` mirrors, and the
/// list object the GET passes through.
#[test]
fn the_plan_contract_matches_the_source() {
    declares(
        PLAN_MOD,
        &format!("pub const EXIT_REFUSED: u8 = {};", plans_cli::EXIT_REFUSED),
    );
    for flag in [
        "\"--assistant\"",
        "\"--instruction\"",
        "\"--title\"",
        "\"--once\"",
        "\"--every\"",
        "\"--hourly\"",
        "\"--daily\"",
        "\"--weekly\"",
        "\"--monthly\"",
        "\"--tz\"",
        "\"--monitor\"",
        "\"--origin-thread\"",
        "\"--check\"",
        "\"--account\"",
        "\"--select\"",
        "\"--json\"",
    ] {
        declares(PLAN_CLI, flag);
    }
    // #12800: a label with a comma is refused here with `ta`'s own reason.
    declares(
        "trusty-assistants/src/plan/check.rs",
        &format!("\"{}\"", plans_cli::LABEL_REASON),
    );
    declares(PLAN_CLI, "\"pause\" | \"resume\" | \"delete\" =>");
    declares(PLAN_CLI, "\"edit\" =>");
    // #12800: `PlanCheck.svelte` shows no failure for this reason.
    declares(
        "trusty-console/ui-assistants/src/PlanCheck.svelte",
        check_runs::CANCELLED,
    );
    // #13112: `valid_origin_thread` mirrors `origin_thread_from`.
    declares(PLAN_CLI, "let safe = (1..=64).contains(&raw.len())");
    declares(
        PLAN_CLI,
        ".all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');",
    );
    declares(
        PLAN_CLI,
        "println!(\"{}\", serde_json::json!({ \"plans\": views }));",
    );
    // `cli_message` reads the reason after this prefix.
    declares(
        "trusty-assistants/src/cli.rs",
        "eprintln!(\"Error: {refused}\");",
    );
    for shape in [
        "#[serde(tag = \"kind\", rename_all = \"snake_case\")]\npub enum Rule {",
        "Every { secs: u64 },",
        "Hourly,",
        "Monthly {\n        day: u32,",
        "weekday: Weekday,",
    ] {
        declares(PLAN_RULE, shape);
    }
}

const THREADS: &str = "trusty-assistants/src/ask/threads.rs";
const PLAN_TICK: &str = "trusty-assistants/src/plan/tick.rs";

/// #13112: the thread-file fields and values `scheduled` reads exist in
/// `ta` with the same names and types.
#[test]
fn the_thread_fields_match_the_source() {
    use super::scheduled::{PLAN_KEY_PREFIX, THREADS_DIR};
    let (path, text) = source(THREADS);
    let thread = struct_fields(&path, &text, "Thread");
    for field in [
        "origin: Origin",
        "key: String",
        "created: String",
        "turns: Vec<ThreadTurn>",
    ] {
        assert!(
            thread.iter().any(|f| f == field),
            "`{field}` is not a `Thread` field in {}: {thread:?}",
            path.display()
        );
    }
    let turn = struct_fields(&path, &text, "ThreadTurn");
    for field in [
        "text: String",
        "at: String",
        "reply: Option<String>",
        "state: TurnState",
    ] {
        assert!(
            turn.iter().any(|f| f == field),
            "`{field}` is not a `ThreadTurn` field in {}: {turn:?}",
            path.display()
        );
    }
    declares(
        THREADS,
        &format!("pub const THREADS_DIR: &str = \"{THREADS_DIR}\";"),
    );
    declares(
        THREADS,
        "#[serde(rename_all = \"lowercase\")]\npub enum Origin {\n    Owner,\n    Branch,\n    Task,",
    );
    declares(
        THREADS,
        "#[serde(rename_all = \"lowercase\")]\npub enum TurnState {\n    Open,\n    Done,\n    Failed,\n}",
    );
    declares(THREADS, "format!(\"thr_{hex}\")");
    declares(
        PLAN_TICK,
        &format!("format!(\"{PLAN_KEY_PREFIX}{{id}}@{{}}\", slot.timestamp())"),
    );
    declares(PLAN_TICK, "origin: Origin::Task,");
}

/// #12800: the plan-store lines and the thread origin `check_runs` reads exist
/// in `ta` with the same names.
#[test]
fn the_check_records_match_the_source() {
    use super::check_runs::{CANCELLED, PLANS_FILE};
    const RECORD: &str = "trusty-assistants/src/plan/record.rs";
    const STORE: &str = "trusty-assistants/src/plan/store.rs";
    const CHECK_TICK: &str = "trusty-assistants/src/plan/check_tick.rs";
    for shape in [
        "#[serde(tag = \"kind\", rename_all = \"snake_case\")]\npub enum PlanRecord {",
        "    Created {\n        v: u32,\n        id: String,\n        at: DateTime<Utc>,",
        "        title: String,",
        "        check: Option<CheckSpec>,",
        "    Settled {\n        v: u32,\n        id: String,\n        at: DateTime<Utc>,",
        "        state: RunState,",
        "        error: Option<String>,",
    ] {
        declares(RECORD, shape);
    }
    declares(
        STORE,
        "#[serde(rename_all = \"snake_case\")]\npub enum RunState {",
    );
    declares(STORE, "    Failed,\n}");
    declares(
        STORE,
        &format!("pub const PLANS_FILE: &str = \"{PLANS_FILE}\";"),
    );
    declares(
        PLAN_TICK,
        &format!("pub const CANCELLED: &str = \"{CANCELLED}\";"),
    );
    declares(
        CHECK_TICK,
        "origin: Origin::Event,\n        key: slot_key(&plan.id, slot),",
    );
}

/// #14492: the `answer` line `architect_answers` reads, and the thread id its
/// chat key comes from, exist in `ta` with the same names.
#[test]
fn the_architect_answer_records_match_the_source() {
    use super::architect_answers::REQUESTS_FILE;
    const REQUESTS: &str = "trusty-assistants/src/handoff/architect_requests.rs";
    declares(
        REQUESTS,
        &format!("pub const REQUESTS_FILE: &str = \"{REQUESTS_FILE}\";"),
    );
    declares(
        REQUESTS,
        "#[serde(tag = \"kind\", rename_all = \"snake_case\")]\npub enum RequestRecord {",
    );
    declares(
        REQUESTS,
        "    Answer {\n        v: u32,\n        /// When it was posted.\n        at: String,\n        thread: String,",
    );
    declares(
        "trusty-assistants/src/handoff/architect.rs",
        "format!(\"ta-ask:{id}\")",
    );
    declares(
        "trusty-assistants/src/ask/owner_turns.rs",
        "format!(\"{}:{key}\", ask_thread_id(instance))",
    );
}

/// #13112: a scheduled turn's plan id is the `<id>` of `plan_<id>@<slot>`,
/// and a key that does not hold a valid id gives none.
#[test]
fn the_plan_id_comes_from_the_slot_key() {
    use super::scheduled::plan_id_of;
    assert_eq!(
        plan_id_of("plan_a1b2c3d4e5f6@1767225600").as_deref(),
        Some("a1b2c3d4e5f6")
    );
    assert_eq!(plan_id_of("plan_p1@100").as_deref(), Some("p1"));
    for bad in [
        "plan_@100",
        "plan_a1b2",
        "plan_../x@100",
        "plan_A1@100",
        "task_a1@100",
        "a1@100",
    ] {
        assert_eq!(plan_id_of(bad), None, "{bad}");
    }
}

/// Write three same-size finished plan threads under `<home>/stores/threads/`;
/// returns one file's length.
fn three_plan_threads(home: &Path) -> u64 {
    let threads = home.join("stores").join("threads");
    std::fs::create_dir_all(&threads).expect("mkdir");
    let mut len = 0;
    for n in 1..=3 {
        let body = json!({
            "origin": "task",
            "key": format!("plan_p{n}@100"),
            "created": "2026-11-23T00:00:00+00:00",
            "turns": [{
                "text": format!("run p{n}"),
                "at": format!("2026-11-23T00:00:0{n}+00:00"),
                "reply": "ok",
                "state": "done",
            }],
        })
        .to_string();
        len = body.len() as u64;
        std::fs::write(threads.join(format!("thr_{n:016}.json")), body).expect("write");
    }
    len
}

/// #13112: the read holds at most `limit` turns, and a byte budget that
/// cannot hold the next file stops the read and sets `truncated`.
#[test]
fn the_thread_byte_budget_sets_truncated() {
    use super::scheduled::read_scheduled_within;
    let dir = tempfile::tempdir().expect("tempdir");
    let len = three_plan_threads(dir.path());

    let all = read_scheduled_within(dir.path(), 2, u64::MAX);
    assert_eq!(all.turns.len(), 2, "only `limit` turns are kept");
    assert_eq!((all.total, all.skipped, all.truncated), (3, 0, false));
    let questions: Vec<&str> = all.turns.iter().map(|t| t.question.as_str()).collect();
    assert_eq!(questions, ["run p2", "run p3"]);

    let cut = read_scheduled_within(dir.path(), 10, len + len / 2);
    assert_eq!(cut.turns.len(), 1, "the budget holds one file");
    assert_eq!((cut.total, cut.skipped, cut.truncated), (1, 0, true));
}
