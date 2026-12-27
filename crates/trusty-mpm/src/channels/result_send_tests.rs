//! Tests for `result_send` (#13316 S1).
//!
//! Why: each refusal arm is a Fail-Open Check: it must send nothing, write
//! one audit line and never record `posted`. Each test goes red against a
//! decision that skips the arm it names.
//! What: [`result_send`] over a fake [`ResultEnv`] with a real file ledger
//! in a hermetic temp dir; the Slack post through a fake counter or a real
//! `SlackBot::with_base` against a loopback fake Slack.
//! Test: this is the test module.

use std::collections::VecDeque;
use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use trusty_channels::policy::{Channel, ChannelPolicy, MessageKind, PolicySpec, Route, RouteSpec};
use trusty_common::credentials::Secret;

use super::{
    ERROR_CODES, HEADER, ResultEnv, ResultError, SentState, marker, pick_destination, result_send,
    result_text,
};
use crate::channels::result_ledger::{
    LEDGER_VERSION, LedgerRow, LedgerSession, ResultLedger, RowState,
};
use crate::channels::slack_bot::{Posted, SendFailure, SlackBot, retry_after_secs};

const OWNER: &str = "U0OWNER1";

/// A Slack route list: one per `(recipient, kinds)`.
fn routes(spec: &[(&str, Vec<MessageKind>)]) -> Vec<Route> {
    let routes = spec
        .iter()
        .enumerate()
        .map(|(i, (r, kinds))| RouteSpec {
            channel: Channel::Slack,
            name: format!("owner-{i}"),
            recipient: (*r).to_owned(),
            kinds: kinds.clone(),
            rate_limit: None,
        })
        .collect();
    ChannelPolicy::build(PolicySpec {
        rate_limit: None,
        routes,
    })
    .expect("policy builds")
    .routes()
    .to_vec()
}

fn owner_route() -> Route {
    routes(&[(OWNER, vec![MessageKind::Result])]).remove(0)
}

/// The fake env. `ledger_path` is a real file ledger.
struct Fake {
    ledger_path: PathBuf,
    recheck: Result<(), String>,
    ledger_err: bool,
    fail_append: Option<RowState>,
    destination: Result<Route, String>,
    bot_ref: Result<String, String>,
    token: Result<(), String>,
    outcomes: Mutex<VecDeque<Result<Posted, SendFailure>>>,
    bot: Option<SlackBot>,
    audit_err: bool,
    lock_wait: std::time::Duration,
    posts: Mutex<Vec<(String, String)>>,
    audits: Mutex<Vec<(String, String)>>,
}

impl Fake {
    fn new(dir: &Path) -> Self {
        Self {
            ledger_path: dir.join("channels").join("results.jsonl"),
            recheck: Ok(()),
            ledger_err: false,
            fail_append: None,
            destination: Ok(owner_route()),
            bot_ref: Ok("slack".into()),
            token: Ok(()),
            outcomes: Mutex::new(VecDeque::new()),
            bot: None,
            audit_err: false,
            lock_wait: std::time::Duration::from_millis(300),
            posts: Mutex::new(Vec::new()),
            audits: Mutex::new(Vec::new()),
        }
    }

    fn answer(self, outcome: Result<Posted, SendFailure>) -> Self {
        self.outcomes.lock().expect("lock").push_back(outcome);
        self
    }

    fn posts(&self) -> Vec<(String, String)> {
        self.posts.lock().expect("lock").clone()
    }

    fn audits(&self) -> Vec<(String, String)> {
        self.audits.lock().expect("lock").clone()
    }

    fn rows(&self) -> Vec<LedgerRow> {
        // A planted FIFO would block a read; only a regular file has rows.
        if !std::fs::symlink_metadata(&self.ledger_path).is_ok_and(|m| m.is_file()) {
            return Vec::new();
        }
        let Ok(text) = std::fs::read_to_string(&self.ledger_path) else {
            return Vec::new();
        };
        text.lines()
            .map(|l| serde_json::from_str(l).expect("a ledger row"))
            .collect()
    }

    /// Fail-Open Check: no `posted` row exists.
    fn assert_never_posted(&self) {
        assert!(
            self.rows().iter().all(|r| r.state != RowState::Posted),
            "{:?}",
            self.rows()
        );
    }
}

/// A file session whose append of one state fails.
struct Faulty<S> {
    inner: S,
    fail: Option<RowState>,
}

impl<S: LedgerSession> LedgerSession for Faulty<S> {
    fn history(&self, caller: &str, key: &str) -> Vec<LedgerRow> {
        self.inner.history(caller, key)
    }

    fn append(&mut self, row: &LedgerRow) -> Result<(), String> {
        if self.fail == Some(row.state) {
            return Err("injected append failure".into());
        }
        self.inner.append(row)
    }
}

impl ResultEnv for Fake {
    fn recheck(&self) -> Result<(), String> {
        self.recheck.clone()
    }

    fn ledger(&self) -> Result<Box<dyn LedgerSession + '_>, String> {
        if self.ledger_err {
            return Err("injected ledger failure".into());
        }
        let inner = ResultLedger::at(&self.ledger_path)
            .with_lock_wait(self.lock_wait)
            .session()
            .map_err(|e| e.to_string())?;
        Ok(Box::new(Faulty {
            inner,
            fail: self.fail_append,
        }))
    }

    fn destination(&self) -> Result<Route, String> {
        self.destination.clone()
    }

    fn bot_ref(&self) -> Result<String, String> {
        self.bot_ref.clone()
    }

    fn bot_token(&self, _bot_ref: &str) -> Result<Secret<String>, String> {
        self.token
            .clone()
            .map(|()| Secret::new("xoxb-test".to_owned()))
    }

    fn post(
        &self,
        token: &Secret<String>,
        recipient: &str,
        text: &str,
    ) -> Result<Posted, SendFailure> {
        self.posts
            .lock()
            .expect("lock")
            .push((recipient.to_owned(), text.to_owned()));
        if let Some(bot) = &self.bot {
            return bot.post_result(token, recipient, text);
        }
        self.outcomes
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or_else(|| Ok(posted("1700000000.000100")))
    }

    fn audit(&self, to: &str, reason: &'static str) -> Result<(), String> {
        self.audits
            .lock()
            .expect("lock")
            .push((to.to_owned(), reason.to_owned()));
        if self.audit_err {
            return Err("injected audit failure".into());
        }
        Ok(())
    }
}

fn posted(ts: &str) -> Posted {
    Posted {
        channel: "DOWNERDM".into(),
        ts: ts.into(),
    }
}

fn params(key: &str, body: &str) -> Value {
    json!({ "key": key, "label": "Nightly plan", "body": body })
}

fn ta() -> Result<String, String> {
    Ok("ta".to_owned())
}

fn temp() -> tempfile::TempDir {
    crate::test_support::hermetic_temp_dir()
}

/// Assert `got` is refused `code`, with one audit line and no post.
fn assert_refused(fake: &Fake, got: Result<super::ResultSent, ResultError>, code: &str) {
    let err = got.expect_err("refused");
    assert_eq!(err.code(), code, "{err}");
    assert!(
        fake.posts().is_empty(),
        "nothing is sent: {:?}",
        fake.posts()
    );
    let audits = fake.audits();
    assert_eq!(audits.len(), 1, "{audits:?}");
    assert_eq!(audits[0].1, code);
    fake.assert_never_posted();
}

/// 🔴 #13316: the schema is closed; the model cannot name a person,
/// channel or audience.
#[test]
fn a_result_with_a_recipient_field_is_refused() {
    for field in ["recipient", "channel", "audience", "to", "user"] {
        let tmp = temp();
        let fake = Fake::new(tmp.path());
        let mut p = params("inst/task-1", "done");
        p[field] = json!("USOMEONE");
        let err = result_send(&fake, ta(), p);
        assert!(
            matches!(
                &err,
                Err(ResultError::InvalidParams {
                    reason: "schema",
                    ..
                })
            ),
            "{field}: {err:?}"
        );
        assert_refused(&fake, err, "invalid_params");
        assert!(fake.rows().is_empty(), "{field}: no ledger row");
    }
}

/// 🔴 #13316 AC3: a retry with the same key posts once, through a real
/// `SlackBot` against a fake Slack that serves exactly one post.
#[test]
fn a_retry_with_the_same_key_posts_once() {
    let tmp = temp();
    let (base, bodies) = fake_slack(
        1,
        "200 OK",
        "",
        r#"{"ok":true,"channel":"DOWNERDM","ts":"1.5"}"#,
    );
    let mut fake = Fake::new(tmp.path());
    fake.bot = Some(SlackBot::with_base(base));
    let first = result_send(&fake, ta(), params("inst/task-1", "done")).expect("posted");
    assert_eq!(first.state, SentState::Posted);
    assert_eq!(
        (first.channel_id.as_str(), first.ts.as_str()),
        ("DOWNERDM", "1.5")
    );
    let second = result_send(&fake, ta(), params("inst/task-1", "done")).expect("already");
    assert_eq!(second.state, SentState::AlreadyPosted);
    assert_eq!((second.route, second.ts), (first.route, first.ts));
    assert_eq!(fake.posts().len(), 1, "the retry never reaches Slack");
    let bodies = bodies.lock().expect("lock").clone();
    assert_eq!(bodies.len(), 1);
    let sent: Value = serde_json::from_str(&bodies[0]).expect("JSON body");
    assert_eq!(sent["channel"], OWNER, "the policy's route, not a param");
    assert!(sent["text"].as_str().is_some_and(|t| t.starts_with(HEADER)));
    let states: Vec<RowState> = fake.rows().iter().map(|r| r.state).collect();
    assert_eq!(states, [RowState::Pending, RowState::Posted]);
    assert!(fake.audits().is_empty());
}

/// 🔴 #13316: an unproven caller is refused 403 before anything is read or
/// sent, with exactly one audit line.
#[test]
fn an_unproven_caller_is_refused_with_one_audit_line_and_nothing_sent() {
    let tmp = temp();
    let fake = Fake::new(tmp.path());
    let got = result_send(
        &fake,
        Err("path_mismatch: pid 7 runs /bin/sh".into()),
        params("k", "b"),
    );
    let err = got.clone().expect_err("refused");
    assert_eq!(err.status(), 403);
    assert_refused(&fake, got, "caller_unproven");
    assert!(!fake.ledger_path.exists(), "the ledger is not even opened");
}

/// The post-read recheck refuses as `caller_unproven`, before the ledger.
#[test]
fn a_failed_recheck_sends_nothing() {
    let tmp = temp();
    let mut fake = Fake::new(tmp.path());
    fake.recheck = Err("recheck_mismatch: pid 7 now runs /bin/sh".into());
    let got = result_send(&fake, ta(), params("k", "b"));
    assert_refused(&fake, got, "caller_unproven");
    assert!(fake.rows().is_empty());
}

/// 🔴 #13316: mention, broadcast, group and masked-link spans post as
/// literal text, after a fixed header and the key's marker.
#[test]
fn mentions_and_links_are_neutralised() {
    let tmp = temp();
    let fake = Fake::new(tmp.path());
    let body = "hi <@U0BOSS> <!channel> <!here> <!everyone> <!subteam^S0TEAM> \
                <https://evil.example|click> & <#CGENERAL>";
    let p = json!({ "key": "k1", "label": "<!channel> done", "body": body });
    result_send(&fake, ta(), p).expect("posted");
    let (to, text) = fake.posts().remove(0);
    assert_eq!(to, OWNER);
    assert_eq!(
        text.lines().next(),
        Some(format!("{HEADER} {}", marker("k1")).as_str())
    );
    assert!(!text.contains('<') && !text.contains('>'), "{text}");
    for literal in [
        "&lt;@U0BOSS&gt;",
        "&lt;!channel&gt;",
        "&lt;!here&gt;",
        "&lt;!subteam^S0TEAM&gt;",
        "&lt;https://evil.example|click&gt;",
        "&amp;",
    ] {
        assert!(text.contains(literal), "{literal} in {text}");
    }
}

/// 🔴 #13316 AC1: the whole posted text, spelled out: header, marker,
/// escaped label, blank line, escaped body. The label is not in the body.
#[test]
fn the_posted_text_is_header_marker_label_and_body() {
    let tmp = temp();
    let fake = Fake::new(tmp.path());
    let p = json!({
        "key": "inst/task-1",
        "label": "Nightly <plan>",
        "body": "3 files & 2 tests\nall green",
    });
    result_send(&fake, ta(), p).expect("posted");
    let want = "Result from ta (sent by the tm daemon) [R-33f93cac504e]\n\
                Nightly &lt;plan&gt;\n\n\
                3 files &amp; 2 tests\nall green";
    assert_eq!(fake.posts(), [(OWNER.to_owned(), want.to_owned())]);
}

/// The marker is a hash prefix, so the raw key never reaches Slack.
#[test]
fn the_marker_is_a_hash_prefix_not_the_key() {
    let m = marker("inst/secret-task");
    assert_eq!(m.len(), "[R-]".len() + 12, "{m}");
    assert!(m.starts_with("[R-") && m.ends_with(']'));
    assert!(!m.contains("secret"));
    assert_eq!(m, marker("inst/secret-task"), "stable");
    assert_ne!(m, marker("inst/other"));
    assert!(!result_text(&m, "l", "b").contains("secret"));
}

/// The same key with another label or body is refused; nothing reposts.
#[test]
fn the_same_key_with_other_content_is_a_key_conflict() {
    let tmp = temp();
    let fake = Fake::new(tmp.path());
    result_send(&fake, ta(), params("k", "first")).expect("posted");
    let err = result_send(&fake, ta(), params("k", "second")).expect_err("conflict");
    assert_eq!((err.code(), err.status()), ("key_conflict", 409));
    assert_eq!(fake.posts().len(), 1);
    assert_eq!(fake.audits().len(), 1);
}

/// 🔴 #13316 Q6: a `pending` or `unknown` key is never reposted blind; S2's
/// history read resolves it.
#[test]
fn a_pending_or_unknown_key_is_not_reposted() {
    for state in [RowState::Pending, RowState::Unknown] {
        let tmp = temp();
        let fake = Fake::new(tmp.path());
        let mut session = ResultLedger::at(&fake.ledger_path)
            .session()
            .expect("ledger");
        session
            .append(&LedgerRow {
                v: LEDGER_VERSION,
                caller: "ta".into(),
                key: "k".into(),
                hash: super::content_hash("Nightly plan", "b"),
                marker: marker("k"),
                state,
                route: None,
                channel: None,
                ts: None,
                code: None,
                at: "2026-12-11T00:00:00.000Z".into(),
            })
            .expect("seed");
        drop(session);
        let got = result_send(&fake, ta(), params("k", "b"));
        assert!(got.as_ref().is_err_and(|e| e.status() == 502), "{got:?}");
        assert_refused(&fake, got, "send_outcome_unknown");
        assert_eq!(fake.rows().len(), 1, "{state:?}: nothing appended");
    }
}

/// 🔴 Fail-Open Check: every failure before the post sends nothing and
/// records no `posted` row.
#[test]
fn every_pre_post_failure_sends_nothing() {
    type Arm = (&'static str, fn(&mut Fake), &'static str);
    let arms: [Arm; 6] = [
        ("ledger", |f| f.ledger_err = true, "ledger_unavailable"),
        (
            "no route",
            |f| f.destination = Err("no_result_route".into()),
            "policy_refused",
        ),
        (
            "stale",
            |f| f.destination = Err("snapshot_stale".into()),
            "policy_refused",
        ),
        (
            "bot ref",
            |f| f.bot_ref = Err("no bot_ref".into()),
            "no_bot_ref",
        ),
        (
            "user token",
            |f| f.bot_ref = Ok("slack-user".into()),
            "policy_refused",
        ),
        (
            "token",
            |f| f.token = Err("keychain".into()),
            "token_unavailable",
        ),
    ];
    for (name, set, code) in arms {
        let tmp = temp();
        let mut fake = Fake::new(tmp.path());
        set(&mut fake);
        let got = result_send(&fake, ta(), params("k", "b"));
        assert!(got.is_err(), "{name}");
        assert_refused(&fake, got, code);
        assert!(
            fake.rows().is_empty(),
            "{name}: no pending row before a refusal"
        );
    }
}

/// A Slack refusal records `rejected`; a retry with the same key posts.
#[test]
fn a_rejected_post_records_rejected_and_a_retry_posts() {
    let tmp = temp();
    let fake = Fake::new(tmp.path())
        .answer(Err(SendFailure::Rejected("channel_not_found".into())))
        .answer(Ok(posted("2.0")));
    let err = result_send(&fake, ta(), params("k", "b")).expect_err("rejected");
    assert_eq!(err.data()["slack_error"], "channel_not_found");
    assert_eq!(err.data()["retryable"], false);
    fake.assert_never_posted();
    assert_eq!(
        fake.rows().last().map(|r| r.state),
        Some(RowState::Rejected)
    );
    let ok = result_send(&fake, ta(), params("k", "b")).expect("posted on retry");
    assert_eq!(ok.state, SentState::Posted);
    assert_eq!(fake.posts().len(), 2);
}

/// 🔴 #13316: a Slack 429 is `send_rejected`, retryable, with `retry_after_s`.
#[test]
fn a_rate_limited_post_is_retryable_with_retry_after() {
    let tmp = temp();
    let fake = Fake::new(tmp.path()).answer(Err(SendFailure::RateLimited { retry_after_s: 30 }));
    let err = result_send(&fake, ta(), params("k", "b")).expect_err("rate limited");
    assert_eq!(err.code(), "send_rejected");
    assert_eq!(err.data()["retryable"], true);
    assert_eq!(err.data()["retry_after_s"], 30);
    fake.assert_never_posted();
}

/// 🔴 An unknown or unrecorded outcome records `unknown`; a retry does not
/// post again.
#[test]
fn an_unknown_post_records_unknown_and_never_posted() {
    for failure in [
        SendFailure::Unknown("timeout".into()),
        SendFailure::Unrecorded("no_dm_thread".into()),
    ] {
        let tmp = temp();
        let fake = Fake::new(tmp.path()).answer(Err(failure.clone()));
        let err = result_send(&fake, ta(), params("k", "b")).expect_err("unknown");
        assert_eq!(
            (err.code(), err.data()["retryable"].clone()),
            ("send_outcome_unknown", json!(true))
        );
        assert_eq!(
            fake.rows().last().map(|r| r.state),
            Some(RowState::Unknown),
            "{failure:?}"
        );
        let again = result_send(&fake, ta(), params("k", "b")).expect_err("still unknown");
        assert_eq!(again.code(), "send_outcome_unknown");
        assert_eq!(fake.posts().len(), 1, "{failure:?}: never reposted");
        fake.assert_never_posted();
    }
}

/// 🔴 Fail-Open Check: no `pending` row, no post.
#[test]
fn a_failed_pending_write_sends_nothing() {
    let tmp = temp();
    let mut fake = Fake::new(tmp.path());
    fake.fail_append = Some(RowState::Pending);
    let got = result_send(&fake, ta(), params("k", "b"));
    assert_refused(&fake, got, "ledger_unavailable");
}

/// A post whose `posted` row fails still answers posted; the standing
/// `pending` row stops any repost.
#[test]
fn a_failed_posted_write_still_reports_posted_and_never_reposts() {
    let tmp = temp();
    let mut fake = Fake::new(tmp.path());
    fake.fail_append = Some(RowState::Posted);
    let ok = result_send(&fake, ta(), params("k", "b")).expect("posted");
    assert_eq!(ok.state, SentState::Posted);
    fake.fail_append = None;
    let again = result_send(&fake, ta(), params("k", "b")).expect_err("unresolved");
    assert_eq!(again.code(), "send_outcome_unknown");
    assert_eq!(fake.posts().len(), 1);
}

/// The limit is on the final escaped text, and nothing is truncated.
#[test]
fn an_overlong_final_text_is_refused_untruncated() {
    let cases = [
        (
            json!({ "key": "k", "label": "l", "body": "&".repeat(900) }),
            "text_too_long",
        ),
        (
            json!({ "key": "k".repeat(129), "label": "l", "body": "b" }),
            "key_invalid",
        ),
        (
            json!({ "key": "k", "label": "two\nlines", "body": "b" }),
            "label_invalid",
        ),
        (
            json!({ "key": "k", "label": "l".repeat(81), "body": "b" }),
            "label_invalid",
        ),
        (
            json!({ "key": "k", "label": "l", "body": "b".repeat(3501) }),
            "body_invalid",
        ),
        (
            json!({ "key": "", "label": "l", "body": "b" }),
            "key_invalid",
        ),
        (json!({ "key": "k", "label": "l" }), "schema"),
    ];
    for (p, reason) in cases {
        let tmp = temp();
        let fake = Fake::new(tmp.path());
        let got = result_send(&fake, ta(), p);
        let data = got
            .as_ref()
            .map_err(ResultError::data)
            .expect_err("refused");
        assert_eq!(data["reason"], reason, "{data}");
        assert_refused(&fake, got, "invalid_params");
    }
}

/// The `data.error` names are exactly [`ERROR_CODES`].
#[test]
fn every_error_code_is_in_the_closed_set() {
    let all = [
        ResultError::CallerUnproven(String::new()),
        ResultError::InvalidParams {
            reason: "schema",
            detail: String::new(),
        },
        ResultError::KeyConflict(String::new()),
        ResultError::PolicyRefused(String::new()),
        ResultError::NoBotRef(String::new()),
        ResultError::TokenUnavailable(String::new()),
        ResultError::LedgerUnavailable(String::new()),
        ResultError::SendRejected {
            code: String::new(),
            retry_after_s: None,
        },
        ResultError::SendOutcomeUnknown(String::new()),
    ];
    let codes: Vec<&str> = all.iter().map(ResultError::code).collect();
    assert_eq!(codes, ERROR_CODES);
    for e in &all {
        assert_eq!(e.data()["error"], e.code());
    }
}

/// Status, retry advice and detail per arm.
#[test]
fn error_data_names_the_rule_and_retry_advice() {
    let cases = [
        (ResultError::CallerUnproven("x".into()), 403, false),
        (
            ResultError::PolicyRefused("no_result_route".into()),
            403,
            false,
        ),
        (ResultError::KeyConflict("k".into()), 409, false),
        (ResultError::NoBotRef("x".into()), 503, true),
        (ResultError::TokenUnavailable("x".into()), 503, true),
        (ResultError::LedgerUnavailable("x".into()), 503, true),
        (ResultError::SendOutcomeUnknown("x".into()), 502, true),
        (
            ResultError::SendRejected {
                code: "x".into(),
                retry_after_s: None,
            },
            502,
            false,
        ),
    ];
    for (e, status, retryable) in cases {
        assert_eq!(e.status(), status, "{e}");
        assert_eq!(e.data()["retryable"], retryable, "{e}");
    }
    assert_eq!(
        ResultError::PolicyRefused("no_result_route".into()).data()["reason"],
        "no_result_route"
    );
}

/// Exactly one Slack route listing `result`; a question-only route is not it.
#[test]
fn the_destination_is_the_one_result_route() {
    let one = routes(&[
        ("U0OTHER1", vec![MessageKind::Question]),
        (OWNER, vec![MessageKind::Question, MessageKind::Result]),
    ]);
    assert_eq!(
        pick_destination(&one).map(|r| r.recipient().to_owned()),
        Ok(OWNER.to_owned())
    );
    let none = routes(&[(OWNER, vec![MessageKind::Question])]);
    assert_eq!(
        pick_destination(&none).map(|_| ()),
        Err("no_result_route".to_owned())
    );
    let two = routes(&[
        (OWNER, vec![MessageKind::Result]),
        ("U0OTHER1", vec![MessageKind::Result]),
    ]);
    assert_eq!(
        pick_destination(&two).map(|_| ()),
        Err("ambiguous_result_route".to_owned())
    );
}

/// A loopback fake Slack serving `n` requests with one canned answer;
/// returns its base URL and the request bodies it read.
fn fake_slack(
    n: usize,
    status: &'static str,
    headers: &'static str,
    body: &'static str,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&bodies);
    std::thread::spawn(move || {
        for _ in 0..n {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut want = None;
            loop {
                if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    want = Some(end + 4 + len);
                }
                if want.is_some_and(|w| buf.len() >= w) {
                    break;
                }
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(k) => buf.extend_from_slice(&chunk[..k]),
                }
            }
            let start = buf
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .map_or(buf.len(), |e| e + 4);
            seen.lock()
                .expect("lock")
                .push(String::from_utf8_lossy(&buf[start..]).into_owned());
            let reply = format!(
                "HTTP/1.1 {status}\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (base, bodies)
}

mod slack_result_tests {
    use super::*;

    /// 🔴 #13316: the result post sends unfurls and name links off.
    #[test]
    fn the_result_post_turns_every_unfurl_off() {
        let (base, bodies) = fake_slack(
            1,
            "200 OK",
            "",
            r#"{"ok":true,"channel":"DOWNERDM","ts":"9.1"}"#,
        );
        let token = Secret::new("xoxb-test".to_owned());
        let got = SlackBot::with_base(base).post_result(&token, OWNER, "hello");
        assert_eq!(got, Ok(posted("9.1")));
        let sent: Value =
            serde_json::from_str(&bodies.lock().expect("lock")[0]).expect("JSON body");
        assert_eq!(
            sent,
            crate::channels::slack_bot::result_body(OWNER, "hello")
        );
        assert_eq!(sent["unfurl_links"], false);
        assert_eq!(sent["unfurl_media"], false);
        assert_eq!(sent["link_names"], false);
    }

    /// 🔴 #13316: a 429 is `RateLimited` with `Retry-After` clamped to 1..=60.
    #[test]
    fn a_429_reads_retry_after_and_posts_nothing() {
        let (base, _) = fake_slack(1, "429 Too Many Requests", "Retry-After: 120\r\n", "{}");
        let token = Secret::new("xoxb-test".to_owned());
        let got = SlackBot::with_base(base).post_result(&token, OWNER, "hello");
        assert_eq!(got, Err(SendFailure::RateLimited { retry_after_s: 60 }));
        assert_eq!(retry_after_secs(Some("7")), 7);
        assert_eq!(retry_after_secs(Some("0")), 1);
        assert_eq!(retry_after_secs(Some("soon")), 1);
        assert_eq!(retry_after_secs(None), 1);
    }
}

/// Append rows for key `k` with the given states and content `body`, as a
/// same-user writer could.
fn plant(fake: &Fake, states: &[RowState], body: &str) {
    let mut session = ResultLedger::at(&fake.ledger_path)
        .session()
        .expect("ledger");
    for state in states {
        session
            .append(&LedgerRow {
                v: LEDGER_VERSION,
                caller: "ta".into(),
                key: "k".into(),
                hash: super::content_hash("Nightly plan", body),
                marker: marker("k"),
                state: *state,
                route: Some("planted".into()),
                channel: Some("DPLANTED".into()),
                ts: Some("1.0".into()),
                code: None,
                at: "2026-12-11T00:00:00.000Z".into(),
            })
            .expect("plant");
    }
}

/// Make a FIFO at `path`.
fn mkfifo(path: &Path) {
    use std::os::unix::ffi::OsStrExt as _;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("path has no NUL");
    // SAFETY: `c` is a valid NUL-terminated path that outlives the call.
    let rc = unsafe { libc::mkfifo(c.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "mkfifo {}", path.display());
}

/// 🔴 #13316 D7z / D80 (a): a planted row or file can only suppress a post:
/// a `posted` row is final even under a later `rejected` row, a row with
/// other content refuses the key, an unresolved attempt stays unresolved,
/// and a symlink or FIFO at the log or the lock refuses the ledger.
#[test]
fn a_planted_row_can_only_suppress_a_post() {
    use RowState::{Pending as Pe, Posted as Po, Rejected as Re, Unknown as Un};
    let cases: [(&[RowState], &str, &str); 5] = [
        (&[Po], "b", "already_posted"),
        (&[Pe], "other body", "key_conflict"),
        (&[Pe, Po, Re], "b", "already_posted"),
        (&[Po, Pe, Re], "b", "already_posted"),
        (&[Pe, Un, Re], "b", "send_outcome_unknown"),
    ];
    for (rows, body, want) in cases {
        let tmp = temp();
        let fake = Fake::new(tmp.path());
        plant(&fake, rows, body);
        let before = fake.rows().len();
        let got = result_send(&fake, ta(), params("k", "b"));
        match got {
            Ok(sent) => {
                assert_eq!(want, "already_posted", "{rows:?}");
                assert_eq!(sent.state, SentState::AlreadyPosted, "{rows:?}");
                assert_eq!(sent.channel_id, "DPLANTED", "{rows:?}");
            }
            Err(e) => assert_eq!(e.code(), want, "{rows:?}"),
        }
        assert!(fake.posts().is_empty(), "{rows:?}: nothing is sent");
        assert_eq!(fake.rows().len(), before, "{rows:?}: nothing appended");
    }
    for name in ["results.jsonl", "results.jsonl.lock"] {
        for fifo in [false, true] {
            let tmp = temp();
            let fake = Fake::new(tmp.path());
            let dir = fake.ledger_path.parent().expect("dir").to_path_buf();
            std::fs::create_dir_all(&dir).expect("dir");
            let at = dir.join(name);
            if fifo {
                mkfifo(&at);
            } else {
                let target = tmp.path().join("elsewhere");
                std::fs::write(&target, "").expect("target");
                std::os::unix::fs::symlink(&target, &at).expect("symlink");
            }
            let got = result_send(&fake, ta(), params("k", "b"));
            assert!(got.is_err(), "{name} fifo={fifo}");
            assert_refused(&fake, got, "ledger_unavailable");
        }
    }
}

/// 🔴 Fail-Open Check: a Slack refusal whose `rejected` row fails to write
/// leaves the `pending` row standing, so a retry never reposts.
#[test]
fn a_failed_rejected_write_keeps_the_key_unresolved() {
    let tmp = temp();
    let mut fake =
        Fake::new(tmp.path()).answer(Err(SendFailure::Rejected("channel_not_found".into())));
    fake.fail_append = Some(RowState::Rejected);
    let err = result_send(&fake, ta(), params("k", "b")).expect_err("rejected");
    assert_eq!(err.code(), "send_rejected");
    let states: Vec<RowState> = fake.rows().iter().map(|r| r.state).collect();
    assert_eq!(states, [RowState::Pending]);
    fake.fail_append = None;
    let again = result_send(&fake, ta(), params("k", "b")).expect_err("unresolved");
    assert_eq!(again.code(), "send_outcome_unknown");
    assert_eq!(fake.posts().len(), 1, "never reposted");
    fake.assert_never_posted();
}

/// 🔴 Fail-Open Check: an audit write failure is logged; the refusal stands
/// and nothing is sent.
#[test]
fn an_audit_write_failure_still_refuses_and_sends_nothing() {
    let tmp = temp();
    let mut fake = Fake::new(tmp.path());
    fake.audit_err = true;
    fake.destination = Err("no_result_route".into());
    let got = result_send(&fake, ta(), params("k", "b"));
    assert_refused(&fake, got, "policy_refused");
    assert!(fake.rows().is_empty());
}

/// 🔴 A real ledger failure (the lock held past the wait) reaches
/// `result_send` as `ledger_unavailable`, with nothing sent.
#[test]
fn a_held_ledger_lock_refuses_and_sends_nothing() {
    let tmp = temp();
    let fake = Fake::new(tmp.path());
    let _held = ResultLedger::at(&fake.ledger_path).session().expect("held");
    let got = result_send(&fake, ta(), params("k", "b"));
    let err = got.clone().expect_err("refused");
    assert!(err.to_string().contains("lock not taken"), "{err}");
    assert_refused(&fake, got, "ledger_unavailable");
}

/// 🔴 Two concurrent sends of one key post once: the lock serialises them
/// and the second sees the first's `posted` row.
#[test]
fn two_concurrent_sends_of_one_key_post_once() {
    let tmp = temp();
    let mut fake = Fake::new(tmp.path());
    fake.lock_wait = std::time::Duration::from_secs(15);
    let results: Vec<_> = std::thread::scope(|scope| {
        let a = scope.spawn(|| result_send(&fake, ta(), params("k", "b")));
        let b = scope.spawn(|| result_send(&fake, ta(), params("k", "b")));
        [a, b].map(|h| h.join().expect("join")).to_vec()
    });
    let mut states: Vec<SentState> = results
        .into_iter()
        .map(|r| r.expect("both succeed").state)
        .collect();
    states.sort_by_key(|s| matches!(s, SentState::AlreadyPosted));
    assert_eq!(states, [SentState::Posted, SentState::AlreadyPosted]);
    assert_eq!(fake.posts().len(), 1);
}
