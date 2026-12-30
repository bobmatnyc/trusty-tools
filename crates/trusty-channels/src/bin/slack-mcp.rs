//! `slack-mcp` binary — stdio MCP server.
//!
//! Why: Claude Code (and other MCP hosts) launch this process per session and
//! talk to it over stdin/stdout JSON-RPC.
//! What: Initialises tracing (to stderr, keeping stdout clean for JSON-RPC
//! framing), builds an `AppState` with a shared `BaseClient`, then runs the
//! stdio loop until EOF. All 19 tools listed in
//! `trusty_channels::slack::tools::TOOL_NAMES` are live — send/read/list
//! (issue #2639), search + reactions (issue #2640), and the
//! claude.ai-connector-parity batch added by epic #3611 (issues
//! #3612-#3618) all make real Slack Web API calls through `BaseClient`. See
//! `crates/trusty-channels/docs/slack-mcp.md` for the full tool table and
//! required OAuth scopes. #8454: no route check, so this binary needs the
//! `unrouted-slack-mcp` feature. #12453: `serve --permalinks` adds a
//! `permalink` to every message `slack_read_channel`/`slack_read_thread`
//! return; without it the output is unchanged. #12800: `serve --read-details`
//! adds the fields a recurring check needs, and `serve --no-rate-limit-retry`
//! returns a rate limit at once. `--version` (or `-V`) prints
//! `slack-mcp <crate version>` and exits before any credential lookup.
//! Test: Manual via `claude mcp add` / direct stdin piping; the tool bodies
//! themselves are covered by `cargo test -p trusty-channels`
//! (`tests/tools_http.rs`).

// docs.rs builds a release's documentation once, from the uploaded tarball,
// so a broken intra-doc link is baked into that version forever and only a new
// release can correct it. Deny keeps this crate at zero rather than letting the
// ratchet in `scripts/check_rustdoc_links.sh` absorb a new one.
#![deny(rustdoc::broken_intra_doc_links)]

use std::sync::Arc;

use trusty_channels::slack::api::client::BaseClient;
use trusty_channels::slack::server::{run_stdio, AppState};

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    // #12453: the signed install checks `slack-mcp --version`; answer it before
    // `BaseClient::new` resolves the Slack tokens.
    if version_requested(std::env::args().skip(1)) {
        println!("slack-mcp {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    trusty_common::init_tracing(0);
    let on = |flag: &str| has_flag(std::env::args().skip(1), flag);
    let client = BaseClient::new()?
        // #12453: `--permalinks` adds a permalink to every read message.
        .with_permalinks(on("--permalinks"))
        // #12800: for a recurring check.
        .with_read_details(on("--read-details"))
        .with_no_rate_limit_retry(on("--no-rate-limit-retry"));
    let state = AppState {
        client: Arc::new(client),
    };
    run_stdio(state).await
}

/// Whether `flag` is among the arguments after the program name.
/// Test: `tests::serve_flags_are_parsed`.
fn has_flag(args: impl IntoIterator<Item = String>, flag: &str) -> bool {
    args.into_iter().any(|arg| arg == flag)
}

/// Whether the first argument after the program name is `--version` or `-V`.
/// Test: `tests::version_flag_is_parsed`.
fn version_requested(args: impl IntoIterator<Item = String>) -> bool {
    matches!(args.into_iter().next().as_deref(), Some("--version" | "-V"))
}

#[cfg(test)]
mod tests {
    use super::{has_flag, version_requested};

    #[test]
    fn version_flag_is_parsed() {
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        assert!(version_requested(args(&["--version"])));
        assert!(version_requested(args(&["-V"])));
        assert!(!version_requested(args(&["serve", "--version"])));
        assert!(!version_requested(args(&["serve"])));
        assert!(!version_requested(args(&[])));
    }

    #[test]
    fn serve_flags_are_parsed() {
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        let all = ["--permalinks", "--read-details", "--no-rate-limit-retry"];
        for flag in all {
            assert!(!has_flag(args(&["serve"]), flag));
            assert!(!has_flag(args(&[]), flag));
            // Each flag turns on itself and nothing else.
            for other in all {
                assert_eq!(has_flag(args(&["serve", flag]), other), other == flag);
            }
        }
    }
}
