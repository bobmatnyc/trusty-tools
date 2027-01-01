//! Running `ta plan …` for the plan routes (#12865).
//!
//! Why: `ta` owns the plan store, the rules and the zone rule. The console
//! has no Cargo edge on trusty-assistants (ruling Df0), so it runs the `ta`
//! binary with an argument list, never through a shell, and maps the exit
//! status: 0 is the JSON result, 2 a refusal, anything else a failure.
//! What: [`resolve_ta`] finds the binary beside the console, then on `PATH`.
//! [`add_args`] turns a create body into `ta plan add` arguments.
//! [`run_ta`] runs one verb under [`TA_TIMEOUT`] and parses its stdout.
//! [`cli_message`] lifts a refusal's message from stderr.
//! Test: `plans_tests.rs`, `tests/assistants_plans.rs`.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use axum::body::Bytes;
use serde::{Deserialize, Deserializer};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};

use super::{ASSISTANTS_DIR_ENV, InstanceId, TA_BIN_NAME};

/// Exit status of a refused `ta plan` request
/// (`trusty-assistants/src/plan/mod.rs` `EXIT_REFUSED`).
/// Test: `tests::the_plan_contract_matches_the_source`.
pub const EXIT_REFUSED: i32 = 2;

/// Longest a `ta plan` run may take before it is killed and answered `504`.
///
/// Why: a verb takes one file lock and reads one store; 20 s only trips on a
/// stuck lock or a hung binary.
pub const TA_TIMEOUT: Duration = Duration::from_secs(20);

/// Longest refusal message served, in characters.
pub const MAX_MESSAGE_CHARS: usize = 500;

/// `ta`'s refusal of a label (`plan/check.rs` `checked_selection`).
/// Test: `tests::the_plan_contract_matches_the_source`.
pub const LABEL_REASON: &str =
    "a label takes 1 to 100 of A-Z a-z 0-9 _ . / - and does not start with -";

/// The body of `POST /api/console/assistants/{id}/plans`.
///
/// What: the rule object has the shape a listed plan's `rule` has, so a
/// listed rule can be posted back. `tz` is optional: without it `ta` takes
/// the user profile's zone, or refuses with its missing-zone message.
/// Test: `plans_tests::a_create_body_maps_to_ta_plan_add_arguments`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateBody {
    pub instruction: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub tz: Option<String>,
    #[serde(default)]
    pub monitor: bool,
    /// #13112: the ta-chat thread whose card asks for the plan; checked by
    /// [`valid_origin_thread`] in [`add_args`].
    #[serde(default)]
    pub origin_thread: Option<String>,
    /// #12800: a look for new items before each run; absent, never `null`.
    #[serde(default, deserialize_with = "present")]
    pub check: Option<CheckBody>,
    pub rule: RuleBody,
}

/// The check of a new plan (#12800), in the shape of `ta`'s `CheckSpec`
/// (`plan/check.rs`). `ta` decides which source, account and labels pass.
/// Test: `plans_tests::a_check_body_maps_to_the_check_flags_or_is_refused`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckBody {
    pub source: String,
    pub account: String,
    /// The labels to look in; empty leaves `ta`'s default.
    #[serde(default)]
    pub selection: Vec<String>,
}

/// The body of `POST …/plans/{plan_id}/edit` (#12800): what `ta plan edit`
/// changes, the rule and a check's labels. No other field is taken, so the
/// account of a check cannot be changed here.
/// Test: `plans_tests::an_edit_body_maps_to_ta_plan_edit_arguments`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditBody {
    #[serde(default)]
    pub rule: Option<RuleBody>,
    #[serde(default)]
    pub selection: Option<Vec<String>>,
}

/// The words `ta plan edit <plan_id>` gets for `body`. An empty body gives
/// none, and `ta` refuses it.
///
/// # Errors
///
/// As [`rule_args`] and [`select_text`].
/// Test: `plans_tests::an_edit_body_maps_to_ta_plan_edit_arguments`.
pub fn edit_args(body: &EditBody) -> Result<Vec<OsString>, String> {
    let mut args = match &body.rule {
        Some(rule) => rule_args(rule)?,
        None => Vec::new(),
    };
    if let Some(labels) = &body.selection {
        args.extend(["--select".into(), select_text(labels)?]);
    }
    Ok(args.into_iter().map(OsString::from).collect())
}

/// A present field's value.
///
/// Why: serde reads `"check": null` as no check, and a plan without one runs
/// with tools; a client that named a check must not get that plan.
fn present<'de, D: Deserializer<'de>>(de: D) -> Result<Option<CheckBody>, D::Error> {
    CheckBody::deserialize(de).map(Some)
}

/// `labels` as the one `--select` value.
///
/// # Errors
///
/// `ta`'s own label reason for a label with a comma, which `ta` would read as
/// two labels. Every other label goes to `ta`, which judges it.
fn select_text(labels: &[String]) -> Result<String, String> {
    if labels.iter().any(|l| l.contains(',')) {
        return Err(LABEL_REASON.to_owned());
    }
    Ok(labels.join(","))
}

/// One rule, in the shape of `ta`'s `Rule` (`plan/rule.rs`). Values pass to
/// `ta` as text; `ta` validates them and names a bad one.
/// Test: `plans_tests::a_create_body_maps_to_ta_plan_add_arguments`.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RuleBody {
    /// `YYYY-MM-DDTHH:MM`, local to the zone.
    Once {
        at: String,
    },
    /// Seconds between runs; a whole number of minutes.
    Every {
        secs: u64,
    },
    Hourly,
    /// `HH:MM`.
    Daily {
        at: String,
    },
    /// `mon`..`sun` or the full name, and `HH:MM`.
    Weekly {
        weekday: String,
        at: String,
    },
    /// Day 1..31 and `HH:MM`.
    Monthly {
        day: u32,
        at: String,
    },
}

/// Why a `ta plan` run produced no result.
#[derive(Debug)]
pub enum TaFailure {
    /// No `ta` beside the console or on `PATH`, or it vanished before spawn.
    Missing,
    /// The binary was found but could not be started.
    Spawn(std::io::Error),
    /// The run outlasted [`TA_TIMEOUT`] and was killed.
    Timeout,
    /// Exit [`EXIT_REFUSED`]: the request itself was refused; the CLI's message.
    Refused(String),
    /// Any other non-zero exit or a signal; stderr is for the log only.
    Failed { code: Option<i32>, stderr: String },
    /// Exit 0 with stdout that is not one JSON object.
    BadOutput(String),
}

/// `ta` beside `exe` (the console binary), else the first executable `ta`
/// on `path`. `None` when there is none.
///
/// Why: an installed console and `ta` share one bin directory; `PATH` is
/// the fallback for a console run from elsewhere.
/// Test: `plans_tests::ta_beside_the_console_wins_over_path`,
/// `plans_tests::no_ta_anywhere_is_none`.
pub fn resolve_ta(exe: Option<&Path>, path: Option<&OsStr>) -> Option<PathBuf> {
    let beside = exe.and_then(Path::parent).map(|d| d.join(TA_BIN_NAME));
    if let Some(found) = beside.filter(|p| is_executable(p)) {
        return Some(found);
    }
    std::env::split_paths(path?)
        .map(|d| d.join(TA_BIN_NAME))
        .find(|p| is_executable(p))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// `--every`'s text for `secs`: whole hours as `<N>h`, else whole minutes
/// as `<N>m`; `None` for a part minute, which `ta` cannot express.
fn every_text(secs: u64) -> Option<String> {
    match secs {
        s if s > 0 && s % 3600 == 0 => Some(format!("{}h", s / 3600)),
        s if s % 60 == 0 => Some(format!("{}m", s / 60)),
        _ => None,
    }
}

/// The rule flag and its values.
///
/// # Errors
///
/// A message when `rule.secs` is not a whole number of minutes.
fn rule_args(rule: &RuleBody) -> Result<Vec<String>, String> {
    Ok(match rule {
        RuleBody::Once { at } => vec!["--once".into(), at.clone()],
        RuleBody::Every { secs } => {
            let text = every_text(*secs)
                .ok_or_else(|| format!("rule.secs {secs} is not a whole number of minutes"))?;
            vec!["--every".into(), text]
        }
        RuleBody::Hourly => vec!["--hourly".into()],
        RuleBody::Daily { at } => vec!["--daily".into(), at.clone()],
        RuleBody::Weekly { weekday, at } => vec!["--weekly".into(), weekday.clone(), at.clone()],
        RuleBody::Monthly { day, at } => vec!["--monthly".into(), day.to_string(), at.clone()],
    })
}

/// The `ta plan add … --json` arguments for `body`, one list item per word.
///
/// # Errors
///
/// A message when `rule.secs` is not a whole number of minutes, or when
/// `origin_thread` is not 1 to 64 of `[A-Za-z0-9_-]`. `--origin-thread` is
/// passed only when the body has it. #12800: or when a label holds a comma.
/// Test: `plans_tests::a_create_body_maps_to_ta_plan_add_arguments`,
/// `plans_tests::origin_thread_passes_only_when_present_and_valid`.
pub fn add_args(id: &InstanceId, body: &CreateBody) -> Result<Vec<OsString>, String> {
    let mut args: Vec<String> = vec![
        "plan".into(),
        "add".into(),
        "--assistant".into(),
        id.as_str().into(),
        "--instruction".into(),
        body.instruction.clone(),
    ];
    if let Some(title) = &body.title {
        args.extend(["--title".into(), title.clone()]);
    }
    args.extend(rule_args(&body.rule)?);
    if let Some(tz) = &body.tz {
        args.extend(["--tz".into(), tz.clone()]);
    }
    if body.monitor {
        args.push("--monitor".into());
    }
    // See #13112: no flag without the field, so an older `ta` keeps working.
    if let Some(thread) = &body.origin_thread {
        if !valid_origin_thread(thread) {
            return Err("origin_thread must be 1 to 64 of A-Z a-z 0-9 _ -".to_owned());
        }
        args.extend(["--origin-thread".into(), thread.clone()]);
    }
    // #12800: no flag without the field, so an older `ta` keeps working.
    if let Some(check) = &body.check {
        args.extend(["--check".into(), check.source.clone()]);
        args.extend(["--account".into(), check.account.clone()]);
        if !check.selection.is_empty() {
            args.extend(["--select".into(), select_text(&check.selection)?]);
        }
    }
    args.push("--json".into());
    Ok(args.into_iter().map(OsString::from).collect())
}

/// Run `ta` with `args` and return its stdout as one JSON object.
///
/// What: one [`ta_output`] run under [`TA_TIMEOUT`]. Exit 0 parses stdout;
/// exit [`EXIT_REFUSED`] is [`TaFailure::Refused`] with [`cli_message`]; any
/// other end is [`TaFailure::Failed`].
///
/// # Errors
///
/// A [`TaFailure`] for every outcome but a JSON object on exit 0.
/// Test: `tests/assistants_plans.rs`.
pub async fn run_ta(
    ta: Option<&Path>,
    root: &Path,
    args: &[OsString],
) -> Result<serde_json::Value, TaFailure> {
    run_ta_with(ta, root, args, None).await
}

/// [`run_ta`] with `input` on `ta`'s stdin.
// #14066: the channels save passes its bindings this way, never as an argument.
pub(super) async fn run_ta_with(
    ta: Option<&Path>,
    root: &Path,
    args: &[OsString],
    input: Option<Bytes>,
) -> Result<serde_json::Value, TaFailure> {
    let output = ta_output_with(ta, root, args, input, TA_TIMEOUT, u64::MAX).await?;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    match output.code {
        Some(0) => json_object(&output.stdout),
        Some(EXIT_REFUSED) => Err(TaFailure::Refused(cli_message(&stderr, root))),
        code => Err(TaFailure::Failed { code, stderr }),
    }
}

/// `stdout` as one JSON object.
///
/// # Errors
///
/// [`TaFailure::BadOutput`] when it is anything else.
pub(super) fn json_object(stdout: &[u8]) -> Result<serde_json::Value, TaFailure> {
    match serde_json::from_slice::<serde_json::Value>(stdout) {
        Ok(value) if value.is_object() => Ok(value),
        Ok(_) => Err(TaFailure::BadOutput("stdout is not a JSON object".into())),
        Err(e) => Err(TaFailure::BadOutput(e.to_string())),
    }
}

/// What one finished `ta` run left: its exit code (`None` for a signal) and
/// both streams.
pub(super) struct TaOutput {
    pub(super) code: Option<i32>,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
}

/// [`ta_output_with`] with nothing on stdin.
///
/// # Errors
///
/// As [`ta_output_with`].
pub(super) async fn ta_output(
    ta: Option<&Path>,
    root: &Path,
    args: &[OsString],
    limit: Duration,
    max_bytes: u64,
) -> Result<TaOutput, TaFailure> {
    ta_output_with(ta, root, args, None, limit, max_bytes).await
}

/// Run `ta` with `args` to its end, whatever its exit code.
///
/// What: no shell; stdin holds `input`, or is null without one (#14462: what
/// must not stand in the process list); `TA_ASSISTANTS_DIR` is set to `root` so
/// `ta` reads the instances this console lists. The child is killed when
/// `limit` passes, when either stream holds more than `max_bytes`, and when
/// the caller drops this future (#14392).
///
/// # Errors
///
/// A [`TaFailure`] when `ta` is missing, does not start, runs past `limit`,
/// or prints more than `max_bytes`.
/// Test: `tests/assistants_plans.rs`, `a_reply_over_the_limit_is_502` and
/// `a_slow_read_is_504` (`tests/assistants_okg.rs`),
/// `contacts_routes_tests::a_large_book_fits_up_to_the_limit`.
pub(super) async fn ta_output_with(
    ta: Option<&Path>,
    root: &Path,
    args: &[OsString],
    input: Option<Bytes>,
    limit: Duration,
    max_bytes: u64,
) -> Result<TaOutput, TaFailure> {
    let ta = ta.ok_or(TaFailure::Missing)?;
    let mut child = tokio::process::Command::new(ta)
        .args(args)
        .env(ASSISTANTS_DIR_ENV, root)
        .stdin(match input {
            Some(_) => Stdio::piped(),
            None => Stdio::null(),
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => TaFailure::Missing,
            _ => TaFailure::Spawn(e),
        })?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let stdin = child.stdin.take();
    let give = async {
        if let (Some(mut stdin), Some(input)) = (stdin, input) {
            // A `ta` that ends before it read everything says why itself.
            let _ = stdin.write_all(&input).await;
        }
        Ok(())
    };
    let finish = async {
        let ((), stdout, stderr) = tokio::try_join!(
            give,
            read_capped(stdout, max_bytes),
            read_capped(stderr, max_bytes)
        )?;
        let status = child.wait().await.map_err(TaFailure::Spawn)?;
        Ok::<_, TaFailure>(TaOutput {
            code: status.code(),
            stdout,
            stderr,
        })
    };
    tokio::time::timeout(limit, finish)
        .await
        .map_err(|_| TaFailure::Timeout)?
}

/// All of `stream`, or [`TaFailure::BadOutput`] as soon as it holds more than
/// `max_bytes`.
async fn read_capped(
    stream: Option<impl AsyncRead + Unpin>,
    max_bytes: u64,
) -> Result<Vec<u8>, TaFailure> {
    let mut bytes = Vec::new();
    if let Some(stream) = stream {
        let mut capped = stream.take(max_bytes.saturating_add(1));
        capped
            .read_to_end(&mut bytes)
            .await
            .map_err(TaFailure::Spawn)?;
    }
    if bytes.len() as u64 > max_bytes {
        return Err(TaFailure::BadOutput("the output is over the limit".into()));
    }
    Ok(bytes)
}

/// The refusal message in `stderr`: the text after the last `Error: `,
/// up to the usage paragraph, with `root` replaced, cut to
/// [`MAX_MESSAGE_CHARS`].
///
/// Why: `ta` prints `Error: <reason>` and, for a malformed command line, a
/// blank line and the usage. The reason is what the page shows. An unknown
/// assistant's reason names its home path, and no body names a path.
/// Test: `plans_tests::the_cli_message_drops_usage_and_paths`.
pub fn cli_message(stderr: &str, root: &Path) -> String {
    let start = stderr.rfind("Error: ").map_or(0, |i| i + "Error: ".len());
    let reason = stderr[start..]
        .split("\n\n")
        .next()
        .unwrap_or_default()
        .trim();
    let root = root.display().to_string();
    let reason = if root.is_empty() {
        reason.to_owned()
    } else {
        reason.replace(&root, "<assistants root>")
    };
    let reason: String = reason.chars().take(MAX_MESSAGE_CHARS).collect();
    if reason.is_empty() {
        "ta refused the request".to_owned()
    } else {
        reason
    }
}

/// `text` with `root` as `<assistants root>` and every other absolute path as
/// `<path>` (#12800).
///
/// Why: a stored error may name a file of this host, and no body names a path.
/// What: a path starts with `/x`, `~/` or `file:///` at the start of a word or
/// after a quote, bracket, `=` or `:`; it ends at white space, or at the
/// closing quote when quoted, so a quoted path may hold spaces. A URL and
/// `a/b` stay.
/// Test: `plans_tests::a_stored_error_names_no_path`.
pub fn hide_paths(text: &str, root: &Path) -> String {
    let root = root.display().to_string();
    let text = match root.is_empty() {
        true => text.to_owned(),
        false => text.replace(&root, "<assistants root>"),
    };
    let mut out = String::with_capacity(text.len());
    let mut before = ' ';
    let mut rest = text.as_str();
    while let Some(c) = rest.chars().next() {
        let bare = rest.strip_prefix('/').is_some_and(|r| {
            r.starts_with(|n: char| n.is_alphanumeric() || matches!(n, '.' | '_'))
        });
        let starts = bare || rest.starts_with("~/") || rest.starts_with("file:///");
        if starts && (before.is_whitespace() || "'\"`([{<=:,".contains(before)) {
            let quote = matches!(before, '\'' | '"' | '`').then_some(before);
            let end = quote
                .and_then(|q| rest.find(q))
                .or_else(|| rest.find(|n: char| n.is_whitespace() || "'\"`)]}>,;".contains(n)))
                .unwrap_or(rest.len());
            let path = &rest[..end];
            out.push_str("<path>");
            // Punctuation after a bare path belongs to the sentence.
            out.push_str(&path[path.trim_end_matches([':', '.']).len()..]);
            rest = &rest[end..];
            before = '>';
            continue;
        }
        out.push(c);
        before = c;
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// [`hide_paths`] on every `last_error` in `value`, a plan or a list of them.
/// Test: `the_plan_list_names_no_local_path` (`tests/assistants_plans.rs`).
pub fn hide_error_paths(value: &mut serde_json::Value, root: &Path) {
    match value {
        serde_json::Value::Object(fields) => {
            for (key, field) in fields {
                match field {
                    serde_json::Value::String(why) if key == "last_error" => {
                        *why = hide_paths(why, root);
                    }
                    other => hide_error_paths(other, root),
                }
            }
        }
        serde_json::Value::Array(items) => {
            items.iter_mut().for_each(|i| hide_error_paths(i, root));
        }
        _ => {}
    }
}

/// A thread id `ta plan add --origin-thread` accepts: 1 to 64 of
/// `[A-Za-z0-9_-]` (`trusty-assistants/src/plan/cli.rs` `origin_thread_from`).
/// Test: `plans_tests::origin_thread_passes_only_when_present_and_valid`.
pub fn valid_origin_thread(raw: &str) -> bool {
    (1..=64).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// A plan id as `ta` mints it, checked before it becomes an argument: 1 to
/// 64 of `[a-z0-9_-]`, starting with a letter or digit, so it can never read
/// as a flag.
/// Test: `plans_tests::plan_ids_cannot_read_as_flags`.
pub fn valid_plan_id(raw: &str) -> bool {
    (1..=64).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        && raw.as_bytes()[0].is_ascii_alphanumeric()
}
