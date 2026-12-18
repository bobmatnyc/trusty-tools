//! Tests for `SandboxedBashTool` (#13775).
//!
//! Why: a confinement test is only worth its name if the same write lands
//! without the sandbox, so every "outside" target here is writable by the user.
//! What: platform-neutral tests first, then the refusal test for platforms
//! with no backend, then `confined`: the same confinement cases for macOS and
//! Linux, with what only one of them has in its own submodule. Nothing skips: a
//! Linux kernel without Landlock fails every case in `confined`.
//! Test: each function is its own test case.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;
use tempfile::TempDir;

use super::SandboxedBashTool;
use crate::tools::bash::BashTool;
use crate::tools::traits::{ToolExecutor, ToolResult};

/// `<base>/work` is the work root and `<base>/outside` must stay empty.
struct Layout {
    _base: TempDir,
    work: PathBuf,
    outside: PathBuf,
}

impl Layout {
    fn new() -> Self {
        Self::in_base(tempfile::tempdir().expect("tempdir"), "work")
    }

    fn in_base(base: TempDir, work_name: &str) -> Self {
        let work = base.path().join(work_name);
        let outside = base.path().join("outside");
        std::fs::create_dir(&work).expect("work root");
        std::fs::create_dir(&outside).expect("outside dir");
        Self {
            _base: base,
            work,
            outside,
        }
    }

    fn tool(&self) -> SandboxedBashTool {
        SandboxedBashTool::new(&self.work, Duration::from_secs(60)).expect("sandboxed tool")
    }
}

async fn run(tool: &dyn ToolExecutor, command: &str) -> ToolResult {
    tool.execute(json!({ "command": command })).await
}

fn assert_exit_zero(result: &ToolResult) {
    assert!(
        !result.is_error() && result.content().contains("exit_code: 0"),
        "command must succeed: {}",
        result.content()
    );
}

/// Control: the plain tool keeps writing anywhere and keeps the inherited
/// `TMPDIR`.
#[tokio::test]
async fn plain_bash_tool_stays_unconfined() {
    let dirs = Layout::new();
    let tool = BashTool::new(Some(dirs.work.clone()), Duration::from_secs(60));
    let result = run(
        &tool,
        "echo x > ../outside/f && echo \"tmp=${TMPDIR-unset}\"",
    )
    .await;
    assert_exit_zero(&result);
    assert!(dirs.outside.join("f").exists());
    let inherited = std::env::var("TMPDIR").unwrap_or_else(|_| "unset".into());
    assert!(
        result.content().contains(&format!("tmp={inherited}\n")),
        "TMPDIR changed: {}",
        result.content()
    );
}

/// Each run owns a temp directory of its own, gone once the run's tool is.
#[tokio::test]
async fn temp_dir_exists_for_one_run_only() {
    let dirs = Layout::new();
    let (first, second) = (dirs.tool(), dirs.tool());
    let path = first.temp_dir().to_path_buf();
    assert!(path.is_dir());
    assert_ne!(path, second.temp_dir());

    // Fails on every platform: exit 3 where confined, refused elsewhere.
    run(&first, "exit 3").await;
    drop(first);
    assert!(!path.exists(), "{} outlived its run", path.display());
    assert!(second.temp_dir().is_dir(), "another run's dir was removed");
}

/// A work root that does not resolve leaves nothing to confine to.
#[test]
fn missing_work_root_is_refused() {
    let dirs = Layout::new();
    let missing = dirs.work.join("absent");
    assert!(SandboxedBashTool::new(&missing, Duration::from_secs(60)).is_err());
}

/// With no backend the command is refused and never starts.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
#[tokio::test]
async fn platform_without_a_backend_refuses_every_command() {
    let dirs = Layout::new();
    let result = run(&dirs.tool(), "echo x > ran").await;
    assert!(!dirs.work.join("ran").exists(), "the command ran");
    assert!(result.is_error(), "got: {}", result.content());
    assert!(
        result.content().contains("command refused"),
        "got: {}",
        result.content()
    );
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod confined {
    use std::net::TcpListener;
    use std::process::Command;
    use std::time::Instant;

    use super::*;

    impl Layout {
        fn assert_outside_untouched(&self, after: &ToolResult) {
            let names: Vec<_> = std::fs::read_dir(&self.outside)
                .expect("read outside")
                .map(|e| e.expect("entry").file_name())
                .collect();
            assert!(
                names.is_empty(),
                "wrote outside the work root: {names:?}\n{}",
                after.content()
            );
        }
    }

    /// The command ran and the system denied it a write.
    fn assert_denied(result: &ToolResult) {
        let content = result.content();
        assert!(
            !result.is_error()
                && ["Operation not permitted", "Permission denied"]
                    .iter()
                    .any(|text| content.contains(text)),
            "expected a denied write: {content}"
        );
    }

    fn assert_refused(dirs: &Layout, result: &ToolResult) {
        assert!(!dirs.work.join("ran").exists(), "the command ran");
        assert!(
            result.is_error() && result.content().contains("command refused"),
            "got: {}",
            result.content()
        );
    }

    /// Set in a test process that a test started to run itself again.
    const CHILD_ENV: &str = "TCODE_TEST_SANDBOX_CHILD";

    /// The arguments that make a test binary run only the test at `path`, a
    /// `module_path!()` with the function name added.
    fn only(path: &str) -> [&str; 2] {
        ["--exact", path.split_once("::").expect("crate prefix").1]
    }

    /// Runs `child` and requires that its one test ran and passed.
    fn assert_child_passes(child: &mut Command) {
        let output = child.env(CHILD_ENV, "1").output().expect("run the child");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "child test failed: {stdout}"
        );
    }

    /// Polls `done` for up to ten seconds.
    async fn eventually(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting: {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// The text the shell printed between `[` and `]`.
    fn bracketed(result: &ToolResult) -> PathBuf {
        let content = result.content();
        let (_, rest) = content.split_once('[').expect("opening bracket");
        PathBuf::from(rest.split_once(']').expect("closing bracket").0)
    }

    #[tokio::test]
    async fn writes_land_only_in_the_work_root_and_tmpdir() {
        let dirs = Layout::new();
        let tool = dirs.tool();
        let allowed = run(
            &tool,
            "mkdir d && echo a > d/in && echo t > \"$TMPDIR/t\" && cat d/in \"$TMPDIR/t\"",
        )
        .await;
        assert_exit_zero(&allowed);
        assert!(dirs.work.join("d/in").exists());

        let denied = run(&tool, "echo x > ../outside/f").await;
        dirs.assert_outside_untouched(&denied);
        assert_denied(&denied);
    }

    #[tokio::test]
    async fn git_commits_inside_the_work_root() {
        let dirs = Layout::new();
        let result = run(
            &dirs.tool(),
            "export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1; \
             git init -q repo && cd repo && echo a > f && git add f && \
             git -c user.name=t -c user.email=t@example.com -c maintenance.auto=false \
             commit -q -m first && git log --format=%s",
        )
        .await;
        assert_exit_zero(&result);
        assert!(result.content().contains("first"), "{}", result.content());
    }

    /// Overwrite, append, truncate, delete, move out and move in.
    #[tokio::test]
    async fn existing_outside_files_cannot_be_changed() {
        for command in [
            "echo x > ../target",
            "echo x >> ../target",
            ": > ../target",
            "rm -f ../target",
            "mv -f ../target stolen",
            "echo x > mine && mv -f mine ../target",
        ] {
            let dirs = Layout::new();
            let target = dirs.work.with_file_name("target");
            std::fs::write(&target, "original").expect("seed");
            let result = run(&dirs.tool(), command).await;
            let left = std::fs::read_to_string(&target).unwrap_or_default();
            assert_eq!(left, "original", "after {command}: {}", result.content());
            assert_denied(&result);
        }
    }

    /// Control: reads, the network and the usual device files stay open.
    #[tokio::test]
    async fn reads_network_and_device_files_stay_open() {
        let dirs = Layout::new();
        std::fs::write(dirs.outside.join("readable"), "seen-it").expect("seed");
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let result = run(
            &dirs.tool(),
            &format!(
                "cat ../outside/readable && echo n > /dev/null && echo o > /dev/stdout \
                 && echo e > /dev/stderr && echo f > /dev/fd/2 \
                 && head -c 4 /dev/urandom > /dev/null && bash -c 'exec 3<>/dev/tcp/127.0.0.1/{port}'"
            ),
        )
        .await;
        assert_exit_zero(&result);
        assert!(result.content().contains("seen-it"));
    }

    #[tokio::test]
    async fn links_and_dot_dot_do_not_widen_the_writable_area() {
        let dirs = Layout::new();
        let target = dirs.work.with_file_name("target");
        std::fs::write(&target, "original").expect("seed");
        let outside = dirs.outside.display();
        std::os::unix::fs::symlink(&dirs.outside, dirs.work.join("before")).expect("symlink");
        let result = run(
            &dirs.tool(),
            &format!(
                "echo x > before/a; ln -s '{outside}' during; echo x > during/b; \
                 mkdir d; echo x > \"$PWD/d/../../outside/c\"; echo x > d/../../outside/d; \
                 ln -s '{outside}/e' file; echo x > file; \
                 ln ../target hard && echo changed > hard; mv d ../outside/d"
            ),
        )
        .await;
        dirs.assert_outside_untouched(&result);
        assert_denied(&result);
        assert_eq!(
            std::fs::read_to_string(&target).expect("read target"),
            "original",
            "a hard link reached an outside file"
        );
    }

    /// Links put in place of both directories between two commands gain nothing.
    #[tokio::test]
    async fn replacing_a_directory_with_a_link_does_not_move_it() {
        let dirs = Layout::new();
        let tool = dirs.tool();
        for (path, aside) in [(&*dirs.work, "old-work"), (tool.temp_dir(), "old-temp")] {
            std::fs::rename(path, dirs.work.with_file_name(aside)).expect("move aside");
            std::os::unix::fs::symlink(&dirs.outside, path).expect("link in its place");
        }
        let result = run(&tool, "echo x > a; echo x > \"$TMPDIR/b\"").await;
        dirs.assert_outside_untouched(&result);
        assert_denied(&result);
    }

    #[tokio::test]
    async fn path_text_cannot_alter_the_profile() {
        for name in [
            "a b",
            "it's \"quoted\"",
            "\"))(allow file-write*)(allow file-write* (subpath \"",
            "x=1;(param \"TEMP_DIR\")\\",
            "line\nbreak",
        ] {
            let dirs = Layout::in_base(tempfile::tempdir().expect("tempdir"), name);
            let tool = dirs.tool();
            let allowed = run(&tool, "echo x > in && cat in").await;
            assert_exit_zero(&allowed);
            let denied = run(&tool, "echo x > ../outside/f").await;
            dirs.assert_outside_untouched(&denied);
        }
    }

    /// Nested shells and a process that outlives its shell stay confined.
    #[tokio::test]
    async fn descendants_are_confined() {
        let dirs = Layout::new();
        let result = run(
            &dirs.tool(),
            "sh -c 'sh -c \"echo x > ../outside/nested\"'; \
             nohup sh -c 'sleep 1; echo x > ../outside/late; echo x > late' >/dev/null 2>&1 &",
        )
        .await;
        eventually("the background write", || dirs.work.join("late").exists()).await;
        dirs.assert_outside_untouched(&result);
    }

    /// Control: the tool's timeout reaches every process in the sandbox.
    #[tokio::test]
    async fn timeout_kills_the_confined_process_group() {
        let dirs = Layout::new();
        let result = dirs
            .tool()
            .execute(json!({"command": "echo $$ > pgid; sleep 60 & wait", "timeout_secs": 2}))
            .await;
        assert!(
            result.content().contains("timed out"),
            "got: {}",
            result.content()
        );
        let raw = std::fs::read_to_string(dirs.work.join("pgid")).expect("pgid");
        let pgid: i32 = raw.trim().parse().expect("a pid");
        // SAFETY: signal 0 only probes whether the group exists.
        eventually("the group to die", || unsafe { libc::kill(-pgid, 0) } != 0).await;
    }

    #[tokio::test]
    async fn tmpdir_is_shared_by_the_run_and_removed_after_a_timeout() {
        let dirs = Layout::new();
        let tool = dirs.tool();
        let first = run(&tool, "echo kept > \"$TMPDIR/note\"; echo \"[$TMPDIR]\"").await;
        let seen = bracketed(&first);
        assert_eq!(seen, tool.temp_dir());
        let second = run(&tool, "cat \"$TMPDIR/note\"").await;
        assert!(second.content().contains("kept"), "{}", second.content());

        let slow = tool
            .execute(json!({"command": "sleep 60", "timeout_secs": 1}))
            .await;
        assert!(slow.is_error(), "got: {}", slow.content());
        drop(tool);
        assert!(!seen.exists(), "{} remains", seen.display());
    }

    #[cfg(target_os = "macos")]
    mod macos {
        use super::*;

        #[tokio::test]
        async fn tmp_and_private_tmp_spellings_are_the_same_area() {
            let base = tempfile::tempdir_in("/tmp").expect("tempdir in /tmp");
            let dirs = Layout::in_base(base, "work");
            let (work, outside) = (dirs.work.display(), dirs.outside.display());
            let tool = dirs.tool();
            let allowed = run(
                &tool,
                &format!("echo x > '{work}/a' && echo x > '/private{work}/b'"),
            )
            .await;
            assert_exit_zero(&allowed);
            let denied = run(
                &tool,
                &format!("echo x > '{outside}/a'; echo x > '/private{outside}/b'"),
            )
            .await;
            dirs.assert_outside_untouched(&denied);
        }

        /// When the sandbox cannot be applied, the command is refused.
        ///
        /// Why: macOS does not let a confined process apply a second profile,
        /// so running this test inside `sandbox-exec` is a real setup failure.
        /// What: re-runs itself inside a permissive sandbox; the child asserts
        /// the refusal.
        /// Test: this test.
        #[tokio::test]
        async fn setup_failure_refuses_the_command() {
            if std::env::var_os(CHILD_ENV).is_some() {
                let dirs = Layout::new();
                assert_refused(&dirs, &run(&dirs.tool(), "echo x > ran").await);
                return;
            }
            assert_child_passes(
                Command::new("/usr/bin/sandbox-exec")
                    .args(["-p", "(version 1)(allow default)"])
                    .arg(std::env::current_exe().expect("test binary"))
                    .args(only(concat!(
                        module_path!(),
                        "::setup_failure_refuses_the_command"
                    ))),
            );
        }
    }

    #[cfg(target_os = "linux")]
    mod linux {
        use std::os::unix::process::CommandExt;

        use super::*;

        /// The policy follows the directory it was made for, not its path.
        #[tokio::test]
        async fn a_new_directory_at_the_same_path_is_not_writable() {
            let dirs = Layout::new();
            let tool = dirs.tool();
            std::fs::rename(&dirs.work, dirs.work.with_file_name("old")).expect("move aside");
            std::fs::create_dir(&dirs.work).expect("new directory");
            let result = run(&tool, "echo x > f").await;
            assert!(!dirs.work.join("f").exists(), "{}", result.content());
            assert_denied(&result);
        }

        #[tokio::test]
        async fn no_sandbox_descriptor_reaches_the_shell() {
            let dirs = Layout::new();
            let tool = dirs.tool();
            let result = run(
                &tool,
                "for fd in /proc/$$/fd/*; do readlink \"$fd\"; done; true",
            )
            .await;
            assert_exit_zero(&result);
            let open = result.content();
            assert!(open.contains("/dev/null"), "stdin must be listed: {open}");
            let work = dirs.work.canonicalize().expect("work root");
            for secret in [&*work, tool.temp_dir(), "landlock".as_ref()] {
                let secret = secret.to_string_lossy();
                assert!(!open.contains(&*secret), "{secret} is open: {open}");
            }
        }

        /// Runs the calling test again in a child where `syscall` fails with
        /// `ENOSYS`, as on a kernel without it. The child requires a refusal
        /// that contains `reason`.
        async fn refused_without(syscall: libc::c_long, reason: &str, path: &str) {
            if std::env::var_os(CHILD_ENV).is_some() {
                let dirs = Layout::new();
                let result = run(&dirs.tool(), "echo x > ran").await;
                assert_refused(&dirs, &result);
                assert!(result.content().contains(reason), "{}", result.content());
                return;
            }
            let op = |code: u32, jf: u8, k: u32| libc::sock_filter {
                code: code as u16,
                jt: 0,
                jf,
                k,
            };
            // Load the syscall number; if it is not `syscall`, skip the error.
            let mut filter = [
                op(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0),
                op(
                    libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K,
                    1,
                    syscall as u32,
                ),
                op(
                    libc::BPF_RET | libc::BPF_K,
                    0,
                    libc::SECCOMP_RET_ERRNO | libc::ENOSYS as u32,
                ),
                op(libc::BPF_RET | libc::BPF_K, 0, libc::SECCOMP_RET_ALLOW),
            ];
            let mut child = Command::new(std::env::current_exe().expect("test binary"));
            child.args(only(path));
            // SAFETY: the closure makes two `prctl` calls on memory it owns.
            unsafe {
                child.pre_exec(move || {
                    let program = libc::sock_fprog {
                        len: filter.len() as libc::c_ushort,
                        filter: filter.as_mut_ptr(),
                    };
                    let (zero, one): (libc::c_ulong, libc::c_ulong) = (0, 1);
                    let mode = libc::c_ulong::from(libc::SECCOMP_MODE_FILTER);
                    if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, one, zero, zero, zero) != 0
                        || libc::prctl(libc::PR_SET_SECCOMP, mode, &raw const program) != 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            assert_child_passes(&mut child);
        }

        #[tokio::test]
        async fn a_kernel_without_landlock_refuses_the_command() {
            refused_without(
                libc::SYS_landlock_create_ruleset,
                "Landlock",
                concat!(
                    module_path!(),
                    "::a_kernel_without_landlock_refuses_the_command"
                ),
            )
            .await;
        }

        /// The last step fails after the fork, so only the child can see it.
        #[tokio::test]
        async fn a_failure_after_the_fork_refuses_the_command() {
            refused_without(
                libc::SYS_landlock_restrict_self,
                "Function not implemented",
                concat!(
                    module_path!(),
                    "::a_failure_after_the_fork_refuses_the_command"
                ),
            )
            .await;
        }
    }
}
