//! A console read through the broker, with a scripted extension worker (#11213).

use super::*;

const CANARY: &str = "CANARY-11213";
const OP: &str = "page_console_read";

struct Rig {
    dir: tempfile::TempDir,
    broker: Broker,
    /// The session that holds [`A_LEASE`] on tab 7.
    a: UnixStream,
    worker: UnixStream,
}

async fn rig() -> Rig {
    let dir = state_dir();
    let broker = Broker::start(options(dir.path(), Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(dir.path(), Some("select-reply")).await;
    Rig {
        a: conns.remove("a").expect("a"),
        worker: conns.remove("worker").expect("worker"),
        dir,
        broker,
    }
}

impl Rig {
    async fn ask(&mut self, fields: &str) {
        let frame = format!(r#"{{"op":"{OP}","lease":"{A_LEASE}"{fields}}}"#);
        send_json(&mut self.a, &frame).await;
    }

    fn audit(&self) -> String {
        fs::read_to_string(self.dir.path().join("audit.jsonl")).expect("audit")
    }
}

/// A worker result of `document` with one console message.
fn result(document: &Json, text: &str) -> String {
    let (document, text) = (wire(document), wire(&Json::from(text)));
    format!(
        r#"{{"document":{document},"reloaded":false,"stopped":"window","frames_attached":true,"workers_attached":false,"counts":{{"script_errors":0,"console":1,"failed_requests":0}},"texts_cut":0,"frame_origins":["https://b.test:8443"],"not_read":{{"frames":0,"workers":0,"contexts":0}},"script_errors":[],"failed_requests":[],"console":[{{"level":"log","text":{text},"source":null,"stack":[],"before_call":true}}]}}"#
    )
}

async fn reply_to(worker: &mut UnixStream, cmd: &Json, result: &str) {
    let get = |k| wire(cmd.get(k).expect("field"));
    let reply = format!(
        r#"{{"id":{},"ok":true,"email":{},"result":{result},"tab":{}}}"#,
        get("id"),
        get("email"),
        get("tab")
    );
    send_json(worker, &reply).await;
}

/// Controls 1, 2 and 18: page text comes back under one key, cleaned again, and never enters the audit log.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_console_read_relays_the_bounds_and_wraps_the_page_text() {
    let mut rig = rig().await;
    rig.ask(r#","window_ms":250"#).await;
    let cmd = recv_json(&mut rig.worker).await;
    for (key, want) in [
        ("op", Json::from(OP)),
        ("tab", Json::Int(7)),
        ("window_ms", Json::Int(250)),
        ("max_entries", Json::Int(100)),
        ("reload", Json::Bool(false)),
    ] {
        assert_eq!(cmd.get(key), Some(&want), "{key}");
    }
    let Json::Object(pairs) = &cmd else {
        panic!("object")
    };
    assert_eq!(
        pairs.len(),
        9,
        "id, op, email, grant, tab, document, two bounds and reload"
    );
    let page = format!("say {CANARY} password=hunter2-{CANARY}");
    let document = cmd.get("document").expect("document");
    reply_to(&mut rig.worker, &cmd, &result(document, &page)).await;
    let got = recv_json(&mut rig.a).await;
    assert_eq!(got.get("ok"), Some(&Json::Bool(true)), "{got:?}");
    assert_eq!(
        got.get("frame_messages_may_be_missing"),
        Some(&Json::Bool(true))
    );
    let shown = wire(got.get("untrusted_page_output").expect("page"));
    assert!(
        shown.contains(&format!("say {CANARY}")) && !shown.contains("hunter2"),
        "{shown}"
    );
    assert_eq!(
        wire(&got).matches(CANARY).count(),
        shown.matches(CANARY).count()
    );
    let line = last_audit(rig.dir.path());
    assert_eq!(line.get("op"), Some(&Json::from(OP)));
    assert_eq!(line.get("outcome"), Some(&Json::from("ok")));
    assert_eq!(
        line.get("frames"),
        Some(&Json::Array(vec![Json::from("b.test")]))
    );
    assert!(!rig.audit().contains(CANARY));
    rig.broker.close().await;
}

/// Controls 17 and 18: a setting that is not listed reaches no worker, and a refusal repeats no text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_console_read_repeats_no_text_and_keeps_the_lease() {
    let mut rig = rig().await;
    for fields in [
        r#","reload":1"#,
        r#","reload":"CANARY-11213""#,
        r#","expression":"CANARY-11213""#,
        r#","window_ms":30001"#,
    ] {
        rig.ask(fields).await;
        let got = recv_json(&mut rig.a).await;
        assert_eq!(
            got.get("error"),
            Some(&Json::from("InvalidRequest")),
            "{fields}"
        );
    }
    let cases = [
        (
            "DebuggerBusy",
            format!(r#","tab":7,"holder":"unknown","cause":"{CANARY}""#),
            "DebuggerBusy",
        ),
        (
            "BrowserTooOld",
            format!(r#","tab":7,"next":"{CANARY}""#),
            "BrowserTooOld",
        ),
        (
            "BrowserDisconnected",
            format!(
                r#","reason":"debugger_detached","site":"console.detach","exception":"{CANARY}""#
            ),
            "BrowserDisconnected",
        ),
    ];
    for (error, fields, want) in cases {
        rig.ask("").await;
        // The worker is asked, so the last refusal kept the lease.
        refuse_next(&mut rig.worker, error, &fields).await;
        let got = recv_json(&mut rig.a).await;
        assert_eq!(got.get("error"), Some(&Json::from(want)));
        assert!(!wire(&got).contains(CANARY), "{got:?}");
        assert_eq!(
            last_audit(rig.dir.path()).get("outcome"),
            Some(&Json::from(want))
        );
        if want == "BrowserDisconnected" {
            assert_eq!(got.get("reason"), Some(&Json::from("debugger_detached")));
        }
    }
    assert!(!rig.audit().contains(CANARY));
    rig.broker.close().await;
}

/// Controls 14 and 18: a reload is passed on, its refusal keeps the lease and names our own cause only, and the
/// audit log says whether one was asked for, on each outcome.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_audit_line_says_whether_a_reload_was_asked_for() {
    let mut rig = rig().await;
    let audited = |rig: &Rig, outcome: &str, reload: bool| {
        let line = last_audit(rig.dir.path());
        assert_eq!(line.get("outcome"), Some(&Json::from(outcome)));
        assert_eq!(line.get("reload"), Some(&Json::Bool(reload)), "{line:?}");
    };
    for (cause, shown) in [("form_result", true), (CANARY, false)] {
        rig.ask(r#","reload":true"#).await;
        let cmd = recv_json(&mut rig.worker).await;
        assert_eq!(cmd.get("reload"), Some(&Json::Bool(true)));
        let id = wire(cmd.get("id").expect("id"));
        let refusal = format!(
            r#"{{"id":{id},"ok":false,"error":"ReloadRefused","tab":7,"cause":"{cause}","next":"Read with reload=false"}}"#
        );
        send_json(&mut rig.worker, &refusal).await;
        let got = recv_json(&mut rig.a).await;
        assert_eq!(got.get("error"), Some(&Json::from("ReloadRefused")));
        assert_eq!(
            got.get("cause"),
            shown.then(|| Json::from(cause)).as_ref(),
            "{got:?}"
        );
        audited(&rig, "ReloadRefused", true);
    }
    rig.ask(r#","reload":true"#).await;
    let cmd = recv_json(&mut rig.worker).await;
    let done = result(&Json::from("doc-reloaded"), CANARY)
        .replace(r#""reloaded":false"#, r#""reloaded":true"#);
    reply_to(&mut rig.worker, &cmd, &done).await;
    let got = recv_json(&mut rig.a).await;
    assert_eq!(got.get("reloaded"), Some(&Json::Bool(true)), "{got:?}");
    assert_eq!(got.get("document"), Some(&Json::from("doc-reloaded")));
    audited(&rig, "ok", true);
    rig.ask("").await;
    let cmd = recv_json(&mut rig.worker).await;
    let document = cmd.get("document").expect("document");
    reply_to(&mut rig.worker, &cmd, &result(document, "x")).await;
    recv_json(&mut rig.a).await;
    audited(&rig, "ok", false);
    assert!(!rig.audit().contains(CANARY));
    rig.broker.close().await;
}

/// Control 16: an agent that closes its connection ends the read, and the broker still takes the worker's answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_leaves_stops_its_console_read() {
    let mut rig = rig().await;
    rig.ask(r#","window_ms":30000"#).await;
    let read = recv_json(&mut rig.worker).await;
    let quiet = tokio::time::timeout(Duration::from_millis(400), recv_json(&mut rig.worker)).await;
    assert!(quiet.is_err(), "a stop while the agent waits: {quiet:?}");
    drop(rig.a);
    let stop = tokio::time::timeout(Duration::from_secs(2), recv_json(&mut rig.worker)).await;
    let stop = stop.expect("a stop within 2 s");
    assert_eq!(stop.get("op"), Some(&Json::from("page_console_stop")));
    assert_eq!(
        (stop.get("tab"), stop.get("grant")),
        (read.get("tab"), read.get("grant"))
    );
    reply_to(&mut rig.worker, &stop, r#"{"stopped":1}"#).await;
    let id = wire(read.get("id").expect("id"));
    let ended = format!(
        r#"{{"id":{id},"ok":false,"error":"BrowserDisconnected","reason":"read_cancelled","site":"console.cancel"}}"#
    );
    send_json(&mut rig.worker, &ended).await;
    // The read ended in its own order: its outcome is recorded though nobody hears it.
    let recorded = |text: String| {
        let line = |l: &str| Json::parse(l.as_bytes()).expect("json");
        let ended = Json::from("BrowserDisconnected");
        text.lines()
            .map(line)
            .any(|l| l.get("op") == Some(&Json::from(OP)) && l.get("outcome") == Some(&ended))
    };
    let audit = rig.dir.path().join("audit.jsonl");
    let mut seen = false;
    for _ in 0..100 {
        seen = recorded(fs::read_to_string(&audit).expect("audit"));
        if seen {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(seen, "the read's end was not recorded");
    rig.broker.close().await;
}

/// Control 15: a second agent does not hold the lease, so its read reaches no worker and attaches nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_agent_cannot_read_the_console_of_a_leased_tab() {
    let dir = state_dir();
    let broker = Broker::start(options(dir.path(), Arc::new(At(5000.0)))).expect("start");
    let mut conns = replay(dir.path(), Some("attach-b-ack")).await;
    let mut b = conns.remove("b").expect("b");
    let mut worker = conns.remove("worker").expect("worker");
    let frame = format!(r#"{{"op":"{OP}","lease":"{A_EARLY_LEASE}"}}"#);
    send_json(&mut b, &frame).await;
    let got = recv_json(&mut b).await;
    assert_eq!(got.get("error"), Some(&Json::from("StaleLease")));
    let quiet = tokio::time::timeout(Duration::from_millis(300), recv_json(&mut worker)).await;
    assert!(quiet.is_err(), "the worker was asked: {quiet:?}");
    broker.close().await;
}
