//! Registration and pointer tests for the `rust-review` skill (#14830).
//!
//! Why: a review of Rust code must load one shared rubric, and a non-Rust
//! review must not. In trusty-mpm the mechanism is one body line in
//! `code-critic` and `code-analyzer`, not a `skills:` preload: code-critic's
//! preload budget has no room, and a preload would load it for every review.
//! What: the skill is bundled and declared; both reviewer agents compose with
//! the conditional pointer and preload nothing new; no other roster agent
//! points at the skill.
//! Test: this file; run with `cargo test -p trusty-mpm bundle::tests::rust_review`.
use super::{agent_assets_dir, deployed, deployed_agent_stems, skill_text};
use crate::core::content_source::test_support::rc;

const SKILL_ENTRY: &str = "skills/rust-review.md";
/// The two agents whose body carries the trigger line.
const REVIEWERS: [&str; 2] = ["code-critic", "code-analyzer"];
/// The pointer half of the trigger line, placeholder unresolved.
const POINTER: &str = "Read `{{TM_SKILLS}}/rust-review/SKILL.md` first. Otherwise do not.";
/// The condition half of the trigger line.
const CONDITION: &str = "Target or diff has `.rs` or a Rust crate `Cargo.toml`:";

#[test]
fn rust_review_skill_is_in_bundle() {
    use crate::core::manifest::framework::framework_skill_categories_for;
    assert!(
        deployed().into_iter().any(|a| a.rel_path == SKILL_ENTRY),
        "{SKILL_ENTRY} must be in the deployed bundle"
    );
    let body = skill_text(SKILL_ENTRY);
    assert!(body.starts_with("---\n") && body.contains("\nname: rust-review\n"));
    let skills = framework_skill_categories_for(rc()).expect("skill partition");
    assert!(
        skills.universal.iter().any(|s| s == "rust-review"),
        "framework-manifest.toml must declare rust-review"
    );
    for check in [
        "Idiomatic Rust",
        "Needless clone",
        "Needless collect",
        "Dead code",
        "Unused dependency",
        "Async lock hazard",
        "Suppression form",
        "Unwrap in library code",
    ] {
        assert!(body.contains(&format!("| {check}")), "no `{check}` row");
    }
}

#[test]
fn rust_review_agents_point_at_rust_review() {
    use crate::core::agent_builder::compose_agent;
    for agent in REVIEWERS {
        let composed = compose_agent(agent, agent_assets_dir())
            .unwrap_or_else(|e| panic!("compose_agent({agent}) failed: {e}"));
        let line = format!("{CONDITION} {POINTER}");
        assert!(
            composed.contains(&line),
            "composed {agent} lacks the rust-review trigger line"
        );
        // The body line is the mechanism; a preload would load the skill for
        // every review and overrun code-critic's preload budget.
        let meta = crate::core::agent_metadata::agent_metadata_from_str(&composed);
        assert!(
            !meta.skills.iter().any(|s| s == "rust-review"),
            "{agent} must not preload rust-review"
        );
    }
}

#[test]
fn non_reviewer_agents_do_not_point_at_rust_review() {
    let stems = deployed_agent_stems();
    assert!(stems.len() > 10, "the roster scan found {stems:?}");
    for stem in stems.iter().filter(|s| !REVIEWERS.contains(&s.as_str())) {
        let body = std::fs::read_to_string(agent_assets_dir().join(format!("{stem}.md")))
            .unwrap_or_else(|e| panic!("{stem}.md: {e}"));
        assert!(
            !body.contains("rust-review"),
            "{stem} names rust-review; only {REVIEWERS:?} load it"
        );
    }
}
