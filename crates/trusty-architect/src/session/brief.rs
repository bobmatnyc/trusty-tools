//! `trusty-architect-session relaunch-brief`: the port of `relaunch_brief.py`,
//! the one relaunch-resume brief and the per-session text rendered from it
//! (#12289 W3a-1b; the one-brief rule is #10571).
//!
//! Why: one brief for every relaunched PM, edited in place and tracked by
//! the checkout's git, instead of one near-identical file per session.
//! What: [`render`] fills a template's placeholders with `str.replace`
//! semantics (a path may hold braces); [`wanted`] is the brief's full text,
//! the existing header through its first H1 kept; [`sync`] rewrites the file
//! atomically only when that text differs. [`run`] is the command line:
//! `sync <path>`, `render datg <digest-command>`, `render dbatg <ledger-dir>
//! [<cron-prompts-path>]`; `render` prints no trailing newline.
//! `session-relaunch` still runs the Python (`relaunch.rs`); nothing calls
//! this port yet.
//! Departures, each named at its site with `#12289`: a failed sync is one
//! `relaunch-brief: <error>` line, exit 1 (the script prints a traceback);
//! the usage text names the port.
//! Test: `tests/session_posted_brief_parity.rs`.

use std::path::Path;

use crate::spec_drift::Outcome;

/// The datg placeholder.
const DIGEST: &str = "{DIGEST_COMMAND}";
/// The dbatg ledger placeholder.
const LEDGER: &str = "{LEDGER_DIR}";
/// The dbatg cron-prompts placeholder.
const CRONS: &str = "{CRON_PROMPTS_SENTENCE}";

/// `TEMPLATES["datg"]`.
const DATG: &str = "You were relaunched onto the new Claude account. Resume from your Intent \
Ledger: run {DIGEST_COMMAND}; do not run session_context_catchup and do not run \
/tm-session-resume. Session crons died with the old process: re-create each cron listed in \
the digest once, then continue the work in next.";

/// `TEMPLATES["dbatg"]`.
const DBATG: &str = "You were relaunched onto the new Claude account. Resume from your Intent \
Ledger: read its digest with your dbatg MCP tool (ledger folder {LEDGER_DIR}); do not use \
datg.py, do not run session_context_catchup and do not run /tm-session-resume. Session crons \
died with the old process: re-create each cron listed in the digest once.{CRON_PROMPTS_SENTENCE} \
Then continue the work in next.";

/// `TITLE`: the H1 of a brief that has none.
const TITLE: &str = "# PM relaunch resume (session-relaunch.sh --il)";

/// `BODY` up to the datg text.
const BODY_HEAD: &str = r#"
One brief for every PM that `scripts/session-relaunch.sh --il` relaunches onto a new Claude account. The script fills
the placeholders for that session and types the text into its pane after the relay marker
(`[<Name> Architect HH:MMZ] Architect answer: `, <Name> from local/architect.json). The text lives in `scripts/relaunch_brief.py`; a rerun rewrites this
file only when that text changes, and git keeps the history (the owner: "similar briefs should be edited, not
duplicated, use local git to track changes.").

## Parameters

- `{DIGEST_COMMAND}`: `python3 <architect>/scripts/datg.py --project <project-dir> digest`, with
  ` --session <name>` before `digest` when the relaunch passed `--il-session <name>`.
- `{LEDGER_DIR}`: the session's dbatg ledger folder, `<project-dir>/.trusty-mpm/dbatg/<uuid or name>`.
- `{CRON_PROMPTS_SENTENCE}`: empty, or ` The full cron prompts are in <ledger>/cron-prompts.md.` when that file exists.

## Text for a datg ledger

```text
"#;

/// `BODY` between the two texts.
const BODY_MID: &str = "\n```\n\n## Text for a dbatg ledger\n\n```text\n";

/// `BODY` after the dbatg text.
const BODY_TAIL: &str = "\n```\n";

/// A `relaunch-brief` step that could not complete.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BriefError {
    /// `render` was asked for a kind other than `datg` or `dbatg`.
    #[error("unknown ledger kind: {0}")]
    Kind(String),
    /// The brief could not be read or written.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: String,
        /// The error.
        #[source]
        source: std::io::Error,
    },
    /// The brief is not UTF-8.
    #[error("{0}: not UTF-8")]
    NotUtf8(String),
}

/// `BODY`: the brief below its header.
fn body() -> String {
    [BODY_HEAD, DATG, BODY_MID, DBATG, BODY_TAIL].concat()
}

/// The resume text for one session: the template with its placeholders
/// filled literally (`str.replace`, datg's value first for dbatg).
///
/// # Errors
/// [`BriefError::Kind`] for a kind other than `datg` or `dbatg`.
pub fn render(kind: &str, value: &str, crons_path: &str) -> Result<String, BriefError> {
    match kind {
        "datg" => Ok(DATG.replace(DIGEST, value)),
        "dbatg" => {
            let sentence = if crons_path.is_empty() {
                String::new()
            } else {
                format!(" The full cron prompts are in {crons_path}.")
            };
            Ok(DBATG.replace(LEDGER, value).replace(CRONS, &sentence))
        }
        other => Err(BriefError::Kind(other.to_owned())),
    }
}

/// The brief's full text: `existing`'s lines through its first `# ` line,
/// or [`TITLE`], then the body. An empty or missing file has no header.
pub fn wanted(existing: Option<&str>) -> String {
    let lines: Vec<&str> = existing
        .filter(|e| !e.is_empty())
        .map_or_else(Vec::new, |e| e.split('\n').collect());
    match lines.iter().position(|l| l.starts_with("# ")) {
        Some(i) => format!("{}\n{}", lines[..=i].join("\n"), body()),
        None => format!("{TITLE}\n{}", body()),
    }
}

/// Writes the brief at `path` only when its text differs from [`wanted`].
///
/// Why: a rerun must not touch an unchanged brief, so git shows only real
/// edits and a stamped brief id in the header survives.
/// What: reads the file as Python's text mode does (`\r\n` and `\r` read
/// as `\n`; a missing file is none); when the text differs, creates the
/// parent directory and writes `<path>.tmp.<pid>`, then renames it over
/// `path`. Returns true when it wrote.
/// Test: `relaunch_brief_goldens_replay` (the sync cases).
///
/// # Errors
/// [`BriefError::Io`] when the file cannot be read (other than missing) or
/// written; [`BriefError::NotUtf8`] when it is not UTF-8.
pub fn sync(path: &Path) -> Result<bool, BriefError> {
    let shown = || path.display().to_string();
    let io = |source: std::io::Error| BriefError::Io {
        path: shown(),
        source,
    };
    let have = match std::fs::read(path) {
        Ok(bytes) => Some(
            String::from_utf8(bytes)
                .map_err(|_| BriefError::NotUtf8(shown()))?
                .replace("\r\n", "\n")
                .replace('\r', "\n"),
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(io(e)),
    };
    let want = wanted(have.as_deref());
    if have.as_deref() == Some(want.as_str()) {
        return Ok(false);
    }
    let abs = std::path::absolute(path).map_err(io)?;
    if let Some(dir) = abs.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp.{}", std::process::id()));
    std::fs::write(&tmp, want).map_err(io)?;
    std::fs::rename(&tmp, path).map_err(io)?;
    Ok(true)
}

fn out(stdout: String, stderr: String, code: i32) -> Outcome {
    Outcome {
        stdout,
        stderr,
        code,
    }
}

/// `relaunch_brief.py <args>`: `sync <path>` (exit 0, prints nothing) or
/// `render <kind> <value> [<crons>]` (the text, no newline); anything else
/// prints the usage, exit 2.
pub fn run(args: &[String]) -> Outcome {
    let me = format!("{} relaunch-brief", super::cli::PROG);
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let rendered = match a.as_slice() {
        ["sync", path] => {
            return match sync(Path::new(path)) {
                Ok(_) => out(String::new(), String::new(), 0),
                // #12289: departure: one line, where the script prints a traceback.
                Err(e) => out(String::new(), format!("{me}: {e}\n"), 1),
            };
        }
        ["render", "datg", value] => render("datg", value, ""),
        ["render", "dbatg", value] => render("dbatg", value, ""),
        ["render", "dbatg", value, crons] => render("dbatg", value, crons),
        _ => {
            // #12289: departure: the usage names the port.
            let usage = format!(
                "usage: {me} sync <brief-path>\n       {me} render datg <digest-command>\n       \
                 {me} render dbatg <ledger-dir> [<cron-prompts-path>]\n"
            );
            return out(String::new(), usage, 2);
        }
    };
    match rendered {
        Ok(text) => out(text, String::new(), 0),
        Err(e) => out(String::new(), format!("{me}: {e}\n"), 1),
    }
}
