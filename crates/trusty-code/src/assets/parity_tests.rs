//! tcode parity P1 "Content" checks (#12707): roster, bodies, PM card, skills.
//!
//! Why: the plan's P1 exit commands run a live daemon; these are their
//! deterministic halves, each reading the running checkout's `content/` tree
//! so an edit to either side fails here.
//! What: one test per gap — A1 roster, A2 byte-equal bodies, A3 run gates,
//! A4 PM card, S1/S2 skill catalog, S3 skill resolution. They use only API
//! that predates #12707, so each runs red against the pre-fix code.
//! Test: this file — self-describing.

use std::path::{Path, PathBuf};

/// A directory with no agents, so every name resolves from the built-ins.
const NO_DISK_AGENTS_DIR: &str = "/tcode-tests-no-such-agents-dir";

/// The running checkout's root (#9298).
fn repo_root() -> PathBuf {
    trusty_common::test_harness::test_repo_root().expect("the running checkout's workspace root")
}

/// trusty-mpm's roster: every `content/agents/*.md` but the `BASE-*` templates.
fn mpm_roster() -> Vec<(String, String)> {
    let dir = repo_root().join("content/agents");
    let mut out: Vec<(String, String)> = std::fs::read_dir(&dir)
        .expect("content/agents")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "md"))
        .filter_map(|p| {
            let name = p.file_stem()?.to_str()?.to_owned();
            if name.starts_with("BASE-") {
                return None;
            }
            Some((name, std::fs::read_to_string(&p).expect("agent file")))
        })
        .collect();
    out.sort();
    out
}

/// `name`'s resolved system prompt, from the built-ins only.
fn prompt_of(name: &str) -> String {
    crate::agents::resolve_agent(Path::new(NO_DISK_AGENTS_DIR), name)
        .unwrap_or_else(|e| panic!("'{name}' does not resolve: {e}"))
        .system_prompt
        .content
}

/// A1: every trusty-mpm roster agent is in tcode's built-in roster.
#[test]
fn roster_names_every_shared_agent_file() {
    let roster = mpm_roster();
    assert_eq!(roster.len(), 39, "content/agents holds 39 roster agents");
    let served: Vec<String> = crate::agents::load_embedded_default_agents()
        .into_iter()
        .map(|cfg| cfg.agent.name)
        .collect();
    let missing: Vec<&str> = roster
        .iter()
        .map(|(n, _)| n.as_str())
        .filter(|n| !served.iter().any(|s| s == n))
        .collect();
    assert!(missing.is_empty(), "agents.list lacks {missing:?}");
}

/// A2: each roster agent's prompt holds its shared file's body, byte-equal
/// after the two rewrites the shared composer applies for trusty-mpm too:
/// `{{TM_SKILLS}}` substitution and rule-id marker stripping (#10058).
#[test]
fn shared_bodies_are_byte_equal_to_content() {
    let refs = crate::agents::skill_refs::user_skill_refs_dir();
    let mismatches: Vec<String> = mpm_roster()
        .into_iter()
        .filter(|(name, raw)| {
            let resolved = crate::agents::skill_refs::resolve_skill_refs(raw, &refs);
            let body = crate::agents::md_loader::extract_body(&resolved);
            let body = trusty_agents_common::agents::rule_marker::strip_rule_markers(&body);
            !prompt_of(name).contains(body.trim())
        })
        .map(|(name, _)| name)
        .collect();
    assert!(mismatches.is_empty(), "bodies differ for {mismatches:?}");
}

/// A3: `qa` and `code-critic` may call `bash`, so they can run their gates.
#[test]
fn qa_and_critic_can_run_their_gates() {
    for name in ["qa", "code-critic"] {
        let cfg = crate::agents::resolve_agent(Path::new(NO_DISK_AGENTS_DIR), name)
            .unwrap_or_else(|e| panic!("'{name}' does not resolve: {e}"));
        let allowed = cfg.tools.and_then(|t| t.allowed);
        assert!(
            allowed
                .as_ref()
                .is_none_or(|tools| tools.iter().any(|t| t == "bash")),
            "'{name}' cannot call bash: {allowed:?}"
        );
    }
}

/// A4: the `pm` prompt holds trusty-mpm's circuit-breaker table, once.
#[test]
fn pm_card_carries_the_mpm_circuit_breakers() {
    let pm = prompt_of("pm");
    assert_eq!(pm.matches("| 1 | Source Impl |").count(), 1);
}

/// AC14: the PM prompt carries trusty-mpm's output style, read from the
/// file `tm` deploys: its whole trimmed body appears exactly once, and its
/// frontmatter does not (#12707).
#[test]
fn pm_prompt_carries_the_mpm_output_style_once() {
    let raw = std::fs::read_to_string(
        repo_root()
            .join("content")
            .join(super::content::MPM_OUTPUT_STYLE_PATH),
    )
    .expect("trusty-mpm output style");
    assert!(raw.contains("keep-coding-instructions"), "fixture premise");
    let (front, body) = raw
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .expect("a closed frontmatter block");
    let body = body.trim();
    assert!(!body.is_empty(), "a non-empty style body");
    let pm = prompt_of("pm");
    assert_eq!(pm.matches(body).count(), 1, "the whole style body, once");
    assert!(
        !pm.contains("keep-coding-instructions"),
        "the style's frontmatter must not reach the prompt: {front}"
    );
}

/// A4: every authored block of trusty-mpm's PM manifest is in the `pm` prompt.
#[test]
fn pm_card_holds_every_authored_section_file() {
    let instructions = repo_root().join("content/instructions");
    let manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(instructions.join("pm-instruction-package.json"))
            .expect("manifest"),
    )
    .expect("manifest parses");
    let pm = prompt_of("pm");
    let mut checked = 0;
    for block in manifest["blocks"].as_array().expect("blocks") {
        let body = &block["body"];
        let text = match body["kind"].as_str() {
            Some("file") => std::fs::read_to_string(
                instructions.join(body["path"].as_str().expect("file path")),
            )
            .expect("section file"),
            Some("text") => body["text"].as_str().expect("text").to_owned(),
            _ => continue,
        };
        assert!(pm.contains(text.trim()), "pm lacks block {body}");
        checked += 1;
    }
    assert!(checked > 10, "the manifest names its authored blocks");
}

/// The repo's own project skills directory.
fn repo_skills_dir() -> PathBuf {
    repo_root().join(".claude/skills")
}

/// S1 and S2: in trusty-tools, the catalog holds trusty-mpm's workflow
/// skills, the project's `cargo-commands`, and the default
/// `verification-before-completion`.
#[test]
fn skill_catalog_carries_the_mpm_workflow_skills() {
    let names: Vec<String> = crate::skills::discover_skill_metadata(&repo_skills_dir())
        .into_iter()
        .map(|m| m.name)
        .collect();
    for wanted in [
        "tm-workflow",
        "tm-ticketing",
        "tm-delegation-patterns",
        "git-workflow",
        "cargo-commands",
        "verification-before-completion",
    ] {
        assert!(names.iter().any(|n| n == wanted), "catalog lacks {wanted}");
    }
}

/// S3: `use_skill` resolves `cargo-commands` and every skill a shared body or
/// the `pm` prompt invokes as `Skill(skill="<name>")`. A `<...>` placeholder
/// inside the quotes is template text and is not counted (#12707).
#[test]
fn every_skill_a_shared_body_invokes_resolves() {
    use crate::tools::traits::SkillResolver;
    let resolver = crate::skills::FsSkillResolver::new(repo_skills_dir());
    let mut texts: Vec<String> = mpm_roster().into_iter().map(|(_, md)| md).collect();
    texts.push(prompt_of("pm"));
    let mut names = vec!["cargo-commands".to_owned()];
    for text in &texts {
        for rest in text.split("Skill(skill=\"").skip(1) {
            // #12707: `Skill(skill="<name>")` is template text, not a skill.
            if let Some((name, _)) = rest.split_once('"')
                && !(name.starts_with('<') && name.ends_with('>'))
            {
                names.push(name.to_owned());
            }
        }
    }
    names.sort();
    names.dedup();
    let unresolved: Vec<&String> = names
        .iter()
        .filter(|n| resolver.resolve(n).is_none())
        .collect();
    assert!(
        unresolved.is_empty(),
        "use_skill cannot load {unresolved:?}"
    );
}
