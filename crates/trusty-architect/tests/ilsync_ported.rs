//! #12294 W3e-3: `test_il_dashboard_sync.py`'s planner and shape tests, ported one to one.
//!
//! Each test keeps the Python name. The script's `plan(il, items, il_project)`
//! looks archived entries up through `datg`; here the lookup finds none, as
//! the Python fixtures have no archive. The end-to-end classes are in
//! `ilsync_e2e.rs`. `PollWiring` is not ported: it tests `fleet-poll.py`'s
//! wiring, which this port leaves unchanged.

use std::collections::HashMap;
use std::time::Duration;

use trusty_architect::FakeClock;
use trusty_architect::il::Json;
use trusty_architect::ilsync::docs::default_goal;
use trusty_architect::ilsync::docs::{new_decision, new_pm_decision, new_task, split_opts};
use trusty_architect::ilsync::plan::{
    il_outcome, page_parked, park_body, plan, plan_il_closes, plan_items, plan_mirror,
    plan_parking, plan_progress,
};
use trusty_architect::ilsync::pm::{pm_answered, pm_candidates, pm_stores};
use trusty_architect::ilsync::run::{Cx, log_overwrites};
use trusty_architect::ilsync::{CONFLICT, real_error};

const NOW: f64 = 1_792_216_800.0;

/// #12294: a made-up ledger code; every planner here gets it as the script's `prefix`.
const PREFIX: &str = "zq-";

fn j(text: &str) -> Json {
    Json::parse(text).expect("fixture json")
}

fn il() -> Json {
    j(r#"{"tasks": [
        {"id": "zq-T01", "goal": "zq-G01", "title": "open one", "status": "open"},
        {"id": "zq-T02", "goal": "zq-G05", "title": "has item", "status": "open", "pct": 40},
        {"id": "zq-T03", "goal": "zq-G01", "title": "parked", "status": "parked"},
        {"id": "zq-T04", "goal": "zq-G01", "title": "closed", "status": "done", "outcome": "shipped abc"}]}"#)
}

fn item_v(id: &str, il: Option<&str>, status: &str, v: i64) -> Json {
    let il = il.map_or(Json::Null, Into::into);
    let data = trusty_architect::il::json::obj([
        ("kind", "task".into()),
        ("il", il),
        ("status", status.into()),
    ]);
    trusty_architect::il::json::obj([("id", id.into()), ("version", Json::Int(v)), ("data", data)])
}

fn item(id: &str, il: Option<&str>) -> Json {
    item_v(id, il, "open", 1)
}

fn set_data(it: &mut Json, key: &str, v: Json) {
    it.get_mut("data").expect("data").set(key, v);
}

fn ids(v: &[Json]) -> Vec<String> {
    v.iter().map(|t| t.s("id").to_owned()).collect()
}

fn none(_: &str) -> Option<Json> {
    None
}

fn new_item(t: &Json, il: Option<&Json>) -> Json {
    let mut warn = String::new();
    new_task(t, PREFIX, il, "2026-10-17T06:00:00Z", &mut warn).expect("new_item")
}

fn decision(i: &Json, il: Option<&Json>) -> Json {
    decision_with(i, PREFIX, il)
}

fn decision_with(i: &Json, prefix: &str, il: Option<&Json>) -> Json {
    let mut warn = String::new();
    new_decision(i, prefix, il, None, STAMP, &mut warn).expect("new_decision")
}

/// The `now_utc()` every doc built here is stamped with.
const STAMP: &str = "2026-10-17T06:00:00Z";

// ---- class Plan ----

#[test]
fn test_plan() {
    let items = [
        item("T10", Some("zq-T02")),
        item("T11", Some("zq-T04")),
        item_v("T12", Some("zq-T02"), "done", 1),
    ];
    let (creates, closes) = plan(&il(), &items, &mut none, PREFIX).expect("plan");
    assert_eq!(ids(&creates), ["zq-T01", "zq-T03"]);
    let got: Vec<(String, String)> = closes
        .iter()
        .map(|c| (c.0.clone(), c.2.s("outcome").to_owned()))
        .collect();
    assert_eq!(got, [("T11".to_owned(), "shipped abc".to_owned())]);
}

#[test]
fn test_parked_overflow_task_gets_a_parked_item_once() {
    let il = j(
        r#"{"tasks": [{"id": "zq-T8e", "goal": "zq-G04", "title": "over cap", "status": "parked", "overflow": true}]}"#,
    );
    let (creates, _) = plan(&il, &[], &mut none, PREFIX).expect("plan");
    assert_eq!(ids(&creates), ["zq-T8e"]);
    let d = new_item(&creates[0], None);
    let pk = d.get("parked").expect("parked");
    assert_eq!(
        (d.s("status"), pk.s("reason"), pk.s("by"), d.s("goal")),
        ("open", "overflow", "architect", "G04")
    );
    let mut made = item("T20", Some("zq-T8e"));
    set_data(&mut made, "parked", pk.clone());
    assert!(
        plan(&il, std::slice::from_ref(&made), &mut none, PREFIX)
            .expect("plan")
            .0
            .is_empty()
    );
    let p = plan_parking(&il, &[made], &[], PREFIX).expect("parking");
    assert!(p.parks.is_empty() && p.reopens.is_empty());
}

#[test]
fn test_done_dashboard_item_does_not_count_as_open() {
    let (creates, _) = plan(
        &il(),
        &[item_v("T12", Some("zq-T02"), "done", 1)],
        &mut none,
        PREFIX,
    )
    .expect("plan");
    assert!(ids(&creates).contains(&"zq-T02".to_owned()));
}

#[test]
fn test_plan_parking() {
    let il = j(
        r#"{"tasks": [{"id": "zq-T03", "status": "parked", "overflow": true}, {"id": "zq-T05", "status": "parked"},
        {"id": "zq-T01", "status": "open"}]}"#,
    );
    let sp = j(
        r#"{"until": null, "choice": "indefinite", "reason": "overflow", "at": "x", "by": "architect"}"#,
    );
    let owner = j(
        r#"{"until": "2026-12-01", "choice": "until", "reason": "overflow", "at": "x", "by": "Quinn"}"#,
    );
    let pk = |i: &str, il: &str, parked: &Json| {
        let mut it = item(i, Some(il));
        set_data(&mut it, "parked", parked.clone());
        it
    };
    let items = [
        item("T1", Some("zq-T03")),
        item("T2", Some("zq-T05")),
        pk("T3", "zq-T01", &sp),
        item("T4", Some("zq-T01")),
        item("T5", None),
        item("T6", Some("zq-T99")),
        pk("T7", "zq-T01", &owner),
        pk("T8", "zq-T05", &sp),
    ];
    let p = plan_parking(&il, &items, &[], PREFIX).expect("parking");
    assert_eq!(
        p.parks,
        [
            ("T1".to_owned(), 1, "overflow".to_owned()),
            ("T2".to_owned(), 1, String::new())
        ]
    );
    assert_eq!(p.reopens, [("T3".to_owned(), 1)]);
    assert_eq!(p.il_parks, [("zq-T01".to_owned(), "T7".to_owned())]);
    let un: Vec<&str> = p.unlinked.iter().map(|u| u.0.as_str()).collect();
    assert_eq!(un, ["T5", "T6"]);
    let body = park_body("overflow", "now");
    assert_eq!(body.s("status"), "open");
    let legacy = plan_parking(
        &il,
        &[
            item_v("L1", Some("zq-T05"), "parked", 1),
            item_v("L2", Some("zq-T01"), "parked", 1),
        ],
        &[],
        PREFIX,
    )
    .expect("legacy");
    assert_eq!(legacy.parks, [("L1".to_owned(), 1, String::new())]);
    assert_eq!(legacy.reopens, [("L2".to_owned(), 1)]);
    let mut open = j(r#"{"status": "open"}"#);
    open.set("parked", body.get("parked").expect("parked").clone());
    assert!(page_parked(&open));
    assert!(!page_parked(&j(r#"{"status": "open", "parked": null}"#)));
}

#[test]
fn test_new_item_goal_is_the_mapped_dashboard_id_not_the_suffix() {
    let il =
        j(r#"{"goals": [{"id": "zq-G0b", "maps": "G01", "title": "g", "rank": 1}], "tasks": []}"#);
    let t = j(r#"{"id": "zq-T01", "goal": "zq-G0b", "title": "x", "status": "open"}"#);
    assert_eq!(new_item(&t, Some(&il)).s("goal"), "G01");
    let mut mapped = t.clone();
    mapped.set("maps", "G14");
    assert_eq!(new_item(&mapped, Some(&il)).s("goal"), "G14");
    let bare =
        j(r#"{"goals": [{"id": "zq-G0b", "maps": "", "title": "g", "rank": 1}], "tasks": []}"#);
    assert_eq!(new_item(&t, Some(&bare)).s("goal"), "G0b");
}

#[test]
fn test_new_item() {
    let il = il();
    let d = new_item(&il.arr("tasks")[1], None);
    assert_eq!((d.s("goal"), d.s("il")), ("G05", "zq-T02"));
    assert_eq!(d.get("projects"), Some(&j(r#"["architect"]"#)));
    assert_eq!(d.get("progress"), Some(&j(r#"{"pct": 40}"#)));
    assert_eq!(
        new_item(&il.arr("tasks")[0], None).get("progress"),
        Some(&j(r#"{"pct": 0}"#))
    );
}

// ---- class Concurrent (the planner half) ----

#[test]
fn test_item_keyed_by_task_field_alone_is_not_recreated() {
    let it = j(
        r#"{"id": "T10", "version": 1, "data": {"kind": "task", "task": "zq-T02", "status": "open"}}"#,
    );
    let (creates, _) = plan(&il(), &[it], &mut none, PREFIX).expect("plan");
    assert!(!ids(&creates).contains(&"zq-T02".to_owned()));
}

// ---- class Decisions ----

fn dec_il() -> Json {
    j(r#"{"items": [
        {"id": "zq-D01", "kind": "question", "status": "open", "goal": "zq-G05", "title": "pick",
         "opts": [{"l": "a", "rec": false}, {"l": "b", "rec": true}]},
        {"id": "zq-D02", "kind": "question", "status": "open", "goal": "", "title": "hand made"},
        {"id": "zq-D03", "kind": "question", "status": "open", "goal": "zq-G01", "title": "linked", "dash": "Dx1"},
        {"id": "zq-A01", "kind": "action", "status": "open", "goal": "zq-G01", "title": "do it"},
        {"id": "zq-D04", "kind": "question", "status": "done", "goal": "zq-G01", "title": "finished", "outcome": "ok"}]}"#)
}

fn dash(i: &str, il: Option<&str>, title: &str, status: &str) -> Json {
    let il = il.map_or(Json::Null, Into::into);
    let data = trusty_architect::il::json::obj([
        ("kind", "question".into()),
        ("il", il),
        ("title", title.into()),
        ("status", status.into()),
    ]);
    trusty_architect::il::json::obj([("id", i.into()), ("version", Json::Int(2)), ("data", data)])
}

fn sorted_ids(v: &[Json]) -> Vec<String> {
    let mut out = ids(v);
    out.sort();
    out
}

fn options(d: &Json) -> Vec<(String, bool)> {
    d.arr("options")
        .iter()
        .map(|o| {
            (
                o.s("label").to_owned(),
                o.get("recommended") == Some(&Json::Bool(true)),
            )
        })
        .collect()
}

#[test]
fn test_creates_skip_linked_titled_and_closed() {
    let items = [
        dash("D9", None, "hand made", "open"),
        dash("D8", Some("zq-D04"), "finished", "open"),
    ];
    let (creates, closes) =
        plan_items(&dec_il(), &items, &mut none, PREFIX, NOW, &[]).expect("plan_items");
    assert_eq!(sorted_ids(&creates), ["zq-A01", "zq-D01"]);
    let got: Vec<(String, String)> = closes
        .iter()
        .map(|c| (c.0.clone(), c.2.s("outcome").to_owned()))
        .collect();
    assert_eq!(got, [("D8".to_owned(), "ok".to_owned())]);
}

#[test]
fn test_existing_il_link_is_not_recreated() {
    let items = [
        dash("D7", Some("zq-D01"), "pick", "open"),
        dash("D6", None, "hand made", "open"),
    ];
    let (creates, _) =
        plan_items(&dec_il(), &items, &mut none, PREFIX, NOW, &[]).expect("plan_items");
    assert_eq!(sorted_ids(&creates), ["zq-A01"]);
}

#[test]
fn test_new_decision_shape() {
    let il = dec_il();
    let d = decision(&il.arr("items")[0], None);
    assert_eq!(
        (d.s("kind"), d.s("goal"), d.s("il"), d.s("session")),
        ("decision", "G05", "zq-D01", "tm-architect")
    );
    assert_eq!(d.get("projects"), Some(&j(r#"["architect"]"#)));
    assert_eq!(
        options(&d),
        [
            ("b (Recommended)".to_owned(), true),
            ("a".to_owned(), false)
        ]
    );
    // The default goal is the script's literal; only the binary's own prefix strips it.
    assert_eq!(
        decision(&il.arr("items")[1], None).s("goal"),
        default_goal()
    );
    let binary = trusty_architect::ilsync::PREFIX;
    assert_eq!(
        decision_with(&il.arr("items")[1], binary, None).s("goal"),
        "G01"
    );
    assert_eq!(decision(&il.arr("items")[3], None).s("kind"), "action");
}

#[test]
fn test_task_link() {
    let st = j(
        r#"{"goals": [{"id": "zq-G05", "maps": "G01"}, {"id": "zq-G01", "maps": "G01"}],
        "tasks": [{"id": "zq-T09", "goal": "zq-G05", "status": "open"}, {"id": "zq-T10", "goal": "zq-G01", "status": "open"},
                  {"id": "zq-T11", "goal": "zq-G01", "status": "open"}]}"#,
    );
    let il = dec_il();
    assert_eq!(decision(&il.arr("items")[0], Some(&st)).s("task"), "zq-T09");
    assert!(
        decision(&il.arr("items")[3], Some(&st))
            .get("task")
            .is_none()
    );
    let mut linked = il.arr("items")[3].clone();
    linked.set("task", "zq-T11");
    assert_eq!(decision(&linked, Some(&st)).s("task"), "zq-T11");
}

#[test]
fn test_options_split_and_always_one_recommended() {
    let d = decision(
        &j(
            r#"{"id": "zq-D05", "goal": "zq-G01", "title": "t", "opts": [{"l": "x*|y|z", "rec": false}]}"#,
        ),
        None,
    );
    let want =
        [("x (Recommended)", true), ("y", false), ("z", false)].map(|(l, r)| (l.to_owned(), r));
    assert_eq!(options(&d), want);
    let d = decision(
        &j(
            r#"{"id": "zq-D06", "goal": "zq-G01", "title": "t", "opts": [{"l": "a", "rec": false}, {"l": "b", "rec": false}]}"#,
        ),
        None,
    );
    assert_eq!(options(&d).iter().filter(|o| o.1).count(), 1);
}

#[test]
fn test_il_closes_follow_done_or_answered_dash_only() {
    let st = j(
        r#"{"items": [{"id": "zq-D0f", "status": "open", "dash": "Dqp"}, {"id": "zq-D0g", "status": "open", "dash": "Dqq"},
        {"id": "zq-A03", "status": "open", "dash": "Bi1"}, {"id": "zq-D0h", "status": "done", "dash": "Dqr"}]}"#,
    );
    let items = j(
        r#"[{"id": "Dqp", "version": 1, "data": {"status": "answered", "answer": "yes"}},
        {"id": "Dqq", "version": 1, "data": {"status": "open"}},
        {"id": "Bi1", "version": 1, "data": {"status": "done", "outcome": "did it"}},
        {"id": "Dqr", "version": 1, "data": {"status": "done"}}]"#,
    );
    let got: Vec<(String, String)> = plan_il_closes(&st, items.as_arr().expect("arr"), PREFIX)
        .iter()
        .map(|(i, it)| (i.s("id").to_owned(), il_outcome(it)))
        .collect();
    let want = [
        ("zq-D0f", "dashboard Dqp answered: yes"),
        ("zq-A03", "dashboard Bi1 done: did it"),
    ];
    assert_eq!(got, want.map(|(a, b)| (a.to_owned(), b.to_owned())));
}

#[test]
fn test_warning_is_not_an_error() {
    assert_eq!(
        real_error("warning: item D1 has no `task`\ndashboard-db: invalid_argument: boom"),
        "dashboard-db: invalid_argument: boom"
    );
    assert_eq!(real_error("warning: only a warning"), "");
}

// ---- class Prior (7f06bcbfe9: every card explained, no answered question asked again) ----

const ASKED_TITLE: &str = "Backup: delete the superseded and partial objects it left behind?";

fn asked() -> Json {
    j(&format!(
        r#"{{"id": "zq-Djc", "kind": "question", "status": "open", "goal": "zq-G05", "title": "{ASKED_TITLE}",
        "opts": [{{"l": "Delete all listed", "rec": true}}, {{"l": "Keep everything"}}]}}"#
    ))
}

fn full_text() -> String {
    "The list comes from the worker's receipt. ".repeat(6)
}

/// The owner's answered card of [`asked`], as the pruned archive keeps it.
fn prior_card() -> Json {
    j(&format!(
        r#"{{"il": "zq-Djc", "kind": "decision", "status": "answered", "answer": "Delete all listed (Recommended)",
        "detail": "{}", "title": "{ASKED_TITLE}", "summary": "s", "created": "2026-12-11T15:10:43Z",
        "options": [{{"label": "Delete all listed (Recommended)", "desc": "I check each replacement first.", "recommended": true}},
                    {{"label": "Keep everything", "desc": "Nothing is deleted.", "recommended": false}}]}}"#,
        full_text()
    ))
}

fn with(mut v: Json, pairs: &[(&str, Json)]) -> Json {
    for (k, x) in pairs {
        v.set(k, x.clone());
    }
    v
}

/// Error arm of the skip branch: without the card the item is created; with it, it is not.
#[test]
fn test_answered_prior_card_blocks_the_create() {
    let il = j(&format!(r#"{{"items": [{}]}}"#, asked().dump()));
    let (creates, _) = plan_items(&il, &[], &mut none, PREFIX, NOW, &[]).expect("plan_items");
    assert_eq!(ids(&creates), ["zq-Djc"]);
    let cards = [prior_card()];
    let (creates, _) = plan_items(&il, &[], &mut none, PREFIX, NOW, &cards).expect("plan_items");
    assert!(creates.is_empty(), "an answered question was asked again");
}

#[test]
fn test_same_id_is_not_the_same_question() {
    let il = j(&format!(r#"{{"items": [{}]}}"#, asked().dump()));
    let cards = [
        with(
            prior_card(),
            &[
                ("selftest", true.into()),
                ("title", "selftest canary 1795168504".into()),
            ],
        ),
        with(
            prior_card(),
            &[(
                "title",
                "Port: read time zones with our own small reader, or add a library?".into(),
            )],
        ),
        with(
            prior_card(),
            &[("answer", "".into()), ("status", "done".into())],
        ),
    ];
    let (creates, _) = plan_items(&il, &[], &mut none, PREFIX, NOW, &cards).expect("plan_items");
    assert_eq!(ids(&creates), ["zq-Djc"]);
    let reworded = [with(
        prior_card(),
        &[(
            "title",
            "Backup: delete the superseded and the partial objects it left behind on the host?"
                .into(),
        )],
    )];
    let (creates, _) = plan_items(&il, &[], &mut none, PREFIX, NOW, &reworded).expect("plan_items");
    assert!(creates.is_empty());
}

#[test]
fn test_unanswered_prior_text_and_options_carry_over() {
    let prior = with(
        prior_card(),
        &[("answer", "".into()), ("status", "done".into())],
    );
    let mut warn = String::new();
    let d = new_decision(&asked(), PREFIX, None, Some(&prior), STAMP, &mut warn).expect("doc");
    assert_eq!(d.s("detail"), full_text().trim());
    let got: Vec<(&str, &str)> = d
        .arr("options")
        .iter()
        .map(|o| (o.s("label"), o.s("desc")))
        .collect();
    assert_eq!(
        got,
        [
            (
                "Delete all listed (Recommended)",
                "I check each replacement first."
            ),
            ("Keep everything", "Nothing is deleted.")
        ]
    );
    assert_eq!((d.s("summary"), d.s("status")), ("s", "open"));
    assert!(d.get("brief_request").is_none());
}

/// Error arm of the downgrade branch: a card with no explanation never reaches the owner's open
/// list, and no text on it sends the owner anywhere.
#[test]
fn test_no_text_goes_to_the_architect_not_to_the_owner() {
    let action = with(
        asked(),
        &[
            ("id", "zq-A09".into()),
            ("kind", "action".into()),
            ("opts", Json::Arr(Vec::new())),
        ],
    );
    for ask in [asked(), action] {
        let d = decision(&ask, None);
        assert_eq!(d.s("status"), "brief_pending", "{}", d.dump());
        let req = d.get("brief_request").expect("brief_request");
        assert_eq!((req.s("at"), req.s("by")), (STAMP, "il-sync"));
        let mut shown = d.clone();
        shown.remove("il");
        let blob = shown.dump().to_lowercase();
        for bad in [
            "ask the owner",
            "mirrored from",
            "no longer explanation",
            "intent ledger",
            "ledger item",
        ] {
            assert!(!blob.contains(bad), "{bad}: {blob}");
        }
    }
}

#[test]
fn test_pm_decision_with_no_text_goes_to_the_architect() {
    let pm = j(
        r#"{"id": "zq-D66", "kind": "question", "status": "open", "title": "prune cadence",
        "opts": [{"l": "a"}, {"l": "b"}]}"#,
    );
    let d = new_pm_decision(&pm, "tm-x", "x/y", STAMP)
        .expect("ok")
        .expect("doc");
    assert_eq!(d.s("status"), "brief_pending");
    assert!(!d.dump().to_lowercase().contains("ask the owner"));
}

// ---- class PmSweep (the planner half; the sweeps are in ilsync_e2e.rs) ----

const PM_NOW: f64 = 1_800_000_000.0;

fn pm() -> Json {
    j(r#"{"items": [
        {"id": "mu-D66", "kind": "question", "status": "open", "title": "prune cadence", "esc": "architect", "task": "mu-T01",
         "opts": [{"l": "a", "rec": false}, {"l": "b*|c", "rec": false}]},
        {"id": "mu-D01", "kind": "question", "status": "open", "title": "old one", "esc": null},
        {"id": "mu-D02", "kind": "question", "status": "open", "title": "young one", "esc": null},
        {"id": "mu-D03", "kind": "question", "status": "open", "title": "cited elsewhere", "esc": "architect"},
        {"id": "mu-D04", "kind": "question", "status": "open", "title": "linked", "esc": "architect"},
        {"id": "mu-D05", "kind": "question", "status": "open", "title": "has answer", "esc": "architect", "answer": "yes"},
        {"id": "mu-D06", "kind": "question", "status": "done", "title": "closed", "esc": "architect"},
        {"id": "mu-A01", "kind": "action", "status": "open", "title": "rotate key", "esc": null}]}"#)
}

fn times() -> HashMap<String, f64> {
    HashMap::from([
        ("mu-D01".to_owned(), PM_NOW - 30.0 * 3600.0),
        ("mu-D02".to_owned(), PM_NOW - 3600.0),
        ("mu-A01".to_owned(), PM_NOW - 48.0 * 3600.0),
    ])
}

fn pm_dash() -> Vec<Json> {
    let v = j(
        r#"[{"id": "D1", "version": 1, "data": {"kind": "decision", "title": "see mu-D03 now", "status": "open"}},
        {"id": "D2", "version": 1, "data": {"kind": "decision", "il": "mu-D04", "title": "x", "status": "answered", "answer": "go"}}]"#,
    );
    v.as_arr().expect("arr").to_vec()
}

#[test]
fn test_candidates_by_esc_or_age_and_skips() {
    let got: Vec<(String, String)> = pm_candidates(&pm(), &pm_dash(), PM_NOW, &times(), None)
        .into_iter()
        .map(|(i, w)| (i.s("id").to_owned(), w))
        .collect();
    let want = [
        ("mu-D66", "esc=architect"),
        ("mu-D01", "open 30h"),
        ("mu-A01", "open 48h"),
    ];
    assert_eq!(got, want.map(|(a, b)| (a.to_owned(), b.to_owned())));
}

#[test]
fn test_cited_id_match_is_exact() {
    let dash = [j(
        r#"{"id": "D1", "version": 1, "data": {"title": "mu-D660 is another", "status": "open"}}"#,
    )];
    let got = pm_candidates(&pm(), &dash, PM_NOW, &times(), None);
    assert!(got.iter().any(|(i, _)| i.s("id") == "mu-D66"));
}

#[test]
fn test_shapes() {
    let pm = pm();
    let d = new_pm_decision(&pm.arr("items")[0], "tm-widget-01", "acme/widgets", STAMP)
        .expect("ok")
        .expect("doc");
    assert_eq!(
        (d.s("kind"), d.s("il"), d.s("task"), d.s("title")),
        (
            "decision",
            "mu-D66",
            "mu-T01",
            "tm-widget-01: prune cadence"
        )
    );
    assert_eq!(d.get("projects"), Some(&j(r#"["acme/widgets"]"#)));
    let want =
        [("b (Recommended)", true), ("a", false), ("c", false)].map(|(l, r)| (l.to_owned(), r));
    assert_eq!(options(&d), want);
    let b = new_pm_decision(&pm.arr("items")[7], "tm-x", "x/y", STAMP)
        .expect("ok")
        .expect("doc");
    assert_eq!(
        (b.s("kind"), b.get("options").is_some()),
        ("blocker", false)
    );
    assert!(
        new_pm_decision(&pm.arr("items")[1], "tm-x", "x", STAMP)
            .expect("ok")
            .is_none()
    );
    let mut full = pm.arr("items")[0].clone();
    full.set("text", "the full proposal");
    let doc = new_pm_decision(&full, "tm-x", "x", STAMP)
        .expect("ok")
        .expect("doc");
    assert!(
        doc.s("summary")
            .contains("prune cadence\nthe full proposal"),
        "{}",
        doc.s("summary")
    );
}

#[test]
fn test_string_opts_and_per_session_stores() {
    let got = split_opts(Some(&j(r#"["plain", {"l": "b", "rec": true}]"#))).expect("split");
    assert_eq!(got, [("plain".to_owned(), false), ("b".to_owned(), true)]);
    let d = tempfile::tempdir().expect("tempdir");
    for sub in [
        "a/r/.trusty-mpm/datg/tm-r",
        "a/q/.trusty-mpm/datg",
        "architect/.trusty-mpm/datg",
    ] {
        std::fs::create_dir_all(d.path().join(sub)).expect("mkdir");
        std::fs::write(d.path().join(sub).join("state.json"), "").expect("write");
    }
    let mut got: Vec<(String, Option<String>)> = pm_stores(d.path())
        .into_iter()
        .map(|s| (s.rel, s.sess))
        .collect();
    got.sort();
    assert_eq!(
        got,
        [
            ("a/q".to_owned(), None),
            ("a/r".to_owned(), Some("tm-r".to_owned()))
        ]
    );
}

#[test]
fn test_dedupe_is_per_project() {
    let pm = j(
        r#"{"items": [{"id": "ai-D01", "kind": "question", "status": "open", "title": "t", "esc": "architect"}]}"#,
    );
    let dash = [j(
        r#"{"id": "D1", "version": 1, "data": {"il": "ai-D01", "projects": ["a/ai-rankings"], "status": "open", "summary": "ai-D01"}}"#,
    )];
    assert!(pm_candidates(&pm, &dash, PM_NOW, &HashMap::new(), Some("a/ai-rankings")).is_empty());
    assert_eq!(
        pm_candidates(&pm, &dash, PM_NOW, &HashMap::new(), Some("b/aria")).len(),
        1
    );
}

#[test]
fn test_answered_mirror_is_reported_not_written() {
    let dash = pm_dash();
    let got: Vec<(String, String)> = pm_answered(&pm(), &dash)
        .into_iter()
        .map(|(it, pid)| (it.s("id").to_owned(), pid))
        .collect();
    assert_eq!(got, [("D2".to_owned(), "mu-D04".to_owned())]);
}

// ---- class Mirror (the planner and write half) ----

fn mirror_il() -> Json {
    j(
        r#"{"tasks": [{"id": "zq-T02", "status": "open", "pct": 40, "progress_note": "built", "progress_at": "2026-11-17T20:00:00Z",
        "remaining": "review", "est_in": 200, "est_out": 1000, "act_in": 105, "act_out": 500, "act_models": "opus-4-7 1k"}]}"#,
    )
}

#[test]
fn test_mirror_copies_pct_note_remaining_tokens_and_is_idempotent() {
    let il = mirror_il();
    let mut it = item("T10", Some("zq-T02"));
    set_data(&mut it, "progress", j(r#"{"pct": 5}"#));
    set_data(&mut it, "progress_at", "2026-11-17T19:00:00Z".into());
    let plan = plan_mirror(&il, std::slice::from_ref(&it), PREFIX).expect("mirror");
    assert_eq!(plan.len(), 1);
    let (iid, ver, body, over) = &plan[0];
    let prog = body.get("progress").expect("progress");
    assert_eq!(
        (
            iid.as_str(),
            *ver,
            prog.i("pct"),
            prog.s("basis"),
            body.s("remaining")
        ),
        ("T10", 1, Some(40), "built", "review")
    );
    let tok = body.get("tokens").expect("tokens");
    assert_eq!((tok.i("act_out"), tok.i("est_in")), (Some(500), Some(200)));
    assert!(tok.s("label").contains("act 105/500"), "{}", tok.s("label"));
    assert_eq!(over, &[("pct".to_owned(), Json::Int(5), Json::Int(40))]);
    for (k, v) in body.entries() {
        set_data(&mut it, k, v.clone());
    }
    assert!(plan_mirror(&il, &[it], PREFIX).expect("mirror").is_empty());
}

#[test]
fn test_hand_edit_is_overwritten_even_when_newer() {
    let mut it = item("T10", Some("zq-T02"));
    set_data(
        &mut it,
        "progress",
        j(r#"{"pct": 90, "estimated_at": "2026-11-17T20:00:00Z"}"#),
    );
    set_data(&mut it, "progress_at", "2026-11-17T21:00:00Z".into());
    let plan = plan_mirror(&mirror_il(), &[it], PREFIX).expect("mirror");
    let (_, _, body, over) = &plan[0];
    assert_eq!(body.get("progress").expect("progress").i("pct"), Some(40));
    assert_eq!(over[0], ("pct".to_owned(), Json::Int(90), Json::Int(40)));
    let d = tempfile::tempdir().expect("tempdir");
    let log = d.path().join("x/o.jsonl");
    log_overwrites("T10", &"zq-T02".into(), over, &log, "2026-11-19T00:00:00Z").expect("log");
    let text = std::fs::read_to_string(&log).expect("read");
    assert_eq!(
        j(text.lines().next().expect("line")).i("item_value"),
        Some(90)
    );
}

#[test]
fn test_closed_or_unlinked_items_are_left_alone() {
    let items = [
        item_v("T10", Some("zq-T02"), "done", 1),
        item("T11", None),
        item("T12", Some("zq-T77")),
    ];
    assert!(
        plan_mirror(&mirror_il(), &items, PREFIX)
            .expect("mirror")
            .is_empty()
    );
}

/// A dashboard-db stand-in: `list items` prints `items.json`; an update
/// records its `--if-version` and exits 3 on the first call (or every call
/// when `always` exists).
const DB_STUB: &str = r#"d=$(dirname "$0")
if [ "$1" = list ]; then cat "$d/items.json"; exit 0; fi
echo "$7" >> "$d/versions"
n=$(wc -l < "$d/versions")
if [ -f "$d/always" ] || [ "$n" -eq 1 ]; then echo "if_version $7 but current version is 2" >&2; exit 3; fi
echo '{"version": 3}'
"#;

struct Stub {
    dir: tempfile::TempDir,
}

impl Stub {
    fn new(items: &str, always: bool) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("db.sh"), DB_STUB).expect("stub");
        std::fs::write(dir.path().join("items.json"), items).expect("items");
        if always {
            std::fs::write(dir.path().join("always"), "").expect("always");
        }
        Self { dir }
    }

    fn versions(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.dir.path().join("versions")).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }
}

fn mirror_with(stub: &Stub, body: &Json) -> i32 {
    let clock = FakeClock::new(NOW);
    let environ = vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())];
    let env = |_: &str| None;
    let cx = Cx {
        datg: vec!["/bin/false".to_owned()],
        db: vec![
            "/bin/sh".to_owned(),
            stub.dir.path().join("db.sh").to_string_lossy().into_owned(),
        ],
        environ: &environ,
        db_root: None,
        clock: &clock,
        owner: "Quinn".to_owned(),
        parked: Vec::new(),
        mirror_log: stub.dir.path().join("ow.jsonl"),
        needs_path: stub.dir.path().join("needs.json"),
        il_schedule: stub.dir.path().join("il-schedule.json"),
        env: &env,
        lock_wait: Duration::from_secs(1),
        prefix: PREFIX,
    };
    let mut bumped = HashMap::new();
    cx.mirror_write("T10", 1, body, &mut bumped, &mirror_il(), 3)
        .expect("mirror_write")
        .code
}

#[test]
fn test_conflict_is_retried_with_fresh_version_never_dropped() {
    let it = item("T10", Some("zq-T02"));
    let body = plan_mirror(&mirror_il(), std::slice::from_ref(&it), PREFIX).expect("mirror")[0]
        .2
        .clone();
    let mut fresh = it.clone();
    fresh.set("version", Json::Int(2));
    let items = format!("[{}]", fresh.dump());
    let stub = Stub::new(&items, false);
    assert_eq!(
        (mirror_with(&stub, &body), stub.versions()),
        (0, vec!["1".to_owned(), "2".to_owned()])
    );
    let stub = Stub::new(&items, true);
    assert_eq!(
        (mirror_with(&stub, &body), stub.versions().len()),
        (CONFLICT, 3)
    );
}

#[test]
fn test_conflict_when_the_item_vanished_returns_the_error() {
    let it = item("T10", Some("zq-T02"));
    let body = plan_mirror(&mirror_il(), &[it], PREFIX).expect("mirror")[0]
        .2
        .clone();
    let stub = Stub::new("[]", true);
    assert_eq!(mirror_with(&stub, &body), CONFLICT);
}

// ---- class Progress ----

fn progress_il(at: &str) -> Json {
    let mut t = j(r#"{"id": "zq-T02", "status": "open", "pct": 40, "progress_note": "built"}"#);
    t.set("progress_at", at);
    trusty_architect::il::json::obj([("tasks", Json::Arr(vec![t]))])
}

#[test]
fn test_il_progress_updates_existing_item_with_note() {
    let mut it = item("T10", Some("zq-T02"));
    set_data(&mut it, "progress", j(r#"{"pct": 0}"#));
    set_data(&mut it, "progress_at", "2026-11-17T19:00:00Z".into());
    let out = plan_progress(&progress_il("2026-11-17T20:00:00Z"), &[it], PREFIX).expect("progress");
    let want = (
        "T10".to_owned(),
        1,
        j(r#"{"pct": 40, "note": "built"}"#),
        Json::from("2026-11-17T20:00:00Z"),
    );
    assert_eq!(out, [want]);
}

#[test]
fn test_older_il_value_does_not_overwrite_newer_manual_edit() {
    let mut it = item("T10", Some("zq-T02"));
    set_data(&mut it, "progress", j(r#"{"pct": 90}"#));
    set_data(&mut it, "progress_at", "2026-11-17T21:00:00Z".into());
    assert!(
        plan_progress(&progress_il("2026-11-17T20:00:00Z"), &[it], PREFIX)
            .expect("progress")
            .is_empty()
    );
}
