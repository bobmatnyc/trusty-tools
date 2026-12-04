//! `il-archive.py pm-ledger prune --project DIR [--days N]` (SPEC-IL-01 section 3.4, #12294 W3e-2).
//!
//! Why: `archive.jsonl` is the only copy of a closed ledger item, so a line
//! leaves it only after its memory note is written and the line is safe in
//! `archive-<YYYYMM>.jsonl`.
//! What: under the ledger lock (the il port's bounded lock, which
//! reconciles the archive first), [`prune`] loads `state.json`, picks the
//! lines closed at least N days ago, writes them to the project's palace,
//! appends them to `archive-<YYYYMM>.jsonl` (fsynced), rewrites
//! `archive.jsonl` without them and logs one `update` line.
//! Test: `ilarchive_goldens_replay_against_the_port` (`pm-ledger-*` cases),
//! `an_unreadable_archive_fails_closed`.

use std::io::Write;
use std::path::Path;

use super::dashboard::Streams;
use super::{ArchiveError, Memory, batch_lines, one_line, palace_line, write_note};
use crate::il::Json;
use crate::il::store::{LOCK_WAIT, Where, append_lines, atomic_write, load_state, lock, resolve};
use crate::il::time::{Shape, strptime};
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::splitlines;
use crate::pyval::{get, truthy};

/// One picked line: its index in the file, kind, id and the parsed item.
struct Picked {
    index: usize,
    kind: String,
    id: String,
    item: PyValue,
    when: i64,
}

/// A string field the script joins into text; #12294: anything else is an error before any write.
fn text_of(v: &PyValue, what: &str) -> Result<String, ArchiveError> {
    match v {
        PyValue::Str(s) => Ok(s.clone()),
        // #12294: the script crashes (TypeError) at this point; the port stops with one line.
        _ => Err(ArchiveError::Other(format!(
            "TypeError: archive item {what} is not a string"
        ))),
    }
}

/// `read_archive(path)`: `(raw line, record)` per line; a missing file is empty.
///
/// # Errors
/// #12294: a file that exists but cannot be read (the script reads it as empty).
fn read_archive(path: &Path) -> Result<Vec<(String, Option<PyValue>)>, ArchiveError> {
    let text = match std::fs::read(path) {
        Ok(b) => String::from_utf8(b)
            .map_err(|_| ArchiveError::Other(format!("{} is not UTF-8 text", path.display())))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        // #12294: an unreadable archive.jsonl is an error, never an empty archive.
        Err(e) => {
            return Err(ArchiveError::Other(format!(
                "cannot read {}: {}",
                path.display(),
                crate::writers::errno_text(&e, &path.to_string_lossy())
            )));
        }
    };
    Ok(splitlines(&text)
        .into_iter()
        .map(|ln| {
            let r = loads(ln).ok().filter(|r| matches!(r, PyValue::Dict(_)));
            (ln.to_owned(), r)
        })
        .collect())
}

/// `ledger_line(kind, o, when)`.
fn ledger_line(p: &Picked) -> String {
    let or_dash = |s: String| if s.is_empty() { "-".to_owned() } else { s };
    [
        format!(
            "{} {}",
            p.id,
            crate::il::time::fmt_min(p.when)
                .get(..10)
                .unwrap_or_default()
        ),
        p.kind.clone(),
        one_line(get(&p.item, "title")),
        format!("answer: {}", or_dash(one_line(get(&p.item, "answer")))),
        format!("outcome: {}", or_dash(one_line(get(&p.item, "outcome")))),
    ]
    .join(" | ")
}

/// What one `pm-ledger prune` run needs.
pub(crate) struct Ledger<'a> {
    /// `os.path.abspath(--project)`.
    pub(crate) project: String,
    /// `--projects-dir` as given (printed) and as read.
    pub(crate) projects_shown: String,
    pub(crate) projects_dir: &'a Path,
    pub(crate) env: &'a dyn Fn(&str) -> Option<String>,
    pub(crate) memory: &'a Memory<'a>,
    pub(crate) dry_run: bool,
    /// `now` in Unix seconds, and the cutoff in seconds.
    pub(crate) now: i64,
    pub(crate) cutoff: f64,
}

/// `cmd_pm_ledger(a, now)`: the exit code; see the module doc.
pub(crate) fn prune(l: &Ledger<'_>, s: &mut Streams) -> i32 {
    match locked(l, s) {
        Ok(code) => code,
        Err(Fail::Datg(e)) => {
            s.err.push_str(&format!("error: {e}\n"));
            2
        }
        Err(Fail::Archive(e @ ArchiveError::Memory(_))) => {
            s.err
                .push_str(&format!("error: {e}; archive.jsonl untouched\n"));
            1
        }
        Err(Fail::Archive(e)) => {
            s.err.push_str(&format!("error: {e}\n"));
            1
        }
    }
}

enum Fail {
    /// `DatgError`: exit 2.
    Datg(String),
    /// Exit 1.
    Archive(ArchiveError),
}

impl From<ArchiveError> for Fail {
    fn from(e: ArchiveError) -> Self {
        Fail::Archive(e)
    }
}

fn locked(l: &Ledger<'_>, s: &mut Streams) -> Result<i32, Fail> {
    let var = |k: &str| (l.env)(k).filter(|v| !v.is_empty());
    let w = Where {
        project: l.project.clone().into(),
        session: None,
        state_dir: var("DATG_STATE_DIR").map(Into::into),
        env_session: var("DATG_SESSION"),
        tmux_pane: var("TMUX_PANE"),
    };
    let paths = resolve(&w).map_err(|e| Fail::Datg(e.to_string()))?;
    // #12294: the il port's lock waits at most LOCK_WAIT; the script blocks forever.
    let _guard = lock(&paths, LOCK_WAIT).map_err(|e| Fail::Datg(e.to_string()))?;
    crate::il::prune::reconcile_archive(&paths, false)
        .map_err(|e| ArchiveError::Other(e.to_string()))?;
    let st = load_state(&paths).map_err(|e| Fail::Datg(e.to_string()))?;
    let rows = read_archive(&paths.archive)?;
    let mut picked = Vec::new();
    for (index, (_, r)) in rows.iter().enumerate() {
        let Some(r) = r.as_ref().filter(|r| truthy(r)) else {
            continue;
        };
        let when = match get(r, "closed_at") {
            Some(PyValue::Str(t)) => strptime(t, Shape::Minute),
            _ => None,
        };
        let item = get(r, "item").filter(|i| matches!(i, PyValue::Dict(_)));
        let (Some(item), Some(when)) = (item, when) else {
            continue;
        };
        let Some(id) = get(item, "id").filter(|v| truthy(v)) else {
            continue;
        };
        if when as f64 > l.cutoff {
            continue;
        }
        let kind = match get(r, "kind").filter(|v| truthy(v)) {
            Some(k) => text_of(k, "kind")?,
            None => "item".to_owned(),
        };
        picked.push(Picked {
            index,
            kind,
            id: text_of(id, "id")?,
            item: item.clone(),
            when,
        });
    }
    let ids: Vec<&str> = picked.iter().map(|p| p.id.as_str()).collect();
    let name = Path::new(&l.project)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let verb = if l.dry_run {
        "dry-run: would archive"
    } else {
        "archiving"
    };
    let shown = if ids.is_empty() {
        "-".to_owned()
    } else {
        ids.join(", ")
    };
    s.line(&format!(
        "{verb} pm-ledger {name}: {} items: {shown}",
        ids.len()
    ));
    if l.dry_run || picked.is_empty() {
        return Ok(0);
    }
    let Some(palace) = palace_line(&name, l.projects_dir)? else {
        s.line(&format!(
            "no palace for project {name} in {}; archive.jsonl kept",
            l.projects_shown
        ));
        return Ok(0);
    };
    let date = crate::il::time::fmt_min(l.now);
    let tags: Vec<String> = ["archive", "pm-ledger", "pruned", &date[..10]]
        .map(str::to_owned)
        .into();
    let lines: Vec<String> = picked.iter().map(ledger_line).collect();
    for body in batch_lines(&lines, super::NOTE_MAX) {
        let drawer = write_note(l.memory, &body, &palace, &tags)?;
        let cli = if drawer.is_empty() { "-" } else { &drawer };
        s.line(&format!("note written palace={palace} cli={cli}"));
    }
    let gone: Vec<usize> = picked.iter().map(|p| p.index).collect();
    let month: String = date[..7].replace('-', "");
    let kept = paths.dir.join(format!("archive-{month}.jsonl"));
    let moved: String = rows
        .iter()
        .enumerate()
        .filter(|(i, _)| gone.contains(i))
        .map(|(_, (ln, _))| format!("{ln}\n"))
        .collect();
    append_fsync(&kept, moved.as_bytes()).map_err(|e| {
        ArchiveError::Other(format!(
            "cannot append to {}: {}",
            kept.display(),
            crate::writers::errno_text(&e, &kept.to_string_lossy())
        ))
    })?;
    let rest: String = rows
        .iter()
        .enumerate()
        .filter(|(i, _)| !gone.contains(i))
        .map(|(_, (ln, _))| format!("{ln}\n"))
        .collect();
    atomic_write(&paths.archive, rest.as_bytes(), false)
        .map_err(|e| ArchiveError::Other(e.to_string()))?;
    let note: String = format!("memory-archived {}: {}", ids.len(), ids.join(", "))
        .chars()
        .take(200)
        .collect();
    let rec = crate::il::json::obj([
        ("t", Json::from(date)),
        ("id", Json::from(format!("{}-archive", st.s("code")))),
        ("ev", Json::from("update")),
        ("note", Json::from(note)),
    ]);
    // #12294: the il port's one-write append (repairs a torn tail first).
    append_lines(&paths.log, format!("{}\n", rec.dump()).as_bytes())
        .map_err(|e| ArchiveError::Other(e.to_string()))?;
    s.line(&format!(
        "removed {} from {}; kept in {}",
        ids.len(),
        paths.archive.display(),
        kept.display()
    ));
    Ok(0)
}

/// `open(kept, "a")`, write, flush, `os.fsync`.
fn append_fsync(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    f.write_all(bytes)?;
    f.flush()?;
    f.sync_all()
}
