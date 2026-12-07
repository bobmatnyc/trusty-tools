//! `chat_tree.py`, data half: block ids, reply parents and the text a
//! block reply resends.
//!
//! Why: the owner replies to one block of a reply; the chat server gives
//! every block a stable id, a reply to a block hangs under the turn that
//! holds it, and the delivery loop types the block's cue or quote.
//! What: [`block_id`] (`b` + 4 ids36 digits of a sha256 over the message
//! id, the block index and the block's first 48 characters),
//! [`is_block_id`], [`parents`] (over a block index the caller builds),
//! [`root_of`], [`roots_matching`], [`quote`], [`cue`], [`in_context`],
//! [`re_body`]. Nothing here writes a file.
//! Not ported (RENDERING, waits for the rendering decision): `md`,
//! `sources` and `index` (they split a reply with `chat_md.blocks_src`) and
//! `layout` (the page's tree order, depth and fold rows).
//! Test: `chat_tree_matches_python`.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::turns::Turn;
use super::{Redact, clen, get_str, head, int_of, truthy};
use crate::ids36::{BASE, DIGITS};
use crate::pystr::{collapse_space, rstrip, strip};
use crate::sha256::Sha256;

const HASH_CHARS: usize = 48;
/// Characters of a resent block, at most.
pub const QUOTE_MAX: usize = 1200;
/// Words in a block's cue.
pub const CUE_WORDS: usize = 12;

/// `BID`: `^b[0-9a-km-np-z]{4}$`.
pub fn is_block_id(s: &str) -> bool {
    super::store::dollar(s, |c| {
        c.len() == 5 && c[0] == 'b' && c[1..].iter().all(|x| super::rx::id36(*x))
    })
}

/// The stable id of block `idx` of message `msg`.
pub fn block_id(msg: &str, idx: usize, src: &str) -> String {
    let mut h = Sha256::new();
    h.update(format!("{msg}\u{0}{idx}\u{0}{}", head(src, HASH_CHARS)).as_bytes());
    let hex = h.hex();
    let mut n = u64::from_str_radix(&hex[..16], 16).unwrap_or(0);
    let digits: Vec<char> = DIGITS.chars().collect();
    let mut out = String::from("b");
    for _ in 0..4 {
        out.push(digits[(n % BASE as u64) as usize]);
        n /= BASE as u64;
    }
    out
}

/// `{turn offset: parent turn offset}`: a turn replying to a block of an
/// earlier turn hangs under that turn.
pub fn parents(turns: &[Turn], idx: &HashMap<String, (i64, String)>) -> HashMap<i64, i64> {
    let mut out = HashMap::new();
    for t in turns {
        if let Some((off, _)) = idx.get(t.re.as_deref().unwrap_or(""))
            && *off < t.off
        {
            out.insert(t.off, *off);
        }
    }
    out
}

/// The root above `off` (a cycle stops at the first repeat).
pub fn root_of(mut off: i64, par: &HashMap<i64, i64>) -> i64 {
    let mut seen = HashSet::new();
    while let Some(p) = par.get(&off) {
        if !seen.insert(off) {
            break;
        }
        off = *p;
    }
    off
}

/// The roots whose subtree holds a turn passing `pred`.
pub fn roots_matching(
    turns: &[Turn],
    par: &HashMap<i64, i64>,
    pred: impl Fn(&Turn) -> bool,
) -> HashSet<i64> {
    turns
        .iter()
        .filter(|t| pred(t))
        .map(|t| root_of(t.off, par))
        .collect()
}

/// The block's source as resent: redacted, at most [`QUOTE_MAX`] characters.
pub fn quote(src: &str, redact: Redact<'_>) -> String {
    let s = redact(strip(src));
    if clen(&s) <= QUOTE_MAX {
        s
    } else {
        format!("{}…", head(&s, QUOTE_MAX - 1))
    }
}

/// The block's first [`CUE_WORDS`] words, redacted, on one line.
pub fn cue(src: &str, redact: Redact<'_>) -> String {
    let all = collapse_space(&redact(src));
    let words: Vec<&str> = all.split(' ').filter(|w| !w.is_empty()).collect();
    let more = if words.len() > CUE_WORDS { " …" } else { "" };
    format!("{}{more}", words[..words.len().min(CUE_WORDS)].join(" "))
}

/// True when the block's turn is in transcript `path` after its last
/// compaction `boundary`.
pub fn in_context(re_rec: Option<&Value>, path: Option<&str>, boundary: Option<i64>) -> bool {
    let (Some(re), Some(path)) = (
        re_rec.filter(|r| truthy(Some(r))),
        path.filter(|p| !p.is_empty()),
    ) else {
        return false;
    };
    get_str(re, "path") == Some(path) && int_of(re.get("off")) > boundary.unwrap_or(-1)
}

/// The typed body of a block reply: the cue when the block is in context,
/// else the block quoted line by line, then the text.
pub fn re_body(re_rec: &Value, text: &str, in_ctx: bool) -> String {
    if in_ctx {
        let id = re_rec.get("id").map(super::py_str).unwrap_or_default();
        let cue = re_rec.get("cue").map(super::py_str).unwrap_or_default();
        return rstrip(&format!("({id}: \"{cue}\") {text}")).to_owned();
    }
    let src = if truthy(re_rec.get("text")) {
        re_rec.get("text").map(super::py_str).unwrap_or_default()
    } else {
        String::new()
    };
    let lines: Vec<String> = src.split('\n').map(|ln| format!("> {ln}")).collect();
    rstrip(&format!("{}\n{text}", lines.join("\n"))).to_owned()
}
