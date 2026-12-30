//! `page_read`'s `text_omitted` counts through the broker (#14810).

use super::*;

const FOUND7: &str =
    r#"{"document":"d1","origin":"https://example.test","matches":[],"truncated":false}"#;
const COUNTS: &str = r#"[{"kind":"closed_shadow","count":2},{"kind":"hidden_frame","count":1}]"#;

/// An older extension's read passes without the field, a newer one's counts
/// reach the agent unchanged, and a bad count, an unknown key or the field in
/// a `page_find` is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn omitted_text_counts_reach_the_agent_and_other_keys_do_not() {
    let dir = state_dir();
    let broker = Broker::start(options(dir.path(), Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(dir.path(), Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    let mut worker = conns.remove("worker").expect("worker");
    let read = r#""op":"page_read","include_text":true"#;
    let find = r#""op":"page_find","role":"generic""#;
    let counted = format!(r#","text_omitted":{COUNTS}"#);
    let cases = [
        (read, READ7, String::new(), Some(None)),
        (read, READ7, counted.clone(), Some(Some(COUNTS))),
        (read, READ7, format!(r#"{counted},"extra":1"#), None),
        (read, READ7, r#","text_omitted":[]"#.to_string(), None),
        (find, FOUND7, counted, None),
    ];
    for (op, result, extra, want) in cases {
        let frame = format!(r#"{{{op},"lease":"{A_LEASE}"}}"#);
        send_json(&mut a, &frame).await;
        let body = result.strip_suffix('}').expect("object");
        answer(&mut worker, &format!("{body}{extra}}}")).await;
        let reply = recv_json(&mut a).await;
        let ok = reply.get("ok") == Some(&Json::Bool(true));
        assert_eq!(ok, want.is_some(), "{extra}: {}", wire(&reply));
        let got = reply.get("text_omitted").map(wire);
        assert_eq!(got.as_deref(), want.flatten(), "{}", wire(&reply));
        if !ok {
            let error = reply.get("error").and_then(Json::as_str);
            assert_eq!(error, Some("BrowserRefused"), "{}", wire(&reply));
        }
    }
    broker.close().await;
}
