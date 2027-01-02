//! `ta status`: the running ask daemons and the build each reports (#13064).
//!
//! Why: AC3 — no verb listed the running instances with their build, so the
//! running build could not be proven without a restart log. `ta list` names
//! instance homes and its stdout is pinned; it reads no socket.
//! What: [`run_status`] dials each instance's socket with
//! [`crate::ask::daemon::query_status`] and prints one line per running
//! daemon. Kept apart from `cli` so that file stays under the size cap.
//! Test: `status_lists_running_daemons_with_their_build`,
//! `status_without_a_running_daemon_fails_with_a_message`
//! (`tests/ask_daemon.rs`), `crate::ask::daemon::tests::status_tests`.

use anyhow::{Context, Result};

use crate::ask::daemon::{DaemonStatus, data_dir, instance_socket_in, query_status, resolve_home};
use crate::assistants::AssistantInstanceId;

/// `ta status`'s usage text.
pub(crate) const STATUS_USAGE: &str = concat!(
    "Usage: ",
    env!("TA_BIN_NAME"),
    " status [--all] [<instance>]\n\n\
Print each running assistant daemon and the build it reports, one line each:\n  \
<instance> pid <pid> v<version> <commit>[-dirty] <commit date>\n\
A daemon built before this verb prints `build unknown (older than #13064)`.\n\
Instances whose daemon is not running are left out. Exits 1 when no daemon\n\
in scope is running, or when a socket could not be read.\n\n\
Options:\n  \
--all       Also print `<instance> -` for each instance not running\n  \
-h, --help  Print this help\n",
);

/// The arguments of `ta status`.
#[derive(Debug, PartialEq, Eq)]
struct StatusArgs {
    all: bool,
    instance: Option<String>,
}

/// Parse `[--all] [<instance>]`, in any order.
/// Test: `cli_status::tests::status_args_take_all_and_one_instance`.
fn parse_args(rest: &[String]) -> Result<StatusArgs> {
    let mut args = StatusArgs {
        all: false,
        instance: None,
    };
    for word in rest {
        match word.as_str() {
            "--all" => args.all = true,
            flag if flag.starts_with('-') => anyhow::bail!("unknown option `{flag}`"),
            id if args.instance.is_none() => args.instance = Some(id.to_string()),
            extra => anyhow::bail!("unexpected argument `{extra}`; give at most one instance"),
        }
    }
    Ok(args)
}

/// One output line for instance `id`; `None` for a stopped daemon unless `all`.
/// Test: `cli_status::tests::lines_name_the_build_or_say_it_is_older`.
fn status_line(id: &str, status: Option<&DaemonStatus>, all: bool) -> Option<String> {
    match status {
        Some(DaemonStatus::Current(s)) => Some(format!(
            "{id} pid {} v{} {} {}",
            s.pid,
            s.version,
            s.commit_mark(),
            s.commit_date
        )),
        Some(DaemonStatus::Older { pid }) => {
            Some(format!("{id} pid {pid} build unknown (older than #13064)"))
        }
        None if all => Some(format!("{id} -")),
        None => None,
    }
}

/// `ta status [--all] [<instance>]`.
///
/// Why: AC3 of #13064 — list the running instances with their build.
/// What: the instances are the one named (an unknown id is refused) or every
/// [`crate::assistants::list_instances`] home. Each socket under the data
/// directory is dialled once, read-only: no daemon is started and no ask is
/// sent. A socket that cannot be read is named on stderr. Fails, exit 1,
/// when no daemon in scope runs or any socket was unreadable.
/// Test: `status_lists_running_daemons_with_their_build`,
/// `status_without_a_running_daemon_fails_with_a_message` (`tests/ask_daemon.rs`).
pub(crate) async fn run_status(rest: &[String]) -> Result<()> {
    let args = parse_args(rest)?;
    let ids: Vec<AssistantInstanceId> = match &args.instance {
        Some(raw) => vec![resolve_home(None, raw)?.id().clone()],
        None => {
            let root = crate::assistants::assistants_root()?;
            crate::assistants::list_instances(&root).with_context(|| {
                format!("cannot read the assistants directory {}", root.display())
            })?
        }
    };
    let dir = data_dir()?;
    let (mut running, mut unreadable) = (0usize, 0usize);
    for id in &ids {
        let socket = instance_socket_in(&dir, id);
        match query_status(&socket).await {
            Ok(status) => {
                running += usize::from(status.is_some());
                if let Some(line) = status_line(id.as_str(), status.as_ref(), args.all) {
                    println!("{line}");
                }
            }
            Err(e) => {
                unreadable += 1;
                eprintln!("{id}: cannot read the status at {}: {e}", socket.display());
            }
        }
    }
    anyhow::ensure!(
        unreadable == 0,
        "{unreadable} daemon status(es) could not be read"
    );
    if running == 0 {
        match &args.instance {
            Some(id) => anyhow::bail!(
                "no ask daemon is running for `{id}`; nothing serves {}",
                instance_socket_in(&dir, &ids[0]).display()
            ),
            None => anyhow::bail!(
                "no ask daemon is running for any of {} instance(s); sockets live in {}",
                ids.len(),
                dir.display()
            ),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ask::daemon::StatusReply;

    fn words(args: &[&str]) -> Vec<String> {
        args.iter().map(|w| (*w).to_string()).collect()
    }

    #[test]
    fn status_args_take_all_and_one_instance() {
        let parsed = parse_args(&words(&["izzie", "--all"])).unwrap();
        assert_eq!(
            parsed,
            StatusArgs {
                all: true,
                instance: Some("izzie".into())
            }
        );
        assert!(parse_args(&words(&["a", "b"])).is_err());
        assert!(parse_args(&words(&["--running"])).is_err());
    }

    #[test]
    fn lines_name_the_build_or_say_it_is_older() {
        let current = DaemonStatus::Current(StatusReply {
            instance: "izzie".into(),
            version: "1.2.3".into(),
            commit: "abc1234".into(),
            commit_full: "abc1234".repeat(5) + "abcde",
            commit_date: "2026-12-22T06:00:00-05:00".into(),
            dirty: true,
            pid: 77,
            features: Vec::new(),
        });
        assert_eq!(
            status_line("izzie", Some(&current), false).as_deref(),
            Some("izzie pid 77 v1.2.3 abc1234-dirty 2026-12-22T06:00:00-05:00")
        );
        let older = DaemonStatus::Older { pid: 9 };
        assert_eq!(
            status_line("old", Some(&older), false).as_deref(),
            Some("old pid 9 build unknown (older than #13064)")
        );
        assert_eq!(status_line("idle", None, false), None);
        assert_eq!(status_line("idle", None, true).as_deref(), Some("idle -"));
    }
}
