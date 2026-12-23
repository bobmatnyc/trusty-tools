//! #13300: an unreplied MCP message stays in every wake list whatever its
//! kind, and the inject block shows every MCP line, as `pm_cursor.py` at
//! Architect pin `3422ecff` (`unread`, R9, and `inject_block`).
//!
//! `fixtures/inbox_render/gen.py` ran each `scenarios` entry in a fresh inbox
//! at a pinned `now`: the pin's `inject_block` (dashboard sync recorded), then
//! `pm_intake.py push-due` and `pm_intake.py unread --wake-only`. The block is
//! the pin's verbatim; [`port_names`] maps its three command-naming header
//! texts to the port's (#13477), and every other byte must match.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::inbox::cli::{Options, run};
use trusty_architect::inbox::cursor::{Inbox, Message};
use trusty_architect::inbox::escalate::{EscalationState, SummarySync, inject_block_at};
use trusty_architect::writers::Outcome;

fn golden() -> Value {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/inbox_render/golden.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn scenario(name: &str) -> Value {
    golden()["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == name)
        .unwrap_or_else(|| panic!("no scenario {name} in the golden"))
        .clone()
}

/// The scenario's inbox: its raw rows in order and the seeded escalation state, if any.
fn scenario_inbox(s: &Value) -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("inbox");
    std::fs::create_dir_all(&dir).unwrap();
    let body: String = s["raws"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| format!("{}\n", r.as_str().unwrap()))
        .collect();
    std::fs::write(dir.join("pm-messages.jsonl"), body).unwrap();
    if !s["escalation"].is_null() {
        std::fs::write(dir.join("pm-escalation.json"), s["escalation"].to_string()).unwrap();
    }
    (tmp, dir)
}

fn now(s: &Value) -> f64 {
    s["now"].as_f64().unwrap()
}

/// The pin's header texts and the port's (#13477 renamed the commands they name).
const HEADERS: [(&str, &str); 3] = [
    (
        "MCP MESSAGES UNREAD (outside agent waits on a reply; answer with: python3 scripts/architect-mcp.py reply <id> \"<text>\", which also acks; pm_intake.py ack is refused)",
        "MCP MESSAGES UNREAD (outside agent waits on a reply; reply with: trusty-architect-mcp reply <id> \"<text>\"; a plain ack is refused, so ack without a reply with: trusty-architect-inbox ack <id> --outcome ... --no-reply-needed)",
    ),
    (
        "PM MESSAGES UNREAD (ack with pm_intake.py ack <id> --outcome ...)",
        "PM MESSAGES UNREAD (ack with trusty-architect-inbox ack <id> --outcome ...)",
    ),
    (
        "then `pm_intake.py push-due --mark`): ",
        "then `trusty-architect-inbox push-due --mark`): ",
    ),
];

/// The pin's block with its header texts named as the port names them.
fn port_names(pin: &str) -> String {
    HEADERS
        .iter()
        .fold(pin.to_owned(), |b, (py, rs)| b.replace(py, rs))
}

/// The pin's stubbed `_dashboard_sync`: records `[item, count, oldest id]`, answers `A07`.
struct Recording {
    calls: RefCell<Vec<Value>>,
}

impl Recording {
    fn new() -> Self {
        Self {
            calls: RefCell::new(Vec::new()),
        }
    }
}

impl SummarySync for Recording {
    fn sync(
        &self,
        item: Option<&str>,
        count: usize,
        oldest: Option<&Message>,
        _now: f64,
    ) -> Option<String> {
        self.calls.borrow_mut().push(serde_json::json!([
            item,
            count,
            oldest.map(|m| m.id.clone())
        ]));
        Some("A07".to_owned())
    }
}

/// `trusty-architect-inbox ARGV` over the scenario's inbox at its `now`.
fn cli(dir: &Path, now: f64, sync: &dyn SummarySync, argv: &[&str]) -> Outcome {
    let hook = |p: &Path| p.display().to_string();
    let opts = Options {
        checkout: None,
        environ: vec![(
            "ARCHITECT_INBOX_DIR".to_owned(),
            dir.to_string_lossy().into_owned(),
        )],
        clock: Arc::new(FakeClock::new(now)),
        hook_command: &hook,
        sync,
    };
    let argv: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
    let out = run(&argv, &opts);
    assert_eq!(out.code, 0, "{argv:?}: {}", out.stderr);
    out
}

fn strings(v: &Value) -> Vec<&str> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap())
        .collect()
}

/// The `inject` block for a scenario, against the pin's.
fn assert_inject_matches(name: &str) {
    let s = scenario(name);
    let (_tmp, dir) = scenario_inbox(&s);
    let out = cli(&dir, now(&s), &Recording::new(), &["inject"]);
    let want = port_names(s["block"].as_str().unwrap());
    assert_eq!(out.stdout.strip_suffix('\n'), Some(want.as_str()), "{name}");
}

/// Why: an outside agent waits on an MCP reply whatever the message's kind;
/// `architect_send` defaults to `fyi`, so a plain MCP note classifies `hold`.
/// What: `unread --wake-only` lists the unreplied MCP `fyi` row (tagged
/// `[hold]`) and still leaves out the plain PM `fyi` row.
/// Test: this test; red while `unread(true)` keeps only `wake` rows.
#[test]
fn unread_wake_only_keeps_an_mcp_hold_row() {
    let s = scenario("mcp-hold-row");
    let (_tmp, dir) = scenario_inbox(&s);
    let out = cli(&dir, now(&s), &Recording::new(), &["unread", "--wake-only"]);
    assert_eq!(
        out.stdout.lines().collect::<Vec<_>>(),
        strings(&s["unread_wake_only"])
    );
}

/// The hook's call (`hooks/live_sources.rs`, shadow target): the MCP hold row
/// gets its MCP header, its line and the PUSH DUE line.
#[test]
fn hook_block_shows_an_mcp_hold_row() {
    let s = scenario("mcp-hold-row");
    let (tmp, dir) = scenario_inbox(&s);
    let shadow = tmp.path().join("shadow");
    std::fs::create_dir_all(&shadow).unwrap();
    let inbox = Inbox { dir };
    let state = EscalationState {
        read: inbox.path("pm-escalation.json"),
        write: shadow.join("pm-escalation.json"),
    };
    let block = inject_block_at(&inbox, now(&s), &Recording::new(), &state).unwrap();
    let want = port_names(s["block"].as_str().unwrap());
    assert_eq!(block.as_deref(), Some(want.as_str()));
}

/// The escalation summary counts the MCP hold row and names it the oldest.
#[test]
fn escalation_counts_an_mcp_hold_row() {
    let s = scenario("mcp-hold-row");
    let (_tmp, dir) = scenario_inbox(&s);
    let sync = Recording::new();
    cli(&dir, now(&s), &sync, &["inject"]);
    assert_eq!(Value::Array(sync.calls.borrow().clone()), s["calls"]);
}

/// After one `inject`, `push-due` lists the MCP hold row unacked 60+ minutes.
#[test]
fn push_due_lists_an_mcp_hold_row() {
    let s = scenario("mcp-hold-row");
    let (_tmp, dir) = scenario_inbox(&s);
    cli(&dir, now(&s), &Recording::new(), &["inject"]);
    let out = cli(&dir, now(&s), &Recording::new(), &["push-due"]);
    assert_eq!(
        out.stdout.lines().collect::<Vec<_>>(),
        strings(&s["push_due"])
    );
}

/// Why: the 10-line cap is for PM lines; an MCP line hidden behind `+N more`
/// leaves an outside agent waiting unseen.
/// What: 12 unreplied MCP rows: all 12 lines show and no `+N more` follows.
/// Test: this test; red while the cap counts MCP lines.
#[test]
fn inject_shows_every_mcp_line_over_the_cap() {
    assert_inject_matches("mcp-over-cap");
}

/// 11 MCP rows and 2 PM rows: every MCP line, no PM line, `+2 more` for the PM rows.
#[test]
fn inject_counts_only_hidden_pm_lines_as_more() {
    assert_inject_matches("mcp-over-cap-mixed");
}
