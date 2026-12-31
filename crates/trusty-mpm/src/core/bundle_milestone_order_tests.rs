//! #13857: the shipped milestone-selection rule.
//!
//! What: no shipped skill or agent carries the old third step, and each file
//! that states a milestone choice carries the bug exception.
//! Test: this file.

use super::*;

/// Lower-case, backticks dropped, whitespace collapsed.
fn flat(text: &str) -> String {
    one_line(&text.replace('`', "")).to_lowercase()
}

/// Why: #13857 — the old order ran parent, crate backlog, then a default that
/// `tm issue standard` never printed, and let a bug inherit a feature
/// milestone. These files ship to every project.
/// What: no skill or agent names the removed step; every file that states the
/// choice says a bug never inherits a feature milestone and names no
/// trusty-mpm release split; the ordered list stops at two steps.
/// Test: this test.
#[test]
fn shipped_milestone_order_excludes_bugs_from_feature_milestones_13857() {
    let tcode = std::fs::read_to_string(agent_assets_dir().join("trusty-code/ticketing.md"))
        .expect("content/agents/trusty-code/ticketing.md");
    let roster = crate::core::content_source::test_support::repo_roster();

    let old: Vec<&str> = rc()
        .skills()
        .chain(roster.iter())
        .chain([("agents/trusty-code/ticketing.md", tcode.as_str())])
        .filter(|(_, body)| flat(body).contains("issue standard names"))
        .map(|(path, _)| path)
        .collect();
    assert!(old.is_empty(), "the removed third step is back: {old:?}");

    let ranking = skill_text("skills/tm-ticketing/references/milestones-and-projects.md");
    let stating = [
        ("milestones-and-projects.md", ranking),
        (
            "default-standard.md",
            skill_text("skills/tm-ticketing/references/default-standard.md"),
        ),
        (
            "relationships.md",
            skill_text("skills/tm-ticketing/references/relationships.md"),
        ),
        ("tm-epic.md", skill_text("skills/tm-epic.md")),
        (
            "phase-template.md",
            skill_text("skills/tm-epic/references/phase-template.md"),
        ),
        (
            "manual-procedure.md",
            skill_text("skills/tm-epic/references/manual-procedure.md"),
        ),
        ("ticketing.md", agent("ticketing.md")),
        ("trusty-code/ticketing.md", tcode.as_str()),
    ];
    for (file, body) in stating {
        let body = flat(body);
        assert!(
            body.contains("never inherits a feature milestone"),
            "`{file}` lets a bug inherit a feature milestone"
        );
        for split in [
            "odd minor",
            "even minor",
            "odd trusty-mpm",
            "even trusty-mpm",
        ] {
            assert!(!body.contains(split), "`{file}` ships `{split}` as a rule");
        }
    }

    let steps = ranking
        .split_once("**Choosing the milestone")
        .and_then(|(_, rest)| rest.split_once("Never invent a title"))
        .map(|(steps, _)| steps)
        .expect("the ordered milestone rule");
    assert!(
        !steps.lines().any(|line| line.starts_with("3.")),
        "the ordered rule has two steps: {steps}"
    );
}
