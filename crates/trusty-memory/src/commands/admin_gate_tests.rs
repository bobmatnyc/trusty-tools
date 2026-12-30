//! Tests for the admin binary's agent check (mm-T0q, refs #14699).

use std::collections::HashMap;

use trusty_secrets::ancestry::{ProcessError, ProcessTable, StartTime};

use super::{AdminRefusal, CLAUDE_CHILD_MARKERS, TM_SESSION_MARKER, check_admin_caller};

const ADMIN: u32 = 300;
const SHELL: u32 = 200;
const CLAUDE: u32 = 100;

/// A table of `pid -> (parent, is_agent)`; a pid missing from it is
/// unreadable.
struct Table(HashMap<u32, (u32, bool)>);

impl Table {
    /// admin -> shell -> `parent_of_shell`, with `CLAUDE` judged an agent.
    fn chain(parent_of_shell: u32) -> Self {
        let mut rows = HashMap::new();
        rows.insert(ADMIN, (SHELL, false));
        rows.insert(SHELL, (parent_of_shell, false));
        rows.insert(CLAUDE, (1, true));
        Self(rows)
    }

    fn get(&self, pid: u32) -> Result<(u32, bool), ProcessError> {
        self.0
            .get(&pid)
            .copied()
            .ok_or(ProcessError::Unreadable { pid })
    }
}

impl ProcessTable for Table {
    fn parent(&self, pid: u32) -> Result<u32, ProcessError> {
        Ok(self.get(pid)?.0)
    }
    fn start_time(&self, pid: u32) -> Result<StartTime, ProcessError> {
        Err(ProcessError::StartTimeUnreadable { pid })
    }
    fn is_agent(&self, pid: u32) -> Result<bool, ProcessError> {
        Ok(self.get(pid)?.1)
    }
}

/// A table that implements only the required reads, so `is_agent` takes the
/// trait default (refuses every pid).
struct NoJudge;

impl ProcessTable for NoJudge {
    fn parent(&self, _pid: u32) -> Result<u32, ProcessError> {
        Ok(1)
    }
    fn start_time(&self, pid: u32) -> Result<StartTime, ProcessError> {
        Err(ProcessError::StartTimeUnreadable { pid })
    }
}

fn no_env(_: &str) -> bool {
    false
}

/// Why: a worker's Bash runs under its `claude`; the walk must see it.
/// Catches: a check that skips the ancestry or reads only the direct parent.
/// Test: itself.
#[test]
fn agent_ancestor_is_refused() {
    let table = Table::chain(CLAUDE);
    assert_eq!(
        check_admin_caller(&table, ADMIN, no_env),
        Err(AdminRefusal::AgentAncestor)
    );
}

/// Why: Fail-Open Check — an ancestry read error must refuse, never allow.
/// Catches: `has_agent_ancestor(..).unwrap_or(false)` or an `Err` arm that
/// falls through to the env checks (a sandbox that hides the parent from
/// `proc_pidinfo` would then pass).
/// Test: itself.
#[test]
fn unreadable_ancestry_is_refused() {
    // The shell's parent (pid 77) is not in the table: unreadable.
    let table = Table::chain(77);
    let refusal = check_admin_caller(&table, ADMIN, no_env).expect_err("refused");
    assert!(
        matches!(refusal, AdminRefusal::AncestryUnreadable(ref why) if why.contains("77")),
        "{refusal:?}"
    );
}

/// Why: a table that cannot judge "is this an agent" must not vouch that
/// nothing is.
/// Catches: a replacement table (or a target where `OsProcessTable` reads
/// nothing) silently allowing every caller.
/// Test: itself.
#[test]
fn a_table_that_cannot_judge_is_refused() {
    let refusal = check_admin_caller(&NoJudge, ADMIN, no_env).expect_err("refused");
    assert!(matches!(refusal, AdminRefusal::AncestryUnreadable(_)));
}

/// Why: a detached agent escapes the walk but may still carry its markers;
/// each one must refuse on its own, whatever its value.
/// Catches: a marker dropped from the list, or a check on the value ("1")
/// rather than on presence.
/// Test: itself.
#[test]
fn each_env_marker_is_refused() {
    let table = Table::chain(1);
    let markers = CLAUDE_CHILD_MARKERS
        .iter()
        .copied()
        .chain([TM_SESSION_MARKER]);
    for marker in markers {
        let env = |name: &str| name == marker;
        assert_eq!(
            check_admin_caller(&table, ADMIN, env),
            Err(AdminRefusal::EnvMarker(marker)),
            "{marker}"
        );
    }
}

/// Why: mm-T0r — the gate must check every marker trusty-mpm scrubs, so a
/// marker Claude Code adds there cannot be missed here.
/// What: reads `INHERITED_SESSION_MARKERS` out of trusty-mpm's source,
/// resolving its `TRANSCRIPT_SUPPRESSING_MARKER` entry, and compares the set
/// with [`CLAUDE_CHILD_MARKERS`]. A missing source file fails the test: it runs
/// in the workspace, never from a packaged crate.
/// Catches: the pinned copy drifting from the source list in either direction.
/// Test: itself.
#[test]
fn markers_match_trusty_mpm_scrub_list() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../trusty-mpm/src/core/claude_env_scrub.rs"
    );
    let source = std::fs::read_to_string(path).expect("trusty-mpm's scrub list");
    let quoted = |text: &str| -> Option<String> {
        let start = text.find('"')? + 1;
        let end = start + text[start..].find('"')?;
        Some(text[start..end].to_string())
    };
    let suppressing = source
        .lines()
        .find(|l| l.starts_with("pub const TRANSCRIPT_SUPPRESSING_MARKER"))
        .and_then(quoted)
        .expect("TRANSCRIPT_SUPPRESSING_MARKER");
    let block = source
        .split("pub const INHERITED_SESSION_MARKERS: &[&str] = &[")
        .nth(1)
        .and_then(|rest| rest.split("];").next())
        .expect("INHERITED_SESSION_MARKERS");
    let mut upstream: Vec<String> = block
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("//") && !l.is_empty())
        .map(|l| {
            if l.starts_with("TRANSCRIPT_SUPPRESSING_MARKER") {
                suppressing.clone()
            } else {
                quoted(l).unwrap_or_else(|| panic!("unparsed entry: {l}"))
            }
        })
        .collect();
    let mut pinned: Vec<String> = CLAUDE_CHILD_MARKERS.iter().map(|m| m.to_string()).collect();
    upstream.sort();
    pinned.sort();
    assert_eq!(pinned, upstream);
}

/// Why: the check must still let an operator in a plain terminal run.
/// Catches: a gate that refuses everyone, which would pass every refusal
/// test above.
/// Test: itself.
#[test]
fn a_clean_operator_is_allowed() {
    let table = Table::chain(1);
    assert_eq!(check_admin_caller(&table, ADMIN, no_env), Ok(()));
}
