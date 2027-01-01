//! The status request on the instance socket (#13064), in process.
//!
//! Why: AC1 — a running daemon reports its version and commit; the ask
//! protocols 1 to 5 stay as they were, and a daemon of an older build is
//! named, not mistaken for a broken one.
//! Test: this module IS the test surface.

use super::*;
use crate::build_info;

/// The old daemon's refusal of a protocol-6 request, as a 0.x build sends it.
const OLD_REFUSAL: &str = "{\"protocol\":4,\"daemon_pid\":4242,\"outcome\":\"error\",\
\"kind\":\"protocol_mismatch\",\"message\":\"the client speaks protocol 6, this daemon speaks 1 to 5\"}\n";

#[tokio::test]
async fn status_request_answers_version_and_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;

    // The raw wire: one line in, one line out.
    let reply = raw_ask(&socket, "{\"protocol\":6,\"op\":\"status\"}\n").await;
    assert_eq!(reply["version"], build_info::VERSION, "{reply}");
    assert_eq!(reply["commit"], build_info::GIT_HASH, "{reply}");
    assert_eq!(reply["commit_full"], build_info::GIT_HASH_FULL, "{reply}");
    assert_eq!(reply["commit_date"], build_info::GIT_COMMIT_DATE, "{reply}");
    assert_eq!(reply["dirty"], build_info::is_dirty(), "{reply}");
    assert_eq!(reply["instance"], home.id().as_str(), "{reply}");
    assert_eq!(reply["pid"], std::process::id(), "{reply}");

    // The client call reads the same report.
    let Some(DaemonStatus::Current(status)) = query_status(&socket).await.expect("status") else {
        panic!("a current daemon reports its build");
    };
    assert_eq!(status.version, build_info::VERSION);
    assert_eq!(status.commit_mark(), build_info::commit_mark());

    let summary = running.finish().await;
    assert_eq!((summary.answered, summary.failed), (0, 0), "{summary:?}");
    assert!(llm.requests().is_empty(), "no model call");
    assert!(
        TurnLog::for_home(&home).read().unwrap().is_empty(),
        "no turn logged"
    );
}

#[tokio::test]
async fn an_ask_at_protocol_6_and_a_status_op_below_it_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![text("still one to five")]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;

    let ask_at_6 = raw_ask(&socket, "{\"protocol\":6,\"question\":\"hi\"}\n").await;
    assert_eq!(ask_at_6["kind"], "protocol_mismatch", "{ask_at_6}");
    let status_at_5 = raw_ask(&socket, "{\"protocol\":5,\"op\":\"status\"}\n").await;
    assert_eq!(status_at_5["kind"], "bad_request", "{status_at_5}");
    // An ask at protocol 1 still answers.
    assert_eq!(
        ask_at(&socket, "Say it").await.expect("answer"),
        "still one to five"
    );

    running.finish().await;
    assert_eq!(llm.requests().len(), 1, "only the protocol-1 ask ran");
}

#[tokio::test]
async fn an_older_daemon_is_named_by_its_pid() {
    let dir = short_dir();
    let socket = dir.path().join("d").join("trusty-agents-old.sock");
    let listener = trusty_common::uds::bind_singleton_hardened(&socket)
        .await
        .expect("bind");
    let old = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let (read, mut write) = stream.into_split();
        let mut line = String::new();
        BufReader::new(read).read_line(&mut line).await.unwrap();
        write.write_all(OLD_REFUSAL.as_bytes()).await.unwrap();
        line
    });

    let status = query_status(&socket).await.expect("status");
    // The peer is this test process, so the kernel's pid wins over the reply's.
    assert_eq!(
        status,
        Some(DaemonStatus::Older {
            pid: std::process::id()
        })
    );
    let sent = tokio::time::timeout(Duration::from_secs(5), old)
        .await
        .expect("old daemon done")
        .expect("join");
    assert_eq!(sent, "{\"protocol\":6,\"op\":\"status\"}\n");

    // Without a kernel pid the reply's own pid names it; anything else is unreadable.
    assert_eq!(
        status::parse_status(OLD_REFUSAL, None).expect("older"),
        DaemonStatus::Older { pid: 4242 }
    );
    let err = status::parse_status("{\"protocol\":1}\n", None).unwrap_err();
    assert!(matches!(err, AskDaemonError::BadReply(_)), "{err}");
}

#[tokio::test]
async fn an_absent_socket_has_no_status() {
    let dir = short_dir();
    let socket = dir.path().join("trusty-agents-none.sock");
    assert_eq!(query_status(&socket).await.expect("no error"), None);
}

/// #14811: the status reply names `spoken_turn_v1`, the feature a client
/// reads before it sends a spoken turn.
#[tokio::test]
async fn status_reply_names_the_spoken_turn_feature() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;
    let reply = raw_ask(&socket, "{\"protocol\":6,\"op\":\"status\"}\n").await;
    assert_eq!(
        reply["features"],
        serde_json::json!(["spoken_turn_v1", "turn_input_v1"]),
        "{reply}"
    );
    let Some(DaemonStatus::Current(status)) = query_status(&socket).await.expect("status") else {
        panic!("a current daemon reports its build");
    };
    let names = [
        crate::ask::daemon::SPOKEN_TURN_FEATURE,
        crate::ask::daemon::TURN_INPUT_FEATURE,
    ];
    assert_eq!(status.features, names);
    // #14811: the names the apps read.
    assert_eq!(
        crate::ask::daemon::FEATURES,
        ["spoken_turn_v1", "turn_input_v1"]
    );
    running.finish().await;
}

/// #14811: a daemon from #13064 up to #14811 sends no `features`; its reply
/// still parses, as a current daemon with no feature.
#[test]
fn a_status_reply_without_features_parses_as_none() {
    let line = "{\"instance\":\"izzie\",\"version\":\"0.9.0\",\"commit\":\"abc1234\",\
\"commit_full\":\"abc1234abc1234abc1234abc1234abc1234abcde\",\
\"commit_date\":\"2026-12-22T06:00:00-05:00\",\"dirty\":false,\"pid\":77}\n";
    let DaemonStatus::Current(status) = status::parse_status(line, None).expect("current") else {
        panic!("a reply without features is still a current daemon's");
    };
    assert!(status.features.is_empty(), "{status:?}");
    assert_eq!(status.pid, 77);
}
