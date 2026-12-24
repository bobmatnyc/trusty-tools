//! #12441 AC3: the `trusty-tools` Architect skill indexes every workspace package.
//!
//! Why: the skill's `## Index` is how the Architect finds the one section that
//! answers a question about a crate. A crate added to the workspace without an
//! index row is invisible to the Architect, and nothing else notices.
//! What: reads the shipped `trusty-tools` text from the checkout's content,
//! parses each `` - `<package>`: ... "<Section>". `` row of `## Index`, and
//! compares the names with `cargo metadata --no-deps`. Each row must point at
//! exactly one quoted section that exists once as a `## <Section>` heading.
//! Test: this is the test module.

use std::collections::BTreeSet;

use crate::core::build_lease::stale_guard::workspace_packages;
use crate::core::project_skill_tier::architect_seed::test_support::shipped_text;

/// What the index check found; every field empty means the index is complete.
#[derive(Debug, Default, PartialEq, Eq)]
struct IndexGaps {
    /// Workspace packages with no index row.
    missing: Vec<String>,
    /// Index rows naming no workspace package.
    extra: Vec<String>,
    /// Packages with more than one index row.
    duplicated: Vec<String>,
    /// `<package>: <why>` for a row whose target is not exactly one section.
    bad_targets: Vec<String>,
}

/// The `## Index` section of `skill`, up to the next `## ` heading.
fn index_section(skill: &str) -> &str {
    let start = skill
        .find("\n## Index\n")
        .expect("the skill has a ## Index");
    let body = &skill[start + "\n## Index\n".len()..];
    body.find("\n## ").map_or(body, |end| &body[..end])
}

/// Every `(package, quoted targets)` row of the index, in file order.
fn index_rows(skill: &str) -> Vec<(String, Vec<String>)> {
    index_section(skill)
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("- `")?;
            let (name, tail) = rest.split_once("`:")?;
            let targets = tail
                .split('"')
                .skip(1)
                .step_by(2)
                .map(str::to_owned)
                .collect();
            Some((name.to_owned(), targets))
        })
        .collect()
}

/// Compare the index of `skill` with `packages`.
fn index_gaps(skill: &str, packages: &[String]) -> IndexGaps {
    let rows = index_rows(skill);
    let wanted: BTreeSet<&str> = packages.iter().map(String::as_str).collect();
    let mut seen = BTreeSet::new();
    let mut gaps = IndexGaps::default();
    for (name, targets) in &rows {
        if !seen.insert(name.as_str()) {
            gaps.duplicated.push(name.clone());
        }
        if !wanted.contains(name.as_str()) {
            gaps.extra.push(name.clone());
        }
        match targets.as_slice() {
            [section] => {
                let heading = format!("\n## {section}\n");
                let count = skill.matches(heading.as_str()).count();
                if count != 1 {
                    gaps.bad_targets
                        .push(format!("{name}: \"{section}\" is {count} headings"));
                }
            }
            other => gaps
                .bad_targets
                .push(format!("{name}: {} quoted targets", other.len())),
        }
    }
    gaps.missing = wanted
        .iter()
        .filter(|name| !seen.contains(*name))
        .map(|name| (*name).to_owned())
        .collect();
    gaps
}

/// The workspace's package names, from `cargo metadata --no-deps`.
fn cargo_packages() -> Vec<String> {
    let root = trusty_common::test_harness::test_repo_root().expect("resolve the checkout");
    workspace_packages(&root).expect("cargo metadata --no-deps")
}

#[test]
fn the_trusty_tools_index_names_every_workspace_package() {
    let packages = cargo_packages();
    assert!(
        packages.iter().any(|name| name == "trusty-mpm"),
        "cargo metadata listed no trusty-mpm: {packages:?}"
    );
    let skill = shipped_text("trusty-tools");
    assert_eq!(index_gaps(&skill, &packages), IndexGaps::default());
    let count = format!("Crates ({} workspace packages):", packages.len());
    assert!(
        index_section(&skill).contains(&count),
        "the index header does not say `{count}`"
    );
}

#[test]
fn a_package_with_no_index_row_is_reported_missing() {
    // The check above must be able to fail: drop one real row and re-check.
    let packages = cargo_packages();
    let skill = shipped_text("trusty-tools");
    let row = skill
        .lines()
        .find(|line| line.starts_with("- `trusty-search`:"))
        .expect("the index has a trusty-search row");
    let without = skill.replacen(&format!("{row}\n"), "", 1);
    let gaps = index_gaps(&without, &packages);
    assert_eq!(gaps.missing, vec!["trusty-search".to_owned()], "{gaps:?}");
}

#[test]
fn a_row_must_point_at_exactly_one_existing_section() {
    let skill = "x\n## Index\n\n- `a`: one. \"A\".\n- `b`: none.\n- `c`: gone. \"Gone\".\n- `a`: again. \"A\".\n\n## A\n";
    let packages = vec![
        "a".to_owned(),
        "b".to_owned(),
        "c".to_owned(),
        "d".to_owned(),
    ];
    let gaps = index_gaps(skill, &packages);
    assert_eq!(gaps.missing, vec!["d".to_owned()]);
    assert_eq!(gaps.duplicated, vec!["a".to_owned()]);
    assert!(gaps.extra.is_empty(), "{gaps:?}");
    assert_eq!(
        gaps.bad_targets,
        vec![
            "b: 0 quoted targets".to_owned(),
            "c: \"Gone\" is 0 headings".to_owned()
        ]
    );
}
