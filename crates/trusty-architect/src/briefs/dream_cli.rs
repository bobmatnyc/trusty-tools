//! `dream_catchup.py`'s command line (#12285).
//!
//! Why: the poller's `dream` alert tells the Architect to run this, then hand
//! the digest to a research agent; the port writes the same file and prints
//! the same summary line.
//! What: [`run`] parses `--since`, `--out`, `--root`, `--transcripts` and
//! `--log` as argparse does; `since` is `--since`, else the dream log's last
//! stamp. It reads the prompts and the answered items (the store at
//! `--root`, else `DASHBOARD_ROOT`, else `<checkout>/local/owner-queue`, in
//! `DASHBOARD_FORMAT`, plus its pruned log), writes
//! `<out>/<local date>-digest.md` and prints one `digest=...` line. The
//! transcript directory defaults to `<claude_config_dir>/projects/<the
//! checkout path, non-alphanumerics as ->`, the owner's name to
//! `Config::owner_name` (#12277).
//! A transcript or pruned log that exists but cannot be read exits 1 with the
//! traceback's last line and writes no digest (#12285).
//! Divergence: a failed store read prints `RuntimeError: dashboard-db list
//! items failed: <error>` with the port's error text.
//! Test: `dream_cli_matches_python_goldens` (tests/briefs_parity.rs),
//! `dream_cli_fails_closed_on_unreadable_transcript` (tests/dream_fail_closed.rs).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::dream::{answered_items, last_logged, owner_prompts, pruned_path, render};
use super::morning::{host_zone, localtime_target};
use crate::argparse::{self, HELP, Opt, Parsed};
use crate::clock::Clock;
use crate::dashboard::Store;
use crate::dashboard::store::{Format, ListQuery};
use crate::poller::steps::usage::UtcTime;
use crate::transcript::parse_ts;
use crate::writers::{Outcome, no_checkout, outcome};

/// The script's name in its own messages.
pub const PROG: &str = "dream_catchup.py";
const USAGE: &str = "usage: dream_catchup.py [-h] [--since SINCE] [--out OUT] [--root ROOT]\n                        [--transcripts TRANSCRIPTS] [--log LOG]\n";
const fn val(long: &'static str) -> Opt {
    Opt {
        long,
        short: None,
        value: true,
    }
}
const OPTS: [Opt; 6] = [
    HELP,
    val("--since"),
    val("--out"),
    val("--root"),
    val("--transcripts"),
    val("--log"),
];

/// What one run reads from its surroundings.
pub struct Options {
    /// The Architect checkout, when found.
    pub checkout: Option<PathBuf>,
    /// The process environment.
    pub environ: Vec<(String, String)>,
    /// Wall time.
    pub clock: Arc<dyn Clock + Send + Sync>,
}

/// `textwrap.fill(text, 78)`: greedy, whitespace-separated.
fn fill(text: &str, width: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(l) if l.chars().count() + 1 + word.chars().count() <= width => {
                l.push(' ');
                l.push_str(word);
            }
            _ => lines.push(word.to_owned()),
        }
    }
    lines.join("\n")
}

fn help(owner: &str) -> String {
    let desc = fill(
        &format!(
            "{PROG}: daily digest of what {owner} said and decided since the last owner/ dreaming pass."
        ),
        78,
    );
    format!(
        "{USAGE}\n{desc}\n\noptions:\n  -h, --help            show this help message and exit\n  --since SINCE         ISO UTC override; default the last owner/dream-log.md\n                        timestamp\n  --out OUT\n  --root ROOT\n  --transcripts TRANSCRIPTS\n  --log LOG\n"
    )
}

/// Claude Code's project directory name for `path`: every non-alphanumeric character as `-`.
pub fn claude_project_dir(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Why: `main()` of `dream_catchup.py`; one body for the binary and the parity tests.
/// What: as the module doc says.
/// Test: `dream_cli_matches_python_goldens`.
pub fn run(args: &[String], opts: &Options) -> Outcome {
    let env = |k: &str| {
        opts.environ
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
    };
    let config = opts
        .checkout
        .as_deref()
        .map(|c| crate::architect_config::load(c, &env));
    let owner = match &config {
        Some(Ok(c)) if !c.owner_name.is_empty() => c.owner_name.clone(),
        _ => "Owner".to_owned(),
    };
    let a = match argparse::parse(args, &OPTS, false) {
        Parsed::Run(a) => a,
        Parsed::Help => return outcome(help(&owner), String::new(), 0),
        Parsed::Error(m) => return outcome(String::new(), argparse::error(USAGE, PROG, &m), 2),
    };
    let (Some(checkout), Some(config)) = (opts.checkout.clone(), config) else {
        return no_checkout(PROG, "");
    };
    let config = match config {
        Ok(c) => c,
        Err(e) => return outcome(String::new(), format!("{PROG}: {}\n", e.0), 1),
    };
    let home = env("HOME");
    let value = |i: usize| a.values.get(i).cloned().flatten();
    let out_dir = value(2).map_or_else(|| checkout.join("local/briefs/dream"), PathBuf::from);
    let root = value(3)
        .or_else(|| env("DASHBOARD_ROOT").filter(|r| !r.is_empty()))
        .map_or_else(|| checkout.join("local/owner-queue"), PathBuf::from);
    let transcripts = value(4).map_or_else(
        || {
            PathBuf::from(crate::profiles::expand_user(
                &config.claude_config_dir,
                home.as_deref(),
            ))
            .join("projects")
            .join(claude_project_dir(&checkout))
        },
        PathBuf::from,
    );
    let log = value(5).map_or_else(|| checkout.join("owner/dream-log.md"), PathBuf::from);
    let since = match value(1).filter(|s| !s.is_empty()) {
        Some(s) => parse_ts(&s),
        None => last_logged(&log),
    };
    // #12285: an unreadable input fails the run before the digest is written.
    let (prompts, dropped) = match owner_prompts(&transcripts, since) {
        Ok(p) => p,
        Err(e) => return outcome(String::new(), format!("{e}\n"), 1),
    };
    let format = match env("DASHBOARD_FORMAT").as_deref() {
        None | Some("" | "dir") => Format::Dir,
        Some("jsonl") => Format::Jsonl,
        Some(v) => {
            return outcome(
                String::new(),
                format!("{}\n", crate::tasks::store_read::format_error(v)),
                1,
            );
        }
    };
    let live = match Store::new(&root, format).list("items", &ListQuery::default()) {
        Ok(docs) => docs.into_iter().map(|d| (d.id, d.data)).collect::<Vec<_>>(),
        Err(e) => {
            return outcome(
                String::new(),
                format!("RuntimeError: dashboard-db list items failed: {e}\n"),
                1,
            );
        }
    };
    let answers = match answered_items(&live, &pruned_path(&root), since) {
        Ok(a) => a,
        Err(e) => return outcome(String::new(), format!("{e}\n"), 1),
    };
    let zone = host_zone(env("TZ").as_deref(), localtime_target().as_deref());
    let day = UtcTime::from_unix(opts.clock.now_unix())
        .ok()
        .and_then(|t| zone.wall(t).ok());
    let Some(day) = day.map(|w| format!("{:04}-{:02}-{:02}", w.year, w.month, w.day)) else {
        return outcome(
            String::new(),
            "OverflowError: date value out of range\n".to_owned(),
            1,
        );
    };
    let path = out_dir.join(format!("{day}-digest.md"));
    let written = std::fs::create_dir_all(&out_dir).and_then(|()| {
        std::fs::write(
            &path,
            render(&day, since, &prompts, dropped, &answers, &owner),
        )
    });
    if let Err(e) = written {
        return outcome(
            String::new(),
            format!(
                "{}\n",
                crate::writers::errno_text(&e, &path.to_string_lossy())
            ),
            1,
        );
    }
    let n = |k: &str| answers.iter().filter(|x| x.kind == k).count();
    let line = format!(
        "digest={} prompts={} dropped_cred={dropped} answers={} took_rec={} other={} free={}\n",
        path.display(),
        prompts.len(),
        answers.len(),
        n("rec"),
        n("other"),
        n("free")
    );
    outcome(line, String::new(), 0)
}
