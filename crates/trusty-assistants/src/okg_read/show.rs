//! One whole entry: its properties, body, sources and relations (#14392).
//!
//! Why: the other verbs show what an entry is and a passage of it; reading it
//! must not need the file, which a remote caller cannot open.
//! What: [`Okg::show`] answers with the front matter in file order, one piece
//! of the body and the first page of the relations as `neighbours` gives
//! them. The pieces of a body, put together, are the body.
//! Test: `super::tests::show_gives_the_whole_entry`,
//! `super::tests::a_long_body_comes_in_pieces`.

use serde::Serialize;
use serde_yaml::Value;

use super::links::Neighbour;
use super::page::{Page, check};
use super::size::{MAX_BODY, MAX_FIELD, MAX_PROPERTIES, MAX_VALUE, clip, prefix, printed_len};
use super::{CONTRACT_VERSION, Entry, Okg, OkgReadError, Skipped};

/// One front matter key.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Property {
    pub name: String,
    /// The value; the start of its text when `cut`.
    pub value: serde_json::Value,
    pub cut: bool,
}

/// One piece of the body. Offsets are bytes of its UTF-8 text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Body {
    pub text: String,
    pub from: usize,
    pub end: usize,
    pub total: usize,
    /// Whether more text follows; `next_cursor` asks for it.
    pub cut: bool,
}

/// The first page of an entry's relations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Links {
    pub total: usize,
    pub limit: usize,
    /// For `neighbours`, not for `show`.
    pub next_cursor: Option<String>,
    pub items: Vec<Neighbour>,
}

/// The answer of `show`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Shown {
    pub version: u32,
    pub command: &'static str,
    pub instance: String,
    pub entry: Entry,
    /// In file order; the first that fit in [`MAX_PROPERTIES`].
    pub properties: Vec<Property>,
    pub properties_total: usize,
    pub body: Body,
    pub links: Links,
    /// Pass back as `--cursor` for the next piece of the body.
    pub next_cursor: Option<String>,
    pub skipped: Skipped,
}

impl Okg {
    /// The entry `id`, with the piece of its body that `page.cursor` asks for
    /// and at most `page.limit` relations.
    ///
    /// Test: `super::tests::show_gives_the_whole_entry`,
    /// `super::tests::a_body_cursor_of_another_text_is_refused`.
    pub(crate) fn show(&self, id: &str, page: &Page) -> Result<Shown, OkgReadError> {
        let node = &self.nodes[self.find(id)?];
        let body = node.body.as_str();
        // The whole body enters the check, so a changed text is noticed.
        let mark = |at: usize| check(&[&self.instance, "show", id, &at.to_string()], body);
        let from = match &page.cursor {
            None => 0,
            Some(cursor) => cursor
                .split_once('.')
                .and_then(|(n, sum)| Some((n.parse::<usize>().ok()?, sum)))
                .filter(|(n, sum)| body.is_char_boundary(*n) && mark(*n) == *sum)
                .map(|(n, _)| n)
                .ok_or(OkgReadError::StaleCursor)?,
        };
        let text = prefix(&body[from..], MAX_BODY);
        let end = from + text.len();
        let cut = end < body.len();
        let first = Page {
            limit: page.limit,
            cursor: None,
        };
        let links = self.neighbours(id, &first)?;
        let (properties, properties_total) = properties(&node.front);
        Ok(Shown {
            version: CONTRACT_VERSION,
            command: "show",
            instance: self.instance.clone(),
            entry: node.entry.clone(),
            properties,
            properties_total,
            body: Body {
                text: text.to_string(),
                from,
                end,
                total: body.len(),
                cut,
            },
            links: Links {
                total: links.total,
                limit: links.limit,
                next_cursor: links.next_cursor,
                items: links.items,
            },
            next_cursor: cut.then(|| format!("{end}.{}", mark(end))),
            skipped: self.skipped.clone(),
        })
    }
}

/// The front matter keys in file order that fit, and how many there are.
/// Test: `super::tests::large_properties_are_cut_and_counted`.
fn properties(front: &Value) -> (Vec<Property>, usize) {
    let Value::Mapping(map) = front else {
        return (Vec::new(), 0);
    };
    let (mut out, mut bytes) = (Vec::new(), 0);
    for (key, value) in map {
        let one = property(key, value);
        bytes += printed_len(&one) + 1;
        if bytes > MAX_PROPERTIES {
            break;
        }
        out.push(one);
    }
    (out, map.len())
}

fn property(key: &Value, value: &Value) -> Property {
    let value = json(value);
    // The two quotes of a string are not part of its text.
    let cut = printed_len(&value) > MAX_VALUE + 2;
    let value = if cut {
        let text = value.as_str().map(str::to_string);
        clip(&text.unwrap_or_else(|| value.to_string()), MAX_VALUE).into()
    } else {
        value
    };
    Property {
        name: clip(&key_text(key), MAX_FIELD),
        value,
        cut,
    }
}

/// `value` as JSON; what JSON has no form for (`.nan`, `.inf`, a key that is
/// no string) as its YAML text.
/// Test: `super::tests::a_property_has_the_value_of_the_file`.
fn json(value: &Value) -> serde_json::Value {
    match value {
        Value::Number(n) if !n.is_finite() => n.to_string().into(),
        Value::Sequence(list) => list.iter().map(json).collect(),
        Value::Mapping(map) => map.iter().map(|(k, v)| (key_text(k), json(v))).collect(),
        Value::Tagged(t) => [(t.tag.to_string(), json(&t.value))].into_iter().collect(),
        plain => serde_json::to_value(plain).unwrap_or_default(),
    }
}

fn key_text(key: &Value) -> String {
    key.as_str().map_or_else(
        || {
            let yaml = serde_yaml::to_string(key).unwrap_or_default();
            yaml.trim_end().to_string()
        },
        str::to_string,
    )
}
