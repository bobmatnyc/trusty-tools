//! The user's Cancel through the broker, with a scripted extension worker (#12983).

use super::*;

/// The `next` step the extension sends; the broker relays its text.
const NEXT: &str = "Ask the user before you call browser_select for it again";

struct Rig {
    dir: tempfile::TempDir,
    broker: Broker,
    /// The session that holds [`A_LEASE`] on tab 7.
    a: UnixStream,
    worker: UnixStream,
    clock: Arc<Settable>,
}

async fn rig() -> Rig {
    let dir = state_dir();
    let clock = Arc::new(Settable::default());
    clock.set(5000.0);
    let options = options(dir.path(), Arc::clone(&clock) as Arc<dyn Monotonic>);
    let broker = Broker::start(options).expect("start");
    let mut conns = replay(dir.path(), Some("select-reply")).await;
    Rig {
        a: conns.remove("a").expect("a"),
        worker: conns.remove("worker").expect("worker"),
        dir,
        broker,
        clock,
    }
}

impl Rig {
    /// The agent sends `op` with `fields` on its lease; the worker answers that the user cancelled.
    async fn cancelled(&mut self, op: &str, fields: &str) -> String {
        send_json(&mut self.a, &frame(op, fields)).await;
        let why = format!(r#","reason":"user_cancelled","site":"cancel","next":"{NEXT}""#);
        refuse_next(&mut self.worker, "OutcomeUnknown", &why).await;
        self.reply().await
    }

    async fn reply(&mut self) -> String {
        let next = tokio::time::timeout(Duration::from_secs(5), recv_json(&mut self.a)).await;
        wire(&next.expect("a reply"))
    }
}

fn frame(op: &str, fields: &str) -> String {
    format!(r#"{{"op":"{op}","lease":"{A_LEASE}"{fields}}}"#)
}

fn outcome() -> String {
    format!(
        r#"{{"ok":false,"error":"OutcomeUnknown","reason":"user_cancelled","site":"cancel","next":"{NEXT}"}}"#
    )
}

fn refused() -> String {
    format!(r#"{{"ok":false,"error":"UserCancelled","tab":7,"next":"{NEXT}"}}"#)
}

/// Every action, a navigation included: the retry answers from the journal,
/// the lease stays, and the next op on it reaches the worker, which refuses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_action_is_journaled_and_every_op_after_it_is_refused() {
    let mut rig = rig().await;
    let ops = [
        ("page_navigate", r#""url":"https://next.example.test/p""#),
        ("page_click", r#""ref":"1.0""#),
        ("page_type", r#""ref":"1.0","text":"x""#),
    ];
    for (n, (op, fields)) in ops.into_iter().enumerate() {
        let fields = format!(r#","request_id":"r{n}",{fields}"#);
        assert_eq!(rig.cancelled(op, &fields).await, outcome(), "{op}");
        // A second run would wait for the worker, which is not asked.
        send_json(&mut rig.a, &frame(op, &fields)).await;
        assert_eq!(rig.reply().await, outcome(), "{op} ran twice");
    }
    for (op, fields) in [("page_read", ""), ("page_reload", r#","request_id":"n1""#)] {
        send_json(&mut rig.a, &frame(op, fields)).await;
        let tail = format!(r#","tab":7,"next":"{NEXT}""#);
        refuse_next(&mut rig.worker, "UserCancelled", &tail).await;
        assert_eq!(rig.reply().await, refused(), "{op}");
    }
    let audit = fs::read_to_string(rig.dir.path().join("audit.jsonl")).expect("audit");
    assert!(audit.contains("UserCancelled"), "not audited");
    rig.broker.close().await;
}

/// A read, too, has an unknown outcome, so it does not read like a lost link.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_read_is_an_unknown_outcome() {
    let mut rig = rig().await;
    for op in ["page_read", "page_downloads"] {
        assert_eq!(rig.cancelled(op, "").await, outcome(), "{op}");
    }
    // Any other unfinished read is what it was.
    send_json(&mut rig.a, &frame("page_read", "")).await;
    let why = r#","reason":"timed_out","site":"read.bound","next":"other""#;
    refuse_next(&mut rig.worker, "OutcomeUnknown", why).await;
    assert_eq!(
        rig.reply().await,
        r#"{"ok":false,"error":"BrowserDisconnected","reason":"timed_out","site":"read.bound"}"#
    );
    rig.broker.close().await;
}

/// The extension runs a reset and a clear on a cancelled tab, since the broker
/// sends the same commands itself; the agent's own call is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agents_reset_and_clear_on_a_cancelled_tab_are_refused() {
    let mut rig = rig().await;
    let defaults = r#""javascript":true,"color_scheme":null,"width":0,"height":0"#;
    send_json(&mut rig.a, &frame("page_emulate", &format!(",{defaults}"))).await;
    let done = format!(r#"{{{defaults},"user_cancelled":"{NEXT}"}}"#);
    answer(&mut rig.worker, &done).await;
    assert_eq!(rig.reply().await, refused());
    send_json(
        &mut rig.a,
        &frame("page_headers", r#","origin":null,"headers":[]"#),
    )
    .await;
    let done = format!(r#"{{"active":0,"user_cancelled":"{NEXT}"}}"#);
    answer(&mut rig.worker, &done).await;
    let named = refused().replace('}', r#","reason":"user_cancelled"}"#);
    assert_eq!(rig.reply().await, named);
    // The link stands: the next select reaches the worker.
    send_json(&mut rig.a, r#"{"op":"select","tab":7}"#).await;
    let probe = recv_json(&mut rig.worker).await;
    assert_eq!(probe.get("op"), Some(&Json::from("page_tab")));
    rig.broker.close().await;
}

/// The broker's own reset of a cancelled, emulated tab counts as done, so the
/// next holder is not kept out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_brokers_own_reset_of_a_cancelled_tab_is_done() {
    let mut rig = rig().await;
    let reply = emulate(&mut rig.a, &mut rig.worker, A_LEASE).await;
    assert_eq!(reply.get("ok"), Some(&Json::Bool(true)), "{}", wire(&reply));
    send_json(&mut rig.a, &frame("release", "")).await;
    let done = format!(
        r#"{{"javascript":true,"color_scheme":null,"width":0,"height":0,"user_cancelled":"{NEXT}"}}"#
    );
    answer(&mut rig.worker, &done).await;
    assert_eq!(rig.reply().await, r#"{"ok":true}"#);
    send_json(&mut rig.a, r#"{"op":"select","tab":7}"#).await;
    let probe = recv_json(&mut rig.worker).await;
    assert_eq!(probe.get("op"), Some(&Json::from("page_tab")));
    rig.broker.close().await;
}

/// Whatever became of the lease since the Cancel, the worker's refusal of the
/// first select reaches the agent, no lease is given, and the next select is
/// sent again. The rule itself is the extension's, tested in `cancel.test.mjs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_is_told_at_the_first_select_whatever_became_of_the_lease() {
    let select = r#"{"op":"select","tab":7}"#;
    for lost in ["expired", "released", "another session", "kept"] {
        let mut rig = rig().await;
        let mut other = None;
        match lost {
            "expired" => rig.clock.set(5000.0 + 60.0),
            "kept" => {}
            _ => {
                send_json(&mut rig.a, &frame("release", "")).await;
                assert_eq!(rig.reply().await, r#"{"ok":true}"#);
            }
        }
        if lost != "kept" {
            // The broker ends the op itself, so the worker cannot name the user here.
            send_json(&mut rig.a, &frame("page_read", "")).await;
            assert_eq!(rig.reply().await, r#"{"ok":false,"error":"StaleLease"}"#);
        }
        if lost == "another session" {
            other = Some(attach(rig.dir.path()).await);
        }
        let agent = other.as_mut().unwrap_or(&mut rig.a);
        send_json(agent, select).await;
        let tail = format!(r#","tab":7,"next":"{NEXT}""#);
        refuse_next(&mut rig.worker, "UserCancelled", &tail).await;
        assert_eq!(wire(&recv_json(agent).await), refused(), "{lost}");
        send_json(agent, select).await;
        let probe = answer(&mut rig.worker, PROBED).await;
        assert_eq!(probe.get("op"), Some(&Json::from("page_tab")), "{lost}");
        let taken = recv_json(agent).await;
        assert_eq!(taken.get("ok"), Some(&Json::Bool(true)), "{}", wire(&taken));
        rig.broker.close().await;
    }
}
