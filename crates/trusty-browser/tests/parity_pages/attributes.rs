//! `page_read` and `page_find` with `attributes` through the broker (#12777).

use super::*;

const FOUND7: &str =
    r#"{"document":"d1","origin":"https://example.test","matches":[],"truncated":false}"#;

/// The worker command names `attributes` only when the agent asked for it, and
/// an entry's `class` and `id` reach the agent unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attributes_reach_the_worker_only_when_asked() {
    let dir = state_dir();
    let broker = Broker::start(options(dir.path(), Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(dir.path(), Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let entry =
        r#"[{"ref":"1.0","tag":"div","role":"generic","name":"","class":"card","id":"c1"}]"#;
    let ops = [
        (r#""op":"page_read""#, "elements", READ7),
        (r#""op":"page_find","role":"generic""#, "matches", FOUND7),
    ];
    for (op, list, result) in ops {
        let cases = [
            ("", false),
            (r#","attributes":false"#, false),
            (r#","attributes":true"#, true),
        ];
        for (extra, asked) in cases {
            let frame = format!(r#"{{{op},"lease":"{A_LEASE}"{extra}}}"#);
            send_json(&mut a, &frame).await;
            let result = result.replace("[]", entry);
            let cmd = answer(&mut worker, &result).await;
            let want = asked.then_some(Json::Bool(true));
            assert_eq!(cmd.get("attributes"), want.as_ref(), "{}", wire(&cmd));
            let reply = recv_json(&mut a).await;
            let got = reply.get(list).map(wire);
            assert_eq!(got.as_deref(), Some(entry), "{}", wire(&reply));
        }
    }
    broker.close().await;
}

/// An older extension refuses the key: the agent reads what to do, a refusal of
/// a plain read is unchanged, and the lease still reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attributes_on_an_older_extension_name_the_reload() {
    let dir = state_dir();
    let broker = Broker::start(options(dir.path(), Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(dir.path(), Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let next = trusty_browser::refusal::ATTRIBUTES_NEXT;
    for op in [
        r#""op":"page_read""#,
        r#""op":"page_find","role":"generic""#,
    ] {
        let frame = format!(r#"{{{op},"lease":"{A_LEASE}","attributes":true}}"#);
        send_json(&mut a, &frame).await;
        refuse_next(&mut worker, "InvalidRequest", "").await;
        assert_eq!(
            wire(&recv_json(&mut a).await),
            format!(r#"{{"ok":false,"error":"InvalidRequest","next":"{next}"}}"#)
        );
    }
    let plain = format!(r#"{{"op":"page_read","lease":"{A_LEASE}"}}"#);
    send_json(&mut a, &plain).await;
    refuse_next(&mut worker, "InvalidRequest", "").await;
    assert_eq!(
        wire(&recv_json(&mut a).await),
        r#"{"ok":false,"error":"InvalidRequest"}"#
    );
    send_json(&mut a, &plain).await;
    answer(&mut worker, READ7).await;
    let ok = recv_json(&mut a).await;
    assert_eq!(ok.get("ok"), Some(&Json::Bool(true)), "{}", wire(&ok));
    broker.close().await;
}
