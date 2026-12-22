//! The shared instruction-following rules in the system prompt (#12453 M66).
//!
//! Why: every assistant, new or already edited, must get the same rules from
//! the package, with its own file untouched and no tool gained. The rules
//! must also name nobody, since they ship in a public package.
//! What: the prompt the model receives on every origin, thread kind and home
//! state; the tool set; the rule text; a scan for private data shapes. The
//! asset is read from disk here, so a prompt equal to it proves the build
//! compiled in the current file.
//! Test: this module IS the test surface.

use std::path::Path;
use std::sync::Arc;

use regex::Regex;
use trusty_code::mcp::McpToolSet;

use super::event_turn_tools_tests::{GRANTED_EXTRA, READS, UNGRANTED, grant_all, sorted};
use super::{Scripted, empty_servers, instance, text, tool_names, unbound};
use crate::ask::about_me::AboutTurn;
use crate::ask::memory_write::{MEMORY_LIST_TOOL_NAME, MEMORY_WRITE_TOOLS};
use crate::ask::tools::{DIGEST_CUT, build_registry_bound};
use crate::ask::{AskEngine, AskKind, AskOrigin, Origin, ThreadRef, turn_prompt};
use crate::assistants::{AssistantHome, AssistantInstanceId, AssistantRole};

/// The heading the local instructions stand under.
const LOCAL_HEADING: &str = "## Local assistant instructions";

/// The file's first line; the number is the version of the rules.
const VERSION_LINE: &str = r"\A## Shared instruction following \(version [1-9][0-9]*\)\n";

/// A local limit stricter than the shared rules.
const LOCAL_LIMIT: &str = "Local rule: ask before sending.";

/// Every origin a request may name, and none.
const ORIGINS: [Option<AskOrigin>; 9] = [
    None,
    Some(AskOrigin::Cli),
    Some(AskOrigin::Mcp),
    Some(AskOrigin::Plan),
    Some(AskOrigin::Event),
    Some(AskOrigin::Chat),
    Some(AskOrigin::ChatOwner),
    Some(AskOrigin::HandoffFinished),
    Some(AskOrigin::Unknown),
];

/// Shapes of private data: a name, the pattern and a synthetic match.
const PRIVATE_SHAPES: [(&str, &str, &str); 6] = [
    (
        "email",
        r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+\.[A-Za-z]{2,}",
        "write to someone@example.com first",
    ),
    (
        "macOS home path",
        r"/Users/[A-Za-z0-9._-]+",
        "saved in /Users/example/notes",
    ),
    (
        "Linux home path",
        r"/home/[A-Za-z0-9._-]+",
        "saved in /home/example/notes",
    ),
    (
        "numeric account id",
        r"\b[0-9]{10,}\b",
        "account 000000000000 is bound",
    ),
    (
        "workspace member or channel id",
        r"\b[CDGTUW][A-Z0-9]*[0-9][A-Z0-9]*\b",
        "post to C00DEMO",
    ),
    (
        "calendar id",
        r"\b(c_[a-z0-9]{8,}|[a-z0-9]*[0-9][a-z0-9]{19,})\b",
        "calendar c_00000000example",
    ),
];

/// The shared rules as the package holds them.
pub(super) fn shared_rules() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/instruction-following.md");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// `text` with every run of whitespace as one space, so a line wrap is no difference.
fn unwrapped(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The names of the [`PRIVATE_SHAPES`] found in `text`.
fn private_shapes_in(text: &str) -> Vec<&'static str> {
    PRIVATE_SHAPES
        .iter()
        .filter(|(_, pattern, _)| Regex::new(pattern).expect("pattern").is_match(text))
        .map(|(name, _, _)| *name)
        .collect()
}

/// A home as `ensure` seeds it, with nothing edited.
fn fresh_home(tmp: &tempfile::TempDir) -> AssistantHome {
    let id = AssistantInstanceId::new("sample").expect("valid id");
    let home = AssistantHome::under(tmp.path().join("trusty-agents"), id);
    home.ensure().expect("ensure");
    home
}

/// The system prompt and sorted tool names the model receives for one
/// `kind` ask of `home` from `origin`, in a `thread` thread or plain.
async fn received(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    origin: Option<AskOrigin>,
    thread: Option<Origin>,
    kind: AskKind,
) -> (String, Vec<String>) {
    let llm = Arc::new(Scripted::new(vec![text("Nothing to do.")]));
    AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(tmp))
        .with_thread(thread.map(|origin| ThreadRef {
            origin,
            key: "layers-0001".into(),
        }))
        .with_origin(origin)
        .with_kind(kind)
        .ask("Hello.")
        .await
        .expect("the ask answers");
    let requests = llm.requests();
    let system = requests[0].messages[0].content.clone().unwrap_or_default();
    let offered: Vec<&str> = requests[0]
        .tools
        .iter()
        .flatten()
        .map(|t| t.function.name.as_str())
        .collect();
    (system, sorted(&offered))
}

/// Fresh and edited home, every origin, plain and thread turns: the model
/// receives the rules once and first, then the local instructions under their
/// own heading, and the ask leaves both local files byte-identical.
#[tokio::test]
async fn every_turn_gets_the_rules_once_before_the_local_instructions() {
    let rules = shared_rules();
    for edited in [false, true] {
        for origin in ORIGINS {
            for thread in [None, Some(Origin::Owner), Some(Origin::Event)] {
                let case = format!("edited={edited} {origin:?} {thread:?}");
                let tmp = tempfile::tempdir().expect("tempdir");
                let home = fresh_home(&tmp);
                if edited {
                    std::fs::write(home.instructions_path(), format!("{LOCAL_LIMIT}\n"))
                        .expect("edit instructions");
                }
                let files = [home.instructions_path(), home.config_path()];
                let before = files.each_ref().map(|p| std::fs::read(p).expect("read"));
                let local = home.read_instructions().expect("instructions");

                let (system, _) = received(&tmp, &home, origin, thread, AskKind::Ask).await;

                let start = format!(
                    "{rules}\n{LOCAL_HEADING}\n\n{}\n\n---\nPrimary OKG",
                    local.trim_end()
                );
                assert!(system.starts_with(&start), "{case}: {system}");
                for once in [rules.as_str(), LOCAL_HEADING, local.trim_end()] {
                    assert_eq!(system.matches(once).count(), 1, "{case} {once}: {system}");
                }
                let after = files.each_ref().map(|p| std::fs::read(p).expect("read"));
                assert_eq!(before, after, "{case}: a local file changed");
            }
        }
    }
}

/// A stricter local limit is kept and stands after the shared text, on a full
/// and on a read-only turn.
#[test]
fn a_stricter_local_limit_stays_after_the_shared_rules() {
    let rules = shared_rules();
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = fresh_home(&tmp);
    for origin in [Some(AskOrigin::Cli), Some(AskOrigin::Event)] {
        let prompt = turn_prompt(&home, LOCAL_LIMIT, origin, &[]);
        let shared = prompt.find(&rules).expect("shared rules");
        let local = prompt.find(LOCAL_LIMIT).expect("local limit");
        assert!(shared + rules.len() <= local, "{origin:?}: {prompt}");
    }
}

/// The rules add and remove no tool: with them in the prompt, the model is
/// offered exactly the registry built with no prompt at all, which is the
/// pinned set, on a full, an event and a digest turn with every grant on.
#[tokio::test]
async fn the_rules_change_no_tool_set() {
    let rules = shared_rules();
    let full: Vec<&str> = [UNGRANTED, GRANTED_EXTRA, MEMORY_WRITE_TOOLS].concat();
    let digest: Vec<&str> = full
        .iter()
        .copied()
        .filter(|name| !DIGEST_CUT.contains(name))
        .filter(|name| *name == MEMORY_LIST_TOOL_NAME || !MEMORY_WRITE_TOOLS.contains(name))
        .collect();
    for (origin, kind, expected) in [
        (AskOrigin::Cli, AskKind::Ask, full),
        (AskOrigin::Event, AskKind::Ask, READS.to_vec()),
        (AskOrigin::Cli, AskKind::Digest, digest),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        grant_all(&home);
        let turn = AboutTurn {
            origin: Some(origin),
            kind,
            ..AboutTurn::default()
        };
        let without = build_registry_bound(
            &home,
            &McpToolSet::default(),
            unbound(),
            turn,
            "ta-ask:test",
        )
        .registry;
        let (system, offered) = received(&tmp, &home, Some(origin), None, kind).await;
        assert!(system.starts_with(&rules), "{origin:?} {kind}: {system}");
        assert_eq!(offered, tool_names(&without), "{origin:?} {kind}");
        assert_eq!(offered, sorted(&expected), "{origin:?} {kind}");
    }
}

/// The file opens with its version and holds the hard-constraint rule, the
/// stricter-limit rule, the no-grant statement and (#14017) the slot rule.
#[test]
fn the_rules_hold_the_version_and_the_required_statements() {
    let rules = shared_rules();
    let version = Regex::new(VERSION_LINE).expect("pattern");
    assert!(version.is_match(&rules), "{rules}");
    let flat = unwrapped(&rules);
    for statement in [
        "Before you compare or rank options, list the requirements the user stated and drop \
         every option that fails one. A cheaper or faster option that fails a requirement is \
         not a candidate. When a figure is corrected, recompute every total that uses it. \
         Before you answer, check that your recommendation meets every requirement and is the \
         best of the options that are left. If no option meets them all, say so and name the \
         requirement that fails; do not choose the nearest one.",
        "the stricter limit wins",
        "These rules grant no tool, account or permission.",
        // #14017: the model writes the slots, never a clock time.
        "Never work out an arrival time, a lateness margin or a clock interval yourself: write \
         the slots the engine gives in this turn, or call the `arrival_time` tool and write the \
         slots it returns. Never write a clock time, a margin or an on-time or late verdict for \
         an arrival yourself, in a reply, a draft or a tool argument.",
    ] {
        assert!(flat.contains(statement), "lacks {statement:?}: {rules}");
    }
}

/// The shared rules and both role templates hold no private data shape.
#[test]
fn the_packaged_instructions_hold_no_private_data_shape() {
    for (name, body) in [
        ("shared rules", shared_rules()),
        ("personal", AssistantRole::Personal.template().to_string()),
        ("cto", AssistantRole::Cto.template().to_string()),
    ] {
        let found = private_shapes_in(&body);
        assert!(found.is_empty(), "{name}: {found:?}");
    }
}

/// The scanner can fail: each shape is found in its synthetic sample.
#[test]
fn the_scan_finds_a_synthetic_sample_of_each_shape() {
    for (name, _, sample) in PRIVATE_SHAPES {
        assert!(private_shapes_in(sample).contains(&name), "{name}");
    }
    assert!(private_shapes_in("Ask before sending.").is_empty());
}
