//! Port of the Architect's `relay_supersession.py`: the owner-ruling supersession check `check` runs after `verify` (#12298).
//!
//! Why: an authentic quote of an owner turn the owner has since reversed
//! must not pass the relay check; the ledger marks such a ruling
//! `superseded_by` its successor.
//! What: [`superseded`] gives the verdict for a verified cite against the
//! ledger items ([`super::ledger::ledger_items`]); [`touches`] says whether
//! a damaged record may hold a link on the cite's chain; `step` is the
//! part of `check` that runs both for one label. Script behaviour kept as it
//! is, oddities included:
//! - a `chat` cite, or a ledger cite reached through a case-folded match of
//!   one, raises the freeze's `AttributeError` (no owner-turn reader);
//! - a ledger cite whose quote is not in its turn falls back to comparing
//!   the cite texts, so it matches any quote of the same document;
//! - `superseded_by: null` on a matched ruling raises `IndexError`, and a
//!   list or object there (or as an item id) raises `TypeError`;
//! - a cycle reports the repeated id as "no ledger holds" it;
//! - the chain gains `None` whenever a superseded ruling's chain ends cleanly;
//! - "has passed" is said whenever the last successor's `until` parses,
//!   even when an earlier successor has no `until`.
//!
//! Known gap: chain ids that are equal numbers of different types (`1`,
//! `1.0`, `true`) are one id, as in Python, compared as `f64`.
//! Test: `relay_supersession_golden_replays_against_the_port`,
//! `relay_provenance_golden_replays_against_the_port`.

use std::collections::{HashMap, HashSet};

use crate::pyjson_load::{PyInt, PyValue};
use crate::pystr::is_word;
use crate::pystrptime::strptime;
use crate::pyval::{get, py_str, repr, type_name};

use super::ledger::{Damage, Item, ledger_items};
use super::pattern::{chat, dash};
use super::quote::{norm, quote_problem};
use super::records::dashboard_turns;
use super::{CHAT_CRASH, Context, RelayError};

/// The verdict for one cite: `superseded()`'s `(refuse, message, chain, located)`.
#[derive(Debug, Clone, PartialEq)]
pub struct Supersession {
    /// True when the cite must be refused.
    pub refuse: bool,
    /// The refusal or FLAG text; `None` when no matched ruling is superseded.
    pub message: Option<String>,
    /// The matched and successor ids (Python set semantics).
    chain: Vec<PyValue>,
    /// True when a ledger item names the cite's owner turn.
    pub located: bool,
}

impl Supersession {
    /// `sorted(repr(i) for i in chain)`.
    pub fn chain_reprs(&self) -> Vec<String> {
        let mut out: Vec<String> = self.chain.iter().map(repr).collect();
        out.sort();
        out
    }
}

/// The `<class>: <message>` line of an uncaught exception.
fn crash(line: String) -> RelayError {
    RelayError::Crash(line)
}

/// The `TypeError` an unhashable value raises as `what` ("dict key", "set element").
fn unhashable(v: &PyValue, what: &str) -> RelayError {
    let t = type_name(v);
    crash(format!(
        "TypeError: cannot use '{t}' as a {what} (unhashable type: '{t}')"
    ))
}

/// `str(v)` of a `.get()` result: `None` when missing.
fn show(v: Option<&PyValue>) -> String {
    v.map_or_else(|| "None".to_owned(), py_str)
}

/// `repr(v)` of a `.get()` result: `None` when missing.
fn repr_of(v: Option<&PyValue>) -> String {
    v.map_or_else(|| "None".to_owned(), repr)
}

/// `_src(item).get(key)`: the key of the item's `source` object.
fn src_get<'a>(item: &'a PyValue, key: &str) -> Option<&'a PyValue> {
    get(item, "source")
        .filter(|s| matches!(s, PyValue::Dict(_)))
        .and_then(|s| get(s, key))
}

/// `ref.split(":")[-1]`.
fn local_id(reference: &str) -> &str {
    reference
        .rsplit_once(':')
        .map_or(reference, |(_, local)| local)
}

/// `DASH.match(cite).group(1)`.
fn dash_ref(cite: &str) -> Option<String> {
    dash(&cite.chars().collect::<Vec<char>>())
}

/// `CHAT.match(cite)`.
fn is_chat(cite: &str) -> bool {
    chat(&cite.chars().collect::<Vec<char>>())
}

/// `turn_keys(cite, quotes)`: (document id, owner text) per owner turn of
/// `cite` that holds one of `quotes`; empty for a cite of another form.
fn turn_keys(
    ctx: &Context<'_>,
    cite: &str,
    quotes: &[&str],
) -> Result<HashSet<(String, String)>, RelayError> {
    if is_chat(cite) {
        return Err(crash(CHAT_CRASH.to_owned()));
    }
    let Some(reference) = dash_ref(cite) else {
        return Ok(HashSet::new());
    };
    let local = local_id(&reference).to_owned();
    let texts = dashboard_turns(ctx, &reference)?;
    let holds = |text: &String| {
        let one = std::slice::from_ref(text);
        quotes.iter().any(|q| quote_problem(q, one).is_none())
    };
    let keys = texts.into_iter().filter(holds);
    Ok(keys.map(|t| (local.clone(), t)).collect())
}

/// `_maybe(icite, cite)`: can the ledger cite name the same owner turn?
/// A `chat` cite has already raised in `turn_keys`, so the chat-pair branch
/// is never reached.
fn maybe(icite: &str, cite: &str) -> bool {
    let same_doc = match (dash_ref(icite), dash_ref(cite)) {
        (Some(a), Some(b)) => local_id(&a) == local_id(&b),
        _ => false,
    };
    same_doc || norm(icite) == norm(cite)
}

/// A number's value for Python's `1 == 1.0 == True`.
fn number(v: &PyValue) -> Option<f64> {
    match v {
        PyValue::Bool(b) => Some(f64::from(u8::from(*b))),
        #[allow(clippy::cast_precision_loss)]
        PyValue::Int(PyInt::Small(i)) => Some(*i as f64),
        PyValue::Float(f) => Some(*f),
        _ => None,
    }
}

/// `chain.add(v)` (`None` for a missing value).
fn add(chain: &mut Vec<PyValue>, v: Option<&PyValue>) -> Result<(), RelayError> {
    let v = v.cloned().unwrap_or(PyValue::Null);
    if matches!(v, PyValue::List(_) | PyValue::Dict(_)) {
        return Err(unhashable(&v, "set element"));
    }
    let same = |c: &PyValue| match (number(c), number(&v)) {
        (Some(a), Some(b)) => a == b,
        _ => *c == v,
    };
    if !chain.iter().any(same) {
        chain.push(v);
    }
    Ok(())
}

/// `_hops(old, by_id)`: the successors in order, and the value the chain
/// breaks at (an id no ledger holds, a repeat, or a non-string link).
fn hops<'a>(
    old: &'a PyValue,
    by_id: &HashMap<&'a str, &'a PyValue>,
) -> (Vec<&'a PyValue>, Option<&'a PyValue>) {
    let mut out = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    if let Some(PyValue::Str(id)) = get(old, "id") {
        seen.insert(id.as_str());
    }
    let mut cur = old;
    while let Some(nxt) = get(cur, "superseded_by") {
        let next = match nxt {
            PyValue::Str(s) if !seen.contains(s.as_str()) => {
                by_id.get(s.as_str()).map(|succ| (s.as_str(), *succ))
            }
            _ => None,
        };
        let Some((id, succ)) = next else {
            return (out, Some(nxt));
        };
        out.push(succ);
        seen.insert(id);
        cur = succ;
    }
    (out, None)
}

/// `_ts(until)` of one successor, in microseconds since the epoch (UTC).
fn until(hop: &PyValue) -> Option<i64> {
    let Some(PyValue::Str(s)) = src_get(hop, "until") else {
        return None;
    };
    strptime(s, "%Y-%m-%dT%H:%M:%SZ")
        .or_else(|| strptime(s, "%Y-%m-%dT%H:%MZ"))
        .map(|(us, _)| us)
}

/// `_verdict(old, hops, broken, cite, now)`: (refuse, message). It only
/// flags when every successor is bounded and the last `until` is ahead.
fn verdict(
    old: &PyValue,
    hops: &[&PyValue],
    broken: Option<&PyValue>,
    cite: &str,
    now_us: i64,
) -> Result<(bool, String), RelayError> {
    let old_id = show(get(old, "id"));
    let head = format!("the owner turn `{cite}` is ledger ruling {old_id}");
    if let Some(b) = broken.filter(|b| !matches!(b, PyValue::Null)) {
        let (by, at) = (repr_of(get(old, "superseded_by")), repr(b));
        let gap = format!("the chain breaks at {at}, which no ledger holds");
        let ask = "ask the owner for the current ruling";
        let msg = format!("{head}, superseded by {by}; {gap}; {ask}");
        return Ok((true, msg));
    }
    let (Some(first), Some(last)) = (hops.first(), hops.last()) else {
        return Err(crash("IndexError: list index out of range".to_owned()));
    };
    let first_id = show(get(first, "id"));
    let quote = show(src_get(first, "quote"));
    let turn = show(src_get(first, "cite"));
    let succ = format!("{first_id} \"{quote}\" (owner turn: {turn})");
    let mut msg = format!("{head}, superseded by {succ}");
    if hops.len() > 1 {
        let current = show(get(last, "id"));
        msg.push_str(&format!("; the current ruling is {current}"));
    }
    msg.push_str("; cite the current ruling");
    let untils: Vec<Option<i64>> = hops.iter().copied().map(until).collect();
    let last_until = untils.last().copied().flatten();
    let shown = show(src_get(last, "until"));
    if untils.iter().all(Option::is_some) && last_until.is_some_and(|u| u > now_us) {
        let tail = format!("the last until {shown}; flagged, not refused");
        let flagged = format!("{msg} (every successor is bounded, {tail})");
        return Ok((false, flagged));
    }
    if last_until.is_some() {
        msg.push_str(&format!(" (its until {shown} has passed)"));
    }
    Ok((true, msg))
}

/// Why: a verified quote of an owner turn the owner has since reversed must
/// be refused, or flagged while a bounded successor is in force (#12298).
/// What: `superseded(cite, quotes, items, now)`. An item matches when its
/// `source.cite` can name the same turn and its turn keys meet the cite's
/// (the cite texts, normalised, when its quote finds no turn); `located`
/// says one did. Each matched item marked `superseded_by` gives a verdict;
/// a refusal wins over a flag, else the first stands. `now_us` is UTC
/// microseconds since the epoch. `Err` is the exception the script raises.
/// Test: `relay_supersession_golden_replays_against_the_port`.
pub fn superseded(
    ctx: &Context<'_>,
    cite: &str,
    quotes: &[String],
    items: &[Item],
    now_us: i64,
) -> Result<Supersession, RelayError> {
    let mut by_id: HashMap<&str, &PyValue> = HashMap::new();
    for it in items {
        match get(&it.0, "id") {
            Some(v @ (PyValue::List(_) | PyValue::Dict(_))) => {
                return Err(unhashable(v, "dict key"));
            }
            Some(PyValue::Str(id)) => {
                by_id.insert(id.as_str(), &it.0);
            }
            _ => {}
        }
    }
    let wanted: Vec<&str> = quotes.iter().map(String::as_str).collect();
    let mine = turn_keys(ctx, cite, &wanted)?;
    let (mut chain, mut located, mut found) = (Vec::new(), false, None::<(bool, String)>);
    for it in items {
        let item = &it.0;
        let Some(PyValue::Str(icite)) = src_get(item, "cite") else {
            continue;
        };
        if !maybe(icite, cite) {
            continue;
        }
        let iquote: Vec<&str> = match src_get(item, "quote") {
            Some(PyValue::Str(q)) => vec![q.as_str()],
            _ => Vec::new(),
        };
        let keys = turn_keys(ctx, icite, &iquote)?;
        let same = if keys.is_empty() {
            norm(icite) == norm(cite)
        } else {
            !keys.is_disjoint(&mine)
        };
        if !same {
            continue;
        }
        located = true;
        add(&mut chain, get(item, "id"))?;
        if get(item, "superseded_by").is_some() {
            let (hs, broken) = hops(item, &by_id);
            for h in &hs {
                add(&mut chain, get(h, "id"))?;
            }
            add(&mut chain, broken)?;
            let v = verdict(item, &hs, broken, cite, now_us)?;
            if found.as_ref().is_none_or(|f| v.0 && !f.0) {
                found = Some(v);
            }
        }
    }
    let (refuse, message) = match found {
        Some((r, m)) => (r, Some(m)),
        None => (false, None),
    };
    Ok(Supersession {
        refuse,
        message,
        chain,
        located,
    })
}

/// `[0-9a-f]`.
fn is_hex(c: Option<&u8>) -> bool {
    matches!(c.copied(), Some(b'0'..=b'9' | b'a'..=b'f'))
}

/// `[\w.-]` on bytes (ASCII `\w`).
fn id_byte(c: &u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(*c, b'_' | b'.' | b'-')
}

/// `dashboard (?:S[0-9a-f]{2}:)?<local>(?![\w.-])` anywhere in `raw`.
fn names_document(raw: &[u8], local: &[u8]) -> bool {
    const LEAD: &[u8] = b"dashboard ";
    let ends_at = |k: usize| {
        let after = raw.get(k + local.len());
        raw.get(k..).is_some_and(|r| r.starts_with(local)) && !after.is_some_and(id_byte)
    };
    (0..raw.len()).any(|i| {
        if !raw[i..].starts_with(LEAD) {
            return false;
        }
        let j = i + LEAD.len();
        let sid = raw.get(j) == Some(&b'S')
            && is_hex(raw.get(j + 1))
            && is_hex(raw.get(j + 2))
            && raw.get(j + 3) == Some(&b':');
        (sid && ends_at(j + 4)) || ends_at(j)
    })
}

/// Why: a damaged record refuses only the cites whose chain it may hold
/// (#12298); every other cite passes with a FLAG.
/// What: `touches(d, cite, quotes, chain, located)`. With bytes: true when
/// they hold a chain id in double quotes, or (a dashboard cite) name the
/// cited document. Without bytes: true unless a sound record located the
/// cite. A `chat` cite raises, as `turn_keys` does; the quotes matter only
/// there, so they are not taken.
/// Test: `relay_supersession_golden_replays_against_the_port`.
pub fn touches(d: &Damage, cite: &str, s: &Supersession) -> Result<bool, RelayError> {
    let Some(raw) = &d.raw else {
        return Ok(!s.located);
    };
    if is_chat(cite) {
        return Err(crash(CHAT_CRASH.to_owned()));
    }
    let quoted_id = |id: &str| {
        let pat = format!("\"{id}\"");
        raw.windows(pat.len()).any(|w| w == pat.as_bytes())
    };
    let on_chain = s
        .chain
        .iter()
        .any(|i| matches!(i, PyValue::Str(id) if quoted_id(id.as_str())));
    let names_doc = match dash_ref(cite) {
        Some(r) => names_document(raw, local_id(&r).as_bytes()),
        None => false,
    };
    Ok(on_chain || names_doc)
}

/// `re.search(r"\bsuperseded\b", slot)`: the label relays history.
fn relays_history(slot: &str) -> bool {
    let t: Vec<char> = slot.chars().collect();
    let w: Vec<char> = "superseded".chars().collect();
    (0..t.len()).any(|i| {
        t[i..].starts_with(&w)
            && (i == 0 || !is_word(t[i - 1]))
            && t.get(i + w.len()).is_none_or(|c| !is_word(*c))
    })
}

/// Why: `check` runs the supersession check after `verify` for each owner
/// label not marked `superseded` (#12298).
/// What: reads the ledgers on the first such label (their damage goes to
/// `findings`), refuses a superseded cite or one whose chain a damaged
/// record touches, and returns the FLAG message of a bounded successor.
/// Test: `relay_provenance_golden_replays_against_the_port`.
pub(crate) fn step(
    ctx: &Context<'_>,
    slot: &str,
    cite: &str,
    quotes: &[String],
    items: &mut Option<Vec<Item>>,
    findings: &mut Vec<Damage>,
    now_us: i64,
) -> Result<Option<String>, RelayError> {
    if relays_history(slot) {
        return Ok(None);
    }
    let list = items.get_or_insert_with(|| {
        let (got, damage) = ledger_items(ctx);
        findings.extend(damage);
        got
    });
    let s = superseded(ctx, cite, quotes, list, now_us)?;
    if s.refuse {
        return Err(RelayError::Refused(s.message.unwrap_or_default()));
    }
    for d in findings.iter() {
        if touches(d, cite, &s)? {
            return Err(RelayError::Refused(format!(
                "the ledger record {} {} and may hold this cite's supersession link; repair it, or cite a ruling \
recorded in a sound ledger",
                d.path, d.reason
            )));
        }
    }
    Ok(s.message)
}
