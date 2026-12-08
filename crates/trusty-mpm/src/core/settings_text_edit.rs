//! Remove object members from a settings file's JSON text, keeping every other
//! byte (#12077).
//!
//! Why: #12077 criterion e — when a cleanup takes one of tm's keys out of an
//! operator's settings file, the operator's other keys keep their order and the
//! file keeps its final-newline state. `preserve_order` is off for this crate,
//! so a parse and re-serialise sorts the keys and drops the newline.
//! What: [`rewrite_to`] turns the original text into text whose value is the
//! wanted one, by deleting the byte span of each object member the wanted
//! value lacks. It handles removals only, and re-parses its output: anything
//! else, or output that does not equal the wanted value, is refused.
//! Test: `settings_text_edit_tests.rs`.

use serde_json::Value;

/// One object member's byte span in the text.
struct Member {
    key: String,
    start: usize,
    value_start: usize,
    value_end: usize,
}

/// Rewrite `text` so it parses to `want`, deleting only removed members.
///
/// Why: see the module doc.
/// What: `want` must equal `text`'s value with zero or more object members
/// removed, at any depth. Each removed member's key, value and one separating
/// comma go; the whitespace before the member stays, so a pretty file keeps
/// its indentation and a compact one stays compact. An object left with no
/// member becomes `{}`. Bytes outside the edited spans, the final newline
/// included, are unchanged.
///
/// # Errors
///
/// A message when `text` is not JSON, when `want` is not a removal-only
/// change, or when the edited text does not parse to `want` (for example a
/// file with duplicate keys); the caller then writes nothing.
///
/// Test: `a_top_level_member_goes_and_every_other_byte_stays_12077`,
/// `a_nested_member_and_an_emptied_object_go_12077`,
/// `a_change_that_is_not_a_removal_is_refused_12077`,
/// `duplicate_keys_are_refused_12077`.
pub fn rewrite_to(text: &str, want: &Value) -> Result<String, String> {
    let have: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    let mut paths = Vec::new();
    if !removed_paths(&have, want, &mut Vec::new(), &mut paths) {
        return Err("the change is not a removal of object members".to_owned());
    }
    let mut out = text.to_owned();
    for path in &paths {
        out = remove_member(&out, path)
            .ok_or_else(|| format!("cannot locate `{}` in the text", path.join(".")))?;
    }
    match serde_json::from_str::<Value>(&out) {
        Ok(got) if &got == want => Ok(out),
        _ => Err("the edited text does not parse to the wanted value".to_owned()),
    }
}

/// Collect into `out` the path of each member `have` holds and `want` lacks;
/// `false` when `want` differs from `have` in any other way.
fn removed_paths(
    have: &Value,
    want: &Value,
    at: &mut Vec<String>,
    out: &mut Vec<Vec<String>>,
) -> bool {
    let (Value::Object(have), Value::Object(want)) = (have, want) else {
        return have == want;
    };
    if want.keys().any(|k| !have.contains_key(k)) {
        return false;
    }
    for (key, value) in have {
        at.push(key.clone());
        let ok = match want.get(key) {
            None => {
                out.push(at.clone());
                true
            }
            Some(wanted) => wanted == value || removed_paths(value, wanted, at, out),
        };
        at.pop();
        if !ok {
            return false;
        }
    }
    true
}

/// `text` without the member at `path`; `None` when it cannot be found.
fn remove_member(text: &str, path: &[String]) -> Option<String> {
    let bytes = text.as_bytes();
    let (last, parents) = path.split_last()?;
    let mut open = skip_ws(bytes, 0);
    for key in parents {
        let (members, _) = members(text, open)?;
        open = members.iter().find(|m| &m.key == key)?.value_start;
    }
    let (members, close) = members(text, open)?;
    let at = members.iter().position(|m| &m.key == last)?;
    let (from, to) = match (at.checked_sub(1), members.get(at + 1)) {
        // Up to the next key: its leading whitespace goes, ours stays.
        (_, Some(next)) => (members[at].start, next.start),
        // The last member: from the end of the previous value.
        (Some(prev), None) => (members[prev].value_end, members[at].value_end),
        // The only member: the object becomes `{}`.
        (None, None) => (open + 1, close),
    };
    Some(format!("{}{}", &text[..from], &text[to..]))
}

/// The members of the object whose `{` is at `open`, and the index of its `}`.
fn members(text: &str, open: usize) -> Option<(Vec<Member>, usize)> {
    let bytes = text.as_bytes();
    if bytes.get(open) != Some(&b'{') {
        return None;
    }
    let mut out = Vec::new();
    let mut i = skip_ws(bytes, open + 1);
    if bytes.get(i) == Some(&b'}') {
        return Some((out, i));
    }
    loop {
        if bytes.get(i) != Some(&b'"') {
            return None;
        }
        let key_end = string_end(bytes, i)?;
        let key: String = serde_json::from_str(&text[i..key_end]).ok()?;
        let colon = skip_ws(bytes, key_end);
        if bytes.get(colon) != Some(&b':') {
            return None;
        }
        let value_start = skip_ws(bytes, colon + 1);
        let value_end = value_end(bytes, value_start)?;
        out.push(Member {
            key,
            start: i,
            value_start,
            value_end,
        });
        i = skip_ws(bytes, value_end);
        match bytes.get(i)? {
            b',' => i = skip_ws(bytes, i + 1),
            b'}' => return Some((out, i)),
            _ => return None,
        }
    }
}

/// The index of the first non-whitespace byte at or after `i`.
fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while bytes
        .get(i)
        .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
    {
        i += 1;
    }
    i
}

/// The index just past the string whose opening quote is at `i`.
fn string_end(bytes: &[u8], mut i: usize) -> Option<usize> {
    i += 1;
    while let Some(b) = bytes.get(i) {
        match b {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

/// The index just past the JSON value that starts at `i`.
fn value_end(bytes: &[u8], i: usize) -> Option<usize> {
    match bytes.get(i)? {
        b'"' => string_end(bytes, i),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut j = i;
            while let Some(b) = bytes.get(j) {
                match b {
                    b'"' => {
                        j = string_end(bytes, j)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth = depth.checked_sub(1)?;
                        if depth == 0 {
                            return Some(j + 1);
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            None
        }
        _ => {
            let mut j = i;
            while bytes
                .get(j)
                .is_some_and(|b| !matches!(b, b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r'))
            {
                j += 1;
            }
            (j > i).then_some(j)
        }
    }
}

#[cfg(test)]
#[path = "settings_text_edit_tests.rs"]
mod tests;
