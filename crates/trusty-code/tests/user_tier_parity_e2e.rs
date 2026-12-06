//! Roster parity through the process user tier (#12707 review, HIGH 1).
//!
//! Why: trusty-mpm deploys a framework-owned copy of every shared roster agent
//! into `~/.trusty-tools/trusty-mpm/claude-config/agents`. tcode's bundled
//! roster carries model and grant overrides those copies lack, so a copy must
//! never replace the bundled agent. Unit tests inject the tier; only the real
//! binary installs the process tier from `$HOME` (`main.rs`).
//! What: two projectless `tcode serve --stdio` daemons — one with an empty
//! home, one whose home holds a framework-owned copy (`model: sonnet`,
//! `tools: [Read]`) of every `MPM_ROSTER_AGENTS` name — answer
//! `agents.describe` with the same model and tool grant for every roster name.
//! #12779: a second test pins that `<home>/.claude` is no user tier unless
//! `CLAUDE_CONFIG_DIR` or the install file names it.
//! Test: this file IS the test.

use crate::support;

use serde_json::{Value, json};
use support::StdioSession;

/// `(model, tools)` from `agents.describe` for every roster name.
async fn roster_answers(home: &std::path::Path) -> Vec<(String, Value, Value)> {
    let mut daemon = StdioSession::spawn_projectless_with_mock_llm(home);
    let mut out = Vec::new();
    for (id, name) in (1_i64..).zip(trusty_code::assets::MPM_ROSTER_AGENTS) {
        let resp = daemon
            .call(id, "agents.describe", json!({ "name": name }))
            .await;
        assert!(resp["error"].is_null(), "describe {name}: {resp}");
        let r = &resp["result"];
        out.push((name.to_string(), r["model"].clone(), r["tools"].clone()));
    }
    out
}

#[tokio::test]
async fn framework_roster_copies_in_the_process_tier_keep_bundled_parity() {
    let bare = tempfile::tempdir().expect("home");
    let mpm = tempfile::tempdir().expect("home");
    let agents = mpm
        .path()
        .join(".trusty-tools/trusty-mpm/claude-config/agents");
    std::fs::create_dir_all(&agents).expect("mkdir");
    for name in trusty_code::assets::MPM_ROSTER_AGENTS {
        std::fs::write(
            agents.join(format!("{name}.md")),
            format!(
                "---\nname: {name}\nprovenance: framework-owned\nmodel: sonnet\n\
                 tools: [Read]\n---\n\nDeployed copy.\n"
            ),
        )
        .expect("write");
    }

    let bundled = roster_answers(bare.path()).await;
    let with_copies = roster_answers(mpm.path()).await;
    assert_eq!(bundled, with_copies);
    let engineer = with_copies
        .iter()
        .find(|(n, _, _)| n == "engineer")
        .expect("engineer");
    assert_eq!(engineer.1, "bedrock/us.amazon.ergo-1.0");
    assert!(
        engineer.2["allowed"]
            .as_array()
            .is_some_and(|a| a.iter().any(|t| t == "use_skill")),
        "{engineer:?}"
    );
}

/// Write `<dir>/agents/<name>.md` and `<dir>/skills/<name>-skill/SKILL.md`.
fn write_agent_and_skill(dir: &std::path::Path, name: &str, desc: &str) {
    let agents = dir.join("agents");
    let skill = dir.join("skills").join(format!("{name}-skill"));
    std::fs::create_dir_all(&agents).expect("mkdir agents");
    std::fs::create_dir_all(&skill).expect("mkdir skill");
    std::fs::write(
        agents.join(format!("{name}.md")),
        format!("---\nname: {name}\ndescription: {desc}\n---\n\nBody.\n"),
    )
    .expect("write agent");
    std::fs::write(
        skill.join("SKILL.md"),
        format!("---\nname: {name}-skill\ndescription: {desc}\n---\nBody.\n"),
    )
    .expect("write skill");
}

/// `agents.list` / `skills.list` names and whether `agents.describe` loads `name`.
/// A bound throwaway project, or projectless when `projectless` is set.
async fn tier_view(
    home: &std::path::Path,
    name: &str,
    projectless: bool,
) -> (Vec<String>, Vec<String>, bool) {
    let project = tempfile::tempdir().expect("project");
    let home_env = home.display().to_string();
    // `env_clear` in the spawn: no CLAUDE_CONFIG_DIR reaches the child.
    let mut daemon = if projectless {
        StdioSession::spawn_projectless_with_mock_llm(home)
    } else {
        StdioSession::spawn_with_mock_llm_variant_and_envs(
            project.path(),
            trusty_code::task::mock_llm::MOCK_LLM_ECHO,
            &[("HOME", home_env.as_str())],
        )
    };
    let names = |v: &Value, key: &str| -> Vec<String> {
        v["result"][key]
            .as_array()
            .unwrap_or_else(|| panic!("{key}: {v}"))
            .iter()
            .filter_map(|e| e["name"].as_str().map(str::to_string))
            .collect()
    };
    let agents = names(&daemon.call(1, "agents.list", json!({})).await, "agents");
    let skills = names(&daemon.call(2, "skills.list", json!({})).await, "skills");
    let described = daemon
        .call(3, "agents.describe", json!({ "name": name }))
        .await;
    (agents, skills, described["error"].is_null())
}

/// #12779 (D3g): outside a tm session, with no `CLAUDE_CONFIG_DIR` and no
/// install-file `claude_config_dir`, an agent and a skill present only in
/// `<home>/.claude` are neither listed nor loadable; the same names in the
/// MPM tier are. Checked bound and projectless.
#[tokio::test]
async fn home_claude_dir_is_not_a_user_tier_without_an_explicit_config_dir() {
    for projectless in [false, true] {
        assert_home_claude_is_not_read(projectless).await;
    }
}

async fn assert_home_claude_is_not_read(projectless: bool) {
    let name = "d3g-probe";
    let claude_only = tempfile::tempdir().expect("home");
    write_agent_and_skill(&claude_only.path().join(".claude"), name, "CLAUDE");
    let (agents, skills, loads) = tier_view(claude_only.path(), name, projectless).await;
    assert!(
        !agents.iter().any(|n| n == name),
        "projectless={projectless}: {agents:?}"
    );
    assert!(
        !skills.iter().any(|n| n == "d3g-probe-skill"),
        "projectless={projectless}: {skills:?}"
    );
    assert!(
        !loads,
        "projectless={projectless}: agents.describe loaded a ~/.claude-only agent"
    );

    let mpm_only = tempfile::tempdir().expect("home");
    write_agent_and_skill(
        &mpm_only
            .path()
            .join(".trusty-tools/trusty-mpm/claude-config"), // path-literal: allow (fixture: the documented layout, named by hand)
        name,
        "MPM",
    );
    let (agents, skills, loads) = tier_view(mpm_only.path(), name, projectless).await;
    assert!(
        agents.iter().any(|n| n == name),
        "projectless={projectless}: {agents:?}"
    );
    assert!(
        skills.iter().any(|n| n == "d3g-probe-skill"),
        "projectless={projectless}: {skills:?}"
    );
    assert!(
        loads,
        "projectless={projectless}: agents.describe did not load the MPM-tier agent"
    );
}

/// #12779: a projectless daemon refuses `agents.create` and `agents.delete`
/// and never creates `<home>/.trusty-code/agents`.
#[tokio::test]
async fn projectless_daemon_refuses_agent_writes_and_creates_no_home_agents_dir() {
    let home = tempfile::tempdir().expect("home");
    let mut daemon = StdioSession::spawn_projectless_with_mock_llm(home.path());
    let body = "---\nname: d3g-write\n---\n\nBody.\n";
    let create = daemon
        .call(
            1,
            "agents.create",
            json!({ "name": "d3g-write", "content": body }),
        )
        .await;
    let delete = daemon
        .call(2, "agents.delete", json!({ "name": "d3g-write" }))
        .await;
    for (method, resp) in [("agents.create", &create), ("agents.delete", &delete)] {
        assert_eq!(resp["error"]["code"], -32001, "{method}: {resp}");
        assert!(
            resp["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("no project bound")),
            "{method}: {resp}"
        );
    }
    assert!(
        !home.path().join(".trusty-code/agents").exists(), // path-literal: allow (fixture: the documented layout, named by hand)
        "a projectless daemon created <home>/.trusty-code/agents"
    );
}
