//! W1c parity: the `chat` port against the Architect's `chat_*.py` answers on
//! synthetic input (`tests/fixtures/chat/goldens.json`; the generator and its
//! command are in `tests/fixtures/chat/gen_goldens.py` and its README).
//!
//! The generator pins three seams this file mirrors: every clock read is
//! 2026-01-02T03:04:05Z, one byte counter from 0x10 feeds every random draw,
//! and the redactor is the identity. Paths under a temporary chat dir read
//! `<D>`.

use std::cell::Cell;
use std::collections::HashMap;
use std::fs;
use std::io::{Cursor, Read, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use chrono::{DateTime, TimeZone as _, Utc};
use serde_json::{Value, json};
use trusty_architect::chat::store::{self, BlockRef, ChatEnv, Image, Post, PostFile, Rec, RecVal};
use trusty_architect::chat::{
    ChatError, Served, blobs, files, no_redact, thr, thread, tree, turns,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn goldens() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/chat/goldens.json");
    let text = fs::read_to_string(path).expect("goldens.json");
    serde_json::from_str(&text).expect("goldens parse")
}

/// The generator's clock and byte counter.
struct TestEnv {
    ctr: Cell<u64>,
}

impl TestEnv {
    fn at(n: u64) -> Self {
        Self { ctr: Cell::new(n) }
    }
}

impl ChatEnv for TestEnv {
    fn now(&self) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5)
            .single()
            .expect("fixed time")
    }
    fn fill(&self, buf: &mut [u8]) -> std::io::Result<()> {
        for b in buf {
            *b = ((0x10 + self.ctr.get()) % 256) as u8;
            self.ctr.set(self.ctr.get() + 1);
        }
        Ok(())
    }
}

/// `<D>` for the temp dir, canonical form first.
fn norm(v: Value, d: &Path) -> Value {
    let real = fs::canonicalize(d)
        .expect("canonical tmp")
        .to_string_lossy()
        .into_owned();
    let raw = d.to_string_lossy().into_owned();
    let text = v.to_string().replace(&real, "<D>").replace(&raw, "<D>");
    serde_json::from_str(&text).expect("re-parse")
}

fn verdict<T: serde::Serialize>(r: Result<T, ChatError>, d: &Path) -> Value {
    match r {
        Ok(v) => json!({"ok": norm(serde_json::to_value(v).expect("value"), d)}),
        Err(ChatError::Invalid(m)) => json!({"err": "ValueError", "msg": m}),
        Err(ChatError::TooLarge(m)) => json!({"err": "TooLarge", "msg": m}),
        Err(e) => json!({"err": "other", "msg": e.to_string()}),
    }
}

fn rec_verdict(r: Result<Rec, ChatError>, d: &Path) -> Value {
    verdict(r.map(|rec| rec.to_value().expect("rec value")), d)
}

fn served_json(s: Option<Served>) -> Value {
    s.map_or(Value::Null, |s| {
        let hex: String = s.data.iter().map(|b| format!("{b:02x}")).collect();
        let headers: serde_json::Map<String, Value> =
            s.headers.into_iter().map(|(k, v)| (k, json!(v))).collect();
        json!([hex, s.content_type, headers])
    })
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .expect("array")
        .iter()
        .map(|x| x.as_str().expect("str").to_owned())
        .collect()
}

fn post<'a>(thread: &'a str, text: &'a str, target: Option<&'a str>) -> Post<'a> {
    Post {
        thread,
        text: Some(text),
        image: None,
        target,
        files: Vec::new(),
        re: None,
    }
}

#[test]
fn chat_store_records_match_python() -> TestResult {
    let g = goldens();
    let tmp = tempfile::tempdir()?;
    let env = TestEnv::at(0);
    let ids: [&str; 10] = [
        "T99",
        "ai-T08",
        "x",
        "-a",
        &"a".repeat(32),
        &"a".repeat(33),
        "T99\n",
        "T 9",
        "Té",
        "",
    ];
    assert_eq!(
        json!(
            ids.iter()
                .map(|s| store::is_thread_id(s))
                .collect::<Vec<_>>()
        ),
        g["thread_ids"]
    );
    let targets: [&str; 7] = [
        "tm-api",
        "a.b-c_d",
        "",
        &"x".repeat(64),
        &"x".repeat(65),
        "bad name",
        "ok\n",
    ];
    assert_eq!(
        json!(
            targets
                .iter()
                .map(|s| store::is_target(s))
                .collect::<Vec<_>>()
        ),
        g["targets"]
    );
    let tok = [
        (Some("Bearer abc"), "abc"),
        (Some("Bearer  abc "), "abc"),
        (Some("bearer abc"), "abc"),
        (Some("Bearer abd"), "abc"),
        (Some("Bearer "), ""),
        (None, "abc"),
    ];
    assert_eq!(
        json!(
            tok.iter()
                .map(|(h, t)| store::token_ok(*h, t))
                .collect::<Vec<_>>()
        ),
        g["token_ok"]
    );

    let sd = tmp.path().join("store");
    // The goldens hold the token as code points, so no key-shaped literal is committed.
    let points = |s: String| json!(s.chars().map(u32::from).collect::<Vec<_>>());
    assert_eq!(points(store::ensure_token(&sd, &env)?), g["token"]);
    assert_eq!(points(store::ensure_token(&sd, &env)?), g["token_again"]);
    let b64 = [
        "iVBORw0KGgo=",
        "QQ==",
        "QQ=",
        "QQ",
        "QUFB",
        "QUFB=",
        "QUE=",
        "QUE==",
        "Q",
        "QQ==QQ",
        "a b",
        "",
    ];
    let mut ups = vec![("pic.png", "iVBORw0KGgo=")];
    ups.extend(b64.iter().map(|b| ("x.gif", *b)));
    ups.extend([
        ("doc.pdf", "QQ=="),
        ("noext", "QQ=="),
        ("../a b*c.JPG", "QQ=="),
    ]);
    let got: Vec<Value> = ups
        .iter()
        .map(|(n, b)| verdict(store::save_upload(&sd, n, b, &env), tmp.path()))
        .collect();
    assert_eq!(json!(got), g["uploads"]);

    let file = PostFile::Blob(blobs::BlobFile {
        blob: "b".repeat(64),
        name: "n.txt".to_owned(),
        size: 3,
        content_type: "text/plain".to_owned(),
        kind: "text".to_owned(),
        path: "/x/n.txt".to_owned(),
    });
    let re = BlockRef {
        id: "b1234".to_owned(),
        text: "quoted".to_owned(),
        cue: "quoted".to_owned(),
        path: Some("/t.jsonl".to_owned()),
        off: 7,
    };
    let (long, wide) = ("y".repeat(8001), "ü".repeat(8000));
    let posts = vec![
        post("T99", "  hello  ", None),
        post("T99", "to a session", Some("tm-api")),
        Post {
            image: Some(Image {
                name: "s.png",
                data: "QQ==",
            }),
            ..post("ai-T08", "", None)
        },
        Post {
            files: vec![file],
            re: Some(re),
            ..post("T99", "with files", None)
        },
        post("bad id", "x", None),
        post("T99", "x", Some("bad name")),
        post("T99", "   ", None),
        post("T99", long.as_str(), None),
        post("T99", wide.as_str(), None),
    ];
    let got: Vec<Value> = posts
        .into_iter()
        .map(|p| rec_verdict(store::post_chat(&sd, p, &env), tmp.path()))
        .collect();
    assert_eq!(json!(got), g["posts"]);
    let opens = vec![
        verdict(store::open_thread(&sd, "T99", None, &env), tmp.path()),
        verdict(
            store::open_thread(&sd, "D1a", Some("tm-x"), &env),
            tmp.path(),
        ),
        verdict(store::open_thread(&sd, "D1a", None, &env), tmp.path()),
    ];
    assert_eq!(json!(opens), g["opens"]);
    let sets = vec![
        rec_verdict(
            store::set_target(&sd, "main", Some("tm-y"), &env),
            tmp.path(),
        ),
        rec_verdict(store::set_target(&sd, "main", None, &env), tmp.path()),
    ];
    assert_eq!(json!(sets), g["targets_set"]);
    let menu = ["opus", "sonnet"];
    let models = vec![
        rec_verdict(
            store::post_model(&sd, "main", "opus", Some("tm-y"), &menu, "owner", &env),
            tmp.path(),
        ),
        rec_verdict(
            store::post_model(&sd, "main", "gpt", Some("tm-y"), &menu, "Owner", &env),
            tmp.path(),
        ),
    ];
    assert_eq!(json!(models), g["models"]);
    assert_eq!(
        env.ctr.get(),
        g["ctr_blobs"].as_u64().expect("ctr"),
        "random draws in the prototype's order"
    );

    let msgs = sd.join("messages.jsonl");
    let mut f = fs::OpenOptions::new().append(true).open(&msgs)?;
    std::io::Write::write_all(&mut f, b"not json\n[1, 2]\n{\"torn\": ")?;
    let text = fs::read_to_string(&msgs)?;
    let want = g["messages_text"].as_str().expect("text");
    assert_eq!(
        norm(json!(text), tmp.path()),
        json!(want),
        "messages.jsonl bytes"
    );
    // The offset counts the real temp-dir path bytes, which differ in length
    // from the generator's; the bytes themselves are compared above.
    let (recs, end) = store::read_jsonl(&msgs, 0)?;
    assert_eq!(norm(json!(recs), tmp.path()), g["read_jsonl"][0]);
    assert_eq!(end as usize, text.len() - "{\"torn\": ".len());
    Ok(())
}

#[test]
fn chat_store_token_and_reads() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let env = TestEnv::at(0);
    let tok = store::ensure_token(tmp.path(), &env)?;
    let mode = fs::metadata(tmp.path().join("token"))?.permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(
        fs::read_to_string(tmp.path().join("token"))?,
        format!("{tok}\n")
    );
    let p = tmp.path().join("m.jsonl");
    fs::write(&p, "{\"a\": 1}\r\n{\"b\": 2}\n{\"c\"")?;
    let (recs, end) = store::read_jsonl(&p, 0)?;
    assert_eq!(recs, vec![json!({"a": 1}), json!({"b": 2})]);
    assert_eq!(end, 19);
    let (rest, end2) = store::read_jsonl(&p, end)?;
    assert!(
        rest.is_empty() && end2 == end,
        "a torn line waits for the next read"
    );
    assert_eq!(
        store::read_jsonl(&tmp.path().join("none"), 5)?,
        (Vec::new(), 5)
    );
    Ok(())
}

#[test]
fn chat_blobs_match_python() -> TestResult {
    let g = goldens();
    let names: [&str; 15] = [
        "a.PNG",
        "dir/x.pdf",
        "c:\\w\\r.md",
        "\u{202e}evil\u{200b}.txt",
        "  ",
        "",
        &format!("{}.zip", "x".repeat(130)),
        "z.tar.gz",
        ".hidden",
        "a.",
        "noext",
        "s.SVG",
        "t.jsonl",
        "u\u{378}v.bin",
        "p\u{e000}q.csv",
    ];
    let got: Vec<Value> = names
        .iter()
        .map(|n| json!([blobs::clean_name(n), blobs::type_of(n), blobs::kind_of(n)]))
        .collect();
    assert_eq!(json!(got), g["blob_names"]);

    let tmp = tempfile::tempdir()?;
    let env = TestEnv::at(0);
    let bd = tmp.path().join("blobs");
    let saves: [(&str, &[u8], i64); 5] = [
        ("p.png", b"\x89PNG-bytes", 10),
        ("p.png", b"\x89PNG-bytes", 10),
        ("r é.pdf", b"%PDF-1", 6),
        ("e.txt", b"", 0),
        ("short.txt", b"abc", 5),
    ];
    let got: Vec<Value> = saves
        .iter()
        .map(|(n, data, len)| {
            verdict(
                blobs::save(&bd, n, &mut Cursor::new(data.to_vec()), *len, &env),
                tmp.path(),
            )
        })
        .collect();
    assert_eq!(json!(got), g["blob_saves"]);
    let saved: Vec<Value> = got.iter().filter_map(|v| v.get("ok").cloned()).collect();
    let items: Vec<Value> = saved
        .iter()
        .map(|s| json!({"blob": s["blob"], "name": s["name"]}))
        .collect();
    let cases = [
        json!(items),
        json!([]),
        Value::Null,
        json!("x"),
        json!([{"blob": "0".repeat(64)}]),
        json!([7]),
        json!(vec![json!({}); 11]),
    ];
    let got: Vec<Value> = cases
        .iter()
        .map(|c| {
            verdict(
                blobs::resolve(&bd, if c.is_null() { None } else { Some(c) }),
                tmp.path(),
            )
        })
        .collect();
    assert_eq!(json!(got), g["blob_resolve"]);
    let mut reads: Vec<Value> = saved
        .iter()
        .map(|s| served_json(blobs::read(&bd, s)))
        .collect();
    reads.push(served_json(blobs::read(
        &bd,
        &json!({"blob": "0".repeat(64)}),
    )));
    reads.push(served_json(blobs::read(&bd, &json!({"blob": "zz"}))));
    assert_eq!(json!(reads), g["blob_read"]);
    let wire = [
        json!({"blob": "h", "path": "/p", "name": "n.md", "size": 4}),
        json!({"blob": "h", "path": "/q", "name": "m", "size": 1, "type": "x/y"}),
        json!({"path": "/r"}),
        json!("s"),
    ];
    assert_eq!(json!(blobs::wire_lines(&wire)), g["wire"]);
    Ok(())
}

#[test]
fn chat_blob_store_dedupes_and_refuses() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let env = TestEnv::at(0);
    let a = blobs::save(
        tmp.path(),
        "a.txt",
        &mut Cursor::new(b"same".to_vec()),
        4,
        &env,
    )?;
    let b = blobs::save(
        tmp.path(),
        "b.txt",
        &mut Cursor::new(b"same".to_vec()),
        4,
        &env,
    )?;
    assert_eq!(a.path, b.path, "the same bytes dedupe to one blob");
    assert_eq!(
        fs::read_dir(blobs::root(tmp.path()).join("tmp"))?.count(),
        0,
        "no .part left"
    );
    let mode = fs::metadata(blobs::root(tmp.path()))?.permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
    assert!(blobs::blob_path(tmp.path(), "../x").is_none());
    let big = (blobs::DEFAULT_FILE + 1) as i64;
    let err = blobs::save(tmp.path(), "x", &mut Cursor::new(Vec::new()), big, &env)
        .expect_err("over cap");
    assert!(matches!(err, ChatError::TooLarge(_)), "{err}");
    Ok(())
}

#[test]
fn chat_files_match_python() -> TestResult {
    let g = goldens();
    let tmp = tempfile::tempdir()?;
    let fd = tmp.path().join("files");
    let up = files::uploads(&fd);
    fs::create_dir_all(&up)?;
    for (n, data) in [
        ("c010203abcdef-report.pdf", "%PDF"),
        ("c010203abcdef-pic.png", "PNG"),
        ("c010203abcdef-x", "x"),
        ("c010203abcdef-r\u{e9}.txt", "t"),
    ] {
        fs::write(up.join(n), data)?;
    }
    std::os::unix::fs::symlink(
        up.join("c010203abcdef-x"),
        up.join("c010203abcdef-link.txt"),
    )?;
    let fnames = [
        "c010203abcdef-report.pdf",
        "c010203abcdef-pic.png",
        "c010203abcdef-x",
        "c010203abcdef-link.txt",
        "c010203abcdef-missing.txt",
        "../c010203abcdef-x",
        "c010203abcdef-a.b.c",
        "c010203abcdef-r\u{e9}.txt",
    ];
    let kinds: Vec<Value> = fnames
        .iter()
        .chain(["a.TSX", "Makefile", "x.makefile", "no-dash"].iter())
        .map(|n| json!([files::kind(n), files::display(n)]))
        .collect();
    assert_eq!(json!(kinds), g["file_kinds"]);
    let cases = [
        json!(fnames[..3]),
        json!([fnames[3]]),
        json!([fnames[4]]),
        json!([]),
        Value::Null,
        json!(vec![fnames[0]; 11]),
        json!([5]),
    ];
    let got: Vec<Value> = cases
        .iter()
        .map(|c| {
            verdict(
                files::resolve(&fd, if c.is_null() { None } else { Some(c) }),
                tmp.path(),
            )
        })
        .collect();
    assert_eq!(json!(got), g["file_resolve"]);
    let reads: Vec<Value> = fnames
        .iter()
        .map(|n| served_json(files::read(&fd, n)))
        .collect();
    assert_eq!(json!(reads), g["file_read"]);
    Ok(())
}

fn pairs(v: Option<Vec<(String, String)>>) -> Value {
    v.map_or(Value::Null, |p| {
        json!(
            p.into_iter()
                .map(|(k, v)| json!([k, v]))
                .collect::<Vec<_>>()
        )
    })
}

#[test]
fn chat_transcript_matches_python() {
    let g = goldens();
    let lines = strs(&g["transcript_lines"]);
    assert_eq!(json!(thread::parse_transcript(&lines)), g["transcript"]);
    let blk = [
        "x\n```il\na: 1\n```\ny\n```il  \nb: 2\nc\n```",
        "```il\n```",
        "no fence",
        "```ilx\na: 1\n```",
        "```suggestion\n* s1\n12. s2\n123. s3\n```\n```suggestions\n\u{2022} s4\n```",
    ];
    let got: Vec<Value> = blk
        .iter()
        .map(|t| {
            let b = thread::parse_block(t);
            json!([
                pairs(b.clone()),
                thread::parse_suggestions(t, b.as_deref()),
                thread::strip_blocks(t)
            ])
        })
        .collect();
    assert_eq!(json!(got), g["blocks_il"]);
}

fn turn_json(t: &turns::Turn) -> Value {
    json!({
        "off": t.off, "uuid": t.uuid, "ts": t.ts, "re": t.re, "source": t.source, "label": t.label,
        "thread": t.thread, "text": t.text, "images": t.images, "reply": t.reply, "reply_ts": t.reply_ts,
        "said": t.said, "il": pairs(t.il.clone()), "suggest": t.suggest, "mid": t.mid, "ids": null,
    })
}

// #12897: a relay.sh flag is never read as the session name.
#[test]
fn relay_sh_flags_are_never_the_session() {
    for flags in ["--owner ", "--no-task ", "--no-task --owner ", ""] {
        let command = format!("scripts/relay.sh {flags}tm-api \"hello there\"");
        let rec = json!({
            "type": "assistant",
            "uuid": "u1",
            "timestamp": "2026-01-01T10:00:00Z",
            "message": {"content": [{"type": "tool_use", "name": "Bash", "input": {"command": command}}]},
        });
        let events = thread::parse_transcript(&[rec.to_string()]);
        let relays: Vec<(&str, &str)> = events
            .iter()
            .filter(|e| e["kind"] == "relay")
            .map(|e| {
                (
                    e["to"].as_str().unwrap_or(""),
                    e["text"].as_str().unwrap_or(""),
                )
            })
            .collect();
        assert_eq!(relays, vec![("tm-api", "hello there")], "{command}");
    }
}

/// The `chat_activity.Tail` seam: each complete line that parses as a JSON
/// object, at its byte offset.
fn conversation(text: &str) -> turns::Conversation {
    let mut conv = turns::Conversation::new("Owner");
    let mut off = 0;
    for line in text.split_inclusive('\n').filter(|l| l.ends_with('\n')) {
        if let Ok(rec @ Value::Object(_)) = serde_json::from_str::<Value>(line) {
            conv.ingest(&rec, off as i64, &no_redact);
        }
        off += line.len();
    }
    conv
}

#[test]
fn chat_turns_match_python() {
    let g = goldens();
    let got: Vec<Value> = g["classify_cases"]
        .as_array()
        .expect("cases")
        .iter()
        .map(|c| {
            let (s, l, t) = turns::classify(
                c[0].as_str().expect("text"),
                &c[1],
                c[2].as_bool().expect("mid"),
                "Owner",
            );
            json!([s, l, t])
        })
        .collect();
    assert_eq!(json!(got), g["classify"]);

    let text: String = g["conv_records"]
        .as_array()
        .expect("records")
        .iter()
        .map(|r| format!("{}\n", py_dumps(r)))
        .chain(["{bad\n".to_owned()])
        .collect();
    let conv = conversation(&text);
    let tt = &conv.turns;
    assert_eq!(
        json!(tt.iter().map(turn_json).collect::<Vec<_>>()),
        g["conv_turns"]
    );
    let open: Vec<bool> = tt.iter().map(|t| conv.is_open(t)).collect();
    let state =
        json!({"start": conv.start, "ended": conv.ended, "boundary": conv.boundary, "open": open});
    assert_eq!(state, g["conv_state"]);
    let words = ["T99", "ai-T08", "words", "word", "D1a", "free name"];
    let got: Vec<Value> = tt
        .iter()
        .map(|t| json!(words.map(|w| turns::mentions(t, w))))
        .collect();
    assert_eq!(json!(got), g["mentions"]);
    let offs =
        |(w, m): (Vec<usize>, bool)| json!([w.iter().map(|i| tt[*i].off).collect::<Vec<_>>(), m]);
    let all = |_: &turns::Turn| true;
    let pages = vec![
        offs(turns::page(tt, all, None, None, turns::PAGE)),
        offs(turns::page(tt, all, None, None, 2)),
        offs(turns::page(tt, all, Some(tt[2].off), None, 1)),
        offs(turns::page(tt, all, None, Some(tt[1].off), turns::PAGE)),
        offs(turns::page(tt, |_| false, None, None, turns::PAGE)),
        offs(turns::page(
            tt,
            |t| t.source == "system",
            None,
            None,
            turns::PAGE,
        )),
    ];
    assert_eq!(json!(pages), g["page"]);
    let clears: Vec<String> = ["2026-01-02T03:04:05Z", "2025-12-31T23:59Z", "bad", "", ""]
        .iter()
        .map(|t| turns::clear_name(t, "2026-01-02"))
        .collect();
    assert_eq!(json!(clears), g["clear_name"]);
    let evs: Vec<turns::ToolEvent> = g["calls_events"]
        .as_array()
        .expect("events")
        .iter()
        .map(|e| turns::ToolEvent {
            off: e["off"].as_i64().expect("off"),
            ts: e["ts"].clone(),
            k: e["k"].as_str().expect("k").to_owned(),
            name: e["name"].clone(),
            target: e["target"].clone(),
            id: e["id"].as_str().expect("id").to_owned(),
        })
        .collect();
    let pending = vec!["i7".to_owned()];
    let calls = vec![
        turns::calls(&evs, &pending, 0, None, 50),
        turns::calls(&evs, &pending, 5, Some(10), 50),
        turns::calls(&evs, &pending, 5, Some(10), 1),
        turns::calls(&evs, &pending, 13, None, 50),
        turns::calls(&evs, &pending, 9, Some(2), 50),
    ];
    assert_eq!(json!(calls), g["calls"]);
}

/// `json.dumps(v)` (default separators, ASCII escapes), as the generator wrote
/// the transcript lines, so the byte offsets match.
fn py_dumps(v: &Value) -> String {
    trusty_architect::to_python_json(v, true).expect("dumps")
}

#[test]
fn chat_tree_matches_python() {
    let g = goldens();
    let ids = [
        tree::block_id("r1", 0, "x"),
        tree::block_id("ru", 3, &"y".repeat(60)),
        tree::block_id("", 0, ""),
    ];
    assert_eq!(json!(ids), g["block_ids"]);
    let bids = ["b12ab", "b12lb", "b1234\n", "B1234", "b123"];
    assert_eq!(json!(bids.map(tree::is_block_id)), g["is_bid"]);
    let w700 = "w ".repeat(700);
    let nums: Vec<String> = (0..13).map(|i| i.to_string()).collect();
    let joined = nums.join(" ");
    let qc: Vec<Value> = ["  short  ", w700.as_str(), joined.as_str()]
        .iter()
        .map(|s| json!([tree::quote(s, &no_redact), tree::cue(s, &no_redact)]))
        .collect();
    assert_eq!(json!(qc), g["quote_cue"]);
    let r = json!({"path": "/t", "off": 5});
    let ctx = [
        tree::in_context(Some(&r), Some("/t"), Some(3)),
        tree::in_context(Some(&r), Some("/t"), Some(5)),
        tree::in_context(Some(&r), Some("/u"), None),
        tree::in_context(Some(&json!({"path": "/t"})), Some("/t"), None),
        tree::in_context(None, Some("/t"), None),
        tree::in_context(Some(&json!({"path": "/t", "off": "9"})), Some("/t"), None),
    ];
    assert_eq!(json!(ctx), g["in_context"]);
    let re = json!({"id": "b1", "cue": "c", "text": "l1\nl2"});
    let bodies = [
        tree::re_body(&re, "ans", true),
        tree::re_body(&re, "ans", false),
        tree::re_body(&re, "", false),
    ];
    assert_eq!(json!(bodies), g["re_body"]);

    let text: String = g["conv_records"]
        .as_array()
        .expect("records")
        .iter()
        .map(|r| format!("{}\n", py_dumps(r)))
        .collect();
    let conv = conversation(&text);
    let mut idx: HashMap<String, (i64, String)> = HashMap::new();
    idx.insert("b12ab".to_owned(), (-1, "x".to_owned()));
    idx.insert("bzzzz".to_owned(), (9999, "y".to_owned()));
    let par: HashMap<String, i64> = tree::parents(&conv.turns, &idx)
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    assert_eq!(json!(par), g["tree_parents2"]);
    let chain = HashMap::from([(3, 2), (2, 1), (7, 7)]);
    assert_eq!(tree::root_of(3, &chain), 1);
    assert_eq!(tree::root_of(7, &chain), 7, "a cycle stops");
}

#[test]
fn chat_thr_matches_python() -> TestResult {
    let g = goldens();
    let tids = [
        "main",
        "THR-ab12",
        "THR-ablo",
        "THR-ab12\n",
        "ai-T08",
        "ai-D1a",
        "ar-A00",
        "T99",
        "P01",
        "S0a",
        "MB1430",
        "B12ab",
        "MBzz00",
        "x",
    ];
    let got: Vec<Value> = tids
        .iter()
        .map(|t| json!([thr::kind_of(t), thr::group_of(t), thr::is_thr(t)]))
        .collect();
    assert_eq!(json!(got), g["thr_kinds"]);
    let names = [
        json!("  a\tb\nc  "),
        json!("\u{1b}[0mx\u{202e}\u{200d}y"),
        json!(""),
        json!(" \u{2028} "),
        json!("x".repeat(81)),
        json!(5),
    ];
    let tmp = tempfile::tempdir()?;
    let got: Vec<Value> = names
        .iter()
        .map(|n| verdict(thr::clean_name(n), tmp.path()))
        .collect();
    assert_eq!(json!(got), g["thr_names_clean"]);

    let env = TestEnv::at(g["ctr_thr"].as_u64().expect("ctr"));
    let td = tmp.path().join("thr");
    let c1 = thr::create(&td, "tm-a", &["THR-ghij".to_owned()], &env)?.to_value()?;
    assert_eq!(c1, g["thr_create"]);
    assert_eq!(
        rec_verdict(thr::create(&td, "bad name", &[], &env), tmp.path()),
        g["thr_create_bad"]
    );
    let tid = c1["thread"].as_str().expect("tid").to_owned();
    let msgs = store::messages(&td);
    let recs = store::read_jsonl(&msgs, 0)?.0;
    let renames = vec![
        rec_verdict(
            thr::rename(&td, &tid, &json!("  New  name "), &recs, "owner", &env),
            tmp.path(),
        ),
        rec_verdict(
            thr::rename(&td, "T99", &json!("x"), &recs, "Owner", &env),
            tmp.path(),
        ),
        rec_verdict(
            thr::rename(&td, &tid, &json!(""), &recs, "Owner", &env),
            tmp.path(),
        ),
    ];
    assert_eq!(json!(renames), g["thr_rename"]);
    let mut recs = store::read_jsonl(&msgs, 0)?.0;
    assert_eq!(json!(recs), g["thr_records"]);
    recs.extend([
        json!({"kind": "open", "thread": "THR-zzzz", "free": true}),
        json!({"kind": "name", "thread": "THR-zzzz", "name": 5}),
        json!({"kind": "open", "thread": "THR-yyyy"}),
    ]);
    let folded: serde_json::Map<String, Value> = thr::names(&recs)
        .into_iter()
        .map(|(k, v)| (k, json!(v)))
        .collect();
    assert_eq!(Value::Object(folded), g["thr_names"]);
    assert_eq!(json!(thr::default_name(env.now())), g["thr_default_name"]);
    assert_eq!(json!(fs::read_to_string(&msgs)?), g["thr_text"]);
    Ok(())
}

// Write failure paths (#12280 fix round): temp dirs only, synthetic records.

/// A one-key record `{"n": n}`, with `pad` when given.
fn rec(n: u64, pad: Option<&str>) -> Rec {
    let mut r = Rec(vec![("n", RecVal::V(json!(n)))]);
    if let Some(p) = pad {
        r.0.push(("pad", RecVal::V(json!(p))));
    }
    r
}

fn ns(recs: &[Value]) -> Vec<u64> {
    recs.iter().filter_map(|r| r["n"].as_u64()).collect()
}

/// Sets `p`'s mode; true when a write there is now refused. Root ignores
/// permission bits, so a caller skips its read-only assertion on false.
fn deny_writes(p: &Path, mode: u32) -> std::io::Result<bool> {
    fs::set_permissions(p, fs::Permissions::from_mode(mode))?;
    if p.is_dir() {
        let probe = p.join(".probe");
        match fs::write(&probe, b"") {
            Ok(()) => fs::remove_file(&probe).map(|()| false),
            Err(_) => Ok(true),
        }
    } else {
        Ok(fs::OpenOptions::new().append(true).open(p).is_err())
    }
}

fn is_io<T: std::fmt::Debug>(r: Result<T, ChatError>, what: &str) {
    match r {
        Err(ChatError::Io(_)) => {}
        other => panic!("{what}: want ChatError::Io, got {other:?}"),
    }
}

#[test]
fn chat_append_repairs_torn_tail() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let p = store::messages(tmp.path());
    fs::write(&p, "{\"n\": 0}\n{\"n\": 1}\n{\"n\": 7, \"te")?;
    store::append(&p, &rec(2, None))?;
    let (recs, end) = store::read_jsonl(&p, 0)?;
    assert_eq!(
        ns(&recs),
        vec![0, 1, 2],
        "an acknowledged append survives a torn tail"
    );
    assert_eq!(end, fs::metadata(&p)?.len());
    Ok(())
}

#[test]
fn chat_append_after_interrupted_write_keeps_records() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let p = store::messages(tmp.path());
    store::append(&p, &rec(0, None))?;
    let (first, off) = store::read_jsonl(&p, 0)?;
    assert_eq!(ns(&first), vec![0]);
    // A write cut off mid-record, as ENOSPC or a crash leaves it.
    fs::OpenOptions::new()
        .append(true)
        .open(&p)?
        .write_all(b"{\"n\": 9, \"pad")?;
    assert_eq!(store::read_jsonl(&p, off)?, (Vec::new(), off));
    store::append(&p, &rec(1, None))?;
    store::append(&p, &rec(2, None))?;
    let (rest, _) = store::read_jsonl(&p, off)?;
    assert_eq!(
        ns(&rest),
        vec![1, 2],
        "the tail reader gets every new record"
    );
    assert_eq!(ns(&store::read_jsonl(&p, 0)?.0), vec![0, 1, 2]);
    Ok(())
}

#[test]
fn chat_append_refuses_unwritable_paths() -> TestResult {
    let tmp = tempfile::tempdir()?;
    // The chat dir cannot be made: its parent is a regular file.
    let plain = tmp.path().join("plain");
    fs::write(&plain, "x")?;
    is_io(
        store::append(&store::messages(&plain.join("chat")), &rec(0, None)),
        "parent is a file",
    );
    assert_eq!(fs::read_to_string(&plain)?, "x");
    // A read-only chat dir: the log cannot be created, and none is left.
    let ro = tmp.path().join("ro");
    fs::create_dir(&ro)?;
    if deny_writes(&ro, 0o500)? {
        is_io(
            store::append(&store::messages(&ro), &rec(0, None)),
            "read-only dir",
        );
        assert_eq!(fs::read_dir(&ro)?.count(), 0, "no partial log is left");
    }
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o700))?;
    // A read-only log: the earlier records stay byte for byte.
    let p = store::messages(&tmp.path().join("chat"));
    store::append(&p, &rec(0, None))?;
    let before = fs::read(&p)?;
    if deny_writes(&p, 0o400)? {
        is_io(store::append(&p, &rec(1, None)), "read-only log");
        assert_eq!(fs::read(&p)?, before);
    }
    Ok(())
}

#[test]
fn chat_append_concurrent_lines_stay_whole() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let p = store::messages(tmp.path());
    let (threads, each) = (4u64, 10u64);
    let pad = "x".repeat(16 * 1024);
    std::thread::scope(|s| {
        for t in 0..threads {
            let (p, pad) = (&p, pad.as_str());
            s.spawn(move || {
                for i in 0..each {
                    store::append(p, &rec(t * 100 + i, Some(pad))).expect("append");
                }
            });
        }
    });
    let (recs, end) = store::read_jsonl(&p, 0)?;
    assert_eq!(end, fs::metadata(&p)?.len(), "no torn tail");
    assert_eq!(recs.len() as u64, threads * each, "every line is whole");
    assert!(recs.iter().all(|r| r["pad"] == json!(pad)));
    for t in 0..threads {
        let mine: Vec<u64> = ns(&recs).into_iter().filter(|n| n / 100 == t).collect();
        let want: Vec<u64> = (0..each).map(|i| t * 100 + i).collect();
        assert_eq!(mine, want, "thread {t} keeps its order");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn chat_append_write_error_is_err() {
    // `/dev/full` fails every write with ENOSPC (Linux only).
    is_io(
        store::append(Path::new("/dev/full"), &rec(0, None)),
        "ENOSPC",
    );
}

/// A random source that always fails.
struct NoEntropy;

impl ChatEnv for NoEntropy {
    fn now(&self) -> DateTime<Utc> {
        TestEnv::at(0).now()
    }
    fn fill(&self, _: &mut [u8]) -> std::io::Result<()> {
        Err(std::io::Error::other("no entropy"))
    }
}

#[test]
fn chat_token_regenerates_empty_file() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let p = tmp.path().join("token");
    for stale in ["", "\n", "short\n"] {
        fs::write(&p, stale)?;
        let got = store::ensure_token(tmp.path(), &TestEnv::at(0));
        assert!(
            !matches!(&got, Ok(t) if t.is_empty()),
            "a stale token file {stale:?} must never read as Ok(\"\")"
        );
        let tok = got?;
        assert_eq!(tok.len(), 43, "a regenerated token, not {tok:?}");
        assert_eq!(fs::read_to_string(&p)?, format!("{tok}\n"));
        assert_eq!(fs::metadata(&p)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(store::ensure_token(tmp.path(), &NoEntropy)?, tok);
    }
    assert_eq!(fs::read_dir(tmp.path())?.count(), 1, "no temp file is left");
    Ok(())
}

#[test]
fn chat_token_fill_failure_leaves_no_file() -> TestResult {
    let tmp = tempfile::tempdir()?;
    is_io(store::ensure_token(tmp.path(), &NoEntropy), "fill fails");
    assert_eq!(
        fs::read_dir(tmp.path())?.count(),
        0,
        "no empty token is left"
    );
    let tok = store::ensure_token(tmp.path(), &TestEnv::at(0))?;
    assert_eq!(tok.len(), 43);
    // A read-only chat dir: the token cannot be written, and none is left.
    let ro = tmp.path().join("ro");
    fs::create_dir(&ro)?;
    if deny_writes(&ro, 0o500)? {
        is_io(store::ensure_token(&ro, &TestEnv::at(0)), "read-only dir");
        assert_eq!(fs::read_dir(&ro)?.count(), 0);
    }
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn parts_left(d: &Path) -> usize {
    fs::read_dir(blobs::root(d).join("tmp")).map_or(0, Iterator::count)
}

/// Yields `data`, then unlinks every `.part` once the last byte is read, so
/// the hard link that follows fails.
struct VanishingPart {
    data: Cursor<Vec<u8>>,
    tmp: PathBuf,
}

impl Read for VanishingPart {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.data.read(buf)?;
        if self.data.position() == self.data.get_ref().len() as u64 {
            for e in fs::read_dir(&self.tmp)? {
                fs::remove_file(e?.path())?;
            }
        }
        Ok(n)
    }
}

#[test]
fn chat_blob_save_failure_arms_clean_up() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let (d, env) = (tmp.path(), TestEnv::at(0));
    let save = |name: &str, data: &[u8], len: i64| {
        blobs::save(d, name, &mut Cursor::new(data.to_vec()), len, &env)
    };
    let err = save("s.txt", b"abc", 5).expect_err("cut short");
    assert!(matches!(&err, ChatError::Invalid(m) if m == "upload cut short"));
    assert_eq!(parts_left(d), 0, "no .part after a cut-short save");
    // A directory where the blob should go.
    let ok = save("a.txt", b"slot", 4)?;
    fs::remove_file(&ok.path)?;
    fs::create_dir(&ok.path)?;
    let err = save("a.txt", b"slot", 4).expect_err("non-file slot");
    assert!(matches!(&err, ChatError::Invalid(m) if m == "blob slot holds a non-file"));
    assert_eq!(parts_left(d), 0, "no .part after a non-file slot");
    // The link fails: its source is gone.
    let mut rfile = VanishingPart {
        data: Cursor::new(b"link".to_vec()),
        tmp: blobs::root(d).join("tmp"),
    };
    is_io(blobs::save(d, "l.txt", &mut rfile, 4, &env), "link error");
    assert_eq!(parts_left(d), 0, "no .part after a link error");
    // The store is full: a sparse file as big as the whole store.
    let fill = blobs::root(d).join("sha256").join("ff");
    fs::create_dir_all(&fill)?;
    fs::File::create(fill.join("fill"))?.set_len(blobs::MAX_DIR)?;
    let err = save("f.txt", b"full", 4).expect_err("store full");
    assert!(matches!(&err, ChatError::TooLarge(m) if m == "the chat blob store is full"));
    assert_eq!(parts_left(d), 0, "no .part after a full store");
    Ok(())
}

#[test]
fn chat_blob_save_refuses_symlinked_store() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let (real, d) = (tmp.path().join("real"), tmp.path().join("chat"));
    fs::create_dir(&real)?;
    fs::create_dir(&d)?;
    std::os::unix::fs::symlink(&real, blobs::root(&d))?;
    let err = blobs::save(
        &d,
        "a.txt",
        &mut Cursor::new(b"ab".to_vec()),
        2,
        &TestEnv::at(0),
    )
    .expect_err("symlinked store");
    assert!(matches!(&err, ChatError::Invalid(m) if m == "blob store path is not a directory"));
    assert_eq!(
        fs::read_dir(&real)?.count(),
        0,
        "nothing lands behind the link"
    );
    Ok(())
}

#[test]
fn chat_save_upload_fails_on_unwritable_dir() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let env = TestEnv::at(0);
    let png = "iVBORw0KGgo=";
    // `uploads` is a regular file: the directory cannot be made.
    let a = tmp.path().join("a");
    fs::create_dir(&a)?;
    fs::write(a.join("uploads"), "x")?;
    is_io(
        store::save_upload(&a, "p.png", png, &env),
        "uploads is a file",
    );
    // A read-only `uploads/`: no image, and the post records nothing.
    let b = tmp.path().join("b");
    let up = b.join("uploads");
    fs::create_dir_all(&up)?;
    if deny_writes(&up, 0o500)? {
        is_io(
            store::save_upload(&b, "p.png", png, &env),
            "read-only uploads",
        );
        let mut p = post("T99", "hi", None);
        p.image = Some(Image {
            name: "p.png",
            data: png,
        });
        is_io(store::post_chat(&b, p, &env), "post with an image");
        assert_eq!(fs::read_dir(&up)?.count(), 0, "no image is left");
        assert!(!store::messages(&b).exists(), "no record is written");
    }
    fs::set_permissions(&up, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[test]
fn chat_writers_fail_when_the_log_cannot_be_written() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let (d, env) = (tmp.path(), TestEnv::at(0));
    let tid = thr::create(d, "tm-a", &[], &env)?.to_value()?["thread"]
        .as_str()
        .expect("tid")
        .to_owned();
    let recs = store::read_jsonl(&store::messages(d), 0)?.0;
    // The log becomes a directory: every append fails.
    fs::remove_file(store::messages(d))?;
    fs::create_dir(store::messages(d))?;
    is_io(thr::create(d, "tm-a", &[], &env), "thr::create");
    is_io(
        thr::rename(d, &tid, &json!("x"), &recs, "owner", &env),
        "thr::rename",
    );
    is_io(
        store::post_chat(d, post("T99", "hi", None), &env),
        "post_chat",
    );
    is_io(store::open_thread(d, "T98", None, &env), "open_thread");
    is_io(
        store::set_target(d, "T99", Some("tm-a"), &env),
        "set_target",
    );
    is_io(
        store::post_model(d, "T99", "opus", Some("tm-a"), &["opus"], "owner", &env),
        "post_model",
    );
    assert_eq!(fs::read_dir(store::messages(d))?.count(), 0);
    Ok(())
}

// #12280: a sync failure on the blob `.part` cannot be forced on a regular
// file, so this pins the published result: a multi-chunk save leaves the
// whole file under its hash name, `read` serves it, and no `.part` is left.
#[test]
fn chat_blob_save_publishes_whole_synced_file() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let d = tmp.path();
    let data: Vec<u8> = (0..(2 << 16) + 7).map(|i| (i % 251) as u8).collect();
    let len = i64::try_from(data.len())?;
    let f = blobs::save(
        d,
        "big.bin",
        &mut Cursor::new(data.clone()),
        len,
        &TestEnv::at(0),
    )?;
    assert_eq!(Some(PathBuf::from(&f.path)), blobs::blob_path(d, &f.blob));
    assert_eq!(fs::read(&f.path)?, data, "the whole upload is published");
    let served = blobs::read(d, &json!({"blob": f.blob, "name": "big.bin"}));
    assert_eq!(served.map(|s| s.data), Some(data), "read serves it");
    assert_eq!(parts_left(d), 0, "no .part is left");
    Ok(())
}

// #12280: the upload path is a link to `/dev/null`, where the write succeeds
// and `sync_all` fails (EINVAL on Linux, ENODEV from F_FULLFSYNC on macOS):
// the save must return Err and leave nothing under the upload name.
#[test]
fn chat_save_upload_sync_error_is_err() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let png = "iVBORw0KGgo=";
    let probe = tmp.path().join("probe");
    let name = store::save_upload(&probe, "p.png", png, &TestEnv::at(0))?;
    let name = Path::new(&name)
        .file_name()
        .expect("upload name")
        .to_owned();
    let d = tmp.path().join("chat");
    let up = d.join("uploads");
    fs::create_dir_all(&up)?;
    std::os::unix::fs::symlink("/dev/null", up.join(&name))?;
    is_io(
        store::save_upload(&d, "p.png", png, &TestEnv::at(0)),
        "sync error",
    );
    assert_eq!(fs::read_dir(&up)?.count(), 0, "no upload is left");
    Ok(())
}
