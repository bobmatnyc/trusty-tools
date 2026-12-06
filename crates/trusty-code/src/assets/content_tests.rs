//! Tests for [`super`]: tcode's own content fails closed when absent (#9013).

use std::path::Path;

use trusty_agents_common::agent_content::{AgentContentError, checkout_content};

use super::*;

/// Builds a trusted checkout at `root` holding `files` (repo-relative path,
/// body), with every dev class directory present.
fn fake_checkout(root: &Path, files: &[(String, String)]) {
    for (_, rel) in trusty_common::content::DEV_CLASS_SOURCES {
        std::fs::create_dir_all(root.join(rel)).expect("class dir");
    }
    std::fs::create_dir_all(root.join(".git")).expect(".git");
    std::fs::write(root.join("Cargo.toml"), "[workspace]\n").expect("Cargo.toml");
    for (rel, body) in files {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(path, body).expect("file");
    }
}

/// A stub agent card for `file`.
fn card(file: &str) -> String {
    format!("---\nname: {}\n---\nbody\n", file.trim_end_matches(".md"))
}

/// A stub PM manifest: one `file` block, one `text` block, one `generated`
/// block (#12707).
const STUB_PM_MANIFEST: &str = r#"{"blocks": [
  {"join_before": "rule", "body": {"kind": "file", "path": "sections/enforcement.md"}},
  {"join_before": "rule", "body": {"kind": "generated", "generator": "agent-roster"}},
  {"join_before": "blank", "body": {"kind": "text", "text": "STUB-TEXT-BLOCK"}}
]}"#;

/// Every file the built-in roster reads, as stubs, minus `skip`.
fn roster_files(skip: &str) -> Vec<(String, String)> {
    let shared = shared_tm_agent_files()
        .into_iter()
        .map(|f| (format!("content/agents/{f}"), card(&f)));
    let own = DEFAULT_AGENTS
        .iter()
        .filter_map(|a| match a {
            EmbeddedAgent::Direct { name } => Some(format!("{name}.md")),
            EmbeddedAgent::Composed { .. } => None,
        })
        .map(|f| (format!("content/{}", own_agent_path(&f)), card(&f)));
    let pm_card = [
        (
            format!("content/{PM_PACKAGE_PATH}"),
            STUB_PM_MANIFEST.to_owned(),
        ),
        (
            "content/instructions/sections/enforcement.md".to_owned(),
            "| 1 | Source Impl |\n".to_owned(),
        ),
        (
            format!("content/{MPM_OUTPUT_STYLE_PATH}"),
            "---\nname: trusty-mpm\n---\n\nSTUB-STYLE\n".to_owned(),
        ),
    ];
    shared
        .chain(own)
        .chain(pm_card)
        .filter(|(rel, _)| !rel.ends_with(&format!("/{skip}")))
        .collect()
}

/// Every default skill, as stubs, with `name`'s body replaced by `body`
/// (`None`: the file is absent).
fn skill_files(name: &str, body: Option<&str>) -> Vec<(String, String)> {
    DEFAULT_SKILL_NAMES
        .iter()
        .chain(MPM_SKILL_NAMES)
        .filter_map(|n| {
            let text = if *n == name {
                body?.to_owned()
            } else {
                format!("---\nname: {n}\n---\nbody\n")
            };
            Some((format!("content/{}", skill_path(n)), text))
        })
        .collect()
}

/// The full stub roster loads, so the absent-file tests below fail for the
/// file they remove and nothing else.
#[test]
fn a_complete_roster_loads() {
    let tmp = tempfile::tempdir().expect("tempdir");
    fake_checkout(tmp.path(), &roster_files("none"));
    let content = checkout_content(tmp.path()).expect("checkout");
    let sources = AgentSources::from_content(&content).expect("complete roster");
    assert_eq!(sources.catalog().len(), 44);
    assert_eq!(sources.directs().count(), 3);
    // #12707: `pm` is its own card, the marker, then the composed mpm card,
    // with the `generated` block skipped and a `blank` join, then the mpm
    // output style without its frontmatter.
    let pm = sources.direct("pm").expect("pm");
    let (own, card) = pm.split_once(MPM_PM_CARD_BEGIN).expect("marker");
    assert!(own.contains("name: pm"));
    assert!(
        card.ends_with(&format!(
            "{MPM_PM_CARD_PREAMBLE}\n\n| 1 | Source Impl |\n\nSTUB-TEXT-BLOCK\n\n\
             {MPM_OUTPUT_STYLE_BEGIN}\nSTUB-STYLE\n"
        )),
        "{card:?}"
    );
}

/// #12707: the `pm` card fails closed when trusty-mpm's PM manifest, a
/// section file it names, or the output style is absent.
#[test]
fn absent_pm_manifest_or_section_fails_pm() {
    for skip in [
        "pm-instruction-package.json",
        "enforcement.md",
        "trusty-mpm.md",
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        fake_checkout(tmp.path(), &roster_files(skip));
        let content = checkout_content(tmp.path()).expect("checkout");
        let err = direct_agent_from(&content, "pm").expect_err("pm must fail");
        assert!(
            matches!(&err, AgentContentError::Missing { path, .. } if path.ends_with(skip)),
            "{skip}: {err:?}"
        );
    }
}

/// #9013: a content release without one of tcode's own agents fails the whole
/// roster, naming the file — never a roster one agent short, never a
/// compiled-in fallback.
#[test]
fn absent_own_agent_fails_closed_naming_the_file() {
    for skip in ["pm.md", "qa-agent.md"] {
        let tmp = tempfile::tempdir().expect("tempdir");
        fake_checkout(tmp.path(), &roster_files(skip));
        let content = checkout_content(tmp.path()).expect("checkout");
        let err = AgentSources::from_content(&content).expect_err("an absent file must fail");
        let want = own_agent_path(skip);
        assert!(
            matches!(&err, AgentContentError::Missing { path, .. } if *path == want),
            "{skip}: {err:?}"
        );
        assert!(err.to_string().contains(&want), "{err}");
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    fake_checkout(tmp.path(), &roster_files("code-reviewer.md"));
    let content = checkout_content(tmp.path()).expect("checkout");
    assert!(direct_agent_from(&content, "code-reviewer").is_err());
    assert!(
        direct_agent_from(&content, "rust-engineer")
            .expect("no read")
            .is_none()
    );
}

/// #9013: an absent or empty default skill fails the catalog, naming the file.
#[test]
fn absent_default_skill_fails_closed_naming_the_file() {
    let want = skill_path("xlsx");
    for (body, absent) in [(None, true), (Some("  \n"), false)] {
        let tmp = tempfile::tempdir().expect("tempdir");
        fake_checkout(tmp.path(), &skill_files("xlsx", body));
        let content = checkout_content(tmp.path()).expect("checkout");
        let err = default_skills_from(&content).expect_err("the catalog must fail");
        match &err {
            AgentContentError::Missing { path, .. } => assert!(absent && *path == want, "{err}"),
            AgentContentError::Invalid { path, .. } => assert!(!absent && *path == want, "{err}"),
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(default_skill_from(&content, "xlsx").is_err());
        assert!(
            default_skill_from(&content, "no-such-skill")
                .expect("no read")
                .is_none()
        );
    }
}

/// #9013: with no checkout and no installed bundle, the error names the
/// remedy (`tm content update`, then the offline `tm content install --from`).
#[test]
fn no_content_names_the_remedy() {
    let cache = tempfile::tempdir().expect("cache");
    let err = trusty_agents_common::agent_content::resolve_content_in(
        cache.path(),
        trusty_agents_common::agent_content::DevOverride::Off,
    )
    .expect_err("nothing is installed");
    assert!(err.is_not_installed(), "{err:?}");
    let text = err.to_string();
    assert!(text.contains("tm content update"), "{text}");
    assert!(text.contains("tm content install --from"), "{text}");
}

/// #12714: the model override replaces an existing `model:` line, or inserts
/// one before the closing fence, and keeps every other byte.
/// Test: this test.
#[test]
fn model_override_replaces_or_inserts_the_model_line() {
    let replaced =
        with_model("---\nname: r\nmodel: sonnet\n---\nmodel: body\n", "m/x").expect("override");
    assert_eq!(replaced, "---\nname: r\nmodel: m/x\n---\nmodel: body\n");
    let inserted = with_model("---\nname: r\n---\nbody\n", "m/x").expect("override");
    assert_eq!(inserted, "---\nname: r\nmodel: m/x\n---\nbody\n");
}

/// #12714: a card with no front matter, or an unterminated one, fails the
/// override rather than shipping the shared model.
/// Test: this test.
#[test]
fn model_override_refuses_a_card_without_front_matter() {
    assert!(with_model("no front matter\n", "m/x").is_err());
    assert!(with_model("---\nname: r\nmodel: sonnet\n", "m/x").is_err());
}

/// #12707: an output style whose frontmatter fence never closes fails closed,
/// naming the file, instead of carrying its frontmatter keys into the prompt.
/// Test: this test.
#[test]
fn unterminated_output_style_frontmatter_fails_closed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    fake_checkout(
        tmp.path(),
        &[(
            format!("content/{MPM_OUTPUT_STYLE_PATH}"),
            "---\nname: trusty-mpm\nkeep-coding-instructions: true\n\n# Style\n".to_owned(),
        )],
    );
    let content = checkout_content(tmp.path()).expect("checkout");
    let err = mpm_output_style_from(&content).expect_err("unterminated fence must fail");
    assert!(
        matches!(&err, AgentContentError::Invalid { path, .. } if path == MPM_OUTPUT_STYLE_PATH),
        "{err}"
    );
}
