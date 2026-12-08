//! #12294 C2 slice 1: the brief-id grammar goldens replay against the port.
//!
//! `fixtures/brief_ids/gen.py` called the frozen `brief_ids.py` (freeze
//! `2b2096bf06`) on synthetic inputs: the id predicates and the two shared
//! patterns, `number`, `b34`, `enc34`, `allocate`, `allocate_request`, `link`
//! and `assign` with `request` / `link_to`. Each case here rebuilds the same
//! world in a temp dir and calls the port; results and files must match.

mod golden_source;

use std::path::{Path, PathBuf};

use golden_source::source_problems;
use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::writers::brief_ids::{
    LinkError, Paths, allocate, allocate_request, assign_kind, grammar, is_any_id, is_brief_id,
    is_request_id, link, try_number,
};

fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/brief_ids/golden.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

fn text(v: &Value) -> &str {
    v.as_str().expect("string")
}

/// `{"ok": v}` or `{"err": line}`, the golden's result shape.
fn res(r: Result<Value, String>) -> Value {
    match r {
        Ok(v) => json!({ "ok": v }),
        Err(e) => json!({ "err": e }),
    }
}

/// The golden's result shape of one case.
fn want(case: &Value) -> Value {
    match case.get("ok") {
        Some(v) => json!({ "ok": v }),
        None => json!({ "err": case["err"] }),
    }
}

/// A world as `gen.py` builds it: `local/briefs`, the registry text (none when empty), media files.
struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl World {
    fn new(registry: &str, media: &[Value], files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical");
        std::fs::create_dir_all(root.join("local/briefs")).expect("mkdir");
        if !registry.is_empty() {
            std::fs::write(root.join("local/briefs/registry.jsonl"), registry).expect("write");
        }
        for m in media {
            let d = root.join("local/owner-queue/media");
            std::fs::create_dir_all(&d).expect("mkdir");
            std::fs::write(d.join(text(m)), "").expect("write");
        }
        for (rel, t) in files {
            std::fs::write(root.join(rel), t).expect("write");
        }
        Self { _dir: dir, root }
    }
    fn paths(&self) -> Paths {
        Paths {
            repo: self.root.clone(),
        }
    }
    fn read(&self, rel: &str) -> Value {
        std::fs::read_to_string(self.root.join(rel)).map_or(Value::Null, Value::String)
    }
}

const REG: &str = "local/briefs/registry.jsonl";

/// Why: a golden is parity evidence only against the frozen scripts it came from.
/// What: `source` names a freeze in `FREEZES` and `brief_ids.py`.
/// Test: this test.
#[test]
fn brief_ids_golden_records_its_source() {
    let g = golden();
    assert_eq!(source_problems(&g), Vec::<String>::new());
    assert!(g["source"]["scripts"].get("brief_ids.py").is_some());
}

/// Why: every reader and the allocator must agree with the freeze on one number per id.
/// What: each golden section replayed against the port: the predicates and patterns, `number`
/// (only where `ANY_ID_RE` matches; the port refuses the rest), `b34`, `enc34`, both allocators,
/// `link` (the error, then the registry bytes) and `assign` with `request` / `link_to`.
/// Test: this test.
#[test]
fn brief_ids_grammar_matches_the_freeze_goldens() {
    let g = golden();
    let mut bad = Vec::new();
    let mut check = |what: String, got: Value, want: Value| {
        if got != want {
            bad.push(format!("{what}: port {got} != python {want}"));
        }
    };
    check(
        "PREFIXED_PATTERN".into(),
        json!(grammar::PREFIXED_PATTERN),
        g["patterns"]["prefixed"].clone(),
    );
    check(
        "ID_PATTERN".into(),
        json!(grammar::ID_PATTERN),
        g["patterns"]["id"].clone(),
    );
    for c in g["ids"].as_array().expect("ids") {
        let s = text(&c["s"]);
        let got = json!({
            "any": is_any_id(s), "brief": is_brief_id(s), "request": is_request_id(s),
            "prefixed": grammar::is_prefixed(s), "token": grammar::is_id_token(s),
            "number": if c["any"].as_bool() == Some(true) {
                res(try_number(s).map(Value::from).map_err(|e| e.last_line()))
            } else { Value::Null },
        });
        let want = json!({
            "any": c["any"], "brief": c["brief"], "request": c["request"],
            "prefixed": c["prefixed"], "token": c["token"], "number": c["number"],
        });
        check(format!("id {s:?}"), got, want);
    }
    for c in g["b34"].as_array().expect("b34") {
        let got = res(grammar::b34(text(&c["s"]))
            .map(Value::from)
            .map_err(|e| e.last_line()));
        check(format!("b34 {}", c["s"]), got, want(c));
    }
    for c in g["enc34"].as_array().expect("enc34") {
        let v = c["v"].as_i64().expect("v");
        let got = res(grammar::enc34(v)
            .map(Value::from)
            .map_err(|e| e.last_line()));
        check(format!("enc34 {v}"), got, want(c));
    }
    for c in g["allocate"].as_array().expect("allocate") {
        let w = World::new(text(&c["registry"]), c["media"].as_array().expect("m"), &[]);
        let got = res(allocate(&w.paths()).map(Value::from));
        check(format!("allocate {}", c["name"]), got, want(c));
    }
    for c in g["allocate_request"].as_array().expect("allocate_request") {
        let w = World::new(text(&c["registry"]), &[], &[]);
        let got = res(allocate_request(&w.paths()).map(Value::from));
        check(format!("allocate_request {}", c["name"]), got, want(c));
    }
    for c in g["link"].as_array().expect("link") {
        let w = World::new(text(&c["registry"]), &[], &[]);
        let r = link(text(&c["a"]), text(&c["b"]), &w.root.join(REG));
        let got = json!({ "result": r.err().map(|e| e.last_line()), "after": w.read(REG) });
        let want = json!({ "result": c["result"], "after": c["after"] });
        check(format!("link {}", c["name"]), got, want);
    }
    let clock = FakeClock::new(g["clock"].as_f64().expect("clock"));
    let f = "local/briefs/x.md";
    for c in g["assign"].as_array().expect("assign") {
        let w = World::new(text(&c["registry"]), &[], &[(f, text(&c["text"]))]);
        let request = c["request"].as_bool().expect("request");
        let link_to = c["link_to"].as_str();
        let r = assign_kind(f, "demo", request, link_to, &w.paths(), &w.root, &clock);
        let got = json!({
            "res": res(r.map(|(id, created)| json!([id, created]))),
            "registry": w.read(REG), "text": w.read(f),
        });
        let want =
            json!({ "res": want(c), "registry": c["after_registry"], "text": c["after_text"] });
        check(format!("assign {}", c["name"]), got, want);
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Why: an id outside the grammar must fail loudly, never read as 0 (the hex-era port did).
/// What: strings no id pattern matches are `Malformed`; an id past the alphabet or space errs.
/// Test: this test.
#[test]
fn malformed_ids_are_refused() {
    for s in [
        "", "MB00l0", "MBo000", "mb000g", "MB000G", "B00g0", "MR000", "MB0000x", "X",
    ] {
        assert_eq!(
            try_number(s),
            Err(grammar::IdError::Malformed(s.to_owned())),
            "{s:?}"
        );
    }
    assert_eq!(grammar::b34("00l0"), Err(grammar::IdError::NotBase34));
    assert_eq!(
        grammar::enc34(i64::from(grammar::B34_SPACE)),
        Err(grammar::IdError::OutOfRange(i64::from(grammar::B34_SPACE)))
    );
    assert_eq!(
        try_number("MB00ff\n").map_err(|e| e.last_line()),
        Err("ValueError: substring not found".to_owned())
    );
}

/// Why: a new brief id that reads as hex would share a number with an old `MB` id.
/// What: from every start inside a hex-only run the allocator lands on the first non-hex string.
/// Test: this test.
#[test]
fn allocation_skips_all_hex_candidates() {
    let at = |s: &str| grammar::SPACE + grammar::b34(s).expect("b34");
    assert_eq!(grammar::next_brief(None).as_deref(), Ok("MB000g"));
    assert_eq!(
        grammar::next_brief(Some(at("0azz"))).as_deref(),
        Ok("MB0b0g")
    );
    assert_eq!(
        grammar::next_brief(Some(at("0aff"))).as_deref(),
        Ok("MB0afg")
    );
    assert_eq!(
        grammar::next_brief(Some(at("fffz"))).as_deref(),
        Ok("MBffg0")
    );
    for v in 0..=at("1000") - grammar::SPACE {
        let id = grammar::next_brief(Some(grammar::SPACE + v)).expect("id");
        assert!(id[2..].chars().any(|c| !c.is_ascii_hexdigit()), "{id}");
        assert!(
            try_number(&id).expect("number") > grammar::SPACE + v,
            "{id}"
        );
    }
    assert_eq!(
        grammar::next_brief(Some(at("zzzz"))),
        Err(grammar::IdError::BriefsExhausted)
    );
    assert_eq!(grammar::next_request(Some(0xff)).as_deref(), Ok("MR007i"));
}

/// Why: a link that fails half-way must not cost the registry its rows (#12294 fail-closed).
/// What: the temporary path is taken by a directory, so the new registry cannot be written (as
/// any user, root included); `link` returns `LinkError::Write` and the registry bytes are unchanged.
/// Test: this test.
#[test]
fn a_failed_registry_write_leaves_the_registry_whole() {
    let rows =
        "{\"id\": \"MR0000\", \"path\": \"a.md\"}\n{\"id\": \"MB000g\", \"path\": \"b.md\"}\n";
    let w = World::new(rows, &[], &[]);
    let tmp = w.root.join(format!("{REG}.tmp-{}", std::process::id()));
    std::fs::create_dir(&tmp).expect("mkdir");
    let r = link("MR0000", "MB000g", &w.root.join(REG));
    assert!(matches!(r, Err(LinkError::Write { .. })), "{r:?}");
    assert!(r.expect_err("err").last_line().contains(".tmp-"));
    assert_eq!(w.read(REG), Value::String(rows.to_owned()));
}

/// Why: a row appended while `link` rewrites the registry must survive, or `allocate` can issue
/// its id again (#12294 C2 review).
/// What: the test plays an appender mid-append: it holds `local/briefs/.lock` and has the
/// registry open for append. `link` runs on another thread; the appender writes one row after
/// giving `link` time to finish (an unserialized `link` renames a new file over the registry
/// first, so the row lands on the replaced inode). Then the lock is released. The registry must
/// hold the row and the link.
/// Test: this test.
#[test]
fn an_append_racing_link_keeps_its_row() {
    use std::io::Write;
    let rows =
        "{\"id\": \"MR0000\", \"path\": \"a.md\"}\n{\"id\": \"MB000g\", \"path\": \"b.md\"}\n";
    let w = World::new(rows, &[], &[]);
    let reg = w.root.join(REG);
    let held = std::fs::File::create(w.root.join("local/briefs/.lock")).expect("lock file");
    held.lock().expect("lock");
    let mut appender = std::fs::OpenOptions::new()
        .append(true)
        .open(&reg)
        .expect("open");
    let (tx, rx) = std::sync::mpsc::channel();
    let r2 = reg.clone();
    let linker = std::thread::spawn(move || {
        let r = link("MR0000", "MB000g", &r2);
        let _ = tx.send(());
        r
    });
    // A serialized `link` blocks on the lock; an unserialized one finishes here.
    let _ = rx.recv_timeout(std::time::Duration::from_millis(500));
    let row = "{\"id\": \"MB000h\", \"path\": \"c.md\"}\n";
    appender.write_all(row.as_bytes()).expect("append");
    drop(appender);
    held.unlock().expect("unlock");
    linker.join().expect("join").expect("link");
    let after = std::fs::read_to_string(&reg).expect("read");
    assert!(after.contains("\"MB000h\""), "appended row lost:\n{after}");
    assert!(
        after.contains("\"brief\": \"MB000g\"") && after.contains("\"request\": \"MR0000\""),
        "link not recorded:\n{after}"
    );
}
