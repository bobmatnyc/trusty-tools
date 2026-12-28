//! The Slack look of a check (#12800), against a loopback Slack behind the
//! real `slack-mcp` handlers.
//!
//! Every id, name and text is invented; no test leaves this machine.
//! Test: this file IS the test.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use axum::extract::{Query, State};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde_json::{Value, json};
use trusty_channels::slack::api::client::BaseClient;
use trusty_channels::slack::server::{AppState, handle_message};

use super::utc;
use crate::ask::slack_channels::SlackReadScope;
use crate::plan::check::{CheckSpec, CheckState};
use crate::plan::check_slack::{
    Fault, MAX_HISTORY_PAGES, MAX_ITEMS, READ_TIME, SlackLook, SlackSource, answer_of,
    history_call, list_call, look,
};
use crate::plan::check_slack_mark::{ChannelState, slack_ts};
use crate::plan::store::RunState;

const CREATED: &str = "2027-01-01T00:00:00Z";
const SLOT1: &str = "2027-01-01T00:15:00Z";
const SLOT2: &str = "2027-01-01T00:30:00Z";
const SLOT3: &str = "2027-01-01T00:45:00Z";

/// How the fake Slack refuses a call.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Refuse {
    Http429,
    Slug(&'static str),
}

/// The fake workspace.
#[derive(Default)]
pub(super) struct World {
    pub(super) channels: Vec<Value>,
    pub(super) messages: BTreeMap<String, Vec<Value>>,
    /// By channel id, or by method name.
    pub(super) refuse: BTreeMap<String, Refuse>,
    /// `<method>` or `<method> <channel>` of every request.
    pub(super) calls: Vec<String>,
    /// The `oldest` of every history request; empty when there was none.
    pub(super) oldest: Vec<String>,
}

type Shared = Arc<Mutex<World>>;

/// A loopback Slack.
#[derive(Clone)]
pub(super) struct FakeSlack {
    url: String,
    world: Shared,
}

/// Slack's answer: history is newest first, after `oldest`, in pages.
async fn answer(
    State(world): State<Shared>,
    uri: Uri,
    Query(query): Query<BTreeMap<String, String>>,
) -> Response {
    let mut world = world.lock().expect("world");
    let method = uri.path().trim_start_matches('/').to_string();
    let of = |key: &str| query.get(key).cloned().unwrap_or_default();
    let channel = of("channel");
    world
        .calls
        .push(format!("{method} {channel}").trim_end().to_string());
    if method == "conversations.history" {
        world.oldest.push(of("oldest"));
    }
    let refused = world.refuse.get(&method).or(world.refuse.get(&channel));
    match refused {
        Some(Refuse::Http429) => {
            let wait = [("retry-after", "30")];
            return (StatusCode::TOO_MANY_REQUESTS, wait, "").into_response();
        }
        Some(Refuse::Slug(slug)) => {
            return Json(json!({ "ok": false, "error": slug })).into_response();
        }
        None => {}
    }
    let body = match method.as_str() {
        "auth.test" => json!({ "ok": true, "user_id": "U7", "bot_id": "B7" }),
        "conversations.list" => json!({ "ok": true, "channels": world.channels }),
        "conversations.history" => {
            let mut found: Vec<Value> = world.messages.get(&channel).cloned().unwrap_or_default();
            // Every time in these tests has the same number of digits.
            found.retain(|m| m["ts"].as_str() > Some(of("oldest").as_str()));
            found.sort_by_key(|m| std::cmp::Reverse(m["ts"].to_string()));
            let from: usize = of("cursor").parse().unwrap_or(0);
            let limit: usize = of("limit").parse().expect("a limit");
            let more = found.len() > from + limit;
            let page: Vec<Value> = found.into_iter().skip(from).take(limit).collect();
            let next = match more {
                true => (from + limit).to_string(),
                false => String::new(),
            };
            json!({ "ok": true, "messages": page, "has_more": more,
                    "response_metadata": { "next_cursor": next } })
        }
        _ => json!({ "ok": false, "error": "unknown_method" }),
    };
    Json(body).into_response()
}

impl FakeSlack {
    pub(super) async fn start() -> Self {
        let world = Shared::default();
        let app = Router::new()
            .fallback(answer)
            .with_state(Arc::clone(&world));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
        Self { url, world }
    }

    pub(super) fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().expect("world")
    }

    /// Joined channels `ids`, each named after its id.
    pub(super) fn joined(&self, ids: &[&str]) {
        for id in ids {
            self.channel(json!({ "id": id, "name": format!("name-{id}"), "is_member": true }));
        }
    }

    pub(super) fn channel(&self, channel: Value) {
        let mut world = self.world();
        world.channels.retain(|c| c["id"] != channel["id"]);
        world.channels.push(channel);
    }

    /// One message of member `U1` in `channel`, written at `at`.
    pub(super) fn says(&self, channel: &str, at: &str, text: &str) {
        self.posts(channel, at, json!({ "user": "U1", "text": text }));
    }

    pub(super) fn posts(&self, channel: &str, at: &str, mut message: Value) {
        message["type"] = json!("message");
        message["ts"] = json!(slack_ts(utc(at)));
        let mut world = self.world();
        let messages = world.messages.entry(channel.to_string()).or_default();
        messages.push(message);
    }

    /// The channels asked for since the last call of this, in order.
    pub(super) fn read(&self) -> Vec<String> {
        let calls = std::mem::take(&mut self.world().calls);
        let read = calls
            .iter()
            .filter_map(|c| c.strip_prefix("conversations.history "));
        read.map(str::to_string).collect()
    }

    /// A new connection, as the check opens for every look.
    pub(super) fn source(&self) -> Stub {
        let client = BaseClient::with_endpoint(self.url.clone(), Some("test-token".to_string()))
            .expect("client")
            .with_read_details(true)
            .with_no_rate_limit_retry(true);
        Stub(AppState {
            client: Arc::new(client),
        })
    }
}

/// The real handlers of `slack-mcp`, without its process.
pub(super) struct Stub(AppState);

impl Stub {
    async fn call(&self, (tool, args): (&'static str, Value)) -> Result<Value, Fault> {
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                              "params": { "name": tool, "arguments": args } });
        let reply = handle_message(self.0.clone(), request).await;
        // As the MCP client words it; it drops the error's data.
        answer_of(match reply.get("error") {
            Some(e) => Err(format!(
                "JSON-RPC error {}: {}",
                e["code"],
                e["message"].as_str().expect("message")
            )),
            None => Ok(reply),
        })
    }
}

#[async_trait]
impl SlackSource for Stub {
    async fn list(&self, cursor: Option<&str>) -> Result<Value, Fault> {
        self.call(list_call(cursor)).await
    }

    async fn history(
        &self,
        channel: &str,
        oldest: &str,
        cursor: Option<&str>,
    ) -> Result<Value, Fault> {
        self.call(history_call(channel, oldest, cursor)).await
    }

    fn pace(&self) -> Duration {
        Duration::ZERO
    }
}

fn spec(exclude: &[&str]) -> CheckSpec {
    let ids = exclude.iter().map(|id| id.to_string()).collect();
    CheckSpec::slack(ids).expect("spec")
}

fn new_state() -> CheckState {
    CheckState::new(utc(CREATED))
}

async fn see(slack: &FakeSlack, held: &CheckState, now: &str) -> Result<SlackLook, String> {
    let all = SlackReadScope::Unrestricted;
    look(&slack.source(), &all, &spec(&[]), held, None, utc(now)).await
}

/// One look whose items were reported.
async fn done(slack: &FakeSlack, held: &mut CheckState, now: &str) -> SlackLook {
    let found = see(slack, held, now).await.expect("look");
    held.settle(utc(now), RunState::Done, None, None, Some(&found.note));
    found
}

fn texts(found: &SlackLook) -> Vec<&str> {
    found.items.iter().map(|i| i.text.as_str()).collect()
}

/// Acceptance 1: joined channels are read; a channel the connection has not
/// joined, and one Slack does not say it of, get no history call. The unknown
/// one is named as not read.
#[tokio::test]
async fn joined_channels_only_are_read() {
    let slack = FakeSlack::start().await;
    slack.joined(&["C1", "C2"]);
    slack.channel(json!({ "id": "C3", "name": "other", "is_member": false }));
    slack.channel(json!({ "id": "C4", "name": "unsaid" }));
    slack.says("C2", "2027-01-01T00:05:00Z", "hello");
    slack.says("C4", "2027-01-01T00:05:00Z", "unseen");
    let mut held = new_state();
    let found = done(&slack, &mut held, SLOT1).await;
    assert_eq!(texts(&found), ["hello"]);
    assert_eq!(slack.read(), ["C1", "C2"]);
    let gap = found.note.gap.expect("a gap");
    assert!(gap.starts_with("1 channel(s) not read"), "{gap}");
    let mark = held.slack.expect("mark");
    let ids: Vec<&String> = mark.channels.keys().collect();
    assert_eq!(ids, ["C1", "C2", "C4"]);
    assert_eq!(mark.channels["C4"].state, ChannelState::Unknown);
    let kept = Some(slack_ts(utc(CREATED)));
    assert_eq!(mark.channels["C4"].ts, kept, "its position is kept");
}

/// Acceptance 2: every history call of the first look names the check's
/// creation as `oldest`; an older message is not reported.
#[tokio::test]
async fn the_first_look_starts_at_the_creation() {
    let slack = FakeSlack::start().await;
    slack.joined(&["C1", "C2"]);
    slack.says("C1", "2026-12-31T23:59:59Z", "old");
    slack.says("C1", "2027-01-01T00:00:01Z", "new");
    let found = see(&slack, &new_state(), SLOT1).await.expect("look");
    assert_eq!(texts(&found), ["new"]);
    let start = slack_ts(utc(CREATED));
    assert_eq!(slack.world().oldest, [start.clone(), start]);
    assert_eq!(found.note.gap, None);
}

/// Acceptance 5: what was written in a channel before it is first listed as
/// joined is not reported; what comes after is.
#[tokio::test]
async fn a_newly_joined_channel_starts_when_it_is_first_listed() {
    let slack = FakeSlack::start().await;
    slack.joined(&["C1"]);
    let mut held = new_state();
    done(&slack, &mut held, SLOT1).await;
    slack.joined(&["C2"]);
    slack.says("C2", "2027-01-01T00:20:00Z", "before the join");
    assert!(texts(&done(&slack, &mut held, SLOT2).await).is_empty());
    slack.says("C2", "2027-01-01T00:40:00Z", "after the join");
    let found = done(&slack, &mut held, SLOT3).await;
    assert_eq!(texts(&found), ["after the join"]);
}

/// Acceptance 6: a channel that was left, archived or excluded gets no history
/// call; taken back, it reports nothing from the time in between.
#[tokio::test]
async fn a_left_archived_or_excluded_channel_is_not_read_and_starts_anew() {
    let slack = FakeSlack::start().await;
    slack.joined(&["C1", "C2", "C3", "C4"]);
    let mut held = new_state();
    done(&slack, &mut held, SLOT1).await;
    assert_eq!(slack.read(), ["C1", "C2", "C3", "C4"]);

    slack.channel(json!({ "id": "C2", "name": "left", "is_member": false }));
    slack.channel(json!({ "id": "C3", "name": "a", "is_member": true, "is_archived": true }));
    for id in ["C2", "C3", "C4"] {
        slack.says(id, "2027-01-01T00:20:00Z", "in between");
    }
    let all = SlackReadScope::Unrestricted;
    let without = spec(&["C4"]);
    let found = look(&slack.source(), &all, &without, &held, None, utc(SLOT2)).await;
    let found = found.expect("look");
    assert!(found.items.is_empty());
    assert_eq!(slack.read(), ["C1"]);
    held.settle(utc(SLOT2), RunState::Done, None, None, Some(&found.note));
    let mark = held.slack.as_ref().expect("mark");
    assert_eq!(mark.channels["C4"].state, ChannelState::Excluded);
    assert_eq!(mark.channels.len(), 2, "no position for C2 and C3");

    slack.joined(&["C2", "C3", "C4"]);
    let found = done(&slack, &mut held, SLOT3).await;
    assert!(found.items.is_empty(), "{:?}", found.items);
    assert_eq!(slack.read(), ["C1", "C2", "C3", "C4"]);
}

/// Acceptance 7: the connection's own posts, Slack's service messages and
/// thread replies are dropped and passed; another bot's post, a message sent
/// to the channel from a thread and an unknown subtype are reported.
#[tokio::test]
async fn own_and_service_messages_are_dropped() {
    let slack = FakeSlack::start().await;
    slack.joined(&["C1"]);
    let parent = "1700000000.000100";
    for (minute, message) in [
        (1, json!({ "user": "U7", "text": "own user" })),
        (
            2,
            json!({ "bot_id": "B7", "subtype": "bot_message", "text": "own bot" }),
        ),
        (
            3,
            json!({ "user": "U1", "subtype": "channel_join", "text": "joined" }),
        ),
        (
            4,
            json!({ "user": "U1", "subtype": "channel_topic", "text": "topic" }),
        ),
        (
            5,
            json!({ "user": "U1", "thread_ts": parent, "text": "reply" }),
        ),
        (
            6,
            json!({ "bot_id": "B9", "subtype": "bot_message", "text": "other bot" }),
        ),
        (
            7,
            json!({ "user": "U1", "thread_ts": parent, "subtype": "thread_broadcast",
                    "text": "sent to all" }),
        ),
        (
            8,
            json!({ "user": "U1", "subtype": "something_new", "text": "new kind" }),
        ),
        (9, json!({ "user": "U7", "text": "own again" })),
    ] {
        slack.posts("C1", &format!("2027-01-01T00:0{minute}:00Z"), message);
    }
    let mut held = new_state();
    let found = done(&slack, &mut held, SLOT1).await;
    assert_eq!(texts(&found), ["other bot", "sent to all", "new kind"]);
    assert_eq!(found.items[0].author, "B9");
    let ts = held.slack.expect("mark").channels["C1"].ts.clone();
    assert_eq!(ts, Some(slack_ts(utc("2027-01-01T00:09:00Z"))));
}

/// Acceptance 8: a rate limit on the seventh channel, in either of Slack's
/// two forms, keeps the six results, is named, moves no position of an unread
/// channel, and the next look begins with the seventh.
#[tokio::test]
async fn a_rate_limit_keeps_what_was_read_and_the_next_look_goes_on() {
    for refuse in [Refuse::Http429, Refuse::Slug("ratelimited")] {
        let slack = FakeSlack::start().await;
        let ids = ["C1", "C2", "C3", "C4", "C5", "C6", "C7", "C8"];
        slack.joined(&ids);
        for id in ids {
            slack.says(id, "2027-01-01T00:05:00Z", id);
        }
        slack.world().refuse.insert("C7".to_string(), refuse);
        let mut held = new_state();
        let found = done(&slack, &mut held, SLOT1).await;
        assert_eq!(texts(&found), ids[..6], "{refuse:?}");
        assert_eq!(slack.read(), ids[..7], "C8 is not asked for");
        let gap = held.gap.clone().expect("a gap");
        assert!(
            gap.contains("2 channel(s)") && gap.contains("rate limit"),
            "{gap}"
        );

        slack.world().refuse.clear();
        let found = done(&slack, &mut held, SLOT2).await;
        assert_eq!(texts(&found), ["C7", "C8"], "{refuse:?}");
        assert_eq!(slack.read()[0], "C7");
        assert_eq!(held.gap, None);
        assert_eq!(held.slack.expect("mark").next, None);
    }
}

/// Acceptance 9 and 10: only three read methods reach Slack; a direct message,
/// a group message and one known by its name alone are never read.
#[tokio::test]
async fn only_reads_reach_slack_and_no_direct_message_does() {
    let slack = FakeSlack::start().await;
    slack.joined(&["C1"]);
    for direct in [
        json!({ "id": "D1", "is_im": true, "is_member": true }),
        json!({ "id": "G1", "name": "team", "is_mpim": true, "is_member": true }),
        json!({ "id": "C9", "name": "mpdm-a--b-1", "is_member": true }),
    ] {
        slack.channel(direct);
    }
    for id in ["C1", "D1", "G1", "C9"] {
        slack.says(id, "2027-01-01T00:05:00Z", id);
    }
    let mut held = new_state();
    assert_eq!(texts(&done(&slack, &mut held, SLOT1).await), ["C1"]);
    let mut calls = slack.world().calls.clone();
    calls.sort();
    let want = [
        "auth.test",
        "conversations.history C1",
        "conversations.list",
    ];
    assert_eq!(calls, want);
    assert_eq!(held.slack.expect("mark").channels.len(), 1);
}

/// Error arm: without `groups:read`, or with any other refusal of the list or
/// of the identity, the look fails; it is never "nothing new".
#[tokio::test]
async fn a_missing_scope_fails_the_look() {
    for (method, refuse, why) in [
        (
            "conversations.list",
            Refuse::Slug("missing_scope"),
            "groups:read",
        ),
        ("conversations.list", Refuse::Http429, "rate limit"),
        (
            "conversations.list",
            Refuse::Slug("rate_limited"),
            "rate limit",
        ),
        (
            "auth.test",
            Refuse::Slug("fatal_error"),
            "Slack error fatal_error",
        ),
        (
            "conversations.history",
            Refuse::Slug("invalid_auth"),
            "sign-in",
        ),
        ("conversations.history", Refuse::Http429, "rate limit"),
    ] {
        let slack = FakeSlack::start().await;
        slack.joined(&["C1"]);
        slack.world().refuse.insert(method.to_string(), refuse);
        let said = see(&slack, &new_state(), SLOT1).await.expect_err(method);
        assert!(said.contains(why), "{method} {refuse:?}: {said}");
    }
}

/// Error arm: one channel that fails keeps its position and is named; the
/// others are reported, and its messages come once it can be read.
#[tokio::test]
async fn a_failed_channel_keeps_its_position() {
    let slack = FakeSlack::start().await;
    slack.joined(&["C1", "C2"]);
    slack.says("C1", "2027-01-01T00:05:00Z", "waits");
    slack.says("C2", "2027-01-01T00:05:00Z", "comes");
    let refuse = Refuse::Slug("channel_not_found");
    slack.world().refuse.insert("C1".to_string(), refuse);
    let mut held = new_state();
    let found = done(&slack, &mut held, SLOT1).await;
    assert_eq!(texts(&found), ["comes"]);
    let gap = held.gap.clone().expect("a gap");
    assert_eq!(
        gap,
        "1 channel(s) could not be read: Slack error channel_not_found"
    );
    slack.world().refuse.clear();
    assert_eq!(texts(&done(&slack, &mut held, SLOT2).await), ["waits"]);
}

/// Error arm: more new messages than the page limit fail that channel alone,
/// and nothing of it is reported or passed.
#[tokio::test]
async fn a_channel_past_the_page_limit_fails_alone() {
    let slack = FakeSlack::start().await;
    slack.joined(&["C1", "C2"]);
    let start = utc(CREATED).timestamp();
    let many: Vec<Value> = (1..=MAX_HISTORY_PAGES * 200 + 1)
        .map(|n| json!({ "user": "U1", "text": "x", "ts": format!("{start}.{n:06}") }))
        .collect();
    slack.world().messages.insert("C1".to_string(), many);
    slack.says("C2", "2027-01-01T00:05:00Z", "comes");
    let mut held = new_state();
    let found = done(&slack, &mut held, SLOT1).await;
    assert_eq!(texts(&found), ["comes"]);
    assert!(held.gap.expect("gap").contains("too many new messages"));
    let ts = held.slack.expect("mark").channels["C1"].ts.clone();
    assert_eq!(ts, Some(slack_ts(utc(CREATED))));
    assert_eq!(slack.read().len(), MAX_HISTORY_PAGES + 1);
}

/// Error arm: over the item cap the position stops before the first message
/// not carried; the rest comes next, each message once.
#[tokio::test]
async fn more_than_one_report_holds_comes_in_the_next_ones() {
    let slack = FakeSlack::start().await;
    slack.joined(&["C1", "C2"]);
    for n in 0..MAX_ITEMS + 5 {
        slack.says("C1", &format!("2027-01-01T00:05:{n:02}Z"), &format!("a{n}"));
    }
    slack.says("C2", "2027-01-01T00:06:00Z", "b");
    let mut held = new_state();
    let mut seen = Vec::new();
    for (now, count) in [(SLOT1, MAX_ITEMS), (SLOT2, 6), (SLOT3, 0)] {
        let found = done(&slack, &mut held, now).await;
        assert_eq!(found.items.len(), count, "{now}");
        assert_eq!(found.note.gap.is_some(), now == SLOT1, "{now}");
        seen.extend(found.items.into_iter().map(|i| i.text));
    }
    seen.sort();
    let mut want: Vec<String> = (0..MAX_ITEMS + 5).map(|n| format!("a{n}")).collect();
    want.push("b".to_string());
    want.sort();
    assert_eq!(seen, want);
}

/// A resume looks back one day at most, for a channel's own position too.
#[tokio::test]
async fn a_resumed_look_goes_back_one_day_at_most() {
    let slack = FakeSlack::start().await;
    slack.joined(&["C1"]);
    slack.says("C1", "2027-01-02T00:00:00Z", "two days ago");
    slack.says("C1", "2027-01-03T12:00:00Z", "last night");
    let all = SlackReadScope::Unrestricted;
    let resumed = Some(utc("2027-01-04T00:00:00Z"));
    let now = utc("2027-01-04T00:15:00Z");
    let found = look(
        &slack.source(),
        &all,
        &spec(&[]),
        &new_state(),
        resumed,
        now,
    )
    .await;
    assert_eq!(texts(&found.expect("look")), ["last night"]);
}

/// A Slack without a wire: `C2` never answers.
struct HangsOnC2;

#[async_trait]
impl SlackSource for HangsOnC2 {
    async fn list(&self, _cursor: Option<&str>) -> Result<Value, Fault> {
        let row = |id: &str| json!({ "id": id, "name": id, "is_member": true });
        let channels = [row("C1"), row("C2"), row("C3")];
        Ok(json!({ "self": { "user_id": "U7" }, "channels": channels }))
    }

    async fn history(
        &self,
        channel: &str,
        _oldest: &str,
        _cursor: Option<&str>,
    ) -> Result<Value, Fault> {
        if channel == "C2" {
            std::future::pending::<()>().await;
        }
        let ts = slack_ts(utc("2027-01-01T00:05:00Z"));
        Ok(json!({ "messages": [{ "user": "U1", "ts": ts, "text": channel }] }))
    }
}

/// Error arm: a channel that never answers ends the reading in time; what was
/// read is kept, and the next look begins behind that channel.
#[tokio::test(start_paused = true)]
async fn a_slow_channel_keeps_what_the_others_gave() {
    let mut held = new_state();
    let all = SlackReadScope::Unrestricted;
    let began = tokio::time::Instant::now();
    let found = look(&HangsOnC2, &all, &spec(&[]), &held, None, utc(SLOT1)).await;
    let found = found.expect("look");
    assert!(began.elapsed() < READ_TIME + Duration::from_secs(1));
    assert_eq!(texts(&found), ["C1"]);
    let gap = found.note.gap.clone().expect("a gap");
    assert!(
        gap.contains("2 channel(s)") && gap.contains("time limit"),
        "{gap}"
    );
    held.settle(utc(SLOT1), RunState::Done, None, None, Some(&found.note));
    let found = look(&HangsOnC2, &all, &spec(&[]), &held, None, utc(SLOT2)).await;
    assert_eq!(texts(&found.expect("look")), ["C3"], "C1 has nothing new");
}

/// A fault says which kind it is, by the code or by Slack's slug, and never
/// repeats the text of the error or of an answer.
#[test]
fn a_failed_call_is_named_without_its_text() {
    let slack = |slug: &str| Fault::Slack(slug.to_string());
    for (text, want) in [
        ("JSON-RPC error -32029: anything", Fault::RateLimited),
        (
            "JSON-RPC error -32603: Slack API error: ratelimited",
            Fault::RateLimited,
        ),
        (
            "JSON-RPC error -32603: Slack API error: missing_scope",
            Fault::MissingScope,
        ),
        (
            "JSON-RPC error -32603: Slack API error: channel_not_found (as @sample)",
            slack("channel_not_found"),
        ),
        (
            "JSON-RPC error -32603: Slack API error: SECRET",
            Fault::Unexpected,
        ),
        ("MCP request timed out SECRET", Fault::Unexpected),
    ] {
        let got = answer_of(Err(text.to_string())).expect_err(text);
        assert_eq!(got, want, "{text}");
        assert!(!got.to_string().contains("SECRET"), "{got}");
    }
    let in_band = json!({ "isError": true,
        "content": [{ "type": "text", "text": "Slack API error: ratelimited" }] });
    assert_eq!(answer_of(Ok(in_band)), Err(Fault::RateLimited));
    let odd = json!({ "content": [{ "type": "text", "text": "SECRET" }] });
    assert_eq!(answer_of(Ok(odd)), Err(Fault::Unexpected));
}

/// Why: a check runs with nobody watching, so its Slack connection must only
/// read. The server it starts also has tools that post, react and change
/// canvases; none of them may be reachable from the check code.
/// What: the two calls name the two reads. No other tool of the real
/// `slack-mcp` is named in the check code, the client is called at one place,
/// that place gets only the two calls, and [`SlackSource`] has no third one.
/// Test: itself.
#[tokio::test]
async fn a_check_can_reach_only_the_two_slack_reads() {
    const READS: [&str; 2] = ["slack_list_channels", "slack_read_channel"];
    assert_eq!([list_call(None).0, history_call("C1", "0", None).0], READS);

    let code = |source: &str| -> String {
        let lines = source.lines().map(str::trim);
        lines.filter(|l| !l.starts_with("//")).collect()
    };
    let look = code(include_str!("../check_slack.rs"));
    let live = code(include_str!("../check_slack_live.rs"));
    let files = [
        look.clone(),
        live.clone(),
        code(include_str!("../check_slack_home.rs")),
        code(include_str!("../check_slack_mark.rs")),
        code(include_str!("../check_slack_tick.rs")),
        code(include_str!("../check_live.rs")),
        code(include_str!("../check_tick.rs")),
    ];

    let client = BaseClient::with_endpoint("http://127.0.0.1:9", None).expect("client");
    let state = AppState {
        client: Arc::new(client),
    };
    let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
    let listed = handle_message(state, request).await;
    let tools = listed["tools"].as_array().expect("tools");
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    for known in READS.iter().chain(&["slack_send_message"]) {
        assert!(names.contains(known), "{known} is not in {names:?}");
    }
    for name in names.iter().filter(|n| !READS.contains(n)) {
        let named = files.iter().any(|f| f.contains(&format!("\"{name}\"")));
        assert!(!named, "the check code names {name}");
    }

    // The one door to the client, and what goes through it.
    let count = |source: &str, part: &str| source.matches(part).count();
    assert_eq!(count(&live, "call_tool"), 1);
    assert_eq!(count(&live, ".call_tool(tool, args)"), 1);
    assert_eq!(count(&live, "connected.client"), 1);
    assert_eq!(count(&live, "self.call("), 2);
    assert_eq!(count(&live, "self.call(list_call("), 1);
    assert_eq!(count(&live, "self.call(history_call("), 1);
    for file in files.iter().filter(|f| **f != live) {
        for route in ["call_tool", "StdioMcpClient", "connect_within"] {
            assert!(!file.contains(route), "{route} outside check_slack_live.rs");
        }
    }
    let source = look.split_once("pub trait SlackSource").expect("trait").1;
    let body = source.split_once("}}").expect("the end of the trait").0;
    let of = |name: &str| count(body, name);
    assert_eq!(
        [of("fn "), of("fn list("), of("fn history("), of("fn pace(")],
        [3, 1, 1, 1]
    );
}
