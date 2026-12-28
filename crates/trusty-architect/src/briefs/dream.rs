//! The daily dream digest: the library half of `dream_catchup.py` (#12285).
//!
//! Why: the owner model lapses when nothing prompts the daily dreaming pass;
//! this is its deterministic first half (the research agent is the second).
//! What: [`last_logged`] is the newest `YYYY-MM-DDTHH:MxZ` head in the dream
//! log (`x` reads 0); [`owner_prompts`] reads the owner's human-origin string
//! turns newer than `since` from every `*.jsonl` transcript (no meta,
//! sidechain, `<`, `[poll `, resume or caveat turns, and no secondary user's
//! message, #13879), cut to 300 characters,
//! a credential-like prompt dropped whole and counted; [`answered_items`]
//! classifies answered dashboard items (live and pruned, one per
//! `(id, answered_at)`) as took-rec, other option or free text;
//! [`render`] is the digest; [`due`] is the poller's once-a-local-day clock.
//! The owner's name is the caller's input (`Config::owner_name`, #12277).
//! A transcript or `pruned.jsonl` that exists but cannot be read is a
//! [`ReadError`], as the script's `open` raises (#12285).
//! Known gap: a naive timestamp reads as UTC where the script uses the host
//! zone; prompts with equal timestamps in two files keep file-name order; a
//! dream-log head with non-ASCII digits is skipped where the script raises.
//! Test: `dream_digest_matches_python_goldens` (tests/briefs_parity.rs),
//! `dream_cli_fails_closed_on_unreadable_transcript` (tests/dream_fail_closed.rs).

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::cred::looks_like_credential;
use crate::classify::alerts::iso;
use crate::poller::steps::usage::{UtcTime, Zone};
use crate::pystr::{collapse_space, splitlines, strip};
use crate::secondary::sender::{Guarded, marked};
use crate::transcript::{parse_chunk, parse_ts};

/// `DREAM_TIME`: the local hour and minute of the daily alert.
pub const DREAM_TIME: (i64, i64) = (6, 30);
const SKIP_PREFIXES: [&str; 4] = [
    "<",
    "[poll ",
    "Resume from the Architect handoff",
    "Caveat:",
];

/// Why: an unreadable dream input must stop the run, so the dream log does not advance past unread turns (#12285).
/// What: the path and the I/O error; `Display` is the traceback's last line the script prints.
/// Test: `dream_cli_fails_closed_on_unreadable_transcript`, `dream_cli_fails_closed_on_unreadable_pruned_log`.
#[derive(Debug, thiserror::Error)]
#[error("{}", traceback_line(.source, .path))]
pub struct ReadError {
    /// The file that could not be read.
    pub path: PathBuf,
    /// The read's error.
    pub source: std::io::Error,
}

fn traceback_line(e: &std::io::Error, path: &Path) -> String {
    crate::writers::os_error(e, &path.to_string_lossy())
}

fn read(path: &Path) -> Result<Vec<u8>, ReadError> {
    std::fs::read(path).map_err(|source| ReadError {
        path: path.to_path_buf(),
        source,
    })
}

/// One answered decision.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    /// The item id; a pruned row without one is `None` (prints `None`).
    pub id: Option<String>,
    /// `answered_at`, epoch seconds.
    pub at: f64,
    /// `rec`, `other` or `free`.
    pub kind: &'static str,
    /// The answer text.
    pub answer: String,
    /// The item title.
    pub title: String,
    /// The recommended option's label.
    pub rec: Option<String>,
}

fn ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Why: the digest starts where the last dreaming pass stopped.
/// What: the newest line head `YYYY-MM-DDTHH:M[0-9x]Z` as epoch seconds; `None` when the log is absent or has none.
/// Test: the `last-logged` golden, `last_logged_never_panics_on_multibyte_heads`.
pub fn last_logged(log: &Path) -> Option<f64> {
    let text = String::from_utf8_lossy(&std::fs::read(log).ok()?).into_owned();
    let mut best: Option<f64> = None;
    for line in splitlines(&text) {
        // #12285: only an ASCII head is sliced, so a multibyte character cannot split a slice.
        let Some(head) = line.get(..17).filter(|h| h.is_ascii()) else {
            continue;
        };
        let b = head.as_bytes();
        if b[10] != b'T' || b[13] != b':' || b[16] != b'Z' {
            continue;
        }
        let (date, hh, m1, m2) = (&head[..10], &head[11..13], &head[14..15], &head[15..16]);
        let date_ok = ascii_digits(&date[..4])
            && &date[4..5] == "-"
            && ascii_digits(&date[5..7])
            && &date[7..8] == "-"
            && ascii_digits(&date[8..10]);
        if !date_ok || !ascii_digits(hh) || !ascii_digits(m1) || !(m2 == "x" || ascii_digits(m2)) {
            continue;
        }
        let m2 = if m2 == "x" { "0" } else { m2 };
        if let Some(ts) = parse_ts(&format!("{date}T{hh}:{m1}{m2}:00+00:00")) {
            best = Some(best.map_or(ts, |b| b.max(ts)));
        }
    }
    best
}

/// `scrub(text)`: `None` for a credential-like prompt, else the first 300 characters (`...` when cut).
pub fn scrub(text: &str, limit: usize) -> Option<String> {
    if looks_like_credential(text) {
        return None;
    }
    if text.chars().count() <= limit {
        return Some(text.to_owned());
    }
    Some(format!(
        "{}...",
        text.chars().take(limit).collect::<String>()
    ))
}

fn human_prompt(v: &Map<String, Value>) -> Option<&str> {
    let truthy = |k: &str| v.get(k).is_some_and(crate::self_ctx::truthy);
    let origin_human = v
        .get("origin")
        .and_then(Value::as_object)
        .and_then(|o| o.get("kind"))
        .and_then(Value::as_str)
        == Some("human");
    let content = v
        .get("message")
        .and_then(Value::as_object)
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str);
    let ok = v.get("type").and_then(Value::as_str) == Some("user")
        && !truthy("isMeta")
        && !truthy("isSidechain")
        && origin_human;
    content.filter(|_| ok)
}

/// Why: `bob_prompts(transcripts, since)`; the owner's own words feed the owner model.
/// What: as the module doc says; `(epoch, shown text)` oldest first, and the dropped count.
/// A missing or unlistable directory is no transcripts, as `glob` returns `[]`; a listed
/// file that cannot be read is a [`ReadError`].
/// Test: the `prompts` golden, `dream_cli_fails_closed_on_unreadable_transcript`,
/// `a_secondary_users_message_is_not_in_the_dream_brief`.
pub fn owner_prompts(
    dir: &Path,
    since: Option<f64>,
) -> Result<(Vec<(f64, String)>, usize), ReadError> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .map(|r| r.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default();
    files.retain(|p| {
        p.extension().is_some_and(|e| e == "jsonl")
            && !p
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'))
    });
    files.sort();
    let (mut out, mut dropped) = (Vec::new(), 0);
    for path in files {
        // #12285: fail closed, as the script's `open` raises.
        let mut data = read(&path)?;
        if !data.ends_with(b"\n") {
            data.push(b'\n');
        }
        // #13879: the guard names the sender in the hook's context, not in the prompt.
        let guarded = Guarded::scan(&data);
        for rec in parse_chunk(&data, 0, false).records {
            let start = usize::try_from(rec.offset).unwrap_or(usize::MAX);
            let line = data
                .get(start..)
                .and_then(|r| r.split(|b| *b == b'\n').next())
                .unwrap_or(&[]);
            let raw = String::from_utf8_lossy(line);
            if !raw.contains("\"type\":\"user\"") && !raw.contains("\"type\": \"user\"") {
                continue;
            }
            let Some(content) = human_prompt(&rec.value) else {
                continue;
            };
            let text = strip(content);
            if marked(text) || guarded.has(&rec.value) {
                continue;
            }
            if text.is_empty() || SKIP_PREFIXES.iter().any(|p| text.starts_with(p)) {
                continue;
            }
            let Some(ts) = rec
                .value
                .get("timestamp")
                .map(py_text)
                .and_then(|t| parse_ts(&t))
            else {
                continue;
            };
            if since.is_some_and(|s| ts <= s) {
                continue;
            }
            match scrub(text, 300) {
                Some(shown) => out.push((ts, shown)),
                None => dropped += 1,
            }
        }
    }
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok((out, dropped))
}

/// `str(v)` for the JSON scalars a document holds.
fn py_text(v: &Value) -> String {
    crate::pyval::py_str(&super::to_py(v))
}

fn label(o: &Map<String, Value>) -> String {
    o.get("label")
        .and_then(Value::as_str)
        .map(strip)
        .unwrap_or_default()
        .to_owned()
}

/// `classify(data)`: `(rec | other | free, answer)`, `None` with no answer.
pub fn classify(data: &Map<String, Value>) -> Option<(&'static str, String)> {
    let answer = strip(data.get("answer").and_then(Value::as_str).unwrap_or("")).to_owned();
    if answer.is_empty() {
        return None;
    }
    let opts = data
        .get("options")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    for o in opts.iter().filter_map(Value::as_object) {
        if label(o) == answer {
            let rec = o.get("recommended").is_some_and(crate::self_ctx::truthy);
            return Some((if rec { "rec" } else { "other" }, answer));
        }
    }
    Some(("free", answer))
}

/// `pruned.jsonl` beside the store: `<parent of root>/owner-queue-archive/pruned.jsonl`.
pub fn pruned_path(root: &Path) -> std::path::PathBuf {
    let abs = crate::tasks::store_read::abspath(&root.to_string_lossy());
    Path::new(&abs)
        .parent()
        .unwrap_or(Path::new("/"))
        .join("owner-queue-archive")
        .join("pruned.jsonl")
}

/// Why: `answered_items(root, since)`; uptake of the recommended option is the owner-model signal.
/// What: `live` (the store's items) then the pruned items, as the module doc says, sorted by `answered_at`.
/// `pruned` is read when `os.path.exists` would say it exists; a failed read is a [`ReadError`].
/// Test: the `answers` golden, `dream_cli_fails_closed_on_unreadable_pruned_log`.
pub fn answered_items(
    live: &[(String, Map<String, Value>)],
    pruned: &Path,
    since: Option<f64>,
) -> Result<Vec<Answer>, ReadError> {
    let mut docs: Vec<(Option<String>, Map<String, Value>)> = live
        .iter()
        .map(|(i, d)| (Some(i.clone()), d.clone()))
        .collect();
    // #12285: fail closed on a pruned log that exists but cannot be read.
    if std::fs::metadata(pruned).is_ok() {
        let text = read(pruned)?;
        for line in String::from_utf8_lossy(&text).split('\n') {
            let Ok(Value::Object(r)) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if r.get("collection").and_then(Value::as_str) == Some("items")
                && let Some(Value::Object(d)) = r.get("data")
            {
                docs.push((r.get("id").filter(|i| !i.is_null()).map(py_text), d.clone()));
            }
        }
    }
    let (mut seen, mut out) = (Vec::<(Option<String>, String)>::new(), Vec::new());
    for (id, data) in docs {
        let stamp = data
            .get("answered_at")
            .map_or_else(|| "None".to_owned(), py_text);
        let Some(at) = parse_ts(&stamp) else { continue };
        let key = (id.clone(), stamp);
        if since.is_some_and(|s| at <= s) || seen.contains(&key) {
            continue;
        }
        let Some((kind, answer)) = classify(&data) else {
            continue;
        };
        seen.push(key);
        let opts = data
            .get("options")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let rec = opts
            .iter()
            .filter_map(Value::as_object)
            .find(|o| o.get("recommended").is_some_and(crate::self_ctx::truthy))
            .and_then(|o| o.get("label").filter(|l| !l.is_null()).map(py_text));
        let title = data.get("title").map_or_else(String::new, py_text);
        out.push(Answer {
            id,
            at,
            kind,
            answer,
            title,
            rec,
        });
    }
    out.sort_by(|a, b| a.at.total_cmp(&b.at));
    Ok(out)
}

/// Why: `due(state, now, root)`; the 06:30 local dream alert fires once a local day, no late limit.
/// What: `(date, "06:30", zone key)` and `state["dream"]["last"] = date`, else `None`.
/// Test: the `due` golden.
pub fn due(state: &mut Map<String, Value>, now: f64, tz: Zone) -> Option<(String, String, String)> {
    let local = tz.wall(UtcTime::from_unix(now).ok()?).ok()?;
    if (local.hour, local.minute) < DREAM_TIME {
        return None;
    }
    let date = format!("{:04}-{:02}-{:02}", local.year, local.month, local.day);
    let mark = state
        .entry("dream")
        .or_insert_with(|| Value::Object(Map::new()));
    if !mark.is_object() {
        *mark = Value::Object(Map::new());
    }
    if mark.get("last").and_then(Value::as_str) == Some(date.as_str()) {
        return None;
    }
    if let Some(m) = mark.as_object_mut() {
        m.insert("last".to_owned(), Value::String(date.clone()));
    }
    Some((
        date,
        format!("{:02}:{:02}", DREAM_TIME.0, DREAM_TIME.1),
        tz.name().to_owned(),
    ))
}

/// `f"{100 * a / b:.0f}%"`, `n/a` when `b` is 0.
fn pct(a: usize, b: usize) -> String {
    if b == 0 {
        "n/a".to_owned()
    } else {
        format!("{:.0}%", 100.0 * a as f64 / b as f64)
    }
}

fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Why: `render(day, since, prompts, dropped, answers)`; the one digest file the research agent reads.
/// What: the Markdown digest; `owner` names the owner in the prompts heading.
/// Test: the `render` goldens.
pub fn render(
    day: &str,
    since: Option<f64>,
    prompts: &[(f64, String)],
    dropped: usize,
    answers: &[Answer],
    owner: &str,
) -> String {
    let count = |k: &str| answers.iter().filter(|a| a.kind == k).count();
    let (rec, other, free) = (count("rec"), count("other"), count("free"));
    let n = answers.len();
    let since_text = since.map_or_else(
        || "the beginning".to_owned(),
        |s| format!("{}Z", &iso(s)[..16]),
    );
    let mut lines = vec![
        format!("# Dream digest {day}"),
        String::new(),
        format!("Since: {since_text} (default: last owner/dream-log.md entry)."),
        String::new(),
        format!("## {owner} prompts"),
        String::new(),
        format!(
            "Count: {} (credential-like prompts dropped: {dropped}).",
            prompts.len()
        ),
        String::new(),
    ];
    lines.extend(
        prompts
            .iter()
            .map(|(ts, t)| format!("- {}Z {}", &iso(*ts)[5..16], collapse_space(t))),
    );
    lines.extend([
        String::new(),
        "## Answered decisions".to_owned(),
        String::new(),
        format!("Count: {n}. took-rec {rec}, other option {other}, free-text {free}."),
        format!(
            "Uptake (took-rec / all answers): {}. Of option picks only: {}.",
            pct(rec, n),
            pct(rec, rec + other)
        ),
        String::new(),
        "## Overrides (other option or free text)".to_owned(),
        String::new(),
    ]);
    for a in answers.iter().filter(|a| a.kind != "rec") {
        let rec_text = a.rec.as_deref().filter(|r| !r.is_empty()).unwrap_or("none");
        lines.push(format!(
            "- {} [{}] {} -> {} (rec: {})",
            a.id.as_deref().unwrap_or("None"),
            a.kind,
            cut(&collapse_space(&a.title), 120),
            cut(&collapse_space(&a.answer), 200),
            cut(rec_text, 100)
        ));
    }
    format!("{}\n", lines.join("\n"))
}
