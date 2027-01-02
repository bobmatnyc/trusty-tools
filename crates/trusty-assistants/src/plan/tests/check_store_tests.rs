//! A plan's check in the plan store (#12800).
//!
//! Every test uses a store under a temporary directory. All account names and
//! ids are synthetic.
//! Test: this file IS the test.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde::Deserialize;
use serde_json::Value;

use super::tick_tests::{daily, plan};
use super::utc;
use crate::plan::check::{CheckNote, CheckResult, CheckSpec, DEFAULT_CHECK_RULE, Position};
use crate::plan::rule::Rule;
use crate::plan::store::{PLAN_RECORD_VERSION, PlanRecord, PlanState, PlanStore, RunState};
use crate::plan::{Plan, PlanError};

const CREATED: &str = "2027-01-01T00:00:00Z";

fn store() -> (tempfile::TempDir, PlanStore) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = PlanStore::at(dir.path().join("plans.jsonl"));
    (dir, store)
}

fn work_mail() -> CheckSpec {
    CheckSpec::email("work", Vec::new()).expect("spec")
}

async fn add_check(store: &PlanStore) -> Plan {
    store
        .add_check(plan(DEFAULT_CHECK_RULE, Tz::UTC), work_mail(), utc(CREATED))
        .await
        .expect("add")
}

async fn read(store: &PlanStore, id: &str) -> Plan {
    let fold = store.fold().await.expect("fold");
    fold.get(id).expect("plan").clone()
}

fn lines(store: &PlanStore) -> Vec<Value> {
    std::fs::read_to_string(store.path())
        .expect("store")
        .lines()
        .map(|l| serde_json::from_str(l).expect("json"))
        .collect()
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

fn settled(
    id: &str,
    slot: DateTime<Utc>,
    state: RunState,
    error: Option<&str>,
    check: Option<CheckNote>,
) -> PlanRecord {
    PlanRecord::Settled {
        v: PLAN_RECORD_VERSION,
        id: id.to_string(),
        at: slot,
        slot,
        state,
        error: error.map(str::to_string),
        check,
    }
}

#[test]
fn a_check_setting_is_validated() {
    assert_eq!(work_mail().selection, ["INBOX"], "the default label");
    let labels = |l: &[&str]| l.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
    let two = CheckSpec::email(" work ", labels(&["INBOX", "Team/News", "INBOX"])).expect("spec");
    assert_eq!(two.account, "work");
    assert_eq!(two.selection, ["INBOX", "Team/News"]);
    let long = "a".repeat(101);
    for (account, selection) in [
        ("", vec![]),
        (long.as_str(), vec![]),
        ("work", labels(&["INBOX} OR {in:anywhere"])),
        ("work", labels(&["two words"])),
        ("work", labels(&["-INBOX"])),
        ("work", labels(&[""])),
        ("work", labels(&[long.as_str()])),
    ] {
        let refused = CheckSpec::email(account, selection.clone());
        assert!(
            matches!(refused, Err(PlanError::Check(_))),
            "{account} {selection:?}: {refused:?}"
        );
    }
}

/// Criterion 1: one store, and an ordinary plan's records are the bytes they
/// were before checks existed.
#[tokio::test]
async fn a_check_is_an_ordinary_plan_with_one_more_field() {
    let (_dir, store) = store();
    let ordinary = store
        .add(plan(daily("09:00"), Tz::UTC), utc(CREATED))
        .await
        .expect("add");
    let check = add_check(&store).await;
    store.pause(&ordinary.id, utc(CREATED)).await.expect("off");
    store.resume(&ordinary.id, utc(CREATED)).await.expect("on");
    let text = std::fs::read_to_string(store.path()).expect("store");
    let written: Vec<&str> = text.lines().collect();
    let id = &ordinary.id;
    assert_eq!(
        written[0],
        format!(
            r#"{{"kind":"created","v":1,"id":"{id}","at":"2027-01-01T00:00:00Z","assistant":"demo-a","title":"brief","instruction":"Summarise the inbox","rule":{{"kind":"daily","at":"09:00"}},"tz":"UTC","next_run":"2027-01-01T09:00:00Z"}}"#
        )
    );
    assert_eq!(
        written[2],
        format!(r#"{{"kind":"paused","v":1,"id":"{id}","at":"2027-01-01T00:00:00Z"}}"#)
    );
    assert_eq!(
        written[3],
        format!(
            r#"{{"kind":"resumed","v":1,"id":"{id}","at":"2027-01-01T00:00:00Z","next_run":"2027-01-01T09:00:00Z"}}"#
        )
    );
    let view = serde_json::to_value(read(&store, id).await).expect("view");
    assert!(view.get("check").is_none() && view.get("check_state").is_none());

    // The check is in the same file and obeys the same verbs.
    assert_eq!(check.next_run, Some(utc("2027-01-01T00:15:00Z")));
    let paused = store.pause(&check.id, utc(CREATED)).await.expect("pause");
    assert_eq!((paused.state, paused.next_run), (PlanState::Paused, None));
    let at = utc("2027-01-01T01:01:00Z");
    let resumed = store.resume(&check.id, at).await.expect("resume");
    assert_eq!(resumed.next_run, Some(utc("2027-01-01T01:15:00Z")));
    assert_eq!(resumed.check, Some(work_mail()));
}

#[tokio::test]
async fn a_check_needs_a_repeating_rule() {
    let (_dir, store) = store();
    let once = plan(
        Rule::Once {
            at: super::local(2027, 2, 1, 9, 0),
        },
        Tz::UTC,
    );
    let mut monitor = plan(DEFAULT_CHECK_RULE, Tz::UTC);
    monitor.monitor = true;
    let often = plan(Rule::Every { secs: 240 }, Tz::UTC);
    for new in [once, monitor, often] {
        let refused = store.add_check(new, work_mail(), utc(CREATED)).await;
        assert!(matches!(refused, Err(PlanError::Check(_))), "{refused:?}");
    }
    assert!(!store.path().exists(), "a refused add writes nothing");
}

/// One home checks one account: a second one is refused while a check on the
/// first exists, paused or not, and allowed once it is deleted.
#[tokio::test]
async fn one_home_checks_one_account_only() {
    let (_dir, store) = store();
    let first = add_check(&store).await;
    let side = || CheckSpec::email("side", Vec::new()).expect("spec");
    let new = || plan(DEFAULT_CHECK_RULE, Tz::UTC);
    store.pause(&first.id, utc(CREATED)).await.expect("pause");
    let refused = store.add_check(new(), side(), utc(CREATED)).await;
    assert!(matches!(refused, Err(PlanError::Check(_))), "{refused:?}");
    // #13284: an identical check would return the first.
    let mut second = new();
    second.instruction = "File the inbox".to_string();
    store
        .add_check(second, work_mail(), utc(CREATED))
        .await
        .expect("a second check");
    let both: Vec<String> = {
        let fold = store.fold().await.expect("fold");
        fold.live().map(|p| p.id.clone()).collect()
    };
    assert_eq!(both.len(), 2, "a second check of the same account is fine");
    for id in both {
        store.delete(&id, utc(CREATED)).await.expect("delete");
    }
    let moved = store.add_check(new(), side(), utc(CREATED)).await;
    assert_eq!(moved.expect("add").check, Some(side()));
}

/// The record kinds and fields of the build before #12800, as it reads them:
/// an unknown kind is an error for the whole file, an unknown field is not.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum OldRecord {
    Created {
        id: String,
        next_run: Option<DateTime<Utc>>,
    },
    Paused {
        id: String,
    },
    Resumed {
        id: String,
        next_run: Option<DateTime<Utc>>,
    },
    Deleted {
        id: String,
    },
    Fired {
        id: String,
        next_run: Option<DateTime<Utc>>,
    },
    Skipped {
        id: String,
        next_run: Option<DateTime<Utc>>,
    },
    Settled {
        id: String,
    },
}

/// Criterion 1: an older build reads every line, sees the ordinary plan as it
/// is, and never sees a next run for the check, so it cannot post the
/// instruction with its write tools.
#[tokio::test]
async fn an_older_build_reads_the_store_and_never_fires_the_check() {
    let (_dir, store) = store();
    let ordinary = store
        .add(plan(daily("09:00"), Tz::UTC), utc(CREATED))
        .await
        .expect("add");
    let check = add_check(&store).await;
    let slot = utc("2027-01-01T00:15:00Z");
    let id = check.id.clone();
    store
        .apply_many(|_| {
            Ok(vec![
                fired(&id, slot, None),
                settled(&id, slot, RunState::Failed, Some("x"), None),
            ])
        })
        .await
        .expect("records");
    let every_hour = Some(Rule::Every { secs: 3600 });
    store
        .edit(&check.id, every_hour, None, slot)
        .await
        .expect("edit");
    store.pause(&check.id, slot).await.expect("pause");
    let labels = Some(vec!["News".to_string()]);
    store
        .edit(&check.id, None, labels, slot)
        .await
        .expect("edit paused");
    store.resume(&check.id, slot).await.expect("resume");

    let mut old_runs = Vec::new();
    for line in lines(&store) {
        let old: OldRecord = serde_json::from_value(line.clone())
            .unwrap_or_else(|e| panic!("an older build refuses {line}: {e}"));
        match old {
            OldRecord::Created { id, next_run }
            | OldRecord::Resumed { id, next_run }
            | OldRecord::Fired { id, next_run }
            | OldRecord::Skipped { id, next_run } => old_runs.push((id, next_run)),
            OldRecord::Paused { id } | OldRecord::Deleted { id } | OldRecord::Settled { id } => {
                assert!(!id.is_empty());
            }
        }
    }
    let of = |id: &str| -> Vec<Option<DateTime<Utc>>> {
        old_runs
            .iter()
            .filter(|(i, _)| i == id)
            .map(|(_, next)| *next)
            .collect()
    };
    assert_eq!(of(&ordinary.id), [Some(utc("2027-01-01T09:00:00Z"))]);
    assert_eq!(
        of(&check.id),
        [None, None, None, None],
        "created, fired, edited and resumed"
    );
    // This build reads the real next run from the same lines.
    let after = read(&store, &check.id).await;
    assert_eq!(after.next_run, Some(utc("2027-01-01T01:00:00Z")));
}

/// A source a later build adds does not make this build lose the store.
#[tokio::test]
async fn an_unknown_source_leaves_the_store_readable() {
    let (_dir, store) = store();
    add_check(&store).await;
    let text = std::fs::read_to_string(store.path()).expect("store");
    let later = text.replace(r#""source":"email""#, r#""source":"pager""#);
    assert_ne!(text, later);
    std::fs::write(store.path(), later).expect("write");
    assert_eq!(store.fold().await.expect("fold").live().count(), 1);
}

/// Criterion 2: the rule and the labels change in place; the id, the position
/// and the last result stay, in both states.
#[tokio::test]
async fn an_edit_keeps_the_id_and_the_position() {
    for paused in [false, true] {
        let (_dir, store) = store();
        let check = add_check(&store).await;
        let slot = utc("2027-01-01T00:15:00Z");
        let position = Position {
            after: utc("2027-01-01T00:10:00Z"),
            seen: vec!["m1".to_string()],
        };
        let note = CheckNote {
            items: 0,
            left_out: 3,
            position: position.clone(),
            slack: None,
            gap: None,
        };
        let id = check.id.clone();
        store
            .apply_many(|_| {
                Ok(vec![
                    fired(&id, slot, None),
                    settled(&id, slot, RunState::Done, None, Some(note)),
                ])
            })
            .await
            .expect("records");
        if paused {
            store.pause(&check.id, slot).await.expect("pause");
        }
        let rule = Rule::Every { secs: 3600 };
        let labels = vec!["INBOX".to_string(), "News".to_string()];
        let now = utc("2027-01-01T00:20:00Z");
        let edited = store
            .edit(&check.id, Some(rule.clone()), Some(labels.clone()), now)
            .await
            .expect("edit");
        assert_eq!(edited.id, check.id);
        assert_eq!(edited.rule, rule);
        assert_eq!(edited.check.as_ref().expect("check").selection, labels);
        assert_eq!(edited.check.as_ref().expect("check").account, "work");
        let state = edited.check_state.as_ref().expect("state");
        assert_eq!(state.position, position);
        assert_eq!(state.last_result, Some(CheckResult::NothingNew));
        assert_eq!(state.left_out, 3);
        assert_eq!(edited.resumed_at, None, "an edit is not a resume");
        let (want, next) = match paused {
            true => (PlanState::Paused, None),
            false => (PlanState::Active, Some(utc("2027-01-01T01:00:00Z"))),
        };
        assert_eq!((edited.state, edited.next_run), (want, next));

        let before = lines(&store).len();
        let same = store
            .edit(&check.id, Some(rule), Some(labels), now)
            .await
            .expect("same edit");
        assert_eq!(same, edited);
        assert_eq!(lines(&store).len(), before, "equal values write nothing");
        if paused {
            let on = store.resume(&check.id, now).await.expect("resume");
            assert_eq!(on.next_run, Some(utc("2027-01-01T01:00:00Z")));
        }
    }
}

/// Criterion 2 for a plan without a check: its interval is editable too.
#[tokio::test]
async fn an_ordinary_plan_changes_its_rule_in_place() {
    let (_dir, store) = store();
    let p = store
        .add(plan(daily("09:00"), Tz::UTC), utc(CREATED))
        .await
        .expect("add");
    let edited = store
        .edit(&p.id, Some(daily("10:30")), None, utc(CREATED))
        .await
        .expect("edit");
    assert_eq!(edited.id, p.id);
    assert_eq!(edited.next_run, Some(utc("2027-01-01T10:30:00Z")));
}

#[tokio::test]
async fn an_edit_that_does_not_fit_is_refused() {
    let (_dir, store) = store();
    let ordinary = store
        .add(plan(daily("09:00"), Tz::UTC), utc(CREATED))
        .await
        .expect("add");
    let check = add_check(&store).await;
    let before = lines(&store).len();
    let once = || {
        Some(Rule::Once {
            at: super::local(2027, 2, 1, 9, 0),
        })
    };
    let now = utc(CREATED);
    let labels = Some(vec!["News".to_string()]);
    let bad_label = Some(vec!["a b".to_string()]);
    let often = Some(Rule::Every { secs: 299 });
    for refused in [
        store.edit(&ordinary.id, None, labels, now).await,
        store.edit(&check.id, once(), None, now).await,
        store.edit(&check.id, often, None, now).await,
        store.edit(&check.id, None, bad_label, now).await,
    ] {
        assert!(matches!(refused, Err(PlanError::Check(_))), "{refused:?}");
    }
    let past = store
        .edit(&ordinary.id, once(), None, utc("2027-03-01T00:00:00Z"))
        .await;
    assert!(matches!(past, Err(PlanError::InvalidRule(_))), "{past:?}");
    let unknown = store.edit("ffffffffffff", once(), None, now).await;
    assert!(matches!(unknown, Err(PlanError::UnknownPlan(_))));
    assert_eq!(lines(&store).len(), before, "a refused edit writes nothing");
}

/// Criteria 8 and 10, the fold alone: `done` moves the position, a failure
/// and a `done` without a position do not, and the last error stays readable.
#[tokio::test]
async fn the_position_moves_only_when_a_slot_is_done() {
    let (_dir, store) = store();
    let check = add_check(&store).await;
    let id = check.id.clone();
    let first = check.check_state.as_ref().expect("state").position.clone();
    assert_eq!(first.after, utc(CREATED), "mail from before is not new");
    let slot1 = utc("2027-01-01T00:15:00Z");
    let slot2 = utc("2027-01-01T00:30:00Z");
    let slot3 = utc("2027-01-01T00:45:00Z");
    let moved = CheckNote {
        items: 2,
        left_out: 0,
        position: Position {
            after: slot1,
            seen: vec!["m1".to_string(), "m2".to_string()],
        },
        slack: None,
        gap: None,
    };
    let apply = async |records: Vec<PlanRecord>| {
        store.apply_many(|_| Ok(records)).await.expect("records");
        read(&store, &id).await
    };

    // The batch of a posted slot alone moves nothing.
    let posted = apply(vec![
        fired(&id, slot1, None),
        fired(&id, slot1, Some(moved.clone())),
    ])
    .await;
    let state = posted.check_state.as_ref().expect("state");
    assert_eq!(
        (&state.position, &state.batch),
        (&first, &Some(moved.clone()))
    );

    let failed = apply(vec![settled(
        &id,
        slot1,
        RunState::Failed,
        Some("no reply"),
        Some(moved.clone()),
    )])
    .await;
    let state = failed.check_state.as_ref().expect("state");
    assert_eq!(state.position, first, "a failure keeps the position");
    assert_eq!(state.last_result, Some(CheckResult::Failed));
    assert_eq!(state.last_error.as_deref(), Some("no reply"));

    let done = apply(vec![
        fired(&id, slot2, Some(moved.clone())),
        settled(&id, slot2, RunState::Done, None, Some(moved.clone())),
    ])
    .await;
    let state = done.check_state.as_ref().expect("state");
    assert_eq!(state.position, moved.position);
    assert_eq!(state.last_result, Some(CheckResult::Reported));
    assert_eq!((state.new_items, state.last_checked_at), (2, Some(slot2)));
    assert_eq!(state.last_thread.as_deref(), Some("thr_0"));
    assert_eq!(state.last_error.as_deref(), Some("no reply"));
    assert_eq!(state.last_error_at, Some(slot1));

    // An older build settles without a position: not trusted as a success.
    let bare = apply(vec![
        fired(&id, slot3, None),
        settled(&id, slot3, RunState::Done, None, None),
    ])
    .await;
    let state = bare.check_state.as_ref().expect("state");
    assert_eq!(state.position, moved.position);
    assert_eq!(state.last_result, Some(CheckResult::Failed));
}
