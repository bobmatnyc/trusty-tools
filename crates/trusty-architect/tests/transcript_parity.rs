//! #12277: the shared transcript reader against the Python readers' goldens.
//!
//! `tests/fixtures/transcript/goldens.json` is what chat_activity.py,
//! chat_turns.py, task_tokens.py and token_watch.py make of the synthetic
//! fixtures beside it; the README there holds the generator command.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use trusty_architect::transcript::{Record, Tail, parse_chunk, read_file};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/transcript")
}

fn goldens() -> Value {
    let text = std::fs::read_to_string(dir().join("goldens.json")).expect("goldens.json");
    serde_json::from_str(&text).expect("goldens.json is JSON")
}

fn offsets(records: &[Record]) -> Value {
    json!(records.iter().map(|r| r.offset).collect::<Vec<_>>())
}

fn opt(s: Option<&str>) -> Value {
    s.map_or(Value::Null, |s| json!(s))
}

/// The golden row's fields, computed by the Rust reader.
fn row(r: &Record) -> Value {
    let tools: Vec<_> = r
        .tool_uses()
        .iter()
        .map(|t| json!([t.id, t.name]))
        .collect();
    json!({
        "off": r.offset,
        "type": opt(r.kind()),
        "sidechain": r.is_sidechain(),
        "meta": r.is_meta(),
        "timestamp": r.timestamp(),
        "secs": r.epoch(),
        "epoch": r.epoch().map(|s| s.trunc() as i64),
        "text": r.text(),
        "tool_result": r.has_tool_result(),
        "tool_result_ids": r.tool_result_ids(),
        "message_id": opt(r.message_id()),
        "usage": r.usage().map(|u| json!([u.input, u.output, u.cache_5m, u.cache_1h, u.cache_read])),
        "model": opt(r.model()),
        "role": opt(r.role()),
        "stop_reason": opt(r.stop_reason()),
        "uuid": opt(r.uuid()),
        "subtype": opt(r.subtype()),
        // chat_activity.py skips a sidechain record before it looks for tools.
        "tools": if r.is_sidechain() || tools.is_empty() { Value::Null } else { json!(tools) },
        // chat_turns.py skips a sidechain record before it counts a prompt.
        "prompt": r.is_prompt() && !r.is_sidechain(),
    })
}

#[test]
fn transcript_records_match_python_goldens() {
    let g = goldens();
    let fixtures = g["fixtures"].as_object().expect("fixtures");
    assert_eq!(fixtures.len(), 3);
    for (name, want) in fixtures {
        let chunk = read_file(&dir().join(name)).expect("fixture reads");
        assert_eq!(json!(chunk.consumed), want["consumed"], "{name}: consumed");
        assert_eq!(json!(chunk.lines), want["lines"], "{name}: lines");
        assert_eq!(json!(chunk.bad), want["bad"], "{name}: bad");
        let rows = want["records"].as_array().expect("records");
        assert_eq!(chunk.records.len(), rows.len(), "{name}: record count");
        for (r, w) in chunk.records.iter().zip(rows) {
            assert_eq!(&row(r), w, "{name}: record at {}", r.offset);
        }
    }
}

#[test]
fn transcript_tail_matches_python_goldens() {
    let g = goldens();
    let basic = dir().join("basic.jsonl");
    for (k, want) in g["tail"]["cut"].as_object().expect("cut") {
        let mut t = Tail::new(&basic, k.parse().expect("cut size"));
        let (restarted, chunk) = t.refresh().expect("reads").expect("changed");
        assert!(restarted);
        assert_eq!(offsets(&chunk.records), want["offsets"], "cut {k}");
        assert_eq!(json!(t.offset()), want["offset"], "cut {k}");
        assert!(
            t.refresh().expect("reads").is_none(),
            "unchanged file rereads"
        );
    }

    let a = &g["tail"]["append"];
    let data = std::fs::read(&basic).expect("basic");
    let half = usize::try_from(a["half"].as_u64().expect("half")).expect("fits");
    let replaced = usize::try_from(a["replaced"].as_u64().expect("replaced")).expect("fits");
    let tmp = tempfile::tempdir().expect("tempdir");
    let p = tmp.path().join("t.jsonl");
    std::fs::write(&p, &data[..half]).expect("write");
    let mut t = Tail::new(&p, u64::MAX);
    let mut seen = Vec::new();
    let step = |t: &mut Tail| {
        let (restarted, chunk) = t.refresh().expect("reads").expect("changed");
        (
            restarted,
            json!({"offsets": offsets(&chunk.records), "offset": t.offset()}),
        )
    };
    seen.push(step(&mut t));
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&p)
        .expect("open");
    std::io::Write::write_all(&mut f, &data[half..]).expect("append");
    drop(f);
    seen.push(step(&mut t));
    let new = tmp.path().join("new.jsonl");
    std::fs::write(&new, &data[..replaced]).expect("write");
    std::fs::rename(&new, &p).expect("replace");
    seen.push(step(&mut t));
    let restarts: Vec<bool> = seen.iter().map(|s| s.0).collect();
    assert_eq!(restarts, [true, false, true]);
    let steps: Vec<Value> = seen.into_iter().map(|s| s.1).collect();
    assert_eq!(json!(steps), a["steps"]);
}

#[test]
fn transcript_chunk_drops_a_cut_first_line_once() {
    let data = b"{\"a\":1}\n{\"b\":2}\n{\"c\"";
    let whole = parse_chunk(data, 10, false);
    assert_eq!(whole.consumed, 16);
    assert_eq!(
        whole.records.iter().map(|r| r.offset).collect::<Vec<_>>(),
        [10, 18]
    );
    let cut = parse_chunk(data, 10, true);
    assert_eq!(
        cut.records.iter().map(|r| r.offset).collect::<Vec<_>>(),
        [18]
    );
    assert_eq!(parse_chunk(b"{\"partial\"", 0, true).consumed, 0);
}
