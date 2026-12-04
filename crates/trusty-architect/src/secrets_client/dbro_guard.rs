//! `db-ro.py`'s input guards and its `csv.reader` (#12295 W3f-1).
//!
//! Why: the statement guard is the first of the script's three read-only
//! layers (guard, `PGOPTIONS`, `BEGIN READ ONLY`); it must refuse exactly
//! what the script refuses, before any secret is read.
//! What: [`check_statement`] is `check_statement` with `FORBIDDEN_WORDS`
//! matched by hand (no regex crate): a `\b`-bounded keyword, or `for` + one
//! of the lock clauses, searched leftmost over the text with string
//! literals blanked. [`check_key`] / [`check_env_name`] are the name checks;
//! [`csv_rows`] is `csv.reader` in the default dialect.
//! Test: the `refusals` and `allowed-literals` goldens,
//! `statement_guard_refuses_writes`.

use super::dbro::DbRoError;
use crate::pystr::{is_space, is_word, strip};

const WORDS: [&str; 31] = [
    "insert",
    "update",
    "delete",
    "merge",
    "truncate",
    "drop",
    "alter",
    "create",
    "grant",
    "revoke",
    "copy",
    "call",
    "do",
    "vacuum",
    "analyze",
    "into",
    "lock",
    "listen",
    "notify",
    "set",
    "reset",
    "begin",
    "commit",
    "rollback",
    "savepoint",
    "prepare",
    "execute",
    "refresh",
    "reindex",
    "cluster",
    "comment",
];

/// `'(?:[^']|'')*'` replaced by `''` (re.sub, leftmost, greedy with backtrack).
fn blank_literals(s: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == '\'' {
            let (mut j, mut last_pair) = (i + 1, None);
            let end = loop {
                match s.get(j) {
                    None => break last_pair,
                    Some('\'') if s.get(j + 1) == Some(&'\'') => {
                        last_pair = Some(j);
                        j += 2;
                    }
                    Some('\'') => break Some(j),
                    Some(_) => j += 1,
                }
            };
            if let Some(e) = end {
                out.extend(['\'', '\'']);
                i = e + 1;
                continue;
            }
        }
        out.push(s[i]);
        i += 1;
    }
    out
}

fn at_ci(t: &[char], i: usize, w: &str) -> Option<usize> {
    let mut k = i;
    for c in w.chars() {
        if t.get(k).map(char::to_ascii_lowercase) != Some(c) {
            return None;
        }
        k += 1;
    }
    Some(k)
}

fn spaces(t: &[char], i: usize) -> Option<usize> {
    let mut k = i;
    while t.get(k).copied().is_some_and(is_space) {
        k += 1;
    }
    (k > i).then_some(k)
}

fn boundary(t: &[char], k: usize) -> bool {
    !t.get(k).copied().is_some_and(is_word)
}

/// `for\s+(update|share|no\s+key\s+update|key\s+share)\b` from `i`.
fn lock_clause(t: &[char], i: usize) -> Option<usize> {
    let k = spaces(t, at_ci(t, i, "for")?)?;
    let seqs: [&[&str]; 4] = [
        &["update"],
        &["share"],
        &["no", "key", "update"],
        &["key", "share"],
    ];
    for seq in seqs {
        let mut k2 = Some(k);
        for (n, w) in seq.iter().enumerate() {
            k2 = k2.and_then(|p| if n > 0 { spaces(t, p) } else { Some(p) });
            k2 = k2.and_then(|p| at_ci(t, p, w));
        }
        if let Some(e) = k2.filter(|e| boundary(t, *e)) {
            return Some(e);
        }
    }
    None
}

/// `FORBIDDEN_WORDS.search(text)`: the first match, lowercased.
fn forbidden(t: &[char]) -> Option<String> {
    for i in 0..t.len() {
        if i > 0 && is_word(t[i - 1]) {
            continue;
        }
        let hit = WORDS
            .iter()
            .find_map(|w| at_ci(t, i, w).filter(|e| boundary(t, *e)))
            .or_else(|| lock_clause(t, i));
        if let Some(e) = hit {
            return Some(t[i..e].iter().collect::<String>().to_lowercase());
        }
    }
    None
}

/// Why: `check_statement`; refuses before any source is read.
/// What: one statement (no `;` inside), no comment or backslash, first word
/// SELECT / SHOW / EXPLAIN / WITH; SHOW passes as is; EXPLAIN ANALYZE and any
/// forbidden word outside a string literal refuse.
/// Test: `statement_guard_refuses_writes` and the `refusals` golden.
pub(crate) fn check_statement(sql: &str) -> Result<String, DbRoError> {
    let r = |m: &str| Err(DbRoError::new(m));
    if strip(sql).is_empty() {
        return r("refused: empty statement");
    }
    let s = strip(strip(sql).trim_end_matches(';')).to_owned();
    if s.contains(';') {
        return r("refused: one statement per call");
    }
    if s.contains('\\') || s.contains("--") || s.contains("/*") || s.contains('\0') {
        return r("refused: comments and backslash commands are not allowed");
    }
    let first = s
        .split(is_space)
        .find(|w| !w.is_empty())
        .unwrap_or("")
        .to_lowercase();
    if !matches!(first.as_str(), "select" | "show" | "explain" | "with") {
        return r("refused: only SELECT, SHOW, EXPLAIN and WITH ... SELECT are allowed");
    }
    if first == "show" {
        return Ok(s);
    }
    let chars: Vec<char> = s.chars().collect();
    let analyze = (0..chars.len()).any(|i| {
        (i == 0 || !is_word(chars[i - 1]))
            && at_ci(&chars, i, "analyze").is_some_and(|e| boundary(&chars, e))
    });
    if first == "explain" && analyze {
        return r("refused: EXPLAIN ANALYZE executes the statement");
    }
    let body = if first == "explain" {
        &chars[7..]
    } else {
        &chars[..]
    };
    if let Some(bad) = forbidden(&blank_literals(body)) {
        return Err(DbRoError::new(&format!(
            "refused: '{bad}' is not allowed in a read-only statement"
        )));
    }
    Ok(s)
}

/// `_check_key`: `[A-Za-z0-9][A-Za-z0-9_.-]{0,255}`.
pub(crate) fn check_key(key: &str) -> Result<(), DbRoError> {
    let ok = key.len() <= 256
        && key.starts_with(|c: char| c.is_ascii_alphanumeric())
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if ok {
        Ok(())
    } else {
        Err(DbRoError::new(
            "key must be 1-256 of [A-Za-z0-9_.-], starting with a letter or digit",
        ))
    }
}

/// `check_env_name`: `[A-Z][A-Z0-9_]{0,63}`.
pub(crate) fn check_env_name(name: Option<&str>) -> Result<(), DbRoError> {
    let ok = name.is_some_and(|n| {
        n.len() <= 64
            && n.starts_with(|c: char| c.is_ascii_uppercase())
            && n.chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    });
    if ok {
        Ok(())
    } else {
        Err(DbRoError::new(
            "--env-var must match ^[A-Z][A-Z0-9_]{0,63}$",
        ))
    }
}

/// `list(csv.reader(io.StringIO(text)))`, default dialect: `,`, `"` doubled
/// inside quotes, a quote mid-field kept, a blank line read as `[]`.
pub(crate) fn csv_rows(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let (mut row, mut field) = (Vec::new(), String::new());
    let (mut quoted, mut in_q, mut started) = (false, false, false);
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        if in_q {
            if c == '"' {
                if it.peek() == Some(&'"') {
                    it.next();
                    field.push('"');
                } else {
                    in_q = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            ',' => {
                row.push(std::mem::take(&mut field));
                (quoted, started) = (false, true);
            }
            '\r' | '\n' => {
                if c == '\r' && it.peek() == Some(&'\n') {
                    it.next();
                }
                if started || quoted || !field.is_empty() {
                    row.push(std::mem::take(&mut field));
                }
                rows.push(std::mem::take(&mut row));
                (quoted, started) = (false, false);
            }
            '"' if field.is_empty() && !quoted => (quoted, in_q) = (true, true),
            _ => field.push(c),
        }
    }
    if started || quoted || !field.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: the guard is the first read-only layer.
    /// What: writes, lock clauses and literals.
    /// Test: this test.
    #[test]
    fn statement_guard_refuses_writes() {
        assert!(check_statement("select * from t for  no key update").is_err());
        assert!(check_statement("select 'drop' as w").is_ok());
        assert!(check_statement("select updated_at from t").is_ok());
        assert!(check_statement("with x as (select 1) delete from t").is_err());
        assert_eq!(
            csv_rows("a,\"b,\"\"c\"\"\"\n\nx\n"),
            vec![
                vec!["a".to_owned(), "b,\"c\"".to_owned()],
                vec![],
                vec!["x".to_owned()]
            ]
        );
    }
}
