//! The question to Codex whether a thread may get a message now (#14516).
//!
//! Why: a reply is pushed only into a chat that is pinned at that moment. Only
//! Codex knows that, and a copy of its list can be out of date.
//! What: [`check_pinned`] starts one short `codex app-server` over stdio and asks
//! it twice: `threadSection/list` for the one section named `Pinned`, then
//! `thread/list` for this thread in that section, not archived. Yes is exactly
//! this thread, in exactly that section. Everything else is an error that says
//! why: no such row, no or two such sections, an error answer, the time limit,
//! or an answer in another form. The names and forms are those of the schema
//! that `codex app-server generate-json-schema` writes (0.171.0); Codex marks
//! them experimental, so another version holds a reply and never guesses.
//! The same conversation then asks `hooks/list` for the thread's folder: the hook
//! that decides again at the moment of delivery must be ready ([`super::hook`]). That
//! folder must exist, as Codex starts the hook in it and else lets a message pass.
//! Codex's own files are not read.
//! [`queue_for_pinned`] is the one sender. It takes the yes, made a [`Proven`]
//! pin, and each yes is good for one send.
//! "Pinned now" does not say that the thread was pinned all the time. The answer
//! also carries `sectionEnteredAt`, whole seconds, which a repin sets anew.
//! [`Pin::unbroken_since`] is the proof a retry needs. [`Pin::proven`] is the proof
//! every send needs: that time is known and in an earlier second than the
//! question, so a repin after it shows. It goes into the header, and the hook lets
//! the message pass only while the thread still has that time (#14516).
//! Test: `tests/codex_wake.rs`, `tests/codex_owner.rs`.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use super::hook::{check_files, check_listed};
use crate::process::{RunFailure, end_group, run_bounded_group_closed};
use crate::profiles::odict::{as_str, dict, text};
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pystr::collapse_space;
use crate::pyval::{dumps, get};

/// The name of the section Codex keeps the pinned chats in.
const SECTION: &str = "Pinned";
/// The time for the whole question.
const LIMIT: Duration = Duration::from_secs(10);
/// How long the program may take to end by itself once its input is closed.
const GRACE: Duration = Duration::from_secs(1);
/// `QUEUE_TIMEOUT` of the Python sender.
const QUEUE_TIMEOUT: Duration = Duration::from_secs(20);
/// The most output that is read.
const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// A yes of Codex for one thread, good for one send ([`queue_for_pinned`]). It is
/// never stored and cannot be made elsewhere or copied.
#[derive(Debug)]
pub(super) struct Pin {
    thread: String,
    entered: Option<i64>,
}

impl Pin {
    /// `sectionEnteredAt`: when the thread came into the section, if Codex says it.
    pub(super) fn entered(&self) -> Option<i64> {
        self.entered
    }

    /// Why: a thread unpinned after the reply was made must not get it, also when it
    /// is pinned again before the retry.
    /// What: whether this pin is the one seen as `entered` by a question asked at
    /// `asked`: the same known time, and in an earlier second than the question. A
    /// repin in the question's own second or later shows; one in the same second as
    /// `entered` would not, so that second must have been over.
    /// Test: `a_pin_is_proven_unbroken_only_by_the_same_earlier_second`,
    /// `a_retry_needs_proof_that_the_pin_was_never_broken`.
    pub(super) fn unbroken_since(&self, entered: Option<i64>, asked: f64) -> bool {
        entered.is_some_and(|at| self.entered == Some(at) && (at as f64) < asked.floor())
    }

    /// Why: an unpin and repin between the queue and the delivery must be seen;
    /// only a pin time that a repin cannot repeat lets the hook see it.
    /// What: the pin of a question that started at `asked`, if Codex gave its time
    /// and that time is in an earlier second; else why not. `None == None` proves
    /// nothing.
    /// Test: `a_pin_is_proven_only_by_a_known_earlier_second`,
    /// `a_pin_without_a_proven_time_sends_nothing`.
    pub(super) fn proven(self, asked: f64) -> Result<Proven, String> {
        match self.entered {
            Some(at) if (at as f64) < asked.floor() => Ok(Proven {
                thread: self.thread,
                at,
            }),
            _ => Err("pin not proven unbroken".to_owned()),
        }
    }
}

/// A [`Pin`] whose time is proven ([`Pin::proven`]): the only thing
/// [`queue_for_pinned`] takes.
#[derive(Debug)]
pub(super) struct Proven {
    thread: String,
    at: i64,
}

/// Why: the one place that says whether a push is allowed.
/// What: as the module doc says; `codex` is the command without its arguments,
/// `hook` the folder of the hook files.
/// `Err` is the reason why `thread` gets nothing.
/// Test: `only_a_clear_yes_of_codex_sends_a_reply`,
/// `a_program_that_ends_early_holds_the_reply`,
/// `a_question_without_an_answer_ends_at_the_limit_and_holds`,
/// `the_question_has_the_form_codex_documents`, `only_a_ready_hook_sends_a_reply`.
pub(super) fn check_pinned(codex: &[String], hook: &Path, thread: &str) -> Result<Pin, String> {
    let (prog, rest) = codex.split_first().ok_or("the codex command is empty")?;
    let mut child = Command::new(prog)
        .args(rest)
        .args(["app-server", "--disable", "daemon_auto_start"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("Codex cannot be asked, could not start {prog}: {e}"))?;
    let said = match (child.stdin.take(), child.stdout.take()) {
        (Some(input), Some(output)) => {
            let mut talk = Talk::new(input, output);
            talk.pin(thread, hook)
        }
        _ => Err("Codex cannot be asked: no pipe".to_owned()),
    };
    // `talk` is gone, so the program's input is closed.
    end_group(&mut child, GRACE);
    let pin = said?;
    check_files(hook)?;
    Ok(pin)
}

/// Why: the one place that sends anything to a Codex thread. It takes a [`Proven`]
/// pin, which only a [`Pin`] of [`check_pinned`] becomes, so nothing is sent
/// without a yes of Codex, and takes it away, so one yes is good for one send.
/// What: runs `codex queue` once for the thread of `pin`, with the message that
/// `message` writes for the pin's time: the claim's new state, and why it is not
/// `queued`.
/// Test: `one_place_asks_and_sends`, `no_path_reaches_a_thread_that_is_not_pinned`,
/// `an_unpin_and_repin_between_the_queue_and_the_delivery_is_refused`.
pub(super) fn queue_for_pinned(
    codex: &[String],
    pin: Proven,
    message: impl FnOnce(i64) -> String,
) -> (&'static str, String) {
    let Some((prog, rest)) = codex.split_first() else {
        return ("failed", "the queue command is empty".to_owned());
    };
    // #14516: the header carries the time this send was proven under.
    let message = message(pin.at);
    let mut cmd = Command::new(prog);
    cmd.args(rest)
        .args(["queue", "--disable", "daemon_auto_start", "--thread"])
        .args([pin.thread.as_str(), "--message", message.as_str()]);
    match run_bounded_group_closed(cmd, QUEUE_TIMEOUT) {
        Ok(f) if f.status.success() => ("queued", String::new()),
        Ok(f) => match (f.status.code(), f.status.signal()) {
            (Some(code), _) => {
                let said = collapse_space(&String::from_utf8_lossy(&f.stderr));
                let said: String = said.chars().take(300).collect();
                // #14516: nobody has shown that such an exit queued nothing.
                ("unknown", format!("exit {code}: {said}"))
            }
            // Killed part way: the line may already be in the queue.
            (None, signal) => (
                "unknown",
                format!("killed by signal {}", signal.unwrap_or(0)),
            ),
        },
        Err(RunFailure::Spawn(e)) => ("failed", format!("could not start {prog}: {e}")),
        Err(RunFailure::Timeout) => {
            let secs = QUEUE_TIMEOUT.as_secs();
            ("unknown", format!("no result within {secs} s"))
        }
        Err(RunFailure::Wait(e)) => ("unknown", format!("could not wait for it: {e}")),
    }
}

/// One conversation with the program.
struct Talk {
    input: ChildStdin,
    lines: Receiver<String>,
    end: Instant,
    /// The id of the last request.
    id: i64,
}

impl Talk {
    fn new(input: ChildStdin, output: impl Read + Send + 'static) -> Self {
        let (tx, lines) = channel();
        // Ends with the program's output, or when nobody listens any more.
        std::thread::spawn(move || {
            for line in BufReader::new(output.take(MAX_BYTES)).lines() {
                let Ok(line) = line else { return };
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        Self {
            input,
            lines,
            end: Instant::now() + LIMIT,
            id: 0,
        }
    }

    /// Whether the program took the message.
    fn write(&mut self, message: Vec<(&str, PyValue)>) -> bool {
        let line = format!("{}\n", dumps(&dict(message), None, false));
        let sent = self.input.write_all(line.as_bytes());
        sent.and_then(|()| self.input.flush()).is_ok()
    }

    /// The `result` of one request. Notices and requests of the program are skipped.
    fn ask(&mut self, method: &str, params: PyValue) -> Result<PyValue, String> {
        self.id += 1;
        let id = PyValue::Int(PyInt::Small(self.id));
        let request = vec![("id", id), ("method", text(method)), ("params", params)];
        if !self.write(request) {
            return Err(no_answer(method));
        }
        loop {
            let left = self.end.saturating_duration_since(Instant::now());
            let line = self.lines.recv_timeout(left).map_err(|e| match e {
                RecvTimeoutError::Timeout => {
                    format!("Codex did not answer {method} within {} s", LIMIT.as_secs())
                }
                RecvTimeoutError::Disconnected => no_answer(method),
            })?;
            let answer = loads(&line).map_err(|_| unknown_form(method))?;
            let ours =
                matches!(get(&answer, "id"), Some(PyValue::Int(PyInt::Small(n))) if *n == self.id);
            if !ours || get(&answer, "method").is_some() {
                continue;
            }
            if let Some(error) = get(&answer, "error") {
                let said = collapse_space(as_str(get(error, "message")).unwrap_or("no reason"));
                let said: String = said.chars().take(200).collect();
                return Err(format!("Codex refused {method}: {said}"));
            }
            return match get(&answer, "result") {
                Some(r @ PyValue::Dict(_)) => Ok(r.clone()),
                _ => Err(unknown_form(method)),
            };
        }
    }

    fn pin(&mut self, thread: &str, hook: &Path) -> Result<Pin, String> {
        let client = dict(vec![
            ("name", text("trusty-architect-mcp")),
            ("version", text(env!("CARGO_PKG_VERSION"))),
        ]);
        self.ask("initialize", dict(vec![("clientInfo", client)]))?;
        // An end of the program here shows at the next request.
        self.write(vec![("method", text("initialized"))]);

        let method = "threadSection/list";
        let sections = self.ask(method, dict(Vec::new()))?;
        let bad = || unknown_form(method);
        // A further page could hold a second section of this name.
        if !matches!(get(&sections, "nextCursor"), None | Some(PyValue::Null)) {
            return Err("Codex has more sections than one answer holds".to_owned());
        }
        let mut found = Vec::new();
        for s in rows(&sections).ok_or_else(bad)? {
            let name = as_str(get(s, "name")).ok_or_else(bad)?;
            let id = as_str(get(s, "id")).filter(|id| !id.is_empty());
            let id = id.ok_or_else(bad)?;
            if name == SECTION {
                found.push(id);
            }
        }
        let [section] = found[..] else {
            return Err(format!(
                "Codex has {} sections named {SECTION}, not one",
                found.len()
            ));
        };

        let method = "thread/list";
        let bad = || unknown_form(method);
        let params = dict(vec![
            ("includedThreadIds", PyValue::List(vec![text(thread)])),
            ("sectionId", text(section)),
            ("archived", PyValue::Bool(false)),
        ]);
        let threads = self.ask(method, params)?;
        let (entered, cwd) = match rows(&threads).ok_or_else(bad)? {
            [] => return Err(format!("the thread {thread} is not pinned")),
            // #14516: the row's own section, as a version that does not know
            // `sectionId` could return the thread from any section.
            [row]
                if as_str(get(row, "id")) == Some(thread)
                    && get(row, "section").and_then(|s| as_str(get(s, "id"))) == Some(section) =>
            {
                let entered = match get(row, "sectionEnteredAt") {
                    None | Some(PyValue::Null) => None,
                    Some(PyValue::Int(PyInt::Small(n))) => Some(*n),
                    Some(_) => return Err(bad()),
                };
                (entered, as_str(get(row, "cwd")).ok_or_else(bad)?)
            }
            _ => return Err(bad()),
        };
        // `.` in it needs the right to enter it, as starting a program there does.
        if !Path::new(cwd).join(".").is_dir() {
            return Err(format!("the thread's folder {cwd} cannot be used"));
        }

        let method = "hooks/list";
        let bad = || unknown_form(method);
        let params = dict(vec![("cwds", PyValue::List(vec![text(cwd)]))]);
        let said = self.ask(method, params)?;
        let [folder] = rows(&said).ok_or_else(bad)? else {
            return Err(bad());
        };
        if as_str(get(folder, "cwd")) != Some(cwd) {
            return Err(bad());
        }
        let Some(PyValue::List(hooks)) = get(folder, "hooks") else {
            return Err(bad());
        };
        check_listed(hooks, hook).ok_or_else(bad)??;
        Ok(Pin {
            thread: thread.to_owned(),
            entered,
        })
    }
}

/// The rows of a list answer.
fn rows(answer: &PyValue) -> Option<&[PyValue]> {
    match get(answer, "data") {
        Some(PyValue::List(rows)) => Some(rows),
        _ => None,
    }
}

fn no_answer(method: &str) -> String {
    format!("Codex ended without an answer to {method}")
}

fn unknown_form(method: &str) -> String {
    format!("Codex answered {method} in a form this program does not know")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_is_proven_unbroken_only_by_the_same_earlier_second() {
        let asked = 1_000.9;
        for (then, now, proven) in [
            (Some(999), Some(999), true),
            (Some(1), Some(1), true),
            // The second of the question, and later ones.
            (Some(1_000), Some(1_000), false),
            (Some(1_001), Some(1_001), false),
            // Pinned again since, or not known.
            (Some(999), Some(1_002), false),
            (Some(999), None, false),
            (None, Some(999), false),
            (None, None, false),
        ] {
            let pin = Pin {
                thread: String::new(),
                entered: now,
            };
            assert_eq!(pin.unbroken_since(then, asked), proven, "{then:?} {now:?}");
        }
    }

    #[test]
    fn a_pin_is_proven_only_by_a_known_earlier_second() {
        let asked = 1_000.9;
        for (entered, at) in [
            (Some(999), Some(999)),
            (Some(1_000), None),
            (Some(1_001), None),
            (None, None),
        ] {
            let pin = Pin {
                thread: "t".to_owned(),
                entered,
            };
            let got = pin.proven(asked).ok().map(|p| (p.thread, p.at));
            assert_eq!(got, at.map(|at| ("t".to_owned(), at)), "{entered:?}");
        }
    }
}
