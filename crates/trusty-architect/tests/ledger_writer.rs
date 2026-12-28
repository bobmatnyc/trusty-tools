//! #9758: the PM ledger writer — the prototype's write cases (`test_datg.py`
//! WriteCase, SessionRecordCase, ArchiveCase, SizeAndRotateCase write half),
//! ported, plus AC2 (secret refusal), AC3 (kill recovery), AC5 (prune to the
//! archive), AC6 (tamper), request-id replay and the single-writer rule.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::ledger::rpc::{BatchRequest, BatchResponse, Op, RpcErrorCode, StoreRef};
use trusty_architect::ledger::writer::{self, CommitStep, Faults, Writer};
use trusty_architect::ledger::{LedgerError, StorePaths, init_store};

type R = Result<(), Box<dyn std::error::Error>>;

/// 2026-10-21T10:00:00Z.
const NOW: f64 = 1_792_576_800.0;

/// A test scanner: a `ghp_` token with 16+ trailing characters.
fn scan(text: &str) -> Option<String> {
    let at = text.find("ghp_")?;
    let run = text[at + 4..]
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .count();
    (run >= 16).then(|| "ghp_…".to_owned())
}

struct Store {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    paths: StorePaths,
}

/// Temp dir for a test that races real writers against `writer::LOCK_WAIT`.
///
/// Why: #12176 — each batch holds the store lock across about six fsyncs
/// (journal, log, `state.json`, their directories). On the remote Linux build
/// host's loaded ext4 disk, where the gate runner points `TMPDIR`, that fsync
/// latency times ~35 queued batches pushed a starved writer past the 10 s
/// bound. The test asserts the lock's mutual exclusion, not disk latency, so it
/// runs on tmpfs where the host has one (the #12006 fix for trusty-review).
/// What: a fresh tempdir under `/dev/shm` when that directory exists and
/// accepts one; otherwise the platform default (macOS has no `/dev/shm`).
/// `flock` behaves the same on tmpfs.
/// Test: `ledger_writer_two_concurrent_writers_lose_no_update`.
fn lock_race_tempdir() -> io::Result<tempfile::TempDir> {
    let shm = Path::new("/dev/shm");
    if shm.is_dir()
        && let Ok(dir) = tempfile::Builder::new()
            .prefix("trusty-architect-ledger-")
            .tempdir_in(shm)
    {
        return Ok(dir);
    }
    tempfile::tempdir()
}

impl Store {
    /// `init` code `th`, then goal `th-G01` (the prototype tests' `Base`).
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        Self::new_in(tempfile::tempdir()?)
    }

    /// [`Store::new`] inside `tmp`.
    fn new_in(tmp: tempfile::TempDir) -> Result<Self, Box<dyn std::error::Error>> {
        let root = fs::canonicalize(tmp.path())?;
        let paths = init_store(
            &root.join("codes.json"),
            &root,
            "pm-a",
            "th",
            "2026-10-21T09:00Z",
            &|_| true,
        )?;
        let s = Self {
            _tmp: tmp,
            root,
            paths,
        };
        s.ok(json!([{"op": "add", "kind": "G", "title": "mobile UI", "maps": "G0c"}]))?;
        Ok(s)
    }

    fn store(&self) -> StoreRef {
        StoreRef {
            project: self.root.clone(),
            session: "pm-a".into(),
        }
    }

    fn req(&self, ops: Value, request_id: &str) -> Result<BatchRequest, serde_json::Error> {
        let ops: Vec<Op> = serde_json::from_value(ops)?;
        Ok(BatchRequest {
            store: self.store(),
            request_id: request_id.into(),
            if_v: None,
            ops,
        })
    }

    fn run_with(
        &self,
        faults: &dyn Faults,
        req: &BatchRequest,
    ) -> Result<BatchResponse, LedgerError> {
        let clock = FakeClock::new(NOW);
        let scan = scan;
        let mut w = Writer::new(&clock, &scan);
        w.faults = faults;
        w.batch(req)
    }

    fn run(&self, ops: Value) -> Result<BatchResponse, LedgerError> {
        let req = self.req(ops, "").map_err(LedgerError::Json)?;
        self.run_with(&writer::NoFaults, &req)
    }

    fn ok(&self, ops: Value) -> Result<BatchResponse, Box<dyn std::error::Error>> {
        Ok(self.run(ops)?)
    }

    fn state(&self) -> Value {
        serde_json::from_str(&read(&self.paths.state)).unwrap_or(Value::Null)
    }

    fn log(&self) -> Vec<Value> {
        read(&self.paths.log)
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    /// The parsed `outbox.jsonl` lines (LDG-4.4).
    fn outbox(&self) -> Vec<Value> {
        read(&self.paths.outbox)
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    /// `state.json`, `log.jsonl` and `archive.jsonl` bytes.
    fn files(&self) -> [String; 3] {
        [
            read(&self.paths.state),
            read(&self.paths.log),
            read(&self.paths.archive),
        ]
    }

    fn ids(&self, field: &str) -> Vec<String> {
        let st = self.state();
        st[field].as_array().map_or_else(Vec::new, |a| {
            a.iter()
                .filter_map(|o| o["id"].as_str().map(str::to_owned))
                .collect()
        })
    }
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

fn exit(e: &LedgerError) -> i32 {
    e.code().exit_code()
}

/// `n` copies of `v`, as a JSON array.
fn rep(v: Value, n: usize) -> Value {
    Value::Array(vec![v; n])
}

fn task(title: &str) -> Value {
    json!({"op": "add", "kind": "T", "title": title, "goal": "th-G01"})
}

#[test]
fn ledger_writer_commit_bumps_v_and_leaves_no_temp_or_journal() -> R {
    let s = Store::new()?;
    let v = s.state()["v"].as_u64().ok_or("v")?;
    let resp = s.ok(json!([task("x")]))?;
    assert_eq!((resp.v, s.state()["v"].as_u64()), (v + 1, Some(v + 1)));
    let stray: Vec<_> = fs::read_dir(&s.paths.dir)?
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp.") || n.ends_with(".journal"))
        .collect();
    assert_eq!(stray, Vec::<String>::new());
    Ok(())
}

#[test]
fn ledger_writer_logs_one_line_per_change() -> R {
    let s = Store::new()?;
    let n = s.log().len();
    s.ok(json!([
        {"op": "add", "kind": "D", "title": "which db", "goal": "th-G01", "opts": [{"l": "a", "rec": true}, {"l": "b"}]},
        {"op": "update", "id": "th-D01", "esc": "architect"}
    ]))?;
    let new: Vec<_> = s.log()[n..]
        .iter()
        .map(|x| (x["id"].clone(), x["ev"].clone()))
        .collect();
    assert_eq!(
        new,
        vec![
            (json!("th-D01"), json!("open")),
            (json!("th-D01"), json!("escalated"))
        ]
    );
    Ok(())
}

// #12693: `datg_ops.py` `apply_add` stamps `created` (`now_iso()`, the
// commit's minute) on a new task, right after `outcome` (#11101); a D, A or G
// gets no stamp.
#[test]
fn ledger_writer_add_task_stamps_created_after_outcome() -> R {
    let s = Store::new()?;
    s.ok(json!([
        task("x"),
        {"op": "add", "kind": "D", "title": "which db", "goal": "th-G01"}
    ]))?;
    let st = s.state();
    assert_eq!(st["tasks"][0]["created"], json!("2026-10-21T10:00Z"));
    assert!(
        st["items"][0].get("created").is_none(),
        "a D is not stamped"
    );
    assert!(
        st["goals"][0].get("created").is_none(),
        "a G is not stamped"
    );
    let text = read(&s.paths.state);
    assert!(
        text.contains(r#""outcome":"","created":"2026-10-21T10:00Z"}"#),
        "created follows outcome: {text}"
    );
    Ok(())
}

#[test]
fn ledger_writer_refuses_a_malformed_store_and_leaves_it() -> R {
    let s = Store::new()?;
    fs::write(&s.paths.state, "{not json")?;
    let before = s.files();
    let err = s
        .run(json!([task("x")]))
        .err()
        .ok_or("malformed store was written")?;
    assert_eq!(exit(&err), 2, "{err}");
    assert_eq!(s.files(), before);
    Ok(())
}

#[test]
fn ledger_writer_refuses_a_live_id_and_reuses_an_archived_one() -> R {
    let s = Store::new()?;
    let err = s
        .run(json!([{"op": "add", "kind": "G", "title": "dup", "id": "th-G01"}]))
        .err();
    assert_eq!(err.as_ref().map(exit), Some(2));
    s.ok(json!([{"op": "add", "kind": "T", "title": "t", "goal": "th-G01", "id": "th-T01"}]))?;
    s.ok(json!([task("t2")]))?;
    assert_eq!(s.ids("tasks"), ["th-T01", "th-T02"]);
    s.ok(json!([{"op": "close", "id": "th-T01", "outcome": "merged"}]))?;
    // #10235: the archived id is free again, an explicit add may take it.
    s.ok(json!([{"op": "add", "kind": "T", "title": "t", "goal": "th-G01", "id": "th-T01"}]))?;
    assert_eq!(s.ids("tasks"), ["th-T02", "th-T01"]);
    Ok(())
}

#[test]
fn ledger_writer_batch_is_all_or_nothing() -> R {
    let s = Store::new()?;
    let before = s.files();
    let ops = json!([task("ok"), {"op": "add", "kind": "T", "title": "bad", "goal": "th-G99"}]);
    assert_eq!(s.run(ops).err().as_ref().map(exit), Some(2));
    assert_eq!(s.files(), before);
    Ok(())
}

#[test]
fn ledger_writer_done_needs_outcome_and_close_archives() -> R {
    let s = Store::new()?;
    s.ok(json!([task("t")]))?;
    let err = s
        .run(json!([{"op": "update", "id": "th-T01", "status": "done"}]))
        .err();
    assert_eq!(err.as_ref().map(exit), Some(2));
    s.ok(json!([{"op": "close", "id": "th-T01", "outcome": "merged"}]))?;
    assert_eq!(s.ids("tasks"), Vec::<String>::new());
    let line: Value =
        serde_json::from_str(read(&s.paths.archive).lines().last().ok_or("archive")?)?;
    assert_eq!(
        (&line["item"]["id"], &line["item"]["status"], &line["kind"]),
        (&json!("th-T01"), &json!("done"), &json!("task"))
    );
    Ok(())
}

/// #12704: `update --status parked` sets a task aside, as `datg_ops.py` and
/// `il` allow; a parked task is not closed, and the store still loads. An add
/// stays limited to open or running (`datg_ops.py` `apply_add`).
#[test]
fn ledger_writer_update_parks_a_task() -> R {
    let s = Store::new()?;
    s.ok(json!([task("t")]))?;
    s.ok(json!([{"op": "update", "id": "th-T01", "status": "parked"}]))?;
    assert_eq!(s.state()["tasks"][0]["status"], json!("parked"));
    s.ok(json!([{"op": "update", "id": "th-T01", "status": "open"}]))?;
    assert_eq!(s.ids("tasks"), ["th-T01"]);
    let add =
        json!([{"op": "add", "kind": "T", "title": "p", "goal": "th-G01", "status": "parked"}]);
    assert_eq!(s.run(add).err().as_ref().map(exit), Some(2));
    let err = s
        .run(json!([{"op": "update", "id": "th-T01", "status": "bogus"}]))
        .err()
        .ok_or("bogus status accepted")?;
    assert!(err.to_string().contains("'parked'"), "{err}");
    Ok(())
}

/// #12622: `show` prints the ids `datg.py` allocates in base 34 (`th-D0g`);
/// `update` and `close` take every one of them, and an explicit add may name
/// one. `o` and `l` are still refused.
#[test]
fn ledger_writer_closes_a_base34_id_that_show_prints() -> R {
    let s = Store::new()?;
    s.ok(json!([{"op": "add", "kind": "D", "title": "q", "goal": "th-G01"}, task("t")]))?;
    let mut st = s.state();
    st["items"][0]["id"] = json!("th-D0g");
    st["tasks"][0]["id"] = json!("th-T1n");
    fs::write(&s.paths.state, serde_json::to_string(&st)? + "\n")?;
    let shown = writer::show(&s.store(), false)?;
    assert!(
        shown.contains("\"th-D0g\"") && shown.contains("\"th-T1n\""),
        "{shown}"
    );
    s.ok(json!([{"op": "update", "id": "th-T1n", "title": "renamed"}]))?;
    s.ok(json!([{"op": "close", "id": "th-D0g", "outcome": "decided"}]))?;
    s.ok(json!([{"op": "close", "id": "th-T1n", "outcome": "merged"}]))?;
    assert_eq!(s.ids("items"), Vec::<String>::new());
    assert_eq!(s.ids("tasks"), Vec::<String>::new());
    s.ok(json!([{"op": "add", "kind": "T", "title": "t", "goal": "th-G01", "id": "th-Tzz"}]))?;
    assert_eq!(s.ids("tasks"), ["th-Tzz"]);
    for bad in ["th-T0o", "th-Tl1"] {
        let err = s
            .run(json!([{"op": "close", "id": bad, "outcome": "x"}]))
            .err();
        assert_eq!(err.as_ref().map(exit), Some(2), "{bad}");
    }
    Ok(())
}

/// #12622: a prune that archives nothing says why: how many records stay
/// open, which are largest, and the next step.
#[test]
fn ledger_writer_prune_of_nothing_names_the_open_records() -> R {
    let s = Store::new()?;
    s.ok(json!([task("t1"), task("t2")]))?;
    for dry_run in [true, false] {
        let resp = s.ok(json!([{"op": "prune", "dry_run": dry_run}]))?;
        let line = writer::render_prune(&resp, dry_run, 0, 0);
        assert!(
            line.starts_with("nothing to prune: 2 open items and tasks; largest: th-"),
            "{line}"
        );
        assert!(
            line.contains(" B)") && line.contains("close <id>"),
            "{line}"
        );
    }
    Ok(())
}

/// #10780: an answer records who it came from; an inference never carries
/// an owner quote, the Rust writer never writes an unverified owner source
/// (critic H3), and a new answer without a source drops the old one.
#[test]
fn ledger_answer_source_round_trips_and_refuses_bad_shapes() -> R {
    let s = Store::new()?;
    s.ok(json!([{"op": "add", "kind": "D", "title": "helpers", "goal": "th-G01"}]))?;
    let inference = json!({"by": "architect", "basis": "1.75%/h pace arithmetic"});
    s.ok(json!([{"op": "update", "id": "th-D01", "answer": "two", "source": inference}]))?;
    assert_eq!(s.state()["items"][0]["source"], inference);
    assert!(read(&s.paths.state).contains(r#""esc":null,"source":{"by":"architect","basis""#));
    let before = s.files();
    for bad in [
        json!({"by": "owner", "cite": "chat 2026-11-06T20:48Z", "quote": "unleash two more agents"}),
        json!({"by": "owner", "cite": "chat 2026-11-06T23:38Z"}),
        json!({"by": "architect", "basis": "pace", "quote": "two helpers"}),
        json!({"by": "the owner", "cite": "c", "quote": "q"}),
        json!({"by": "architect"}),
    ] {
        let op = json!([{"op": "update", "id": "th-D01", "answer": "two", "source": bad}]);
        assert_eq!(s.run(op).err().as_ref().map(exit), Some(2), "{bad}");
    }
    let no_answer = json!([{"op": "update", "id": "th-D01", "source": inference}]);
    assert_eq!(s.run(no_answer).err().as_ref().map(exit), Some(2));
    assert_eq!(s.files(), before);
    s.ok(json!([{"op": "update", "id": "th-D01", "answer": "four"}]))?;
    assert_eq!(s.state()["items"][0].get("source"), None);
    Ok(())
}

#[test]
fn ledger_writer_show_does_not_write() -> R {
    let s = Store::new()?;
    let before = s.files();
    assert_eq!(writer::show(&s.store(), true)?, "TOP th-G01 mobile UI");
    assert!(writer::show(&s.store(), false)?.starts_with("{\n \"schema\": 1,\n \"code\": \"th\""));
    assert_eq!(s.files(), before);
    Ok(())
}

#[test]
fn ledger_writer_session_limits_refuse_and_leave_files() -> R {
    let s = Store::new()?;
    s.ok(json!([{"op": "session", "task": "th-T01 ship it", "next": "merge PR 5",
        "waiting_on": [{"who": "owner", "what": "ruling on D01"}],
        "owed": [{"check": "main sha after merge", "expect": "abc1234", "ref": "https://x/pull/5"}],
        "agents": [{"id": "a1", "goal": "th-G01", "what": "review"}],
        "crons": [{"id": "c1", "schedule": "*/5 * * * *", "prompt": "check ci"}],
        "boundary": true, "ctx_use": {"active": 40, "stale": 60, "ctx": 150000, "keep": "the PR diff"}}]))?;
    let ses = s.state()["session"].clone();
    assert_eq!(
        ses["owed"],
        json!([{"check": "main sha after merge", "expect": "abc1234", "ref": "https://x/pull/5"}])
    );
    assert_eq!(
        (
            &ses["owed_none"],
            &ses["ctx_use"]["ctx"],
            &ses["boundary_at"]
        ),
        (&json!(false), &json!(150000), &json!("2026-10-21T10:00Z"))
    );
    let before = s.files();
    let bad = [
        json!({"task": "x".repeat(161)}),
        json!({"next": "y".repeat(201)}),
        json!({"owed": [{"check": "c", "expect": "z".repeat(81), "ref": "r"}]}),
        json!({"waiting_on": [{"who": "nobody", "what": "what"}]}),
        json!({"ctx_use": {"active": 101, "stale": 0, "ctx": 1}}),
        json!({"owed": [{"check": "main sha", "expect": "latest", "ref": "r"}]}),
        json!({"crons": [{"id": "a", "schedule": "b", "prompt": "p".repeat(201)}]}),
        json!({"refs": [{"key": "Bad Key", "value": "v"}]}),
        json!({"refs": [{"key": "k", "value": ""}]}),
        json!({"refs": (0..13).map(|i| json!({"key": format!("k{i}"), "value": "v"})).collect::<Vec<_>>()}),
        // #11498: over the 8192 B record cap (about 8.4 KB), refused whole, never cut.
        json!({"waiting_on": rep(json!({"who": "ci", "what": "é".repeat(120)}), 5),
               "owed": rep(json!({"check": "é".repeat(80), "expect": "é".repeat(80), "ref": "é".repeat(80)}), 8),
               "refs": (0..12).map(|i| json!({"key": format!("k{i}"), "value": "v".repeat(200)})).collect::<Vec<_>>()}),
    ];
    for mut op in bad {
        op["op"] = json!("session");
        let err = s.run(json!([op])).err();
        assert_eq!(err.as_ref().map(exit), Some(2), "{op}");
    }
    assert_eq!(s.files(), before);
    let v = s.state()["v"].as_u64().ok_or("v")?;
    s.ok(json!([task("t"), {"op": "session", "task": "th-T01", "owed": [], "crons": [], "agents": [],
        "refs": [{"key": "doc", "value": "https://docs/x"}, {"key": "marker", "value": "[A 1Z]"}]}]))?;
    s.ok(json!([{"op": "session", "refs": [{"key": "doc", "value": "https://docs/y"}]}]))?;
    let ses = s.state()["session"].clone();
    assert_eq!(s.state()["v"].as_u64(), Some(v + 2));
    assert_eq!(
        (&ses["owed"], &ses["owed_none"], &ses["crons"]),
        (&json!([]), &json!(true), &json!([]))
    );
    assert_eq!(
        ses["refs"],
        json!([{"key": "doc", "value": "https://docs/y"}, {"key": "marker", "value": "[A 1Z]"}])
    );
    s.ok(json!([{"op": "session", "refs": []}]))?;
    assert_eq!(s.state()["session"]["refs"], json!([]));
    Ok(())
}

/// #11498: a record over the old 2048 B cap (about 5.6 KB) is written in full.
#[test]
fn ledger_writer_session_over_the_old_cap_fits() -> R {
    let s = Store::new()?;
    let refs: Vec<_> = (0..12)
        .map(|i| json!({"key": format!("k{i}"), "value": "v".repeat(200)}))
        .collect();
    s.ok(json!([{"op": "session",
        "waiting_on": rep(json!({"who": "ci", "what": "w".repeat(120)}), 5),
        "owed": rep(json!({"check": "c".repeat(80), "expect": "e".repeat(80), "ref": "r".repeat(80)}), 8),
        "refs": refs}]))?;
    let ses = s.state()["session"].clone();
    assert!(serde_json::to_string(&ses)?.len() > 2048, "{ses}");
    assert_eq!(ses["refs"], json!(refs));
    assert_eq!(ses["owed"].as_array().map(Vec::len), Some(8));
    Ok(())
}

#[test]
fn ledger_writer_prune_archives_done_and_old_answered() -> R {
    let s = Store::new()?;
    s.ok(json!(
        (0..4)
            .map(|i| json!({"op": "add", "kind": "D", "title": format!("q{i}"), "goal": "th-G01"}))
            .collect::<Vec<_>>()
    ))?;
    let mut st = s.state();
    // AC5: a done item closed 8 days ago by a writer that did not archive it.
    st["items"][0]["status"] = json!("done");
    st["items"][0]["outcome"] = json!("x");
    st["items"][1]["status"] = json!("answered"); // no log entry: old
    st["items"][2]["status"] = json!("answered"); // answered just now
    fs::write(&s.paths.state, serde_json::to_string(&st)? + "\n")?;
    let mut log = read(&s.paths.log);
    log.push_str("{\"t\":\"2026-10-13T10:00Z\",\"id\":\"th-D01\",\"ev\":\"done\"}\n");
    log.push_str("{\"t\":\"2026-10-21T10:00Z\",\"id\":\"th-D03\",\"ev\":\"answered\"}\n");
    fs::write(&s.paths.log, log)?;
    let dry = s.ok(json!([{"op": "prune", "dry_run": true}]))?;
    assert_eq!(
        writer::render_prune(&dry, true, 0, 0),
        "dry-run: would archive 2: th-D01, th-D02"
    );
    assert_eq!(s.ids("items").len(), 4);
    s.ok(json!([{"op": "prune"}]))?;
    assert_eq!(s.ids("items"), ["th-D03", "th-D04"]);
    let archive = read(&s.paths.archive);
    assert!(archive.contains("\"id\":\"th-D01\"") && archive.contains("\"id\":\"th-D02\""));
    // LDG-4.4: each pruned record is named in the outbox; the prune pseudo-id is not.
    let outbox = s.outbox();
    let tail: Vec<_> = outbox
        .iter()
        .rev()
        .take(2)
        .map(|l| (l["id"].clone(), l["op"].clone()))
        .collect();
    assert_eq!(
        tail,
        vec![
            (json!("th-D02"), json!("archived")),
            (json!("th-D01"), json!("archived"))
        ]
    );
    assert!(outbox.iter().all(|l| l["id"] != "th-prune"), "{outbox:?}");
    let again = s.ok(json!([{"op": "prune"}]))?;
    // #12622: nothing archived names what stays.
    let line = writer::render_prune(&again, false, 0, 0);
    assert!(
        line.starts_with("nothing to prune: 2 open items and tasks; largest: "),
        "{line}"
    );
    Ok(())
}

#[test]
fn ledger_writer_title_limit_is_120() -> R {
    let s = Store::new()?;
    s.ok(json!([task(&"t".repeat(120))]))?;
    assert_eq!(
        s.run(json!([task(&"t".repeat(121))]))
            .err()
            .as_ref()
            .map(exit),
        Some(2)
    );
    Ok(())
}

fn big_item(i: usize, status: &str) -> Value {
    json!({"id": format!("th-D{i:02x}"), "kind": "question", "status": status, "goal": "th-G01",
        "title": "t".repeat(110), "opts": rep(json!({"l": "o".repeat(150), "rec": true}), 3),
        "answer": "a".repeat(280), "outcome": "o".repeat(280), "esc": null})
}

#[test]
fn ledger_writer_auto_prune_brings_live_shaped_state_under_8kb() -> R {
    let s = Store::new()?;
    let mut st = s.state();
    st["items"] = json!(
        (1..80)
            .map(|i| big_item(i, if i % 2 == 1 { "done" } else { "answered" }))
            .collect::<Vec<_>>()
    );
    fs::write(&s.paths.state, serde_json::to_string(&st)?)?;
    assert!(fs::metadata(&s.paths.state)?.len() > 60_000);
    let resp = s.ok(json!([{"op": "prune"}]))?;
    assert_eq!(resp.archived.len(), 79);
    assert!(fs::metadata(&s.paths.state)?.len() < 8192);
    Ok(())
}

fn wide_adds(n: usize, width: usize) -> Value {
    json!(
        (0..n)
            .map(
                |_| json!({"op": "add", "kind": "D", "title": "q", "goal": "th-G01",
        "opts": rep(json!({"l": "o".repeat(width), "rec": false}), 4)})
            )
            .collect::<Vec<_>>()
    )
}

#[test]
fn ledger_writer_refuses_over_16kb_naming_largest_items() -> R {
    let s = Store::new()?;
    let before = s.files();
    let err = s
        .run(wide_adds(30, 160))
        .err()
        .ok_or("16 KB write was accepted")?;
    // #12622: nothing on disk can be closed, so the write itself must shrink.
    let msg = err.to_string();
    assert!(
        msg.contains("it is too large by itself") && msg.contains("shorten it or split it"),
        "{msg}"
    );
    assert_named_ids_are_real(&s, &msg);
    assert_eq!(exit(&err), 2);
    assert_eq!(s.files(), before);
    Ok(())
}

/// #12622: 16 live-shaped D items (about 20 KB), the first `answered` of them
/// answered at `NOW`, so the writer's own 24 h auto-prune keeps them; then a
/// `session` write (the op that hit the bar live) that grows the store and is
/// refused. Returns the refusal and asserts nothing was written.
fn refused_session_write(answered: usize) -> Result<LedgerError, Box<dyn std::error::Error>> {
    let items = (1..=16)
        .map(|i| big_item(i, if i <= answered { "answered" } else { "open" }))
        .collect();
    refused_session_write_over(items, Vec::new(), answered)
}

/// [`refused_session_write`] over a store holding `items` and `tasks`.
fn refused_session_write_over(
    items: Vec<Value>,
    tasks: Vec<Value>,
    answered: usize,
) -> Result<LedgerError, Box<dyn std::error::Error>> {
    let s = store_of(items, tasks, answered)?;
    let msg = refuse(&s, &wide_session())?;
    assert_named_ids_are_real(&s, &msg);
    Ok(LedgerError::Invalid(msg))
}

/// A `session` write of about 3 KB.
fn wide_session() -> Value {
    let refs: Vec<_> = (0..12)
        .map(|i| json!({"key": format!("k{i}"), "value": "v".repeat(200)}))
        .collect();
    json!([{"op": "session", "next": "ship it", "refs": refs}])
}

/// A store holding `items` and `tasks`; items 1 to `answered` were answered
/// at `NOW`, so only `prune --answered-hours 0` archives them.
fn store_of(
    items: Vec<Value>,
    tasks: Vec<Value>,
    answered: usize,
) -> Result<Store, Box<dyn std::error::Error>> {
    let s = Store::new()?;
    let mut st = s.state();
    st["items"] = json!(items);
    st["tasks"] = json!(tasks);
    fs::write(&s.paths.state, serde_json::to_string(&st)? + "\n")?;
    let mut log = read(&s.paths.log);
    for i in 1..=answered {
        log.push_str(&format!(
            "{{\"t\":\"2026-10-21T10:00Z\",\"id\":\"th-D{i:02x}\",\"ev\":\"answered\"}}\n"
        ));
    }
    fs::write(&s.paths.log, log)?;
    Ok(s)
}

/// Runs `ops`, which the size bar refuses with exit 2 and no file changed;
/// returns the message.
fn refuse(s: &Store, ops: &Value) -> Result<String, Box<dyn std::error::Error>> {
    let before = s.files();
    let err = s
        .run(ops.clone())
        .err()
        .ok_or("a write over the 16 KB bar was accepted")?;
    assert_eq!(exit(&err), 2, "{err}");
    assert!(err.to_string().contains("16384 B bar"), "{err}");
    assert_eq!(s.files(), before);
    Ok(err.to_string())
}

/// Every record id in `msg`, in order.
fn ids_in(msg: &str) -> Vec<String> {
    msg.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .filter(|w| w.starts_with("th-") && w.len() == 6)
        .map(str::to_owned)
        .collect()
}

/// Every id `msg` names is in `state.json`, or `msg` says it is not.
fn assert_named_ids_are_real(s: &Store, msg: &str) {
    let disk = [s.ids("goals"), s.ids("items"), s.ids("tasks")].concat();
    for id in ids_in(msg) {
        let marked = msg.contains(&format!("new record {id} "));
        assert_eq!(
            disk.contains(&id),
            !marked,
            "{id}: neither in the store nor named as new: {msg}"
        );
    }
}

/// Does what `msg` says, one step per write: the prune, or a close of each
/// record it names.
fn follow(s: &Store, msg: &str) -> R {
    if msg.contains("run prune --answered-hours 0") {
        s.ok(json!([{"op": "prune", "answered_hours": 0}]))?;
        return Ok(());
    }
    assert!(
        msg.contains("run close <id> --outcome <text> on each"),
        "no step in: {msg}"
    );
    let named = ids_in(msg);
    assert!(!named.is_empty(), "no record named: {msg}");
    for id in named {
        s.ok(json!([{"op": "close", "id": id, "outcome": "merged"}]))?;
    }
    Ok(())
}

/// Refuses `ops`, follows the advice, and repeats `ops`, which must land.
fn follow_then_repeat(s: &Store, ops: &Value) -> Result<String, Box<dyn std::error::Error>> {
    let msg = refuse(s, ops)?;
    assert_named_ids_are_real(s, &msg);
    follow(s, &msg)?;
    let again = s.run(ops.clone());
    assert!(again.is_ok(), "followed {msg:?}, then: {again:?}");
    Ok(msg)
}

/// #12622: `n` D records of about 700 B in `status`, from id `from`.
fn mid_items(from: usize, n: usize, status: &str) -> Vec<Value> {
    (from..from + n)
        .map(|i| {
            let mut v = big_item(i, status);
            v["answer"] = json!("");
            v["outcome"] = json!("");
            v
        })
        .collect()
}

/// #12622 criterion 3: done records do not help, since the writer already
/// left them out; the refusal names open records, and closing them does.
#[test]
fn ledger_writer_size_refusal_advice_works_past_done_records() -> R {
    let mut items = mid_items(1, 20, "open");
    items.extend(mid_items(0x40, 3, "done"));
    let s = store_of(items, Vec::new(), 0)?;
    let msg = follow_then_repeat(&s, &wide_adds(6, 100))?;
    assert!(
        msg.contains("prune alone cannot make this write fit"),
        "{msg}"
    );
    assert!(!msg.contains("run prune"), "{msg}");
    Ok(())
}

/// #12622 criterion 3: with only open records, those the refusal names free
/// enough space, and none is an id of the refused write.
#[test]
fn ledger_writer_size_refusal_advice_works_on_open_records() -> R {
    let s = store_of(mid_items(1, 21, "open"), Vec::new(), 0)?;
    follow_then_repeat(&s, &wide_adds(6, 160))?;
    Ok(())
}

/// #12622: over an already oversized store a growing write is refused, the
/// closes it asks for (each shrinks the store) land, and it then lands too.
#[test]
fn ledger_writer_size_refusal_advice_works_over_an_oversized_store() -> R {
    let items = (1..=16).map(|i| big_item(i, "open")).collect();
    let s = store_of(items, Vec::new(), 0)?;
    assert!(fs::metadata(&s.paths.state)?.len() > 16_384);
    follow_then_repeat(&s, &wide_session())?;
    Ok(())
}

/// #12622 criterion C: recently answered records that free enough are still
/// named with the prune that archives them, and that prune is enough.
#[test]
fn ledger_writer_size_refusal_advice_works_when_prune_helps() -> R {
    let mut items: Vec<Value> = (1..=5).map(|i| big_item(i, "answered")).collect();
    items.extend(mid_items(6, 12, "open"));
    let s = store_of(items, Vec::new(), 5)?;
    let msg = follow_then_repeat(&s, &wide_adds(4, 100))?;
    assert!(msg.contains("prunable now: 5 done or answered"), "{msg}");
    Ok(())
}

/// #12622: when the answered records free too little, the refusal does not
/// offer the prune; it names them with the open records to close as well.
#[test]
fn ledger_writer_size_refusal_advice_works_when_prune_frees_too_little() -> R {
    let mut items = mid_items(1, 1, "answered");
    items.extend(mid_items(2, 20, "open"));
    let s = store_of(items, Vec::new(), 1)?;
    let msg = follow_then_repeat(&s, &wide_adds(6, 160))?;
    assert!(!msg.contains("run prune"), "{msg}");
    assert!(msg.contains("th-D01 answered ("), "{msg}");
    Ok(())
}

/// #12622: a record the write itself updates must stay in the store, or the
/// repeated write fails on an unknown id; the refusal asks for others.
#[test]
fn ledger_writer_size_refusal_keeps_the_records_the_write_needs() -> R {
    let mut items: Vec<Value> = vec![big_item(1, "answered")];
    items.extend(mid_items(2, 19, "open"));
    let s = store_of(items, Vec::new(), 1)?;
    let mut ops = wide_adds(2, 160);
    if let Some(a) = ops.as_array_mut() {
        a.push(json!({"op": "update", "id": "th-D01", "title": "renamed"}));
    }
    let msg = follow_then_repeat(&s, &ops)?;
    assert!(!ids_in(&msg).contains(&"th-D01".to_owned()), "{msg}");
    Ok(())
}

/// #12622: one new record over the bar can never fit: the refusal says so,
/// marks its id as not in the store, and offers no prune or close.
#[test]
fn ledger_writer_size_refusal_says_when_one_item_can_never_fit() -> R {
    let mut items = mid_items(1, 2, "answered");
    items.extend(mid_items(3, 3, "open"));
    let s = store_of(items, Vec::new(), 2)?;
    let ops = json!([{"op": "add", "kind": "T", "title": "t", "goal": "th-G01",
        "to": "x".repeat(17_000)}]);
    let msg = refuse(&s, &ops)?;
    assert_named_ids_are_real(&s, &msg);
    assert!(
        msg.contains("no prune or close can make this write fit: it is too large by itself"),
        "{msg}"
    );
    assert!(
        msg.contains("shorten it; its largest part is new record th-T01 ("),
        "{msg}"
    );
    assert!(msg.ends_with("not in the store"), "{msg}");
    assert!(
        !msg.contains("run prune") && !msg.contains("run close"),
        "{msg}"
    );
    // The claim holds: with every record closed the same write is refused.
    for i in 1..=5 {
        let id = format!("th-D0{i}");
        s.ok(json!([{"op": "close", "id": id, "outcome": "merged"}]))?;
    }
    refuse(&s, &ops)?;
    Ok(())
}

/// A store that goals fill, just under the 16 KB bar.
fn store_of_goals() -> Result<Store, Box<dyn std::error::Error>> {
    let s = Store::new()?;
    let goals = (0..40).map(
        |_| json!({"op": "add", "kind": "G", "title": "g".repeat(120), "finish": "f".repeat(160)}),
    );
    s.ok(Value::Array(goals.collect()))?;
    Ok(s)
}

/// #12622: when goals fill the store, which neither prune nor close removes,
/// the refusal blames them and not a small write, and does not promise that
/// shortening them is enough: no command changes `finish` or `maps`.
#[test]
fn ledger_writer_size_refusal_says_when_goals_fill_the_store() -> R {
    let s = store_of_goals()?;
    let msg = refuse(&s, &wide_adds(4, 160))?;
    assert_named_ids_are_real(&s, &msg);
    assert!(
        msg.contains("the goals and the session record take ")
            && msg.contains("this write cannot fit in the store as it is")
            && msg.contains("may not be enough")
            && !msg.contains("too large by itself"),
        "{msg}"
    );
    Ok(())
}

/// #12622: the size the refusal gives for the goals and the session record
/// counts a session record the write itself changes; here that is all of it.
#[test]
fn ledger_writer_size_refusal_counts_the_session_record_it_writes() -> R {
    let s = store_of_goals()?;
    let msg = refuse(&s, &wide_session())?;
    let size = msg.split(' ').nth(3).ok_or("no size in the refusal")?;
    let want = format!("the goals and the session record take {size} B,");
    assert!(msg.contains(&want), "{msg}");
    Ok(())
}

/// #12622 criterion C: a size-bar refusal names the records `prune` can
/// archive now (done or answered), at most five then a count, and the step
/// that archives them; it names no open record.
#[test]
fn ledger_writer_size_refusal_names_the_prunable_records() -> R {
    let msg = refused_session_write(8)?.to_string();
    let named: Vec<String> = (1..=5).map(|i| format!("th-D0{i} answered")).collect();
    let want = format!(
        "prunable now: 8 done or answered ({}, +3 more)",
        named.join(", ")
    );
    assert!(msg.contains(&want), "{msg}");
    assert!(msg.contains("run prune --answered-hours 0"), "{msg}");
    for open in 9..=16 {
        let id = format!("th-D{open:02x}");
        assert!(!msg.contains(&id), "{id} is open, not prunable: {msg}");
    }
    Ok(())
}

/// #12622 criterion C: with no done or answered record the refusal says
/// prune cannot help, and names the open records to close.
#[test]
fn ledger_writer_size_refusal_says_when_no_record_is_prunable() -> R {
    let msg = refused_session_write(0)?.to_string();
    assert!(
        msg.contains("prune alone cannot make this write fit"),
        "{msg}"
    );
    assert!(
        msg.contains("<text> on each, then repeat this write: th-D01 open ("),
        "{msg}"
    );
    assert!(!msg.contains("prunable now"), "{msg}");
    Ok(())
}

/// #12622 criterion 3: the writer's own prune already left the done items and
/// tasks on disk out of the refused size, so the refusal does not offer them.
#[test]
fn ledger_writer_size_refusal_does_not_offer_the_done_records() -> R {
    let mut items: Vec<Value> = (1..=16).map(|i| big_item(i, "open")).collect();
    items.extend(["th-D21", "th-D22"].map(|id| {
        json!({"id": id, "kind": "question", "status": "done", "goal": "th-G01",
            "title": "q", "opts": [], "answer": "a", "outcome": "merged", "esc": null})
    }));
    let tasks = ["th-T01", "th-T02", "th-T03", "th-T04"].map(|id| {
        json!({"id": id, "goal": "th-G01", "title": "t", "status": "done", "to": "",
            "outcome": "merged"})
    });
    let msg = refused_session_write_over(items, Vec::from(tasks), 0)?.to_string();
    assert!(!msg.contains("run prune"), "{msg}");
    for done in ["th-D21", "th-D22", "th-T0"] {
        assert!(!msg.contains(done), "{done} frees nothing more: {msg}");
    }
    assert!(
        msg.contains("run close <id> --outcome <text> on each"),
        "{msg}"
    );
    Ok(())
}

/// #12622 criterion A: from counters past `ff` (`T`) and `9z` (`D`), the
/// writer allocates base-34 ids, then adds, updates, answers, closes and
/// prunes them, and `show` prints each one while it is live.
#[test]
fn ledger_writer_round_trips_ids_allocated_past_ff_and_9z() -> R {
    let s = Store::new()?;
    let mut st = s.state();
    st["next"]["T"] = json!("fg");
    st["next"]["D"] = json!("a0");
    fs::write(&s.paths.state, serde_json::to_string(&st)? + "\n")?;
    let resp = s.ok(json!([
        task("t1"),
        task("t2"),
        {"op": "add", "kind": "D", "title": "q", "goal": "th-G01"}
    ]))?;
    assert_eq!(writer::render_ids(&resp), "th-Tfg, th-Tfh, th-Da0");
    assert_eq!(s.ids("tasks"), ["th-Tfg", "th-Tfh"]);
    assert_eq!(
        (&s.state()["next"]["T"], &s.state()["next"]["D"]),
        (&json!("fi"), &json!("a1"))
    );
    let shown = writer::show(&s.store(), false)?;
    for id in ["th-Tfg", "th-Tfh", "th-Da0"] {
        assert!(shown.contains(&format!("\"{id}\"")), "{id}: {shown}");
    }
    assert!(writer::show(&s.store(), true)?.contains("OPEN th-Da0"));
    s.ok(json!([{"op": "update", "id": "th-Tfg", "title": "renamed"}]))?;
    s.ok(json!([{"op": "update", "id": "th-Da0", "answer": "yes"}]))?;
    assert!(writer::show(&s.store(), true)?.contains("ANSWERED th-Da0"));
    s.ok(json!([{"op": "close", "id": "th-Tfh", "outcome": "merged"}]))?;
    assert_eq!(s.ids("tasks"), ["th-Tfg"]);
    let pruned = s.ok(json!([{"op": "prune", "answered_hours": 0}]))?;
    assert_eq!(pruned.archived, ["th-Da0"]);
    s.ok(json!([{"op": "close", "id": "th-Tfg", "outcome": "merged"}]))?;
    assert_eq!(
        (s.ids("items"), s.ids("tasks")),
        (Vec::<String>::new(), Vec::<String>::new())
    );
    let archive = read(&s.paths.archive);
    for id in ["th-Tfg", "th-Tfh", "th-Da0"] {
        let line = format!("\"id\":\"{id}\"");
        assert!(archive.contains(&line), "{id}: {archive}");
    }
    let shown = writer::show(&s.store(), false)?;
    let gone = !shown.contains("th-Tf") && !shown.contains("th-Da0");
    assert!(gone, "{shown}");
    Ok(())
}

/// #12622 criterion A: from `next.T = "ff"` and `next.D = "9z"` the writer
/// allocates across the carry (`ff` to `fg`, `9z` to `a0`), leaves the
/// counters past it, and updates and closes an id from either side.
#[test]
fn ledger_writer_allocates_across_ff_and_9z() -> R {
    let s = Store::new()?;
    let mut st = s.state();
    st["next"]["T"] = json!("ff");
    st["next"]["D"] = json!("9z");
    fs::write(&s.paths.state, serde_json::to_string(&st)? + "\n")?;
    let d = json!({"op": "add", "kind": "D", "title": "q", "goal": "th-G01"});
    let resp = s.ok(json!([task("t1"), task("t2"), d, d]))?;
    assert_eq!(writer::render_ids(&resp), "th-Tff, th-Tfg, th-D9z, th-Da0");
    assert_eq!(s.ids("tasks"), ["th-Tff", "th-Tfg"]);
    assert_eq!(s.ids("items"), ["th-D9z", "th-Da0"]);
    assert_eq!(
        (&s.state()["next"]["T"], &s.state()["next"]["D"]),
        (&json!("fh"), &json!("a1"))
    );
    s.ok(json!([{"op": "update", "id": "th-Tff", "title": "renamed"}]))?;
    assert_eq!(s.state()["tasks"][0]["title"], json!("renamed"));
    s.ok(json!([{"op": "update", "id": "th-Da0", "answer": "yes"}]))?;
    assert!(writer::show(&s.store(), true)?.contains("ANSWERED th-Da0"));
    s.ok(json!([{"op": "close", "id": "th-Tff", "outcome": "merged"}]))?;
    assert_eq!(s.ids("tasks"), ["th-Tfg"]);
    assert!(read(&s.paths.archive).contains("\"id\":\"th-Tff\""));
    Ok(())
}

#[test]
fn ledger_writer_logs_size_warning_once_on_crossing() -> R {
    let s = Store::new()?;
    let resp = s.ok(wide_adds(14, 160))?;
    assert_eq!(resp.warnings.len(), 1, "{:?}", resp.warnings);
    assert!(fs::metadata(&s.paths.state)?.len() > 8192);
    s.ok(json!([{"op": "update", "id": "th-D01", "title": "again"}]))?;
    let warnings = s
        .log()
        .iter()
        .filter(|x| x["kind"] == "size_warning")
        .count();
    assert_eq!(warnings, 1);
    Ok(())
}

/// AC2: exit 2, `state.json` and `archive.jsonl` untouched, one log line that
/// records the refusal without the value.
#[test]
fn ledger_writer_refuses_secret_shaped_input_and_logs_without_the_value() -> R {
    let s = Store::new()?;
    let secret = "ghp_abcdefghijklmnop0123456789";
    let [state, log, archive] = s.files();
    let err = s
        .run(json!([task("ok"), task(&format!("token {secret}"))]))
        .err()
        .ok_or("secret written")?;
    assert_eq!(exit(&err), 2, "{err}");
    assert!(!err.to_string().contains(secret));
    let [state2, log2, archive2] = s.files();
    assert_eq!((state2, archive2), (state, archive));
    let added = &log2[log.len()..];
    assert_eq!(added.lines().count(), 1, "{added}");
    let line: Value = serde_json::from_str(added.trim_end())?;
    assert_eq!(line["kind"], "secret_refused");
    assert!(
        !added.contains("abcdefghijklmnop"),
        "the log line holds the value"
    );
    Ok(())
}

/// Kills the commit at `step`, as a process killed there would.
struct KillAt(CommitStep);

impl Faults for KillAt {
    fn at(&self, step: CommitStep, _: &StorePaths) -> io::Result<()> {
        if step == self.0 {
            Err(io::Error::other("killed"))
        } else {
            Ok(())
        }
    }
}

/// AC3 and the amendment: a writer killed between the log append and the
/// snapshot replace leaves the item in the log only; the next writer replays
/// the journal, and a retry of the same `request_id` returns the first
/// result with the item present exactly once.
#[test]
fn ledger_writer_recovers_a_commit_killed_after_the_log_append() -> R {
    let s = Store::new()?;
    let before = read(&s.paths.state);
    let req = s.req(json!([task("crash me")]), "req-1")?;
    assert!(s.run_with(&KillAt(CommitStep::Logged), &req).is_err());
    assert_eq!(
        read(&s.paths.state),
        before,
        "state.json replaced before the kill point"
    );
    assert!(read(&s.paths.log).contains("crash me"));
    let first = s.run_with(&writer::NoFaults, &req)?;
    assert_eq!(writer::render_ids(&first), "th-T01");
    assert_eq!(s.ids("tasks"), ["th-T01"]);
    assert_eq!(
        read(&s.paths.log).matches("crash me").count(),
        2,
        "one event and one request line"
    );
    let retry = s.run_with(&writer::NoFaults, &req)?;
    assert_eq!(retry, first);
    assert_eq!(s.ids("tasks"), ["th-T01"]);
    assert!(!s.paths.journal.exists());
    Ok(())
}

/// A writer that bypasses the lock moves `v` once the journal is staged.
struct LocklessWrite;

impl Faults for LocklessWrite {
    fn at(&self, step: CommitStep, paths: &StorePaths) -> io::Result<()> {
        if step == CommitStep::Staged {
            let text = fs::read_to_string(&paths.state)?;
            let mut st: Value = serde_json::from_str(&text)?;
            st["v"] = json!(st["v"].as_u64().unwrap_or(0) + 7);
            fs::write(&paths.state, serde_json::to_string(&st)? + "\n")?;
        }
        Ok(())
    }
}

/// AC6: a read-modify-write that finds `v` changed logs `tamper`, writes no
/// event and does not overwrite.
#[test]
fn ledger_writer_logs_tamper_and_does_not_overwrite() -> R {
    let s = Store::new()?;
    let req = s.req(json!([task("t")]), "")?;
    let n = s.log().len();
    let err = s
        .run_with(&LocklessWrite, &req)
        .err()
        .ok_or("tampered store was overwritten")?;
    assert_eq!(err.code(), RpcErrorCode::Conflict, "{err}");
    let tampered = read(&s.paths.state);
    assert_eq!(s.ids("tasks"), Vec::<String>::new());
    let added: Vec<_> = s.log()[n..].iter().map(|x| x["kind"].clone()).collect();
    assert_eq!(added, vec![json!("tamper")]);
    assert!(!s.paths.journal.exists());
    s.ok(json!([task("t")]))?;
    assert_ne!(read(&s.paths.state), tampered);
    Ok(())
}

#[test]
fn ledger_writer_replays_a_retried_request_id_once() -> R {
    let s = Store::new()?;
    let req = s.req(json!([task("once")]), "turn-42")?;
    let first = s.run_with(&writer::NoFaults, &req)?;
    let again = s.run_with(&writer::NoFaults, &req)?;
    assert_eq!(again, first);
    assert_eq!(s.ids("tasks"), ["th-T01"]);
    let other = s.run_with(&writer::NoFaults, &s.req(json!([task("once")]), "turn-43")?)?;
    assert_eq!(writer::render_ids(&other), "th-T02");
    Ok(())
}

#[test]
fn ledger_writer_if_v_mismatch_is_a_conflict() -> R {
    let s = Store::new()?;
    let before = s.files();
    let mut req = s.req(json!([task("t")]), "")?;
    req.if_v = Some(99);
    let err = s
        .run_with(&writer::NoFaults, &req)
        .err()
        .ok_or("stale if_v was written")?;
    assert_eq!(exit(&err), 1);
    assert_eq!(s.files(), before);
    Ok(())
}

/// The single-writer rule: eight writers, five adds each, on one store; the
/// lock is held across each read-modify-write, so no add is lost.
#[test]
fn ledger_writer_two_concurrent_writers_lose_no_update() -> R {
    // #12176: tmpfs, so host fsync latency cannot push a starved writer of
    // forty serialised batches past the 10 s `LOCK_WAIT`.
    let s = Arc::new(Store::new_in(lock_race_tempdir()?)?);
    let v0 = s.state()["v"].as_u64().ok_or("v")?;
    let handles: Vec<_> = (0..8)
        .map(|w| {
            let s = Arc::clone(&s);
            std::thread::spawn(move || {
                (0..5).try_for_each(|i| s.run(json!([task(&format!("w{w} {i}"))])).map(drop))
            })
        })
        .collect();
    for h in handles {
        h.join().map_err(|_| "writer panicked")??;
    }
    assert_eq!(s.ids("tasks").len(), 40);
    assert_eq!(s.state()["v"].as_u64(), Some(v0 + 40));
    Ok(())
}

#[test]
fn ledger_writer_lock_contention_reports_unavailable() -> R {
    use std::os::fd::AsRawFd;
    let s = Store::new()?;
    let held = fs::OpenOptions::new().write(true).open(&s.paths.lock)?;
    // SAFETY: the fd is open for the life of `held`.
    assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX) }, 0);
    let before = s.files();
    let clock = FakeClock::new(NOW);
    let scan = scan;
    let mut w = Writer::new(&clock, &scan);
    w.lock_wait = Duration::from_millis(100);
    let err = w
        .batch(&s.req(json!([task("t")]), "")?)
        .err()
        .ok_or("locked store was written")?;
    assert_eq!(exit(&err), 3, "{err}");
    assert_eq!(s.files(), before);
    drop(held);
    w.batch(&s.req(json!([task("t")]), "")?)?;
    Ok(())
}

#[test]
fn ledger_writer_normalises_the_project_path() -> R {
    let s = Store::new()?;
    let sub = s.root.join("crates/x");
    fs::create_dir_all(&sub)?;
    fs::create_dir_all(s.root.join(".git"))?;
    let via_sub = StoreRef {
        project: sub,
        session: "pm-a".into(),
    };
    assert_eq!(via_sub.paths()?, s.paths);
    let relative = StoreRef {
        project: PathBuf::from("crates/x"),
        session: "pm-a".into(),
    };
    assert!(relative.paths().is_err());
    Ok(())
}

#[test]
fn ledger_op_check_enforces_the_writer_limits() -> R {
    let bad = [
        json!({"op": "add", "kind": "D", "title": "q", "opts": [{"l": "a"}, {"l": "b"}, {"l": "c"}, {"l": "d"}, {"l": "e"}]}),
        json!({"op": "add", "kind": "D", "title": "q", "opts": [{"l": "o".repeat(161)}]}),
        json!({"op": "add", "kind": "G", "title": "g", "finish": "f".repeat(161)}),
        json!({"op": "session", "agents": rep(json!({"id": "a"}), 7)}),
        json!({"op": "session", "owed": [{"check": "c", "expect": "TBD"}]}),
    ];
    for op in bad {
        let op: Op = serde_json::from_value(op.clone())?;
        assert!(op.check().is_err(), "{op:?}");
    }
    Ok(())
}

// #9758 fix round: the writer fails closed on read errors and on foreign
// `log.jsonl` appends, and scans decoded values and request ids.

/// A prototype-shaped line the hook appends to `log.jsonl` without the lock.
const FOREIGN: &str = "{\"ts\": \"2026-10-21T10:00Z\", \"session\": \"pm-hook\", \"kind\": \"hook\", \"text\": \"foreign\"}\n";

fn append(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(bytes)
}

/// One `0xFF` byte, then a newline: not UTF-8.
fn not_utf8() -> Vec<u8> {
    let mut junk = vec![0xFF_u8];
    junk.extend_from_slice(b" junk\n");
    junk
}

/// Appends [`FOREIGN`] to `log.jsonl` at `0`, as the unlocked hook would.
struct ForeignAppendAt(CommitStep);

impl Faults for ForeignAppendAt {
    fn at(&self, step: CommitStep, paths: &StorePaths) -> io::Result<()> {
        if step == self.0 {
            append(&paths.log, FOREIGN.as_bytes())?;
        }
        Ok(())
    }
}

#[test]
fn ledger_writer_commits_past_a_foreign_log_append_at_staged() -> R {
    let s = Store::new()?;
    let req = s.req(json!([task("past foreign")]), "req-f")?;
    let first = s.run_with(&ForeignAppendAt(CommitStep::Staged), &req)?;
    assert_eq!(writer::render_ids(&first), "th-T01");
    let log = read(&s.paths.log);
    assert_eq!(log.matches("past foreign").count(), 2, "{log}");
    assert_eq!(log.matches("pm-hook").count(), 1, "{log}");
    assert!(!s.paths.journal.exists(), "the store is wedged");
    assert_eq!(s.run_with(&writer::NoFaults, &req)?, first);
    s.ok(json!([task("next")]))?;
    assert_eq!(s.ids("tasks"), ["th-T01", "th-T02"]);
    Ok(())
}

#[test]
fn ledger_writer_recovers_a_killed_commit_past_a_foreign_log_append() -> R {
    let s = Store::new()?;
    let req = s.req(json!([task("crash me")]), "req-k")?;
    assert!(s.run_with(&KillAt(CommitStep::Staged), &req).is_err());
    assert!(s.paths.journal.exists());
    append(&s.paths.log, FOREIGN.as_bytes())?;
    let first = s.run_with(&writer::NoFaults, &req)?;
    assert_eq!(writer::render_ids(&first), "th-T01");
    assert_eq!(s.ids("tasks"), ["th-T01"]);
    let log = read(&s.paths.log);
    assert_eq!(log.matches("crash me").count(), 2, "applied once: {log}");
    assert_eq!(log.matches("pm-hook").count(), 1);
    assert!(!s.paths.journal.exists());
    Ok(())
}

#[test]
fn ledger_writer_replays_a_request_id_past_a_non_utf8_log_line() -> R {
    let s = Store::new()?;
    let req = s.req(json!([task("once")]), "turn-9")?;
    let first = s.run_with(&writer::NoFaults, &req)?;
    append(&s.paths.log, &not_utf8())?;
    assert_eq!(s.run_with(&writer::NoFaults, &req)?, first);
    assert_eq!(s.ids("tasks"), ["th-T01"]);
    Ok(())
}

// #10235: an unreadable archive line no longer matters; ids are not read from it.
#[test]
fn ledger_writer_reuses_an_archived_id_past_a_non_utf8_archive_line() -> R {
    let s = Store::new()?;
    s.ok(json!([task("t")]))?;
    s.ok(json!([{"op": "close", "id": "th-T01", "outcome": "merged"}]))?;
    append(&s.paths.archive, &not_utf8())?;
    let mut reuse = task("u");
    reuse["id"] = json!("th-T01");
    s.ok(json!([reuse]))?;
    assert_eq!(s.ids("tasks"), ["th-T01"]);
    Ok(())
}

#[test]
fn ledger_writer_leaves_a_non_utf8_journal_and_refuses() -> R {
    let s = Store::new()?;
    let mut journal = b"{\"v\": ".to_vec();
    journal.extend(not_utf8());
    fs::write(&s.paths.journal, &journal)?;
    let before = s.files();
    let err = s
        .run(json!([task("t")]))
        .err()
        .ok_or("journal overwritten")?;
    assert_eq!(exit(&err), 3, "{err}");
    assert_eq!(s.files(), before);
    assert_eq!(fs::read(&s.paths.journal)?, journal);
    Ok(())
}

#[test]
fn ledger_writer_refuses_when_the_archive_is_unreadable() -> R {
    let s = Store::new()?;
    if s.paths.archive.exists() {
        fs::remove_file(&s.paths.archive)?;
    }
    fs::create_dir(&s.paths.archive)?;
    let before = read(&s.paths.state);
    let err = s.run(json!([task("t")])).err().ok_or("committed blind")?;
    assert_eq!(exit(&err), 3, "{err}");
    assert_eq!(read(&s.paths.state), before);
    Ok(())
}

/// A boundary-anchored scanner: `ghp_` after a non-word character (or at
/// the start) with 16+ alphanumerics, as a `\b`-anchored regex matches.
fn scan_word(text: &str) -> Option<String> {
    let hit = text.match_indices("ghp_").any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let word = before.is_some_and(|c| c.is_alphanumeric() || c == '_');
        let run = text[at + 4..]
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .count();
        !word && run >= 16
    });
    hit.then(|| "ghp_…".to_owned())
}

fn run_word_scanned(req: &BatchRequest) -> Result<BatchResponse, LedgerError> {
    let clock = FakeClock::new(NOW);
    let scan = scan_word;
    Writer::new(&clock, &scan).batch(req)
}

#[test]
fn ledger_writer_refuses_a_secret_after_an_escaped_newline() -> R {
    let s = Store::new()?;
    s.ok(json!([task("t")]))?;
    let [state, log, _] = s.files();
    let outcome = "merged\nghp_abcdefghijklmnop0123";
    let req = s.req(
        json!([{"op": "close", "id": "th-T01", "outcome": outcome}]),
        "",
    )?;
    let err = run_word_scanned(&req).err().ok_or("secret written")?;
    assert_eq!(exit(&err), 2, "{err}");
    assert_eq!(read(&s.paths.state), state);
    let added = read(&s.paths.log)[log.len()..].to_owned();
    assert!(added.contains("secret_refused"), "{added}");
    assert!(!added.contains("abcdefghijklmnop"), "{added}");
    Ok(())
}

#[test]
fn ledger_writer_refuses_a_secret_shaped_request_id() -> R {
    let s = Store::new()?;
    let [state, log, _] = s.files();
    let req = s.req(json!([task("t")]), "ghp_abcdefghijklmnop0123")?;
    let err = s
        .run_with(&writer::NoFaults, &req)
        .err()
        .ok_or("secret request_id logged")?;
    assert_eq!(exit(&err), 2, "{err}");
    assert_eq!(read(&s.paths.state), state);
    let added = read(&s.paths.log)[log.len()..].to_owned();
    assert!(added.contains("secret_refused"), "{added}");
    assert!(!added.contains("abcdefghijklmnop"), "{added}");
    Ok(())
}

#[test]
fn ledger_writer_drops_an_orphan_archive_line_before_reusing_its_cv() -> R {
    let s = Store::new()?;
    s.ok(json!([task("t")]))?;
    let cv = s.state()["v"].as_u64().ok_or("v")? + 1;
    let orphan = json!({
        "archived_at": "2026-10-21T09:30Z", "closed_at": "2026-10-21T09:30Z",
        "kind": "task", "cv": cv,
        "item": {"id": "th-T09", "goal": "th-G01", "title": "orphan",
                 "status": "done", "to": "", "outcome": "x"},
    });
    append(&s.paths.archive, (orphan.to_string() + "\n").as_bytes())?;
    s.ok(json!([{"op": "close", "id": "th-T01", "outcome": "merged"}]))?;
    let at_cv: Vec<Value> = read(&s.paths.archive)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|l| l["cv"] == json!(cv))
        .collect();
    assert_eq!(at_cv.len(), 1, "{at_cv:?}");
    assert_eq!(at_cv[0]["item"]["id"], "th-T01");
    assert!(!read(&s.paths.archive).contains("th-T09"));
    Ok(())
}

/// The journal outlives the `state.json` replace: a kill there leaves the
/// new state and the journal, and the next writer drops the journal and
/// replays the request instead of applying it again.
#[test]
fn ledger_writer_kill_after_the_state_replace_replays_without_reapplying() -> R {
    let s = Store::new()?;
    let req = s.req(json!([task("crash me")]), "req-r")?;
    assert!(s.run_with(&KillAt(CommitStep::Replaced), &req).is_err());
    assert_eq!(s.ids("tasks"), ["th-T01"], "state.json not replaced");
    assert!(
        s.paths.journal.exists(),
        "journal removed before the replace"
    );
    let again = s.run_with(&writer::NoFaults, &req)?;
    assert_eq!(writer::render_ids(&again), "th-T01");
    assert_eq!(s.ids("tasks"), ["th-T01"]);
    assert_eq!(read(&s.paths.log).matches("crash me").count(), 2);
    assert!(!s.paths.journal.exists());
    Ok(())
}

/// `(seq, id, rev, op)` of each outbox line.
fn outbox_keys(s: &Store) -> Vec<(Value, Value, Value, Value)> {
    s.outbox()
        .iter()
        .map(|l| {
            let f = |k: &str| l[k].clone();
            (f("seq"), f("id"), f("rev"), f("op"))
        })
        .collect()
}

/// LDG-4.4 and LDG-2.8.2: a commit appends one outbox line per record it
/// changed, `{seq, epoch, code, id, rev, op, at}`: `seq` gapless across
/// commits, one `epoch` per store, `rev` the commit's `v`, `op` the record's
/// last event, and a closed record named once as `archived`.
#[test]
fn ledger_writer_appends_one_outbox_line_per_changed_record() -> R {
    let s = Store::new()?;
    let v = s.state()["v"].as_u64().ok_or("v")?;
    s.ok(json!([
        task("a"),
        task("b"),
        {"op": "update", "id": "th-T01", "status": "running"}
    ]))?;
    s.ok(json!([{"op": "close", "id": "th-T02", "outcome": "merged"}]))?;
    assert_eq!(
        outbox_keys(&s),
        vec![
            (json!(1), json!("th-G01"), json!(v), json!("open")),
            (json!(2), json!("th-T01"), json!(v + 1), json!("update")),
            (json!(3), json!("th-T02"), json!(v + 1), json!("open")),
            (json!(4), json!("th-T02"), json!(v + 2), json!("archived")),
        ]
    );
    let lines = s.outbox();
    let epoch = lines[0]["epoch"].as_str().ok_or("epoch")?;
    assert!(!epoch.is_empty());
    for l in &lines {
        let keys: Vec<&str> = l
            .as_object()
            .ok_or("object")?
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys.len(), 7, "{l}");
        assert_eq!(
            (&l["epoch"], &l["code"], &l["at"]),
            (&json!(epoch), &json!("th"), &json!("2026-10-21T10:00Z")),
            "{l}"
        );
    }
    Ok(())
}

/// AC3 for the outbox: a writer killed after the appends leaves its outbox
/// line; the replayed commit does not append it again and the next commit
/// continues `seq` with no gap.
#[test]
fn ledger_writer_kill_after_the_outbox_append_keeps_one_outbox_line() -> R {
    let s = Store::new()?;
    let req = s.req(json!([task("crash me")]), "req-o")?;
    assert!(s.run_with(&KillAt(CommitStep::Logged), &req).is_err());
    assert_eq!(
        s.outbox().len(),
        2,
        "outbox not appended before the replace"
    );
    s.run_with(&writer::NoFaults, &req)?;
    s.ok(json!([task("next")]))?;
    let ids: Vec<_> = outbox_keys(&s).into_iter().map(|k| (k.0, k.1)).collect();
    assert_eq!(
        ids,
        vec![
            (json!(1), json!("th-G01")),
            (json!(2), json!("th-T01")),
            (json!(3), json!("th-T02"))
        ]
    );
    Ok(())
}

/// A batch that commits nothing — refused, a no-op or dry-run prune, a
/// tamper, a replayed `request_id` — appends no outbox line.
#[test]
fn ledger_writer_appends_no_outbox_line_when_nothing_commits() -> R {
    let s = Store::new()?;
    let before = read(&s.paths.outbox);
    let secret = task("token ghp_abcdefghijklmnop0123456789");
    assert!(s.run(json!([secret])).is_err(), "secret written");
    assert!(
        s.run(json!([task("t"), {"op": "close", "id": "th-T09", "outcome": "x"}]))
            .is_err()
    );
    s.ok(json!([{"op": "prune"}]))?;
    s.ok(json!([{"op": "prune", "dry_run": true}]))?;
    assert!(
        s.run_with(&LocklessWrite, &s.req(json!([task("t")]), "")?)
            .is_err()
    );
    assert_eq!(read(&s.paths.outbox), before);
    let req = s.req(json!([task("once")]), "r-1")?;
    s.run_with(&writer::NoFaults, &req)?;
    let after = read(&s.paths.outbox);
    s.run_with(&writer::NoFaults, &req)?;
    assert_eq!(
        read(&s.paths.outbox),
        after,
        "a replayed request appended again"
    );
    Ok(())
}
