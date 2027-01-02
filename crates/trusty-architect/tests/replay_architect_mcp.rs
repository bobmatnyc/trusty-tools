//! #12300 W4c AC1: the recorded `architect-mcp.py` sessions replay with zero
//! diffs (stdout, stderr, exit code, written files, stand-in calls) against
//! the port.
//!
//! Recorded from the frozen script (Architect freeze `0fbbc81eed`) through
//! `fixtures/replay/architect_mcp/driver.py`; `reply-second`, `reply-force`
//! and `reply-identical` from `ed5ef9b910`, where a second reply became a
//! follow-up (#13503). `list-all`, `list-unread` and `show-queue-fallback`
//! carry `?` for the bad ts, as `architect-mcp.py` at `68c0cfcddf` prints it
//! (#13300). The `writes` of `serve-get-reply` were added by hand: the port
//! records each read reply in `codex-acks.jsonl` (#14516). `--done`,
//! `--task`, `--pointer` and `--send-held` in `help-reply` and `bad-arg-reply-text-missing`,
//! `ack`, who gets a reply, what an event is and the three owner tools in `serve-handshake`, and
//! the port's own commands in `help` and five `bad-arg-*`, and `help-forward` (#14516), were added by hand too,
//! as was the `codex wake:` line of `reply-ok-plain`.
//! `examples/replay_port.rs architect_mcp` mirrors the driver. `serve-*` are
//! JSON-RPC sessions on stdin; `serve-malformed` is the malformed-request
//! recording. Every inbox is the synthetic one `seeds.py` builds.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use trusty_architect::replay::{Target, load, replay};

mod replay_support;

const DIR: &str = "tests/fixtures/replay/architect_mcp";

/// Every recording, sorted; a new one must be added here on purpose.
const RECORDINGS: [&str; 54] = [
    "ack-bad-id.json",
    "ack-ok.json",
    "ack-unknown.json",
    "bad-arg-ack-extra.json",
    "bad-arg-ack-ids-missing.json",
    "bad-arg-ack-missing.json",
    "bad-arg-ack-note-missing.json",
    "bad-arg-choice.json",
    "bad-arg-kind-value.json",
    "bad-arg-none.json",
    "bad-arg-older-than.json",
    "bad-arg-reply-text-missing.json",
    "bad-arg-serve-extra.json",
    "bad-arg-unknown-option.json",
    "help-ack.json",
    "help-forward.json",
    "help-list.json",
    "help-reply.json",
    "help-serve.json",
    "help-show.json",
    "help.json",
    "list-all.json",
    "list-empty.json",
    "list-kind-decision.json",
    "list-kind-question.json",
    "list-older-than-float.json",
    "list-older-than.json",
    "list-unread.json",
    "reply-bad-id.json",
    "reply-force.json",
    "reply-identical.json",
    "reply-ok-pane-pointer.json",
    "reply-ok-plain.json",
    "reply-pm-message.json",
    "reply-second.json",
    "reply-short.json",
    "reply-unknown.json",
    "serve-empty-stdin.json",
    "serve-get-reply-no-file.json",
    "serve-get-reply-wait.json",
    "serve-get-reply.json",
    "serve-handshake.json",
    "serve-malformed.json",
    "serve-send-body-store-fails.json",
    "serve-send-existing-queue.json",
    "serve-send-inbox-is-a-file.json",
    "serve-send.json",
    "serve-status-missing.json",
    "serve-status-ok.json",
    "serve-status-truncated.json",
    "show-body-store.json",
    "show-no-inbox.json",
    "show-queue-fallback.json",
    "show-unknown.json",
];

#[test]
fn architect_mcp_recordings_replay_clean_against_the_port() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(DIR);
    let target = Target {
        program: replay_support::build_example("replay_port"),
        prefix: vec!["architect_mcp".to_owned()],
    };
    let parent = BTreeMap::from([("PATH".to_owned(), std::env::var("PATH").unwrap_or_default())]);
    let (mut names, mut failed) = (Vec::new(), Vec::new());
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let rec = load(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let found = replay(&rec, &target, &parent, Duration::from_secs(60)).unwrap();
        if !found.is_empty() {
            failed.push(format!("{}: {found:?}", path.display()));
        }
        names.push(path.file_name().unwrap().to_string_lossy().into_owned());
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
    names.sort();
    assert_eq!(names, RECORDINGS);
}

/// The malformed-request session holds what AC1 names: undecodable JSON,
/// a non-object, a wrong `jsonrpc`, a non-string method, an unknown method,
/// and a notification that gets no answer.
#[test]
fn the_malformed_recording_covers_each_malformed_shape() {
    let rec = load(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(DIR)
            .join("serve-malformed.json"),
    )
    .unwrap();
    for needle in [
        "\"code\": -32700, \"message\": \"parse error\"",
        "\"id\": null, \"error\": {\"code\": -32600, \"message\": \"invalid request\"}",
        "\"id\": 3, \"error\": {\"code\": -32600",
        "\"id\": 4, \"error\": {\"code\": -32600",
        "\"code\": -32601, \"message\": \"method not found: nope\"",
        "\"message\": \"unknown tool: zap\"",
        "\"message\": \"arguments must be an object\"",
    ] {
        assert!(rec.stdout.contains(needle), "missing {needle}");
    }
    assert_eq!(rec.exit, 0);
    assert_eq!(rec.stderr, "");
    let answered = rec.stdout.lines().count();
    let asked = rec.stdin.lines().filter(|l| !l.trim().is_empty()).count();
    assert_eq!(asked - answered, 1, "only the notification goes unanswered");
}

/// #13503: the shipped `trusty-architect-mcp` wiring (`cli::run_process`)
/// replays the same 53 recordings: checkout from `ARCHITECT_PROJECT_DIR`,
/// status commands from `DATG_CMD` / `DASHBOARD_DB_CMD` (answered by the
/// recorded fakes) and the default verifier. The replay entry
/// `examples/replay_mcp_process.rs` freezes the clock at the recorded instant
/// and uses the recorder's counter nonce, so every byte is compared and
/// nothing is masked.
#[test]
fn architect_mcp_recordings_replay_clean_against_the_shipped_wiring() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(DIR);
    let target = Target {
        program: replay_support::build_example("replay_mcp_process"),
        prefix: Vec::new(),
    };
    let parent = BTreeMap::from([("PATH".to_owned(), std::env::var("PATH").unwrap_or_default())]);
    let mut failed = Vec::new();
    for name in RECORDINGS {
        let mut rec = load(&dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        for (k, v) in [
            ("ARCHITECT_PROJECT_DIR", "{ROOT}"),
            ("DATG_CMD", "datg"),
            ("DASHBOARD_DB_CMD", "dashboard-db"),
        ] {
            rec.env.insert(k.to_owned(), v.to_owned());
        }
        let found = replay(&rec, &target, &parent, Duration::from_secs(60)).unwrap();
        if !found.is_empty() {
            failed.push(format!("{name}: {found:?}"));
        }
    }
    assert!(
        failed.is_empty(),
        "{} of 53 differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}
