//! Parse tests for `tm skills` (#10184).

use clap::Parser as _;

use crate::cli::{Cli, Command, SkillSourceAction, SkillsAction};

fn skills(args: &[&str]) -> SkillsAction {
    let argv = ["tm", "skills"].iter().chain(args).copied();
    match Cli::try_parse_from(argv).unwrap().command {
        Some(Command::Skills { action }) => action,
        other => panic!("expected tm skills, got {other:?}"),
    }
}

#[test]
fn cli_parses_skills_source_add() {
    let action = skills(&[
        "source",
        "add",
        "https://github.com/org/skills.git",
        "--ref",
        "main",
        "--path",
        "skills",
    ]);
    let SkillsAction::Source {
        action:
            SkillSourceAction::Add {
                repo_url: url,
                name,
                git_ref,
                path,
            },
    } = action
    else {
        panic!("expected skills source add, got {action:?}");
    };
    assert_eq!(url, "https://github.com/org/skills.git");
    assert_eq!(name, None);
    assert_eq!(git_ref.as_deref(), Some("main"));
    assert_eq!(path.as_deref(), Some("skills"));
}

#[test]
fn cli_parses_skills_sync() {
    assert!(matches!(skills(&["sync"]), SkillsAction::Sync));
    assert!(matches!(
        skills(&["source", "remove", "team"]),
        SkillsAction::Source {
            action: SkillSourceAction::Remove { .. }
        }
    ));
}
