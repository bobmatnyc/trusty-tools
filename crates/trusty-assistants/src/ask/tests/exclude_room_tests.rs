//! #14324: the ask's wrapped `memory_list` with the daemon's own exclusion of
//! the `prompts` room, over the real MCP stdio client.
//!
//! Why: that client refuses a reply line over 16 MiB, which the whole
//! `prompts` room reaches; and a fallback after such a line works only when
//! the connection is still usable.
//! What: [`crate::ask::memory_read::wrap`] over real [`McpBridgeTool`]s sharing
//! one [`StdioMcpClient`] whose server is a shell script. It answers each call
//! from a file and logs it, and its own start, so a respawn would show.
//! Test: this module IS the test surface.

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::Mutex;
use trusty_code::mcp::{McpBridgeTool, composed_name};
use trusty_code::tools::{ToolRegistry, ToolResult};
use trusty_common::stdio_mcp_client::{MAX_LINE_BYTES, McpTool, StdioMcpClient};

use crate::ask::memory_read::{MEMORY_SERVER, OwnPalace, READ_FAILED, wrap};

const PALACE: &str = "owner-profile";
const FACT: &str = "Prefers short replies";

/// The server: `$1` holds one result file per kind of call, and the log.
const SERVER: &str = r#"echo start >> "$1/log"
while read -r l; do
  id=$(printf '%s' "$l" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$l" in
    *'"method":"initialize"'*) f=initialize ;;
    *'"name":"palace_list"'*) f=palaces ;;
    *'"exclude_room":'*'"room":"prompts"'*|*'"room":"prompts"'*'"exclude_room":'*) f=probe ;;
    *'"exclude_room":'*) f=own ;;
    *'"room":"prompts"'*) f=lookup ;;
    *) f=list ;;
  esac
  echo "$f" >> "$1/log"
  printf '{"jsonrpc":"2.0","id":%s,"result":' "$id"
  cat "$1/$f"
  printf '}\n'
done"#;

fn write(dir: &Path, file: &str, result: &Value) {
    std::fs::write(dir.join(file), result.to_string()).expect("write a reply");
}

/// `page` as the daemon's `tools/call` result in `file`.
fn reply(dir: &Path, file: &str, page: &Value) {
    write(dir, file, &crate::uds_mock::tools_call_envelope(page));
}

/// A list page of `(id, text)` rows, echoing the exclusion when `echo`.
fn page(rows: &[(&str, &str)], echo: bool) -> Value {
    let drawers: Vec<Value> = rows
        .iter()
        .map(|(id, text)| json!({ "drawer_id": id, "content": text }))
        .collect();
    let mut out =
        json!({ "palace": PALACE, "drawers": drawers, "hide_retired": true, "truncated": false });
    if echo {
        out["exclude_room"] = json!("prompts");
    }
    out
}

/// One wrapped list over the replies in `dir`; the result and the server log
/// after the handshake.
async fn list(dir: &Path) -> (ToolResult, Vec<String>) {
    let init = json!({ "serverInfo": { "name": "mock", "version": "1" } });
    write(dir, "initialize", &init);
    reply(dir, "palaces", &json!({ "palaces": [PALACE] }));
    let at = dir.to_str().expect("utf-8 temp path");
    let mut client = StdioMcpClient::spawn("sh", &["-c", SERVER, "sh", at], "test-client")
        .await
        .expect("spawn the server");
    client.initialize().await.expect("initialize");
    let client = Arc::new(Mutex::new(client));
    let mut scratch = ToolRegistry::new();
    for name in ["memory_list", "palace_list"] {
        let tool = McpTool {
            name: name.into(),
            description: None,
            input_schema: json!({ "type": "object" }),
        };
        let bridge = McpBridgeTool::new(MEMORY_SERVER, &tool, Arc::clone(&client));
        scratch.register(Arc::new(bridge.expect("a bridge tool")));
    }
    let own = OwnPalace {
        name: PALACE.into(),
        reached: PALACE.into(),
    };
    let (_, wrapped) = wrap(
        &scratch,
        vec![composed_name(MEMORY_SERVER, "memory_list")],
        Ok(own),
    );
    let result = wrapped[0].execute(json!({})).await;
    let log = std::fs::read_to_string(dir.join("log")).expect("log");
    (result, log.lines().map(str::to_string).collect())
}

/// Why: #14324 — the room no longer fits one reply line, which failed every
/// list. The list with the exclusion is served, the room is never read, and
/// the echo field does not reach the model.
#[tokio::test]
async fn a_wrapped_list_never_reads_an_oversized_prompts_room() {
    let dir = tempfile::tempdir().expect("tempdir");
    let huge = "x".repeat(MAX_LINE_BYTES);
    reply(dir.path(), "probe", &page(&[], true));
    reply(dir.path(), "own", &page(&[("f-1", FACT)], true));
    reply(dir.path(), "lookup", &page(&[("p-1", &huge)], false));
    let (result, log) = list(dir.path()).await;
    assert!(!result.is_error(), "{}", result.content());
    let shown: Value = serde_json::from_str(result.content()).expect("json");
    assert_eq!(shown, page(&[("f-1", FACT)], false));
    assert_eq!(log, ["start", "initialize", "palaces", "probe", "own"]);
}

/// Why: #14324 — a really oversized reply line fails that call only. The
/// lookup and the list then run on the same connection: the server starts
/// once, and the page holds the own fact and no prompt.
#[tokio::test]
async fn an_oversized_reply_falls_back_on_the_same_connection() {
    let dir = tempfile::tempdir().expect("tempdir");
    let huge = "x".repeat(MAX_LINE_BYTES);
    reply(dir.path(), "probe", &page(&[], true));
    reply(dir.path(), "own", &page(&[("f-1", &huge)], true));
    reply(dir.path(), "lookup", &page(&[("p-1", "tm prompt")], false));
    let both = page(&[("p-1", "tm prompt"), ("f-1", FACT)], false);
    reply(dir.path(), "list", &both);
    let (result, log) = list(dir.path()).await;
    assert!(!result.is_error(), "{}", result.content());
    let shown: Value = serde_json::from_str(result.content()).expect("json");
    assert_eq!(shown, page(&[("f-1", FACT)], false));
    let calls = ["probe", "own", "lookup", "list"];
    assert_eq!(log[..3], ["start", "initialize", "palaces"]);
    assert_eq!(log[3..], calls);
}

/// Why: #14324 — an older server ignores the argument: its answer is the
/// lookup, so the list takes two calls as before; and when that answer is
/// oversized the model gets the plain read-failed lead.
#[tokio::test]
async fn a_server_without_the_echo_is_read_as_before() {
    let dir = tempfile::tempdir().expect("tempdir");
    reply(dir.path(), "probe", &page(&[("p-1", "tm prompt")], false));
    let both = page(&[("p-1", "tm prompt"), ("f-1", FACT)], false);
    reply(dir.path(), "list", &both);
    let (result, log) = list(dir.path()).await;
    let shown: Value = serde_json::from_str(result.content()).expect("json");
    assert_eq!(shown, page(&[("f-1", FACT)], false));
    assert_eq!(log[3..], ["probe", "list"]);

    let dir = tempfile::tempdir().expect("tempdir");
    let huge = "x".repeat(MAX_LINE_BYTES);
    reply(dir.path(), "probe", &page(&[("p-1", &huge)], false));
    let (result, log) = list(dir.path()).await;
    assert!(result.is_error());
    assert_eq!(result.content(), READ_FAILED);
    assert_eq!(log[3..], ["probe"]);
}
