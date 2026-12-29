//! `plan`: refusals, skips, and what a plan says.

use std::os::unix::fs::{PermissionsExt, symlink};

use super::*;
use crate::host::VolumeKind;
use crate::{Method, Warning, plan};

fn volume(id: u64, kind: VolumeKind) -> Result<Volume, String> {
    Ok(Volume { id, kind })
}

#[test]
fn scope_refuses_a_relative_root() {
    assert_refused(Scope::new(["relative"]), "absolute");
}

#[test]
fn plan_refuses_a_source_that_escapes_by_symlink() {
    let tree = Tree::new(&[]);
    let outside = Tree::new(&[("secret.pdf", "x")]);
    symlink(&outside.root, tree.at("link")).unwrap();
    let rules = [by_extension("pdf", "Docs")];
    for job in [
        tree.job_between(&["link"], "", &rules),
        tree.job_between(&[""], "link", &rules),
    ] {
        let result = plan(&tree.scope(), &job);
        assert!(
            matches!(result, Err(FilerError::OutsideScope { .. })),
            "{result:?}"
        );
    }
}

#[test]
fn a_destination_folder_that_is_a_symlink_is_taken() {
    let tree = Tree::new(&[("a.pdf", "x")]);
    let outside = Tree::new(&[]);
    symlink(&outside.root, tree.at("Docs")).unwrap();
    let plan = tree.plan(&[by_extension("pdf", "Docs")]);
    assert!(plan.is_empty());
    let by = tree.at("Docs");
    assert_eq!(
        tree.reason(&plan, "a.pdf"),
        Some(&SkipReason::DestinationTaken { by })
    );
}

#[test]
fn a_check_without_an_answer_refuses_the_plan() {
    let tree = Tree::new(&[("in/deep/a.pdf", "x"), ("out/b", "")]);
    let job = tree.job_between(&["in"], "out", &[by_extension("pdf", "Docs")]);
    for place in ["in", "out"] {
        let host = Fake {
            volumes: vec![(tree.at(place), Err("no answer".into()))],
            ..Fake::default()
        };
        assert_refused(plan_on(&host, &tree.scope(), &job), "volume check failed");
        let host = Fake {
            cloud_error: Some(tree.at(place)),
            ..Fake::default()
        };
        assert_refused(plan_on(&host, &tree.scope(), &job), "cloud check failed");
    }
}

#[test]
fn an_unreadable_subfolder_is_skipped_and_the_rest_planned() {
    let tree = Tree::new(&[("a.pdf", "x"), ("shut/b.pdf", "y")]);
    let rules = [by_extension("pdf", "Docs")];
    let set = |mode| {
        std::fs::set_permissions(tree.at("shut"), PermissionsExt::from_mode(mode)).unwrap();
    };
    set(0o000);
    let whole = plan_on(&Fake::default(), &tree.scope(), &tree.job(&rules));
    let named = plan_on(
        &Fake::default(),
        &tree.scope(),
        &tree.job_between(&["shut"], "", &rules),
    );
    set(0o755);
    assert!(named.is_err(), "a folder the user named: {named:?}");

    // The same for a volume or cloud check without an answer.
    let volume = Fake {
        volumes: vec![(tree.at("shut"), Err("no answer".into()))],
        ..Fake::default()
    };
    let cloud = Fake {
        cloud_error: Some(tree.at("shut")),
        ..Fake::default()
    };
    let mut plans = vec![whole.unwrap()];
    for host in [volume, cloud] {
        plans.push(plan_on(&host, &tree.scope(), &tree.job(&rules)).unwrap());
    }
    for plan in plans {
        assert_eq!(moves(&tree, &plan), [pair("a.pdf", "Docs/a.pdf")]);
        assert!(matches!(
            tree.reason(&plan, "shut"),
            Some(SkipReason::Unreadable { .. })
        ));
    }
}

#[test]
fn unusable_and_other_volumes_are_refused() {
    let tree = Tree::new(&[("in/a.pdf", "x"), ("out/b", "")]);
    let job = tree.job_between(&["in"], "out", &[by_extension("pdf", "Docs")]);
    for (answer, part) in [
        (
            volume(1, VolumeKind::Refused("a network volume".into())),
            "network",
        ),
        (volume(u64::MAX, VolumeKind::Usable), "another volume"),
    ] {
        let host = Fake {
            volumes: vec![(tree.at("in"), answer)],
            ..Fake::default()
        };
        assert_refused(plan_on(&host, &tree.scope(), &job), part);
    }
}

#[test]
fn a_cloud_edge_is_refused_and_a_move_inside_is_warned_about() {
    let tree = Tree::new(&[("cloud/in/a.pdf", "x"), ("local/b.pdf", "y")]);
    let rules = [by_extension("pdf", "Docs")];
    let host = Fake {
        cloud: vec![tree.at("cloud")],
        ..Fake::default()
    };
    let scope = tree.scope();
    for (from, to) in [("cloud", "local"), ("local", "cloud")] {
        let job = tree.job_between(&[from], to, &rules);
        assert_refused(plan_on(&host, &scope, &job), "cloud-synced");
    }

    let inside = tree.job_between(&["cloud/in"], "cloud", &rules);
    let plan = plan_on(&host, &scope, &inside).unwrap();
    assert_eq!(
        moves(&tree, &plan),
        [pair("cloud/in/a.pdf", "cloud/Docs/a.pdf")]
    );
    let root = tree.at("cloud");
    assert_eq!(plan.warnings, [Warning::CloudSynced { root }]);

    // A synced folder below a local source is not entered.
    let plan = plan_on(&host, &scope, &tree.job(&rules)).unwrap();
    assert_eq!(moves(&tree, &plan), [pair("local/b.pdf", "Docs/b.pdf")]);
    assert_eq!(tree.reason(&plan, "cloud"), Some(&SkipReason::CloudEdge));
}

#[test]
fn a_dataless_file_is_skipped_and_never_read() {
    let tree = Tree::new(&[("a.pdf", "x"), ("far/b.pdf", "y")]);
    // Reading either would fail and give another reason.
    let set = |rel: &str, mode| {
        std::fs::set_permissions(tree.at(rel), PermissionsExt::from_mode(mode)).unwrap();
    };
    set("a.pdf", 0o000);
    set("far", 0o000);
    let host = Fake {
        dataless: vec![tree.at("a.pdf"), tree.at("far")],
        ..Fake::default()
    };
    let plan = plan_on(
        &host,
        &tree.scope(),
        &tree.job(&[by_extension("pdf", "Docs")]),
    );
    set("far", 0o755);
    let plan = plan.unwrap();
    assert!(plan.is_empty());
    assert_eq!(tree.reason(&plan, "a.pdf"), Some(&SkipReason::Dataless));
    assert_eq!(tree.reason(&plan, "far"), Some(&SkipReason::Dataless));
}

#[test]
fn protected_entries_are_skipped_with_a_reason() {
    let tree = Tree::new(&[
        ("Old.app/x.txt", ""),
        ("odd/Contents/Info.plist", ""),
        (".hidden.txt", ""),
        (".claude/skills/a/SKILL.md", ""),
        ("ReadMe.txt", ""),
        ("skill/skill.md", ""),
        ("skill/sub/x.txt", ""),
        ("readmeter.txt", ""),
    ]);
    symlink(tree.at("ReadMe.txt"), tree.at("link.txt")).unwrap();
    let plan = tree.plan(&[by_glob("**", "All")]);
    assert_eq!(
        moves(&tree, &plan),
        [pair("readmeter.txt", "All/readmeter.txt")]
    );
    for (rel, reason) in [
        ("Old.app", SkipReason::Package),
        ("odd", SkipReason::Package),
        (".hidden.txt", SkipReason::Hidden),
        (".claude", SkipReason::Hidden),
        ("ReadMe.txt", SkipReason::Readme),
        ("skill", SkipReason::SkillFolder),
        ("link.txt", SkipReason::Symlink),
    ] {
        assert_eq!(tree.reason(&plan, rel), Some(&reason), "{rel}");
    }
    assert_eq!(
        plan.skipped.len(),
        7,
        "nothing below a skipped folder is listed"
    );
}

#[test]
fn a_protected_folder_is_no_source_and_no_destination() {
    let tree = Tree::new(&[("a.pdf", ""), ("Docs/SKILL.md", ""), ("Old.app/b.pdf", "")]);
    let rules = [by_extension("pdf", "Docs")];
    let plan = tree.plan(&rules);
    assert!(plan.is_empty());
    assert!(matches!(
        tree.reason(&plan, "a.pdf"),
        Some(SkipReason::DestinationProtected { .. })
    ));
    for (dir, part) in [("Docs", "skill"), ("Old.app", "package")] {
        let job = tree.job_between(&[dir], "", &rules);
        assert_refused(plan_on(&Fake::default(), &tree.scope(), &job), part);
    }
}

#[test]
fn plan_writes_nothing() {
    let tree = Tree::new(&[("a.pdf", "x"), ("b.txt", "y")]);
    let before = tree.state();
    let plan = tree.plan(&[by_extension("pdf", "Docs/{year}")]);
    assert_eq!(plan.ops.len(), 3, "two folders and one file");
    assert_eq!(tree.reason(&plan, "b.txt"), Some(&SkipReason::NoRule));
    assert_eq!(tree.state(), before);
}

#[test]
fn a_move_carries_the_confidence_record() {
    let tree = Tree::new(&[("a.pdf", "abc")]);
    let plan = tree.plan(&[by_extension("pdf", "Docs/{year}"), by_glob("*", "Rest")]);
    let Some(Op::Move { stamp, why, .. }) = plan.ops.last() else {
        panic!("no move: {plan:?}");
    };
    // SHA-256 of "abc", FIPS 180-2.
    assert_eq!(
        stamp.sha256,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(why.claim, "\"a.pdf\" belongs in \"Docs/2026\"");
    assert_eq!(
        (why.method, why.score, why.margin),
        (Method::Rule, None, None)
    );
    assert_eq!(why.reasons.len(), 2);
    assert_eq!(why.runner_up.as_deref(), Some("rule 2: \"Rest\""));
    assert_eq!(why.missing.len(), 1);
    assert!(why.conflicting.is_empty());
    assert_eq!(why.checks.len(), 2, "the date and the order of the rules");
}

#[test]
fn one_plan_covers_several_sources_and_any_target_in_scope() {
    let tree = Tree::new(&[("one/a.pdf", ""), ("two/b.pdf", ""), ("three/x", "")]);
    let other = Tree::new(&[("c.pdf", "")]);
    let scope = Scope::new([&tree.root, &other.root]).unwrap();
    let mut job = tree.job_between(
        &["one", "two", "one"],
        "three",
        &[by_extension("pdf", "Docs")],
    );
    let Job::Organize(o) = &mut job;
    o.sources.push(other.root.clone());
    let plan = plan(&scope, &job).unwrap();
    let to: Vec<_> = plan
        .ops
        .iter()
        .filter_map(|op| match op {
            Op::Move { to, .. } => Some(to.clone()),
            Op::MakeDir { .. } => None,
        })
        .collect();
    let docs = tree.at("three/Docs");
    assert_eq!(
        to,
        [docs.join("a.pdf"), docs.join("b.pdf"), docs.join("c.pdf")]
    );
}

#[test]
fn equal_names_are_planned_once() {
    let tree = Tree::new(&[("a/X.pdf", "1"), ("b/x.pdf", "2"), ("docs/y", "")]);
    let plan = tree.plan(&[by_extension("pdf", "Docs")]);
    // The existing folder keeps its own name.
    assert_eq!(moves(&tree, &plan), [pair("a/X.pdf", "docs/X.pdf")]);
    assert!(matches!(
        tree.reason(&plan, "b/x.pdf"),
        Some(SkipReason::DestinationTaken { .. })
    ));
}

#[test]
fn plan_and_job_survive_json() {
    let tree = Tree::new(&[("a.pdf", "x"), ("b.txt", "y")]);
    let job = tree.job(&[by_extension("pdf", "Docs")]);
    let json = serde_json::to_string(&job).unwrap();
    assert_eq!(serde_json::from_str::<Job>(&json).unwrap(), job);
    let plan = tree.plan(&[by_extension("pdf", "Docs")]);
    let json = serde_json::to_string(&plan).unwrap();
    assert!(json.contains("\"format\":1"));
    assert_eq!(serde_json::from_str::<Plan>(&json).unwrap(), plan);
}

#[test]
fn cloud_folders_are_recognized_by_path() {
    let home = Tree::new(&[
        ("Library/Mobile Documents/com~apple~CloudDocs/Desktop/x", ""),
        ("Library/CloudStorage/Box/sub/x", ""),
        ("Desktop/sub/x", ""),
        ("Documents/x", ""),
    ]);
    for (dir, root) in [
        ("Desktop/sub", Some("Desktop")),
        (
            "Library/CloudStorage/Box/sub",
            Some("Library/CloudStorage/Box"),
        ),
        (
            "Library/Mobile Documents/com~apple~CloudDocs/Desktop",
            Some("Library/Mobile Documents/com~apple~CloudDocs"),
        ),
        ("Documents", None),
    ] {
        let found = Os.cloud_root(&home.at(dir)).unwrap();
        assert_eq!(found, root.map(|r| home.at(r)), "{dir}");
    }
}
