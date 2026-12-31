//! Tests for process ancestry (#9070).

use super::*;
use crate::ancestry_fakes::FakeProcs;

fn tree() -> FakeProcs {
    FakeProcs::sample_tree()
}

const CHILD: u32 = 20;
const CHILD_START: StartTime = StartTime(200);

#[test]
fn descendant_check_accepts_child_and_grandchild() {
    let procs = tree();
    assert_eq!(
        is_self_or_descendant(&procs, 20, CHILD, CHILD_START),
        Ok(true)
    );
    assert_eq!(
        is_self_or_descendant(&procs, 30, CHILD, CHILD_START),
        Ok(true)
    );
}

#[test]
fn descendant_check_refuses_sibling_parent_and_unrelated() {
    let procs = tree();
    for pid in [21, 10, 50, 1] {
        assert_eq!(
            is_self_or_descendant(&procs, pid, CHILD, CHILD_START),
            Ok(false),
            "pid {pid}"
        );
    }
}

#[test]
fn descendant_check_fails_closed_on_unreadable_table() {
    let procs = tree();
    procs.set_unreadable();
    assert_eq!(
        is_self_or_descendant(&procs, 30, CHILD, CHILD_START),
        Err(ProcessError::Unreadable { pid: 30 })
    );
    // A pid missing from the table is unreadable too, never "not related".
    let procs = tree();
    assert_eq!(
        is_self_or_descendant(&procs, 99, CHILD, CHILD_START),
        Err(ProcessError::Unreadable { pid: 99 })
    );
}

#[test]
fn descendant_check_refuses_a_parent_loop() {
    let procs = FakeProcs::default();
    procs.add(60, 61, 1).add(61, 60, 1);
    assert_eq!(
        is_self_or_descendant(&procs, 60, CHILD, CHILD_START),
        Err(ProcessError::ChainTooDeep)
    );
}

#[test]
fn linux_stat_parser_reads_parent_and_start_time() {
    // `comm` holds a space and a `)`, so the split must start after the last `)`.
    let mut line = String::from("4242 (we ird) name) S 77");
    for field in 5..=21 {
        line.push_str(&format!(" {field}"));
    }
    line.push_str(" 987654 rest");
    assert_eq!(stat_parent(4242, &line), Ok(77));
    assert_eq!(stat_start_time(4242, &line), Ok(StartTime(987654)));

    let short = "4242 (sh) S 77 1 1";
    assert_eq!(stat_parent(4242, short), Ok(77));
    assert_eq!(
        stat_start_time(4242, short),
        Err(ProcessError::StartTimeUnreadable { pid: 4242 })
    );
    assert_eq!(
        stat_parent(4242, "garbage"),
        Err(ProcessError::Unreadable { pid: 4242 })
    );
    // #9070: `comm` runs from the first `(` to the last `)`.
    assert_eq!(stat_comm(4242, &line), Ok("we ird) name"));
    assert_eq!(
        stat_comm(4242, "garbage"),
        Err(ProcessError::Unreadable { pid: 4242 })
    );
}

/// Why: #9070 AC 3 — Claude Code two hops above the registrar (through a
/// shell) still marks it; a tree with no agent does not.
/// Test: itself.
#[test]
fn agent_ancestor_is_found_above_a_shell() {
    let procs = tree();
    procs.set_agent(10);
    for pid in [10, 20, 30, 21] {
        assert_eq!(has_agent_ancestor(&procs, pid), Ok(true), "pid {pid}");
    }
    assert_eq!(has_agent_ancestor(&procs, 50), Ok(false));
    assert_eq!(has_agent_ancestor(&tree(), 30), Ok(false));
}

/// Why: #9070 — an ancestor that cannot be read is never skipped, and a
/// parent loop is not an answer.
/// Test: itself.
#[test]
fn agent_ancestor_check_fails_closed_on_unreadable_table() {
    let procs = tree();
    procs.set_unreadable();
    assert_eq!(
        has_agent_ancestor(&procs, 30),
        Err(ProcessError::Unreadable { pid: 30 })
    );
    assert_eq!(
        has_agent_ancestor(&tree(), 99),
        Err(ProcessError::Unreadable { pid: 99 })
    );
    let looped = FakeProcs::default();
    looped.add(60, 61, 1).add(61, 60, 1);
    assert_eq!(
        has_agent_ancestor(&looped, 60),
        Err(ProcessError::ChainTooDeep)
    );
}

/// A table that implements only the two required reads (#9070 slice 3).
struct ParentsOnly;

impl ProcessTable for ParentsOnly {
    fn parent(&self, _pid: u32) -> Result<u32, ProcessError> {
        Ok(1)
    }

    fn start_time(&self, _pid: u32) -> Result<StartTime, ProcessError> {
        Ok(StartTime::from_raw(1))
    }
}

/// Why: #9070 slice 3 — `is_agent`'s default body must never vouch that a
/// process is not an agent; a table that does not judge refuses.
/// Test: itself.
#[test]
fn agent_check_fails_closed_on_a_table_without_is_agent() {
    assert_eq!(
        has_agent_ancestor(&ParentsOnly, 42),
        Err(ProcessError::Unreadable { pid: 42 })
    );
}

/// Why: the native binary is `~/.local/share/claude/versions/<v>`; a
/// `.claude` dot-directory in a build path is not Claude Code.
/// Test: itself.
#[test]
fn agent_label_matches_name_and_versioned_path() {
    for label in [
        "claude",
        "Claude",
        "/Users/u/.local/share/claude/versions/2.1.295",
        "/opt/claude-code/bin/x",
    ] {
        assert!(names_agent(label), "{label}");
    }
    for label in [
        "2.1.295",
        "zsh",
        "/repo/.claude/worktrees/a/target/debug/tm",
        "notclaude",
    ] {
        assert!(!names_agent(label), "{label}");
    }
}

fn args(list: &[&str]) -> Result<Vec<String>, ProcessError> {
    Ok(list.iter().map(|a| (*a).to_owned()).collect())
}

/// Why: #9621, ruling Q2 — npm Claude Code is a `node` whose argv names the
/// `claude-code` package (or the `claude` bin link); a plain `node` is not an
/// agent, and a non-`node` process never has its argv read.
/// Red when the argv arm is removed (claude-code node answers `false`), or
/// when every `node` is judged an agent (plain node answers `true`).
/// Test: itself.
#[test]
fn agent_verdict_reads_argv_of_node_only() {
    let npm = "/usr/local/lib/node_modules/@anthropic-ai/claude-code/cli.js";
    assert_eq!(agent_verdict(&["node"], || args(&["node", npm])), Ok(true));
    assert_eq!(
        agent_verdict(&["node", "/opt/homebrew/bin/node"], || args(&[
            "node",
            "/opt/homebrew/bin/claude",
            "--resume"
        ])),
        Ok(true)
    );
    assert_eq!(
        agent_verdict(&["nodejs"], || args(&["nodejs", npm])),
        Ok(true)
    );
    assert_eq!(
        agent_verdict(&["node", "/usr/bin/node"], || args(&[
            "node",
            "/srv/app/server.js"
        ])),
        Ok(false),
        "plain node"
    );
    let never = || -> Result<Vec<String>, ProcessError> { panic!("argv read for non-node") };
    assert_eq!(agent_verdict(&["zsh", "/bin/zsh"], never), Ok(false));
    assert_eq!(agent_verdict(&["claude"], never), Ok(true));
    assert!(names_node("/usr/local/bin/node") && !names_node("nodemon"));
}

/// Why: #9621 fix round — only argv[0] and the script operand are judged,
/// and only a `claude-code` segment or a basename exactly `claude` matches,
/// so a plain `node` whose arguments merely mention Claude is not an agent.
/// Red against a338dca398's matcher (every argument through `names_agent`):
/// `CLAUDE.md` and `claude-mpm` were judged agents. The unlisted-option rows
/// (Architect ruling 16:41Z) were red against 005b97f240, where an unlisted
/// option's separate value (`.env`) was taken as the script.
/// Test: itself.
#[test]
fn agent_verdict_judges_only_argv0_and_the_script_operand() {
    let judge = |list: &[&str]| agent_verdict(&["node"], || args(list));
    for plain in [
        &["node", "lint.js", "CLAUDE.md"][..],
        &["node", "/x/claude-mpm/scripts/a.js"],
        &["node", "build.js", "--name", "claude"],
        &["node", "-e", "require('/x/claude-code/cli.js')"],
        &["node", "app.js", "/x/@anthropic-ai/claude-code/cli.js"],
        &["node", "--no-warnings", "server.js", "--port", "3000"],
    ] {
        assert_eq!(judge(plain), Ok(false), "{plain:?}");
    }
    for agent in [
        &[
            "node",
            "/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js",
        ][..],
        &["node", "/usr/local/bin/claude"],
        &["claude"],
        &["claude", "--resume"],
        &[
            "node",
            "--max-old-space-size=4096",
            "/x/@anthropic-ai/claude-code/cli.js",
        ],
        &["node", "-r", "dotenv/config", "/usr/local/bin/claude"],
        &["node", "--", "/usr/local/bin/claude"],
        // #9621 Architect ruling 16:41Z: an unlisted option's separate value
        // must not hide the script that follows it.
        &["node", "--env-file", ".env", "/usr/local/bin/claude"],
        &[
            "node",
            "--inspect-port",
            "9229",
            "/x/@anthropic-ai/claude-code/cli.js",
        ],
        &[
            "node",
            "--some-future-flag",
            "value",
            "/x/claude-code/cli.js",
        ],
        &[
            "node",
            "--input-type",
            "module",
            "--env-file-if-exists",
            ".e",
            "/usr/local/bin/claude",
        ],
    ] {
        assert_eq!(judge(agent), Ok(true), "{agent:?}");
    }
}

/// Why: #9621 — a `node` whose argv cannot be read may be Claude Code, so
/// the verdict is the read error and the caller refuses (fail-closed).
/// Red when an unreadable argv answers `Ok(false)`.
/// Test: itself.
#[test]
fn agent_verdict_fails_closed_on_unreadable_node_argv() {
    let unreadable = ProcessError::Unreadable { pid: 77 };
    assert_eq!(
        agent_verdict(&["node"], || Err(unreadable)),
        Err(unreadable)
    );
}

/// Test: itself.
#[test]
fn cmdline_parser_splits_on_nul() {
    assert_eq!(
        parse_cmdline(b"node\0/x/claude-code/cli.js\0"),
        Some(vec!["node".to_owned(), "/x/claude-code/cli.js".to_owned()])
    );
    assert_eq!(parse_cmdline(b""), None, "a zombie has no argv");
}

/// Test: itself.
#[test]
fn procargs2_parser_reads_argc_arguments() {
    let mut buf = 2i32.to_ne_bytes().to_vec();
    buf.extend_from_slice(b"/usr/local/bin/node\0\0\0\0node\0/x/claude-code/cli.js\0HOME=/u\0");
    assert_eq!(
        parse_procargs2(&buf),
        Some(vec!["node".to_owned(), "/x/claude-code/cli.js".to_owned()])
    );
    let mut short = 3i32.to_ne_bytes().to_vec();
    short.extend_from_slice(b"/usr/local/bin/node\0node\0");
    assert_eq!(parse_procargs2(&short), None, "fewer than argc arguments");
    assert_eq!(parse_procargs2(b"\x01\0"), None, "no argc");
}

/// Why: #10459 P1 — the Architect check binds the caller to its NEAREST
/// Claude Code process, so a session nested under the Architect's `claude`
/// is judged as itself; an unreadable link is an error, never "none".
/// Test: itself.
#[test]
fn nearest_agent_stops_at_the_first_claude() {
    let procs = tree();
    procs.set_agent(10);
    assert_eq!(nearest_agent(&procs, 30), Ok(Some(10)));
    procs.set_agent(20);
    assert_eq!(nearest_agent(&procs, 30), Ok(Some(20)), "nested claude");
    assert_eq!(nearest_agent(&procs, 21), Ok(Some(10)));
    assert_eq!(nearest_agent(&procs, 50), Ok(None));
    procs.set_unreadable();
    assert_eq!(
        nearest_agent(&procs, 30),
        Err(ProcessError::Unreadable { pid: 30 })
    );
}

/// Test: itself.
#[test]
fn boot_time_parser_reads_the_btime_line() {
    let stat = "cpu  1 2 3\nbtime 1790000000\nprocesses 9\n";
    assert_eq!(launch::boot_time(stat), Some(1_790_000_000));
    assert_eq!(launch::boot_time("cpu 1\n"), None);
    assert_eq!(launch::boot_time("btime x\n"), None);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod os_table {
    use super::super::*;

    fn now_secs() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs()
    }

    /// Why: #10459 P1 — tm's launch record holds `sysinfo` whole Unix
    /// seconds and the launch directory; the host table must answer in the
    /// same units, or every Architect check fails (closed).
    /// Test: itself.
    #[test]
    fn os_table_reads_its_own_unix_start_and_cwd() {
        let before = now_secs();
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let started = OsProcessTable.start_unix_secs(child.id());
        let after = now_secs();
        let _ = child.kill();
        let _ = child.wait();
        let started = started.expect("child start");
        assert!(
            started + 1 >= before && started <= after,
            "{before} <= {started} <= {after}"
        );
        let me = std::process::id();
        let cwd = OsProcessTable.cwd(me).expect("own cwd");
        let expected = std::env::current_dir().expect("current_dir");
        assert_eq!(
            std::fs::canonicalize(cwd).ok(),
            std::fs::canonicalize(expected).ok()
        );
        let gone = u32::MAX - 1;
        assert!(OsProcessTable.start_unix_secs(gone).is_err());
        assert!(OsProcessTable.cwd(gone).is_err());
    }

    /// Why: #14699 — an ancestry walk orders each parent's start before its
    /// child's and names hops to tm in microseconds since the epoch, so the
    /// host table must answer in that unit on every target.
    /// What: a child spawned now starts inside the test's own clock window,
    /// after this process, and its microseconds agree with its seconds; a
    /// gone pid refuses.
    /// Test: itself.
    #[test]
    fn os_table_reads_its_own_unix_start_micros() {
        let micros = |t: std::time::SystemTime| {
            let since = t.duration_since(std::time::UNIX_EPOCH).expect("clock");
            u64::try_from(since.as_micros()).expect("fits")
        };
        // Linux reads whole clock ticks (10 ms at the usual 100 Hz).
        let slack = 1_000_000;
        let before = micros(std::time::SystemTime::now());
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let started = OsProcessTable.start_unix_micros(child.id());
        let secs = OsProcessTable.start_unix_secs(child.id());
        let after = micros(std::time::SystemTime::now());
        let _ = child.kill();
        let _ = child.wait();
        let started = started.expect("child start");
        assert!(
            started + slack >= before && started <= after + slack,
            "{before} <= {started} <= {after}"
        );
        assert_eq!(started / 1_000_000, secs.expect("child secs"));
        let me = OsProcessTable.start_unix_micros(std::process::id());
        assert!(me.expect("own start") <= started, "parent starts first");
        assert!(OsProcessTable.start_unix_micros(u32::MAX - 1).is_err());
    }

    /// Why: #10459 PR1 — a ticket binds the redeemer's argv, so the host
    /// table must read a live process's argv exactly and refuse a gone pid.
    /// What: this process's own argv, so no child can exit mid-read.
    /// Test: itself.
    #[test]
    fn os_table_reads_its_own_argv() {
        let argv = OsProcessTable.argv(std::process::id()).expect("own argv");
        let expected: Vec<String> = std::env::args().collect();
        assert_eq!(argv, expected);
        assert!(OsProcessTable.argv(u32::MAX - 1).is_err());
    }

    #[test]
    fn os_table_reads_this_process() {
        let me = std::process::id();
        assert_eq!(
            OsProcessTable.parent(me),
            Ok(std::os::unix::process::parent_id())
        );
        let first = OsProcessTable.start_time(me).expect("own start time");
        assert_eq!(OsProcessTable.start_time(me), Ok(first));
        // #9066: the executable read names this test binary.
        let exe = OsProcessTable.executable(me).expect("own executable");
        let current = std::env::current_exe().expect("current_exe");
        assert_eq!(exe.file_name(), current.file_name());
        // #11464 M-B: the short name and uid, also of root's pid 1, the
        // read the gate check makes of a root `sshd`.
        let own = OsProcessTable.comm(me).expect("own comm");
        let file = current.file_name().and_then(|n| n.to_str()).unwrap();
        assert!(
            file.starts_with(&own.name) && !own.name.is_empty(),
            "{own:?}"
        );
        // SAFETY: `getuid` has no preconditions and cannot fail.
        assert_eq!(own.uid, unsafe { libc::getuid() });
        // See #11644: pid 1's owner is root on a host, `nobody` in a
        // container; the read is checked against `ps`, not a fixed 0.
        let ps = std::process::Command::new("ps")
            .args(["-o", "uid=", "-p", "1"])
            .output()
            .expect("run ps");
        let init_uid: u32 = String::from_utf8_lossy(&ps.stdout)
            .trim()
            .parse()
            .expect("ps prints pid 1's uid");
        assert_eq!(OsProcessTable.comm(1).map(|c| c.uid), Ok(init_uid));
    }

    #[test]
    fn os_table_sees_a_spawned_child_as_a_descendant() {
        let me = std::process::id();
        let my_start = OsProcessTable.start_time(me).expect("own start time");
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let child_pid = child.id();
        let child_start = OsProcessTable.start_time(child_pid);
        // #9070: `sleep` is never judged a Claude Code process.
        let sleep_is_agent = OsProcessTable.is_agent(child_pid);
        let down = is_self_or_descendant(&OsProcessTable, child_pid, me, my_start);
        let up =
            child_start.map(|start| is_self_or_descendant(&OsProcessTable, me, child_pid, start));
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(down, Ok(true));
        assert_eq!(up, Ok(Ok(false)));
        assert_eq!(sleep_is_agent, Ok(false));
    }

    #[test]
    fn os_table_refuses_a_pid_that_does_not_exist() {
        // Above every platform's pid_max, and above i32::MAX for macOS.
        let pid = u32::MAX - 1;
        assert_eq!(
            OsProcessTable.parent(pid),
            Err(ProcessError::Unreadable { pid })
        );
        assert_eq!(
            OsProcessTable.start_time(pid),
            Err(ProcessError::Unreadable { pid })
        );
        assert_eq!(
            OsProcessTable.is_agent(pid),
            Err(ProcessError::Unreadable { pid })
        );
    }

    /// Why: #9621 — the argv reader (`/proc/<pid>/cmdline` or
    /// `KERN_PROCARGS2`) returns this process's own arguments.
    /// Test: itself.
    #[test]
    fn os_argv_reads_this_process() {
        let me = std::process::id();
        let expected: Vec<String> = std::env::args().collect();
        assert_eq!(super::super::os::argv(me), Ok(expected));
    }

    /// Spawn `/bin/sh` through a link named `node`, so its Linux `comm` is
    /// `node`, with argv `node <dir>/<script>`: the script operand, a shell
    /// file whose `sleep; :` keeps the shell alive. Returns once the child's
    /// `/proc/<pid>/cmdline` shows that argv, and panics if it does not
    /// within 10 s.
    #[cfg(target_os = "linux")]
    fn spawn_node(dir: &std::path::Path, script: &str) -> std::process::Child {
        use std::os::unix::process::CommandExt;
        let link = dir.join("node");
        if !link.exists() {
            std::os::unix::fs::symlink("/bin/sh", &link).expect("link sh as node");
        }
        let path = dir.join(script);
        std::fs::create_dir_all(path.parent().expect("script dir")).expect("mkdir");
        std::fs::write(&path, "sleep 30; :\n").expect("write script");
        let mut child = std::process::Command::new(&link)
            .arg0("node")
            .arg(&path)
            .spawn()
            .expect("spawn node-named sh");
        // #9621: `spawn` returns mid-execve, when `comm` is already `node` but
        // the cmdline is still empty, so wait for the exec'd argv first.
        let pid = child.id();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            match super::super::os::argv(pid) {
                Ok(argv) if argv.first().map(String::as_str) == Some("node") => return child,
                last if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("child {pid} argv not readable within 10 s; last read {last:?}");
                }
                _ => std::thread::sleep(std::time::Duration::from_millis(5)),
            }
        }
    }

    /// Why: #9621, ruling Q2, on the host table — a process named `node`
    /// whose argv carries a `claude-code` segment is an agent; one whose
    /// argv does not is not. Linux only: there `comm` is the exec'd link's
    /// name; macOS is covered by `procargs2_parser_reads_argc_arguments` and
    /// `os_argv_reads_this_process`.
    /// Red when `is_agent` ignores argv (the claude-code node answers
    /// `false`).
    /// Test: itself.
    #[cfg(target_os = "linux")]
    #[test]
    fn os_table_judges_a_node_process_on_its_argv() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut npm = spawn_node(dir.path(), "x/@anthropic-ai/claude-code/cli.js");
        let mut plain = spawn_node(dir.path(), "srv/app/server.js");
        let npm_verdict = OsProcessTable.is_agent(npm.id());
        let plain_verdict = OsProcessTable.is_agent(plain.id());
        for child in [&mut npm, &mut plain] {
            let _ = child.kill();
            let _ = child.wait();
        }
        assert_eq!(npm_verdict, Ok(true), "claude-code node");
        assert_eq!(plain_verdict, Ok(false), "plain node");
    }
}

/// Why: #9070 fix round — on macOS the real table must read the root-owned
/// `login` (and pid 1) across uids, so a grant from a Terminal or iTerm2
/// shell walks its whole parent chain. A live probe of the host, run by hand
/// on a Mac with `--include-ignored --nocapture`; it reads no Keychain, no
/// store and no HOME.
/// What: picks a uid-0 `login` from `ps` (skipped when there is none), reads
/// `parent` and `is_agent` for it and for pid 1, then walks from this
/// process to pid 1 printing every hop, and asserts every read is `Ok`.
/// Test: itself.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "live macOS probe of the host process table; run by hand on a Mac"]
fn macos_live_ancestor_walk_probe() {
    let table = OsProcessTable;
    let listing = std::process::Command::new("ps")
        .args(["-axo", "pid=,uid=,comm="])
        .output()
        .expect("run ps");
    let text = String::from_utf8_lossy(&listing.stdout);
    let login = text.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let pid: u32 = fields.next()?.parse().ok()?;
        let uid: u32 = fields.next()?.parse().ok()?;
        let comm = fields.collect::<Vec<_>>().join(" ");
        (uid == 0 && comm.ends_with("login")).then_some(pid)
    });
    match login {
        Some(pid) => {
            let parent = table.parent(pid);
            println!(
                "login pid {pid}: parent {parent:?}, is_agent {:?}",
                table.is_agent(pid)
            );
            assert!(parent.is_ok(), "root login parent unreadable: {parent:?}");
        }
        None => println!("no root-owned login process; login probe skipped"),
    }
    let init_parent = table.parent(1);
    println!(
        "pid 1: parent {init_parent:?}, is_agent {:?}",
        table.is_agent(1)
    );
    assert_eq!(init_parent, Ok(0), "pid 1's parent is the walk's root");

    let me = std::process::id();
    let mut pid = me;
    for _ in 0..MAX_CHAIN_DEPTH {
        let parent = table.parent(pid);
        println!(
            "hop pid {pid}: parent {parent:?}, is_agent {:?}",
            table.is_agent(pid)
        );
        match parent {
            Ok(next) if next != pid && pid > 1 => pid = next,
            Ok(_) => break,
            Err(e) => panic!("walk stopped at pid {pid}: {e:?}"),
        }
    }
    let verdict = has_agent_ancestor(&table, me);
    println!("has_agent_ancestor({me}) = {verdict:?}");
    assert!(verdict.is_ok(), "the walk failed: {verdict:?}");
}

/// Why: #11464 critic M — the gate's sshd check needs the real uid, the
/// first `Uid:` field; a missing or unparsable line refuses.
/// Test: itself.
#[test]
fn linux_status_parser_reads_the_real_uid() {
    let text = "Name:\tsshd-session\nUid:\t0\t501\t501\t501\nGid:\t0\n";
    assert_eq!(status_uid(7, text), Ok(0));
    assert_eq!(status_uid(7, "Uid:\t501\t0\t0\t0\n"), Ok(501));
    for bad in ["Name:\tx\n", "Uid:\n", "Uid:\tx\t0\n"] {
        assert_eq!(
            status_uid(7, bad),
            Err(ProcessError::Unreadable { pid: 7 }),
            "{bad}"
        );
    }
}
