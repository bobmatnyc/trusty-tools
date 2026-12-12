//! The operator CLI verbs: `grant`, `grants`, `revoke`, `abort`, `resume`, `status`, `lease`, `lockout`, `unlock`.
//!
//! Why: the operator mints from a terminal; an agent running the same CLI in
//! Bash has no `/dev/tty`, so it cannot type the dialog code (plan section 6;
//! pattern of trusty-browser's `cli_operator.rs`).
//! What: [`run`] parses the verbs and talks newline JSON to `operator.sock`.
//! `grant` opens `/dev/tty` before it touches the socket (no TTY: exit 3,
//! nothing sent), sends `grant_request`, reads the dialog code through a
//! [`CodeSource`], sends `grant_confirm` and prints the one-use `tc-` code.
//! `unlock` runs the same TTY-first flow with `unlock_request` and
//! `unlock_confirm` to clear a persisted lockout (#11460).
//! #12942: the code prompt names the dialog that showed the code, reads with
//! echo off, and gives up when the code expires; an expired or blank entry
//! sends nothing, says to re-run the verb and exits 1. The code is never shown
//! again.
//! Test: `no_tty_grant_never_reaches_the_broker`, `wrong_code_refuses_and_locks_out`,
//! `tests/grant_prompt.rs`.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::broker::refusal;
use crate::consent::DIALOG_CODE_TTL;

/// Exit code when `/dev/tty` cannot be opened.
pub const EXIT_NO_TTY: u8 = 3;

/// Where the operator types the dialog code.
pub trait CodeSource {
    /// Show `prompt` and read one line within `limit`; `Ok(None)` when `limit` passes first.
    fn read_code(&mut self, prompt: &str, limit: Duration) -> io::Result<Option<String>>;
}

/// The controlling terminal, opened read-write.
pub struct DevTty(std::fs::File);

impl DevTty {
    /// Open `/dev/tty`; fails with no controlling terminal.
    pub fn open() -> io::Result<DevTty> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .map(DevTty)
    }
}

impl CodeSource for DevTty {
    fn read_code(&mut self, prompt: &str, limit: Duration) -> io::Result<Option<String>> {
        let line = {
            // #12942: the typed code is not echoed; echo is off before the prompt shows.
            let _quiet = NoEcho::set(&self.0)?;
            write!(self.0, "{prompt}")?;
            self.0.flush()?;
            read_line_within(&self.0, limit)?
        };
        writeln!(self.0)?;
        Ok(line)
    }
}

/// Echo turned off on a terminal; the saved mode comes back on drop.
struct NoEcho {
    fd: RawFd,
    saved: libc::termios,
}

impl NoEcho {
    fn set(tty: &File) -> io::Result<NoEcho> {
        let fd = tty.as_raw_fd();
        // SAFETY: termios is plain data; tcgetattr fills it or fails.
        let mut mode: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: `fd` is open for the life of `tty`; `mode` is a valid pointer.
        if unsafe { libc::tcgetattr(fd, &mut mode) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let saved = mode;
        mode.c_lflag &= !(libc::ECHO | libc::ECHONL);
        // SAFETY: as above; `mode` came from tcgetattr.
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &mode) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(NoEcho { fd, saved })
    }
}

impl Drop for NoEcho {
    fn drop(&mut self) {
        // SAFETY: restores the mode tcgetattr read from the same fd.
        unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &self.saved) };
    }
}

/// True when `fd` is readable within `limit`.
fn readable_within(fd: RawFd, limit: Duration) -> io::Result<bool> {
    if usize::try_from(fd).map_or(true, |f| f >= libc::FD_SETSIZE) {
        return Err(io::Error::other("tty descriptor out of select range"));
    }
    let deadline = Instant::now() + limit;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let mut tv = libc::timeval {
            tv_sec: left.as_secs() as libc::time_t,
            tv_usec: left.subsec_micros() as libc::suseconds_t,
        };
        // SAFETY: fd_set is plain data and `fd` is inside FD_SETSIZE (checked above).
        let mut set: libc::fd_set = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        unsafe {
            libc::FD_ZERO(&mut set);
            libc::FD_SET(fd, &mut set);
        }
        // select, not poll: macOS poll does not support tty devices.
        // SAFETY: every pointer is valid for the call.
        let n = unsafe {
            libc::select(
                fd + 1,
                &mut set,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut tv,
            )
        };
        match n {
            0 => return Ok(false),
            n if n > 0 => return Ok(true),
            _ => {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
        }
    }
}

/// Read one trimmed line from a terminal, or `None` when `limit` passes first.
///
/// Why: the dialog code expires; a prompt that waits past that strands the
/// operator (#12942).
/// What: waits with `select` for a whole line (canonical mode); on the limit
/// it discards any half-typed input so it never reaches the shell.
/// Test: `tty_read_gives_up_at_the_limit`, `tty_read_returns_a_typed_line`.
pub fn read_line_within(tty: &File, limit: Duration) -> io::Result<Option<String>> {
    let fd = tty.as_raw_fd();
    if !readable_within(fd, limit)? {
        // SAFETY: `fd` is open for the life of `tty`.
        unsafe { libc::tcflush(fd, libc::TCIFLUSH) };
        return Ok(None);
    }
    let mut line = String::new();
    BufReader::new(tty).read_line(&mut line)?;
    Ok(Some(line.trim().to_owned()))
}

/// One `operator.sock` connection.
pub struct OperatorClient {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
}

impl OperatorClient {
    /// Connect to `<state>/operator.sock`; the dialog may take a minute.
    pub fn connect(state: &Path) -> io::Result<OperatorClient> {
        let writer = UnixStream::connect(state.join("operator.sock"))?;
        writer.set_read_timeout(Some(Duration::from_secs(90)))?;
        let reader = BufReader::new(writer.try_clone()?);
        Ok(OperatorClient { writer, reader })
    }

    /// Send one request, read one reply.
    pub fn send(&mut self, request: &Value) -> io::Result<Value> {
        writeln!(self.writer, "{request}")?;
        let mut line = String::new();
        self.reader.read_line(&mut line)?;
        serde_json::from_str(&line).map_err(|e| io::Error::other(e.to_string()))
    }
}

/// How long the CLI waits for the code: the broker's `code_expires_in`, at most [`DIALOG_CODE_TTL`].
fn code_limit(expires_in: &Value) -> Duration {
    let secs = expires_in
        .as_f64()
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map_or(DIALOG_CODE_TTL, |s| s.min(DIALOG_CODE_TTL));
    Duration::from_secs_f64(secs)
}

/// The code prompt: which dialog showed the code, when it expires, how to recover.
///
/// Test: `prompt_names_the_grant_dialog_and_hides_the_code`.
pub fn code_prompt(unlock: bool, limit: Duration) -> String {
    let verb = if unlock { "unlock" } else { "grant" };
    format!(
        "Type the code shown in the trusty-computer {verb} dialog (expires in {} s).\n\
         It is not shown again: if you did not note it, press Enter and re-run \
         `trusty-computer {verb}`.\nCode: ",
        limit.as_secs()
    )
}

/// The grant (or unlock) flow after the TTY is open: request, read the code, confirm.
///
/// Why: the code exists only in the dialog, which closed on Allow (#12942).
/// What: returns the first refusal, the `grant_confirm` (or `unlock_confirm`)
/// reply, or a local `code_expired` (no entry before the code expired) or
/// `no_code` (a blank entry) refusal; neither local case sends a confirm.
/// Test: `wrong_code_refuses_and_locks_out`, `unentered_code_sends_no_confirm`.
pub fn grant_flow(
    client: &mut OperatorClient,
    request: &Value,
    tty: &mut dyn CodeSource,
) -> io::Result<Value> {
    let reply = client.send(request)?;
    let Some(challenge) = reply["result"]["challenge"].as_str() else {
        return Ok(reply);
    };
    let unlock = request["op"] == "unlock_request";
    let limit = code_limit(&reply["result"]["code_expires_in"]);
    let code = match tty.read_code(&code_prompt(unlock, limit), limit)? {
        None => return Ok(refusal("code_expired", "the dialog code expired")),
        Some(c) if c.is_empty() => return Ok(refusal("no_code", "no code was entered")),
        Some(c) => c,
    };
    let confirm = if unlock {
        "unlock_confirm"
    } else {
        "grant_confirm"
    };
    client.send(&json!({"op": confirm, "challenge": challenge, "code": code}))
}

/// The recovery line for a refused `grant` or `unlock`: the code is gone, so re-run the verb.
fn recovery_hint(verb: &str, reply: &Value) -> Option<String> {
    const GONE: [&str; 5] = [
        "no_code",
        "code_expired",
        "bad_code",
        "bad_challenge",
        "dialog_timeout",
    ];
    let code = reply["code"].as_str()?;
    (reply["ok"] != json!(true) && GONE.contains(&code)).then(|| {
        format!(
            "trusty-computer {verb}: the code is shown only in the {verb} dialog and is not \
             shown again; re-run `trusty-computer {verb}` for a new dialog and code"
        )
    })
}

/// `30m`, `90s`, `1h` or bare seconds.
pub fn parse_duration(text: &str) -> Option<f64> {
    let (num, unit) = match text.char_indices().last()? {
        (i, 's') => (&text[..i], 1.0),
        (i, 'm') => (&text[..i], 60.0),
        (i, 'h') => (&text[..i], 3600.0),
        _ => (text, 1.0),
    };
    num.parse::<f64>().ok().map(|n| n * unit)
}

/// `$HOME/.trusty/computer`.
pub fn default_state() -> PathBuf {
    let home = std::env::var_os("HOME").unwrap_or_else(|| ".".into());
    PathBuf::from(home).join(".trusty/computer")
}

fn grant_request(args: &[String]) -> Result<Value, String> {
    let mut req = json!({"op": "grant_request"});
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |k: &str| it.next().cloned().ok_or(format!("{k} needs a value"));
        match a.as_str() {
            "--pid" | "--window" => {
                let key = if a == "--pid" { "pid" } else { "window_id" };
                let n: u64 = val(a)?
                    .parse()
                    .map_err(|_| format!("{a} must be a number"))?;
                req[key] = json!(n);
            }
            "--ttl" | "--idle-ttl" => {
                let key = if a == "--ttl" { "ttl" } else { "idle_ttl" };
                let v = val(a)?;
                req[key] = json!(parse_duration(&v).ok_or(format!("bad duration {v}"))?);
            }
            "--tools" => {
                let tools: Vec<String> = val(a)?.split(',').map(str::to_owned).collect();
                req["tools"] = json!(tools);
            }
            "--max-actions" => {
                // #12941: 0 is parsed here and refused by the broker as `bad_max_actions`.
                let n: u64 = val(a)?
                    .parse()
                    .map_err(|_| format!("{a} must be a whole number"))?;
                req["max_actions"] = json!(n);
            }
            "--allow-sensitive" => req["allow_sensitive"] = json!(true),
            b if !b.starts_with('-') && req.get("bundle_id").is_none() => {
                req["bundle_id"] = json!(b)
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(req)
}

fn print_reply(reply: &Value) -> u8 {
    if reply["ok"] == json!(true) {
        println!("{}", reply.get("result").unwrap_or(&Value::Null));
        0
    } else {
        eprintln!(
            "refused: {} {}",
            reply["code"].as_str().unwrap_or("?"),
            reply["error"].as_str().unwrap_or("")
        );
        1
    }
}

/// Run one operator verb; `args` starts at the verb. Returns the exit code.
///
/// Why: one parser for every verb, and the TTY check runs before the socket.
/// Test: `no_tty_grant_never_reaches_the_broker`, `cli_verbs_drive_the_operator_socket`.
pub fn run(args: &[String]) -> u8 {
    let mut state = default_state();
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match (a.as_str(), it.as_slice().first()) {
            ("--state", Some(dir)) => {
                state = PathBuf::from(dir);
                it.next();
            }
            _ => rest.push(a.clone()),
        }
    }
    let Some((verb, tail)) = rest.split_first() else {
        return 2;
    };
    let request = match (verb.as_str(), tail) {
        ("grant", tail) => match grant_request(tail) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("trusty-computer grant: {e}");
                return 2;
            }
        },
        ("revoke", [id]) => json!({"op": "revoke", "grant_id": id}),
        // #13166: end an agent's handover pause.
        ("resume", [id]) => json!({"op": "resume", "grant_id": id}),
        // #12940: `abort` with no id ends every live grant.
        ("abort", [id]) => json!({"op": "abort", "grant_id": id}),
        ("grants" | "status" | "lease" | "lockout" | "abort", []) => json!({"op": verb}),
        ("unlock", []) => json!({"op": "unlock_request"}),
        _ => return 2,
    };
    // The TTY first: with no terminal, nothing reaches the broker.
    let mut tty = None;
    if verb == "grant" || verb == "unlock" {
        match DevTty::open() {
            Ok(t) => tty = Some(t),
            Err(e) => {
                eprintln!("refused: no_tty /dev/tty is required to enter the dialog code ({e})");
                return EXIT_NO_TTY;
            }
        }
    }
    let reply = OperatorClient::connect(&state).and_then(|mut c| match tty.as_mut() {
        Some(t) => grant_flow(&mut c, &request, t),
        None => c.send(&request),
    });
    match reply {
        Ok(r) => {
            // #12942: say how to recover at once; the exit stays non-zero.
            if tty.is_some()
                && let Some(hint) = recovery_hint(verb, &r)
            {
                eprintln!("{hint}");
            }
            print_reply(&r)
        }
        Err(e) => {
            eprintln!("trusty-computer: broker at {}: {e}", state.display());
            1
        }
    }
}
