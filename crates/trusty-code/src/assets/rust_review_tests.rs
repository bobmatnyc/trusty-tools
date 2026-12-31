//! Trusty Code reaches the shared `rust-review` skill (#14830).
//!
//! Why: a review of Rust code loads one rubric in both harnesses. tcode never
//! injects a `skills:` preload, so the skill arrives on demand: `use_skill` from
//! the `code-reviewer` card, or `read_file` on the `{{TM_SKILLS}}` pointer the
//! composed shared `code-critic` and `code-analyzer` bodies carry.
//! What: the card names the rule; the `use_skill` backend and the pointer read
//! both serve `content/skills/rust-review.md`, the file trusty-mpm deploys.
//! User tiers are passed empty, so an installed copy cannot shadow it.
//! Test: this file; run with `cargo test -p trusty-code assets::rust_review_tests`.

use std::path::{Path, PathBuf};

/// A directory with no agents, so every name resolves from the built-ins.
const NO_DISK_AGENTS_DIR: &str = "/tcode-tests-no-such-agents-dir";
/// The skill's pointer path beneath a skill-refs root.
const POINTER: &str = "rust-review/SKILL.md";

/// The running checkout's shared skill file, byte for byte.
fn shared_skill() -> String {
    let root: PathBuf = trusty_common::test_harness::test_repo_root()
        .expect("the running checkout's workspace root");
    std::fs::read_to_string(root.join("content/skills/rust-review.md"))
        .expect("content/skills/rust-review.md")
}

/// `name`'s resolved system prompt, from the built-ins only.
fn prompt_of(name: &str) -> String {
    crate::agents::resolve_agent(Path::new(NO_DISK_AGENTS_DIR), name)
        .unwrap_or_else(|e| panic!("'{name}' does not resolve: {e}"))
        .system_prompt
        .content
}

#[test]
fn rust_review_loads_by_use_skill_and_pointer() {
    let shared = shared_skill();
    assert!(
        prompt_of("code-reviewer").contains(
            "Target or diff has `.rs` or a Rust crate `Cargo.toml`: \
             call `use_skill` with `rust-review` first. Otherwise do not."
        ),
        "the code-reviewer card lacks the rust-review rule"
    );

    // `use_skill`'s backend, with no project skill and no user tier.
    let empty = tempfile::tempdir().expect("tempdir");
    let known = crate::skills::discover_skill_metadata_with_user_tier(empty.path(), &[]);
    assert!(
        known.iter().any(|m| m.name == "rust-review"),
        "the default catalog lacks rust-review"
    );
    let body =
        crate::skills::load_skill_body_with_user_tier(empty.path(), &[], "rust-review", &known)
            .expect("use_skill loads rust-review");
    let expected = crate::skills::frontmatter::strip_frontmatter(&shared).trim();
    assert_eq!(body, expected, "use_skill must serve the shared skill body");

    // The pointer read `read_file` serves beneath a skill-refs root.
    let served = crate::agents::skill_refs::skill_ref(Path::new(POINTER))
        .expect("the checkout serves content");
    assert_eq!(served.as_deref(), Some(shared.as_str()));
}

#[test]
fn composed_code_critic_pointer_matches_shared_skill_bytes() {
    let shared = shared_skill();
    let refs = crate::agents::skill_refs::user_skill_refs_dir();
    let pointer = refs.join(POINTER);
    for agent in ["code-critic", "code-analyzer"] {
        let prompt = prompt_of(agent);
        let line = format!("Read `{}` first. Otherwise do not.", pointer.display());
        assert!(
            prompt.contains(&line),
            "composed {agent} lacks the resolved rust-review pointer"
        );
        let relative = pointer.strip_prefix(&refs).expect("pointer under refs");
        let served = crate::agents::skill_refs::skill_ref(relative).expect("content");
        assert_eq!(
            served.as_deref(),
            Some(shared.as_str()),
            "{agent}'s pointer must open content/skills/rust-review.md"
        );
    }
}
