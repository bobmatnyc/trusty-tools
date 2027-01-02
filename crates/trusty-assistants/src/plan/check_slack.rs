//! The Slack look of a check: which top-level messages are new in the joined
//! channels since the last one that was reported (#12800).
//!
//! Why: plain code decides whether there is anything to tell the model. It
//! must miss no message, repeat none that was reported, change nothing in
//! Slack, and say so when it could not read everything.
//! What: [`SlackSource`] lists channels and reads one channel's history and
//! has no other operation. [`look`] reads the complete channel list, then
//! every joined channel that is neither excluded nor outside the home's
//! `[slack_read]` list, one after the other from its own position. A direct or
//! group message ([`is_dm_entry`]) is never asked for.
//!
//! Which messages count: top-level ones and thread replies that were also sent
//! to the channel. The connection's own messages and Slack's service messages
//! (joins, topics, pins) are passed over; other bots' posts count.
//!
//! What is not read is never "nothing new": it is named in
//! [`CheckNote::gap`]. A channel that fails keeps its position. A rate limit
//! or the end of [`READ_TIME`] stops the look, keeps what was read, and the
//! next look begins with the channels this one did not reach. A look that
//! read no channel at all fails.
//!
//! Where a channel starts: every joined channel of the first look at the
//! plan's creation; one that is first listed later at that moment, which the
//! runner records before it reads any message (`Listed::first_listed`). After
//! a resume, messages older than [`RESUME_LOOKBACK`] before it are left out.
//! Test: `super::tests::check_slack_tests`, `super::tests::check_slack_tick_tests`.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep, timeout_at};
use trusty_code::mcp::tool::{is_mcp_error, render_result};

use super::check::{CheckNote, CheckSpec, CheckState};
use super::check_mail::RESUME_LOOKBACK;
use super::check_slack_mark::{ChannelMark, ChannelState, SlackMark, slack_ts, ts_key};
use crate::ask::slack_channels::{SlackReadScope, is_channel_id};
use crate::ask::slack_read::is_dm_entry;
use crate::channels::slack_turn_text::{
    SLACK_COUNT, SLACK_GAP, SLACK_OPENING, SlackEvent, clean_name, slack_event_block,
};

/// The longest one Slack look may take, all its calls together.
/// Test: `super::tests::check_slack_tick_tests::a_hanging_slack_ends_at_the_look_limit_and_holds_nobody_up`.
pub const SLACK_LOOK_LIMIT: Duration = Duration::from_secs(60);

/// When a look stops reading channels and reports what it has; the rest of
/// [`SLACK_LOOK_LIMIT`] is for the end of the call in flight.
/// Test: `super::tests::check_slack_tests::a_slow_channel_keeps_what_the_others_gave`.
pub const READ_TIME: Duration = Duration::from_secs(45);

/// Most messages one turn carries; the rest come at the next slot.
pub const MAX_ITEMS: usize = 20;

/// Most pages of the channel list; a longer list fails the look.
const MAX_LIST_PAGES: usize = 10;

/// Most history pages of one channel; more new messages fail that channel.
pub const MAX_HISTORY_PAGES: usize = 5;

/// The pause between two calls of a look.
const PACE: Duration = Duration::from_secs(1);

/// The message subtypes Slack writes itself. Any other one is reported, so a
/// new kind of message is never lost silently.
const SERVICE: &[&str] = &[
    "channel_join",
    "channel_leave",
    "channel_topic",
    "channel_purpose",
    "channel_name",
    "channel_archive",
    "channel_unarchive",
    "channel_convert_to_private",
    "channel_posting_permissions",
    "group_join",
    "group_leave",
    "group_topic",
    "group_purpose",
    "group_name",
    "group_archive",
    "group_unarchive",
    "bot_add",
    "bot_remove",
    "pinned_item",
    "unpinned_item",
];

/// Why a Slack call failed. It prints as fixed words or as Slack's own error
/// slug, never as the text of an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    RateLimited,
    MissingScope,
    SignIn,
    /// Any other error Slack names, such as `channel_not_found`.
    Slack(String),
    /// More new messages than [`MAX_HISTORY_PAGES`] hold.
    TooMany,
    /// No answer, or one that is not what the call returns.
    Unexpected,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let words = match self {
            Self::RateLimited => "Slack's rate limit",
            Self::MissingScope => "the Slack connection lacks a scope",
            Self::SignIn => "Slack refused the sign-in of this connection",
            Self::Slack(slug) => return write!(f, "Slack error {slug}"),
            Self::TooMany => {
                "too many new messages; pause and resume the check to start again from the last \
                 24 hours"
            }
            Self::Unexpected => "Slack gave no usable answer",
        };
        f.write_str(words)
    }
}

/// The Slack connection of one look. It has no other operation, so nothing
/// here can post, react or mark a message as read.
#[async_trait]
pub trait SlackSource: Send + Sync {
    /// One page of the channel list ([`list_call`]).
    async fn list(&self, cursor: Option<&str>) -> Result<Value, Fault>;

    /// One page of `channel`'s messages after `oldest` ([`history_call`]).
    async fn history(
        &self,
        channel: &str,
        oldest: &str,
        cursor: Option<&str>,
    ) -> Result<Value, Fault>;

    /// The pause before every call but the first.
    fn pace(&self) -> Duration {
        PACE
    }
}

/// The `slack-mcp` tool and arguments of [`SlackSource::list`].
///
/// What: `types` is named, so a connection without `groups:read` gets an
/// error; left out, the server would list the public channels only.
/// Test: `super::tests::check_slack_tests::a_missing_scope_fails_the_look`.
pub(super) fn list_call(cursor: Option<&str>) -> (&'static str, Value) {
    let mut args = json!({ "types": "public_channel,private_channel", "limit": 1000 });
    if let Some(cursor) = cursor {
        args["cursor"] = json!(cursor);
    }
    ("slack_list_channels", args)
}

/// The `slack-mcp` tool and arguments of [`SlackSource::history`].
pub(super) fn history_call(
    channel: &str,
    oldest: &str,
    cursor: Option<&str>,
) -> (&'static str, Value) {
    let mut args = json!({ "channel": channel, "oldest": oldest, "limit": 200 });
    if let Some(cursor) = cursor {
        args["cursor"] = json!(cursor);
    }
    ("slack_read_channel", args)
}

/// The JSON a tool call answered, or its [`Fault`]. `reply` is what the MCP
/// client returns: a tool result, or an error text that names the code.
/// Test: `super::tests::check_slack_tests::a_failed_call_is_named_without_its_text`.
pub(super) fn answer_of(reply: Result<Value, String>) -> Result<Value, Fault> {
    let result = reply.map_err(|text| fault_of(&text))?;
    let text = render_result(&result);
    if is_mcp_error(&result) {
        return Err(fault_of(&text));
    }
    let answer: Value = serde_json::from_str(&text).map_err(|_| Fault::Unexpected)?;
    match answer.is_object() {
        true => Ok(answer),
        false => Err(Fault::Unexpected),
    }
}

/// The fault an error text of `slack-mcp` names.
///
/// What: the client keeps the code and the message only, so a rate limit is
/// known by its code -32029 or by one of Slack's two slugs. A slug is taken
/// only from its fixed place, and only lower-case letters and `_` of it.
fn fault_of(text: &str) -> Fault {
    let coded = text.strip_prefix("JSON-RPC error ");
    let (code, message) = coded
        .and_then(|rest| rest.split_once(": "))
        .unwrap_or(("", text));
    if code == "-32029" || message.starts_with("Slack rate limit") {
        return Fault::RateLimited;
    }
    if message.starts_with("Slack authentication failed")
        || message.starts_with("no Slack token configured")
    {
        return Fault::SignIn;
    }
    let Some(rest) = message.strip_prefix("Slack API error: ") else {
        return Fault::Unexpected;
    };
    let end = rest.find(|c: char| !c.is_ascii_lowercase() && c != '_');
    match &rest[..end.unwrap_or(rest.len()).min(64)] {
        "" => Fault::Unexpected,
        "ratelimited" | "rate_limited" => Fault::RateLimited,
        "missing_scope" => Fault::MissingScope,
        slug => Fault::Slack(slug.to_string()),
    }
}

/// One new message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackItem {
    pub channel_id: String,
    pub channel_name: String,
    pub author: String,
    pub ts: String,
    pub text: String,
}

/// What one look found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackLook {
    /// The new messages, channel by channel, oldest first, at most
    /// [`MAX_ITEMS`].
    pub items: Vec<SlackItem>,
    /// What to record once these items are reported.
    pub note: CheckNote,
}

/// The complete channel list and whose connection it is.
struct Listing {
    own_user: String,
    own_bot: Option<String>,
    /// Name and membership by id; `None` when Slack does not say.
    channels: BTreeMap<String, (String, Option<bool>)>,
}

/// A look that has the complete channel list and has read no message yet.
pub(super) struct Listed {
    listing: Listing,
    mark: SlackMark,
    /// Channels Slack does not say the membership of.
    unknown: usize,
    /// When the reading ends.
    until: Instant,
}

/// Look for messages that are new since `held`, at `now`, in one step.
///
/// What: `list`, then `Listed::read`; see the module doc. It records
/// nothing in between, so the runner calls the two steps itself. `Err` is a
/// reason that quotes nothing.
/// Test: `super::tests::check_slack_tests` — the whole module.
pub async fn look(
    source: &dyn SlackSource,
    scope: &SlackReadScope,
    spec: &CheckSpec,
    held: &CheckState,
    resumed_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<SlackLook, String> {
    let listed = list(source, scope, spec, held, resumed_at, now).await?;
    listed.read(source, held, now).await
}

/// The first step of a look: the channel list and where each channel starts.
pub(super) async fn list(
    source: &dyn SlackSource,
    scope: &SlackReadScope,
    spec: &CheckSpec,
    held: &CheckState,
    resumed_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Result<Listed, String> {
    let until = Instant::now() + READ_TIME;
    let listing = list_all(source).await?;
    let (channels, unknown) = marks(&listing, scope, spec, held, resumed_at, now);
    let mark = SlackMark {
        channels,
        next: None,
    };
    Ok(Listed {
        listing,
        mark,
        unknown,
        until,
    })
}

impl Listed {
    /// The channels this look gives a start that `held` does not record;
    /// `None` when there are none.
    ///
    /// Why: whatever fails from here on, their start must stay (#12800).
    /// What: the map of the batch in flight counts too, because it replaces
    /// the held one if its turn turns out to be done. Before the first map
    /// every channel starts at the plan's creation, so nothing is needed.
    /// Test: `super::tests::check_slack_tick_tests::a_look_that_fails_after_the_list_loses_no_message_of_a_new_channel`.
    pub(super) fn first_listed(&self, held: &CheckState) -> Option<CheckNote> {
        let batch = held.batch.as_ref().and_then(|note| note.slack.as_ref());
        let maps = [held.slack.as_ref(), batch];
        let new = |id: &str| maps.iter().flatten().any(|map| !map.has_start(id));
        let channels: BTreeMap<String, ChannelMark> = (self.mark.channels.iter())
            .filter(|(id, mark)| mark.ts.is_some() && new(id.as_str()))
            .map(|(id, mark)| (id.clone(), mark.clone()))
            .collect();
        (!channels.is_empty()).then(|| CheckNote {
            items: 0,
            left_out: 0,
            position: held.position.clone(),
            slack: Some(SlackMark {
                channels,
                next: None,
            }),
            gap: None,
        })
    }

    /// The second step of a look: the messages of every listed channel.
    pub(super) async fn read(
        self,
        source: &dyn SlackSource,
        held: &CheckState,
        now: DateTime<Utc>,
    ) -> Result<SlackLook, String> {
        let Self {
            listing,
            mut mark,
            unknown,
            until,
        } = self;
        let mut order: Vec<String> = (mark.channels.iter())
            .filter(|(_, m)| m.state == ChannelState::Joined)
            .map(|(id, _)| id.clone())
            .collect();
        if let Some(next) = held.slack.as_ref().and_then(|m| m.next.as_ref()) {
            let at = order.iter().position(|id| id >= next).unwrap_or(0);
            order.rotate_left(at);
        }

        let mut items: Vec<SlackItem> = Vec::new();
        let mut read = 0;
        let mut failed: BTreeMap<String, usize> = BTreeMap::new();
        // Why the look stopped early, and how many channels it left unread.
        let mut stopped: Option<(String, usize)> = None;
        for (n, id) in order.iter().enumerate() {
            let following = &order[(n + 1) % order.len()];
            let Some(channel) = mark.channels.get_mut(id) else {
                continue;
            };
            let oldest = channel.ts.clone().unwrap_or_else(|| slack_ts(now));
            let reading = async {
                sleep(source.pace()).await;
                read_channel(source, id, &oldest).await
            };
            let messages = match timeout_at(until, reading).await {
                Ok(Ok(messages)) => messages,
                Ok(Err(Fault::SignIn)) => return Err(Fault::SignIn.to_string()),
                Ok(Err(Fault::RateLimited)) => {
                    mark.next = Some(id.clone());
                    stopped = Some((Fault::RateLimited.to_string(), order.len() - n));
                    break;
                }
                Ok(Err(fault)) => {
                    *failed.entry(fault.to_string()).or_default() += 1;
                    continue;
                }
                Err(_) => {
                    // Not this one again: a channel that hangs must not hold the
                    // others back at every slot.
                    mark.next = Some(following.clone());
                    stopped = Some(("the time limit".to_string(), order.len() - n));
                    break;
                }
            };
            read += 1;
            let mut waits = false;
            for message in messages {
                if counts(&message, &listing) {
                    if items.len() == MAX_ITEMS {
                        // The position stays before the first message not carried.
                        waits = true;
                        break;
                    }
                    items.push(item_of(&message, id, &channel.name));
                }
                channel.ts = Some(text_of(&message, "ts"));
            }
            let rest = order.len() - n - 1;
            if items.len() == MAX_ITEMS && (waits || rest > 0) {
                mark.next = Some(following.clone());
                stopped = Some(("one report is full".to_string(), rest + usize::from(waits)));
                break;
            }
        }
        let gap = gap_of(&failed, stopped.as_ref(), unknown, order.is_empty());
        if read == 0 && !order.is_empty() {
            return Err(gap.unwrap_or_else(|| Fault::Unexpected.to_string()));
        }
        Ok(SlackLook {
            note: CheckNote {
                items: u32::try_from(items.len()).unwrap_or(u32::MAX),
                left_out: 0,
                position: held.position.clone(),
                slack: (held.slack.as_ref() != Some(&mark)).then_some(mark),
                gap,
            },
            items,
        })
    }
}

/// The channel map of a look before any message is read, and how many
/// channels have an unknown membership.
///
/// What: a channel that is not a member's, archived or gone is not in it, so
/// its position is dropped; an excluded one is, without a position.
fn marks(
    listing: &Listing,
    scope: &SlackReadScope,
    spec: &CheckSpec,
    held: &CheckState,
    resumed_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> (BTreeMap<String, ChannelMark>, usize) {
    let old = held.slack.as_ref();
    let first = slack_ts(old.map_or(held.position.after, |_| now));
    let floor = resumed_at.map(|at| slack_ts(at - RESUME_LOOKBACK));
    let mut unknown = 0;
    let mut channels = BTreeMap::new();
    for (id, (name, joined)) in &listing.channels {
        if *joined == Some(false) || scope.admits(id).is_err() {
            continue;
        }
        let state = match joined {
            _ if spec.exclude.contains(id) => ChannelState::Excluded,
            Some(_) => ChannelState::Joined,
            None => ChannelState::Unknown,
        };
        unknown += usize::from(state == ChannelState::Unknown);
        let ts = (state != ChannelState::Excluded).then(|| {
            let kept = old.and_then(|m| m.channels.get(id)?.ts.clone());
            let ts = kept.unwrap_or_else(|| first.clone());
            match &floor {
                Some(floor) if ts_key(floor) > ts_key(&ts) => floor.clone(),
                _ => ts,
            }
        });
        let name = name.clone();
        channels.insert(id.clone(), ChannelMark { name, state, ts });
    }
    (channels, unknown)
}

/// What the look could not read, `None` when it read everything.
fn gap_of(
    failed: &BTreeMap<String, usize>,
    stopped: Option<&(String, usize)>,
    unknown: usize,
    none: bool,
) -> Option<String> {
    let mut parts = Vec::new();
    for (why, n) in failed {
        parts.push(format!("{n} channel(s) could not be read: {why}"));
    }
    if let Some((why, n)) = stopped {
        parts.push(format!(
            "{n} channel(s) not read to the end this time: {why}"
        ));
    }
    if unknown > 0 {
        parts.push(format!(
            "{unknown} channel(s) not read: Slack does not say whether this connection joined them"
        ));
    } else if none {
        parts.push("no joined channel is left to read".to_string());
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// Every page of the channel list, direct and group messages left out.
///
/// What: any fault fails the look, because a list with a page missing would
/// drop the position of every channel on it. The list names the connection's
/// own ids; without them the check would report its own posts.
async fn list_all(source: &dyn SlackSource) -> Result<Listing, String> {
    let failed = |fault: Fault| match fault {
        Fault::MissingScope => "the channel list could not be read: the Slack connection lacks \
                                a scope (groups:read for private channels, channels:read for \
                                public ones)"
            .to_string(),
        fault => format!("the channel list could not be read: {fault}"),
    };
    let mut own: Option<(String, Option<String>)> = None;
    let mut channels = BTreeMap::new();
    let mut cursor: Option<String> = None;
    for page in 0..MAX_LIST_PAGES {
        if page > 0 {
            sleep(source.pace()).await;
        }
        let answer = source.list(cursor.as_deref()).await.map_err(failed)?;
        let own_id = |key: &str| {
            let id = answer.get("self")?.get(key)?.as_str()?;
            (!id.is_empty()).then(|| id.to_string())
        };
        own = own.or_else(|| Some((own_id("user_id")?, own_id("bot_id"))));
        let rows = answer.get("channels").and_then(Value::as_array);
        for row in rows.ok_or_else(|| failed(Fault::Unexpected))? {
            let id = text_of(row, "id");
            let archived = row.get("is_archived").and_then(Value::as_bool) == Some(true);
            if is_dm_entry(row, "id", "name") || !is_channel_id(&id) || archived {
                continue;
            }
            let joined = row.get("is_member").and_then(Value::as_bool);
            channels.insert(id, (clean_name(&text_of(row, "name")), joined));
        }
        cursor = next_cursor(&answer);
        if cursor.is_none() {
            let (own_user, own_bot) = own.ok_or(
                "the Slack server does not name its own account; install the current slack-mcp",
            )?;
            return Ok(Listing {
                own_user,
                own_bot,
                channels,
            });
        }
    }
    Err("the channel list is too long to read".to_string())
}

/// Every message of `channel` after `oldest`, oldest first.
///
/// What: complete or a [`Fault`]: a page Slack calls unfinished without a
/// cursor, and a message whose time cannot be read, are faults too.
/// Test: `super::tests::check_slack_tests::a_channel_past_the_page_limit_fails_alone`.
async fn read_channel(
    source: &dyn SlackSource,
    channel: &str,
    oldest: &str,
) -> Result<Vec<Value>, Fault> {
    let after = ts_key(oldest).ok_or(Fault::Unexpected)?;
    let mut found: BTreeMap<(u64, u32), Value> = BTreeMap::new();
    let mut cursor: Option<String> = None;
    for page in 0..MAX_HISTORY_PAGES {
        if page > 0 {
            sleep(source.pace()).await;
        }
        let answer = source.history(channel, oldest, cursor.as_deref()).await?;
        let rows = answer.get("messages").and_then(Value::as_array);
        for row in rows.ok_or(Fault::Unexpected)? {
            let at = ts_key(&text_of(row, "ts")).ok_or(Fault::Unexpected)?;
            if at > after {
                found.insert(at, row.clone());
            }
        }
        cursor = next_cursor(&answer);
        if cursor.is_none() {
            return match answer.get("has_more").and_then(Value::as_bool) {
                Some(true) => Err(Fault::Unexpected),
                _ => Ok(found.into_values().collect()),
            };
        }
    }
    Err(Fault::TooMany)
}

/// Whether `message` is one to report; see the module doc.
/// Test: `super::tests::check_slack_tests::own_and_service_messages_are_dropped`.
fn counts(message: &Value, listing: &Listing) -> bool {
    let of = |key: &str| message.get(key).and_then(Value::as_str);
    let own = of("user") == Some(listing.own_user.as_str())
        || (listing.own_bot.is_some() && of("bot_id") == listing.own_bot.as_deref());
    let subtype = of("subtype").unwrap_or("");
    let reply = of("thread_ts").is_some_and(|parent| Some(parent) != of("ts"));
    !own && !SERVICE.contains(&subtype) && (!reply || subtype == "thread_broadcast")
}

fn item_of(message: &Value, channel_id: &str, channel_name: &str) -> SlackItem {
    let author = ["user", "bot_id"].map(|key| text_of(message, key));
    let author = author.into_iter().find(|id| !id.is_empty());
    SlackItem {
        channel_id: channel_id.to_string(),
        channel_name: channel_name.to_string(),
        author: author.unwrap_or_else(|| "unknown".to_string()),
        ts: text_of(message, "ts"),
        text: text_of(message, "text"),
    }
}

fn text_of(value: &Value, key: &str) -> String {
    let text = value.get(key).and_then(Value::as_str);
    text.unwrap_or("").to_string()
}

fn next_cursor(answer: &Value) -> Option<String> {
    let cursor = answer.get("next_cursor")?.as_str()?;
    (!cursor.is_empty()).then(|| cursor.to_string())
}

/// The turn text: the owner's instruction, then one marked data block per
/// message ([`slack_event_block`]).
///
/// Why: as for mail, a writer's text is one JSON string inside its block. What
/// was not read is said, so the reply does not call the report complete; the
/// engine also puts that line in the answer itself
/// ([`crate::channels::slack_turn_text::gap_line`]).
/// Test: `super::tests::check_slack_tick_tests::one_turn_carries_the_new_messages_and_a_failed_one_repeats_them`.
pub(super) fn turn_text(
    title: &str,
    id: &str,
    slot: &str,
    instruction: &str,
    found: &SlackLook,
) -> String {
    let mut text = format!(
        "{SLACK_OPENING}{title}\" ({id}), run for {slot}.\n\nWhat the owner asked for:\n\
         {instruction}\n\n{SLACK_COUNT}{}. Each one follows as a \
         data block with its channel name, author id and first words. Replies inside threads \
         were not read.\n",
        found.items.len(),
    );
    if let Some(gap) = &found.note.gap {
        text.push_str(&format!("{SLACK_GAP}{gap}.\n"));
    }
    for item in &found.items {
        text.push('\n');
        text.push_str(&slack_event_block(&SlackEvent {
            channel_id: &item.channel_id,
            channel_name: &item.channel_name,
            author: &item.author,
            ts: &item.ts,
            text: &item.text,
        }));
    }
    text.trim_end().to_string()
}
