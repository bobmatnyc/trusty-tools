//! `page_headers` in the broker (#14102): validation, refusals and the record.
//!
//! The vault and the worker are fakes; every value is invented.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

/// The invented value; no reply, refusal or `Debug` text may hold it.
const CANARY: &str = "CANARY-14102-header-c0ffee";
const SITE: &str = "https://app.example.test";

fn json(text: &str) -> Json {
    Json::parse(text.as_bytes()).expect("json")
}

fn grant() -> String {
    "ab".repeat(32)
}

/// A frame asking for each `(name, reference)` on `origin`.
fn frame(origin: &str, headers: &[(&str, &str)]) -> Json {
    let rows = headers.iter().map(|(name, value_ref)| {
        Json::object([
            ("name", Json::from(*name)),
            ("value_ref", Json::from(*value_ref)),
            ("grant", Json::Str(grant())),
        ])
    });
    Json::object([
        ("op", Json::from(OP)),
        ("origin", Json::from(origin)),
        ("headers", Json::Array(rows.collect())),
    ])
}

fn one() -> Json {
    frame(SITE, &[("X-Preview-Identity", "secret://GOOD")])
}

/// `GOOD*` keys resolve; `RAW` resolves to `raw`; `UNLISTED` has
/// no listed site; any other is denied.
struct FakeVault {
    raw: String,
    /// The `(key, origin)` of every read.
    read: Mutex<Vec<(String, String)>>,
}

impl Resolve for FakeVault {
    fn resolve(
        &self,
        key: &SecretKey,
        origin: &SiteOrigin,
        _token: &Token,
    ) -> Result<SecretValue, VaultFault> {
        let row = (key.to_string(), origin.to_string());
        self.read.lock().expect("log").push(row);
        match key.as_str() {
            "GOOD" => Ok(SecretValue::new(CANARY)),
            "GOOD2" => Ok(SecretValue::new(format!("{CANARY}-2"))),
            "RAW" => Ok(SecretValue::new(self.raw.as_str())),
            "UNLISTED" => Err(VaultFault::SiteNotListed),
            "ABSENT" => Err(VaultFault::KeyNotFound),
            _ => Err(VaultFault::KeyDenied),
        }
    }
}

fn vault_with(raw: &str) -> Arc<FakeVault> {
    Arc::new(FakeVault {
        raw: raw.to_owned(),
        read: Mutex::default(),
    })
}

/// A worker that logs commands and answers from `script`, else confirms.
#[derive(Default)]
struct FakeWorker {
    script: Mutex<VecDeque<Result<Json, Refusal>>>,
    sent: Mutex<Vec<(i64, Json, usize, String)>>,
    dropped: Mutex<Vec<String>>,
    /// The owner's session ended; shared, so a hook can end it.
    dead: Arc<AtomicBool>,
    /// Runs inside the first [`Worker::live`].
    at_live: Mutex<Option<Box<dyn Fn() + Send>>>,
    /// Runs while a command is in flight.
    during: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl FakeWorker {
    fn scripted(answers: Vec<Result<Json, Refusal>>) -> FakeWorker {
        FakeWorker {
            script: Mutex::new(answers.into()),
            ..FakeWorker::default()
        }
    }

    /// `(tab, header count)` of every command.
    fn log(&self) -> Vec<(i64, usize)> {
        let sent = self.sent.lock().expect("sent");
        sent.iter().map(|(tab, _, n, _)| (*tab, *n)).collect()
    }
}

impl Worker for FakeWorker {
    fn live(&self, _owner: &Owner) -> Result<(), Refusal> {
        // Read before the hook: its end comes right after this check.
        let dead = self.dead.load(Ordering::SeqCst);
        if let Some(act) = self.at_live.lock().expect("at_live").take() {
            act();
        }
        if dead {
            return Err(Refusal::new("GrantEnded"));
        }
        Ok(())
    }

    async fn send(&self, command: Command) -> Result<Json, Refusal> {
        let field = |k: &str| {
            let found = command.args.iter().find(|(name, _)| *name == k);
            found.map(|(_, v)| v.clone()).expect("field")
        };
        let headers = field("headers");
        let count = match &headers {
            Json::Array(items) => items.len(),
            _ => panic!("headers is a list"),
        };
        let text = headers.dumps(false).expect("dumps");
        let row = (command.to.tab, field("origin"), count, text);
        self.sent.lock().expect("sent").push(row);
        if let Some(act) = self.during.lock().expect("during").take() {
            act();
        }
        let scripted = self.script.lock().expect("script").pop_front();
        scripted.unwrap_or_else(|| Ok(active(count)))
    }

    fn drop_connection(&self, generation: &str) {
        let mut dropped = self.dropped.lock().expect("dropped");
        dropped.push(generation.to_owned());
    }
}

fn active(count: usize) -> Json {
    json(&format!(r#"{{"active":{count}}}"#))
}

fn owner(tab: i64, session: u64) -> Owner {
    Owner {
        generation: "gen-1".to_owned(),
        tab,
        grant: "grant-1".to_owned(),
        session,
    }
}

/// The live tabs, sorted.
fn live_tabs(record: &ActiveHeaders) -> Vec<i64> {
    let state = record.state();
    let live = state.entries.iter().filter(|e| e.stage == Stage::Live);
    let mut tabs: Vec<i64> = live.map(|e| e.owner.tab).collect();
    tabs.sort_unstable();
    tabs
}

fn reason(refusal: &Refusal) -> String {
    let found = refusal.details.iter().find(|(k, _)| k == "reason");
    let text = found.and_then(|(_, v)| v.as_str());
    text.unwrap_or_default().to_owned()
}

/// Set `one()` on `who` and require success.
async fn set(record: &ActiveHeaders, who: &Owner, worker: &FakeWorker) {
    let reply = record.run(who, &one(), vault_with(""), worker).await;
    reply.expect("set");
}

#[test]
fn only_an_exact_origin_is_accepted() {
    for ok in [
        "https://app.example.test",
        "https://app.example.test:8443",
        "https://10.0.0.1",
        "http://127.0.0.1:8080",
        "http://localhost",
    ] {
        assert_eq!(site(ok).expect(ok).as_str(), ok);
    }
    // Joined at run time: the leak check reads a literal userinfo URL as an address.
    let user = ["https://u", "app.example.test"].join("@");
    let long = format!("https://{}.test", "a".repeat(300));
    for bad in [
        "",
        "app.example.test",
        "https://",
        "https://app.example.test/",
        "https://app.example.test/path",
        "https://app.example.test?q",
        "https://app.example.test#f",
        "https://*.example.test",
        "https://App.example.test",
        "https://app..example.test",
        "https://app.example.test.",
        "https://app.example.test:443",
        "https://app.example.test:",
        "https://app.example.test:0",
        "https://app.example.test:08",
        "https://app.example.test:70000",
        "https://app.example.test:+1",
        "http://localhost:80",
        "ws://localhost",
        "https://app.example.test\n",
        " https://app.example.test",
        "https://ex\u{e4}mple.test",
        "https://[::1]",
        &user,
        &long,
    ] {
        assert_eq!(site(bad), Err(HeaderFault::Origin), "{bad:?}");
        assert!(SiteOrigin::new(bad).is_err(), "{bad:?}");
    }
    // Plain http to another host has a reason of its own, on both sides.
    for bad in [
        "http://app.example.test",
        "http://app.example.test:8080",
        "http://localhost.example.test",
        "http://192.168.0.2",
    ] {
        assert_eq!(site(bad), Err(HeaderFault::PlainHttp), "{bad:?}");
        let fault = tool_plan(&frame(bad, &[("X-A", "secret://GOOD")])).expect_err(bad);
        assert_eq!(fault, HeaderFault::PlainHttp);
        assert_eq!(reason(&fault.refusal()), "origin_needs_https");
    }
}

#[test]
fn forbidden_and_malformed_names_are_refused() {
    for ok in ["X-Preview-Identity", "authorization", "x_y.z~1"] {
        assert_eq!(header_name(ok).as_deref(), Ok(ok));
    }
    for name in FORBIDDEN {
        let upper = name.to_uppercase();
        assert_eq!(header_name(&upper), Err(HeaderFault::ForbiddenName));
    }
    for name in ["Proxy-Authorization", "Sec-Fetch-Site", "Access-Control-X"] {
        assert_eq!(header_name(name), Err(HeaderFault::ForbiddenName));
    }
    let long = "a".repeat(MAX_NAME + 1);
    for name in ["", ":path", "a b", "a\r\nb", "a:b", "\u{e4}", "--", &long] {
        assert_eq!(header_name(name), Err(HeaderFault::Name), "{name:?}");
    }
}

#[test]
fn a_literal_value_is_refused_on_both_sides() {
    let literal = |field: &str, extra: &str| {
        json(&format!(
            r#"{{"origin":"{SITE}","headers":[{{"name":"X-A","{field}":"{CANARY}"{extra}}}]}}"#
        ))
    };
    let vault = HeaderFault::Vault(VaultFault::NotAReference);
    let tool = tool_plan(&literal("value_ref", "")).expect_err("literal");
    assert_eq!(tool, vault);
    let with_grant = format!(r#","grant":"{}""#, grant());
    let broker = frame_plan(&literal("value_ref", &with_grant)).expect_err("literal");
    assert_eq!(broker, vault);
    // A literal under another field name, alone or beside a reference.
    let beside = r#","value_ref":"secret://GOOD""#;
    for extra in ["", beside] {
        let fault = tool_plan(&literal("value", extra)).expect_err("value");
        assert_eq!(fault, HeaderFault::Shape);
    }
}

#[test]
fn a_frame_needs_a_grant_per_header() {
    let row = |grant: &str| {
        json(&format!(
            r#"{{"origin":"{SITE}","headers":[{{"name":"X-A","value_ref":"secret://GOOD"{grant}}}]}}"#
        ))
    };
    let missing = frame_plan(&row("")).expect_err("missing");
    assert_eq!(missing, HeaderFault::Shape);
    let number = frame_plan(&row(r#","grant":1"#)).expect_err("number");
    assert_eq!(number, HeaderFault::Shape);
    let bad = frame_plan(&row(r#","grant":"CANARY""#)).expect_err("malformed");
    assert_eq!(bad, HeaderFault::Vault(VaultFault::MalformedToken));
}

#[test]
fn malformed_lists_are_refused() {
    for (text, want) in [
        (r#"{}"#, HeaderFault::Shape),
        (r#"{"headers":"x"}"#, HeaderFault::Shape),
        (r#"{"headers":[1]}"#, HeaderFault::Origin),
        (
            r#"{"origin":"https://a.test","headers":[1]}"#,
            HeaderFault::Shape,
        ),
        (r#"{"headers":[1,2,3,4,5]}"#, HeaderFault::TooMany),
    ] {
        assert_eq!(tool_plan(&json(text)).expect_err(text), want, "{text}");
    }
    let twice = [("X-A", "secret://GOOD"), ("x-a", "secret://GOOD2")];
    let fault = frame_plan(&frame(SITE, &twice)).expect_err("twice");
    assert_eq!(fault, HeaderFault::RepeatedName);
}

#[test]
fn a_tool_call_round_trips_to_the_broker() {
    let args = json(&format!(
        r#"{{"origin":"{SITE}","headers":[{{"name":"X-A","value_ref":"secret://GOOD"}}]}}"#
    ));
    let plan = tool_plan(&args).expect("plan");
    assert!(tool_frame(&plan, &[]).is_err(), "a missing grant");
    let grants = [Token::parse(&grant()).expect("token")];
    let sent = Json::object(tool_frame(&plan, &grants).expect("frame"));
    match frame_plan(&sent).expect("broker accepts") {
        Plan::Set { origin, headers } => {
            assert_eq!(origin.as_str(), SITE);
            assert_eq!(headers[0].name, "X-A");
            assert_eq!(headers[0].key.as_str(), "GOOD");
        }
        Plan::Clear => panic!("a set"),
    }
    let clear = tool_plan(&json(r#"{"headers":[]}"#)).expect("clear");
    let sent = Json::object(tool_frame(&clear, &[]).expect("frame"));
    assert!(matches!(frame_plan(&sent), Ok(Plan::Clear)));
}

#[test]
fn no_refusal_repeats_the_input() {
    let requests = [
        frame(CANARY, &[("X-A", "secret://GOOD")]),
        frame(SITE, &[(&format!("{CANARY} "), "secret://GOOD")]),
        frame(SITE, &[("X-A", CANARY)]),
        frame(SITE, &[("X-A", &format!("secret://{CANARY}/a/b/c"))]),
    ];
    for request in requests {
        let fault = frame_plan(&request).expect_err("refused");
        let refusal = fault.refusal();
        let text = refusal.response().dumps(false).expect("dumps");
        let all = format!("{text} {refusal:?} {refusal} {fault:?} {fault}");
        assert!(!all.contains("CANARY"), "{all}");
        assert_eq!(refusal.code, "InvalidRequest");
        assert_eq!(reason(&refusal), fault.to_string());
    }
}

#[tokio::test]
async fn a_set_is_sent_once_and_replies_without_the_value() {
    let (record, worker) = (ActiveHeaders::default(), FakeWorker::default());
    let reply = record
        .run(&owner(7, 1), &one(), vault_with(""), &worker)
        .await;
    let reply = reply.expect("set");
    let want =
        format!(r#"{{"ok":true,"tab":7,"origin":"{SITE}","headers":["X-Preview-Identity"]}}"#);
    assert_eq!(reply, json(&want));
    {
        let sent = worker.sent.lock().expect("sent");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, Json::from(SITE));
        let body = format!(r#"[{{"name":"X-Preview-Identity","value":"{CANARY}"}}]"#);
        assert_eq!(json(&sent[0].3), json(&body));
    }
    assert_eq!(live_tabs(&record), [7]);
    let debug = format!("{0:?} {0:#?}", record.state().entries);
    assert!(!debug.contains(CANARY), "{debug}");
    assert!(debug.contains("X-Preview-Identity"));
}

#[tokio::test]
async fn one_failed_header_refuses_the_whole_call_and_sends_nothing() {
    for (bad, code, why) in [
        ("secret://DENIED", "SecretRefused", "key_denied"),
        ("secret://ABSENT", "SecretRefused", "key_not_found"),
        ("secret://UNLISTED", "SecretRefused", "site_not_listed"),
        ("secret://RAW", "SecretRefused", "value_unusable"),
        (CANARY, "InvalidRequest", "not_a_vault_reference"),
        (
            "secret://o/GOOD",
            "InvalidRequest",
            "pinned_reference_unsupported",
        ),
    ] {
        let (record, worker) = (ActiveHeaders::default(), FakeWorker::default());
        let vault = vault_with(&format!("{CANARY}\r\nX-Forged: 1"));
        let request = frame(SITE, &[("X-A", "secret://GOOD"), ("X-B", bad)]);
        let refused = record
            .run(&owner(7, 1), &request, Arc::clone(&vault) as _, &worker)
            .await
            .expect_err(bad);
        assert_eq!((refused.code.as_str(), &*reason(&refused)), (code, why));
        assert!(!format!("{refused:?}").contains("CANARY"));
        assert!(worker.log().is_empty(), "{bad}: nothing is sent");
        assert!(record.state().entries.is_empty(), "{bad}: nothing recorded");
        if code == "InvalidRequest" {
            assert!(vault.read.lock().expect("log").is_empty(), "nothing read");
        }
    }
}

/// The site the vault is asked about is the one the command carries, on every
/// read: no value of an earlier set is used again, for the same site or another.
#[tokio::test]
async fn every_read_names_the_origin_of_its_own_command() {
    const OTHER: &str = "https://www.example.test:8443";
    let (record, worker) = (ActiveHeaders::default(), FakeWorker::default());
    let vault = vault_with("");
    let who = owner(7, 1);
    let sites = [SITE, OTHER, OTHER, SITE];
    for origin in sites {
        let request = frame(
            origin,
            &[("X-A", "secret://GOOD"), ("X-B", "secret://GOOD2")],
        );
        let reply = record.run(&who, &request, Arc::clone(&vault) as _, &worker);
        reply.await.expect("set");
    }
    let read = vault.read.lock().expect("log").clone();
    let want: Vec<_> = sites
        .iter()
        .flat_map(|o| {
            [
                ("GOOD".to_owned(), (*o).to_owned()),
                ("GOOD2".into(), (*o).into()),
            ]
        })
        .collect();
    assert_eq!(read, want);
    let sent = worker.sent.lock().expect("sent");
    let went: Vec<_> = sent.iter().map(|(_, origin, ..)| origin.clone()).collect();
    assert_eq!(went, sites.map(Json::from));
}

/// One unlisted site among several headers changes nothing: the older set
/// stays recorded and in force, and the values read for the new one are dropped.
#[tokio::test]
async fn a_refused_reference_keeps_the_older_set_whole() {
    let (record, worker) = (ActiveHeaders::default(), FakeWorker::default());
    set(&record, &owner(7, 1), &worker).await;
    let request = frame(
        SITE,
        &[
            ("X-Preview-Identity", "secret://GOOD2"),
            ("X-B", "secret://UNLISTED"),
        ],
    );
    let refused = record
        .run(&owner(7, 1), &request, vault_with(""), &worker)
        .await;
    assert_eq!(reason(&refused.expect_err("unlisted")), "site_not_listed");
    assert_eq!(worker.log(), [(7, 1)], "nothing more is sent");
    let state = record.state();
    assert_eq!(state.entries.len(), 1);
    let held: Vec<_> = state.entries[0].headers.iter().collect();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].value.expose(), CANARY);
}

#[test]
fn an_unlisted_site_names_the_key_and_the_origin() {
    let key = SecretKey::new("OPEN_KEY").expect("key");
    let at = SiteOrigin::new(SITE).expect("origin");
    let said = |fault| {
        let refusal = key_refusal(fault, &key, &at);
        assert_eq!(refusal.code, "SecretRefused");
        refusal.response().dumps(false).expect("dumps")
    };
    let text = said(VaultFault::SiteNotListed);
    for part in [
        r#""reason":"site_not_listed""#,
        r#""key":"OPEN_KEY""#,
        &format!(r#""origin":"{SITE}""#),
        "secrets.header_sites",
        "its own vault or backend setting",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    let text = said(VaultFault::ServiceTooOld);
    assert!(
        text.contains(r#""reason":"secrets_service_too_old""#),
        "{text}"
    );
    assert!(text.contains("update trusty-secrets"), "{text}");
    // Every other fault keeps the key's name out.
    assert!(!said(VaultFault::KeyDenied).contains("OPEN_KEY"));
}

#[test]
fn an_unusable_value_is_refused_without_echo() {
    let limit = "v".repeat(MAX_VALUE);
    for ok in ["v", "Bearer a b", &limit] {
        assert!(usable(&SecretValue::new(ok)));
    }
    let over = "v".repeat(MAX_VALUE + 1);
    for bad in [
        "", "a\r\nb", "a\nb", "a\0b", "a\tb", " a", "a ", "\u{e4}", "\u{7f}", &over,
    ] {
        assert!(
            !usable(&SecretValue::new(bad)),
            "{:?}",
            &bad[..bad.len().min(9)]
        );
    }
}

#[tokio::test]
async fn a_second_set_replaces_the_first() {
    let (record, worker) = (ActiveHeaders::default(), FakeWorker::default());
    set(&record, &owner(7, 1), &worker).await;
    let other = frame(SITE, &[("X-B", "secret://GOOD2")]);
    let reply = record
        .run(&owner(7, 1), &other, vault_with(""), &worker)
        .await;
    reply.expect("set");
    assert_eq!(worker.log(), [(7, 1), (7, 1)]);
    let state = record.state();
    assert_eq!(state.entries.len(), 1);
    assert_eq!(state.entries[0].headers[0].name, "X-B");
}

#[tokio::test]
async fn a_clear_ends_the_headers() {
    let (record, worker) = (ActiveHeaders::default(), FakeWorker::default());
    set(&record, &owner(7, 1), &worker).await;
    set(&record, &owner(8, 1), &worker).await;
    let clear = json(r#"{"op":"page_headers","origin":null,"headers":[]}"#);
    let reply = record
        .run(&owner(7, 1), &clear, vault_with(""), &worker)
        .await;
    let want = json(r#"{"ok":true,"tab":7,"origin":null,"headers":[]}"#);
    assert_eq!(reply, Ok(want));
    assert_eq!(live_tabs(&record), [8]);
    assert_eq!(worker.log().last(), Some(&(7, 0)));
}

#[tokio::test]
async fn headers_end_with_their_session_or_grant() {
    let (record, worker) = (ActiveHeaders::default(), FakeWorker::default());
    set(&record, &owner(7, 1), &worker).await;
    set(&record, &owner(8, 2), &worker).await;
    let mut other = owner(9, 3);
    other.grant = "grant-2".to_owned();
    set(&record, &other, &worker).await;
    // Nothing ended: nothing is cleared, however often it runs.
    record.settle(&worker).await;
    assert_eq!(live_tabs(&record), [7, 8, 9]);
    record.end_session(1);
    record.settle(&worker).await;
    assert_eq!(live_tabs(&record), [8, 9]);
    record.end_grant("grant-1");
    record.settle(&worker).await;
    assert_eq!(live_tabs(&record), [9]);
    assert_eq!(worker.log()[3..], [(7, 0), (8, 0)]);
    assert_eq!(record.state().entries.len(), 1);
    assert!(worker.dropped.lock().expect("dropped").is_empty());
}

#[tokio::test]
async fn a_closed_tab_or_lost_worker_drops_its_headers() {
    let (record, worker) = (ActiveHeaders::default(), FakeWorker::default());
    for tab in [7, 8] {
        set(&record, &owner(tab, 1), &worker).await;
    }
    let mut elsewhere = owner(7, 1);
    elsewhere.generation = "gen-2".to_owned();
    set(&record, &elsewhere, &worker).await;
    record.tab_closed("gen-1", 7);
    assert_eq!(
        live_tabs(&record),
        [7, 8],
        "the same id on another worker stays"
    );
    record.worker_gone("gen-1");
    assert_eq!(live_tabs(&record), [7]);
    assert_eq!(worker.log().len(), 3, "the extension already removed them");
}

/// Any answer but a full confirmation clears the tab, the older set included.
#[tokio::test]
async fn a_failed_command_clears_the_tab() {
    for (answer, code) in [
        (Err(Refusal::new("PermissionNeeded")), "PermissionNeeded"),
        (Ok(active(0)), "BrowserRefused"),
        (Ok(active(2)), "BrowserRefused"),
        (Ok(Json::Null), "BrowserRefused"),
    ] {
        let worker = FakeWorker::scripted(vec![Ok(active(1)), answer]);
        let record = ActiveHeaders::default();
        set(&record, &owner(7, 1), &worker).await;
        let refused = record
            .run(&owner(7, 1), &one(), vault_with(""), &worker)
            .await;
        assert_eq!(refused.expect_err(code).code, code);
        assert_eq!(worker.log(), [(7, 1), (7, 1), (7, 0)], "{code}");
        assert!(record.state().entries.is_empty(), "{code}");
    }
}

/// The set may still apply, so a clear that overtook it would prove nothing.
#[tokio::test]
async fn a_set_with_no_answer_drops_the_connection() {
    for code in ["BrowserDisconnected", "OutcomeUnknown"] {
        let worker = FakeWorker::scripted(vec![Ok(active(1)), Err(Refusal::new(code))]);
        let record = ActiveHeaders::default();
        set(&record, &owner(8, 1), &worker).await;
        let refused = record
            .run(&owner(7, 1), &one(), vault_with(""), &worker)
            .await;
        assert_eq!(refused.expect_err(code).code, code);
        assert_eq!(worker.log(), [(8, 1), (7, 1)], "{code}: no clear is sent");
        assert_eq!(*worker.dropped.lock().expect("dropped"), ["gen-1"]);
        assert!(record.state().entries.is_empty(), "{code}");
    }
}

/// The set is recorded before the owner check, so an end in between marks it.
#[tokio::test]
async fn a_session_that_ends_at_the_owner_check_leaves_no_headers() {
    let record = Arc::new(ActiveHeaders::default());
    let worker = FakeWorker::default();
    let (ender, dead) = (Arc::clone(&record), Arc::clone(&worker.dead));
    *worker.at_live.lock().expect("at_live") = Some(Box::new(move || {
        dead.store(true, Ordering::SeqCst);
        ender.end_session(1);
    }));
    let refused = record
        .run(&owner(7, 1), &one(), vault_with(""), &worker)
        .await;
    assert_eq!(refused.expect_err("ended").code, "GrantEnded");
    assert_eq!(worker.log(), [(7, 1), (7, 0)]);
    assert!(record.state().entries.is_empty());
}

/// Counts the commands in flight; each takes a while to answer.
#[derive(Default)]
struct SlowWorker {
    /// `(in flight, most in flight, total)`.
    seen: Mutex<(usize, usize, usize)>,
}

impl Worker for SlowWorker {
    fn live(&self, _owner: &Owner) -> Result<(), Refusal> {
        Ok(())
    }

    async fn send(&self, _command: Command) -> Result<Json, Refusal> {
        {
            let mut seen = self.seen.lock().expect("seen");
            seen.0 += 1;
            seen.1 = seen.1.max(seen.0);
            seen.2 += 1;
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        self.seen.lock().expect("seen").0 -= 1;
        Ok(active(1))
    }

    fn drop_connection(&self, _generation: &str) {}
}

#[tokio::test]
async fn one_command_is_in_flight_at_a_time() {
    let (record, worker) = (ActiveHeaders::default(), SlowWorker::default());
    let (who, request) = (owner(7, 1), one());
    let run = || record.run(&who, &request, vault_with(""), &worker);
    let (first, second) = tokio::join!(run(), run());
    assert!(first.is_ok() && second.is_ok());
    assert_eq!(*worker.seen.lock().expect("seen"), (0, 1, 2));
}

#[tokio::test]
async fn a_refused_clear_drops_the_connection() {
    for answer in [
        Err(Refusal::new("OutcomeUnknown")),
        Err(Refusal::new("UnknownGrant")),
        Ok(active(1)),
        Ok(Json::Null),
    ] {
        let worker = FakeWorker::scripted(vec![Ok(active(1)), answer]);
        let record = ActiveHeaders::default();
        set(&record, &owner(7, 1), &worker).await;
        record.end_session(1);
        record.settle(&worker).await;
        assert_eq!(*worker.dropped.lock().expect("dropped"), ["gen-1"]);
        assert!(record.state().entries.is_empty());
    }
    // An explicit clear that fails is refused as well.
    let worker = FakeWorker::scripted(vec![Err(Refusal::new("OutcomeUnknown"))]);
    let clear = frame(SITE, &[]);
    let record = ActiveHeaders::default();
    let reply = record
        .run(&owner(7, 1), &clear, vault_with(""), &worker)
        .await;
    assert_eq!(reply.expect_err("refused").code, "OutcomeUnknown");
    assert_eq!(*worker.dropped.lock().expect("dropped"), ["gen-1"]);
}

#[tokio::test]
async fn a_tab_or_op_the_worker_does_not_have_counts_as_cleared() {
    for code in ["TabNotFound", "InvalidOperation"] {
        let worker = FakeWorker::scripted(vec![Ok(active(1)), Err(Refusal::new(code))]);
        let record = ActiveHeaders::default();
        set(&record, &owner(7, 1), &worker).await;
        record.end_session(1);
        record.settle(&worker).await;
        assert!(worker.dropped.lock().expect("dropped").is_empty(), "{code}");
        assert!(record.state().entries.is_empty(), "{code}");
    }
}

#[tokio::test]
async fn a_session_that_ends_during_the_command_leaves_no_headers() {
    let record = Arc::new(ActiveHeaders::default());
    let worker = FakeWorker::default();
    let (ender, dead) = (Arc::clone(&record), Arc::clone(&worker.dead));
    *worker.during.lock().expect("during") = Some(Box::new(move || {
        dead.store(true, Ordering::SeqCst);
        ender.end_session(1);
    }));
    let refused = record
        .run(&owner(7, 1), &one(), vault_with(""), &worker)
        .await;
    assert_eq!(refused.expect_err("ended").code, "GrantEnded");
    assert_eq!(worker.log(), [(7, 1), (7, 0)]);
    assert!(record.state().entries.is_empty());
}

/// `GrantEnded` would end the session, which still stands here.
#[tokio::test]
async fn a_tab_that_goes_during_the_command_is_not_an_ended_grant() {
    let record = Arc::new(ActiveHeaders::default());
    let worker = FakeWorker::default();
    let ender = Arc::clone(&record);
    *worker.during.lock().expect("during") = Some(Box::new(move || {
        ender.end_tab("gen-1", 7);
    }));
    let refused = record
        .run(&owner(7, 1), &one(), vault_with(""), &worker)
        .await;
    assert_eq!(refused.expect_err("gone").code, "TabNotFound");
    assert_eq!(worker.log(), [(7, 1), (7, 0)]);
    assert!(record.state().entries.is_empty());
}

#[tokio::test]
async fn a_grant_that_ends_during_the_read_sends_nothing() {
    let worker = FakeWorker {
        dead: Arc::new(AtomicBool::new(true)),
        ..FakeWorker::default()
    };
    let record = ActiveHeaders::default();
    let refused = record
        .run(&owner(7, 1), &one(), vault_with(""), &worker)
        .await;
    assert_eq!(refused.expect_err("ended").code, "GrantEnded");
    assert!(worker.log().is_empty());
    assert!(record.state().entries.is_empty());
}

#[tokio::test]
async fn a_worker_refusal_keeps_only_its_code() {
    let echo = |code: &str| Err(Refusal::new(code).with("cause", CANARY));
    for (code, want) in [
        ("DebuggerBusy", "DebuggerBusy"),
        ("OutcomeUnknown", "OutcomeUnknown"),
        (CANARY, "BrowserRefused"),
    ] {
        let worker = FakeWorker::scripted(vec![echo(code)]);
        let record = ActiveHeaders::default();
        let refused = record
            .run(&owner(7, 1), &one(), vault_with(""), &worker)
            .await;
        assert_eq!(refused.expect_err(code), Refusal::new(want));
    }
}

/// Does a capture holding `masks` hide the value?
fn hides(masks: &CaptureMasks) -> bool {
    let raw = Json::object([("status_text", Json::from(CANARY))]);
    let masked = masks.entry(&raw, &mut crate::pages_netcap_redact::Counts::default());
    masked.is_some_and(|m| !m.dumps(false).expect("dumps").contains(CANARY))
}

#[tokio::test]
async fn a_capture_running_at_a_clear_still_masks() {
    let (record, worker) = (ActiveHeaders::default(), FakeWorker::default());
    set(&record, &owner(7, 1), &worker).await;
    let running = record.watch();
    record.end_session(1);
    let while_ending = record.watch();
    record.settle(&worker).await;
    assert!(record.state().entries.is_empty());
    assert!(hides(&running), "the capture that saw the headers");
    assert!(hides(&while_ending), "not confirmed gone when it started");
    assert!(!hides(&record.watch()), "nothing is left to hide");
}

#[tokio::test]
async fn a_capture_learns_of_a_set_made_while_it_runs() {
    let (record, worker) = (Arc::new(ActiveHeaders::default()), FakeWorker::default());
    let running = record.watch();
    drop(record.watch());
    // The masks are in place before the command is sent, so even a set whose
    // reply is lost is hidden.
    let (seen, probe) = (Arc::new(Mutex::new(false)), Arc::clone(&running));
    let out = Arc::clone(&seen);
    *worker.during.lock().expect("during") = Some(Box::new(move || {
        *out.lock().expect("seen") = hides(&probe);
    }));
    set(&record, &owner(7, 1), &worker).await;
    assert!(*seen.lock().expect("seen"));
    assert!(hides(&running));
}

/// The notice of one cleared set, as the reply carries it.
fn told(tab: i64) -> Json {
    json(&format!(
        r#"{{"ok":true,"headers_cleared":[{{"tab":{tab},"origin":"{SITE}"}}]}}"#
    ))
}

fn plain() -> Json {
    json(r#"{"ok":true}"#)
}

/// Sessions 1 and 3 share a grant, so only the session tells them apart.
#[tokio::test]
async fn a_takeover_clears_only_another_sessions_headers() {
    let (record, worker) = (ActiveHeaders::default(), FakeWorker::default());
    set(&record, &owner(7, 1), &worker).await;
    set(&record, &owner(8, 1), &worker).await;
    for (generation, tab, session) in [("gen-1", 7, 1), ("gen-1", 9, 3), ("gen-2", 7, 3)] {
        let taken = record.take_over(generation, tab, session, &worker).await;
        assert_eq!(taken, Ok(()), "{generation} {tab} {session}");
    }
    assert_eq!(live_tabs(&record), [7, 8]);
    assert_eq!(worker.log().len(), 2, "nothing was sent");
    assert_eq!(record.take_over("gen-1", 7, 3, &worker).await, Ok(()));
    assert_eq!(live_tabs(&record), [8]);
    assert_eq!(worker.log()[2..], [(7, 0)]);
    assert_eq!(record.tell(3, plain()), plain(), "another session's notice");
    assert_eq!(record.tell(1, plain()), told(7));
    assert_eq!(record.tell(1, plain()), plain(), "told twice");
}

/// The dropped connection ends the headers of every tab on it, so each session
/// is told of its own; the notice does not say that they were cleared.
#[tokio::test]
async fn an_unconfirmed_takeover_is_refused_and_told_as_such() {
    let lost = |tab: i64| {
        let row = format!(r#"{{"tab":{tab},"origin":"{SITE}","confirmed":false}}"#);
        json(&format!(r#"{{"ok":true,"headers_cleared":[{row}]}}"#))
    };
    for answer in [
        Err(Refusal::new("HeadersFailed")),
        Err(Refusal::new("BrowserDisconnected")),
        Ok(active(1)),
    ] {
        let set_twice = vec![Ok(active(1)), Ok(active(1)), answer];
        let worker = FakeWorker::scripted(set_twice);
        let record = ActiveHeaders::default();
        set(&record, &owner(7, 1), &worker).await;
        set(&record, &owner(8, 2), &worker).await;
        let taken = record.take_over("gen-1", 7, 2, &worker).await;
        assert!(taken.is_err(), "the tab still has them");
        assert_eq!(*worker.dropped.lock().expect("dropped"), ["gen-1"]);
        assert_eq!(record.tell(1, plain()), lost(7));
        assert_eq!(record.tell(2, plain()), lost(8));
        assert_eq!(record.tell(1, plain()), plain(), "told twice");
    }
}

/// Only a takeover owes a notice, not a connection that was lost by itself.
#[tokio::test]
async fn a_connection_lost_without_a_takeover_leaves_no_notice() {
    let (record, worker) = (ActiveHeaders::default(), FakeWorker::default());
    set(&record, &owner(7, 1), &worker).await;
    record.worker_gone("gen-1");
    assert_eq!(record.tell(1, plain()), plain());
}

#[tokio::test]
async fn a_notice_is_told_once() {
    let (record, worker) = (ActiveHeaders::default(), FakeWorker::default());
    set(&record, &owner(7, 1), &worker).await;
    assert_eq!(record.take_over("gen-1", 7, 2, &worker).await, Ok(()));
    assert_eq!(record.tell(1, plain()), told(7));
    assert_eq!(record.tell(1, plain()), plain());
}

#[tokio::test]
async fn a_notice_is_told_to_its_own_session_only() {
    let (record, worker) = (ActiveHeaders::default(), FakeWorker::default());
    set(&record, &owner(7, 1), &worker).await;
    assert_eq!(record.take_over("gen-1", 7, 2, &worker).await, Ok(()));
    assert_eq!(record.tell(2, plain()), plain());
    assert_eq!(record.tell(1, plain()), told(7));
}

/// Others' commands hold the gate for too long: nothing is sent or changed.
#[tokio::test]
async fn a_takeover_that_gets_no_turn_is_refused() {
    let (record, worker) = (ActiveHeaders::default(), FakeWorker::default());
    set(&record, &owner(7, 1), &worker).await;
    let gate = record.gate.lock().await;
    let taking = record.take_over("gen-1", 7, 2, &worker);
    let taken = tokio::time::timeout(std::time::Duration::from_secs(5), taking).await;
    assert!(taken.expect("a bounded wait").is_err());
    drop(gate);
    assert_eq!(live_tabs(&record), [7]);
    assert_eq!(worker.log().len(), 1, "a clear was sent");
    assert!(worker.dropped.lock().expect("dropped").is_empty());
    assert_eq!(record.tell(1, plain()), plain());
}

/// Session ids are not used again, so a notice nobody can hear would stay.
#[tokio::test]
async fn an_ended_session_is_owed_no_notice() {
    let (record, worker) = (Arc::new(ActiveHeaders::default()), FakeWorker::default());
    set(&record, &owner(7, 1), &worker).await;
    assert_eq!(record.take_over("gen-1", 7, 2, &worker).await, Ok(()));
    record.end_session(1);
    assert!(
        record.state().cleared.is_empty(),
        "ended after the takeover"
    );
    set(&record, &owner(7, 3), &worker).await;
    let ender = Arc::clone(&record);
    *worker.during.lock().expect("during") = Some(Box::new(move || {
        ender.end_session(3);
    }));
    assert_eq!(record.take_over("gen-1", 7, 2, &worker).await, Ok(()));
    assert!(record.state().cleared.is_empty(), "ended during it");
}

/// A session's own clear, or a set that failed, is no news to it.
#[tokio::test]
async fn an_own_clear_leaves_no_notice() {
    let answers = vec![Ok(active(1)), Ok(active(0)), Ok(active(1))];
    let worker = FakeWorker::scripted(answers);
    let record = ActiveHeaders::default();
    let who = owner(7, 1);
    set(&record, &who, &worker).await;
    let clear = frame(SITE, &[]);
    let cleared = record.run(&who, &clear, vault_with(""), &worker).await;
    assert!(cleared.is_ok());
    set(&record, &who, &worker).await;
    let busy = Err(Refusal::new("DebuggerBusy"));
    worker.script.lock().expect("script").push_back(busy);
    let failed = record.run(&who, &one(), vault_with(""), &worker).await;
    assert_eq!(failed.expect_err("busy").code, "DebuggerBusy");
    assert!(record.state().entries.is_empty());
    assert_eq!(record.tell(1, plain()), plain());
}

/// A reply at the frame limit goes out whole; the notice is not lost.
#[tokio::test]
async fn a_notice_without_room_waits_for_the_next_reply() {
    let (record, worker) = (ActiveHeaders::default(), FakeWorker::default());
    set(&record, &owner(7, 1), &worker).await;
    assert_eq!(record.take_over("gen-1", 7, 2, &worker).await, Ok(()));
    let full = "x".repeat(crate::frame::MAX_FRAME - 20);
    let full = Json::object([("text", Json::Str(full))]);
    assert!(crate::frame::encode(&full).is_ok());
    assert!(record.tell(1, full.clone()) == full, "the reply changed");
    assert_eq!(record.tell(1, plain()), told(7));
}

/// The values stay masked until the clear is confirmed, and in every capture
/// that saw them until that capture ends.
#[tokio::test]
async fn a_takeover_keeps_the_masks_until_the_clear_is_confirmed() {
    let (record, worker) = (Arc::new(ActiveHeaders::default()), FakeWorker::default());
    set(&record, &owner(7, 1), &worker).await;
    let running = record.watch();
    let (seen, out) = (Arc::new(Mutex::new(false)), Arc::clone(&record));
    let flag = Arc::clone(&seen);
    *worker.during.lock().expect("during") = Some(Box::new(move || {
        *flag.lock().expect("seen") = hides(&out.watch());
    }));
    assert_eq!(record.take_over("gen-1", 7, 2, &worker).await, Ok(()));
    assert!(*seen.lock().expect("seen"), "a capture started meanwhile");
    assert!(hides(&running), "a capture from before the takeover");
}
