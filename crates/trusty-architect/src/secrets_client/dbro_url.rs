//! `db-ro.py`'s URL handling: `parse_url`, `secret_values`, `_scrub`,
//! `child_env` and `exec_url`, with the `urllib.parse` pieces they use
//! (#12295 W3f-1).
//!
//! Why: the credential travels only inside the connection URL; every split,
//! rewrite and scrub of it must match the script, or a value could escape
//! the scrub or the read-only option could be lost.
//! What: [`Parts`] is `parse_url`'s dict; [`exec_url`] rewrites the host and
//! merges the read-only option; [`scrub`] replaces each value, longest first.
//! The `urlsplit`, `unquote`, `quote(safe="")`, `parse_qsl` and `urlencode`
//! subsets follow CPython 3.14 for the inputs a postgres URL takes.
//! Test: `dbro_goldens_replay_against_the_port`, `url_parts_match_urllib`.

use super::dbro::DbRoError;

/// The redaction marker (`REDACTED`).
pub(crate) const REDACTED: &str = "[redacted]";
/// The read-only option (`RO_OPTION`).
pub(crate) const RO_OPTION: &str = "-c default_transaction_read_only=on";
/// `STATEMENT_TIMEOUT_MS`.
pub(crate) const STATEMENT_TIMEOUT_MS: u32 = 15000;

/// `urlsplit`'s five parts.
struct Split {
    scheme: String,
    netloc: String,
    path: String,
    query: String,
    fragment: String,
}

fn is_scheme_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')
}

/// `urlsplit` (no `allow_fragments` change): scheme lowercased, netloc after `//`.
fn urlsplit(url: &str) -> Split {
    let url: String = url
        .trim_start_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let mut rest = url.as_str();
    let mut scheme = String::new();
    if let Some(i) = rest.find(':')
        && i > 0
        && rest[..i].starts_with(|c: char| c.is_ascii_alphabetic())
        && rest[..i].chars().all(is_scheme_char)
    {
        scheme = rest[..i].to_ascii_lowercase();
        rest = &rest[i + 1..];
    }
    let mut netloc = String::new();
    if let Some(r) = rest.strip_prefix("//") {
        let end = r.find(['/', '?', '#']).unwrap_or(r.len());
        netloc = r[..end].to_owned();
        rest = &r[end..];
    }
    let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    Split {
        scheme,
        netloc,
        path: path.to_owned(),
        query: query.to_owned(),
        fragment: fragment.to_owned(),
    }
}

/// `unquote`: `%XX` runs decoded as UTF-8 with replacement.
pub(crate) fn unquote(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| char::from(c).to_digit(16);
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(u8::try_from(h * 16 + l).unwrap_or(b'?'));
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `quote(s, safe="")`: everything but `A-Za-z0-9_.-~` percent-encoded (UTF-8).
pub(crate) fn quote(s: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `parse_qsl(q, keep_blank_values=True)`: `&`-separated, `+` is a space.
fn parse_qsl(q: &str) -> Vec<(String, String)> {
    let dec = |s: &str| unquote(&s.replace('+', " "));
    q.split('&')
        .filter(|f| !f.is_empty())
        .map(|f| match f.split_once('=') {
            Some((k, v)) => (dec(k), dec(v)),
            None => (dec(f), String::new()),
        })
        .collect()
}

/// `parse_url`'s dict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Parts {
    pub(crate) host: String,
    pub(crate) port: String,
    pub(crate) user: String,
    pub(crate) password: String,
    pub(crate) database: String,
    pub(crate) endpoint: Option<String>,
    pub(crate) pooled: bool,
}

fn ep_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
}

fn tail_ok(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '-'))
}

/// `ENDPOINT_RE` (`^(ep-[a-z0-9-]+?)(-pooler)?\.[a-z0-9.-]+$`): the lazy
/// group grows one character at a time; at each length `-pooler.` is tried
/// before `.`.
fn endpoint(host: &str) -> Option<(String, bool)> {
    let rest = host.strip_prefix("ep-")?;
    for (i, c) in rest.char_indices() {
        if !ep_char(c) {
            return None;
        }
        let end = i + c.len_utf8();
        let after = &rest[end..];
        let id = || format!("ep-{}", &rest[..end]);
        if let Some(t) = after.strip_prefix("-pooler.")
            && tail_ok(t)
        {
            return Some((id(), true));
        }
        if let Some(t) = after.strip_prefix('.')
            && tail_ok(t)
        {
            return Some((id(), false));
        }
    }
    None
}

/// Why: `parse_url`; every later step reads these parts.
/// What: refuses a URL `urlsplit` rejects (a bad port), a non-postgres scheme,
/// or one with no host or role; the database defaults to the role.
/// Test: the `bad-urls`, `bad-port`, `no-role` and `whereis-plain-host` goldens.
pub(crate) fn parse_url(url: &str) -> Result<Parts, DbRoError> {
    let u = urlsplit(crate::pystr::strip(url));
    let (userinfo, hostport) = match u.netloc.rsplit_once('@') {
        Some((a, b)) => (Some(a), b),
        None => (None, u.netloc.as_str()),
    };
    let (host, port) = if let Some(r) = hostport.strip_prefix('[') {
        let (h, after) = r.split_once(']').unwrap_or((r, ""));
        (h.to_owned(), after.strip_prefix(':').unwrap_or(""))
    } else {
        let (h, p) = hostport.split_once(':').unwrap_or((hostport, ""));
        (h.to_owned(), p)
    };
    let host = host.to_lowercase();
    let port = if port.is_empty() {
        5432
    } else {
        match port.parse::<u32>() {
            Ok(n) if port.bytes().all(|b| b.is_ascii_digit()) && n <= 65535 => n,
            _ => return Err(DbRoError::new("the connection string is not a valid URL")),
        }
    };
    let port = if port == 0 { 5432 } else { port };
    let (user, password) = match userinfo {
        Some(ui) => match ui.split_once(':') {
            Some((a, b)) => (a, b),
            None => (ui, ""),
        },
        None => ("", ""),
    };
    if !matches!(u.scheme.as_str(), "postgres" | "postgresql") || host.is_empty() || user.is_empty()
    {
        return Err(DbRoError::new(
            "the connection string is not a postgres URL with a host and a role",
        ));
    }
    let ep = endpoint(&host);
    let db = unquote(u.path.trim_start_matches('/'));
    Ok(Parts {
        port: port.to_string(),
        user: unquote(user),
        password: unquote(password),
        database: if db.is_empty() { unquote(user) } else { db },
        pooled: ep.as_ref().is_some_and(|e| e.1),
        endpoint: ep.map(|e| e.0),
        host,
    })
}

/// `secret_values`: the URL, its credentials segment, the raw and decoded password.
pub(crate) fn secret_values(url: &str, parts: &Parts) -> Vec<String> {
    let head = url.split_once('@').map_or(url, |(h, _)| h);
    let cred = head.split_once("://").map_or(head, |(_, c)| c);
    let pw = cred.split_once(':').map_or("", |(_, p)| p);
    vec![
        crate::pystr::strip(url).to_owned(),
        cred.to_owned(),
        pw.to_owned(),
        parts.password.clone(),
    ]
}

/// `_scrub`: each distinct non-empty value, longest first, becomes [`REDACTED`].
pub(crate) fn scrub(text: &str, values: &[String]) -> String {
    let mut v: Vec<&String> = values.iter().filter(|x| !x.is_empty()).collect();
    v.sort();
    v.dedup();
    // Python sorts a set by length only (stable on set order); equal-length
    // distinct values cannot overlap at the same position with a different result
    // once each is replaced, so the tie order does not change the text.
    v.sort_by_key(|x| std::cmp::Reverse(x.chars().count()));
    let mut out = text.to_owned();
    for x in v {
        out = out.replace(x.as_str(), REDACTED);
    }
    out
}

/// `child_env`: `base` plus the `PG*` variables; `DATABASE_URL`, `PGSERVICE`
/// and `PGPASSFILE` removed.
pub(crate) fn child_env(parts: &Parts, base: &[(String, String)]) -> Vec<(String, String)> {
    let host = if parts.pooled {
        parts.host.replacen("-pooler.", ".", 1)
    } else {
        parts.host.clone()
    };
    let set = [
        ("PGHOST", host),
        ("PGPORT", parts.port.clone()),
        ("PGUSER", parts.user.clone()),
        ("PGPASSWORD", parts.password.clone()),
        ("PGDATABASE", parts.database.clone()),
        ("PGSSLMODE", "require".to_owned()),
        ("PGCONNECT_TIMEOUT", "15".to_owned()),
        (
            "PGOPTIONS",
            format!("{RO_OPTION} -c statement_timeout={STATEMENT_TIMEOUT_MS}"),
        ),
    ];
    let drop = ["DATABASE_URL", "PGSERVICE", "PGPASSFILE"];
    let mut env: Vec<(String, String)> = base
        .iter()
        .filter(|(k, _)| !drop.contains(&k.as_str()) && !set.iter().any(|(s, _)| s == k))
        .cloned()
        .collect();
    env.extend(set.into_iter().map(|(k, v)| (k.to_owned(), v)));
    env
}

/// Why: `exec_url`; the child gets the direct host and the read-only option.
/// What: drops `-pooler` from the host, keeps every other query parameter in
/// order, and appends one `options` holding [`RO_OPTION`] (merged into an
/// existing value that lacks it); the query is re-encoded with `quote`.
/// Test: the `exec`, `exec-options` and `exec-options-ro` goldens.
pub(crate) fn exec_url(url: &str) -> Result<String, DbRoError> {
    let parts = parse_url(url)?;
    let u = urlsplit(crate::pystr::strip(url));
    let mut netloc = u.netloc.clone();
    if parts.pooled {
        netloc = match u.netloc.rsplit_once('@') {
            Some((head, host)) => format!("{head}@{}", host.replacen("-pooler.", ".", 1)),
            None => u.netloc.replacen("-pooler.", ".", 1),
        };
    }
    let mut query = Vec::new();
    let mut existing: Option<String> = None;
    for (k, v) in parse_qsl(&u.query) {
        if k == "options" {
            existing = Some(v);
        } else {
            query.push((k, v));
        }
    }
    let opts = match existing.filter(|e| !e.is_empty()) {
        None => RO_OPTION.to_owned(),
        Some(e) if e.contains("default_transaction_read_only=on") => e,
        Some(e) => format!("{e} {RO_OPTION}"),
    };
    query.push(("options".to_owned(), opts));
    let q: Vec<String> = query
        .iter()
        .map(|(k, v)| format!("{}={}", quote(k), quote(v)))
        .collect();
    let mut out = format!("{}://{netloc}", u.scheme);
    if !u.path.is_empty() && !u.path.starts_with('/') {
        out.push('/');
    }
    out.push_str(&u.path);
    out.push('?');
    out.push_str(&q.join("&"));
    if !u.fragment.is_empty() {
        out.push('#');
        out.push_str(&u.fragment);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: the URL split decides which host the read-only check reaches.
    /// What: pooled endpoint, plain host, percent-escapes, lazy endpoint id.
    /// Test: this test.
    #[test]
    fn url_parts_match_urllib() {
        let p =
            parse_url("postgresql://a%40b:p%2Fw@EP-x-1-pooler.r.example.com/db%20x").expect("ok");
        assert_eq!(p.host, "ep-x-1-pooler.r.example.com");
        assert_eq!(p.endpoint.as_deref(), Some("ep-x-1"));
        assert!(p.pooled);
        assert_eq!((p.user.as_str(), p.password.as_str()), ("a@b", "p/w"));
        assert_eq!(p.database, "db x");
        assert_eq!(endpoint("ep-a.b.c"), Some(("ep-a".to_owned(), false)));
        assert_eq!(endpoint("db.example"), None);
        assert!(parse_url("postgres://u:p@h:x/d").is_err());
        assert_eq!(quote("a b/é"), "a%20b%2F%C3%A9");
    }
}
