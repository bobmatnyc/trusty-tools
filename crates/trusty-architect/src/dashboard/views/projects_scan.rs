//! The disk scan of one project root for the Projects view (#12299).
//!
//! Why: the Projects nav shows a project's stack, its trusty-mpm and Claude
//! config files and its custom agents, and must never read a secret, follow
//! a symlink out of the root, or touch `~/Documents`, `~/Desktop` or iCloud.
//! What: [`forbidden`], [`read_capped`] (the only file read: capped, secret
//! names and escaping symlinks refused), [`stack_info`], [`config_info`]
//! (non-secret fields only; env values never), [`agents_info`] and
//! [`frontmatter`]. `home` is passed in.
//! Test: `projects_matches_python_goldens` (`tests/views_parity.rs`),
//! `secret_and_token_shapes_match_the_python_patterns`, `frontmatter_reads_block_scalars`.

use super::toml_lite::{Toml, parse};
use super::{ViewsError, cut, dict, opt_text, text};
use crate::lifecycle::pyos::{inside, join, realpath};
use crate::pyjson_load::PyValue;
use crate::pystr::{contains_ci, is_space, is_word, starts_with_ci, strip};
use crate::pyval::{get, truthy};

/// Bytes read from any one file.
pub const READ_CAP: usize = 65_536;
const MAX_AGENTS: usize = 100;
const MAX_FIELDS: usize = 24;
const FORBIDDEN_DIRS: [&str; 3] = ["Documents", "Desktop", "Library/Mobile Documents"];
const CONFIG_FILES: [(&str, &str); 8] = [
    (".trusty-mpm.toml", "toml"),
    (".trusty-mpm/config.toml", "toml"),
    (".claude/settings.json", "settings"),
    (".claude/settings.local.json", "settings"),
    (".mcp.json", "mcp"),
    ("CLAUDE.md", "md"),
    ("AGENTS.md", "md"),
    ("TICKETING.md", "md"),
];

/// `forbidden(path)`: a path under `~/Documents`, `~/Desktop` or iCloud Drive.
pub(crate) fn forbidden(path: &str, home: &str) -> bool {
    let p = crate::tasks::store_read::abspath(path);
    FORBIDDEN_DIRS.iter().any(|d| {
        let base = join(home, d);
        p == base || p.starts_with(&format!("{base}/"))
    })
}

/// `SECRET_NAME.search(name)` (case-insensitive).
pub(crate) fn secret_like(name: &str) -> bool {
    let c: Vec<char> = name.chars().collect();
    let words = [
        "secret",
        "credential",
        "token",
        "password",
        "passwd",
        "apikey",
        "api_key",
        "api-key",
        "private",
        ".env",
        "id_rsa",
    ];
    // `\.pem$` and `\.key$`: `$` also matches before one final newline.
    let body = c.strip_suffix(&['\n']).unwrap_or(&c);
    let ends = |e: &str| body.len() >= 4 && starts_with_ci(&body[body.len() - 4..], e);
    words.iter().any(|w| contains_ci(&c, w)) || ends(".pem") || ends(".key")
}

/// `LONG_TOKEN.search(s)`: 32 or more of `[A-Za-z0-9_\-+/=]` in a row.
pub(crate) fn long_token(s: &str) -> bool {
    let mut run = 0;
    for c in s.chars() {
        run = if c.is_ascii_alphanumeric() || "_-+/=".contains(c) {
            run + 1
        } else {
            0
        };
        if run >= 32 {
            return true;
        }
    }
    false
}

/// `read_capped(root, rel, cap)`: the first `cap` bytes of `root/rel` as
/// text, or `None` for a secret-like name, a forbidden path, a non-file, or
/// a path that resolves outside `root`.
pub(crate) fn read_capped(root: &str, rel: &str, cap: usize, home: &str) -> Option<String> {
    if secret_like(crate::lifecycle::pyos::basename(rel)) {
        return None;
    }
    let path = join(root, rel);
    if forbidden(&path, home) {
        return None;
    }
    let real = realpath(&path);
    if !inside(root, &real) || !std::path::Path::new(&real).is_file() {
        return None;
    }
    use std::io::Read;
    let f = std::fs::File::open(&real).ok()?;
    let mut buf = Vec::new();
    f.take(cap as u64).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn toml_of(t: &str) -> Toml {
    parse(t).unwrap_or(Toml::Table(Vec::new()))
}

fn json_of(t: &str) -> PyValue {
    match crate::pyjson_load::loads(t) {
        Ok(d @ PyValue::Dict(_)) => d,
        _ => PyValue::Dict(Vec::new()),
    }
}

/// `v.get(key)` on a TOML value, `AttributeError` on a non-table.
fn tget<'a>(v: &'a Toml, key: &str) -> Result<Option<&'a Toml>, ViewsError> {
    match v {
        Toml::Table(_) => Ok(v.get(key)),
        other => Err(ViewsError::new(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", other.type_name()),
        )),
    }
}

/// `x or {}` for a TOML value.
fn or_empty(v: Option<&Toml>) -> Toml {
    v.filter(|x| x.truthy())
        .cloned()
        .unwrap_or(Toml::Table(Vec::new()))
}

fn toml_py(v: &Toml) -> PyValue {
    match v {
        Toml::Str(s) => text(s.clone()),
        Toml::Int(n) => super::int(*n),
        Toml::Float(f) => PyValue::Float(*f),
        Toml::Bool(b) => PyValue::Bool(*b),
        _ => PyValue::Null,
    }
}

fn entry(kind: &str, name: PyValue, version: PyValue) -> PyValue {
    let name = if matches!(name, PyValue::Str(_)) {
        name
    } else {
        PyValue::Null
    };
    let version = match version {
        v @ (PyValue::Str(_) | PyValue::Int(_) | PyValue::Float(_)) => v,
        _ => PyValue::Null,
    };
    dict(vec![
        ("kind", text(kind)),
        ("name", name),
        ("version", version),
    ])
}

/// The Cargo.toml row: `(name, version)`.
fn cargo(d: &Toml) -> Result<(PyValue, PyValue), ViewsError> {
    let pkg = or_empty(tget(d, "package")?);
    let ws = or_empty(tget(d, "workspace")?);
    let mut ver = tget(&pkg, "version")?.cloned();
    if matches!(ver, Some(Toml::Table(_))) {
        ver = tget(&or_empty(tget(&ws, "package")?), "version")?.cloned();
    }
    let name = match tget(&pkg, "name")?.filter(|n| n.truthy()) {
        Some(n) => toml_py(n),
        None if ws.truthy() => {
            let n = match or_empty(tget(&ws, "members")?) {
                Toml::Arr(a) => a.len(),
                Toml::Table(t) => t.len(),
                Toml::Str(s) => s.chars().count(),
                other => {
                    return Err(ViewsError::new(
                        "TypeError",
                        format!("object of type '{}' has no len()", other.type_name()),
                    ));
                }
            };
            text(format!("workspace ({n} members)"))
        }
        None => PyValue::Null,
    };
    let version = match ver.filter(Toml::truthy) {
        Some(v) => toml_py(&v),
        None => tget(&or_empty(tget(&ws, "package")?), "version")?.map_or(PyValue::Null, toml_py),
    };
    Ok((name, version))
}

/// `re.search(r"^<word>\s+(\S+)", t, re.M)`.
fn go_directive(t: &str, word: &str) -> Option<String> {
    let starts = std::iter::once(0).chain(t.match_indices('\n').map(|(i, _)| i + 1));
    for s in starts {
        let Some(rest) = t[s..].strip_prefix(word) else {
            continue;
        };
        let after = rest.trim_start_matches(is_space);
        if after.len() == rest.len() {
            continue;
        }
        let tok: String = after.chars().take_while(|c| !is_space(*c)).collect();
        if !tok.is_empty() {
            return Some(tok);
        }
    }
    None
}

/// `stack_info(root)`: `[{kind, name, version}]` from manifests at the root.
///
/// # Errors
/// A manifest table the Python reads with `.get` holds a non-table.
pub(crate) fn stack_info(root: &str, home: &str) -> Result<Vec<PyValue>, ViewsError> {
    let mut out = Vec::new();
    let read = |rel: &str| read_capped(root, rel, READ_CAP, home);
    if let Some(t) = read("Cargo.toml") {
        let (n, v) = cargo(&toml_of(&t))?;
        out.push(entry("rust", n, v));
    }
    if let Some(t) = read("package.json") {
        let d = json_of(&t);
        let f = |k| get(&d, k).cloned().unwrap_or(PyValue::Null);
        out.push(entry("node", f("name"), f("version")));
    }
    if let Some(t) = read("pyproject.toml") {
        let d = toml_of(&t);
        let proj = match tget(&d, "project")?.filter(|p| p.truthy()) {
            Some(p) => p.clone(),
            None => or_empty(tget(&or_empty(tget(&d, "tool")?), "poetry")?),
        };
        let name = tget(&proj, "name")?.map_or(PyValue::Null, toml_py);
        let ver = match tget(&proj, "version")?.filter(|v| v.truthy()) {
            Some(v) => toml_py(v),
            None => tget(&proj, "requires-python")?.map_or(PyValue::Null, toml_py),
        };
        out.push(entry("python", name, ver));
    }
    if let Some(t) = read("go.mod") {
        let m = go_directive(&t, "module");
        let g = go_directive(&t, "go");
        out.push(entry("go", opt_text(m.as_deref()), opt_text(g.as_deref())));
    }
    let others = [
        ("Gemfile", "ruby"),
        ("pom.xml", "java"),
        ("build.gradle", "java"),
        ("build.gradle.kts", "java"),
        ("composer.json", "php"),
        ("mix.exs", "elixir"),
        ("deno.json", "deno"),
        ("requirements.txt", "python"),
        ("Package.swift", "swift"),
    ];
    for (f, kind) in others {
        let has = |k: &str| {
            out.iter()
                .any(|s| matches!(get(s, "kind"), Some(PyValue::Str(x)) if x == k))
        };
        if (kind == "python" || kind == "java") && has(kind) {
            continue;
        }
        let p = join(root, f);
        if std::path::Path::new(&p).is_file() && !forbidden(&p, home) {
            out.push(entry(kind, text(f), PyValue::Null));
        }
    }
    Ok(out)
}

/// `_scalar_fields(d)`: flat dotted scalars, two levels, secret keys and
/// long or token-shaped values dropped, at most 24.
fn scalar_fields(d: &Toml, prefix: &str, out: &mut Vec<(String, PyValue)>) {
    let Toml::Table(items) = d else { return };
    for (k, v) in items {
        if secret_like(k) {
            continue;
        }
        let key = format!("{prefix}{k}");
        let val = match v {
            Toml::Table(_) if prefix.is_empty() => {
                // `out.update(_scalar_fields(v, key + "."))`: the inner dict is cut to 24 first.
                let mut inner = Vec::new();
                scalar_fields(v, &format!("{key}."), &mut inner);
                inner.truncate(MAX_FIELDS);
                for (k2, v2) in inner {
                    match out.iter_mut().find(|(ok, _)| *ok == k2) {
                        Some(slot) => slot.1 = v2,
                        None => out.push((k2, v2)),
                    }
                }
                continue;
            }
            Toml::Bool(_) | Toml::Int(_) | Toml::Float(_) => toml_py(v),
            Toml::Str(s) if s.chars().count() <= 80 && !long_token(s) => text(s.clone()),
            Toml::Arr(a)
                if prefix.is_empty()
                    && a.len() <= 8
                    && a.iter().all(
                        |x| matches!(x, Toml::Str(s) if s.chars().count() <= 40 && !long_token(s)),
                    ) =>
            {
                let parts: Vec<&str> = a
                    .iter()
                    .filter_map(|x| match x {
                        Toml::Str(s) => Some(s.as_str()),
                        _ => None,
                    })
                    .collect();
                text(parts.join(", "))
            }
            _ => continue,
        };
        match out.iter_mut().find(|(ok, _)| *ok == key) {
            Some(slot) => slot.1 = val,
            None => out.push((key, val)),
        }
    }
}

fn sorted_keys(v: &PyValue) -> Vec<String> {
    let mut keys: Vec<String> = match v {
        PyValue::Dict(p) => p.iter().map(|(k, _)| k.clone()).collect(),
        _ => Vec::new(),
    };
    keys.sort();
    keys
}

/// `_settings_fields(d)`: structure only, env names never their values.
fn settings_fields(d: &PyValue) -> Vec<(String, PyValue)> {
    let mut out = Vec::new();
    if let Some(m @ PyValue::Str(_)) = get(d, "model") {
        out.push(("model".to_owned(), m.clone()));
    }
    if let Some(m @ PyValue::Str(_)) = get(d, "permissions").and_then(|p| get(p, "defaultMode")) {
        out.push(("permissions.defaultMode".to_owned(), m.clone()));
    }
    let nonempty = |k| get(d, k).filter(|v| matches!(v, PyValue::Dict(p) if !p.is_empty()));
    if let Some(env) = nonempty("env") {
        let mut names = sorted_keys(env);
        names.truncate(MAX_FIELDS);
        out.push(("env (names only)".to_owned(), text(names.join(", "))));
    }
    if let Some(h) = nonempty("hooks") {
        out.push(("hooks".to_owned(), text(sorted_keys(h).join(", "))));
    }
    if let Some(PyValue::Dict(p)) = nonempty("enabledPlugins") {
        let on = p.iter().filter(|(_, v)| truthy(v)).count();
        let line = format!("{on} enabled, {} disabled", p.len() - on);
        out.push(("plugins".to_owned(), text(line)));
    }
    out
}

/// `config_info(root, doc_name)`: `[{file, kind, bytes, fields, doc}]`.
pub(crate) fn config_info(root: &str, doc: Option<&str>, home: &str) -> Vec<PyValue> {
    let mut out = Vec::new();
    for (rel, kind) in CONFIG_FILES {
        let Some(t) = read_capped(root, rel, READ_CAP, home) else {
            continue;
        };
        let size =
            std::fs::metadata(join(root, rel)).map_or(t.chars().count() as i64, |m| m.len() as i64);
        let mut fields = Vec::new();
        match kind {
            "toml" => scalar_fields(&toml_of(&t), "", &mut fields),
            "settings" => fields = settings_fields(&json_of(&t)),
            "mcp" => {
                if let Some(s @ PyValue::Dict(p)) = get(&json_of(&t), "mcpServers")
                    && !p.is_empty()
                {
                    let mut k = sorted_keys(s);
                    k.truncate(MAX_FIELDS);
                    fields.push(("mcp servers".to_owned(), text(k.join(", "))));
                }
            }
            _ => {}
        }
        fields.truncate(MAX_FIELDS);
        let link = match doc.filter(|d| !d.is_empty()) {
            Some(d) if kind == "md" && !rel.contains('/') => text(format!("#doc/{d}/{rel}")),
            _ => PyValue::Null,
        };
        out.push(dict(vec![
            ("file", text(rel)),
            ("kind", text(kind)),
            ("bytes", super::int(size)),
            ("fields", PyValue::Dict(fields)),
            ("doc", link),
        ]));
    }
    let d = join(root, ".trusty-mpm");
    if !forbidden(&d, home)
        && std::path::Path::new(&d).is_dir()
        && inside(root, &d)
        && let Ok(rd) = std::fs::read_dir(&d)
    {
        let mut names: Vec<String> = rd
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| !secret_like(n))
            .collect();
        names.sort();
        names.truncate(MAX_FIELDS);
        let fields = if names.is_empty() {
            Vec::new()
        } else {
            vec![("entries".to_owned(), text(names.join(", ")))]
        };
        out.push(dict(vec![
            ("file", text(".trusty-mpm/")),
            ("kind", text("dir")),
            ("bytes", PyValue::Null),
            ("fields", PyValue::Dict(fields)),
            ("doc", PyValue::Null),
        ]));
    }
    out
}

/// `frontmatter(text)`: single-line `key: value` pairs between the leading
/// `---` fences, indented lines continuing a block scalar.
pub(crate) fn frontmatter(t: Option<&str>) -> Vec<(String, String)> {
    let Some(t) = t.filter(|t| t.starts_with("---")) else {
        return Vec::new();
    };
    let Some(end) = t[3..].find("\n---").map(|i| i + 3) else {
        return Vec::new();
    };
    let mut out: Vec<(String, String)> = Vec::new();
    let mut key: Option<String> = None;
    for line in crate::pystr::splitlines(&t[3..end]) {
        if let Some((k, v)) = fm_pair(line) {
            let v = match v.chars().count() {
                n if n >= 2
                    && (v.starts_with('"') || v.starts_with('\''))
                    && v.ends_with(&v[..1]) =>
                {
                    v.chars().skip(1).take(n - 2).collect()
                }
                _ => v.to_owned(),
            };
            let v = if matches!(v.as_str(), ">" | "|" | ">-" | "|-") {
                String::new()
            } else {
                v
            };
            match out.iter_mut().find(|(ok, _)| *ok == k) {
                Some(slot) => slot.1 = v,
                None => out.push((k.clone(), v)),
            }
            key = Some(k);
        } else if let Some(k) = &key
            && (line.starts_with(' ') || line.starts_with('\t'))
            && !strip(line).is_empty()
            && let Some(slot) = out.iter_mut().find(|(ok, _)| ok == k)
            && slot.1.chars().count() < 400
        {
            slot.1 = strip(&format!("{} {}", slot.1, strip(line))).to_owned();
        }
    }
    out
}

/// `^([A-Za-z_][\w-]*):\s*(.*)$` on one line: the key and the stripped value.
fn fm_pair(line: &str) -> Option<(String, &str)> {
    let mut it = line.char_indices();
    let (_, first) = it.next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    let end = line
        .char_indices()
        .skip(1)
        .find(|(_, c)| !(is_word(*c) || *c == '-'))
        .map_or(line.len(), |(i, _)| i);
    let rest = line[end..].strip_prefix(':')?;
    Some((line[..end].to_owned(), strip(rest)))
}

/// `agents_info(root)`: `[{file, name, description, description_full, model}]`.
pub(crate) fn agents_info(root: &str, home: &str) -> Vec<PyValue> {
    let d = join(root, ".claude/agents");
    if forbidden(&d, home) || !std::path::Path::new(&d).is_dir() {
        return Vec::new();
    }
    let Ok(rd) = std::fs::read_dir(&d) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".md"))
        .collect();
    names.sort();
    names.truncate(MAX_AGENTS);
    names
        .iter()
        .map(|n| {
            let rel = format!(".claude/agents/{n}");
            let fm = frontmatter(read_capped(root, &rel, 4096, home).as_deref());
            let f = |k: &str| {
                fm.iter()
                    .find(|(x, _)| x == k)
                    .map(|(_, v)| v.as_str())
                    .filter(|v| !v.is_empty())
            };
            let desc = fm
                .iter()
                .find(|(x, _)| x == "description")
                .map_or("", |(_, v)| v.as_str());
            let stem = cut(n, n.chars().count() - 3);
            let short = if desc.chars().count() <= 240 {
                desc.to_owned()
            } else {
                format!("{}...", cut(desc, 237))
            };
            dict(vec![
                ("file", text(rel.clone())),
                ("name", text(f("name").map_or(stem, str::to_owned))),
                ("description", text(short)),
                ("description_full", text(cut(desc, 1000))),
                ("model", opt_text(f("model"))),
            ])
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_and_token_shapes_match_the_python_patterns() {
        for s in [
            "MySecret.txt",
            "API-Key",
            "x.PEM",
            "id_rsa.pub",
            ".env.local",
            "Tokens",
        ] {
            assert!(secret_like(s), "{s}");
        }
        for s in ["Cargo.toml", "keys.md", "pem.txt", "apiKeys2"] {
            assert_eq!(secret_like(s), s == "apiKeys2", "{s}");
        }
        assert!(long_token(&"a".repeat(32)));
        assert!(!long_token(&format!(
            "{} {}",
            "a".repeat(31),
            "b".repeat(31)
        )));
    }

    #[test]
    fn frontmatter_reads_block_scalars() {
        let fm = frontmatter(Some(
            "---\nname: \"x\"\ndescription: >\n  one\n  two\nmodel: m\n---\nbody",
        ));
        assert_eq!(
            fm,
            vec![
                ("name".to_owned(), "x".to_owned()),
                ("description".to_owned(), "one two".to_owned()),
                ("model".to_owned(), "m".to_owned()),
            ]
        );
        assert!(frontmatter(Some("no fence")).is_empty());
    }
}
