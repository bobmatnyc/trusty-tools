//! Port of the Architect's `relay_provenance.py`, the owner-label check a relay passes before it is sent (#12298).
//!
//! Why: the stable-script port moves the script's own checks to Rust; the
//! port is unwired: no binary, hook, poller step or rule reaches it, and
//! the Architect still runs the Python through `relay.sh`.
//! What: [`main`] is `main(argv)`: `check <session> <text>` finds every
//! `User ruling (<name>):` / `User instruction (<name>):` label ([`check`]),
//! refuses any other owner claim, unlabelled text before the first label, a
//! directive in the parentheses ([`pattern::owner_slot_ok`]), a segment that
//! is not quote(s) plus `(owner turn: <cite>)` and an Architect label or
//! nothing after it, and a quote that is not the cited owner turn's words
//! ([`quote::quote_problem`]). A verified label not marked `superseded` then
//! runs the supersession check (`supersession::step`): a cite of a
//! superseded ledger ruling refuses, or flags on stderr while every successor
//! is bounded and the last `until` is ahead, and a damaged ledger record
//! refuses a cite whose chain it may hold. Each damaged record is a `finding`
//! log row and a `FLAG DAMAGED LEDGER` stderr line, refused or not.
//! Each verified label prints `cite ok: ...`
//! (exit 0); a refusal prints `NO-OWNER-CITE: <reason>. <HOW>` (exit 3);
//! bad arguments print the usage line on stderr (exit 2). Every checked
//! relay appends one line to `ARCHITECT_RELAY_LOG` (default
//! `inbox/relay-provenance.jsonl`); its `at` is [`Context::at`].
//!
//! Dependencies, as they read at the freeze: `dashboard_store.py` (CHANGING)
//! and `dashboard_qual.py` are a frozen view in [`records`] (the `dir`
//! format only); `relay_supersession.py` is [`supersession`] and
//! [`ledger`], which list the ledgers with the `dashboard_il.py` port.
//! `pending_hook_dedupe.py` (CHANGING) at the freeze has no `owner_turns_path`, so every `chat <time>` cite raises `AttributeError`
//! (exit 1, nothing on stdout, no log line); the port reproduces that.
//!
//! Script behaviour kept as it is, oddities included:
//! - a `chat` cite always crashes (above), so no chat owner turn can pass;
//! - `CHAT` takes any Unicode decimal digits, so a cite with Arabic-Indic
//!   digits is a chat cite and crashes too;
//! - only `“` and `”` are folded before the labels are found; `‘`, `’` and
//!   U+02BC are folded inside quote matching only;
//! - `…` in a quote is split before NFKC is undone: the NFKC text holds
//!   `...`, so both spellings split the same;
//! - the `SHORT` length counts the normalised quote, ellipsis included;
//! - a quote pair is joined as `<a> … <b>` and only a `negated` result refuses;
//! - an `answer_note` is never an owner turn.
//!
//! Known gaps: an uncaught exception prints only its last traceback line
//! (`<class>: <message>`), with the same exit code 1; the jsonl store format
//! (`DASHBOARD_FORMAT=jsonl`) is not modelled and stops the port; `repr()`
//! of a cite keeps non-printable non-ASCII characters as they are; an
//! argument that is not UTF-8 is not modelled.
//! Test: `relay_provenance_golden_replays_against_the_port`,
//! `relay_provenance_golden_records_its_source`,
//! `relay_provenance_is_unreachable_from_live_entry_points`,
//! `relay_supersession_golden_replays_against_the_port` (tests/relay_parity.rs).

pub mod ledger; // #12298: relay_supersession.ledger_items
pub mod pattern;
pub mod quote;
pub mod records;
pub mod supersession; // #12298: relay_supersession.superseded and touches

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use unicode_normalization::UnicodeNormalization;

use self::ledger::{Damage, Item};
use self::pattern::{
    Label, arch_label, chat, cite, claims, dash, join, labels, marker, next_label, palace, tail,
};
use self::quote::{MIN_QUOTE_CHARS, MIN_QUOTE_WORDS, NEGATED, SHORT, quote_problem};
use self::records::{abspath, dashboard_turns};
use crate::pystr::{py_repr, strip};
use crate::pyval::json_str;

/// `HOW`: how to resend a refused relay.
pub const HOW: &str = "Quote the owner verbatim and cite the turn: User ruling (<owner>): \"<owner's words>\" \
(owner turn: chat <YYYY-MM-DDTHH:MMZ> | dashboard <id>). \
For your own reading or arithmetic send `Architect answer: ... (basis: ...)` instead.";

/// The usage line, printed on stderr with exit 2.
pub const USAGE: &str = "usage: relay_provenance.py check <session> <text>";

/// The error every `chat` cite raises at the freeze (see the module doc).
pub const CHAT_CRASH: &str =
    "AttributeError: module 'pending_hook_dedupe' has no attribute 'owner_turns_path'";

/// Why a check stopped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RelayError {
    /// `Refused`: the reason, printed after `NO-OWNER-CITE: `.
    #[error("{0}")]
    Refused(String),
    /// An uncaught exception: its `<class>: <message>` line (exit 1).
    #[error("{0}")]
    Crash(String),
}

/// What [`main`] reads.
pub struct Context<'a> {
    /// argv after the program name.
    pub args: &'a [String],
    /// The Architect checkout (`ROOT`, the parent of `scripts/`).
    pub checkout: &'a Path,
    /// The working directory relative paths resolve against.
    pub cwd: &'a Path,
    /// The environment the script would see.
    pub env: &'a [(String, String)],
    /// The log line's `at` (`%Y-%m-%dT%H:%M:%SZ`, UTC now in a live run).
    pub at: &'a str,
}

impl Context<'_> {
    /// `os.environ.get(name) or None`: a set, non-empty value.
    pub fn var(&self, name: &str) -> Option<&str> {
        self.env
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    }
}

/// A finished run: the streams and the exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Standard output bytes.
    pub stdout: Vec<u8>,
    /// Standard error bytes.
    pub stderr: Vec<u8>,
    /// The exit code.
    pub code: i32,
}

/// One verified owner label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    /// `User <kind> (<slot>)`.
    pub label: String,
    /// The parentheses' text.
    pub slot: String,
    /// The citation.
    pub cite: String,
    /// `dashboard` (a `chat` cite never verifies at the freeze).
    pub kind: &'static str,
    /// The quotes, as written.
    pub quotes: Vec<String>,
    /// The supersession FLAG text, when a bounded successor flags the cite.
    pub flag: Option<String>,
}

fn refused(msg: String) -> RelayError {
    RelayError::Refused(msg)
}

/// `check_segment(seg)`: (quotes, cite); refused when it is not quote(s) + citation.
fn check_segment(seg: &[char]) -> Result<(Vec<String>, String), RelayError> {
    let mut quotes = Vec::new();
    let mut pos = 0;
    while let Some((q, end)) = pattern::quote(seg, pos) {
        quotes.push(q);
        pos = join(seg, end).unwrap_or(end);
    }
    if quotes.is_empty() {
        return Err(refused(
            "the owner label must be followed by the owner's own words in double quotes".into(),
        ));
    }
    let Some((c, end)) = cite(seg, pos) else {
        return Err(refused(
            "the owner's quoted words carry no citation `(owner turn: ...)`".into(),
        ));
    };
    let rest = &seg[end..];
    let lead = tail(rest);
    if lead < rest.len() && !next_label(rest, lead) {
        return Err(refused(
            "text after the citation is not the owner's; label it `Architect answer: ... (basis: ...)`".into(),
        ));
    }
    Ok((quotes, strip(&c).to_owned()))
}

/// The first `n` code points of `s`.
fn head(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// `verify(cite, quotes)`: the cite kind when every quote is in the cited turn.
pub fn verify(
    ctx: &Context<'_>,
    cite: &str,
    quotes: &[String],
) -> Result<&'static str, RelayError> {
    let t: Vec<char> = cite.chars().collect();
    if palace(&t) {
        return Err(refused(
            "a palace drawer is written by the Architect, not the owner; cite `dashboard <id>` (an owner-written \
answer) or a recorded `chat <YYYY-MM-DDTHH:MMZ>` owner turn, or send `Architect note: ... (basis: palace <id>)`"
                .into(),
        ));
    }
    if chat(&t) {
        return Err(RelayError::Crash(CHAT_CRASH.to_owned()));
    }
    let Some(reference) = dash(&t) else {
        return Err(refused(format!(
            "citation {} is not `chat <YYYY-MM-DDTHH:MMZ>` or `dashboard <id>`",
            py_repr(cite)
        )));
    };
    let turns = dashboard_turns(ctx, &reference)?;
    if turns.is_empty() {
        return Err(refused(format!("no owner turn recorded for `{cite}`")));
    }
    for q in quotes {
        match quote_problem(q, &turns) {
            Some(NEGATED) => {
                return Err(refused(format!(
                    "the quote \"{}\" leaves out a negation the owner turn `{cite}` holds between its parts, so it \
says the opposite; quote the words without the ellipsis",
                    head(q, 60)
                )));
            }
            Some(SHORT) => {
                return Err(refused(format!(
                    "the quote \"{}\" is under {MIN_QUOTE_WORDS} words and {MIN_QUOTE_CHARS} characters and is not \
the whole owner turn `{cite}`; quote more of the turn",
                    head(q, 60)
                )));
            }
            Some(_) => {
                return Err(refused(format!(
                    "the quote \"{}\" is not in the owner turn `{cite}`",
                    head(q, 60)
                )));
            }
            None => {}
        }
    }
    for (i, a) in quotes.iter().enumerate() {
        for b in &quotes[i + 1..] {
            let joined = format!("{a} … {b}");
            if quote_problem(&joined, &turns) == Some(NEGATED) {
                return Err(refused(format!(
                    "the gap between the quotes \"{}\" leaves out a negation the owner turn `{cite}` holds, so \
together they say the opposite; quote the words between them too",
                    head(&joined, 60)
                )));
            }
        }
    }
    Ok("dashboard")
}

/// UTC now in microseconds since the epoch (`datetime.now(timezone.utc)`).
fn now_us() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX))
}

/// `check(text, findings)`: one [`Verified`] per owner label; the first bad
/// one stops it. Damaged ledger records go to `findings` either way.
pub fn check(
    ctx: &Context<'_>,
    text: &str,
    findings: &mut Vec<Damage>,
) -> Result<Vec<Verified>, RelayError> {
    let normal: String = text
        .nfkc()
        .collect::<String>()
        .replace(['\u{201c}', '\u{201d}'], "\"");
    let t: Vec<char> = normal.chars().collect();
    let marks: Vec<Label> = labels(&t);
    for (start, end) in claims(&t) {
        if !marks.iter().any(|m| m.start == start) {
            let shown: String = t[start..(end + 16).min(t.len())].iter().collect();
            return Err(refused(format!(
                "`{}` is not an owner label; write exactly `User ruling (<owner>):` or `User instruction (<owner>):`",
                strip(&shown)
            )));
        }
    }
    if let Some(first) = marks.first() {
        let from = marker(&t).unwrap_or(0);
        let lead: &[char] = if from < first.start {
            &t[from..first.start]
        } else {
            &[]
        };
        let lead_text: String = lead.iter().collect();
        if !strip(&lead_text).is_empty() && !arch_label(lead) {
            return Err(refused(
                "text before the first owner label is not the owner's; label it `Architect answer: ...`".into(),
            ));
        }
    }
    let (mut out, mut items, now) = (Vec::new(), None::<Vec<Item>>, now_us());
    for (i, m) in marks.iter().enumerate() {
        let end = marks.get(i + 1).map_or(t.len(), |n| n.start);
        let label = format!("User {} ({})", m.kind, m.slot);
        if !pattern::owner_slot_ok(&m.slot) {
            return Err(refused(format!(
                "{label}: the parentheses hold the owner's name and references only (a date, a time, a record id, \
`via <Name>`, `superseded`, `expired`); put your reading after `Architect answer:`"
            )));
        }
        let one = check_segment(&t[m.end..end]).and_then(|(quotes, cite)| {
            let kind = verify(ctx, &cite, &quotes)?;
            // #12298: the supersession step runs after verify, as in relay_provenance.check.
            let flag = supersession::step(
                ctx,
                &m.slot,
                &cite,
                &quotes,
                &mut items,
                &mut *findings,
                now,
            )?;
            Ok(Verified {
                label: label.clone(),
                slot: m.slot.clone(),
                cite,
                kind,
                quotes,
                flag,
            })
        });
        match one {
            Ok(v) => out.push(v),
            Err(RelayError::Refused(e)) => return Err(refused(format!("{label}: {e}"))),
            Err(crash) => return Err(crash),
        }
    }
    Ok(out)
}

/// One log value: a string or a list of strings.
enum LogVal {
    Str(String),
    List(Vec<String>),
}

/// The log path: `ARCHITECT_RELAY_LOG`, else `<checkout>/inbox/relay-provenance.jsonl`.
fn log_path(ctx: &Context<'_>) -> PathBuf {
    match ctx.var("ARCHITECT_RELAY_LOG") {
        Some(p) => PathBuf::from(p),
        None => ctx.checkout.join("inbox").join("relay-provenance.jsonl"),
    }
}

/// Python's `str(OSError)`: `[Errno N] <strerror>: '<path>'`.
fn os_error_text(e: &std::io::Error, path: &Path) -> String {
    let shown = e.to_string();
    let msg = shown
        .split(" (os error ")
        .next()
        .unwrap_or(&shown)
        .to_owned();
    match e.raw_os_error() {
        Some(n) => format!("[Errno {n}] {msg}: {}", py_repr(&path.to_string_lossy())),
        None => msg,
    }
}

/// `log(session, outcome, detail)`: appends one JSON line; a failure is one stderr line.
fn log(
    ctx: &Context<'_>,
    err: &mut Vec<u8>,
    session: &str,
    outcome: &str,
    detail: Vec<(&str, LogVal)>,
) {
    let mut line = String::from("{");
    let mut fields = vec![
        ("at", LogVal::Str(ctx.at.to_owned())),
        ("session", LogVal::Str(session.to_owned())),
        ("outcome", LogVal::Str(outcome.to_owned())),
    ];
    fields.extend(detail);
    for (n, (k, v)) in fields.iter().enumerate() {
        if n > 0 {
            line.push_str(", ");
        }
        json_str(k, false, &mut line);
        line.push_str(": ");
        match v {
            LogVal::Str(s) => json_str(s, false, &mut line),
            LogVal::List(items) => {
                line.push('[');
                for (j, s) in items.iter().enumerate() {
                    if j > 0 {
                        line.push_str(", ");
                    }
                    json_str(s, false, &mut line);
                }
                line.push(']');
            }
        }
    }
    line.push_str("}\n");
    let path = log_path(ctx);
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let written = if dir.as_os_str().is_empty() {
        Err(format!(
            "[Errno 2] No such file or directory: {}",
            py_repr("")
        ))
    } else {
        let full = abspath(&dir, ctx.cwd);
        std::fs::create_dir_all(&full)
            .map_err(|e| os_error_text(&e, &dir))
            .and_then(|()| {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(abspath(&path, ctx.cwd))
                    .and_then(|mut f| f.write_all(line.as_bytes()))
                    .map_err(|e| os_error_text(&e, &path))
            })
    };
    if let Err(e) = written {
        err.extend_from_slice(format!("relay_provenance: log not written ({e})\n").as_bytes());
    }
}

/// `report_damage(session, damage)`: per damaged record, a `finding` log row
/// and a `FLAG DAMAGED LEDGER` stderr line, never a halt (#12298).
fn report_damage(ctx: &Context<'_>, err: &mut Vec<u8>, session: &str, findings: &[Damage]) {
    for d in findings {
        log(
            ctx,
            err,
            session,
            "finding",
            vec![
                ("damaged", LogVal::Str(d.path.clone())),
                ("reason", LogVal::Str(d.reason.clone())),
            ],
        );
        err.extend_from_slice(
            format!(
                "FLAG DAMAGED LEDGER: {} {}. Owner cites whose link chain does not touch it were checked \
without it; repair it.\n",
                d.path, d.reason
            )
            .as_bytes(),
        );
    }
}

/// Why: `relay.sh` runs the script before every send; its stdout, stderr,
/// exit code and log line are the contract a Rust caller must keep (#12298).
/// What: `main(argv)` as described in the module doc.
/// Test: `relay_provenance_golden_replays_against_the_port`.
pub fn main(ctx: &Context<'_>) -> Outcome {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let a = ctx.args;
    if a.len() != 3 || a[0] != "check" || a[1].is_empty() || a[2].is_empty() {
        err.extend_from_slice(format!("{USAGE}\n").as_bytes());
        return Outcome {
            stdout: out,
            stderr: err,
            code: 2,
        };
    }
    let session = a[1].as_str();
    let mut findings = Vec::new();
    match check(ctx, &a[2], &mut findings) {
        Err(RelayError::Crash(line)) => {
            err.extend_from_slice(format!("{line}\n").as_bytes());
            Outcome {
                stdout: out,
                stderr: err,
                code: 1,
            }
        }
        Err(RelayError::Refused(e)) => {
            report_damage(ctx, &mut err, session, &findings);
            log(
                ctx,
                &mut err,
                session,
                "refused",
                vec![("reason", LogVal::Str(e.clone()))],
            );
            out.extend_from_slice(format!("NO-OWNER-CITE: {e}. {HOW}\n").as_bytes());
            Outcome {
                stdout: out,
                stderr: err,
                code: 3,
            }
        }
        Ok(found) => {
            for v in found {
                let mut detail = vec![
                    ("kind", LogVal::Str(v.kind.to_owned())),
                    ("label", LogVal::Str(v.label.clone())),
                    ("cite", LogVal::Str(v.cite.clone())),
                    (
                        "quotes",
                        LogVal::List(v.quotes.iter().map(|q| head(q, 300)).collect()),
                    ),
                ];
                if let Some(flag) = &v.flag {
                    detail.push(("flag", LogVal::Str(flag.clone())));
                }
                log(ctx, &mut err, session, "verified", detail);
                out.extend_from_slice(
                    format!("cite ok: {} {} ({})\n", v.label, v.cite, v.kind).as_bytes(),
                );
                if let Some(flag) = &v.flag {
                    err.extend_from_slice(
                        format!("FLAG superseded-bounded: {}: {flag}\n", v.label).as_bytes(),
                    );
                }
            }
            report_damage(ctx, &mut err, session, &findings);
            Outcome {
                stdout: out,
                stderr: err,
                code: 0,
            }
        }
    }
}
