//! `instructions_adr.py`: an instruction as a draft ADR, or an existing ADR linked (#12283).
//!
//! Why: an instruction that settled into an architecture decision belongs in
//! `docs/adr/` as a record; the card keeps the link both ways. A draft is
//! always `Proposed`: acceptance stays the owner's.
//! What: [`convert`] writes a Proposed ADR in the tm-adr layout (layout made
//! when absent, next free number, exclusive create) and returns the `adrs`
//! entry plus what the caller needs to roll back or index it; [`link`] reads
//! an existing ADR file into an entry with relation `linked`.
//! Status map: Proposed is draft; Accepted, Amended by are accepted;
//! Superseded by, Rejected are superseded.
//! Test: `instructions_steps_match_python_goldens` (the `apply-action` and `adr-link` steps).

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

use super::{Ctx, R, dict, int, list, refuse, s, text};
use crate::dashboard::pyjsonl::join;
use crate::dashboard::store::py::abspath;
use crate::pyjson_load::PyValue;
use crate::pystr::{collapse_space, is_space, py_repr};
use crate::pyval::{get, py_str};

const OWN: &str = "architect";
const FORBIDDEN_DIRS: [&str; 3] = ["Documents", "Desktop", "Library/Mobile Documents"];

const TEMPLATE: &str = "# NNNN. <Short Title of Decision>\n\n- **Status:** Proposed\n- **Date:** YYYY-MM-DD\n- **Scope:** Project-wide (or: subsystem `<name>`)\n- **Reversibility Cost:** (Low | Medium | High) — cost to undo this choice later\n- **Decision Drivers:** (comma-separated forces)\n- **Supersedes / Superseded by:** — (link if applicable)\n\n## Context\n\nThe forces, constraints and alternatives. Facts, not opinions.\n\n## Decision\n\nThe change we are making, in active voice: \"We will ...\". One decision per ADR.\n\n## Consequences\n\nWhat becomes easier or harder; costs, risks and follow-up work.\n\n## Related Decisions\n\nVetted against prior ADRs on YYYY-MM-DD:\n\n- **ADR-NNNN (Title):** [Consistent | Extends | Supersedes | Conflict(resolved)] — brief explanation\n\nIf no prior decisions are affected, state: \"No prior decisions to vet against.\"\n";
const README: &str = "# Architecture Decision Records\n\nFormat and rules: the `tm-adr` skill (`/tm-adr`). One file per decision, `NNNN-kebab-title.md`; `INDEX.md` has one row per ADR.\nDrafts written from a dashboard Instructions card start as `Proposed` and name the instruction code; the owner accepts them.\n";

fn index_head(date: &str) -> String {
    format!(
        "# ADR Index — All Decisions\n\n**Last updated:** {date} | **Format version:** 1.0\n\nOne row per ADR; the Status column equals the file's Status with links reduced to their text.\n\n## All ADRs\n\n| # | Title | Status | One-line decision | Scope |\n|---|---|---|---|---|\n"
    )
}

/// `status_of(raw)`: the record status for an ADR Status line.
fn status_of(raw: &str) -> R<&'static str> {
    let l = crate::pystr::strip(raw).to_lowercase();
    if l.starts_with("accepted") || l.starts_with("amended") {
        Ok("accepted")
    } else if l.starts_with("superseded") || l.starts_with("rejected") {
        Ok("superseded")
    } else if l.starts_with("proposed") {
        Ok("draft")
    } else {
        refuse(format!(
            "unknown ADR status {} (Proposed, Accepted, Rejected, Superseded by, Amended by)",
            py_repr(raw)
        ))
    }
}

/// `kebab(title)`: lower-case, non-alphanumeric runs to `-`, at most 60 characters.
fn kebab(title: &str) -> String {
    let mut out = String::new();
    for c in title.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let cut: String = out.trim_matches('-').chars().take(60).collect();
    let cut = cut.trim_matches('-');
    if cut.is_empty() {
        "decision".into()
    } else {
        cut.into()
    }
}

/// `resolve_project(project)`: (slug, repo path).
fn resolve_project(ctx: &Ctx, project: &str) -> R<(String, String)> {
    let p = crate::pystr::strip(project);
    if p.is_empty() || p == OWN {
        return Ok((OWN.into(), ctx.repo.clone()));
    }
    let (path, slug) = if p.starts_with('/') {
        (
            p.to_owned(),
            p.trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or("")
                .to_owned(),
        )
    } else {
        match ctx.projects.iter().find(|(n, _)| n == p) {
            Some((_, Some(path))) if !path.is_empty() => (path.clone(), p.to_owned()),
            _ => {
                return refuse(format!(
                    "project {} is not a tm-registered project with a path",
                    py_repr(p)
                ));
            }
        }
    };
    let full = abspath(&path, Path::new(&ctx.checkout));
    let forbidden = FORBIDDEN_DIRS.iter().any(|d| {
        let base = join(&ctx.home, d);
        full == base || full.starts_with(&format!("{base}/"))
    });
    if forbidden || !Path::new(&path).is_dir() {
        return refuse(format!(
            "project path {} is not a readable repo folder",
            py_repr(&path)
        ));
    }
    Ok((slug, path))
}

/// The number of an ADR file name `NNNN-kebab.md`.
fn adr_number(name: &str) -> Option<u32> {
    let stem = name.strip_suffix(".md")?;
    let (num, rest) = (stem.get(..4)?, stem.get(4..)?);
    let rest = rest.strip_prefix('-')?;
    let ok = rest.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && rest
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    (ok && num.bytes().all(|b| b.is_ascii_digit()))
        .then(|| num.parse().ok())
        .flatten()
}

fn next_number(dir: &str) -> u32 {
    let names = std::fs::read_dir(dir).into_iter().flatten().flatten();
    names
        .filter_map(|e| adr_number(&e.file_name().to_string_lossy()))
        .max()
        .unwrap_or(0)
        + 1
}

fn os<T>(path: &str, r: std::io::Result<T>) -> R<T> {
    r.map_err(|e| crate::dashboard::store::py::PyStoreError::os(path, &e).into())
}

/// Removes a partial or rolled-back file; a failed removal is logged, never raised over the caller's error.
pub(crate) fn discard(path: &Path) {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(error = %e, path = %path.display(), "partial file not removed");
    }
}

/// Fills the just-created `f` at `path` and fsyncs it; on any error removes `path`.
///
/// Why: a write error after the exclusive create left a partial draft that
/// the next-number scan then counted as whole (#12283).
/// What: `fill`, then `sync_all`; on Err, [`discard`] and the write error.
/// Test: `instructions_adr_partial_write_is_removed`.
pub(super) fn fill_or_remove(
    mut f: File,
    path: &Path,
    fill: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let r = fill(&mut f).and_then(|()| f.sync_all());
    if r.is_err() {
        drop(f);
        discard(path);
    }
    r
}

/// Creates `path` from `fill` when absent, never leaving a partial file there.
///
/// Why: `write` then `exists()` let one failed write skip a partial
/// template, README or INDEX forever (#12283).
/// What: fills and fsyncs a sibling `.<name>.<pid>.tmp`, hard-links it to
/// `path` (no clobber: a file that appeared meanwhile, with any rows
/// appended to it, is kept), then removes the temp.
/// Test: `instructions_adr_layout_never_publishes_a_partial_file`.
pub(super) fn publish_new(
    path: &Path,
    fill: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let f = File::create(&tmp)?;
    fill_or_remove(f, &tmp, fill)?;
    let linked = match std::fs::hard_link(&tmp, path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        r => r,
    };
    discard(&tmp);
    linked
}

fn ensure_layout(dir: &str, date: &str) -> R<()> {
    os(dir, std::fs::create_dir_all(dir))?;
    for (name, body) in [
        ("template.md", TEMPLATE.to_owned()),
        ("README.md", README.to_owned()),
        ("INDEX.md", index_head(date)),
    ] {
        let p = join(dir, name);
        if !Path::new(&p).exists() {
            // #12283: temp + fsync + link, so a failure leaves no partial file.
            os(
                &p,
                publish_new(Path::new(&p), |f| f.write_all(body.as_bytes())),
            )?;
        }
    }
    Ok(())
}

fn head(v: &str, n: usize) -> String {
    v.chars().take(n).collect()
}

/// `render(number, code, data, slug, date)`: the draft ADR's text.
fn render(number: u32, code: &str, data: &PyValue, slug: &str, date: &str) -> String {
    let title = collapse_space(&get(data, "title").map(py_str).unwrap_or_default());
    let scope = if slug == OWN {
        "- **Scope:** Project-wide".to_owned()
    } else {
        format!("- **Scope:** Project `{slug}`")
    };
    let rev = get(data, "rev").map(py_str).unwrap_or_default();
    let mut out = vec![
        format!("# {number:04}. {title}"),
        String::new(),
        "- **Status:** Proposed".into(),
        format!("- **Date:** {date}"),
        scope,
        "- **Reversibility Cost:** Medium — draft estimate; the reviewer confirms it".into(),
        format!(
            "- **Decision Drivers:** owner instruction {code} ({})",
            text(data, "scope")
        ),
        "- **Supersedes / Superseded by:** —".into(),
        String::new(),
        "## Context".into(),
        String::new(),
        format!(
            "Draft converted from the owner instruction {code}@r{rev} on the Architect dashboard ({date}). The instruction is the Architect's distilled wording; the owner's own words that support it are quoted below."
        ),
        String::new(),
    ];
    for x in list(data, "sources") {
        let c = get(x, "cite").cloned().unwrap_or(PyValue::Null);
        out.push(format!(
            "- {} ({}, {} {}, `{}`): “{}”",
            text(x, "sid"),
            text(x, "role"),
            text(&c, "channel"),
            head(text(&c, "ts"), 10),
            text(&c, "ref"),
            collapse_space(text(x, "quote"))
        ));
    }
    let hist: Vec<&PyValue> = list(data, "history")
        .iter()
        .filter(|h| {
            matches!(
                text(h, "change"),
                "create" | "amend" | "confirm" | "supersede"
            )
        })
        .collect();
    if !hist.is_empty() {
        out.extend(["".into(), "Instruction history:".into(), "".into()]);
        for h in hist {
            let rev = get(h, "rev").map(py_str).unwrap_or_default();
            out.push(format!(
                "- r{rev} {} {} by {}",
                text(h, "change"),
                head(text(h, "at"), 10),
                text(h, "by")
            ));
        }
    }
    let wording = collapse_space(text(data, "text"));
    for line in [
        "",
        "## Decision",
        "",
        &format!("We will follow the instruction as currently worded: {wording}"),
        "",
        "## Consequences",
        "",
        "Draft: the costs, risks and follow-up work are not yet written. Complete this section before acceptance.",
        "",
        "## Related Decisions",
        "",
        "Draft: not yet vetted. Sweep `docs/adr/INDEX.md` and record one verdict per affected prior ADR before acceptance.",
        "",
    ] {
        out.push(line.to_owned());
    }
    out.join("\n")
}

/// `relpath(path, repo)`: relative inside the repo, else as given.
fn relpath(path: &str, repo: &str) -> String {
    let base = abspath(repo, Path::new("/"));
    let full = abspath(path, Path::new("/"));
    full.strip_prefix(&format!("{base}/"))
        .map_or_else(|| path.to_owned(), str::to_owned)
}

/// A written draft: its `adrs` entry, its path (removed on a failed record write) and its INDEX row.
pub(crate) struct Converted {
    pub(crate) entry: PyValue,
    pub(crate) path: String,
    pub(crate) index: (String, String),
}

/// `convert(code, data, project, ts)`: write the draft ADR; nothing else is touched.
pub(crate) fn convert(
    ctx: &Ctx,
    code: &str,
    data: &PyValue,
    project: &str,
    ts: &str,
) -> R<Converted> {
    let (slug, repo) = resolve_project(ctx, project)?;
    let dir = join(&join(&repo, "docs"), "adr");
    let date = head(ts, 10);
    ensure_layout(&dir, &date)?;
    let stub = kebab(&get(data, "title").map(py_str).unwrap_or_default());
    let mut claimed = None;
    for _ in 0..20 {
        let n = next_number(&dir);
        let path = join(&dir, &format!("{n:04}-{stub}.md"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(f) => {
                let body = render(n, code, data, &slug, &date);
                // #12283: fsynced; a failed write removes the partial draft.
                os(
                    &path,
                    fill_or_remove(f, Path::new(&path), |f| f.write_all(body.as_bytes())),
                )?;
                claimed = Some((n, path));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return os(&path, Err(e)),
        }
    }
    let Some((n, path)) = claimed else {
        return refuse(format!("could not claim an ADR number in {dir}"));
    };
    let title = collapse_space(&get(data, "title").map(py_str).unwrap_or_default());
    let scope = if slug == OWN {
        "Project-wide".to_owned()
    } else {
        slug.clone()
    };
    let row = format!(
        "| [{n:04}]({n:04}-{stub}.md) | {title} | Proposed | Draft from instruction {code}. | {scope} |\n"
    );
    let entry = dict(vec![
        ("path", s(&relpath(&path, &repo))),
        ("number", int(i64::from(n))),
        ("title", s(&title)),
        ("project", s(&slug)),
        ("status", s("draft")),
        ("linked_at", s(ts)),
        ("relation", s("converted")),
    ]);
    Ok(Converted {
        entry,
        path,
        index: (join(&dir, "INDEX.md"), row),
    })
}

/// Appends the INDEX row of a draft, after ending a torn last line; fsynced.
pub(crate) fn write_index((path, row): &(String, String)) -> R<()> {
    // #12283: the torn-tail repair and fsync of `append`.
    os(path, super::append_repaired(Path::new(path), row, true))
}

/// `TITLE_RE`: `# NNNN. Title` on its own line; (number, title).
fn title_line(body: &str) -> Option<(i64, String)> {
    body.split('\n').find_map(|l| {
        let rest = l.strip_prefix('#')?;
        let rest2 = rest.trim_start_matches(is_space);
        if rest2.len() == rest.len() {
            return None;
        }
        let (num, tail) = (rest2.get(..4)?, rest2.get(4..)?);
        let tail = tail.strip_prefix('.')?;
        let t0 = tail.trim_start_matches(is_space);
        let t = t0.trim_end_matches(is_space);
        (num.bytes().all(|b| b.is_ascii_digit()) && tail.len() > t0.len() && !t.is_empty())
            .then(|| (num.parse().ok(), t.to_owned()))
            .and_then(|(n, t)| n.map(|n| (n, t)))
    })
}

/// `STATUS_RE`: `- **Status:** <value>`.
fn status_line(body: &str) -> Option<String> {
    body.split('\n').find_map(|l| {
        let rest = l.strip_prefix('-')?;
        let r2 = rest.trim_start_matches(is_space);
        let v = r2.strip_prefix("**Status:**")?;
        let v2 = v.trim_start_matches(is_space).trim_end_matches(is_space);
        (r2.len() < rest.len() && v2.len() < v.len() && !v2.is_empty()).then(|| v2.to_owned())
    })
}

/// `link(path, project, ts)`: the `adrs` entry for an existing ADR file.
pub(crate) fn link(ctx: &Ctx, path: &str, project: &str, ts: &str) -> R<PyValue> {
    let (slug, repo) = resolve_project(ctx, project)?;
    let full = if path.starts_with('/') {
        path.to_owned()
    } else {
        join(&repo, path)
    };
    if !Path::new(&full).is_file() {
        return refuse(format!("no ADR file at {full}"));
    }
    let body = os(&full, std::fs::read_to_string(&full))?;
    let (Some((number, title)), Some(status)) = (title_line(&body), status_line(&body)) else {
        return refuse(format!(
            "{full} is not in the ADR format (needs '# NNNN. Title' and a '- **Status:**' line)"
        ));
    };
    Ok(dict(vec![
        ("path", s(&relpath(&full, &repo))),
        ("number", int(number)),
        ("title", s(&title)),
        ("project", s(&slug)),
        ("status", s(status_of(&status)?)),
        ("linked_at", s(ts)),
        ("relation", s("linked")),
    ]))
}
