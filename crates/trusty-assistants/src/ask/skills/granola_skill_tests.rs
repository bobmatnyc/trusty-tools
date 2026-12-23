//! The `granola-sync` skill reaches only the home that holds it (#12986).
//!
//! Why: the sync check belongs to one assistant. Its tool and prompt text
//! must come from `<home>/skills/granola-sync/` alone, vanish with that
//! directory, and a bad `[config]` must disable the whole skill while the
//! train skill keeps working.
//! Test: this module IS the test surface.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use trusty_code::mcp::McpToolSet;
use trusty_code::tools::ToolRegistry;

use super::{GRANOLA_SYNC_TOOL, TRAIN_ALERTS_TOOL, TRAIN_SCHEDULE_TOOL};
use crate::ask::skills::{
    INSTRUCTIONS_FILE, MANIFEST_FILE, SKILLS_DIR, SkillError, Skills, skills_prompt,
};
use crate::ask::system_prompt;
use crate::ask::tools::build_registry;
use crate::assistants::{AssistantHome, AssistantInstanceId};

const SKILL: &str = "granola-sync";
/// A text only the skill's instructions carry.
const SKILL_TEXT: &str = "Meeting-notes sync check";
/// A launch-agent plist naming the synthetic label the config expects.
const PLIST: &str = "<dict><key>Label</key><string>com.example.sync</string></dict>";

/// A provisioned home named `id` under `root`, with no skills directory.
fn home(root: &Path, id: &str) -> AssistantHome {
    let id = AssistantInstanceId::new(id).expect("valid id");
    let home = AssistantHome::under(root.join("homes"), id);
    home.ensure().expect("ensure");
    std::fs::write(home.instructions_path(), "You are an assistant.\n").expect("instructions");
    home
}

/// Healthy sync evidence under `root/evidence`; the `[config]` lines naming it.
fn evidence(root: &Path) -> Vec<String> {
    let dir = root.join("evidence");
    let plist = dir.join("agent.plist");
    let meetings = dir.join("meetings");
    let probe = dir.join("state.json");
    let logs = dir.join("logs");
    std::fs::create_dir_all(meetings.join("2026-W02")).expect("meetings");
    std::fs::create_dir_all(&logs).expect("logs");
    std::fs::write(&plist, PLIST).expect("plist");
    std::fs::write(meetings.join("2026-W02/2026-01-09-topic.md"), "x").expect("meeting");
    std::fs::write(&probe, r#"{"last_check": "2026-01-09T10:00:00Z"}"#).expect("probe");
    std::fs::write(
        logs.join("sync_20260109.log"),
        "[2026-01-09 05:00:00] Starting: Example sync\n[2026-01-09 05:00:02] OK: Example sync\n",
    )
    .expect("log");
    vec![
        path_line("launch_agent_plist", &plist),
        "launch_agent_label = \"com.example.sync\"".to_string(),
        path_line("meetings_dir", &meetings),
        path_line("probe_file", &probe),
        path_line("log_dir", &logs),
        "log_file_prefix = \"sync_\"".to_string(),
        "log_step = \"Example sync\"".to_string(),
    ]
}

fn path_line(key: &str, path: &Path) -> String {
    format!("{key} = \"{}\"", path.display())
}

/// The manifest for `tools` with `config` lines.
fn manifest(tools: &str, config: &[String]) -> String {
    format!(
        "name = \"{SKILL}\"\ndescription = \"Local sync check\"\nnative_tools = [{tools}]\n\n\
         [config]\n{}\n",
        config.join("\n")
    )
}

/// Write the skill into `home` with `manifest`; the directory's path.
fn install(home: &AssistantHome, manifest: &str) -> PathBuf {
    let dir = home.path().join(SKILLS_DIR).join(SKILL);
    std::fs::create_dir_all(&dir).expect("skill dir");
    std::fs::write(dir.join(MANIFEST_FILE), manifest).expect("manifest");
    std::fs::write(
        dir.join(INSTRUCTIONS_FILE),
        format!("{SKILL_TEXT}: call `{GRANOLA_SYNC_TOOL}` and report its answer.\n"),
    )
    .expect("instructions");
    dir
}

fn tool_list() -> String {
    format!("\"{GRANOLA_SYNC_TOOL}\"")
}

/// The production ask registry's sorted tool names for an owner turn in `home`.
fn names(home: &AssistantHome) -> (ToolRegistry, Vec<String>) {
    // #12975: the caller names its origin; the sync tool is a read in every scope.
    let origin = crate::ask::AskOrigin::Cli;
    let registry = build_registry(home, &McpToolSet::default(), origin, "ta-ask:test").registry;
    let mut names: Vec<String> = registry
        .schemas()
        .iter()
        .filter_map(|s| s["function"]["name"].as_str().map(str::to_string))
        .collect();
    names.sort();
    (registry, names)
}

/// No sync tool and no skill text reach `home`'s ask turn.
fn assert_no_sync_skill(home: &AssistantHome, case: &str) {
    let (_, names) = names(home);
    assert!(
        !names.iter().any(|n| n == GRANOLA_SYNC_TOOL),
        "{case}: {names:?}"
    );
    assert!(!skills_prompt(home).contains(SKILL_TEXT), "{case}");
    let prompt = system_prompt(home, "be brief");
    assert!(!prompt.contains(SKILL_TEXT), "{case}");
    assert!(!prompt.contains(SKILL), "{case}");
}

/// Criterion: only the home holding `skills/granola-sync/` gets the tool and
/// the prompt text, and the tool answers there; a second home gets neither.
#[tokio::test]
async fn only_the_home_holding_the_skill_gets_the_tool() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let config = evidence(tmp.path());
    let holder = home(tmp.path(), "alpha");
    install(&holder, &manifest(&tool_list(), &config));
    let other = home(tmp.path(), "beta");

    let (registry, held) = names(&holder);
    assert!(held.iter().any(|n| n == GRANOLA_SYNC_TOOL), "{held:?}");
    let prompt = system_prompt(&holder, "be brief");
    assert!(prompt.contains(SKILL_TEXT), "{prompt}");
    assert!(prompt.contains("Skill `granola-sync`"), "{prompt}");
    let result = registry.dispatch(GRANOLA_SYNC_TOOL, json!({})).await;
    assert!(!result.is_error(), "{}", result.content());
    let out: Value = serde_json::from_str(result.content()).expect("json");
    assert_eq!(out["status"], json!("ok"), "{out}");
    assert_eq!(out["degraded"], json!(false), "{out}");

    assert_no_sync_skill(&other, "home without the directory");
    std::fs::create_dir_all(other.path().join(SKILLS_DIR)).expect("empty skills dir");
    assert_no_sync_skill(&other, "home with an empty skills directory");
}

/// Criterion: deleting the directory leaves no tool, no prompt text and no
/// file in the home that names the skill.
#[tokio::test]
async fn removing_the_skill_directory_leaves_nothing_behind() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let config = evidence(tmp.path());
    let holder = home(tmp.path(), "alpha");
    let dir = install(&holder, &manifest(&tool_list(), &config));
    let (_, held) = names(&holder);
    assert!(held.iter().any(|n| n == GRANOLA_SYNC_TOOL), "{held:?}");

    std::fs::remove_dir_all(&dir).expect("remove skill");
    assert_no_sync_skill(&holder, "after removal");
    for entry in walkdir::WalkDir::new(holder.path()) {
        let entry = entry.expect("walk");
        let name = entry.file_name().to_string_lossy().to_lowercase();
        assert!(!name.contains("granola"), "{}", entry.path().display());
        if entry.file_type().is_file() {
            let bytes = std::fs::read(entry.path()).expect("read");
            let text = String::from_utf8_lossy(&bytes).to_lowercase();
            assert!(!text.contains("granola"), "{}", entry.path().display());
        }
    }
}

/// Criterion: an unknown key, a missing key, a wrong type or a value that
/// fails its check disables the whole skill, reported as a config error.
#[tokio::test]
async fn a_bad_config_disables_the_whole_skill() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let good = evidence(tmp.path());
    let replace = |key: &str, line: &str| -> Vec<String> {
        let prefix = format!("{key} =");
        let mut lines = good.clone();
        for l in &mut lines {
            if l.starts_with(&prefix) {
                *l = line.to_string();
            }
        }
        lines
    };
    let mut unknown = good.clone();
    unknown.push("extra_path = \"/tmp/x\"".to_string());
    let missing: Vec<String> = good
        .iter()
        .filter(|l| !l.starts_with("log_step ="))
        .cloned()
        .collect();
    let train = format!("{}, \"{TRAIN_ALERTS_TOOL}\"", tool_list());
    let cases = [
        ("unknown key", tool_list(), unknown),
        ("missing key", tool_list(), missing),
        (
            "wrong type",
            tool_list(),
            replace("log_step", "log_step = 3"),
        ),
        (
            "relative path",
            tool_list(),
            replace("probe_file", "probe_file = \"state.json\""),
        ),
        (
            "empty step",
            tool_list(),
            replace("log_step", "log_step = \" \""),
        ),
        (
            "bad prefix",
            tool_list(),
            replace("log_file_prefix", "log_file_prefix = \"../x\""),
        ),
        ("bound with a train tool", train, good.clone()),
    ];
    for (case, tools, config) in cases {
        let root = tmp.path().join(case.replace(' ', "-"));
        let holder = home(&root, "alpha");
        install(&holder, &manifest(&tools, &config));
        let skills = Skills::load(&holder);
        assert!(skills.loaded.is_empty(), "{case}");
        assert_eq!(skills.disabled.len(), 1, "{case}");
        assert_eq!(skills.disabled[0].0, SKILL, "{case}");
        assert!(
            matches!(skills.disabled[0].1, SkillError::Config(_)),
            "{case}: {:?}",
            skills.disabled[0].1
        );
        assert_no_sync_skill(&holder, case);
        let (_, names) = names(&holder);
        assert!(!names.iter().any(|n| n == TRAIN_ALERTS_TOOL), "{case}");
    }
}

/// The train skill keeps loading, with its own config, beside a broken or a
/// working sync skill.
#[tokio::test]
async fn the_train_skill_still_loads_beside_the_sync_skill() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let good = evidence(tmp.path());
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../content/agents/trusty-agents/agents/izzie/skills/metro-north");
    for (case, config) in [("broken", Vec::new()), ("working", good)] {
        let root = tmp.path().join(case);
        let holder = home(&root, "alpha");
        let train = holder.path().join(SKILLS_DIR).join("metro-north");
        std::fs::create_dir_all(&train).expect("train dir");
        for file in [MANIFEST_FILE, INSTRUCTIONS_FILE] {
            std::fs::copy(repo.join(file), train.join(file)).expect("copy");
        }
        install(&holder, &manifest(&tool_list(), &config));
        let skills = Skills::load(&holder);
        let loaded: Vec<&str> = skills.loaded.iter().map(|s| s.name.as_str()).collect();
        let (_, names) = names(&holder);
        for tool in [TRAIN_SCHEDULE_TOOL, TRAIN_ALERTS_TOOL] {
            assert!(names.iter().any(|n| n == tool), "{case}: {names:?}");
        }
        if case == "broken" {
            assert_eq!(loaded, vec!["metro-north"], "{case}");
            assert_no_sync_skill(&holder, case);
        } else {
            assert_eq!(loaded, vec![SKILL, "metro-north"], "{case}");
            assert!(names.iter().any(|n| n == GRANOLA_SYNC_TOOL), "{names:?}");
        }
    }
}
