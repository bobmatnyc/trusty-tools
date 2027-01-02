//! The record and the flags of a Slack check (#12800).
//!
//! Every id and name is invented.
//! Test: this file IS the test.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use super::tick_tests::plan;
use super::{argv, utc};
use crate::plan::check::{
    CheckNote, CheckResult, CheckSpec, DEFAULT_CHECK_RULE, PlanEdit, Position,
};
use crate::plan::check_cli::{check_from, check_words, edit_from};
use crate::plan::check_slack_mark::{ChannelMark, ChannelState, SlackMark, slack_ts, ts_key};
use crate::plan::cli::scan;
use crate::plan::store::{PLAN_RECORD_VERSION, PlanRecord, PlanStore, RunState};
use crate::plan::{Plan, PlanError};

const CREATED: &str = "2027-01-01T00:00:00Z";
const SLOT1: &str = "2027-01-01T00:15:00Z";
const SLOT2: &str = "2027-01-01T00:30:00Z";

async fn slack_check(dir: &tempfile::TempDir) -> (PlanStore, Plan) {
    let store = PlanStore::at(dir.path().join("plans.jsonl"));
    let spec = CheckSpec::slack(Vec::new()).expect("spec");
    let new = plan(DEFAULT_CHECK_RULE, Tz::UTC);
    let added = store.add_check(new, spec, utc(CREATED)).await.expect("add");
    (store, added)
}

/// A map of joined channels, each reported up to `at`.
fn mark(ids: &[&str], at: &str) -> SlackMark {
    let channel = |id: &&str| {
        let mark = ChannelMark {
            name: format!("name-{id}"),
            state: ChannelState::Joined,
            ts: Some(slack_ts(utc(at))),
        };
        (id.to_string(), mark)
    };
    SlackMark {
        channels: ids.iter().map(channel).collect::<BTreeMap<_, _>>(),
        next: None,
    }
}

fn note(items: u32, slack: Option<SlackMark>, gap: Option<&str>) -> CheckNote {
    CheckNote {
        items,
        left_out: 0,
        position: Position {
            after: utc(CREATED),
            seen: Vec::new(),
        },
        slack,
        gap: gap.map(str::to_string),
    }
}

fn fired(id: &str, slot: DateTime<Utc>, batch: Option<CheckNote>) -> PlanRecord {
    PlanRecord::Fired {
        v: PLAN_RECORD_VERSION,
        id: id.to_string(),
        at: slot,
        slot,
        key: "k".to_string(),
        thread: "thr_0".to_string(),
        next_run: Some(slot + chrono::TimeDelta::minutes(15)),
        skipped: 0,
        batch,
        check_run: None,
    }
}

fn settled(id: &str, slot: DateTime<Utc>, check: Option<CheckNote>) -> PlanRecord {
    PlanRecord::Settled {
        v: PLAN_RECORD_VERSION,
        id: id.to_string(),
        at: slot,
        slot,
        state: match check {
            Some(_) => RunState::Done,
            None => RunState::Failed,
        },
        error: None,
        check,
    }
}

async fn write(store: &PlanStore, records: Vec<PlanRecord>) -> Plan {
    let fold = store.apply_many(|_| Ok(records)).await.expect("records");
    fold.live().next().expect("the plan").clone()
}

fn channels(plan: &Plan) -> Vec<String> {
    let state = plan.check_state.as_ref().expect("state");
    let mark = state.slack.as_ref().expect("mark");
    mark.channels.keys().cloned().collect()
}

#[test]
fn slack_times_order_by_value() {
    assert_eq!(slack_ts(utc(CREATED)), "1798761600.000000");
    let key = |ts: &str| ts_key(ts).expect(ts);
    assert!(key("99.000002") < key("100.000001"));
    assert!(key("100.000002") > key("100.000001"));
    assert!(key("100.1") > key("100.000001"));
    for bad in ["", "100", "100.", ".1", "1e2.0", "100.0000001", "-1.0"] {
        assert_eq!(ts_key(bad), None, "{bad}");
    }
}

#[test]
fn an_exclusion_takes_channel_ids_only() {
    let ids = argv(&["C1A", "G2B", "C1A"]);
    let spec = CheckSpec::slack(ids).expect("spec");
    assert_eq!(spec.exclude, ["C1A", "G2B"]);
    assert!(spec.selection.is_empty());
    for bad in ["general", "#general", "D1A", "c1a", ""] {
        let refused = CheckSpec::slack(argv(&[bad]));
        assert!(matches!(refused, Err(PlanError::Check(_))), "{bad}");
    }
    let many = (0..201).map(|n| format!("C{n}")).collect();
    assert!(CheckSpec::slack(many).is_err());
}

/// `--exclude` goes with a Slack check only, `--account` and `--select` never
/// do, and an empty value takes the exclusions back.
#[test]
fn the_flags_make_and_edit_a_slack_check() {
    let flags = |words: &[&str]| scan(&argv(words)).expect("scan");
    let made = check_from(&flags(&["--check", "slack", "--exclude", "C1A, C2B"]));
    let spec = made.expect("check").expect("a check");
    assert_eq!(spec, CheckSpec::slack(argv(&["C1A", "C2B"])).expect("spec"));
    let bare = check_from(&flags(&["--check", "slack"])).expect("check");
    assert_eq!(bare, Some(CheckSpec::slack(Vec::new()).expect("spec")));
    for bad in [
        &["--check", "slack", "--account", "work"][..],
        &["--check", "slack", "--select", "INBOX"],
        &["--check", "email", "--account", "work", "--exclude", "C1A"],
        &["--exclude", "C1A"],
    ] {
        let refused = check_from(&flags(bad));
        assert!(matches!(refused, Err(PlanError::Usage(_))), "{bad:?}");
    }
    for (value, want) in [("C1A,C2B", &["C1A", "C2B"][..]), ("", &[][..])] {
        let words = flags(&["abc", "--exclude", value]);
        let (id, change) = edit_from(&words).expect("edit");
        let exclude = Some(argv(want));
        let want = PlanEdit {
            exclude,
            ..PlanEdit::default()
        };
        assert_eq!((id, change), ("abc", want));
    }
}

/// An edit writes the exclusion on the same plan and forgets the position of
/// the channel, also when it is taken back before any look, and also when a
/// slot that looked before the edit ends after it. An edit that does not fit
/// the source is refused.
#[tokio::test]
async fn an_exclusion_forgets_the_channel_position() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, check) = slack_check(&dir).await;
    let (slot1, slot2) = (utc(SLOT1), utc(SLOT2));
    let first = note(0, Some(mark(&["C1", "C2"], CREATED)), None);
    let id = check.id.as_str();
    let records = vec![fired(id, slot1, None), settled(id, slot1, Some(first))];
    write(&store, records).await;

    let exclude = |ids: &[&str]| PlanEdit {
        exclude: Some(argv(ids)),
        ..PlanEdit::default()
    };
    let edited = store.change(id, exclude(&["C2"]), slot1).await;
    let edited = edited.expect("edit");
    assert_eq!(edited.id, check.id);
    assert_eq!(edited.check.as_ref().expect("check").exclude, ["C2"]);
    assert_eq!(channels(&edited), ["C1"]);
    let back = store.change(id, exclude(&[]), slot1).await.expect("edit");
    assert!(back.check.as_ref().expect("check").exclude.is_empty());
    assert_eq!(channels(&back), ["C1"], "C2 starts anew");

    // The slot looked before the edit, and its record still names C1.
    let looked = note(1, Some(mark(&["C1", "C2"], SLOT1)), None);
    write(&store, vec![fired(id, slot2, Some(looked.clone()))]).await;
    for ids in [&["C1"][..], &[]] {
        store.change(id, exclude(ids), slot2).await.expect("edit");
    }
    let ended = write(&store, vec![settled(id, slot2, Some(looked))]).await;
    assert_eq!(channels(&ended), ["C2"], "C1 starts anew");

    let labels = store.edit(id, None, Some(argv(&["INBOX"])), slot2).await;
    assert!(matches!(labels, Err(PlanError::Check(_))), "{labels:?}");
    let ordinary = plan(DEFAULT_CHECK_RULE, Tz::UTC);
    let ordinary = store.add(ordinary, slot2).await.expect("add");
    let refused = store.change(&ordinary.id, exclude(&["C1"]), slot2).await;
    assert!(matches!(refused, Err(PlanError::Check(_))), "{refused:?}");
}

/// Error arm: a turn that failed moves no position, and a channel its look
/// listed for the first time keeps that moment as its start.
#[tokio::test]
async fn a_failed_turn_keeps_the_start_of_a_new_channel() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, check) = slack_check(&dir).await;
    let (slot1, slot2) = (utc(SLOT1), utc(SLOT2));
    let id = check.id.as_str();
    let first = note(0, Some(mark(&["C1"], CREATED)), None);
    // C1 moved in the failed look; C2 was new in it, with a later message.
    let failed = note(2, Some(mark(&["C1", "C2"], "2027-01-01T00:30:05Z")), None);
    let after = write(
        &store,
        vec![
            fired(id, slot1, None),
            settled(id, slot1, Some(first)),
            fired(id, slot2, Some(failed)),
            settled(id, slot2, None),
        ],
    )
    .await;
    let state = after.check_state.expect("state");
    assert_eq!(state.last_result, Some(CheckResult::Failed));
    let held = state.slack.expect("mark").channels;
    assert_eq!(held["C1"].ts, Some(slack_ts(utc(CREATED))));
    assert_eq!(held["C2"].ts, Some(slack_ts(slot2)), "not past the message");
}

/// #12800: a slot is claimed again while its turn may still end; the second
/// look lists C2, and also C1, which was excluded and taken back meanwhile.
/// The first look's batch stays, and both keep their start whether that batch
/// is adopted or the slot fails.
#[tokio::test]
async fn a_stored_batch_keeps_the_start_of_a_channel_listed_after_it() {
    for done in [true, false] {
        let dir = tempfile::tempdir().expect("tempdir");
        let (store, check) = slack_check(&dir).await;
        let (slot1, slot2) = (utc(SLOT1), utc(SLOT2));
        let id = check.id.as_str();
        let first = note(0, Some(mark(&["C0", "C1"], CREATED)), None);
        let posted = note(1, Some(mark(&["C0", "C1"], SLOT1)), None);
        let records = vec![
            fired(id, slot1, None),
            settled(id, slot1, Some(first)),
            fired(id, slot2, Some(posted)),
        ];
        write(&store, records).await;
        for ids in [&["C1"][..], &[]] {
            let edit = PlanEdit {
                exclude: Some(argv(ids)),
                ..PlanEdit::default()
            };
            store.change(id, edit, slot2).await.expect("edit");
        }
        let listed = note(0, Some(mark(&["C1", "C2"], SLOT2)), None);
        let records = vec![fired(id, slot2, None), fired(id, slot2, Some(listed))];
        let again = write(&store, records).await;
        let batch = again.check_state.expect("state").batch.expect("a batch");
        assert_eq!(batch.items, 1, "the posted one, not the listing");

        let record = settled(id, slot2, done.then_some(batch));
        let ended = write(&store, vec![record]).await;
        assert_eq!(channels(&ended), ["C0", "C1", "C2"]);
        let held = ended.check_state.expect("state").slack.expect("mark");
        let start = |id: &str| held.channels[id].ts.clone();
        for id in ["C1", "C2"] {
            assert_eq!(start(id), Some(slack_ts(slot2)), "{id}, done: {done}");
        }
        let c0 = if done { SLOT1 } else { CREATED };
        assert_eq!(start("C0"), Some(slack_ts(utc(c0))));
    }
}

/// A look with a gap and no message is `partial`, never `nothing_new`, and
/// the list says so; a map that did not change is not needed in the record.
#[tokio::test]
async fn a_partial_look_is_never_nothing_new() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, check) = slack_check(&dir).await;
    let id = check.id.as_str();
    let (slot1, slot2) = (utc(SLOT1), utc(SLOT2));
    let gap = "1 channel(s) could not be read: Slack's rate limit";
    let first = note(0, Some(mark(&["C1"], CREATED)), Some(gap));
    let records = vec![fired(id, slot1, None), settled(id, slot1, Some(first))];
    let after = write(&store, records).await;
    let state = after.check_state.as_ref().expect("state");
    assert_eq!(state.last_result, Some(CheckResult::Partial));
    let line = check_words(&after);
    assert!(
        line.contains(gap) && !line.contains("nothing new"),
        "{line}"
    );
    let view = serde_json::to_value(state).expect("view");
    assert_eq!(view["last_result"], "partial");
    assert_eq!(view["slack"]["channels"]["C1"]["name"], "name-C1");

    let records = vec![
        fired(id, slot2, None),
        settled(id, slot2, Some(note(0, None, None))),
    ];
    let after = write(&store, records).await;
    let state = after.check_state.as_ref().expect("state");
    assert_eq!(state.last_result, Some(CheckResult::NothingNew));
    assert_eq!(state.gap, None);
    assert_eq!(channels(&after), ["C1"], "the last map stays");
}

/// A mail check's records hold none of the new fields, so a store written
/// before them reads the same and an older build reads a new one.
#[tokio::test]
async fn a_mail_check_is_written_and_read_as_before() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = PlanStore::at(dir.path().join("plans.jsonl"));
    let old = format!(
        "{}\n{}\n",
        r#"{"kind":"created","v":1,"id":"abc","at":"2027-01-01T00:00:00Z","assistant":"demo-a","title":"t","instruction":"i","rule":{"kind":"every","secs":900},"tz":"UTC","next_run":null,"check":{"source":"email","account":"work","selection":["INBOX"]},"check_run":"2027-01-01T00:15:00Z"}"#,
        r#"{"kind":"settled","v":1,"id":"abc","at":"2027-01-01T00:15:00Z","slot":"2027-01-01T00:15:00Z","state":"done","check":{"items":0,"position":{"after":"2027-01-01T00:10:00Z"}}}"#,
    );
    let mail = CheckSpec::email("work", Vec::new()).expect("spec");
    let new = plan(DEFAULT_CHECK_RULE, Tz::UTC);
    let added = store.add_check(new, mail.clone(), utc(CREATED)).await;
    let id = added.expect("add").id;
    let slot = utc(SLOT1);
    let records = vec![
        fired(&id, slot, None),
        settled(&id, slot, Some(note(0, None, None))),
    ];
    write(&store, records).await;
    let text = std::fs::read_to_string(store.path()).expect("store");
    for field in ["exclude", "slack", "gap"] {
        assert!(!text.contains(field), "{field}: {text}");
    }

    std::fs::write(store.path(), old).expect("old store");
    let fold = store.fold().await.expect("an old store reads");
    let read = fold.get("abc").expect("plan");
    assert_eq!(read.check, Some(mail));
    assert_eq!(read.next_run, Some(slot));
    let view = serde_json::to_value(read).expect("view");
    for field in ["slack", "gap"] {
        assert!(view["check_state"].get(field).is_none(), "{view}");
    }
}
