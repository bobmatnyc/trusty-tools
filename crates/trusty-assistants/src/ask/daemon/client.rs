//! The client side: find or start the instance's daemon, then ask (#11650).
//!
//! Why/What: see the parent module. The client waits on the daemon's
//! readiness line, an event; its one timer is [`START_BUDGET`], which bounds
//! how long a CLI call waits for a daemon that never gets ready.
//! Test: `super::tests` and `tests/ask_daemon.rs`.

use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, ChildStdin, Command};
use trusty_common::uds::{UdsSecurityError, connect_hardened};

use crate::ask::request_usage::usage_log_from_env;
use crate::ask::{AskKind, AskOrigin, ThreadRef};
use crate::assistants::AssistantHome;

use super::{
    AskDaemonError, AskReply, AskRequest, BUSY_LINE, CHECK_PROTOCOL_VERSION, DAEMON_VERB,
    MAX_LINE_BYTES, READY_LINE, ReplyErrorKind, ReplyOutcome, THREAD_PROTOCOL_VERSION, data_dir,
    instance_log_in, instance_socket_in, request_protocol, resolve_home,
};

/// How long a client waits for a spawned daemon's readiness line.
pub const START_BUDGET: Duration = Duration::from_secs(15);

/// How many daemons one ask may start before giving up. Each start that
/// loses a bind race, or whose daemon exits before the connect, costs one.
const MAX_STARTS: u32 = 5;

/// How to start an instance's daemon.
///
/// Why: the CLI runs its own executable (`ta ask-daemon <id>`); a test runs
/// a stand-in to reach the start-failure paths.
/// What: `program`, then `args`, then `ask-daemon <id>`. stdin and stdout
/// are pipes, stderr appends to the instance log, and the child gets its own
/// process group so a Ctrl-C at the client's terminal does not reach it.
/// Test: `super::tests::a_daemon_that_dies_at_start_names_its_log`,
/// `super::tests::a_daemon_that_never_gets_ready_is_stopped`.
#[derive(Debug, Clone)]
pub struct DaemonLauncher {
    program: PathBuf,
    args: Vec<String>,
    budget: Duration,
    /// #11742: print one stderr line before the first start.
    progress: bool,
}

impl DaemonLauncher {
    /// This executable as the daemon.
    pub fn current_exe() -> Result<Self, AskDaemonError> {
        let program =
            std::env::current_exe().map_err(AskDaemonError::io("locate this executable"))?;
        Ok(Self::program(program))
    }

    /// `program` as the daemon.
    pub fn program(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            budget: START_BUDGET,
            progress: false,
        }
    }

    /// Arguments placed before `ask-daemon <id>`.
    #[must_use]
    pub fn with_args(mut self, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    /// Print `<bin>: starting <id> assistant…` on stderr before a start.
    ///
    /// Why (#11742): a cold ask waits about 10 s for the daemon with no
    /// output. What: one line per ask, on stderr only, so a script reading
    /// stdout sees only the answer; a warm ask starts nothing and prints
    /// nothing.
    /// Test: `a_cold_ask_reports_the_start_on_stderr_only` (`tests/ask_daemon.rs`).
    #[must_use]
    pub fn with_progress(mut self) -> Self {
        self.progress = true;
        self
    }

    /// Replace [`START_BUDGET`].
    #[must_use]
    pub fn with_budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }
}

/// What one start produced.
enum Started {
    /// A daemon is ready; dropping the lease releases it.
    Ready(ChildStdin),
    /// Another daemon already serves the socket.
    Busy,
}

/// The home of `raw_id`, or why no ask may reach it: unknown, relay-only
/// ([`AskDaemonError::RelayOnly`], #14124) or stopped.
/// Test: `ta_ask_refuses_the_relay_only_instance_before_a_daemon_starts`,
/// `stopped_stays_stopped` (`tests/ask_daemon.rs`).
fn askable_home(root: Option<&Path>, raw_id: &str) -> Result<AssistantHome, AskDaemonError> {
    let home = resolve_home(root, raw_id)?;
    // #14124: refused here, before a daemon starts or a file is written.
    if home.id().is_relay_only() {
        return Err(AskDaemonError::RelayOnly);
    }
    match crate::lifecycle::refusal(&home) {
        Some(reason) => Err(AskDaemonError::Stopped(reason)),
        None => Ok(home),
    }
}

/// Ask instance `raw_id` a question, starting its daemon if none is running.
///
/// Why: requirement 1, the `ta ask` path.
/// What: refuses an unknown id, the relay-only `architect` (#14124) and a
/// stopped instance ([`AskDaemonError::Stopped`], #12453), before anything
/// connects or starts ([`askable_home`]). Then, up to
/// [`MAX_STARTS`] times: connect (socket checked for owner, 0600 and a 0700
/// directory); on "nobody serving" start a daemon and wait for its readiness
/// line; on `ready` connect and release the daemon; on `busy` connect to the
/// winner. Any other connect failure is returned at once, never "fixed" by
/// starting a daemon over it. `root` `None` means the default assistants root.
/// `kind` travels in the request (#12453), and so does `origin`, the entry
/// point calling: only [`AskOrigin::Cli`] is the owner's channel.
/// Test: `ask_starts_the_daemon_on_demand_and_it_exits_idle`,
/// `a_second_ask_reuses_the_running_daemon`,
/// `racing_asks_all_answer_through_one_daemon_at_a_time`
/// (`tests/ask_daemon.rs`); `super::tests::an_unknown_instance_is_named_with_its_path`,
/// `stopped_stays_stopped` (`tests/ask_daemon.rs`).
pub async fn ask_instance(
    root: Option<&Path>,
    raw_id: &str,
    question: &str,
    kind: AskKind,
    origin: AskOrigin,
    launcher: &DaemonLauncher,
) -> Result<String, AskDaemonError> {
    let home = askable_home(root, raw_id)?;
    ask_home_in(&home, &data_dir()?, question, kind, None, origin, launcher).await
}

/// Post `text` to instance `raw_id` in `thread`, starting its daemon if none
/// is running (#12453 M23).
///
/// Why: the `post_decision` MCP tool. The daemon owns the thread file, so a
/// thread turn has the same single writer as every other ask.
/// What: refuses through [`askable_home`] before anything is
/// written or started, then asks as [`ask_instance`] does with the thread in
/// the request (protocol 3) and `origin` naming the caller (#12453). The
/// reply is the turn's answer, or its stored answer when the key's turn is
/// already done.
/// Test: `mcp_post_decision_makes_one_thread_per_key` (`tests/ask_daemon.rs`),
/// `a_due_plan_of_the_relay_only_instance_fails_with_the_refusal` (`tests/ask_daemon.rs`),
/// `crate::mcp_serve::mcp_serve_tests::post_decision_refuses_the_relay_only_instance_and_writes_nothing`,
/// `crate::mcp_serve::mcp_serve_tests::post_decision_refuses_an_unknown_instance_and_writes_nothing`.
pub async fn post_to_thread(
    root: Option<&Path>,
    raw_id: &str,
    text: &str,
    thread: &ThreadRef,
    origin: AskOrigin,
    launcher: &DaemonLauncher,
) -> Result<String, AskDaemonError> {
    let home = askable_home(root, raw_id)?;
    ask_home_in(
        &home,
        &data_dir()?,
        text,
        AskKind::Ask,
        Some(thread),
        origin,
        launcher,
    )
    .await
}

/// [`ask_instance`] for a resolved home and an explicit data directory.
/// Test: `super::tests::a_daemon_that_dies_at_start_names_its_log`.
pub(super) async fn ask_home_in(
    home: &AssistantHome,
    dir: &Path,
    question: &str,
    kind: AskKind,
    thread: Option<&ThreadRef>,
    origin: AskOrigin,
    launcher: &DaemonLauncher,
) -> Result<String, AskDaemonError> {
    let origin = Some(origin);
    let socket = instance_socket_in(dir, home.id());
    let log = instance_log_in(dir, home.id());
    let id = home.id().to_string();
    let mut announced = !launcher.progress;
    for _ in 0..MAX_STARTS {
        if let Some(stream) = connect(&socket).await? {
            return exchange(stream, question, kind, thread, origin).await;
        }
        if !announced {
            // #11742: the cold-start notice; stderr, so stdout stays the answer.
            eprintln!("{}: starting {id} assistant…", crate::cli::BIN_NAME);
            announced = true;
        }
        match start(launcher, &id, &log).await? {
            Started::Ready(lease) => {
                let stream = connect(&socket).await?;
                // #11650: the connect is queued or accepted; the daemon may now
                // exit once this connection closes.
                drop(lease);
                if let Some(stream) = stream {
                    return exchange(stream, question, kind, thread, origin).await;
                }
            }
            Started::Busy => {}
        }
    }
    Err(AskDaemonError::Unreachable {
        id,
        log,
        attempts: MAX_STARTS,
    })
}

/// Ask the daemon already serving `socket`; never starts one. It sends no
/// origin, so the daemon treats the ask as no owner channel (#12453).
/// Test: `super::tests::an_ask_round_trips_and_the_daemon_exits_idle`,
/// `super::tests::a_protocol_mismatch_is_refused_both_ways`.
pub async fn ask_at(socket: &Path, question: &str) -> Result<String, AskDaemonError> {
    match connect(socket).await? {
        Some(stream) => exchange(stream, question, AskKind::Ask, None, None).await,
        None => Err(AskDaemonError::Disconnected),
    }
}

/// Send SIGTERM to the daemon serving `home`'s socket, if one does.
///
/// Why: #12453 — a confirmed stop must also stop a daemon that is already
/// running, including one built before the stop marker existed (an older
/// `ta` never checks it). Event driven: one dial, no polling.
/// What: dials the socket with the same hardened connect as an ask. Nobody
/// serving is `Ok(None)`. Otherwise the peer must have this process's uid;
/// its pid (`peer_pid`) gets SIGTERM while the connection is held, and that
/// pid is returned. The connection sends nothing, so it starts no ask.
/// Test: `stopped_stays_stopped` (`tests/ask_daemon.rs`).
pub async fn stop_running_daemon(home: &AssistantHome) -> Result<Option<u32>, AskDaemonError> {
    let socket = instance_socket_in(&data_dir()?, home.id());
    let Some(stream) = connect(&socket).await? else {
        return Ok(None);
    };
    trusty_common::uds::ensure_peer_is_self(&stream).map_err(AskDaemonError::Connect)?;
    let Some(pid) = trusty_common::uds::peer_pid(&stream) else {
        return Err(AskDaemonError::Io {
            what: "identify the running ask daemon",
            source: std::io::Error::other("the peer's pid is unavailable"),
        });
    };
    let raw = libc::pid_t::try_from(pid).map_err(|e| AskDaemonError::Io {
        what: "identify the running ask daemon",
        source: std::io::Error::other(e),
    })?;
    // SAFETY: `kill` takes plain integers; `raw` is the pid the kernel
    // reported for the peer of a connection this process still holds.
    if unsafe { libc::kill(raw, libc::SIGTERM) } != 0 {
        return Err(AskDaemonError::io("signal the running ask daemon")(
            std::io::Error::last_os_error(),
        ));
    }
    drop(stream);
    Ok(Some(pid))
}

/// Connect to `socket`; `None` when nobody serves it (absent or refused).
// #13064: `pub(super)` so `status::query_status` dials the same way.
pub(super) async fn connect(socket: &Path) -> Result<Option<UnixStream>, AskDaemonError> {
    // No socket yet: the directory may still be at its created mode, which
    // `connect_hardened` would refuse before it looked for the socket. The
    // daemon's bind hardens the directory.
    if matches!(std::fs::symlink_metadata(socket), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
    {
        return Ok(None);
    }
    match connect_hardened(socket).await {
        Ok(stream) => Ok(Some(stream)),
        Err(UdsSecurityError::StatForConnect { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            Ok(None)
        }
        Err(UdsSecurityError::Connect { source, .. })
            if matches!(
                source.kind(),
                std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(AskDaemonError::Connect(e)),
    }
}

/// Send one request on `stream` and read its reply.
///
/// What: the write half stays open until the reply is read; closing it
/// earlier would read as a hang-up and cancel the ask.
async fn exchange(
    stream: UnixStream,
    question: &str,
    kind: AskKind,
    thread: Option<&ThreadRef>,
    origin: Option<AskOrigin>,
) -> Result<String, AskDaemonError> {
    let (read, mut write) = stream.into_split();
    // #12518: the usage log travels in the request; see `AskRequest::usage_log`.
    let (line, sent) = thread_request_line(question, usage_log_from_env(), kind, thread, origin)?;
    write
        .write_all(line.as_bytes())
        .await
        .map_err(AskDaemonError::io("send the question"))?;
    let mut reply = String::new();
    let read = BufReader::new(read)
        .take(MAX_LINE_BYTES)
        .read_line(&mut reply)
        .await
        .map_err(AskDaemonError::io("read the answer"))?;
    drop(write);
    if read == 0 {
        return Err(AskDaemonError::Disconnected);
    }
    parse_reply(&reply, sent)
}

/// The answer in `line`, or the failure it reports. `sent` is the request's
/// version; a reply in any other version is a mismatch (#12453).
/// Test: `super::tests::a_protocol_mismatch_is_refused_both_ways`,
/// `super::tests::a_brief_is_refused_by_a_version_1_daemon`.
pub(super) fn parse_reply(line: &str, sent: u32) -> Result<String, AskDaemonError> {
    let value: serde_json::Value =
        serde_json::from_str(line).map_err(|e| AskDaemonError::BadReply(e.to_string()))?;
    let theirs = value.get("protocol").and_then(serde_json::Value::as_u64);
    if theirs != Some(u64::from(sent)) {
        return Err(AskDaemonError::ProtocolMismatch {
            ours: sent,
            theirs: theirs.and_then(|v| u32::try_from(v).ok()).unwrap_or(0),
        });
    }
    let reply: AskReply =
        serde_json::from_value(value).map_err(|e| AskDaemonError::BadReply(e.to_string()))?;
    match reply.outcome {
        ReplyOutcome::Answer { answer } => Ok(answer),
        ReplyOutcome::Error { kind, message } => Err(match kind {
            // #14330: `ta ask` sends no files, so it never gets `Attachment`.
            ReplyErrorKind::Ask | ReplyErrorKind::Attachment => AskDaemonError::Ask(message),
            // A daemon refusing our version replies in its own, caught above;
            // with equal versions this arm is a malformed refusal.
            ReplyErrorKind::BadRequest | ReplyErrorKind::ProtocolMismatch => {
                AskDaemonError::BadRequest(message)
            }
        }),
    }
}

/// The newline-terminated [`AskRequest`] for `question`, `usage_log` and
/// `kind`, with the version it is sent at, as `ta ask` sends it
/// ([`AskOrigin::Cli`], #12453). A plain ask sends no kind, at version 1.
/// Test: `super::tests::a_request_without_a_usage_log_is_unchanged_on_the_wire`,
/// `super::tests::a_brief_is_refused_by_a_version_1_daemon`.
// #12453 M23: production builds go through `thread_request_line`; this wrapper is test-only.
#[cfg(test)]
pub(super) fn request_line(
    question: &str,
    usage_log: Option<PathBuf>,
    kind: AskKind,
) -> Result<(String, u32), AskDaemonError> {
    thread_request_line(question, usage_log, kind, None, Some(AskOrigin::Cli))
}

/// The request line with an optional thread (#12453 M23) and the caller's
/// origin (#12453; `None` sends none). A request with a thread goes at
/// [`THREAD_PROTOCOL_VERSION`], a routine check (#12800) at
/// [`CHECK_PROTOCOL_VERSION`]; without one, with [`AskOrigin::Cli`], its
/// bytes are exactly the test-only `request_line`'s.
/// Test: `super::tests::a_thread_request_goes_at_version_3_and_writes_only_its_thread`,
/// `super::tests::origin_tests::the_origin_travels_on_the_wire_and_an_unknown_one_still_parses`.
pub(super) fn thread_request_line(
    question: &str,
    usage_log: Option<PathBuf>,
    kind: AskKind,
    thread: Option<&ThreadRef>,
    origin: Option<AskOrigin>,
) -> Result<(String, u32), AskDaemonError> {
    let kind = (kind != AskKind::Ask).then_some(kind);
    let protocol = match thread {
        // #12800: an older daemon must refuse a check, not run it with tools.
        Some(_) if origin == Some(AskOrigin::Check) => CHECK_PROTOCOL_VERSION,
        Some(_) => THREAD_PROTOCOL_VERSION,
        None => request_protocol(kind),
    };
    let request = AskRequest {
        protocol,
        question: question.to_string(),
        usage_log,
        kind,
        thread: thread.cloned(),
        files_session: None,
        thread_key: None,
        origin,
        // #12975: `ta ask` is the owner's terminal; it never sends the flag.
        owner_channel: None,
        // #12945: `ta ask` reports no surface.
        client_surface: None,
        // #14098: `ta ask` reads one reply line, so it asks for no step lines.
        progress: None,
        reply_feedback: Vec::new(),
        // #14330: `ta ask` sends no files.
        attachments: Vec::new(),
        // #14811: `ta ask` is typed; its `cli` origin needs no mark.
        spoken: None,
        input: None,
    };
    let mut line =
        serde_json::to_string(&request).map_err(|e| AskDaemonError::BadReply(e.to_string()))?;
    line.push('\n');
    Ok((line, protocol))
}

/// Spawn one daemon and wait for its readiness line.
///
/// Why: requirement 6 — a daemon that dies or hangs at start is reported
/// with the path of its log, never retried silently.
async fn start(launcher: &DaemonLauncher, id: &str, log: &Path) -> Result<Started, AskDaemonError> {
    let stderr = open_log(log)?;
    let mut child = Command::new(&launcher.program)
        .args(&launcher.args)
        .arg(DAEMON_VERB)
        .arg(id)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(stderr)
        .process_group(0)
        .spawn()
        .map_err(|source| AskDaemonError::Spawn {
            program: launcher.program.clone(),
            source,
        })?;
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.start_kill();
        return Err(start_failed(
            id,
            log,
            "its stdio pipes were not created".into(),
        ));
    };
    let mut line = String::new();
    let ready = tokio::time::timeout(
        launcher.budget,
        BufReader::new(stdout).take(256).read_line(&mut line),
    )
    .await;
    match ready {
        Err(_) => {
            let _ = child.start_kill();
            reap(child);
            Err(AskDaemonError::StartTimeout {
                id: id.to_string(),
                log: log.to_path_buf(),
                secs: launcher.budget.as_secs(),
            })
        }
        Ok(Ok(_)) if line.trim() == READY_LINE => {
            reap(child);
            Ok(Started::Ready(stdin))
        }
        Ok(Ok(_)) if line.trim() == BUSY_LINE => {
            reap(child);
            Ok(Started::Busy)
        }
        Ok(read) => {
            let status = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            let mut detail = match status {
                Ok(Ok(status)) => format!("exited with {status}"),
                _ => {
                    let _ = child.start_kill();
                    reap(child);
                    "closed its stdout without a readiness line".to_string()
                }
            };
            if let Err(e) = read {
                detail.push_str(&format!("; reading it failed: {e}"));
            }
            if let Some(last) = last_log_line(log) {
                detail.push_str(&format!("; last log line: {last}"));
            }
            Err(start_failed(id, log, detail))
        }
    }
}

fn start_failed(id: &str, log: &Path, detail: String) -> AskDaemonError {
    AskDaemonError::StartFailed {
        id: id.to_string(),
        log: log.to_path_buf(),
        detail,
    }
}

/// Wait for `child` in the background so it is never left a zombie.
fn reap(mut child: Child) {
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
}

/// Open the instance log (0600 when created) for appending.
///
/// Why: #12745 — the spawner truncated a log past 1 MiB, losing its lines and
/// cutting it under any daemon still writing it; the daemon's own rotation
/// (`log_rotation`) now bounds the file.
/// Test: `log_rotation::tests::the_spawner_appends_to_an_oversized_log`.
pub(super) fn open_log(log: &Path) -> Result<std::fs::File, AskDaemonError> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(log)
        .map_err(AskDaemonError::io("open the ask daemon log"))
}

/// The last non-empty line of `log`, for a start-failure message.
fn last_log_line(log: &Path) -> Option<String> {
    let body = std::fs::read_to_string(log).ok()?;
    body.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().to_string())
}
