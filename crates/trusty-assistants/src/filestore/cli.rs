//! `ta files scan|log`: scan an assistant's store, or print its change log.
//!
//! Why: the owner checks what changed in a store without waiting for the
//! Runner's next scan, and reads the log without opening SQLite.
//! What: [`run`] parses the flags by hand. `--assistant <id>` picks one
//! instance; without it every instance under the assistants root is used
//! (for `scan`, every one that declares `project_dir`; for `log`, every one
//! with a record). `scan` prints one summary per store and each path it
//! could not read on stderr; a scan error or an unread path fails the
//! command after the other stores ran. `log` prints the newest `--limit`
//! (default 20) changes and incomplete scans, newest first: never file
//! contents.
//! Test: `super::tests::log_lines_show_no_content`.

use anyhow::{Result, bail};
use chrono::{SecondsFormat, TimeZone, Utc};

use super::{
    Change, ChangeKind, FILESTORE_DIR, FileStoreError, Options, Record, ScanRow, scan_home,
};
use crate::assistants::{AssistantHome, AssistantInstanceId};

/// `ta files --help`.
pub const FILES_USAGE: &str = concat!(
    "Usage:\n  ",
    env!("TA_BIN_NAME"),
    " files scan [--assistant <id>]\n  ",
    env!("TA_BIN_NAME"),
    " files log [--assistant <id>] [--limit <n>]\n\n\
An assistant's store is its project_dir. scan records what changed there\n\
since the last scan (add, modify, delete, rename) as `outside`; ta's own\n\
writes are recorded as `assistant` when they happen. The record is\n\
<home>/filestore/filestore.sqlite3, outside the store; .git and secret\n\
names are skipped and links are never followed. log prints recent changes\n\
with sizes and sha256 digests, never file contents, and each scan that\n\
could not read the whole store (it records no delete). Without --assistant,\n\
every instance is used.\n",
);

/// The default `log --limit`.
const DEFAULT_LIMIT: usize = 20;

/// `ta files <verb> …`.
/// Test: `super::tests::log_lines_show_no_content`.
pub async fn run(words: &[String]) -> Result<()> {
    let Some((verb, rest)) = words.split_first() else {
        print!("{FILES_USAGE}");
        return Ok(());
    };
    if matches!(verb.as_str(), "help" | "--help" | "-h") || rest.iter().any(|w| w == "--help") {
        print!("{FILES_USAGE}");
        return Ok(());
    }
    let (assistant, limit) = flags(verb, rest)?;
    let homes = homes(assistant.as_deref())?;
    let words_verb = verb.clone();
    // Scans and reads are blocking filesystem and SQLite work.
    tokio::task::spawn_blocking(move || match words_verb.as_str() {
        "scan" => scan_all(&homes, assistant.is_some()),
        _ => log_all(&homes, limit),
    })
    .await?
}

/// `(--assistant, --limit)`; any other word is refused.
fn flags(verb: &str, rest: &[String]) -> Result<(Option<String>, usize)> {
    if !matches!(verb, "scan" | "log") {
        bail!("unknown files verb `{verb}`; {}", short_usage());
    }
    let mut assistant = None;
    let mut limit = None;
    let mut words = rest.iter();
    while let Some(word) = words.next() {
        let slot = match word.as_str() {
            "--assistant" => &mut assistant,
            "--limit" if verb == "log" => &mut limit,
            other => bail!("unexpected `{other}`; {}", short_usage()),
        };
        if slot.is_some() {
            bail!("`{word}` given twice");
        }
        let Some(value) = words.next() else {
            bail!("`{word}` needs a value");
        };
        *slot = Some(value.clone());
    }
    let limit = match limit {
        None => DEFAULT_LIMIT,
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) if n > 0 => n,
            _ => bail!("`--limit` takes a whole number above 0"),
        },
    };
    Ok((assistant, limit))
}

fn short_usage() -> String {
    format!(
        "usage: {} files scan|log [--assistant <id>] [--limit <n>]",
        env!("TA_BIN_NAME")
    )
}

/// The one named home (it must exist), or every home under the root.
fn homes(assistant: Option<&str>) -> Result<Vec<AssistantHome>> {
    if let Some(id) = assistant {
        return Ok(vec![crate::ask::daemon::resolve_home(None, id)?]);
    }
    let root = crate::assistants::assistants_root()?;
    let ids: Vec<AssistantInstanceId> = crate::assistants::list_instances(&root)?;
    Ok(ids
        .into_iter()
        .map(|id| AssistantHome::under(&root, id))
        .collect())
}

/// Scan each home; `named` makes a missing `project_dir` an error too.
fn scan_all(homes: &[AssistantHome], named: bool) -> Result<()> {
    let mut failed = 0usize;
    for home in homes {
        let id = home.id();
        match scan_home(home, &Options::default()) {
            Ok(report) => {
                println!("{id}: {}", report.summary());
                for issue in &report.issues {
                    eprintln!(
                        "{id}: not read `{}` ({}); its recorded state is kept",
                        issue.path.escape_debug(),
                        issue.reason
                    );
                }
                if !report.issues.is_empty() {
                    failed += 1;
                }
            }
            Err(FileStoreError::NoProjectDir { .. }) if !named => {
                println!("{id}: no project_dir; skipped");
            }
            Err(e) => {
                eprintln!("{id}: not scanned: {e}");
                failed += 1;
            }
        }
    }
    if failed > 0 {
        bail!("{failed} store(s) not fully scanned");
    }
    Ok(())
}

/// Print each home's newest `limit` changes.
fn log_all(homes: &[AssistantHome], limit: usize) -> Result<()> {
    let prefix = homes.len() > 1;
    for home in homes {
        let id = home.id();
        let dir = home.path().join(FILESTORE_DIR);
        let Some(record) = Record::open_existing(&dir, Options::default().busy_timeout)? else {
            if !prefix {
                println!("{id}: no file store record yet; run `files scan` first");
            }
            continue;
        };
        // Changes and incomplete scans, newest first, `limit` in all.
        let mut lines: Vec<(i64, String)> = record
            .recent(limit)?
            .iter()
            .map(|c| (c.at_ms, log_line(c)))
            .chain(
                record
                    .incomplete_scans(limit)?
                    .iter()
                    .map(|r| (r.at_ms, scan_line(r))),
            )
            .collect();
        lines.sort_by_key(|a| std::cmp::Reverse(a.0));
        lines.truncate(limit);
        for (_, line) in lines {
            if prefix {
                println!("{id}\t{line}");
            } else {
                println!("{line}");
            }
        }
    }
    Ok(())
}

/// An incomplete scan as one line: no delete was recorded by it.
/// Test: `super::tests::an_incomplete_scan_is_logged_and_records_no_delete`.
pub fn scan_line(r: &ScanRow) -> String {
    format!(
        "scan\t{}\tincomplete\tseen={}\tblind={}\terrors={}\thashed={}\t(no delete recorded)",
        rfc3339(r.at_ms),
        r.seen,
        r.blind,
        r.errors,
        r.hashed
    )
}

fn rfc3339(at_ms: i64) -> String {
    Utc.timestamp_millis_opt(at_ms)
        .single()
        .map(|t| t.to_rfc3339_opts(SecondsFormat::Secs, true))
        .unwrap_or_else(|| at_ms.to_string())
}

/// One change as a tab-separated line: seq, time, kind, who, path, size and
/// the first 12 hex digits of each digest. Paths are escaped for the terminal.
/// Test: `super::tests::log_lines_show_no_content`.
pub fn log_line(c: &Change) -> String {
    let at = rfc3339(c.at_ms);
    let short = |d: &Option<String>| {
        d.as_deref()
            .map(|d| d.chars().take(12).collect::<String>())
            .unwrap_or_else(|| "-".into())
    };
    let path = match &c.old_path {
        Some(old) => format!("{} <- {}", c.path.escape_debug(), old.escape_debug()),
        None if c.path.is_empty() => "(store)".to_string(),
        None => c.path.escape_debug().to_string(),
    };
    let size = c.size.map_or_else(|| "-".into(), |s| s.to_string());
    // A baseline row's size is the number of tracked paths, not bytes.
    let label = if c.kind == ChangeKind::Baseline {
        "files"
    } else {
        "size"
    };
    format!(
        "{}\t{at}\t{}\t{}\t{path}\t{label}={size}\tsha256={}\tprev={}",
        c.seq,
        c.kind.as_str(),
        c.who.as_str(),
        short(&c.sha256),
        short(&c.prev_sha256)
    )
}
