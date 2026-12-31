//! Whose work a tab's banner names, through the broker, with a scripted extension worker (#12983).

use super::*;

const SELECT: &str = r#"{"op":"select","tab":7}"#;
const DESCRIBE: &str = r#"{"op":"describe","client":"claude-code","project":"shop"}"#;
/// In two parts: the public-leak guard refuses a whole address in the source.
const EMAIL: &str = concat!("alpha", "@example.test");

struct Rig {
    dir: tempfile::TempDir,
    broker: Broker,
    /// Attached, without a lease.
    a: UnixStream,
    worker: UnixStream,
}

async fn rig() -> Rig {
    let dir = state_dir();
    let options = options(dir.path(), Arc::new(At(5000.0)));
    let broker = Broker::start(options).expect("start");
    let mut conns = replay(dir.path(), Some("select-reply")).await;
    let mut a = conns.remove("a").expect("a");
    release(&mut a, A_LEASE).await;
    assert_eq!(wire(&recv_json(&mut a).await), r#"{"ok":true}"#);
    Rig {
        a,
        worker: conns.remove("worker").expect("worker"),
        dir,
        broker,
    }
}

async fn release(agent: &mut UnixStream, lease: &str) {
    send_json(agent, &format!(r#"{{"op":"release","lease":"{lease}"}}"#)).await;
}

async fn describe(agent: &mut UnixStream, frame: &str) -> String {
    send_json(agent, frame).await;
    wire(&recv_json(agent).await)
}

/// The next worker command is this `tab_mark`; it is answered.
async fn marked(worker: &mut UnixStream, tab: i64, client: &str, project: &str, on: bool) {
    let cmd = answer(worker, "true").await;
    let grant = cmd.get("grant").and_then(Json::as_str).expect("grant");
    let id = cmd.get("id").and_then(Json::as_str).expect("id");
    assert_eq!(
        wire(&cmd),
        format!(
            r#"{{"id":"{id}","op":"tab_mark","email":"{EMAIL}","grant":"{grant}","tab":{tab},"client":{client},"project":{project},"on":{on}}}"#
        )
    );
}

/// Lease tab 7; the worker answers the probe. Returns the lease once `marks` answered the rest.
async fn lease_of(agent: &mut UnixStream) -> String {
    let taken = recv_json(agent).await;
    let lease = taken.get("lease").and_then(Json::as_str);
    lease
        .unwrap_or_else(|| panic!("{}", wire(&taken)))
        .to_owned()
}

/// No command reaches the worker for a while.
async fn quiet(worker: &mut UnixStream) {
    let mut one = [0u8; 1];
    let more = tokio::time::timeout(Duration::from_millis(300), worker.peek_one(&mut one)).await;
    assert!(more.is_err(), "the worker got another command");
}

trait PeekOne {
    async fn peek_one(&mut self, buf: &mut [u8; 1]);
}

impl PeekOne for UnixStream {
    async fn peek_one(&mut self, buf: &mut [u8; 1]) {
        let _ = self.read_exact(buf).await;
    }
}

/// The names go to the worker at each select and opened tab, the release and
/// the session's end take the marks away, and no name reaches the audit log.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_described_session_names_its_tabs_and_clears_them() {
    let mut rig = rig().await;
    let odd = r#"{"op":"describe","client":"claude\u202e\ncode","project":"/Users/me/work/shop/"}"#;
    assert_eq!(describe(&mut rig.a, odd).await, r#"{"ok":true}"#);
    send_json(&mut rig.a, SELECT).await;
    answer(&mut rig.worker, PROBED).await;
    marked(&mut rig.worker, 7, r#""claude code""#, r#""shop""#, true).await;
    let lease = lease_of(&mut rig.a).await;
    release(&mut rig.a, &lease).await;
    marked(&mut rig.worker, 7, "null", "null", false).await;
    assert_eq!(wire(&recv_json(&mut rig.a).await), r#"{"ok":true}"#);
    // A project alone is a name too.
    let only = r#"{"op":"describe","client":null,"project":"shop"}"#;
    assert_eq!(describe(&mut rig.a, only).await, r#"{"ok":true}"#);
    send_json(
        &mut rig.a,
        r#"{"op":"open_tab","url":"https://example.test/x","request_id":"o1"}"#,
    )
    .await;
    let opened = r#"{"tab":12,"window":1,"access":true,"document":"d","origin":"https://example.test","title":"t"}"#;
    answer(&mut rig.worker, opened).await;
    marked(&mut rig.worker, 12, "null", r#""shop""#, true).await;
    lease_of(&mut rig.a).await;
    drop(rig.a);
    marked(&mut rig.worker, 12, "null", "null", false).await;
    let audit = fs::read_to_string(rig.dir.path().join("audit.jsonl")).expect("audit");
    assert!(!audit.contains("shop") && !audit.contains("claude code"));
    rig.broker.close().await;
}

/// An older extension refuses `tab_mark`; an older `trusty-browser-mcp` sends no `describe`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn older_peers_work_without_names() {
    let mut rig = rig().await;
    send_json(&mut rig.a, SELECT).await;
    answer(&mut rig.worker, PROBED).await;
    let lease = lease_of(&mut rig.a).await;
    release(&mut rig.a, &lease).await;
    assert_eq!(wire(&recv_json(&mut rig.a).await), r#"{"ok":true}"#);
    describe(&mut rig.a, DESCRIBE).await;
    send_json(&mut rig.a, SELECT).await;
    answer(&mut rig.worker, PROBED).await;
    refuse_next(&mut rig.worker, "InvalidOperation", "").await;
    let lease = lease_of(&mut rig.a).await;
    release(&mut rig.a, &lease).await;
    refuse_next(&mut rig.worker, "InvalidOperation", "").await;
    assert_eq!(wire(&recv_json(&mut rig.a).await), r#"{"ok":true}"#);
    rig.broker.close().await;
}

/// The names touch no tab, so a refused frame costs the session nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_malformed_describe_is_refused_and_the_session_goes_on() {
    let mut rig = rig().await;
    for bad in [
        r#"{"op":"describe"}"#,
        r#"{"op":"describe","client":1,"project":null}"#,
        r#"{"op":"describe","client":"c","project":"p","page":"x"}"#,
    ] {
        let refused = r#"{"ok":false,"error":"InvalidRequest"}"#;
        assert_eq!(describe(&mut rig.a, bad).await, refused, "{bad}");
    }
    send_json(&mut rig.a, SELECT).await;
    answer(&mut rig.worker, PROBED).await;
    lease_of(&mut rig.a).await;
    rig.broker.close().await;
}

/// Nobody answers a `tab_mark`, more often than a wedged worker may stay silent:
/// each op is answered at once, also another session's, and the browser link
/// stays. The answers that come late are dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_silent_worker_holds_no_op_for_a_name() {
    let mut rig = rig().await;
    let mut b = attach(rig.dir.path()).await;
    for agent in [&mut rig.a, &mut b] {
        describe(agent, DESCRIBE).await;
    }
    let mut held = Vec::new();
    for agent in [&mut rig.a, &mut b] {
        for _ in 0..2 {
            let began = std::time::Instant::now();
            send_json(agent, SELECT).await;
            answer(&mut rig.worker, PROBED).await;
            let lease = lease_of(agent).await;
            held.push(recv_json(&mut rig.worker).await);
            release(agent, &lease).await;
            assert_eq!(wire(&recv_json(agent).await), r#"{"ok":true}"#);
            held.push(recv_json(&mut rig.worker).await);
            assert!(began.elapsed() < Duration::from_secs(4), "an op waited");
        }
    }
    // Longer than a command waits for its answer.
    tokio::time::sleep(Duration::from_millis(8500)).await;
    let on = |cmd: &Json| {
        assert_eq!(cmd.get("op").and_then(Json::as_str), Some("tab_mark"));
        cmd.get("on") == Some(&Json::Bool(true))
    };
    assert_eq!(
        held.iter().map(on).collect::<Vec<_>>(),
        [true, false].repeat(4)
    );
    for cmd in &held {
        let id = cmd.get("id").and_then(Json::as_str).expect("id");
        let late = format!(r#"{{"id":"{id}","ok":true,"email":"{EMAIL}","tab":7}}"#);
        send_json(&mut rig.worker, &late).await;
    }
    send_json(&mut rig.a, SELECT).await;
    answer(&mut rig.worker, PROBED).await;
    lease_of(&mut rig.a).await;
    rig.broker.close().await;
}

/// The release resets the emulation first; another session takes the tab
/// meanwhile, and its marks stay, since the late clear is not sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_clear_spares_the_next_holder() {
    let mut rig = rig().await;
    describe(&mut rig.a, DESCRIBE).await;
    send_json(&mut rig.a, SELECT).await;
    answer(&mut rig.worker, PROBED).await;
    marked(&mut rig.worker, 7, r#""claude-code""#, r#""shop""#, true).await;
    let lease = lease_of(&mut rig.a).await;
    let emulate = format!(
        r#"{{"op":"page_emulate","lease":"{lease}","javascript":true,"color_scheme":"dark","width":0,"height":0}}"#
    );
    send_json(&mut rig.a, &emulate).await;
    let set = r#"{"javascript":true,"color_scheme":"dark","width":0,"height":0}"#;
    answer(&mut rig.worker, set).await;
    let done = wire(&recv_json(&mut rig.a).await);
    assert!(done.contains(r#""ok":true"#), "{done}");
    release(&mut rig.a, &lease).await;
    let reset = recv_json(&mut rig.worker).await;
    // `c` holds the tab from here; its probe waits for the reset.
    let mut c = attach(rig.dir.path()).await;
    send_json(&mut c, SELECT).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let id = reset.get("id").and_then(Json::as_str).expect("id");
    let back = r#"{"javascript":true,"color_scheme":null,"width":0,"height":0}"#;
    let done = format!(r#"{{"id":"{id}","ok":true,"email":"{EMAIL}","result":{back},"tab":7}}"#);
    send_json(&mut rig.worker, &done).await;
    assert_eq!(wire(&recv_json(&mut rig.a).await), r#"{"ok":true}"#);
    let next = answer(&mut rig.worker, PROBED).await;
    assert_eq!(next.get("op").and_then(Json::as_str), Some("page_tab"));
    lease_of(&mut c).await;
    quiet(&mut rig.worker).await;
    rig.broker.close().await;
}
