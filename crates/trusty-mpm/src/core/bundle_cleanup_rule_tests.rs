//! #13814: the cleanup rule every bundled agent receives.
//!
//! Why: agents cleaned up with a wildcard on a shared temp root and deleted
//! files of other sessions.
//! What: each deployed agent's composed body states the rule once.
//! Test: this file.

use std::path::Path;

use trusty_agents_common::agents::skill_root::compose_agent_for_deploy;

use super::*;

/// Why: #13814 — the rule protects other sessions only if every agent gets it.
/// What: in the bytes a deploy writes for each agent, exactly one bullet holds
/// the wrong example, and that bullet limits a cleanup to recorded paths,
/// excepts a role's own documented cleanup from that limit only, forbids the
/// three pattern forms, names the three shared temp roots and gives the right
/// example.
/// Test: this test.
#[test]
fn every_composed_agent_states_the_cleanup_rule_13814() {
    let stems = deployed_agent_stems();
    assert!(!stems.is_empty(), "no deployed agents found");
    for stem in &stems {
        let composed = compose_agent_for_deploy(stem, agent_assets_dir(), Path::new("/skills"))
            .unwrap_or_else(|e| panic!("compose_agent_for_deploy({stem}): {e}"));
        let rules: Vec<_> = composed
            .split("\n- ")
            .filter(|bullet| bullet.contains("`rm -rf /private/tmp/t.????/`"))
            .collect();
        assert_eq!(rules.len(), 1, "{stem}: cleanup rules (#13814): {rules:?}");
        let rule = one_line(rules[0]);
        for part in [
            // The exception sits between the limit and the pattern ban, so it
            // does not reach the ban.
            "only paths this run created and recorded by full name \
             (except a role's own documented cleanup), never by pattern",
            "`rm` glob",
            "`find -delete`",
            "name prefix",
            "`/tmp`",
            "`/private/tmp`",
            "`/var/folders`",
            "Right: `d=$(mktemp -d)`, then `rm -rf \"$d\"`",
            "Wrong: `rm -rf /private/tmp/t.????/`",
        ] {
            assert!(rule.contains(part), "{stem}: rule lacks {part}: {rule}");
        }
    }
}
