//! Where the values of secret names sit in free text (#13580; DOC-97 4.8.1).
//!
//! Why: a value may hold spaces, stand after a name and a space alone, or be the name of the next
//! value. What: [`keyed_spans`] reads each name (`pages_netcap_names::class`) and answers its value's
//! span, of which `secret_text::joined` makes edits. `keyedSpans` of `extension/secret_text.js` mirrors it.
//! Every scan is linear. Test: `the_shared_text_table_gives_the_listed_answers` and
//! `hostile_texts_end_in_bounded_time` in `src/pages_netcap_text_tests.rs`.

use std::borrow::Cow;
use std::cell::Cell;

use crate::pages_netcap_names::{Class, class, percent_decode, plain};
use crate::pages_netcap_redact::MASK;
use crate::pages_netcap_scan::brackets;
use crate::secret_text::{find, token_byte};

/// Backslashes (JSON inside a string) and a quote.
struct Quote {
    depth: usize,
    mark: u8,
    /// Where the quoted value starts.
    from: usize,
}

fn quote_at(b: &[u8], at: usize) -> Option<Quote> {
    let depth = b[at..].iter().take(16).take_while(|c| **c == b'\\').count();
    let mark = *b.get(at + depth)?;
    matches!(mark, b'"' | b'\'').then_some(Quote {
        depth,
        mark,
        from: at + depth + 1,
    })
}

/// Where a quoted value ends: at the same quote with no more backslashes than opened it, or at the
/// line's end.
fn quote_end(b: &[u8], q: &Quote) -> usize {
    let mut slashes = 0;
    for (i, c) in b.iter().enumerate().skip(q.from) {
        if *c == b'\n' {
            return i;
        }
        if *c == q.mark && (slashes <= q.depth || (q.depth == 0 && slashes % 2 == 0)) {
            return i - slashes.min(q.depth);
        }
        slashes = if *c == b'\\' { slashes + 1 } else { 0 };
    }
    b.len()
}

/// Is `name` a source file, so that `:12` after it is a line?
fn source(name: &str) -> bool {
    const KINDS: [&str; 20] = [
        "js", "cjs", "mjs", "ts", "cts", "mts", "jsx", "tsx", "vue", "svelte", "htm", "html",
        "css", "json", "php", "py", "rb", "go", "rs", "java",
    ];
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| KINDS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Can `value` be a credential after `Basic`? With a digit or mixed case; `basic authentication` is prose.
fn holds(value: &str) -> bool {
    // Counted as the extension counts, in UTF-16 units.
    let (b, len) = (value.as_bytes(), value.encode_utf16().count());
    let digit = len >= 4 && b.iter().any(u8::is_ascii_digit);
    let cased = len >= 8
        && b.iter().any(u8::is_ascii_lowercase)
        && b[1..].iter().any(u8::is_ascii_uppercase);
    !value.starts_with('(') && !value.contains("://") && (digit || cased)
}

/// At most three characters, none a letter or digit, as in `Unexpected token <`.
fn marks(word: &str) -> bool {
    word.chars().count() <= 3 && !word.chars().any(char::is_alphanumeric)
}

/// Is `word` the `(place)` of a stack frame, after a function with a secret name?
fn in_frame(word: &str) -> bool {
    let Some(place) = word.strip_prefix('(').and_then(|w| w.strip_suffix(')')) else {
        return false;
    };
    let number = |s: &str| (1..=7).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    let mut parts = place.rsplitn(3, ':');
    let numbers = parts.next().is_some_and(number) && parts.next().is_some_and(number);
    matches!(place, "<anonymous>" | "native")
        || place.ends_with("://")
        || (numbers && parts.next().is_some())
}

/// Ends a value of one word after a name and a space.
fn token_end(c: char) -> bool {
    c.is_whitespace() || "\"'<>`,;)}]".contains(c)
}

/// Where values end in one text.
///
/// Why: names that share an end would each read up to it. What: the last answer of each kind is
/// kept, so a run of names stays linear. Test: `hostile_texts_end_in_bounded_time`.
struct Ends<'a> {
    text: &'a str,
    seen: [Cell<(usize, usize)>; 5],
}

impl<'a> Ends<'a> {
    fn new(text: &'a str) -> Self {
        // An empty range: no position lies in it.
        let seen = std::array::from_fn(|_| Cell::new((1, 0)));
        Self { text, seen }
    }

    /// `read(from)`, or the kept answer when `from` lies before it.
    fn kept(&self, kind: usize, from: usize, read: impl Fn(usize) -> usize) -> usize {
        let (first, to) = self.seen[kind].get();
        if first <= from && from <= to {
            return to;
        }
        let to = read(from);
        self.seen[kind].set((from, to));
        to
    }

    fn line(&self, from: usize) -> usize {
        self.kept(0, from, |at| find(self.text, at, |c| c == '\n'))
    }

    fn pair(&self, from: usize) -> usize {
        self.kept(1, from, |at| pair_end(self.text, at))
    }

    fn list(&self, from: usize) -> usize {
        let ends = |c| matches!(c, ',' | '}' | ']' | '\n');
        self.kept(2, from, |at| find(self.text, at, ends))
    }

    fn word(&self, from: usize) -> usize {
        let ends = |c: char| c.is_whitespace() || "&;,\"'}]".contains(c);
        self.kept(3, from, |at| find(self.text, at, ends))
    }

    /// The next `://`.
    fn mark(&self, from: usize) -> usize {
        let len = self.text.len();
        self.kept(4, from, |at| {
            self.text[at..].find("://").map_or(len, |i| at + i)
        })
    }
}

/// [`value_of`] for a name and a space alone, the space at `at`.
///
/// Why: two logged values are joined by one space and look like prose. What: a
/// strong name masks to the closing quote or the line's end, prose too; an
/// authorization scheme only the next word; a weak name only a word that is
/// not plain.
/// Test: `the_shared_text_table_gives_the_listed_answers`.
fn spaced(ends: &Ends, at: usize, name: &str, strong: bool) -> Option<(usize, usize)> {
    let (text, b) = (ends.text, ends.text.as_bytes());
    let (bearer, basic) = (
        name.eq_ignore_ascii_case("bearer"),
        name.eq_ignore_ascii_case("basic"),
    );
    if source(name) || !matches!(b.get(at), Some(b' ' | b'\t')) {
        return None;
    }
    let value = find(text, at, |c| !matches!(c, ' ' | '\t'));
    if let Some(q) = quote_at(b, value) {
        let to = quote_end(b, &q);
        let inner = &text[q.from..to];
        return (strong && !marks(inner) && (!basic || holds(inner))).then_some((q.from, to));
    }
    if text[value..].starts_with(MASK) && (bearer || basic || !strong) {
        return None;
    }
    let word = &text[value..find(text, value, char::is_whitespace)];
    let to = find(text, value, token_end);
    let token = &text[value..to];
    if marks(word) || in_frame(word) {
        return None;
    }
    if strong && !bearer && !basic {
        return Some((value, ends.line(value)));
    }
    if word.contains("://") {
        return None;
    }
    if bearer || basic {
        return (bearer || holds(token)).then_some((value, to));
    }
    let short = token.len() <= 4 && token.bytes().all(|c| c.is_ascii_digit());
    let kept = token.starts_with(['(', '[']) || plain(token) || short || marks(token);
    (!kept).then_some((value, to))
}

/// Where the line ends from `from` on, or a form's next pair (`&name=`) starts before that.
///
/// Read no further than its answer, so a run of pairs stays linear.
fn pair_end(text: &str, from: usize) -> usize {
    let b = text.as_bytes();
    let name = |c: &&u8| token_byte(**c) || matches!(c, b'.' | b'%' | b'[' | b']');
    let pair = |at: usize| {
        let n = b[at + 1..].iter().take(65).take_while(name).count();
        (1..=64).contains(&n) && b.get(at + 1 + n) == Some(&b'=')
    };
    let ends = |(i, c): &(usize, u8)| *c == b'\n' || (*c == b'&' && pair(from + i));
    let end = b[from..].iter().copied().enumerate().find(ends);
    end.map_or(b.len(), |(i, _)| from + i)
}

/// The value of the secret name at `start..end` of the text, `None` when it has none.
///
/// What: `name: value` and `name=value` are masked to the closing quote or the
/// line's end, since a value may hold spaces; a weak name (key, code, access)
/// only over one word that is not plain nor a short number; after a name and a
/// space alone, [`spaced`]. A line number after a file name and the message of
/// a `TokenError:` are no values.
/// Test: `the_shared_text_table_gives_the_listed_answers`.
fn value_of(ends: &Ends, start: usize, end: usize) -> Option<(usize, usize)> {
    let (text, b) = (ends.text, ends.text.as_bytes());
    let (mut end, mut name) = (end, Cow::Borrowed(&text[start..end]));
    // A bracketed name (`card[number]`) is read whole first, then its first word alone.
    let whole = brackets(b, end);
    if whole > end {
        let full = percent_decode(&text[start..whole]);
        if class(&full).is_some() {
            (end, name) = (whole, Cow::Owned(full));
        }
    }
    let name = name.as_ref();
    let scheme = name.eq_ignore_ascii_case("bearer") || name.eq_ignore_ascii_case("basic");
    let strong = match class(name) {
        Some(Class::Weak) => false,
        Some(Class::Strong) => true,
        None if scheme => true,
        None => return None,
    };
    let mut at = end;
    for _ in 0..4 {
        at += match &b[at..] {
            [b']', ..] => 1,
            [b'%', b'5', b'd' | b'D', ..] => 3,
            _ => 0,
        };
    }
    let shut = quote_at(b, at).map(|q| q.from);
    let mark = find(text, shut.unwrap_or(at), |c| !c.is_whitespace());
    let sep = b.get(mark).copied().unwrap_or_default();
    if matches!(sep, b':' | b'=') || (sep == b',' && shut.is_some() && strong) {
        if sep == b':' {
            let digits = b[mark + 1..].iter().take(8);
            let digits = digits.take_while(|c| c.is_ascii_digit()).count();
            let word = |c: &u8| c.is_ascii_alphanumeric() || *c == b'_';
            let place = (1..=7).contains(&digits) && !b.get(mark + 1 + digits).is_some_and(word);
            let error = ["Error", "Exception", "Warning"];
            if (place && source(name)) || error.iter().any(|e| name.ends_with(e)) {
                return None;
            }
        }
        let value = find(text, mark + 1, |c| !c.is_whitespace());
        let open = quote_at(b, value);
        let from = open.as_ref().map_or(value, |q| q.from);
        let masked = text[from..].starts_with(MASK);
        // An earlier pass masked this value whole when its list goes on (`[REDACTED], ok`).
        let listed = masked && matches!(b.get(from + MASK.len()), Some(b',' | b';'));
        return match (strong, open) {
            (true, Some(q)) => Some((from, quote_end(b, &q))),
            (true, None) if listed || (shut.is_some() && masked) => None,
            (true, None) if shut.is_some() => Some((from, ends.list(from))),
            (true, None) if sep == b'=' => Some((from, ends.pair(from))),
            (true, None) => Some((from, ends.line(from))),
            (false, _) if masked => None,
            (false, open) => {
                let to = open.map_or_else(|| ends.word(from), |q| quote_end(b, &q));
                let word = text[from..to].strip_suffix(')').unwrap_or(&text[from..to]);
                let short = word.len() <= 4 && word.bytes().all(|c| c.is_ascii_digit());
                (!plain(word) && !short && ends.mark(from) >= to).then_some((from, to))
            }
        };
    }
    let value = |c: &u8| token_byte(*c) || matches!(c, b'+' | b'/' | b'=');
    match shut {
        Some(from) if strong && b.get(from).is_some_and(value) => {
            Some((from, find(text, from, token_end)))
        }
        _ => spaced(ends, shut.unwrap_or(end), name, strong),
    }
}

/// Where the value of every secret name sits.
///
/// Each name is read, those inside a value too, since the value of one can be the name of the next.
/// Test: `the_shared_text_table_gives_the_listed_answers`.
pub(crate) fn keyed_spans(text: &str) -> Vec<(usize, usize)> {
    let (b, ends) = (text.as_bytes(), Ends::new(text));
    let part = |c: &u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-');
    let (mut spans, mut at, mut last) = (Vec::new(), 0, 0);
    while let Some(start) = b[at..].iter().position(part).map(|i| at + i) {
        let end = start + b[start..].iter().take_while(|c| part(c)).count();
        at = end;
        if text[end..].starts_with("://") {
            let scheme = text[start..end].rsplit(['.', '-']).next();
            let web = ["http", "https", "ws", "wss"];
            // `redact_url` reads a web URL.
            if scheme.is_some_and(|s| web.iter().any(|w| s.eq_ignore_ascii_case(w))) {
                let link = |c: char| c.is_whitespace() || "\"'<>`\\".contains(c);
                at = find(text, end, link);
            }
            continue;
        }
        if let Some((from, to)) = value_of(&ends, start, end)
            && to > from
            && to > last
        {
            spans.push((from, to));
            last = to;
        }
    }
    spans
}
