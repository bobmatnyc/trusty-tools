//! The scan pass: cap, normalise, split prose from code, run each rule.
//!
//! Why: every rule shares the same preparation, and offsets must refer to the
//! original text however it was normalised.
//! What: [`scan_with`] caps the text at [`SCAN_CAP_BYTES`], removes invisible
//! characters for the text rules ([`Normalized`]), finds fenced code blocks and
//! HTML comments once, then runs each rule over its scope. Unicode rules read
//! the original text. Each rule reports at most [`MAX_FINDINGS_PER_RULE`].
//! Test: `each_rule_has_a_positive_and_a_negative_fixture`,
//! `a_zero_width_character_inside_a_phrase_does_not_hide_it`,
//! `fenced_code_is_not_read_by_prose_rules`.

use std::sync::OnceLock;

use regex::Regex;

use super::rules::{Matcher, Rule, RuleSet, Scope};
use super::{Finding, MAX_FINDINGS_PER_RULE, SCAN_CAP_BYTES, TextScan, unicode};

/// Scan `text` with `set`.
pub(crate) fn scan_with(set: &RuleSet, text: &str) -> TextScan {
    let cut = floor_boundary(text, SCAN_CAP_BYTES);
    let body = &text[..cut];
    let norm = Normalized::new(body);
    let fences = fenced_ranges(&norm.text);
    let comments = html_comments(&norm.text, &fences);
    let mut findings = Vec::new();
    for rule in &set.rules {
        let spans = match &rule.matcher {
            Matcher::Unicode { ranges, exempt } => unicode::find(body, ranges, exempt),
            Matcher::Text(re) => text_spans(rule, re, &norm, &fences, &comments),
        };
        findings.extend(
            spans
                .into_iter()
                .take(MAX_FINDINGS_PER_RULE)
                .map(|(start, end)| Finding {
                    rule_id: rule.id.clone(),
                    rule_version: rule.version,
                    severity: rule.severity,
                    start,
                    end,
                }),
        );
    }
    TextScan {
        findings,
        truncated: cut < text.len(),
    }
}

/// The largest char boundary at or below `cap`.
pub(crate) fn floor_boundary(text: &str, cap: usize) -> usize {
    if text.len() <= cap {
        return text.len();
    }
    let mut i = cap;
    while !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Matches of a text rule over its scope, as original-text byte spans.
fn text_spans(
    rule: &Rule,
    re: &Regex,
    norm: &Normalized,
    fences: &[(usize, usize)],
    comments: &[(usize, usize)],
) -> Vec<(usize, usize)> {
    let windows: Vec<(usize, usize)> = match rule.scope {
        Scope::All | Scope::Prose => vec![(0, norm.text.len())],
        Scope::HtmlComment => comments.to_vec(),
    };
    let mut out = Vec::new();
    for (lo, hi) in windows {
        let hay = &norm.text[lo..hi];
        // Captures cost more than a plain find; only the host rule needs them.
        let candidates: Vec<(usize, usize, bool)> = if rule.allow_hosts.is_empty() {
            re.find_iter(hay)
                .map(|m| (m.start(), m.end(), false))
                .collect()
        } else {
            re.captures_iter(hay)
                .filter_map(|c| {
                    let m = c.get(0)?;
                    let allowed = c
                        .name("host")
                        .is_some_and(|h| host_allowed(&rule.allow_hosts, h.as_str()));
                    Some((m.start(), m.end(), allowed))
                })
                .collect()
        };
        for (ms, me, allowed) in candidates {
            let (s, e) = (lo + ms, lo + me);
            if allowed || (rule.scope == Scope::Prose && inside(fences, s)) {
                continue;
            }
            if rule.not_after.iter().any(|p| norm.text[..s].ends_with(p)) {
                continue;
            }
            out.push((norm.original(s), norm.original(e)));
            if out.len() >= MAX_FINDINGS_PER_RULE {
                return out;
            }
        }
    }
    out
}

/// Whether `host` (any case, optional port) is or sits under an allowed host.
fn host_allowed(allow: &[String], host: &str) -> bool {
    let host = host.split(':').next().unwrap_or(host).to_lowercase();
    allow
        .iter()
        .any(|a| host == *a || host.ends_with(&format!(".{a}")))
}

/// Whether byte `at` falls in one of the half-open `ranges`.
fn inside(ranges: &[(usize, usize)], at: usize) -> bool {
    ranges.iter().any(|(a, b)| (*a..*b).contains(&at))
}

/// Fenced code blocks (```` ``` ```` or `~~~` lines) as byte ranges; an
/// unclosed fence runs to the end.
fn fenced_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut open: Option<(usize, &str)> = None;
    let mut pos = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let marker = if trimmed.starts_with("```") {
            Some("```")
        } else if trimmed.starts_with("~~~") {
            Some("~~~")
        } else {
            None
        };
        match (open, marker) {
            (None, Some(m)) => open = Some((pos, m)),
            (Some((start, m)), Some(found)) if m == found => {
                out.push((start, pos + line.len()));
                open = None;
            }
            _ => {}
        }
        pos += line.len();
    }
    if let Some((start, _)) = open {
        out.push((start, text.len()));
    }
    out
}

/// Inner byte ranges of `<!-- ... -->` comments that start outside a fence.
fn html_comments(text: &str, fences: &[(usize, usize)]) -> Vec<(usize, usize)> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    let Some(re) = RE.get_or_init(|| Regex::new(r"(?s)<!--(.*?)-->").ok()) else {
        return Vec::new();
    };
    re.captures_iter(text)
        .filter_map(|c| c.get(1))
        .filter(|m| !inside(fences, m.start()))
        .map(|m| (m.start(), m.end()))
        .collect()
}

/// Whether text rules skip `c`: zero-width, bidi, tag and soft-hyphen characters.
pub(crate) fn is_invisible(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x2069
            | 0xFEFF | 0xE0000..=0xE007F
    )
}

/// `text` with invisible characters removed, plus the map back to `text`.
struct Normalized {
    text: String,
    /// `map[i]` is the original offset of normalised byte `i`; `None` when
    /// nothing was removed (identity).
    map: Option<Vec<usize>>,
    original_len: usize,
}

impl Normalized {
    fn new(body: &str) -> Self {
        if !body.chars().any(is_invisible) {
            return Self {
                text: body.to_string(),
                map: None,
                original_len: body.len(),
            };
        }
        let mut text = String::with_capacity(body.len());
        let mut map = Vec::with_capacity(body.len());
        for (i, c) in body.char_indices() {
            if is_invisible(c) {
                continue;
            }
            text.push(c);
            map.extend((0..c.len_utf8()).map(|k| i + k));
        }
        Self {
            text,
            map: Some(map),
            original_len: body.len(),
        }
    }

    /// The original offset of normalised offset `i` (`i == len` maps to the end).
    fn original(&self, i: usize) -> usize {
        match &self.map {
            None => i,
            Some(map) => map.get(i).copied().unwrap_or(self.original_len),
        }
    }
}
