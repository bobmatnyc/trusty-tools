//! Diff mode of `computer_read`: only what changed since the grant's last read.
//!
//! Why: re-reading the whole AX tree each step costs the agent tokens
//! (#13168). cua-driver 0.23.2 mints element tokens per snapshot
//! (`s<snapshot>:<index>`) and a new snapshot of a window makes the old ones
//! stale, so a diff that left unchanged elements out would leave the agent
//! holding dead tokens.
//! What: a read naming `diff: true` is compared, after the menu-bar strip,
//! with the grant's previous read ([`Base`]). Elements match on their content
//! and ancestor chain, never on token or index; tree lines match with the
//! index tag removed. The reply lists the added and removed elements and
//! lines and a count of unchanged elements. An unchanged element keeps the
//! token the agent already holds: [`Inner::ax_remap`] maps it to the newest
//! driver token at call time, only while that token is in the broker's last
//! redacted snapshot. With no baseline the read is a full one, marked
//! `diff.baseline: false`.
//! Test: `tests/ax_diff.rs`.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

use crate::broker::Inner;
use crate::launcher::Launcher;
use crate::policy::{PolicyError, Scope};
use crate::pyvalue::splitlines;

/// The `computer_read` argument that asks for a diff.
pub const DIFF_ARG: &str = "diff";

/// Element fields that change between snapshots without the element changing.
const VOLATILE: [&str; 3] = ["element_token", "element_index", "parent_index"];

/// Fields of the structured part a diff reply leaves out (the diff replaces them).
const FULL_ONLY: [&str; 4] = ["elements", "tree_markdown", "snapshot_id", "_note"];

/// Ancestors followed for an element's chain; deeper ones are ignored.
const MAX_ANCESTORS: usize = 64;

/// One element of a read as the agent saw it.
#[derive(Debug, Clone)]
struct Row {
    /// Ancestor chain plus content, without [`VOLATILE`] fields.
    sig: String,
    /// The token the agent holds for this element.
    token: String,
    /// The redacted element.
    element: Value,
}

/// The grant's previous read, the baseline of the next diff.
#[derive(Debug, Clone, Default)]
pub(crate) struct Base {
    window: (u32, u64),
    rows: Vec<Row>,
    lines: Vec<String>,
    /// Agent token -> driver token of the snapshot this read took.
    alias: HashMap<String, String>,
}

/// #13168: `diff` is a boolean or absent; the driver never sees it.
///
/// Test: `diff_that_is_not_a_boolean_is_refused`.
pub fn diff_arg(args: &Map<String, Value>, _: &Scope) -> Result<(), PolicyError> {
    match args.get(DIFF_ARG) {
        None | Some(Value::Bool(_)) => Ok(()),
        Some(_) => Err(PolicyError {
            code: "bad_args",
            detail: "diff must be true or false".to_owned(),
        }),
    }
}

/// True when the read asks for a diff.
pub fn requested(args: &Map<String, Value>) -> bool {
    args.get(DIFF_ARG) == Some(&Value::Bool(true))
}

/// A tree line without its `[N] ` element index tag, which shifts between reads.
fn index_free(line: &str) -> String {
    let body = line.trim_start_matches(' ');
    let pad = &line[..line.len() - body.len()];
    let Some(rest) = body.strip_prefix("- [") else {
        return line.to_owned();
    };
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    match rest[digits..].strip_prefix("] ") {
        Some(tail) if digits > 0 => format!("{pad}- {tail}"),
        _ => line.to_owned(),
    }
}

/// The element's content without [`VOLATILE`] fields.
fn content(element: &Value) -> String {
    let mut e = element.clone();
    if let Some(obj) = e.as_object_mut() {
        for k in VOLATILE {
            obj.remove(k);
        }
    }
    e.to_string()
}

/// One signature per element: its ancestors' role and label, then its content.
fn signatures(elements: &[Value]) -> Vec<String> {
    let by_index: HashMap<String, &Value> = elements
        .iter()
        .map(|e| (e["element_index"].to_string(), e))
        .collect();
    elements
        .iter()
        .map(|e| {
            let mut chain = Vec::new();
            let mut seen = HashSet::new();
            let mut parent = e.get("parent_index").filter(|p| !p.is_null());
            while let Some(p) = parent.map(Value::to_string) {
                let Some(up) = by_index.get(&p).filter(|_| seen.insert(p.clone())) else {
                    break;
                };
                if chain.len() == MAX_ANCESTORS {
                    break;
                }
                chain.push(format!("{}{}", up["role"], up["label"]));
                parent = up.get("parent_index").filter(|p| !p.is_null());
            }
            chain.reverse();
            format!("{}|{}", chain.join("/"), content(e))
        })
        .collect()
}

/// The token string of an element (Python `str()` of a non-string token).
fn token_of(element: &Value) -> String {
    match &element["element_token"] {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Lines of `b` not matched one-for-one by a line of `a`, compared index-free.
fn unmatched(a: &[String], b: &[String]) -> Vec<String> {
    let mut pool: HashMap<String, usize> = HashMap::new();
    for line in a {
        *pool.entry(index_free(line)).or_default() += 1;
    }
    b.iter()
        .filter(|line| match pool.get_mut(&index_free(line)) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        })
        .cloned()
        .collect()
}

/// The diff of `rows` against `base`, and the next baseline's rows and aliases.
///
/// An element is unchanged only when its signature occurs exactly once in the
/// base and once in this read, and both tokens are non-empty (#13168: a
/// repeated signature, such as one Delete button per list row, cannot say
/// which row is which). Every other element is added with its driver token,
/// and its base row removed with the held token, which then has no alias.
/// `None` when two elements would show the agent one token (a held token
/// that is also another element's driver token).
/// Test: `repeated_element_is_never_paired_by_position`,
/// `held_token_reused_by_a_new_element_gives_a_full_read`, `empty_held_token_is_added_not_aliased`.
fn compare(base: &Base, rows: Vec<Row>) -> Option<(Value, Vec<Row>, HashMap<String, String>)> {
    let mut seen: HashMap<String, (usize, Option<usize>)> = HashMap::new();
    for (i, row) in base.rows.iter().enumerate() {
        let entry = seen.entry(row.sig.clone()).or_insert((0, None));
        entry.1 = (entry.0 == 0).then_some(i);
        entry.0 += 1;
    }
    let mut in_read: HashMap<&str, usize> = HashMap::new();
    for row in &rows {
        *in_read.entry(row.sig.as_str()).or_default() += 1;
    }
    let pairs: Vec<Option<usize>> = rows
        .iter()
        .map(|row| match seen.get(&row.sig) {
            Some((1, Some(i))) if in_read[row.sig.as_str()] == 1 => Some(*i),
            _ => None,
        })
        .map(|i| i.filter(|i| !base.rows[*i].token.is_empty()))
        .collect();
    let mut used = vec![false; base.rows.len()];
    let (mut added, mut alias, mut next) = (Vec::new(), HashMap::new(), Vec::new());
    for (mut row, pair) in rows.into_iter().zip(pairs) {
        match pair.filter(|_| !row.token.is_empty()) {
            Some(i) => {
                used[i] = true;
                let held = base.rows[i].token.clone();
                if held != row.token {
                    alias.insert(held.clone(), row.token.clone());
                }
                row.token = held;
            }
            None => added.push(row.element.clone()),
        }
        next.push(row);
    }
    let mut held = HashSet::new();
    if !next
        .iter()
        .all(|r| r.token.is_empty() || held.insert(&r.token))
    {
        return None;
    }
    let removed: Vec<Value> = base
        .rows
        .iter()
        .zip(&used)
        .filter(|(_, used)| !**used)
        .map(|(r, _)| {
            json!({"role": r.element["role"], "label": r.element["label"], "element_token": r.token})
        })
        .collect();
    let unchanged = used.iter().filter(|u| **u).count();
    let diff =
        json!({"baseline": true, "added": added, "removed": removed, "unchanged": unchanged});
    Some((diff, next, alias))
}

impl<L: Launcher> Inner<L> {
    /// Record this read as the grant's baseline and, when asked, answer a diff.
    ///
    /// Why: see the module doc; the baseline is what the agent last received.
    /// What: `result` is a redacted `get_window_state` result. A full read
    /// stores it as is. A diff read with a baseline for this window replaces
    /// `result` with the diff (no element list, no tree, one summary text
    /// part); without one it stays full and gains `diff.baseline: false`.
    /// Returns the audit summary (counts only), `null` for a plain read.
    /// Postcondition: every element and line in a diff reply comes from the
    /// redacted result; the stored baseline holds the tokens the agent holds.
    /// Test: `diff_read_lists_only_what_changed`, `first_diff_read_is_a_full_read`,
    /// `diff_never_shows_the_menu_bar`.
    pub(crate) fn ax_read(
        &mut self,
        grant_id: &str,
        key: Option<(u32, u64)>,
        diff: bool,
        result: &mut Value,
        now: f64,
    ) -> Value {
        let grants = &self.grants;
        self.ax_bases.retain(|g, _| grants.live(g, now).is_ok());
        let (Some(window), Some(sc)) = (key, result["structuredContent"].as_object_mut()) else {
            self.ax_bases.remove(grant_id);
            return Value::Null;
        };
        let elements = sc
            .get("elements")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let rows: Vec<Row> = signatures(&elements)
            .into_iter()
            .zip(elements)
            .map(|(sig, element)| Row {
                sig,
                token: token_of(&element),
                element,
            })
            .collect();
        let tree = sc
            .get("tree_markdown")
            .and_then(Value::as_str)
            .unwrap_or("");
        let lines: Vec<String> = splitlines(tree).into_iter().map(str::to_owned).collect();
        let base = self.ax_bases.get(grant_id).filter(|b| b.window == window);
        let compared = base
            .filter(|_| diff)
            .and_then(|b| Some((compare(b, rows.clone())?, b)));
        let Some(((mut out, rows, alias), base)) = compared else {
            let full = Base {
                window,
                rows,
                lines,
                alias: HashMap::new(),
            };
            self.ax_bases.insert(grant_id.to_owned(), full);
            if !diff {
                return Value::Null;
            }
            sc.insert("diff".into(), json!({"baseline": false}));
            return json!({"baseline": false});
        };
        let lines_added = unmatched(&base.lines, &lines);
        let lines_removed = unmatched(&lines, &base.lines);
        out["lines_added"] = json!(lines_added);
        out["lines_removed"] = json!(lines_removed);
        let counts = ["added", "removed"].map(|k| out[k].as_array().map_or(0, Vec::len));
        let summary = format!(
            "AX diff since the last read: {} elements added, {} removed, {} unchanged; {} lines added, {} removed",
            counts[0],
            counts[1],
            out["unchanged"],
            lines_added.len(),
            lines_removed.len()
        );
        let audit = json!({"baseline": true, "added": counts[0], "removed": counts[1],
            "unchanged": out["unchanged"], "lines_added": lines_added.len(),
            "lines_removed": lines_removed.len()});
        for k in FULL_ONLY {
            sc.remove(k);
        }
        sc.insert("diff".into(), out);
        result["content"] = json!([{"type": "text", "text": summary}]);
        let next = Base {
            window,
            rows,
            lines,
            alias,
        };
        self.ax_bases.insert(grant_id.to_owned(), next);
        audit
    }

    /// Point a held token of an unchanged element at the newest driver token.
    ///
    /// Why: the driver refuses a token of a superseded snapshot, and a diff
    /// read gives the agent no new token for an element that did not change.
    /// What: when `args` names an `element_token` the grant's last diff read
    /// aliased, and the alias target is in the broker's last redacted snapshot
    /// of the window, the token is replaced by the target. True when replaced.
    /// A snapshot taken since (a click's read-back) has other tokens, so the
    /// alias then no longer applies and the token gate refuses the old token.
    /// Test: `held_token_of_unchanged_element_still_clicks` (the refusal too).
    pub(crate) fn ax_remap(
        &self,
        grant_id: &str,
        key: Option<(u32, u64)>,
        args: &mut Map<String, Value>,
    ) -> bool {
        let (Some(window), Some(held)) = (key, args.get("element_token").and_then(Value::as_str))
        else {
            return false;
        };
        let target = self
            .ax_bases
            .get(grant_id)
            .filter(|b| b.window == window)
            .and_then(|b| b.alias.get(held))
            .filter(|t| self.snaps.get(&window).is_some_and(|s| s.0.contains(*t)))
            .cloned();
        let Some(target) = target else {
            return false;
        };
        args.insert("element_token".into(), Value::String(target));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_free_drops_only_the_index_tag() {
        assert_eq!(
            index_free("  - [12] AXButton \"Go\""),
            "  - AXButton \"Go\""
        );
        assert_eq!(
            index_free("  - AXStaticText = \"x\""),
            "  - AXStaticText = \"x\""
        );
        assert_eq!(index_free("- [] AXButton"), "- [] AXButton");
    }

    #[test]
    fn signature_ignores_token_and_index_but_not_ancestors() {
        let a = [
            json!({"element_index": 0, "role": "AXWindow", "label": "w", "element_token": "s1:0"}),
            json!({"element_index": 1, "role": "AXButton", "label": "Go", "parent_index": 0, "element_token": "s1:1"}),
        ];
        let b = [
            json!({"element_index": 0, "role": "AXWindow", "label": "w", "element_token": "s2:0"}),
            json!({"element_index": 5, "role": "AXGroup", "label": "g", "parent_index": 0, "element_token": "s2:5"}),
            json!({"element_index": 7, "role": "AXButton", "label": "Go", "parent_index": 0, "element_token": "s2:7"}),
            json!({"element_index": 8, "role": "AXButton", "label": "Go", "parent_index": 5, "element_token": "s2:8"}),
        ];
        let (sa, sb) = (signatures(&a), signatures(&b));
        assert_eq!(sa[0], sb[0]);
        assert_eq!(sa[1], sb[2]);
        assert_ne!(sa[1], sb[3]);
    }

    #[test]
    fn empty_held_token_is_added_not_aliased() {
        let row = |token: &str| Row {
            sig: "s".into(),
            token: token.into(),
            element: json!({"role": "AXButton", "element_token": token}),
        };
        let base = Base {
            rows: vec![row("")],
            ..Base::default()
        };
        let (diff, next, alias) = compare(&base, vec![row("t1")]).expect("a diff");
        assert!(alias.is_empty(), "{alias:?}");
        assert_eq!(diff["added"].as_array().map(Vec::len), Some(1), "{diff}");
        assert_eq!(next[0].token, "t1");
    }

    #[test]
    fn parent_cycle_ends_the_chain() {
        let cyc = [
            json!({"element_index": 0, "role": "A", "parent_index": 1}),
            json!({"element_index": 1, "role": "B", "parent_index": 0}),
        ];
        assert_eq!(signatures(&cyc).len(), 2);
    }
}
