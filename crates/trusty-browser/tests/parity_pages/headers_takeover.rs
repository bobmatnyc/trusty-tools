//! A tab with request headers changes its session (#14102). The rig, the
//! secrets server and the scripted worker are those of `headers.rs`.

use super::*;

/// A second origin, beside [`SITE`].
const OTHER: &str = "https://www.example.com";
const SELECT: &str = r#"{"op":"select","tab":7}"#;
const TABS: &str = r#"{"op":"tabs"}"#;
/// What the second session hears when the clear was not confirmed.
const REFUSED: &str = r#"{"ok":false,"error":"HeadersFailed","tab":7,"reason":"other_session_headers_not_cleared","retryable":true}"#;

/// Past the end of every lease taken so far.
fn expire(rig: &Rig, hours: u32) {
    rig.clock.set(5000.0 + 3600.0 * f64::from(hours));
}

/// Put one header for `origin` in force on the tab `lease` is for.
async fn put(
    secrets: &Secrets,
    agent: &mut UnixStream,
    worker: &mut UnixStream,
    lease: &str,
    origin: &str,
) {
    secrets.gate.list("OPEN_KEY", origin);
    let grant = secrets.grant("OPEN_KEY", origin).await;
    let frame = set_frame("secret://OPEN_KEY", &grant)
        .replace(A_LEASE, lease)
        .replace(SITE, origin);
    send_json(agent, &frame).await;
    let cmd = answer(worker, r#"{"active":1}"#).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_headers")));
    let reply = recv_json(agent).await;
    assert_eq!(reply.get("ok"), Some(&Json::Bool(true)), "{}", wire(&reply));
}

/// Release `lease` on `agent`.
async fn release(agent: &mut UnixStream, lease: &str) {
    let frame = format!(r#"{{"op":"release","lease":"{lease}"}}"#);
    send_json(agent, &frame).await;
    assert_eq!(wire(&recv_json(agent).await), r#"{"ok":true}"#);
}

/// `agent` takes `tab`: the clear reaches the worker before the probe does.
async fn take(agent: &mut UnixStream, worker: &mut UnixStream, tab: i64) -> Json {
    send_json(agent, &format!(r#"{{"op":"select","tab":{tab}}}"#)).await;
    expect_clear(worker, tab).await;
    probe(agent, worker).await
}

/// Answer the probe; returns the reply to the `select`.
async fn probe(agent: &mut UnixStream, worker: &mut UnixStream) -> Json {
    let cmd = answer(worker, PROBED).await;
    assert_eq!(cmd.get("op"), Some(&Json::from("page_tab")));
    let reply = recv_json(agent).await;
    assert_eq!(reply.get("ok"), Some(&Json::Bool(true)), "{}", wire(&reply));
    reply
}

/// The clear `cmd`, received before, is done.
async fn cleared(worker: &mut UnixStream, cmd: &Json) {
    let (id, email) = (s(cmd, "id"), s(cmd, "email"));
    let reply =
        format!(r#"{{"id":"{id}","ok":true,"email":"{email}","result":{{"active":0}},"tab":7}}"#);
    send_json(worker, &reply).await;
}

/// The next command, which must be a clear; it is not answered.
async fn clear_cmd(worker: &mut UnixStream) -> Json {
    let cmd = recv_json(worker).await;
    let text = wire(&cmd);
    assert_eq!(cmd.get("op"), Some(&Json::from("page_headers")), "{text}");
    assert_eq!(cmd.get("origin"), Some(&Json::Null), "{text}");
    cmd
}

/// The reply to a `tabs` call of `agent` in a browser without tabs.
async fn tabs(agent: &mut UnixStream, worker: &mut UnixStream) -> String {
    send_json(agent, TABS).await;
    answer(worker, r#"{"tabs":[]}"#).await;
    wire(&recv_json(agent).await)
}

/// [`tabs`] with a notice of each `(tab, origin)`.
fn tabs_told(rows: &[(i64, &str)]) -> String {
    let rows: Vec<String> = rows
        .iter()
        .map(|(tab, origin)| format!(r#"{{"tab":{tab},"origin":"{origin}"}}"#))
        .collect();
    let rows = rows.join(",");
    format!(r#"{{"ok":true,"tabs":[],"headers_cleared":[{rows}]}}"#)
}

const TABS_PLAIN: &str = r#"{"ok":true,"tabs":[]}"#;

/// The first session hears of it once, on an op that names no tab; nothing
/// secret is in any reply or in the audit log.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tab_taken_after_a_release_loses_the_headers_first() {
    let mut rig = rig().await;
    let mut b = attach(rig.dir.path()).await;
    rig.set().await;
    release(&mut rig.a, A_LEASE).await;
    let taken = take(&mut b, &mut rig.worker, 7).await;
    assert_eq!(taken.get("headers_cleared"), None, "{}", wire(&taken));
    assert_eq!(tabs(&mut b, &mut rig.worker).await, TABS_PLAIN);
    let told = tabs(&mut rig.a, &mut rig.worker).await;
    assert_eq!(told, tabs_told(&[(7, SITE)]));
    assert_eq!(tabs(&mut rig.a, &mut rig.worker).await, TABS_PLAIN);
    let audit = rig.audit();
    for text in ["headers_cleared", CANARY, "secret://", "OPEN_KEY"] {
        assert!(!audit.contains(text), "{text} in the audit log");
    }
    rig.broker.close().await;
}

/// An idle lease that expired, and a notice on a call that is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tab_taken_after_an_expiry_is_told_on_a_refused_call() {
    let mut rig = rig().await;
    let mut b = attach(rig.dir.path()).await;
    rig.set().await;
    expire(&rig, 1);
    take(&mut b, &mut rig.worker, 7).await;
    let read = format!(r#"{{"op":"page_read","lease":"{A_LEASE}"}}"#);
    send_json(&mut rig.a, &read).await;
    let want = format!(
        r#"{{"ok":false,"error":"StaleLease","headers_cleared":[{{"tab":7,"origin":"{SITE}"}}]}}"#
    );
    assert_eq!(wire(&recv_json(&mut rig.a).await), want);
    send_json(&mut rig.a, &read).await;
    assert_eq!(
        wire(&recv_json(&mut rig.a).await),
        r#"{"ok":false,"error":"StaleLease"}"#
    );
    rig.broker.close().await;
}

/// One reply names every tab that was cleared since the last one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_cleared_tabs_are_both_told() {
    let mut rig = rig().await;
    let mut b = attach(rig.dir.path()).await;
    rig.set().await;
    let lease = select(&mut rig.a, &mut rig.worker, 8).await;
    let lease = s(&lease, "lease");
    put(&rig.secrets, &mut rig.a, &mut rig.worker, lease, OTHER).await;
    expire(&rig, 1);
    take(&mut b, &mut rig.worker, 7).await;
    take(&mut b, &mut rig.worker, 8).await;
    let told = tabs(&mut rig.a, &mut rig.worker).await;
    assert_eq!(told, tabs_told(&[(7, SITE), (8, OTHER)]));
    assert_eq!(tabs(&mut rig.a, &mut rig.worker).await, TABS_PLAIN);
    rig.broker.close().await;
}

/// Refused, unanswered or cut off: no probe, no lease, one fixed answer. The
/// connection ends, so the next worker has no headers and the retry succeeds;
/// the setting session is told that the clear was not confirmed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_takeover_whose_clear_is_not_confirmed_is_refused() {
    for how in ["refused", "unanswered", "lost"] {
        let mut rig = rig().await;
        let mut b = attach(rig.dir.path()).await;
        rig.set().await;
        release(&mut rig.a, A_LEASE).await;
        send_json(&mut b, SELECT).await;
        let cmd = clear_cmd(&mut rig.worker).await;
        let mut worker = Some(rig.worker);
        match how {
            "refused" => {
                let worker = worker.as_mut().expect("worker");
                refuse_next_cmd(worker, &cmd, "HeadersFailed").await;
            }
            "lost" => worker = None,
            // The broker waits 8 s for an answer.
            _ => {}
        }
        assert_eq!(wire(&recv_json(&mut b).await), REFUSED, "{how}");
        let audit = fs::read_to_string(rig.dir.path().join("audit.jsonl")).expect("audit");
        assert!(audit.contains(r#""outcome":"HeadersFailed""#), "{how}");
        for text in [CANARY, "secret://", "OPEN_KEY"] {
            assert!(!audit.contains(text), "{how}: {text} in the audit log");
        }
        assert!(rig.broker.core().lock().claims.is_empty(), "{how}: a lease");
        if let Some(mut worker) = worker {
            let mut rest = Vec::new();
            let read = worker.read_to_end(&mut rest);
            let read = tokio::time::timeout(Duration::from_secs(5), read).await;
            assert!(matches!(read, Ok(Ok(0))), "{how}: {read:?}");
        }
        let mut worker = worker_back(rig.dir.path()).await;
        select(&mut b, &mut worker, 7).await;
        let read = format!(r#"{{"op":"page_read","lease":"{A_LEASE}"}}"#);
        let row = format!(r#"{{"tab":7,"origin":"{SITE}","confirmed":false}}"#);
        send_json(&mut rig.a, &read).await;
        assert_eq!(
            wire(&recv_json(&mut rig.a).await),
            format!(r#"{{"ok":false,"error":"StaleLease","headers_cleared":[{row}]}}"#)
        );
        send_json(&mut rig.a, &read).await;
        assert_eq!(
            wire(&recv_json(&mut rig.a).await),
            r#"{"ok":false,"error":"StaleLease"}"#
        );
        rig.broker.close().await;
    }
}

/// #14102 N1: after an unanswered set and clear the extension refuses the tab,
/// also over the next connection. Whoever asks gets its answer and no lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tab_the_extension_holds_back_goes_to_no_session() {
    const WHY: &str = r#""cause":"not confirmed as removed","next":"Retry browser_select""#;
    let mut rig = rig().await;
    let mut b = attach(rig.dir.path()).await;
    let grant = rig.secrets.grant("OPEN_KEY", SITE).await;
    send_json(&mut rig.a, &set_frame("secret://OPEN_KEY", &grant)).await;
    refuse_next(&mut rig.worker, "HeadersFailed", "").await;
    refuse_next(&mut rig.worker, "HeadersFailed", "").await; // The clear.
    let reply = recv_json(&mut rig.a).await;
    assert_eq!(reply.get("error"), Some(&Json::from("HeadersFailed")));
    let mut rest = Vec::new();
    let read = rig.worker.read_to_end(&mut rest);
    let read = tokio::time::timeout(Duration::from_secs(5), read).await;
    assert!(matches!(read, Ok(Ok(0))), "the connection stayed: {read:?}");
    let mut worker = worker_back(rig.dir.path()).await;
    let want = format!(r#"{{"ok":false,"error":"HeadersFailed","tab":7,{WHY}}}"#);
    for agent in [&mut b, &mut rig.a] {
        send_json(agent, SELECT).await;
        let cmd = recv_json(&mut worker).await;
        assert_eq!(cmd.get("op"), Some(&Json::from("page_tab")));
        let id = s(&cmd, "id");
        let refusal =
            format!(r#"{{"id":"{id}","ok":false,"error":"HeadersFailed","tab":7,{WHY}}}"#);
        send_json(&mut worker, &refusal).await;
        assert_eq!(wire(&recv_json(agent).await), want);
        assert!(rig.broker.core().lock().claims.is_empty(), "a lease");
    }
    // Once the extension lets it go, a session gets it.
    select(&mut b, &mut worker, 7).await;
    rig.broker.close().await;
}

/// The setting session keeps its headers over a release and an expiry; they
/// are still on the record afterwards, so its end clears them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_same_session_takes_its_tab_back_with_its_headers() {
    let mut rig = rig().await;
    let _b = attach(rig.dir.path()).await;
    rig.set().await;
    release(&mut rig.a, A_LEASE).await;
    // `select` requires the probe as the first command.
    select(&mut rig.a, &mut rig.worker, 7).await;
    expire(&rig, 1);
    let back = select(&mut rig.a, &mut rig.worker, 7).await;
    assert_eq!(back.get("headers_cleared"), None, "{}", wire(&back));
    drop(rig.a);
    expect_clear(&mut rig.worker, 7).await;
    rig.broker.close().await;
}

/// The worker hears one clear and one probe, whoever wins.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_sessions_that_take_a_tab_at_once_get_one_winner() {
    let mut rig = rig().await;
    let mut b = attach(rig.dir.path()).await;
    let mut c = attach(rig.dir.path()).await;
    rig.set().await;
    release(&mut rig.a, A_LEASE).await;
    tokio::join!(send_json(&mut b, SELECT), send_json(&mut c, SELECT));
    let cmd = clear_cmd(&mut rig.worker).await;
    // Both have asked before the winner's clear is done.
    tokio::time::sleep(Duration::from_millis(300)).await;
    cleared(&mut rig.worker, &cmd).await;
    let probe = answer(&mut rig.worker, PROBED).await;
    assert_eq!(probe.get("op"), Some(&Json::from("page_tab")));
    let (b_reply, c_reply) = tokio::join!(recv_json(&mut b), recv_json(&mut c));
    let (won, lost) = if b_reply.get("ok") == Some(&Json::Bool(true)) {
        (b_reply, c_reply)
    } else {
        (c_reply, b_reply)
    };
    assert_eq!(won.get("ok"), Some(&Json::Bool(true)), "{}", wire(&won));
    assert_eq!(lost.get("error"), Some(&Json::from("TabClaimed")));
    worker_quiet(&mut rig.worker, "a second takeover ran").await;
    rig.broker.close().await;
}

/// The clear can outlast a lease; nobody else gets the tab meanwhile, and the
/// setting session, refused here, is told only once the clear is confirmed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_takeover_holds_its_tab_while_the_clear_runs() {
    let mut rig = rig().await;
    let mut b = attach(rig.dir.path()).await;
    rig.set().await;
    expire(&rig, 1);
    send_json(&mut b, SELECT).await;
    let cmd = clear_cmd(&mut rig.worker).await;
    expire(&rig, 2);
    send_json(&mut rig.a, SELECT).await;
    let reply = recv_json(&mut rig.a).await;
    let text = wire(&reply);
    assert_eq!(
        reply.get("error"),
        Some(&Json::from("TabClaimed")),
        "{text}"
    );
    assert_eq!(reply.get("headers_cleared"), None, "{text}");
    cleared(&mut rig.worker, &cmd).await;
    probe(&mut b, &mut rig.worker).await;
    let told = tabs(&mut rig.a, &mut rig.worker).await;
    assert_eq!(told, tabs_told(&[(7, SITE)]));
    rig.broker.close().await;
}

/// The setting session ends during the takeover, or just before it: one clear
/// is sent, and the takeover waits for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_takeover_waits_for_a_clear_under_way() {
    for ends_first in [false, true] {
        let mut rig = rig().await;
        let mut b = attach(rig.dir.path()).await;
        rig.set().await;
        release(&mut rig.a, A_LEASE).await;
        let cmd = if ends_first {
            drop(rig.a);
            let cmd = clear_cmd(&mut rig.worker).await;
            send_json(&mut b, SELECT).await;
            cmd
        } else {
            send_json(&mut b, SELECT).await;
            let cmd = clear_cmd(&mut rig.worker).await;
            drop(rig.a);
            cmd
        };
        worker_quiet(&mut rig.worker, "a command overtook the clear").await;
        cleared(&mut rig.worker, &cmd).await;
        probe(&mut b, &mut rig.worker).await;
        worker_quiet(&mut rig.worker, "the tab was cleared twice").await;
        rig.broker.close().await;
    }
}

/// The grant both sessions share ends during the takeover: it gives no lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_that_ends_during_a_takeover_gives_no_lease() {
    let mut rig = rig().await;
    let mut b = attach(rig.dir.path()).await;
    let set = rig.set().await;
    let ident = rig.grant_of(&set);
    release(&mut rig.a, A_LEASE).await;
    send_json(&mut b, SELECT).await;
    let cmd = clear_cmd(&mut rig.worker).await;
    let core = Arc::clone(rig.broker.core());
    core.retire(&mut core.lock(), &ident, "revoked");
    let end = answer(&mut rig.worker, r#""ended""#).await;
    assert_eq!(end.get("op"), Some(&Json::from("grant_end")));
    cleared(&mut rig.worker, &cmd).await;
    // The probe may still go out; the extension knows the grant no more.
    let mut worker = rig.worker;
    let rest = tokio::spawn(async move {
        refuse_next(&mut worker, "UnknownGrant", "").await;
        worker
    });
    let reply = recv_json(&mut b).await;
    assert_eq!(reply.get("error"), Some(&Json::from("GrantEnded")));
    assert!(core.lock().claims.is_empty());
    rest.abort();
    rig.broker.close().await;
}

/// No clear on a tab without headers, though the same session has some on
/// another tab; those stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_takeover_without_headers_sends_no_extra_frame() {
    let mut rig = rig().await;
    let mut b = attach(rig.dir.path()).await;
    let lease = select(&mut rig.a, &mut rig.worker, 8).await;
    let lease = s(&lease, "lease");
    put(&rig.secrets, &mut rig.a, &mut rig.worker, lease, OTHER).await;
    release(&mut rig.a, A_LEASE).await;
    // `select` requires the probe as the first command.
    select(&mut b, &mut rig.worker, 7).await;
    assert_eq!(tabs(&mut rig.a, &mut rig.worker).await, TABS_PLAIN);
    worker_quiet(&mut rig.worker, "a takeover of tab 7 cleared tab 8").await;
    rig.broker.close().await;
}

/// `close_tab` needs no lease, so it is a way to act on a tab whose headers
/// belong to a later session; no other session can lease the tab meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_opener_clears_another_sessions_headers_before_it_closes_the_tab() {
    for confirmed in [true, false] {
        let mut rig = rig().await;
        let mut b = attach(rig.dir.path()).await;
        open_tab(&mut rig.a, &mut rig.worker, 12, "https://www.example.com/").await;
        expire(&rig, 1);
        let lease = select(&mut b, &mut rig.worker, 12).await;
        let lease = s(&lease, "lease");
        put(&rig.secrets, &mut b, &mut rig.worker, lease, OTHER).await;
        expire(&rig, 2);
        let close = r#"{"op":"close_tab","request_id":"c12","tab":12}"#;
        send_json(&mut rig.a, close).await;
        if !confirmed {
            refuse_next(&mut rig.worker, "HeadersFailed", "").await;
            let want = REFUSED.replace(r#""tab":7"#, r#""tab":12"#);
            assert_eq!(wire(&recv_json(&mut rig.a).await), want);
            let mut rest = Vec::new();
            let read = rig.worker.read_to_end(&mut rest);
            let read = tokio::time::timeout(Duration::from_secs(5), read).await;
            assert!(matches!(read, Ok(Ok(0))), "{read:?}: a close was sent");
            rig.broker.close().await;
            continue;
        }
        expect_clear(&mut rig.worker, 12).await;
        let cmd = close_cmd(&mut rig.worker, 12).await;
        send_json(&mut b, r#"{"op":"select","tab":12}"#).await;
        let reply = recv_json(&mut b).await;
        let text = wire(&reply);
        assert_eq!(
            reply.get("error"),
            Some(&Json::from("TabClaimed")),
            "{text}"
        );
        let told = format!(r#""headers_cleared":[{{"tab":12,"origin":"{OTHER}"}}]"#);
        assert!(text.contains(&told), "{text}");
        confirm_close(&mut rig.worker, &cmd).await;
        assert_eq!(
            wire(&recv_json(&mut rig.a).await),
            r#"{"ok":true,"tab":12,"closed":true}"#
        );
        let core = rig.broker.core();
        assert!(core.lock().claims.iter().all(|c| c.tab != 12), "a lease");
        rig.broker.close().await;
    }
}

/// `close_orphans` acts on a tab without a lease as well.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_orphans_clears_another_sessions_headers_first() {
    for confirmed in [true, false] {
        let mut rig = rig().await;
        let mut b = attach(rig.dir.path()).await;
        let mut c = attach(rig.dir.path()).await;
        open_tab(&mut rig.a, &mut rig.worker, 12, "https://www.example.com/").await;
        detach(rig.a).await;
        let lease = select(&mut b, &mut rig.worker, 12).await;
        let lease = s(&lease, "lease");
        put(&rig.secrets, &mut b, &mut rig.worker, lease, OTHER).await;
        release(&mut b, lease).await;
        let close = r#"{"op":"close_orphans","request_id":"x1"}"#;
        send_json(&mut c, close).await;
        if confirmed {
            expect_clear(&mut rig.worker, 12).await;
            let cmd = close_cmd(&mut rig.worker, 12).await;
            confirm_close(&mut rig.worker, &cmd).await;
            assert_eq!(
                wire(&recv_json(&mut c).await),
                r#"{"ok":true,"closed":[12],"skipped":[]}"#
            );
            let told = tabs(&mut b, &mut rig.worker).await;
            assert_eq!(told, tabs_told(&[(12, OTHER)]));
        } else {
            refuse_next(&mut rig.worker, "HeadersFailed", "").await;
            let want = REFUSED.replace(r#""tab":7"#, r#""tab":12"#);
            assert_eq!(wire(&recv_json(&mut c).await), want);
        }
        assert!(rig.broker.core().lock().claims.is_empty(), "a lease");
        rig.broker.close().await;
    }
}

/// A long list must not outlast the agent's wait: the rest is named, not begun.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_orphans_skips_what_it_has_no_time_for() {
    let mut rig = rig().await;
    let mut b = attach(rig.dir.path()).await;
    for tab in [12, 13] {
        open_tab(&mut rig.a, &mut rig.worker, tab, "https://www.example.com/").await;
    }
    detach(rig.a).await;
    send_json(&mut b, r#"{"op":"close_orphans","request_id":"x1"}"#).await;
    let cmd = close_cmd(&mut rig.worker, 12).await;
    rig.clock.set(5000.0 + 60.0);
    confirm_close(&mut rig.worker, &cmd).await;
    let reply = tokio::time::timeout(Duration::from_secs(5), recv_json(&mut b)).await;
    assert_eq!(
        wire(&reply.expect("an answer without a second close")),
        r#"{"ok":true,"closed":[12],"skipped":[{"tab":13,"reason":"TimeLimit"}]}"#
    );
    worker_quiet(&mut rig.worker, "a close was begun after the limit").await;
    rig.broker.close().await;
}
