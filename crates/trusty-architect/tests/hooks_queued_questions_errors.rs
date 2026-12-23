//! #13612: the error arms of the real `LiveSources::queued_in_questions`.
//!
//! The golden case `interactive-tmux-raises` covers the dedupe filter only
//! through a fake. Here the real source answers `pending_dedupe::decide_json`:
//! on a tmux failure or an unreadable queue file the interactive item must
//! still be listed (fail open, as the script at Architect `46b4c60a96`).
//!
//! The live source runs tmux from `LIVE_TMUX` with no socket, so tmux finds its
//! server through `$TMUX`. Each test points `$TMUX` at a socket in its own temp
//! dir: a listener that never answers (the tmux-failure arm), or a scratch
//! server on a private `-S` socket (the queue arms). No test reaches the
//! fleet's tmux server. Item ids are `D1`, the session `q-errors-test`.

use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use trusty_architect::FakeClock;
use trusty_architect::hooks::live_sources::{LiveDeps, LiveSources, Target};
use trusty_architect::hooks::pending_dedupe::decide_json;
use trusty_architect::hooks::pending_output::Sources;
use trusty_architect::questions::LIVE_TMUX;

const SESSION: &str = "q-errors-test";
const NOW: f64 = 1_790_000_000.5;
const ITEMS: &str = r#"[{"id": "D1", "kind": "interactive", "at": 3.0, "text": "t"}]"#;
const LISTED: &str = "OWNER ANSWERS PENDING (relay now, r-183): INTERACTIVE: D1 t -> \
                      run scripts/start-architect-questions.sh D1; never a dialog in tm-architect";
const WARN: &str = "hooks: live: questions queue: OSError: ";

/// Every test takes this first and holds it to its end: it changes `$TMUX`
/// and spawns tmux only while it holds it.
static ENV: Mutex<()> = Mutex::new(());

/// The [`ENV`] guard; a test takes it before any other step.
fn lock_env() -> MutexGuard<'static, ()> {
    ENV.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Why: the live source's tmux child inherits the process environment, not
/// the injected `env`, so `$TMUX` is the only way to choose its server.
/// What: sets `$TMUX` to `socket`; `_held` proves the caller holds [`ENV`].
/// Test: `tmux_failure_still_lists_the_interactive_item`.
fn point_tmux_at(_held: &MutexGuard<'static, ()>, socket: &Path) {
    // SAFETY: every test in this binary holds `ENV` across this write and
    // every child it spawns, so no other thread reads the environment now.
    unsafe { std::env::set_var("TMUX", format!("{},1,0", socket.display())) };
}

/// A synthetic checkout: `inbox/` exists, the queue file is the test's to write.
struct Checkout {
    dir: tempfile::TempDir,
}

impl Checkout {
    /// A fresh temp checkout with an empty `inbox/`.
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temp checkout");
        std::fs::create_dir_all(dir.path().join("inbox")).expect("inbox");
        Self { dir }
    }

    /// The checkout root.
    fn root(&self) -> &Path {
        self.dir.path()
    }

    /// The default queue path the live source reads.
    fn queue(&self) -> PathBuf {
        self.root().join("inbox").join("interactive-queue.txt")
    }
}

/// The injected environment: only `ARCH_Q_SESSION`, set to [`SESSION`].
fn session_env(k: &str) -> Option<String> {
    (k == "ARCH_Q_SESSION").then(|| SESSION.to_owned())
}

/// Why: the arms under test live in the real source, so the filter must call it.
/// What: builds `LiveSources` over `checkout` (shadow target, session
/// [`SESSION`]), runs `decide_json` on [`ITEMS`] with its
/// `queued_in_questions` as the filter, and returns the result with the
/// source's warning lines.
/// Test: `tmux_failure_still_lists_the_interactive_item`,
/// `unreadable_queue_file_still_lists_the_interactive_item`,
/// `queued_item_drops_only_while_the_session_runs`.
fn decide_live(checkout: &Checkout) -> (Option<String>, Vec<String>) {
    let root = checkout.root();
    let src = LiveSources::new(LiveDeps {
        checkout: root,
        cwd: root,
        env: &session_env,
        clock: Arc::new(FakeClock::new(NOW)),
        pane_session: &|_| None,
        target: Target::Shadow(root.join("local/shadow/hooks")),
        owner: "Ann".to_owned(),
    });
    let state = root.join("state.json");
    let queued = || src.queued_in_questions();
    let line = decide_json(ITEMS, &state, "s1", NOW, "", "", &queued).expect("decide");
    (line, src.take_warnings())
}

/// The tmux the live source resolves, if this host has one.
fn live_tmux() -> Option<&'static str> {
    LIVE_TMUX.iter().copied().find(|p| Path::new(p).is_file())
}

/// A tmux server on a private socket with [`SESSION`] running; dropping it
/// kills the server.
struct Scratch {
    dir: tempfile::TempDir,
    tmux: &'static str,
}

impl Scratch {
    /// Why: the queue is read only while `has-session` answers true, so the
    /// queue arms need a real server the live source can reach.
    /// What: starts the `LIVE_TMUX` binary on `<tmp>/scratch.sock` with
    /// [`SESSION`] running `sleep 600`; panics on a host with no such tmux.
    /// Test: `unreadable_queue_file_still_lists_the_interactive_item`,
    /// `queued_item_drops_only_while_the_session_runs`.
    fn start() -> Self {
        let tmux = live_tmux().expect("the queue arms need a tmux in LIVE_TMUX");
        let dir = tempfile::tempdir_in("/tmp").expect("socket dir");
        let s = Self { dir, tmux };
        let out = s.run(&["new-session", "-d", "-s", SESSION, "sleep 600"]);
        assert!(out.status.success(), "scratch server: {out:?}");
        s
    }

    /// The private socket path.
    fn socket(&self) -> PathBuf {
        self.dir.path().join("scratch.sock")
    }

    /// `tmux -f /dev/null -S <socket> <args>`, never through `$TMUX`.
    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(self.tmux);
        cmd.args(["-f", "/dev/null", "-S"])
            .arg(self.socket())
            .args(args)
            .env_remove("TMUX")
            .stdin(Stdio::null());
        cmd
    }

    /// Runs [`Scratch::command`]; panics when tmux cannot start.
    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("run scratch tmux")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = self.command(&["kill-server"]).output();
    }
}

/// Why: a tmux failure must not hide an interactive item (#13612 AC1).
/// What: `$TMUX` names a socket that accepts and never answers, so
/// `has-session` times out; on a host with no tmux in `LIVE_TMUX`,
/// `TmuxCli::live` fails instead. Either error lists the item and leaves one
/// `OSError` warning line.
/// Test: this test.
#[test]
fn tmux_failure_still_lists_the_interactive_item() {
    let env = lock_env();
    let sock_dir = tempfile::tempdir_in("/tmp").expect("socket dir");
    let socket = sock_dir.path().join("silent.sock");
    let _listener = UnixListener::bind(&socket).expect("silent listener");
    point_tmux_at(&env, &socket);
    let checkout = Checkout::new();
    std::fs::write(checkout.queue(), "D1\n").expect("queue");

    let (line, warnings) = decide_live(&checkout);

    assert_eq!(line.as_deref(), Some(LISTED));
    let detail = if live_tmux().is_some() {
        "tmux has-session: timed out after 10s".to_owned()
    } else {
        format!("no tmux binary at any of {}", LIVE_TMUX.join(", "))
    };
    assert_eq!(warnings, [format!("{WARN}{detail}")]);
}

/// Why: a queue the session is reading but this hook cannot read must not
/// hide an interactive item (#13612 AC2).
/// What: with the session up, the queue path is a directory (`read_queue`'s
/// `except OSError`: an empty queue, no warning) and then a file that is not
/// UTF-8 (`QuestionsError::Read`: one `OSError` warning). Both list the item.
/// Test: this test.
#[test]
#[ignore = "live: starts a scratch tmux server on a private socket; run with --include-ignored"]
fn unreadable_queue_file_still_lists_the_interactive_item() {
    let env = lock_env();
    let scratch = Scratch::start();
    point_tmux_at(&env, &scratch.socket());

    let dir_queue = Checkout::new();
    std::fs::create_dir_all(dir_queue.queue()).expect("queue as a directory");
    assert_eq!(decide_live(&dir_queue), (Some(LISTED.to_owned()), vec![]));

    let bad_utf8 = Checkout::new();
    std::fs::write(bad_utf8.queue(), b"D1\n\xff\xfe\n").expect("queue");
    let (line, warnings) = decide_live(&bad_utf8);
    assert_eq!(line.as_deref(), Some(LISTED));
    let path = bad_utf8.queue();
    assert_eq!(warnings, [format!("{WARN}{}: not UTF-8", path.display())]);
}

/// Why: the listing assertions above prove nothing unless this source can
/// drop the item; the session-down arm must list it.
/// What: with the session up and `D1` in a readable queue the item is dropped
/// (no line); with the session name absent from the server (`has-session`
/// exit 1) the queue is not read and the item is listed. No warnings.
/// Test: this test.
#[test]
#[ignore = "live: starts a scratch tmux server on a private socket; run with --include-ignored"]
fn queued_item_drops_only_while_the_session_runs() {
    let env = lock_env();
    let scratch = Scratch::start();
    point_tmux_at(&env, &scratch.socket());
    let checkout = Checkout::new();
    std::fs::write(checkout.queue(), "D1\n").expect("queue");

    assert_eq!(decide_live(&checkout), (None, vec![]));

    // A second session keeps the server up once `SESSION` is gone.
    let out = scratch.run(&["new-session", "-d", "-s", "q-other", "sleep 600"]);
    assert!(out.status.success(), "new-session: {out:?}");
    // #8443: the `=` literal the exact-target gate reads; it is `={SESSION}`.
    let out = scratch.run(&["kill-session", "-t", "=q-errors-test"]);
    assert!(out.status.success(), "kill-session: {out:?}");
    let fresh = Checkout::new();
    std::fs::write(fresh.queue(), "D1\n").expect("queue");
    assert_eq!(decide_live(&fresh), (Some(LISTED.to_owned()), vec![]));
}
