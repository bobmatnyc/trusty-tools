//! `secret-run.py`: run one command with secrets only in its environment;
//! the values never reach the caller (#12295 W3f-1).
//!
//! Why: the Architect runs measurement scripts that need a credential and
//! must not read the credential to do it.
//! What: [`run`] needs `-- CMD [ARGS...]`, parses the rest as the script's
//! `argparse` does (`--project`, `--env NAME[=KEY]` repeated, `--unset VAR
//! ...`, `--private-section MARKER`, `--timeout S`), resolves each KEY
//! through the secret command ([`super::secret_command`]), puts `NAME=value`
//! in the child's environment only, always unsets `CI` and
//! `GITHUB_ACTIONS`, runs the child in its own process group with stdin
//! closed, kills the group on timeout (exit 124), and prints the captured
//! output through [`scrub`] then [`withhold_private`]. A refusal prints
//! `secret-run: <text>`, exit 2; otherwise the exit code is the child's.
//!
//! Departures (`// #12295` at each site):
//! - SECURITY: the resolver is `ARCHITECT_SECRET_CMD`, not the Keychain (see [`super`]).
//! - SECURITY: a value shaped `scheme://user:password@...` also has its
//!   password (and `user:password`) scrubbed whole, whatever its length. The
//!   script only scrubbed 8-character fragments, so a password shorter than
//!   8 printed apart from its URL reached the caller.
//! - A `--timeout` of `nan` or `inf` refuses (exit 2); the script raised a
//!   traceback. An OS error other than not-found / not-executable refuses
//!   with exit 2 instead of a traceback.
//!
//! Test: `secret_run_goldens_replay_against_the_port`,
//! `tests/secret_run_fail_closed.rs`.

use std::time::Duration;

use super::{Call, Options, Reply, secret_command};
use crate::argparse::{HELP, Opt, Parsed, error, parse_known_required};
use crate::poller::pyfmt::{py_float, py_g};
use crate::pystr::{is_space, py_repr};
use crate::spec_drift::Outcome;

const PROG: &str = "secret-run.py";
const MARK: &str = "[REDACTED]";
const MIN_FRAGMENT: usize = 8;
const DEFAULT_TIMEOUT_S: f64 = 600.0;
const ALWAYS_UNSET: [&str; 2] = ["CI", "GITHUB_ACTIONS"];
const USAGE: &str = "usage: secret-run.py [-h] --project PROJECT [--env NAME[=KEY]]
                     [--unset VAR [VAR ...]] [--private-section MARKER]
                     [--timeout TIMEOUT]
";
const HELP_BODY: &str = "
Run a command with secrets only in its environment; output is scrubbed.

options:
  -h, --help            show this help message and exit
  --project PROJECT     the project checkout (trusty-secrets project scope)
  --env NAME[=KEY]
  --unset VAR [VAR ...]
  --private-section MARKER
  --timeout TIMEOUT     seconds before the process group is killed
";

const fn val(long: &'static str) -> Opt {
    Opt {
        long,
        short: None,
        value: true,
    }
}
const OPTS: [Opt; 6] = [
    HELP,
    val("--project"),
    val("--env"),
    val("--unset"),
    val("--private-section"),
    val("--timeout"),
];

fn done(stdout: String, stderr: String, code: i32) -> Outcome {
    Outcome {
        stdout,
        stderr,
        code,
    }
}

/// argparse's `O` test for an argument after `--unset` (no negative-number options).
fn is_option(a: &str) -> bool {
    let neg = a
        .chars()
        .nth(1)
        .is_some_and(|c| c.is_ascii_digit() || c == '.');
    a.starts_with('-') && a.chars().count() > 1 && !neg && !a.contains(' ')
}

/// `--unset` takes `nargs="+"`; the shared parser takes one value per
/// option, so `--unset A B` becomes `--unset A --unset B` first.
fn expand_unset(argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        let a = &argv[i];
        out.push(a.clone());
        i += 1;
        if a.len() >= 3 && a.starts_with("--") && "--unset".starts_with(a.as_str()) {
            let mut first = true;
            while i < argv.len() && !is_option(&argv[i]) {
                if !first {
                    out.push(a.clone());
                }
                out.push(argv[i].clone());
                first = false;
                i += 1;
            }
        }
    }
    out
}

/// `parse_env_specs`: `NAME=KEY` or `KEY` (NAME = KEY).
fn env_specs(specs: &[String]) -> Result<Vec<(String, String)>, String> {
    specs
        .iter()
        .map(|s| {
            let (name, key) = s.split_once('=').unwrap_or((s, s));
            let ok = name.len() <= 128
                && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if ok && !key.is_empty() {
                Ok((name.to_owned(), key.to_owned()))
            } else {
                Err(format!(
                    "bad --env spec {}: NAME must be a shell identifier, KEY non-empty",
                    py_repr(name)
                ))
            }
        })
        .collect()
}

fn scheme_char(c: &char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')
}

/// The `@` ending `[^\s/@]+:[^\s@]+@` from `s`, if the credentials match.
fn cred_end(t: &[char], s: usize) -> Option<usize> {
    let at = (s..t.len()).find(|k| is_space(t[*k]) || t[*k] == '@')?;
    if t[at] != '@' {
        return None;
    }
    let seg = &t[s..at];
    let user_end = seg.iter().position(|c| *c == '/').unwrap_or(seg.len());
    (1..user_end)
        .any(|k| seg[k] == ':' && k + 1 < seg.len())
        .then_some(at)
}

/// `URL_CRED_RE.sub`: `scheme://user:pass@` becomes `scheme://[REDACTED]@`.
fn scrub_url_creds(t: &[char]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < t.len() {
        if t[i..].starts_with(&[':', '/', '/'])
            && out
                .chars()
                .rev()
                .take_while(scheme_char)
                .any(|c| c.is_ascii_alphabetic())
            && let Some(at) = cred_end(t, i + 3)
        {
            out.push_str("://");
            out.push_str(MARK);
            out.push('@');
            i = at + 1;
            continue;
        }
        out.push(t[i]);
        i += 1;
    }
    out
}

/// Why: `scrub`; no value, and no 8-character window of one, may survive.
/// What: every occurrence of each value (whole when shorter than 8) or of
/// each 8-character window becomes one span; overlapping spans merge into
/// one marker; then URL credentials are replaced.
/// Test: the `env-and-scrub` and `url-value` goldens,
/// `secret_run_never_prints_the_secret`.
pub(crate) fn scrub(text: &str, values: &[String]) -> String {
    let t: Vec<char> = text.chars().collect();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for v in values.iter().filter(|v| !v.is_empty()) {
        let v: Vec<char> = v.chars().collect();
        let width = v.len().min(MIN_FRAGMENT);
        for frag in v.windows(width) {
            let mut i = 0;
            while i + width <= t.len() {
                if t[i..i + width] == *frag {
                    spans.push((i, i + width));
                }
                i += 1;
            }
        }
    }
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in spans {
        match merged.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }
    let mut out: Vec<char> = Vec::with_capacity(t.len());
    let mut pos = 0;
    for (s, e) in merged {
        out.extend(&t[pos..s]);
        out.extend(MARK.chars());
        pos = e;
    }
    out.extend(&t[pos..]);
    scrub_url_creds(&out)
}

/// #12295: SECURITY; the password and `user:password` of a URL-shaped value.
fn url_parts(v: &str) -> Vec<String> {
    let Some((_, rest)) = v.split_once("://") else {
        return Vec::new();
    };
    let Some((cred, _)) = rest.rsplit_once('@') else {
        return Vec::new();
    };
    match cred.split_once(':') {
        Some((_, pw)) if !pw.is_empty() => vec![cred.to_owned(), pw.to_owned()],
        _ => Vec::new(),
    }
}

fn line_ends(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut it = text.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if matches!(
            c,
            '\n' | '\r' | '\u{0b}' | '\u{0c}' | '\u{1c}'
                ..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
        ) {
            let mut end = i + c.len_utf8();
            if c == '\r' && it.peek().map(|p| p.1) == Some('\n') {
                it.next();
                end += 1;
            }
            out.push(&text[start..end]);
            start = end;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// `withhold_private`: from the line holding `marker` to the next blank line,
/// replaced by a count line.
pub(crate) fn withhold_private(text: &str, marker: &str) -> String {
    if marker.is_empty() {
        return text.to_owned();
    }
    let lines = line_ends(text);
    let mut out = String::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].contains(marker) {
            let mut j = i;
            while j < lines.len() && !crate::pystr::strip(lines[j]).is_empty() {
                j += 1;
            }
            out.push_str(&format!("[private section withheld: {} lines]\n", j - i));
            i = j;
        } else {
            out.push_str(lines[i]);
            i += 1;
        }
    }
    out
}

struct Parsed2 {
    project: String,
    env: Vec<String>,
    unset: Vec<String>,
    private: String,
    timeout: f64,
}

fn parse(argv: &[String]) -> Result<Parsed2, Outcome> {
    let argv = expand_unset(argv);
    let check = |i: usize, v: &str| match i {
        5 if py_float(v).is_none() => Err(format!(
            "argument --timeout: invalid float value: {}",
            py_repr(v)
        )),
        _ => Ok(()),
    };
    let fail = |m: &str| Err(done(String::new(), error(USAGE, PROG, m), 2));
    let a = match parse_known_required(&argv, &OPTS, &[], &[1], &check) {
        Parsed::Run(a) if !a.extras.is_empty() => {
            return fail(&format!("unrecognized arguments: {}", a.extras.join(" ")));
        }
        Parsed::Run(a) => a,
        Parsed::Help => return Err(done(format!("{USAGE}{HELP_BODY}"), String::new(), 0)),
        Parsed::Error(e) if e == "argument --unset: expected one argument" => {
            return fail("argument --unset: expected at least one argument");
        }
        Parsed::Error(e) => return fail(&e),
    };
    Ok(Parsed2 {
        project: a.values[1].clone().unwrap_or_default(),
        env: a.all[2].clone(),
        unset: a.all[3].clone(),
        private: a.values[4].clone().unwrap_or_default(),
        timeout: a.values[5]
            .as_deref()
            .and_then(py_float)
            .unwrap_or(DEFAULT_TIMEOUT_S),
    })
}

/// The resolved `(name, value)` pairs, or the refusal text.
fn resolve(a: &Parsed2, opts: &Options<'_>) -> Result<Vec<(String, String)>, String> {
    let project = opts.realpath(&a.project);
    let mut out: Vec<(String, String)> = Vec::new();
    for (name, key) in env_specs(&a.env)? {
        // #12295: parity: key check before the secret command (argv injection)
        super::dbro_guard::check_key(&key).map_err(|e| format!("key {key}: {}", e.0))?;
        // #12295: SECURITY, HOLD D78; the operator command, never the Keychain.
        let value = secret_command(opts, &project, &key).map_err(|e| format!("key {key}: {e}"))?;
        if value.is_empty() {
            return Err(format!("key {key}: not found"));
        }
        out.retain(|(n, _)| *n != name);
        out.push((name, value));
    }
    Ok(out)
}

/// Why: `main()` of `secret-run.py`; one body for the binary and the tests.
/// What: as the module doc says.
/// Test: `secret_run_goldens_replay_against_the_port`.
pub fn run(args: &[String], opts: &Options<'_>) -> Outcome {
    let Some(cut) = args.iter().position(|a| a == "--") else {
        return done(
            String::new(),
            "secret-run: missing `-- CMD [ARGS...]`\n".to_owned(),
            2,
        );
    };
    let (argv, cmd) = (&args[..cut], &args[cut + 1..]);
    let a = match parse(argv) {
        Ok(a) => a,
        Err(o) => return o,
    };
    let refuse = |m: &str| done(String::new(), format!("secret-run: {m}\n"), 2);
    let Some(prog) = cmd.first() else {
        return refuse("missing command after --");
    };
    let resolved = match resolve(&a, opts) {
        Ok(r) => r,
        Err(e) => return refuse(&e),
    };
    // #12295: a non-finite timeout refuses (the script raised a traceback).
    if !a.timeout.is_finite() {
        return refuse("--timeout must be a finite number of seconds");
    }
    let mut env: Vec<(String, String)> = opts
        .environ
        .iter()
        .filter(|(k, _)| {
            !ALWAYS_UNSET.contains(&k.as_str())
                && !a.unset.contains(k)
                && !resolved.iter().any(|(n, _)| n == k)
        })
        .cloned()
        .collect();
    env.extend(resolved.iter().cloned());
    let call = Call {
        argv: cmd,
        cwd: None,
        env: &env,
        input: None,
        null_stdin: true,
        group: true,
        timeout: Duration::try_from_secs_f64(a.timeout.max(0.0)).unwrap_or(Duration::MAX),
    };
    let (code, out, err, timed_out) = match opts.proc.run(&call) {
        Reply::Done {
            code,
            stdout,
            stderr,
        } => (code, stdout, stderr, false),
        Reply::TimedOut { stdout, stderr } => (124, stdout, stderr, true),
        Reply::NotFound => return refuse(&format!("command not found: {prog}")),
        Reply::NotExecutable => return refuse(&format!("command not executable: {prog}")),
        // #12295: another OSError refuses (the script raised a traceback).
        Reply::Failed(_) => return refuse(&format!("command could not start: {prog}")),
    };
    let mut values: Vec<String> = resolved.into_iter().map(|(_, v)| v).collect();
    let extra: Vec<String> = values.iter().flat_map(|v| url_parts(v)).collect();
    values.extend(extra);
    let stdout = withhold_private(&scrub(&out, &values), &a.private);
    let mut stderr = withhold_private(&scrub(&err, &values), &a.private);
    if timed_out {
        stderr.push_str(&format!(
            "secret-run: killed the process group after {} s\n",
            py_g(a.timeout)
        ));
    }
    done(stdout, stderr, code)
}
