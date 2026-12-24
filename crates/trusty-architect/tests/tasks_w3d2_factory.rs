//! Parity of the `factory_tasks.py` port with the frozen script (#12293).
//!
//! Every expected value was printed by Python 3 running the Architect's
//! script on synthetic inputs: `tests/fixtures/tasks_w3d2/gen_factory.py`.
//! Rig values the script hard-codes are replaced with synthetic ones in both
//! the generator and these tests.

use std::path::Path;

use trusty_architect::il::json::Json;
use trusty_architect::tasks::track::drive_io::dumps;
use trusty_architect::tasks::track::factory::{
    DashWrite, FactoryRig, Store, check, is_factory_report, last_done_msg, parse_cadence,
    record_dash_writes, seed, summarize,
};
use trusty_architect::tasks::track::factory_send::{
    CuePorts, Relayed, SendPass, SendPaths, auto_send, overdue_alert_parts, send_text,
};
use trusty_architect::tasks::track::shadow::ShadowRoot;
use trusty_architect::tasks::track::steer::Item;

fn fixture() -> Json {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tasks_w3d2/factory.json");
    Json::parse(&std::fs::read_to_string(p).expect("fixture")).expect("fixture json")
}

fn rig() -> FactoryRig {
    FactoryRig {
        owner_label: "Owner".into(),
        extra: vec!["tm-extra".into(), "tm-a".into()],
        aliases: vec![("tm-a".into(), vec!["tm-a-old".into()])],
        actions: vec![(
            "tm-mon".into(),
            vec!["Watch the repo".into(), "Send one `done` line".into()],
        )],
    }
}

fn docs(f: &Json, coll: &str) -> Vec<Item> {
    f.get("docs")
        .expect("docs")
        .arr(coll)
        .iter()
        .map(|i| Item {
            id: i.s("id").to_owned(),
            version: i.i("version").expect("version"),
            data: i.get("data").expect("data").clone(),
        })
        .collect()
}

/// A temp inbox holding the fixture's `pm-messages.jsonl`.
fn inbox(f: &Json) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("tmp");
    std::fs::write(tmp.path().join("pm-messages.jsonl"), f.s("pm")).expect("pm");
    tmp
}

fn writes_json(ws: &[DashWrite]) -> Json {
    Json::Arr(ws.iter().map(DashWrite::to_json).collect())
}

#[test]
fn factory_rules_match_python() {
    let f = fixture();
    for c in f.arr("cadence") {
        let c = c.as_arr().expect("pair");
        let got = match parse_cadence(&c[0]) {
            Ok(h) => Json::Obj(vec![("ok".into(), Json::Int(h))]),
            Err(e) => Json::Obj(vec![("error".into(), e.into())]),
        };
        assert_eq!(got, c[1], "{:?}", c[0]);
    }
    for c in f.arr("summaries") {
        let c = c.as_arr().expect("pair");
        assert_eq!(
            summarize(c[0].as_str().expect("s")),
            c[1].s_or(),
            "{:?}",
            c[0]
        );
    }
    for c in f.arr("reports") {
        let c = c.as_arr().expect("pair");
        assert_eq!(
            Json::Bool(is_factory_report(Some(&c[0]))),
            c[1],
            "{:?}",
            c[0]
        );
    }
    let tmp = inbox(&f);
    for (s, want) in f.get("last_done").expect("last_done").entries() {
        let got = match last_done_msg(s, tmp.path(), &rig()).expect("read") {
            Some((t, text)) => Json::Arr(vec![Json::Float(t), text.into()]),
            None => Json::Null,
        };
        assert_eq!(&got, want, "{s}");
    }
    assert_eq!(
        last_done_msg("tm-a", &tmp.path().join("absent"), &rig()),
        Ok(None),
        "no file reads as no run"
    );
}

trait SOr {
    fn s_or(&self) -> &str;
}
impl SOr for Json {
    fn s_or(&self) -> &str {
        self.as_str().expect("string")
    }
}

#[test]
fn factory_check_matches_python() {
    let f = fixture();
    let now = 1_795_176_000.0;
    let tmp = inbox(&f);
    let (items, sessions) = (docs(&f, "items"), docs(&f, "sessions"));
    for (key, write) in [("check", true), ("check_nowrite", false)] {
        let got = check(now, &items, &sessions, tmp.path(), &rig(), write).expect("check");
        let want = f.get(key).expect("case");
        let overdue: Vec<Json> = got
            .overdue
            .iter()
            .map(|(i, s, n)| {
                Json::Arr(vec![
                    i.as_str().into(),
                    s.as_str().into(),
                    n.as_str().into(),
                ])
            })
            .collect();
        assert_eq!(
            &Json::Arr(overdue),
            want.get("overdue").expect("overdue"),
            "{key}"
        );
        assert_eq!(
            &writes_json(&got.writes),
            want.get("writes").expect("writes"),
            "{key}"
        );
    }
    let rows = check(now, &items, &sessions, tmp.path(), &rig(), true)
        .expect("check")
        .overdue;
    let parts = |r: Option<(String, String)>| {
        r.map_or(Json::Null, |(a, b)| Json::Arr(vec![a.into(), b.into()]))
    };
    assert_eq!(
        &parts(overdue_alert_parts(&rows)),
        f.get("alert").expect("alert")
    );
    let one = [("T01".into(), "tm-a".into(), "2026-11-20T08:00:00Z".into())];
    assert_eq!(
        &parts(overdue_alert_parts(&one)),
        f.get("alert_one").expect("one")
    );
    assert_eq!(parts(overdue_alert_parts(&[])), Json::Null);
}

#[test]
fn factory_check_fails_closed_on_a_malformed_item_or_line() {
    let f = fixture();
    let tmp = inbox(&f);
    let mut items = docs(&f, "items");
    items[0]
        .data
        .get_mut("factory")
        .expect("f")
        .remove("cadence");
    let err = check(1_795_176_000.0, &items, &[], tmp.path(), &rig(), true);
    assert!(
        err.is_err_and(|e| e.contains("cadence")),
        "a missing cadence raised"
    );
    std::fs::write(tmp.path().join("pm-messages.jsonl"), "[\"tm-a\"]\n").expect("pm");
    assert!(
        last_done_msg("tm-a", tmp.path(), &rig()).is_err(),
        "a non-object line naming the session raised"
    );
}

#[test]
fn factory_seed_matches_python() {
    let f = fixture();
    let tmp = inbox(&f);
    let (items, sessions, goals) = (docs(&f, "items"), docs(&f, "sessions"), docs(&f, "goals"));
    let store = Store {
        items: &items,
        sessions: &sessions,
        goals: &goals,
    };
    let mut ids = ["T10", "T11", "T12", "T13", "T14"]
        .into_iter()
        .map(str::to_owned);
    let (made, writes) = seed(
        1_795_176_000.0,
        &store,
        "daily",
        false,
        tmp.path(),
        &rig(),
        &mut || ids.next(),
    )
    .expect("seed");
    let want = f.get("seed").expect("seed");
    let made: Vec<Json> = made
        .iter()
        .map(|(i, s)| Json::Arr(vec![i.as_str().into(), s.as_str().into()]))
        .collect();
    assert_eq!(&Json::Arr(made), want.get("made").expect("made"));
    assert_eq!(&writes_json(&writes), want.get("writes").expect("writes"));
    let (_, none) = seed(
        1_795_176_000.0,
        &store,
        "daily",
        true,
        tmp.path(),
        &rig(),
        &mut || Some("T20".into()),
    )
    .expect("dry");
    assert!(none.is_empty(), "a dry run plans no write");
    let exhausted = seed(
        1_795_176_000.0,
        &store,
        "daily",
        false,
        tmp.path(),
        &rig(),
        &mut || None,
    );
    assert!(exhausted.is_err_and(|e| e.contains("no free T ids")));
    let shadow = ShadowRoot::new(tmp.path());
    record_dash_writes(&shadow, &writes).expect("record");
    let log = std::fs::read_to_string(shadow.dashboard_writes()).expect("log");
    assert_eq!(log.lines().count(), writes.len(), "one line per write");
}

struct Ports<'a> {
    idle: &'a Json,
    sends: Vec<(String, String)>,
    /// What `ready` answers with, when it refuses.
    refuse: Option<String>,
    /// The relay's answer.
    answer: Relayed,
    /// The send state read inside each `send`.
    state: Option<std::path::PathBuf>,
    seen: Vec<String>,
}

impl<'a> Ports<'a> {
    fn new(idle: &'a Json) -> Self {
        Self {
            idle,
            sends: Vec::new(),
            refuse: None,
            answer: Relayed::Sent,
            state: None,
            seen: Vec::new(),
        }
    }
}

impl CuePorts for Ports<'_> {
    fn idle(&mut self, session: &str) -> bool {
        self.idle.get(session).is_none_or(Json::truthy)
    }
    fn ready(&mut self, _: &str) -> Result<(), String> {
        self.refuse.clone().map_or(Ok(()), Err)
    }
    fn send(&mut self, session: &str, text: &str) -> (Relayed, String) {
        if let Some(p) = &self.state {
            self.seen
                .push(std::fs::read_to_string(p).expect("state before the send"));
        }
        self.sends.push((session.to_owned(), text.to_owned()));
        let msg = match self.answer {
            Relayed::Sent => "ok",
            Relayed::Refused => "SKIP",
            Relayed::Unknown => "NOT-OURS",
        };
        (self.answer, msg.to_owned())
    }
}

/// `text` without the port's `status` keys, as the script writes the state.
fn python_keys(text: &str) -> String {
    let mut state = Json::parse(text).expect("state json");
    let names: Vec<String> = state.entries().iter().map(|(k, _)| k.clone()).collect();
    for n in names {
        state.get_mut(&n).expect("record").remove("status");
    }
    dumps(&state)
}

fn outcomes(p: &SendPass) -> Vec<(&str, &str)> {
    p.outcomes
        .iter()
        .map(|(s, o)| (s.as_str(), o.as_str()))
        .collect()
}

#[test]
fn factory_auto_send_matches_python() {
    let f = fixture();
    let auto = f.get("auto").expect("auto");
    let tmp = tempfile::tempdir().expect("tmp");
    let shadow = ShadowRoot::new(tmp.path());
    let (items, sessions) = (docs(&f, "items"), docs(&f, "sessions"));
    let mut sends = Vec::new();
    for c in auto.arr("cycles") {
        let mut ports = Ports::new(c.get("idle").expect("idle"));
        let now = match c.get("now") {
            Some(Json::Float(t)) => *t,
            other => panic!("now {other:?}"),
        };
        let band = c.get("band").and_then(Json::as_str);
        let out = auto_send(
            now,
            &items,
            &sessions,
            &mut ports,
            &SendPaths::trial(&shadow),
            &rig(),
            band,
        )
        .expect("auto_send");
        assert_eq!(out.error, None);
        let out: Vec<Json> = out
            .outcomes
            .iter()
            .map(|(s, o)| Json::Arr(vec![s.as_str().into(), o.as_str().into()]))
            .collect();
        assert_eq!(&Json::Arr(out), c.get("out").expect("out"), "at {now}");
        let state = std::fs::read_to_string(shadow.factory_send_state()).expect("state");
        assert_eq!(python_keys(&state), c.s("state"), "state at {now}");
        sends.extend(ports.sends);
    }
    let dir = shadow.dir().display().to_string();
    let sends: Vec<Json> = sends
        .iter()
        .map(|(s, t)| Json::Arr(vec![s.as_str().into(), t.replace(&dir, "<INBOX>").into()]))
        .collect();
    assert_eq!(&Json::Arr(sends), auto.get("sends").expect("sends"));
    let log = std::fs::read_to_string(shadow.factory_send_log()).expect("log");
    assert_eq!(log.replace(&dir, "<INBOX>"), auto.s("log"));
    for (name, text) in auto.get("actions").expect("actions").entries() {
        let got = std::fs::read_to_string(shadow.factory_actions().join(name)).expect("actions");
        assert_eq!(&Json::Str(got), text, "{name}");
    }
    let names: Vec<String> = std::fs::read_dir(tmp.path())
        .expect("read")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["shadow".to_owned()], "nothing outside shadow/");
}

#[test]
fn factory_auto_send_corrupt_state_fails_closed() {
    let f = fixture();
    let tmp = tempfile::tempdir().expect("tmp");
    let shadow = ShadowRoot::new(tmp.path());
    std::fs::create_dir_all(shadow.dir()).expect("mkdir");
    std::fs::write(shadow.factory_send_state(), "{not json").expect("state");
    let idle = Json::Obj(Vec::new());
    let mut ports = Ports::new(&idle);
    let (items, sessions) = (docs(&f, "items"), docs(&f, "sessions"));
    let r = auto_send(
        1_795_176_000.0,
        &items,
        &sessions,
        &mut ports,
        &SendPaths::trial(&shadow),
        &rig(),
        Some("open"),
    );
    assert!(r.is_err(), "the script reset the caps; the port refuses");
    assert!(ports.sends.is_empty(), "no cue sent");
    assert_eq!(
        std::fs::read_to_string(shadow.factory_send_state()).expect("state"),
        "{not json",
        "the state is left for a person"
    );
    std::fs::write(
        shadow.factory_send_state(),
        r#"{"tm-a": {"due": "2026-11-20T08:00:00Z", "sends": "x", "last": 0}}"#,
    )
    .expect("state");
    let r = auto_send(
        1_795_176_000.0,
        &items,
        &sessions,
        &mut ports,
        &SendPaths::trial(&shadow),
        &rig(),
        Some("open"),
    );
    let error = r.expect("a pass").error;
    assert!(
        error.is_some_and(|e| e.contains("sends")),
        "a non-number cap is an error"
    );
    assert!(ports.sends.is_empty(), "no cue sent");
}

#[test]
fn factory_send_text_fails_closed_on_an_unwritable_actions_dir() {
    let f = fixture();
    let tmp = tempfile::tempdir().expect("tmp");
    let shadow = ShadowRoot::new(tmp.path());
    std::fs::create_dir_all(shadow.dir()).expect("mkdir");
    // A file where the actions directory goes: the write fails.
    std::fs::write(shadow.factory_actions(), "").expect("blocker");
    assert!(
        send_text(
            "tm-a",
            &["x".into()],
            1_795_176_000.0,
            &shadow.factory_actions(),
            &rig()
        )
        .is_err()
    );
    let idle = Json::Obj(Vec::new());
    let mut ports = Ports::new(&idle);
    let (items, sessions) = (docs(&f, "items"), docs(&f, "sessions"));
    let r = auto_send(
        1_795_176_000.0,
        &items,
        &sessions,
        &mut ports,
        &SendPaths::trial(&shadow),
        &rig(),
        Some("open"),
    );
    assert!(
        r.expect("a pass").error.is_some(),
        "the script sent a cue naming a missing file"
    );
    assert!(ports.sends.is_empty(), "no cue sent");
    let state = std::fs::read_to_string(shadow.factory_send_state()).expect("state saved");
    assert_eq!(state, "{}", "no send counted for a cue never sent");
}

/// One open factory task for `auto_send`, its `factory` block given as JSON.
fn factory_item(id: &str, factory: &str) -> Item {
    Item {
        id: id.to_owned(),
        version: 1,
        data: Json::parse(&format!(
            r#"{{"kind": "task", "status": "open", "factory": {factory}}}"#
        ))
        .expect("item"),
    }
}

#[test]
fn factory_auto_send_saves_a_counted_send_when_a_later_item_errors() {
    // #12293: item 1 is sent, item 2 errors; item 1's count must be saved,
    // or the next pass re-cues it and MAX_SENDS never binds.
    let due = r#""next_due": "2026-11-20T08:00:00Z""#;
    let cases = [
        (
            factory_item("T02", &format!(r#"{{"session": "tm-b", {due}}}"#)),
            r#"{"tm-b": {"due": "2026-11-20T08:00:00Z", "sends": "x", "last": 0}}"#,
        ),
        (factory_item("T02", &format!("{{{due}}}")), "{}"),
    ];
    for (bad, state) in cases {
        let tmp = tempfile::tempdir().expect("tmp");
        let shadow = ShadowRoot::new(tmp.path());
        std::fs::create_dir_all(shadow.dir()).expect("mkdir");
        std::fs::write(shadow.factory_send_state(), state).expect("state");
        let items = vec![
            factory_item("T01", &format!(r#"{{"session": "tm-a", {due}}}"#)),
            bad,
        ];
        let idle = Json::Obj(Vec::new());
        let now = 1_795_176_000.0;
        for pass in 0..2 {
            let mut ports = Ports::new(&idle);
            let r = auto_send(
                now,
                &items,
                &[],
                &mut ports,
                &SendPaths::trial(&shadow),
                &rig(),
                Some("open"),
            );
            let r = r.expect("a pass");
            assert!(
                r.error.is_some(),
                "{state}: pass {pass}: item 2 is an error"
            );
            // #12301: the first item's outcome is not lost with the error.
            let first = if pass == 0 { "sent" } else { "wait" };
            assert_eq!(outcomes(&r), [("tm-a", first)], "{state}: pass {pass}");
            let sent: Vec<&str> = ports.sends.iter().map(|(s, _)| s.as_str()).collect();
            let want: &[&str] = if pass == 0 { &["tm-a"] } else { &[] };
            assert_eq!(sent, want, "{state}: pass {pass}: tm-a is cued once");
            let saved =
                Json::parse(&std::fs::read_to_string(shadow.factory_send_state()).expect("state"))
                    .expect("state json");
            let rec = saved.get("tm-a").expect("tm-a's send is saved");
            assert_eq!(
                rec.get("sends"),
                Some(&Json::Int(1)),
                "{state}: pass {pass}"
            );
        }
        let log = std::fs::read_to_string(shadow.factory_send_log()).expect("log");
        assert_eq!(log.lines().count(), 1, "{state}: the one send is logged");
    }
}

#[test]
fn factory_send_text_refuses_a_session_name_that_leaves_the_actions_dir() {
    // #12293: the session name becomes a file name under factory-actions/.
    let tmp = tempfile::tempdir().expect("tmp");
    let root = tmp.path().join("root");
    let shadow = ShadowRoot::new(&root);
    let abs = tmp.path().join("abs").display().to_string();
    for bad in [
        "",
        "..",
        "../x",
        "../../escaped",
        "a/b",
        abs.as_str(),
        "a\\b",
        "a..b",
    ] {
        let r = send_text(
            bad,
            &["x".into()],
            1_795_176_000.0,
            &shadow.factory_actions(),
            &rig(),
        );
        assert!(r.is_err(), "{bad:?} is refused");
    }
    assert!(!root.join("escaped.md").exists(), "nothing outside shadow/");
    assert!(
        !tmp.path().join("abs.md").exists(),
        "no absolute path written"
    );
    assert!(
        !shadow.factory_actions().exists(),
        "no actions file written"
    );
    assert!(
        send_text(
            "tm-a",
            &["x".into()],
            1_795_176_000.0,
            &shadow.factory_actions(),
            &rig()
        )
        .is_ok()
    );
}

const NOW: f64 = 1_795_176_000.0;
const DUE: &str = r#""next_due": "2026-11-20T08:00:00Z""#;

/// One due factory task of `tm-a`, and the files of a pass under `tmp`.
fn one_due(tmp: &Path) -> (Vec<Item>, SendPaths) {
    let item = factory_item("T01", &format!(r#"{{"session": "tm-a", {DUE}}}"#));
    (vec![item], SendPaths::inbox(tmp))
}

fn pass(now: f64, items: &[Item], ports: &mut Ports<'_>, paths: &SendPaths) -> SendPass {
    auto_send(now, items, &[], ports, paths, &rig(), Some("open")).expect("a pass")
}

fn saved(paths: &SendPaths) -> Json {
    Json::parse(&std::fs::read_to_string(&paths.state).expect("state")).expect("state json")
}

/// #12301 ruling A: inside the send the record on disk says `sending` and
/// counts the send; after it, `sent`. Ruling H: it is also used up for the
/// script, in case the process dies there; the confirmed answer corrects it.
#[test]
fn factory_send_saves_the_record_before_the_send() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (items, paths) = one_due(tmp.path());
    let idle = Json::Obj(Vec::new());
    let mut ports = Ports::new(&idle);
    ports.state = Some(paths.state.clone());
    let p = pass(NOW, &items, &mut ports, &paths);
    assert_eq!(outcomes(&p), [("tm-a", "sent")]);
    assert_eq!(
        ports.seen,
        [
            r#"{"tm-a": {"due": "2026-11-20T08:00:00Z", "sends": 2, "last": 1795176000.0, "alerted": true, "status": "sending"}}"#
        ]
    );
    assert_eq!(
        dumps(&saved(&paths)),
        r#"{"tm-a": {"due": "2026-11-20T08:00:00Z", "sends": 1, "last": 1795176000.0, "status": "sent"}}"#
    );
}

/// #12301 ruling A: a pass that died in its send left `sending`. The next
/// pass alerts once, sends nothing then or ever again for this due time, and
/// a new due time starts a new record.
#[test]
fn factory_send_crash_between_record_and_send_never_double_sends() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (items, paths) = one_due(tmp.path());
    std::fs::write(
        &paths.state,
        r#"{"tm-a": {"due": "2026-11-20T08:00:00Z", "sends": 2, "last": 1795176000.0, "alerted": true, "status": "sending"}}"#,
    )
    .expect("state");
    let idle = Json::Obj(Vec::new());
    let mut ports = Ports::new(&idle);
    for (at, want) in [
        (NOW + 60.0, "unknown_alert"),
        (NOW + 120.0, "unknown"),
        (NOW + 4000.0, "unknown"),
        (NOW + 90_000.0, "unknown"),
    ] {
        let p = pass(at, &items, &mut ports, &paths);
        assert_eq!(outcomes(&p), [("tm-a", want)], "at {at}");
        assert_eq!(p.error, None);
    }
    assert!(ports.sends.is_empty(), "never sent again");
    let next = [factory_item(
        "T01",
        r#"{"session": "tm-a", "next_due": "2026-11-21T08:00:00Z"}"#,
    )];
    let p = pass(NOW + 90_060.0, &next, &mut ports, &paths);
    assert_eq!(outcomes(&p), [("tm-a", "sent")], "a new due time is new");
}

/// #12301 rulings A and H: a relay that did not confirm (timeout, NOT-OURS)
/// is `unknown`: one alert though `alerted` is true on disk, no second send,
/// and a record the script reads as used up.
#[test]
fn factory_send_unconfirmed_alerts_once_and_is_not_sent_again() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (items, paths) = one_due(tmp.path());
    let idle = Json::Obj(Vec::new());
    let mut ports = Ports::new(&idle);
    ports.answer = Relayed::Unknown;
    let p = pass(NOW, &items, &mut ports, &paths);
    assert_eq!(outcomes(&p), [("tm-a", "unknown_alert")]);
    assert_eq!(
        dumps(&saved(&paths)),
        r#"{"tm-a": {"due": "2026-11-20T08:00:00Z", "sends": 2, "last": 1795176000.0, "alerted": true, "status": "unknown", "unknown_alerted": true}}"#
    );
    ports.answer = Relayed::Sent;
    let p = pass(NOW + 4000.0, &items, &mut ports, &paths);
    assert_eq!(outcomes(&p), [("tm-a", "unknown")]);
    assert_eq!(ports.sends.len(), 1);
    let log = std::fs::read_to_string(&paths.log).expect("log");
    assert!(
        log.contains(r#""ok": false, "result": "NOT-OURS""#),
        "{log}"
    );
}

/// #12301 ruling G: a refusal that typed nothing, and a confirmed cue with no
/// reported run, are each tried once more after 3600 s, then never again.
#[test]
fn factory_send_refused_is_tried_once_more_after_an_hour() {
    for (answer, name) in [(Relayed::Refused, "refused"), (Relayed::Sent, "sent")] {
        let tmp = tempfile::tempdir().expect("tmp");
        let (items, paths) = one_due(tmp.path());
        let idle = Json::Obj(Vec::new());
        let mut ports = Ports::new(&idle);
        ports.answer = answer;
        for (after, want) in [
            (0.0, name),
            (3599.0, "wait"),
            (3600.0, name),
            (7300.0, "maxed_alert"),
            (90_000.0, "maxed"),
        ] {
            let p = pass(NOW + after, &items, &mut ports, &paths);
            assert_eq!(outcomes(&p), [("tm-a", want)], "{name} after {after}");
            assert_eq!(p.error, None);
        }
        assert_eq!(ports.sends.len(), 2, "{name}: at most two sends");
    }
}

/// #12301: no record on disk, no send; and the failed write counts nothing.
#[test]
fn factory_send_state_write_failure_sends_nothing() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (items, paths) = one_due(tmp.path());
    // A directory where the temp file goes: the state write fails.
    let mut blocker = paths.state.clone().into_os_string();
    blocker.push(".tmp");
    std::fs::create_dir_all(&blocker).expect("blocker");
    let idle = Json::Obj(Vec::new());
    let mut ports = Ports::new(&idle);
    let p = pass(NOW, &items, &mut ports, &paths);
    assert!(p.error.is_some());
    assert!(p.outcomes.is_empty());
    assert!(ports.sends.is_empty(), "no cue sent");
    std::fs::remove_dir(&blocker).expect("unblock");
    let p = pass(NOW + 60.0, &items, &mut ports, &paths);
    assert_eq!(outcomes(&p), [("tm-a", "sent")], "nothing was counted");
}

/// #12301: a refused pre-send check stops the pass with no record.
#[test]
fn factory_send_refused_check_sends_nothing_and_counts_nothing() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (items, paths) = one_due(tmp.path());
    let idle = Json::Obj(Vec::new());
    let mut ports = Ports::new(&idle);
    ports.refuse = Some("mode is shadow".to_owned());
    let p = pass(NOW, &items, &mut ports, &paths);
    assert_eq!(p.error.as_deref(), Some("mode is shadow"));
    assert!(ports.sends.is_empty());
    assert_eq!(saved(&paths), Json::Obj(Vec::new()), "no send counted");
}

/// #12301: an empty owner name, `actions` that is no list and an unknown
/// `status` each send nothing.
#[test]
fn factory_send_bad_inputs_send_nothing() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (items, paths) = one_due(tmp.path());
    let idle = Json::Obj(Vec::new());
    let mut ports = Ports::new(&idle);
    let nobody = FactoryRig {
        owner_label: String::new(),
        ..rig()
    };
    let p = auto_send(NOW, &items, &[], &mut ports, &paths, &nobody, Some("open")).expect("pass");
    assert!(p.error.is_some_and(|e| e.contains("owner_name")));
    let odd = [factory_item(
        "T01",
        &format!(r#"{{"session": "tm-a", "actions": "x", {DUE}}}"#),
    )];
    let p = pass(NOW, &odd, &mut ports, &paths);
    assert!(p.error.is_some_and(|e| e.contains("not a list")));
    std::fs::write(
        &paths.state,
        r#"{"tm-a": {"due": "2026-11-20T08:00:00Z", "sends": 1, "last": 0, "status": "x"}}"#,
    )
    .expect("state");
    let p = pass(NOW, &items, &mut ports, &paths);
    assert!(p.error.is_some_and(|e| e.contains("status")));
    assert!(ports.sends.is_empty(), "no cue sent");
}

/// #12301 ruling H: the real script over a state the port wrote. It never
/// sends an `unknown` or a still `sending` cue again, also after its 3600 s;
/// it retries a `sent` and a `refused` one once, and keeps `status`. The
/// records are the ones `factory_send_unconfirmed_alerts_once_and_is_not_sent_again`
/// and `factory_send_saves_the_record_before_the_send` pin as the port's.
#[test]
fn factory_python_reads_the_ports_send_state() {
    let f = fixture();
    let case = f.get("rollback").expect("rollback");
    let cycles = case.arr("cycles");
    assert_eq!(cycles.len(), 2);
    let want = [("tm-a", "maxed", "maxed"), ("tm-f", "maxed", "maxed")]
        .into_iter()
        .chain([("tm-b", "wait", "sent"), ("tm-d", "wait", "sent")]);
    for (s, early, late) in want {
        for (c, outcome) in cycles.iter().zip([early, late]) {
            let pair = Json::Arr(vec![s.into(), outcome.into()]);
            assert!(c.arr("out").contains(&pair), "{s} {outcome}");
        }
    }
    let sent = |c: &Json| -> Vec<String> { c.arr("sent").iter().map(Json::py_str).collect() };
    assert!(sent(&cycles[0]).is_empty());
    assert_eq!(sent(&cycles[1]), ["tm-b", "tm-d"], "after 4000 s");
    for c in cycles {
        let state = Json::parse(c.s("state")).expect("state");
        for (s, status) in [
            ("tm-a", "unknown"),
            ("tm-b", "sent"),
            ("tm-d", "refused"),
            ("tm-f", "sending"),
        ] {
            assert_eq!(state.get(s).expect("record").s("status"), status);
        }
    }
    let tmp = tempfile::tempdir().expect("tmp");
    let paths = SendPaths::inbox(tmp.path());
    std::fs::write(&paths.state, case.s("state_in")).expect("state");
    let idle = Json::parse(r#"{"tm-e": false}"#).expect("idle");
    let mut ports = Ports::new(&idle);
    let p = auto_send(
        NOW + 600.0,
        &docs(&f, "items"),
        &docs(&f, "sessions"),
        &mut ports,
        &paths,
        &rig(),
        Some("open"),
    )
    .expect("pass");
    assert_eq!(
        outcomes(&p),
        [
            ("tm-a", "unknown"),
            ("tm-b", "wait"),
            ("tm-d", "wait"),
            ("tm-e", "busy"),
            ("tm-f", "unknown_alert"),
        ]
    );
    assert!(ports.sends.is_empty());
}

/// #12301: a message file that exists and cannot be read is an error, not
/// "no run": the script read it as no run, which makes a reported run due.
#[test]
fn factory_check_unreadable_messages_is_an_error() {
    let f = fixture();
    let tmp = tempfile::tempdir().expect("tmp");
    std::fs::create_dir(tmp.path().join("pm-messages.jsonl")).expect("a directory");
    let (items, sessions) = (docs(&f, "items"), docs(&f, "sessions"));
    let got = check(NOW, &items, &sessions, tmp.path(), &rig(), true);
    assert!(got.is_err_and(|e| e.contains("pm-messages.jsonl")));
}
