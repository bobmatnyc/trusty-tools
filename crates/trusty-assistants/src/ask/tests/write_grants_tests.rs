//! `own_tasks` and `own_calendar` are opt-in per instance (#12921).
//!
//! Why: both tools write with no approval and no origin check, so an
//! instance gets one only when its own `config.toml` grants it, and a grant
//! that cannot be read grants nothing. No MCP server runs and no account is
//! bound here; the registry is built over an empty tool set.
//! Test: this module IS the test surface.

use trusty_code::mcp::McpToolSet;

use super::{instance, owner_turn, tool_names, unbound};
use crate::ask::agenda_tool::AGENDA_TOOL_NAME;
use crate::ask::availability_tool::AVAILABILITY_TOOL_NAME;
use crate::ask::calendar::CALENDAR_TOOL_NAME;
use crate::ask::conflicts::CONFLICTS_TOOL_NAME;
use crate::ask::mail::SEND_EMAIL_TOOL_NAME;
use crate::ask::tasks::TASKS_TOOL_NAME;
use crate::ask::tools::build_registry_bound;
use crate::ask::workspace_edit::WORKSPACE_EDIT_TOOLS;
use crate::ask::write_grants::{GrantError, WriteGrants};
use crate::assistants::AssistantHome;

/// The seeded `config.toml` of `home` with `tail` appended.
fn grant(home: &AssistantHome, tail: &str) {
    let path = home.config_path();
    let seeded = std::fs::read_to_string(&path).expect("seeded config.toml");
    std::fs::write(&path, format!("{seeded}\n{tail}\n")).expect("write config.toml");
}

/// The names the production registry builder registers for an owner turn
/// in `home`.
fn registered(home: &AssistantHome) -> Vec<String> {
    tool_names(
        &build_registry_bound(
            home,
            &McpToolSet::default(),
            unbound(),
            // #12975: a grant is the owner's; a turn with no origin reads only.
            owner_turn(),
            "ta-ask:test",
        )
        .registry,
    )
}

/// Whether `names` holds `tool`.
fn has(names: &[String], tool: &str) -> bool {
    names.iter().any(|name| name == tool)
}

/// Default deny: the seeded `config.toml` (every instance today), an empty
/// `[grants]` table and a home with no `config.toml` register neither tool.
/// The conflict read stays registered.
#[tokio::test]
async fn an_instance_with_no_grant_gets_no_own_write_tool() {
    for tail in [None, Some("[grants]"), Some("REMOVE")] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        match tail {
            Some("REMOVE") => std::fs::remove_file(home.config_path()).expect("remove"),
            Some(tail) => grant(&home, tail),
            None => {}
        }
        assert_eq!(WriteGrants::read(&home), Ok(WriteGrants::default()));
        let names = registered(&home);
        assert!(!has(&names, TASKS_TOOL_NAME), "{tail:?}: {names:?}");
        assert!(!has(&names, CALENDAR_TOOL_NAME), "{tail:?}: {names:?}");
        assert!(has(&names, CONFLICTS_TOOL_NAME), "{tail:?}: {names:?}");
        // #13773: availability reads need no calendar write grant.
        assert!(has(&names, AVAILABILITY_TOOL_NAME), "{tail:?}: {names:?}");
        // #13783: the agenda read needs no grant either.
        assert!(has(&names, AGENDA_TOOL_NAME), "{tail:?}: {names:?}");
    }
}

/// Each grant registers its own tool and only that one.
#[tokio::test]
async fn a_grant_for_one_tool_registers_only_that_tool() {
    let cases = [
        ("own_tasks = \"free\"", true, false),
        ("own_calendar = \"free\"", false, true),
        ("own_tasks = \"free\"\nown_calendar = \"free\"", true, true),
    ];
    for (rows, tasks, calendar) in cases {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        grant(&home, &format!("[grants]\n{rows}"));
        let grants = WriteGrants::read(&home).expect("a valid grant");
        assert_eq!(grants.allows(TASKS_TOOL_NAME), tasks, "{rows}");
        assert_eq!(grants.allows(CALENDAR_TOOL_NAME), calendar, "{rows}");
        let names = registered(&home);
        assert_eq!(has(&names, TASKS_TOOL_NAME), tasks, "{rows}: {names:?}");
        assert_eq!(
            has(&names, CALENDAR_TOOL_NAME),
            calendar,
            "{rows}: {names:?}"
        );
    }
}

/// Fail closed: a grant that is malformed, of the wrong type, names an
/// unknown tool or class, or sits in a file that cannot be read is an error,
/// and the registry then holds neither tool, even beside a valid row.
#[tokio::test]
async fn a_bad_grant_registers_neither_tool_and_is_reported() {
    let unknown_class = GrantError::UnknownClass {
        tool: TASKS_TOOL_NAME.into(),
        class: "approve".into(),
    };
    let cases: [(&str, GrantError); 8] = [
        (
            "[grants\nown_tasks = \"free\"",
            GrantError::Malformed(String::new()),
        ),
        ("grants = \"free\"", GrantError::NotATable),
        (
            "[grants]\nown_tasks = \"free\"\nown_calendar = true",
            GrantError::WrongType(CALENDAR_TOOL_NAME.into()),
        ),
        (
            "[grants]\nown_calendar = \"free\"\nsend_mail = \"approve\"",
            GrantError::UnknownTool("send_mail".into()),
        ),
        ("[grants]\nown_tasks = \"approve\"", unknown_class),
        // #12453: `send_email` takes `approve` only; a valid row beside a bad one grants nothing.
        (
            "[grants]\nsend_email = \"free\"",
            GrantError::UnknownClass {
                tool: "send_email".into(),
                class: "free".into(),
            },
        ),
        (
            "[grants]\nsend_email = \"approve\"\nown_tasks = \"approve\"",
            GrantError::UnknownClass {
                tool: TASKS_TOOL_NAME.into(),
                class: "approve".into(),
            },
        ),
        ("UNREADABLE", GrantError::Unreadable(String::new())),
    ];
    for (tail, expected) in cases {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        if tail == "UNREADABLE" {
            // A directory where the file belongs: present, but not readable.
            std::fs::remove_file(home.config_path()).expect("remove");
            std::fs::create_dir(home.config_path()).expect("dir in its place");
        } else {
            grant(&home, tail);
        }
        let err = WriteGrants::read(&home).expect_err(tail);
        match (&err, &expected) {
            (GrantError::Malformed(_), GrantError::Malformed(_))
            | (GrantError::Unreadable(_), GrantError::Unreadable(_)) => {}
            _ => assert_eq!(err, expected, "{tail}"),
        }
        assert_eq!(
            WriteGrants::for_home(&home),
            WriteGrants::default(),
            "{tail}"
        );
        let names = registered(&home);
        assert!(!has(&names, TASKS_TOOL_NAME), "{tail}: {names:?}");
        assert!(!has(&names, CALENDAR_TOOL_NAME), "{tail}: {names:?}");
        assert!(!has(&names, SEND_EMAIL_TOOL_NAME), "{tail}: {names:?}");
    }
}

/// #12453: `send_email` is registered only with `send_email = "approve"`, and
/// that row grants it alone. Without a row, with an empty `[grants]` table
/// and with a home that has no `config.toml`, it is absent (default off).
#[tokio::test]
async fn send_email_is_registered_only_with_its_approve_row() {
    for tail in [None, Some("[grants]"), Some("REMOVE")] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        match tail {
            Some("REMOVE") => std::fs::remove_file(home.config_path()).expect("remove"),
            Some(tail) => grant(&home, tail),
            None => {}
        }
        let names = registered(&home);
        assert!(!has(&names, SEND_EMAIL_TOOL_NAME), "{tail:?}: {names:?}");
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    grant(&home, "[grants]\nsend_email = \"approve\"");
    assert!(
        WriteGrants::read(&home)
            .expect("valid")
            .allows(SEND_EMAIL_TOOL_NAME)
    );
    let names = registered(&home);
    assert!(has(&names, SEND_EMAIL_TOOL_NAME), "{names:?}");
    assert!(!has(&names, TASKS_TOOL_NAME), "{names:?}");
    assert!(!has(&names, CALENDAR_TOOL_NAME), "{names:?}");
}

/// A grant reaches only the two own-write tools: `workspace_edit` stays out
/// with both granted.
#[tokio::test]
async fn workspace_edit_stays_unregistered_with_every_grant() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    grant(
        &home,
        "[grants]\nown_tasks = \"free\"\nown_calendar = \"free\"",
    );
    let names = registered(&home);
    assert!(has(&names, TASKS_TOOL_NAME), "{names:?}");
    assert!(has(&names, CALENDAR_TOOL_NAME), "{names:?}");
    for tool in WORKSPACE_EDIT_TOOLS {
        assert!(!has(&names, tool), "{tool} is registered: {names:?}");
    }
}

/// #13773: registering the free-slot read leaves the write-tool set as it
/// was, ungranted and fully granted, and the tool itself is a read.
#[tokio::test]
async fn the_availability_read_leaves_the_write_tool_set_unchanged() {
    read_leaves_the_write_tool_set_unchanged(AVAILABILITY_TOOL_NAME);
}

/// #13783: the same for the agenda read: the acting tools are exactly the
/// ones registered without it, ungranted and fully granted.
#[tokio::test]
async fn the_agenda_read_leaves_the_write_tool_set_unchanged() {
    read_leaves_the_write_tool_set_unchanged(AGENDA_TOOL_NAME);
}

/// `read` is registered, is a read, and the acting set is the fixed one.
fn read_leaves_the_write_tool_set_unchanged(read: &str) {
    use crate::ask::about_me::{is_acting_class, is_read_class};
    use crate::ask::invite::COPY_TOOL_NAME;
    use crate::ask::memory_write::{MEMORY_FORGET_TOOL_NAME, MEMORY_REMEMBER_TOOL_NAME};
    use crate::ask::{PROPOSE_HANDOFF_TOOL_NAME, SAVE_MARKDOWN_TOOL_NAME};
    let ungranted = [
        COPY_TOOL_NAME,
        MEMORY_FORGET_TOOL_NAME,
        MEMORY_REMEMBER_TOOL_NAME,
        PROPOSE_HANDOFF_TOOL_NAME,
        SAVE_MARKDOWN_TOOL_NAME,
    ];
    let granted = [CALENDAR_TOOL_NAME, TASKS_TOOL_NAME, SEND_EMAIL_TOOL_NAME];
    for grants in [None, Some(&granted)] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        if grants.is_some() {
            grant(
                &home,
                "[grants]\nown_tasks = \"free\"\nown_calendar = \"free\"\nsend_email = \"approve\"",
            );
        }
        let names = registered(&home);
        assert!(has(&names, read), "{read}: {names:?}");
        let mut acting: Vec<&str> = names
            .iter()
            .map(String::as_str)
            .filter(|n| is_acting_class(n))
            .collect();
        acting.sort();
        let mut want: Vec<&str> = ungranted
            .iter()
            .chain(grants.into_iter().flatten())
            .copied()
            .collect();
        want.sort();
        assert_eq!(acting, want);
    }
    assert!(is_read_class(read), "{read}");
    assert!(!is_acting_class(read), "{read}");
}
