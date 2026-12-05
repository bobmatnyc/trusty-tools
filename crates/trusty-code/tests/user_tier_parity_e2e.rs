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
