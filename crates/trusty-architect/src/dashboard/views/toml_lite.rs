//! A TOML 1.0 reader for the Projects view's manifests (#12299).
//!
//! Why: `dashboard_projects.py` reads `Cargo.toml`, `pyproject.toml` and the
//! trusty-mpm config with `tomllib`, and any parse error reads as `{}`. The
//! leaf rule (#9171 A1) keeps the `toml` crate out of this crate.
//! What: [`parse`] reads tables, arrays of tables, dotted and quoted keys,
//! the four string forms with TOML escapes, integers (decimal, hex, octal,
//! binary), floats (with `inf`/`nan`), booleans, arrays and inline tables.
//! Dates and times are kept as [`Toml::Other`], a value that is none of the
//! scalar types (the view drops it, as it drops a `datetime`). A duplicate
//! key or table is an error. Known gaps: integers past `i64` and the full
//! date grammar's validation read as errors or are accepted loosely.
//! Arrays and inline tables nest at most [`MAX_DEPTH`] deep; deeper is an
//! error, so a hostile manifest cannot overflow the stack.
//! Test: `toml_reads_tables_arrays_and_strings`, `toml_refuses_duplicates_and_junk`,
//! `toml_refuses_runaway_nesting`, `toml_refuses_runaway_inline_tables`,
//! `toml_parses_nesting_at_the_limit`.

/// One TOML value; tables keep document order.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Toml {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    /// A date or time.
    Other,
    Arr(Vec<Toml>),
    Table(Vec<(String, Toml)>),
}

impl Toml {
    /// `d.get(key)` on a table.
    pub(crate) fn get(&self, key: &str) -> Option<&Toml> {
        match self {
            Toml::Table(t) => t.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// `type(v).__name__` of the `tomllib` value.
    pub(crate) fn type_name(&self) -> &'static str {
        match self {
            Toml::Str(_) => "str",
            Toml::Int(_) => "int",
            Toml::Float(_) => "float",
            Toml::Bool(_) => "bool",
            Toml::Other => "datetime",
            Toml::Arr(_) => "list",
            Toml::Table(_) => "dict",
        }
    }

    /// Python truthiness.
    pub(crate) fn truthy(&self) -> bool {
        match self {
            Toml::Str(s) => !s.is_empty(),
            Toml::Int(n) => *n != 0,
            Toml::Float(f) => *f != 0.0,
            Toml::Bool(b) => *b,
            Toml::Other => true,
            Toml::Arr(a) => !a.is_empty(),
            Toml::Table(t) => !t.is_empty(),
        }
    }
}

type Res<T> = Result<T, ()>;

/// The deepest nesting of arrays and inline tables [`parse`] accepts.
const MAX_DEPTH: usize = 128;

struct P {
    c: Vec<char>,
    i: usize,
    /// Open arrays and inline tables around the cursor.
    depth: usize,
}

impl P {
    fn peek(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }
    fn at(&self, s: &str) -> bool {
        s.chars()
            .enumerate()
            .all(|(n, ch)| self.c.get(self.i + n) == Some(&ch))
    }
    fn ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t')) {
            self.i += 1;
        }
    }
    fn comment(&mut self) -> Res<()> {
        if self.peek() == Some('#') {
            while let Some(c) = self.peek() {
                if c == '\n' || c == '\r' {
                    break;
                }
                ctrl_ok(c)?;
                self.i += 1;
            }
        }
        Ok(())
    }
    /// A newline (LF or CRLF); `false` at anything else.
    fn newline(&mut self) -> bool {
        if self.at("\r\n") {
            self.i += 2;
            true
        } else if self.peek() == Some('\n') {
            self.i += 1;
            true
        } else {
            false
        }
    }
    /// Spaces, comments and newlines (inside arrays and between statements).
    fn blank(&mut self) -> Res<()> {
        loop {
            self.ws();
            self.comment()?;
            if !self.newline() {
                return Ok(());
            }
        }
    }
    fn end_of_line(&mut self) -> Res<()> {
        self.ws();
        self.comment()?;
        if self.peek().is_none() || self.newline() {
            Ok(())
        } else {
            Err(())
        }
    }
}

fn ctrl_ok(c: char) -> Res<()> {
    if (c < ' ' && c != '\t') || c == '\u{7f}' {
        Err(())
    } else {
        Ok(())
    }
}

/// `tomllib.loads(text)`; `Err` for any document `tomllib` would refuse.
pub(crate) fn parse(text: &str) -> Res<Toml> {
    let mut p = P {
        c: text.chars().collect(),
        i: 0,
        depth: 0,
    };
    let mut root = Vec::new();
    let mut cur: Vec<String> = Vec::new();
    let mut headers: Vec<Vec<String>> = Vec::new();
    loop {
        p.blank()?;
        match p.peek() {
            None => break,
            Some('[') if p.at("[[") => {
                p.i += 2;
                let path = key_path(&mut p)?;
                p.ws();
                if !p.at("]]") {
                    return Err(());
                }
                p.i += 2;
                p.end_of_line()?;
                let (last, parent) = path.split_last().ok_or(())?;
                let t = table_at(&mut root, parent)?;
                match t.iter_mut().find(|(k, _)| k == last) {
                    Some((_, Toml::Arr(a))) => a.push(Toml::Table(Vec::new())),
                    Some(_) => return Err(()),
                    None => t.push((last.clone(), Toml::Arr(vec![Toml::Table(Vec::new())]))),
                }
                headers.retain(|h| !h.starts_with(&path));
                cur = path;
            }
            Some('[') => {
                p.i += 1;
                let path = key_path(&mut p)?;
                p.ws();
                if p.peek() != Some(']') {
                    return Err(());
                }
                p.i += 1;
                p.end_of_line()?;
                if headers.contains(&path) {
                    return Err(());
                }
                table_at(&mut root, &path)?;
                headers.push(path.clone());
                cur = path;
            }
            Some(_) => {
                let path = key_path(&mut p)?;
                p.ws();
                if p.peek() != Some('=') {
                    return Err(());
                }
                p.i += 1;
                p.ws();
                let v = value(&mut p)?;
                p.end_of_line()?;
                let (last, parent) = path.split_last().ok_or(())?;
                let mut full = cur.clone();
                full.extend_from_slice(parent);
                insert(table_at(&mut root, &full)?, last, v)?;
            }
        }
    }
    Ok(Toml::Table(root))
}

/// The table at `path`, created as needed; an array of tables yields its last.
fn table_at<'a>(
    mut t: &'a mut Vec<(String, Toml)>,
    path: &[String],
) -> Res<&'a mut Vec<(String, Toml)>> {
    for k in path {
        let pos = match t.iter().position(|(key, _)| key == k) {
            Some(n) => n,
            None => {
                t.push((k.clone(), Toml::Table(Vec::new())));
                t.len() - 1
            }
        };
        t = match &mut t[pos].1 {
            Toml::Table(inner) => inner,
            Toml::Arr(a) => match a.last_mut() {
                Some(Toml::Table(inner)) => inner,
                _ => return Err(()),
            },
            _ => return Err(()),
        };
    }
    Ok(t)
}

fn insert(t: &mut Vec<(String, Toml)>, k: &str, v: Toml) -> Res<()> {
    if t.iter().any(|(key, _)| key == k) {
        return Err(());
    }
    t.push((k.to_owned(), v));
    Ok(())
}

fn key_path(p: &mut P) -> Res<Vec<String>> {
    let mut out = Vec::new();
    loop {
        p.ws();
        let k = match p.peek() {
            Some('"') => basic(p)?,
            Some('\'') => literal(p)?,
            _ => {
                let start = p.i;
                while matches!(p.peek(), Some(c) if c.is_ascii_alphanumeric() || c == '_' || c == '-')
                {
                    p.i += 1;
                }
                if p.i == start {
                    return Err(());
                }
                p.c[start..p.i].iter().collect()
            }
        };
        out.push(k);
        p.ws();
        if p.peek() != Some('.') {
            return Ok(out);
        }
        p.i += 1;
    }
}

/// [`value_at`] with one nesting level per `[` or `{`, refused past [`MAX_DEPTH`].
fn value(p: &mut P) -> Res<Toml> {
    if !matches!(p.peek(), Some('[' | '{')) {
        return value_at(p);
    }
    // #12299: unbounded recursion here overflowed the stack and aborted the process.
    if p.depth >= MAX_DEPTH {
        return Err(());
    }
    p.depth += 1;
    let v = value_at(p);
    p.depth -= 1;
    v
}

fn value_at(p: &mut P) -> Res<Toml> {
    match p.peek().ok_or(())? {
        '"' if p.at("\"\"\"") => multi(p, '"').map(Toml::Str),
        '"' => basic(p).map(Toml::Str),
        '\'' if p.at("'''") => multi(p, '\'').map(Toml::Str),
        '\'' => literal(p).map(Toml::Str),
        't' if p.at("true") => {
            p.i += 4;
            Ok(Toml::Bool(true))
        }
        'f' if p.at("false") => {
            p.i += 5;
            Ok(Toml::Bool(false))
        }
        '[' => {
            p.i += 1;
            let mut a = Vec::new();
            loop {
                p.blank()?;
                if p.peek() == Some(']') {
                    p.i += 1;
                    return Ok(Toml::Arr(a));
                }
                a.push(value(p)?);
                p.blank()?;
                match p.peek() {
                    Some(',') => p.i += 1,
                    Some(']') => {}
                    _ => return Err(()),
                }
            }
        }
        '{' => {
            p.i += 1;
            let mut t = Vec::new();
            p.ws();
            if p.peek() == Some('}') {
                p.i += 1;
                return Ok(Toml::Table(t));
            }
            loop {
                let path = key_path(p)?;
                if p.peek() != Some('=') {
                    return Err(());
                }
                p.i += 1;
                p.ws();
                let v = value(p)?;
                let (last, parent) = path.split_last().ok_or(())?;
                insert(table_at(&mut t, parent)?, last, v)?;
                p.ws();
                match p.peek() {
                    Some(',') => p.i += 1,
                    Some('}') => {
                        p.i += 1;
                        return Ok(Toml::Table(t));
                    }
                    _ => return Err(()),
                }
            }
        }
        _ => scalar(p),
    }
}

/// A number, `inf`/`nan`, or a date-time.
fn scalar(p: &mut P) -> Res<Toml> {
    let start = p.i;
    let tok_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '_' | '.' | ':');
    while matches!(p.peek(), Some(c) if tok_char(c)) {
        p.i += 1;
    }
    let mut tok: String = p.c[start..p.i].iter().collect();
    let date = |t: &str| {
        let b = t.as_bytes();
        (b.len() >= 10 && b[4] == b'-' && b[7] == b'-' && b[..4].iter().all(u8::is_ascii_digit))
            || (b.len() >= 5 && b[2] == b':' && b[..2].iter().all(u8::is_ascii_digit))
    };
    if date(&tok) {
        // `1979-05-27 07:32:00`: a space may separate the date and the time.
        if tok.len() == 10 && p.peek() == Some(' ') && p.c.get(p.i + 3) == Some(&':') {
            p.i += 1;
            while matches!(p.peek(), Some(c) if tok_char(c)) {
                p.i += 1;
            }
        }
        return Ok(Toml::Other);
    }
    let unsigned = tok.trim_start_matches(['+', '-']);
    if matches!(unsigned, "inf" | "nan") {
        let neg = tok.starts_with('-');
        let v = if unsigned == "inf" {
            f64::INFINITY
        } else {
            f64::NAN
        };
        return Ok(Toml::Float(if neg { -v } else { v }));
    }
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(d) = tok.strip_prefix(prefix) {
            return digits_ok(d, radix)
                .then(|| i64::from_str_radix(&d.replace('_', ""), radix).ok())
                .flatten()
                .map(Toml::Int)
                .ok_or(());
        }
    }
    let is_float = tok.contains(['.', 'e', 'E']);
    let body = tok.trim_start_matches(['+', '-']).to_owned();
    let int_part = body.split(['.', 'e', 'E']).next().unwrap_or("");
    let leading_zero = int_part.len() > 1 && int_part.starts_with('0');
    if body.is_empty() || leading_zero || !underscores_ok(&body) {
        return Err(());
    }
    tok.retain(|c| c != '_');
    if is_float {
        let shape_ok = !body.starts_with('.')
            && !body.contains(".e")
            && !body.contains(".E")
            && !body.ends_with('.');
        tok.parse()
            .ok()
            .filter(|_| shape_ok)
            .map(Toml::Float)
            .ok_or(())
    } else {
        tok.parse().map(Toml::Int).map_err(|_| ())
    }
}

fn digits_ok(d: &str, radix: u32) -> bool {
    !d.is_empty() && d.chars().all(|c| c == '_' || c.is_digit(radix)) && underscores_ok(d)
}

/// Each `_` sits between two digits.
fn underscores_ok(s: &str) -> bool {
    let b = s.as_bytes();
    b.iter().enumerate().all(|(i, &c)| {
        c != b'_'
            || (i > 0
                && i + 1 < b.len()
                && b[i - 1].is_ascii_alphanumeric()
                && b[i + 1].is_ascii_alphanumeric())
    })
}

fn basic(p: &mut P) -> Res<String> {
    p.i += 1;
    let mut out = String::new();
    loop {
        let c = p.peek().ok_or(())?;
        p.i += 1;
        match c {
            '"' => return Ok(out),
            '\\' => escape(p, &mut out)?,
            c => {
                ctrl_ok(c)?;
                out.push(c);
            }
        }
    }
}

fn literal(p: &mut P) -> Res<String> {
    p.i += 1;
    let mut out = String::new();
    loop {
        let c = p.peek().ok_or(())?;
        p.i += 1;
        if c == '\'' {
            return Ok(out);
        }
        ctrl_ok(c)?;
        out.push(c);
    }
}

fn escape(p: &mut P, out: &mut String) -> Res<()> {
    let c = p.peek().ok_or(())?;
    p.i += 1;
    let hex = |p: &mut P, n: usize| -> Res<char> {
        let s: String = p.c.get(p.i..p.i + n).ok_or(())?.iter().collect();
        p.i += n;
        if !s.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(());
        }
        u32::from_str_radix(&s, 16)
            .ok()
            .and_then(char::from_u32)
            .ok_or(())
    };
    let ch = match c {
        'b' => '\u{8}',
        't' => '\t',
        'n' => '\n',
        'f' => '\u{c}',
        'r' => '\r',
        '"' => '"',
        '\\' => '\\',
        'u' => hex(p, 4)?,
        'U' => hex(p, 8)?,
        _ => return Err(()),
    };
    out.push(ch);
    Ok(())
}

/// A multi-line string opened by three `q`.
fn multi(p: &mut P, q: char) -> Res<String> {
    p.i += 3;
    p.newline();
    let mut out = String::new();
    let close: String = std::iter::repeat_n(q, 3).collect();
    loop {
        if p.at(&close) {
            // Up to two more quotes belong to the content.
            let mut extra = 0;
            while extra < 2 && p.c.get(p.i + 3 + extra) == Some(&q) {
                extra += 1;
            }
            out.extend(std::iter::repeat_n(q, extra));
            p.i += 3 + extra;
            return Ok(out);
        }
        if p.newline() {
            out.push('\n');
            continue;
        }
        let c = p.peek().ok_or(())?;
        p.i += 1;
        if c == '\\' && q == '"' {
            let save = p.i;
            p.ws();
            if p.newline() {
                while matches!(p.peek(), Some(' ' | '\t')) || p.newline() {
                    if matches!(p.peek(), Some(' ' | '\t')) {
                        p.i += 1;
                    }
                }
                continue;
            }
            p.i = save;
            escape(p, &mut out)?;
            continue;
        }
        ctrl_ok(c)?;
        out.push(c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_reads_tables_arrays_and_strings() {
        let doc = parse(
            "# c\nname = \"a\\u00e9\" # x\n[package]\nversion.workspace = true\n\
             [[bin]]\nname = 'b'\n[[bin]]\nname = '''\nm'''\n\
             [tool.x]\nn = 1_000\nf = 1.5e2\nh = 0xff\nd = 1979-05-27 07:32:00Z\n\
             a = [ 1,\n 2, # c\n]\nt = { k = \"v\", z.y = 2 }\n",
        )
        .unwrap();
        assert_eq!(doc.get("name"), Some(&Toml::Str("a\u{e9}".into())));
        let ver = doc.get("package").and_then(|p| p.get("version"));
        assert_eq!(
            ver.and_then(|v| v.get("workspace")),
            Some(&Toml::Bool(true))
        );
        let Some(Toml::Arr(bins)) = doc.get("bin") else {
            panic!("bin")
        };
        assert_eq!(bins[1].get("name"), Some(&Toml::Str("m".into())));
        let x = doc.get("tool").and_then(|t| t.get("x")).unwrap();
        assert_eq!(x.get("n"), Some(&Toml::Int(1000)));
        assert_eq!(x.get("f"), Some(&Toml::Float(150.0)));
        assert_eq!(x.get("h"), Some(&Toml::Int(255)));
        assert_eq!(x.get("d"), Some(&Toml::Other));
        assert_eq!(
            x.get("a"),
            Some(&Toml::Arr(vec![Toml::Int(1), Toml::Int(2)]))
        );
        assert_eq!(
            x.get("t").and_then(|t| t.get("z")).and_then(|z| z.get("y")),
            Some(&Toml::Int(2))
        );
    }

    #[test]
    fn toml_refuses_duplicates_and_junk() {
        for bad in [
            "a = 1\na = 2\n",
            "[x]\n[x]\n",
            "a = 1 b = 2\n",
            "a = 01\n",
            "a = \"x\n",
            "a = 1__0\n",
            "= 1\n",
            "a = [1 2]\n",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn toml_refuses_runaway_nesting() {
        let doc = format!("a = {}", "[".repeat(70_000));
        assert!(parse(&doc).is_err());
    }

    #[test]
    fn toml_refuses_runaway_inline_tables() {
        let doc = format!("a = {}", "{a=".repeat(70_000));
        assert!(parse(&doc).is_err());
    }

    #[test]
    fn toml_parses_nesting_at_the_limit() {
        let arr = |n: usize| format!("a = {}{}\n", "[".repeat(n), "]".repeat(n));
        assert!(parse(&arr(MAX_DEPTH)).is_ok());
        assert!(parse(&arr(MAX_DEPTH + 1)).is_err());
        let tbl = |n: usize| format!("a = {}1{}\n", "{a=".repeat(n), "}".repeat(n));
        let doc = parse(&tbl(MAX_DEPTH)).unwrap();
        let mut v = doc.get("a");
        for _ in 1..MAX_DEPTH {
            v = v.and_then(|t| t.get("a"));
        }
        assert_eq!(v.and_then(|t| t.get("a")), Some(&Toml::Int(1)));
        assert!(parse(&tbl(MAX_DEPTH + 1)).is_err());
    }
}
