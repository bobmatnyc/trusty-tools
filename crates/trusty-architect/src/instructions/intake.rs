//! `instructions_intake.py`: owner input newer than the newest instruction source, not yet filed (#12283).
//!
//! Why: the section once went stale for a day with twenty owner
//! instructions unfiled and nothing noticed; the pass hook now names the gap.
//! What: [`unfiled`] lists owner turns (the Architect's own transcripts, the
//! [`super::cite::owner_turn`] rules, queued commands included) and answered
//! dashboard D/Q rows newer than the watermark (the newest cited time), at
//! least `MIN_CHARS` long unless a short question, with no disposition.
//! [`dispose`] records a disposition by owner-ask class in
//! `<dir>/dispositions.jsonl`; a question can be neither thrown away nor
//! swept with `--through`. [`report`] is the `intake` verb, [`intake_line`]
//! the hook's one line (empty when clean).
//! Test: `instructions_steps_match_python_goldens` (`intake`, `dispose`, the hook line).

use super::cite::{WRAPPERS, normalize, owner_turn, parse_ref, parse_ts};
use super::{Ctx, InstructionsError, Options, R, append, dict, list, s, text};
use crate::dashboard::pyjsonl::join;
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::{is_space, is_word, lstrip, py_repr, starts_with_ci, strip};
use crate::pyval::get;
use crate::secondary::sender::Guarded;
use serde_json::Value;

const MIN_CHARS: usize = 40;
const MAX_LINES: usize = 12;
const FILE: &str = "dispositions.jsonl";
pub(crate) const RESUME: &str = "Resume from the Architect IL";
const QA_FILING: &str = "dashboard-db.py create --json FILE questions Q (title, asked, asked_at, answer, answered_at, status, session, updated)";

fn intake_error<T>(msg: impl Into<String>) -> R<T> {
    Err(InstructionsError::Refused(msg.into()))
}

fn refused<T>(msg: impl Into<String>) -> R<T> {
    Err(InstructionsError::IntakeRefused(msg.into()))
}

fn short_question(t: &str) -> bool {
    t.contains('?') && t.split(is_space).filter(|w| !w.is_empty()).count() >= 3
}

/// A pasted shell transcript (a `!` command and its output), never a question.
const SHELL_TURN: [&str; 2] = ["<bash-input>", "<bash-stdout>"];

/// `is_question(text)`: a `?`, or an interrogative first word; never a [`SHELL_TURN`].
fn is_question(t: &str) -> bool {
    // #14222: `!` output holding a `?` can be disposed, as in the script.
    if SHELL_TURN.iter().any(|w| lstrip(t).starts_with(w)) {
        return false;
    }
    let words = [
        "what", "why", "how", "is", "are", "did", "do", "does", "can", "should", "where", "when",
        "who",
    ];
    let c: Vec<char> = t.chars().skip_while(|c| !is_word(*c)).collect();
    t.contains('?')
        || words
            .iter()
            .any(|w| starts_with_ci(&c, w) && c.get(w.len()).is_none_or(|x| !is_word(*x)))
}

fn rows(ctx: &Ctx) -> Vec<PyValue> {
    let body = std::fs::read_to_string(join(&ctx.dir, FILE)).unwrap_or_default();
    body.lines()
        .filter(|l| !strip(l).is_empty())
        .filter_map(|l| loads(l).ok())
        .collect()
}

/// `watermark()`: the newest `cite.ts` over every instruction source, `""` if none.
fn watermark(ctx: &Ctx) -> R<String> {
    let mut best: Option<(i64, String)> = None;
    for d in ctx.docs("instructions")? {
        for x in list(&d.data, "sources") {
            let t = get(x, "cite").map(|c| text(c, "ts")).unwrap_or("");
            if let Some((p, _)) = parse_ts(t)
                && best.as_ref().is_none_or(|(b, _)| p > *b)
            {
                best = Some((p, t.to_owned()));
            }
        }
    }
    Ok(best.map(|(_, t)| t).unwrap_or_default())
}

fn after(ts: &str, mark: &str) -> bool {
    match (parse_ts(ts), parse_ts(mark)) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some((p, _)), Some((m, _))) => p > m,
    }
}

/// One unfiled owner input: ref, time, normalized text, and the uuids a disposition may cite.
type Turn = (String, String, String, Vec<String>);

/// One listed input: ref, time, normalized text.
type Input = (String, String, String);

fn turns(ctx: &Ctx, mark: &str) -> R<Vec<Turn>> {
    let folder = join(
        &ctx.paths.transcripts,
        &ctx.checkout.replace(['/', '.'], "-"),
    );
    if !super::sources::is_dir(&folder) {
        return intake_error(format!("transcript folder not found: {folder}"));
    }
    let m = parse_ts(mark).map(|(ms, _)| ms as f64 / 1000.0);
    let mut paths: Vec<_> = std::fs::read_dir(&folder)
        .map_err(|e| InstructionsError::Refused(format!("cannot read {folder}: {e}")))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .collect();
    paths.sort();
    let mut out = Vec::new();
    for path in paths {
        let cant = |e: std::io::Error| {
            InstructionsError::Refused(format!("cannot read {}: {e}", path.display()))
        };
        let mtime = std::fs::metadata(&path)
            .and_then(|md| md.modified())
            .map_err(cant)?;
        let secs = mtime
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        if m.is_some_and(|m| secs < m) {
            continue;
        }
        let sid = path
            .file_stem()
            .map(|x| x.to_string_lossy().into_owned())
            .unwrap_or_default();
        let bytes = std::fs::read(&path).map_err(cant)?;
        let guarded = Guarded::scan(&bytes); // #13875
        for raw in bytes.split_inclusive(|b| *b == b'\n') {
            let has = |n: &[u8]| raw.windows(n.len()).any(|w| w == n);
            if (!has(b"\"user\"") && !has(b"queued_command")) || has(b"\"tool_result\"") {
                continue;
            }
            let Ok(Value::Object(d)) = serde_json::from_slice::<Value>(raw) else {
                continue;
            };
            let attach = d.get("attachment").and_then(Value::as_object);
            let pick = |k: &str| {
                attach
                    .and_then(|a| a.get(k))
                    .and_then(Value::as_str)
                    .filter(|x| !x.is_empty())
            };
            let ts = d
                .get("timestamp")
                .and_then(Value::as_str)
                .filter(|x| !x.is_empty())
                .or(pick("timestamp"))
                .unwrap_or("");
            if !after(ts, mark) {
                continue;
            }
            let Ok((t, _)) = owner_turn(&d, &guarded) else {
                continue;
            };
            let machine = WRAPPERS
                .iter()
                .chain([&RESUME])
                .any(|w| lstrip(&t).starts_with(w));
            if machine || (normalize(&t).chars().count() < MIN_CHARS && !short_question(&t)) {
                continue;
            }
            let uuid = d
                .get("uuid")
                .and_then(Value::as_str)
                .filter(|x| !x.is_empty());
            let mut ids: Vec<String> = [uuid, pick("source_uuid")]
                .into_iter()
                .flatten()
                .map(str::to_owned)
                .collect();
            ids.sort();
            ids.dedup();
            let Some(first) = uuid.map(str::to_owned).or_else(|| ids.first().cloned()) else {
                continue;
            };
            out.push((
                format!("claude:{sid}#{first}"),
                ts.to_owned(),
                normalize(&t),
                ids,
            ));
        }
    }
    Ok(out)
}

fn answers(ctx: &Ctx, mark: &str) -> R<Vec<Input>> {
    let mut out = Vec::new();
    for coll in ["items", "questions"] {
        for d in ctx.docs(coll)? {
            let x = &d.data;
            let at = text(x, "answered_at");
            let ok = matches!(text(x, "status"), "answered" | "done")
                && matches!(get(x, "answer"), Some(PyValue::Str(a)) if normalize(a).chars().count() >= MIN_CHARS);
            if ok && after(at, mark) {
                out.push((
                    format!("dash:{}@{at}", d.id),
                    at.to_owned(),
                    normalize(text(x, "answer")),
                ));
            }
        }
    }
    Ok(out)
}

/// `unfiled()`: (watermark, [(ref, ts, text)]) newest first.
fn unfiled(ctx: &Ctx) -> R<(String, Vec<Input>)> {
    let mark = watermark(ctx)?;
    let rows = rows(ctx);
    let through = rows
        .iter()
        .map(|r| text(r, "through"))
        .filter_map(|t| parse_ts(t).map(|(p, _)| (p, t.to_owned())))
        .fold(None::<(i64, String)>, |best, x| {
            if best.as_ref().is_none_or(|b| x.0 > b.0) {
                Some(x)
            } else {
                best
            }
        })
        .map(|(_, t)| t)
        .unwrap_or_default();
    let refs: std::collections::BTreeSet<&str> = rows
        .iter()
        .map(|r| text(r, "ref"))
        .filter(|r| !r.is_empty())
        .collect();
    let swept = |ts: &str| !through.is_empty() && !after(ts, &through);
    let mut res = Vec::new();
    for (r, ts, t, ids) in turns(ctx, &mark)? {
        let session: String = r.chars().skip(7).take(36).collect();
        if ids
            .iter()
            .any(|i| refs.contains(format!("claude:{session}#{i}").as_str()))
            || swept(&ts)
        {
            continue;
        }
        res.push((r, ts, t));
    }
    for (r, ts, t) in answers(ctx, &mark)? {
        if refs.contains(r.as_str()) || swept(&ts) {
            continue;
        }
        res.push((r, ts, t));
    }
    res.sort_by_key(|x| std::cmp::Reverse(parse_ts(&x.1).map(|p| p.0)));
    Ok((mark, res))
}

/// `report()`: (text, exit code) for the `intake` verb.
pub(crate) fn report(ctx: &Ctx) -> R<(String, i32)> {
    let (mark, res) = unfiled(ctx)?;
    if res.is_empty() {
        let shown = if mark.is_empty() { "none" } else { &mark };
        return Ok((
            format!("instructions intake: clean (newest instruction source {shown})"),
            0,
        ));
    }
    let since = if mark.is_empty() { "the start" } else { &mark };
    let mut out = vec![
        format!("instructions intake: {} owner input(s) after {since} with no instruction record or disposition (file: instructions.py create; dismiss: instructions.py dispose REF... --as qa --q Qid | decision --d Did | task --t Tid | throwaway --note WHY; --through TS --note WHY only for non-question turns)", res.len()),
        "Test before filing: \"Can this be marked done?\" Yes = a task (datg.py add T / dashboard-db.py create items T), not an instruction. No = an instruction (a way to behave; needs applies_when and can_be_marked_done false). A message with both is split.".to_owned(),
    ];
    for (r, ts, t) in res.iter().take(MAX_LINES) {
        out.push(format!(
            "  {r} {ts} {}",
            t.chars().take(90).collect::<String>()
        ));
    }
    if res.len() > MAX_LINES {
        out.push(format!(
            "  ... {} more (older); run intake again after filing",
            res.len() - MAX_LINES
        ));
    }
    Ok((out.join("\n"), 1))
}

fn line(ctx: &Ctx) -> R<String> {
    let (mark, res) = unfiled(ctx)?;
    if res.is_empty() {
        return Ok(String::new());
    }
    let since = if mark.is_empty() { "start" } else { &mark };
    Ok(format!(
        "INSTRUCTIONS UNFILED: {} owner turn(s)/answer(s) since {since} -> run `python3 scripts/instructions.py intake`, then create records or dispose each (r-193 Instruction; can it be marked done? yes = task, no = instruction). Dispose by class: a question -> file the Q&A (`python3 scripts/dashboard-db.py create --json FILE questions Q`: title, asked, asked_at, answer, answered_at, status, session, updated) then `instructions.py dispose REF --as qa --q <Qid>`; also --as decision --d <Did>, --as task --t <T or ar-T id>, --as throwaway --note WHY. A question is never swept with --through",
        res.len()
    ))
}

/// Why: the pass hook names unfiled owner input on every tool call.
/// What: `instructions_intake.line(Ctx())`: the one hook line, `""` when clean.
/// Test: `instructions_steps_match_python_goldens` (the `line` steps).
///
/// # Errors
/// The check cannot run (no transcript folder, an unreadable store).
pub fn intake_line(o: &Options<'_>) -> Result<String, InstructionsError> {
    line(&Ctx::new(o, None, None)?)
}

fn filing(cls: &str) -> &'static str {
    match cls {
        "qa" => QA_FILING,
        "decision" => "dashboard-db.py create items D",
        _ => "datg.py add T / dashboard-db.py create items T",
    }
}

fn il_task_ids(ctx: &Ctx) -> Vec<String> {
    let up = crate::dashboard::store::py::dirname(&ctx.dir);
    let p = join(up, "il/.trusty-mpm/datg/state.json");
    let Ok(v) = std::fs::read_to_string(p).map(|b| loads(&b)) else {
        return Vec::new();
    };
    v.ok()
        .map(|v| {
            list(&v, "tasks")
                .iter()
                .map(|t| text(t, "id").to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn cited_exists(ctx: &Ctx, cls: &str, cite: &str) -> R<()> {
    if cite.is_empty() {
        return refused(format!(
            "--as {cls} needs the id you filed; file it first: {}",
            filing(cls)
        ));
    }
    let has = |coll: &str| ctx.store.get(&s(coll), &s(cite)).is_ok();
    let first = cite.chars().next();
    let ar_task = cite.split_once("-T").is_some_and(|(a, b)| {
        !a.is_empty()
            && a.chars().all(|c| c.is_ascii_lowercase())
            && !b.is_empty()
            && b.chars()
                .all(|c| c.is_ascii_digit() || c.is_ascii_lowercase())
    });
    let (ok, place) = match (cls, first) {
        ("qa", Some('Q')) => (has("questions"), "questions"),
        ("decision", Some('D')) | ("task", Some('T')) => (has("items"), "items"),
        ("task", _) if ar_task => (il_task_ids(ctx).iter().any(|t| t == cite), "the IL"),
        _ => (false, ""),
    };
    if ok {
        return Ok(());
    }
    let place = if place.is_empty() {
        String::new()
    } else {
        format!(" in {place}")
    };
    refused(format!(
        "--as {cls} {}: no such {cls} id{place}; file it first: {}",
        py_repr(cite),
        filing(cls)
    ))
}

/// `dispose(refs, through, note, cls, cite)`: append dispositions; the count written.
pub(crate) fn dispose(
    ctx: &Ctx,
    refs: &[String],
    through: Option<&str>,
    note: &str,
    cls: Option<&str>,
    cite: &str,
) -> R<usize> {
    let through = through.filter(|t| !t.is_empty());
    if matches!(cls, None | Some("throwaway")) && strip(note).is_empty() {
        return intake_error("a disposition needs --note (why it is not an instruction)");
    }
    if refs.is_empty() && through.is_none() {
        return intake_error("give at least one REF or --through TS");
    }
    for r in refs {
        if parse_ref(r).is_none() || r.starts_with("codex:") || r.starts_with("palace:") {
            return intake_error(format!("{} is not a claude: or dash: ref", py_repr(r)));
        }
    }
    if let Some(t) = through.filter(|t| parse_ts(t).is_none()) {
        return intake_error(format!(
            "--through {} is not an ISO UTC time (2026-11-10T01:34:00Z)",
            py_repr(t)
        ));
    }
    let cited = matches!(cls, Some("qa" | "decision" | "task"));
    if let (true, Some(_), Some(c)) = (cited, through, cls) {
        return refused(format!(
            "--as {c} cites one record: dispose each turn by REF, not --through"
        ));
    }
    if let (true, Some(c)) = (cited, cls) {
        cited_exists(ctx, c, cite)?;
    } else {
        let qs: Vec<(String, String)> = unfiled(ctx)?
            .1
            .into_iter()
            .filter(|(r, ts, t)| {
                r.starts_with("claude:")
                    && is_question(t)
                    && (refs.contains(r) || through.is_some_and(|th| !after(ts, th)))
            })
            .map(|(r, _, t)| (r, t))
            .collect();
        if !qs.is_empty() {
            let shown: Vec<String> = qs
                .iter()
                .take(5)
                .map(|(r, t)| format!("{r} {}", py_repr(&t.chars().take(60).collect::<String>())))
                .collect();
            return refused(format!(
                "{} owner turn(s) read as questions and cannot be disposed as throwaway or by --through: {}. Answer in the Q&A: file {QA_FILING}, then dispose REF --as qa --q <Qid> (or --as decision --d <Did> / --as task --t <T id> when it was an ask)",
                qs.len(),
                shown.join("; ")
            ));
        }
    }
    let at = ctx.now();
    let mut extra = Vec::new();
    if let Some(c) = cls {
        extra.push(("class", s(c)));
        if !cite.is_empty() {
            extra.push(("cite", s(cite)));
        }
    }
    let row = |key: &str, v: &str| {
        let mut p = vec![
            (key, s(v)),
            ("disposition", s("not-instruction")),
            ("note", s(note)),
            ("at", s(&at)),
        ];
        p.extend(extra.iter().cloned());
        dict(p)
    };
    let mut out: Vec<PyValue> = refs.iter().map(|r| row("ref", r)).collect();
    out.extend(through.map(|t| row("through", t)));
    let path = join(&ctx.dir, FILE);
    for r in &out {
        append(&path, &crate::pyval::dumps(r, None, false), false)?;
    }
    Ok(out.len())
}
