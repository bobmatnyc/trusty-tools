//! The consent surface: the helper dialog, the one-time codes and the strike counters.
//!
//! Why: the operator mints; an agent cannot mint for itself. A grant exists
//! only after the operator confirms a native dialog shown by a separate
//! helper process and types the code it shows into the CLI's `/dev/tty`
//! (plan section 6).
//! What: [`ConsentDialog`] is the dialog seam; [`OsascriptDialog`] is the real
//! one (`osascript display dialog` in a child process) and is built only by
//! the `trusty-computer broker` bin, so no test ever shows a dialog.
//! [`ask`] runs a dialog on its own thread and answers [`DialogOutcome::TimedOut`]
//! when it does not return in time, whatever the dialog does. [`Strikes`]
//! counts bad codes: five inside 60 s lock the path out. [`six_digits`] and
//! [`grant_code`] draw from `/dev/urandom`.
//! #13489: a [`PromptKind::AgentRequest`] dialog asks the person at the Mac
//! directly and carries no code; its text is built from sanitized fields only.
//! Test: `tests/consent_fail_closed.rs`, `tests/agent_access_request.rs`.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

/// Bad codes allowed inside [`STRIKE_WINDOW`] before a lockout.
pub const STRIKE_LIMIT: usize = 5;
/// The strike window, seconds.
pub const STRIKE_WINDOW: f64 = 60.0;
/// How long a dialog code may be entered after the dialog was confirmed, seconds.
pub const DIALOG_CODE_TTL: f64 = 120.0;
/// How long a `tc-` grant code may be redeemed, seconds.
pub const GRANT_CODE_TTL: f64 = 300.0;
/// How long the dialog waits for the operator.
pub const DIALOG_TIMEOUT: Duration = Duration::from_secs(60);

/// What a dialog asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    /// Mint a grant for one app.
    Grant,
    /// Clear a persisted lockout (#11460).
    Unlock,
    /// An agent session asks the person at the Mac for a grant; no code (#13489).
    AgentRequest,
}

/// What the dialog shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Prompt {
    pub kind: PromptKind,
    /// The resolved bundle id (never the requester's claim alone).
    pub bundle_id: String,
    /// The app's display name, as LaunchServices reports it for `pid`.
    pub app_name: String,
    pub pid: u32,
    pub tools: Vec<String>,
    pub ttl_secs: u64,
    /// The six-digit code the operator types into the CLI; empty for an agent request.
    pub code: String,
    /// The broker's id for the requesting session (#13489); never the request's claim.
    pub session: String,
    /// The window the grant would cover (#13489).
    pub window_id: u64,
}

/// Longest run of one agent-influenced field the dialog shows (#13489).
pub const SHOWN_MAX: usize = 80;

/// `s` as the dialog may show it: at most `max` chars of letters, digits,
/// visible ASCII and plain spaces, never a quote or backslash.
///
/// Why: a field an agent can influence must not add lines or buttons to the
/// dialog, close the AppleScript string, or reorder or hide text with a
/// bidi override, zero-width or line-separator character (#13489).
/// What: an allow list: control and whitespace characters (U+2028, U+2029,
/// no-break spaces) become a space; any other character outside ASCII
/// graphic and alphanumeric (format characters such as U+202E, U+200B,
/// U+FEFF) is dropped.
/// Test: `agent_prompt_text_cannot_be_spoofed`, `format_characters_are_stripped`.
pub fn shown(s: &str, max: usize) -> String {
    s.chars()
        .filter_map(|c| {
            if c == '"' || c == '\\' {
                None
            } else if c.is_control() || c.is_whitespace() {
                Some(' ')
            } else if c.is_ascii_graphic() || c.is_alphanumeric() {
                Some(c)
            } else {
                None
            }
        })
        .take(max)
        .collect()
}

/// A duration as the dialog shows it: whole minutes, or seconds below one minute.
fn duration_text(secs: u64) -> String {
    if secs >= 60 && secs.is_multiple_of(60) {
        format!("{} min", secs / 60)
    } else {
        format!("{secs} s")
    }
}

impl Prompt {
    /// The dialog text: the pid, the resolved app name and bundle for a grant.
    pub fn text(&self) -> String {
        match self.kind {
            PromptKind::Grant => format!(
                "Allow an agent to drive {} ({}, pid {}) for {} min?\nTools: {}\nCode: {}",
                self.app_name,
                self.bundle_id,
                self.pid,
                self.ttl_secs / 60,
                self.tools.join(", "),
                self.code
            ),
            PromptKind::Unlock => format!(
                "Clear the trusty-computer lockout and allow new grants?\nCode: {}",
                self.code
            ),
            // #13489: every field is sanitized; the session comes from the broker.
            PromptKind::AgentRequest => {
                let tools: Vec<String> = self.tools.iter().map(|t| shown(t, SHOWN_MAX)).collect();
                format!(
                    "Agent session {} asks to drive {} ({}, pid {}), window {}, for {}.\nTools: {}\nAllow only if you started this agent.",
                    shown(&self.session, SHOWN_MAX),
                    shown(&self.app_name, SHOWN_MAX),
                    shown(&self.bundle_id, SHOWN_MAX),
                    self.pid,
                    self.window_id,
                    duration_text(self.ttl_secs),
                    shown(&tools.join(", "), 4 * SHOWN_MAX)
                )
            }
        }
    }
}

/// How a dialog ended.
#[derive(Debug, Clone, PartialEq)]
pub enum DialogOutcome {
    Confirmed,
    Denied,
    TimedOut,
    /// Closed without a button (#13489); the operator paths refuse it as a denial.
    Dismissed,
    /// The helper could not run; refused like a denial.
    Failed(String),
}

/// The helper dialog seam.
pub trait ConsentDialog: Send + Sync {
    /// Show `prompt` and wait up to `timeout` for the operator.
    fn confirm(&self, prompt: &Prompt, timeout: Duration) -> DialogOutcome;
}

/// Run `dialog` on its own thread; no answer inside `timeout` is `TimedOut`.
///
/// Why: the broker must not trust a dialog to honour its own timeout.
/// Test: `dialog_timeout_refuses`.
pub fn ask(dialog: Arc<dyn ConsentDialog>, prompt: Prompt, timeout: Duration) -> DialogOutcome {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(dialog.confirm(&prompt, timeout));
    });
    rx.recv_timeout(timeout).unwrap_or(DialogOutcome::TimedOut)
}

/// The real dialog: `osascript display dialog` in a child process.
///
/// The bundle id reaches the script only after [`valid_bundle_id`] passed,
/// so it carries no quote or backslash.
#[derive(Debug, Default)]
pub struct OsascriptDialog;

/// The `osascript` child and the script it reads on stdin.
///
/// Why: the script holds the one-time code, and a child's argv is readable by
/// any same-user process (an agent running `ps`), so the code never goes on
/// the command line (#12942).
/// What: `/usr/bin/osascript` with no arguments reads its program from stdin;
/// the script keeps Deny as the default and the cancel button.
/// Test: `dialog_code_stays_out_of_process_args`, `dialog_keeps_deny_default_and_cancel`.
pub fn osascript_command(prompt: &Prompt, timeout: Duration) -> (Command, String) {
    let text = prompt.text().replace(['"', '\\'], "");
    // #13489: an agent request has no cancel button, so Deny and a dismissal read apart.
    let cancel = match prompt.kind {
        PromptKind::AgentRequest => "",
        PromptKind::Grant | PromptKind::Unlock => " cancel button \"Deny\"",
    };
    let script = format!(
        "display dialog \"{text}\" with title \"trusty-computer\" buttons {{\"Deny\", \"Allow\"}} \
         default button \"Deny\"{cancel} giving up after {}",
        timeout.as_secs().max(1)
    );
    let mut cmd = Command::new("/usr/bin/osascript");
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    (cmd, script)
}

/// Spawn `cmd`, write `script` to its stdin, close it and collect the output.
fn run_with_stdin(mut cmd: Command, script: &str) -> io::Result<std::process::Output> {
    let mut child = cmd.spawn()?;
    let written = match child.stdin.take() {
        Some(mut stdin) => stdin.write_all(script.as_bytes()),
        None => Err(io::Error::other("osascript stdin is not piped")),
    };
    if let Err(e) = written {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    child.wait_with_output()
}

impl ConsentDialog for OsascriptDialog {
    fn confirm(&self, prompt: &Prompt, timeout: Duration) -> DialogOutcome {
        // #12942: the script (and its code) goes to stdin, never argv.
        let (cmd, script) = osascript_command(prompt, timeout);
        match run_with_stdin(cmd, &script) {
            Err(e) => DialogOutcome::Failed(e.to_string()),
            Ok(o) => read_outcome(
                prompt.kind,
                o.status.success(),
                &String::from_utf8_lossy(&o.stdout),
                &String::from_utf8_lossy(&o.stderr),
            ),
        }
    }
}

/// How an `osascript` run ended, from its exit status and output.
///
/// Why: the agent path must tell Deny, a dismissal and a broken helper apart
/// (#13489); the operator kinds keep their mapping (a non-zero exit is Deny,
/// their cancel button).
/// What: success with `gave up:true` is `TimedOut`, with `button returned:Allow`
/// `Confirmed`, anything else `Denied`. A non-zero exit of an agent request is
/// `Dismissed` on error -128 (user canceled) and `Failed` otherwise.
/// Test: `osascript_outcomes_read_apart`.
pub fn read_outcome(kind: PromptKind, success: bool, stdout: &str, stderr: &str) -> DialogOutcome {
    if !success {
        return match kind {
            PromptKind::Grant | PromptKind::Unlock => DialogOutcome::Denied,
            PromptKind::AgentRequest if stderr.contains("-128") => DialogOutcome::Dismissed,
            PromptKind::AgentRequest => DialogOutcome::Failed(stderr.trim().to_owned()),
        };
    }
    if stdout.contains("gave up:true") {
        DialogOutcome::TimedOut
    } else if stdout.contains("button returned:Allow") {
        DialogOutcome::Confirmed
    } else {
        DialogOutcome::Denied
    }
}

/// A bundle id the dialog can show: `[A-Za-z0-9.-]`, 1 to 255 bytes.
pub fn valid_bundle_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 255
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

/// Bad-code times inside the strike window.
#[derive(Debug, Default)]
pub struct Strikes {
    times: VecDeque<f64>,
}

impl Strikes {
    fn prune(&mut self, now: f64) {
        while self.times.front().is_some_and(|t| now - t >= STRIKE_WINDOW) {
            self.times.pop_front();
        }
    }

    /// True while [`STRIKE_LIMIT`] bad codes fall inside the window.
    pub fn locked(&mut self, now: f64) -> bool {
        self.prune(now);
        self.times.len() >= STRIKE_LIMIT
    }

    /// Record one bad code.
    pub fn strike(&mut self, now: f64) {
        self.prune(now);
        self.times.push_back(now);
    }
}

fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0u8; N];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// A uniform six-digit code.
pub fn six_digits() -> io::Result<String> {
    loop {
        let n = u32::from_le_bytes(random::<4>()?);
        // Rejection sampling: drop the top partial range, so no digit is favoured.
        if n < 4_294_000_000 {
            return Ok(format!("{:06}", n % 1_000_000));
        }
    }
}

/// A one-use grant code: `tc-` plus 120 random bits.
pub fn grant_code() -> io::Result<String> {
    Ok(format!("tc-{}", hex::encode(random::<15>()?)))
}

/// A challenge id for a confirmed dialog.
pub fn challenge_id() -> io::Result<String> {
    Ok(format!("ch-{}", hex::encode(random::<12>()?)))
}

/// A uuid4 string, for an MCP call that names no `request_id`.
pub fn uuid4() -> io::Result<String> {
    let mut b = random::<16>()?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    ))
}

/// Compare two codes without an early exit.
pub fn same_code(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}
