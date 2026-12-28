//! Text output for the `search_verbs` subcommands (#11625).
//!
//! Why: kept apart from the request builders so each file stays small.
//! What: [`render`] prints one line per hit; a body in an unexpected shape is
//! printed as pretty JSON rather than dropped.
//! Test: `render_lines_cover_each_verb_shape`.

use serde_json::Value;

use super::search_verbs::SearchVerb;

/// Print `body`, the result of `verb`, as text.
pub(crate) fn render(verb: &SearchVerb, body: &Value) {
    match lines(verb, body) {
        Some(lines) if lines.is_empty() => println!("(no matches)"),
        Some(lines) => lines.iter().for_each(|l| println!("{l}")),
        None => println!(
            "{}",
            serde_json::to_string_pretty(body).unwrap_or_else(|_| body.to_string())
        ),
    }
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("?")
}

fn n(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn f(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

/// A match's context lines under `key`; absent reads as none.
fn context<'a>(m: &'a Value, key: &str) -> Vec<&'a str> {
    m.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// The text lines for `body`, or `None` when it has no shape this knows.
pub(crate) fn lines(verb: &SearchVerb, body: &Value) -> Option<Vec<String>> {
    match verb {
        SearchVerb::CallChain { .. } => body.as_str().map(|t| vec![t.to_string()]),
        SearchVerb::Similar { .. } => {
            let rows = body.get("results")?.as_array()?;
            Some(
                rows.iter()
                    .map(|r| {
                        format!(
                            "{}:{}-{}  (score: {:.3})",
                            s(r, "file"),
                            n(r, "start_line"),
                            n(r, "end_line"),
                            f(r, "score")
                        )
                    })
                    .collect(),
            )
        }
        SearchVerb::Grep(g) => {
            let rows = body.get("matches")?.as_array()?;
            let mut out: Vec<String> = Vec::new();
            for m in rows {
                let tag = m
                    .get("index_id")
                    .and_then(Value::as_str)
                    .map(|id| format!("[{id}] "))
                    .unwrap_or_default();
                let file = s(m, "file");
                if g.files_with_matches {
                    out.push(format!("{tag}{file}"));
                    continue;
                }
                // #11625: ripgrep-style context, `file-N-text` around `file:N:text`.
                let line = n(m, "line");
                let before = context(m, "context_before");
                let first = line.saturating_sub(before.len() as u64);
                for (i, t) in before.iter().enumerate() {
                    out.push(format!("{tag}{file}-{}-{t}", first + i as u64));
                }
                out.push(format!("{tag}{file}:{line}:{}", s(m, "text")));
                for (i, t) in context(m, "context_after").iter().enumerate() {
                    out.push(format!("{tag}{file}-{}-{t}", line + 1 + i as u64));
                }
            }
            if body.get("truncated").and_then(Value::as_bool) == Some(true) {
                out.push(format!("(truncated at {} matches)", rows.len()));
            }
            // #14545: a parked index was not read; "no match" is not the answer.
            let unread = n(body, "cold_indexes_skipped");
            if unread > 0 {
                out.push(format!("({unread} unloaded index(es) not searched)"));
            }
            Some(out)
        }
        SearchVerb::Typeahead { .. } => {
            let rows = body.get("hits")?.as_array()?;
            Some(
                rows.iter()
                    .map(|h| {
                        format!(
                            "{}  {}:{}  ({}, {:.3})",
                            s(h, "label"),
                            s(h, "path"),
                            n(h, "start_line"),
                            s(h, "source"),
                            f(h, "score")
                        )
                    })
                    .collect(),
            )
        }
    }
}
