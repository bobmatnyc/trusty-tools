//! The trusty-architect binary list, held in three places, agrees (#12265).
//!
//! Why: three lists name the binaries a trusty-architect install places —
//! the crate's `[[bin]]` targets (what `cargo install` writes), release.yml's
//! `ARCHITECT_BINS` (what the release archive holds), and trusty-common's
//! `CRATE_BINARIES` row (what `tctl` keeps from an archive and signs). A bin
//! added to the crate and not to the others is built and never shipped; a
//! release list that drifts from the table is placed without a warning only
//! for the names they share. #5972 is the same drift between release.yml and
//! a second table.
//! What: reads the crate's bin targets with `cargo metadata`, parses the
//! `ARCHITECT_BINS=( … )` array inside release.yml's trusty-architect block,
//! and compares both with `installed_binaries("trusty-architect")`: the same
//! set as the crate, the same order as release.yml (the first name is the
//! formula's test target and the installer's health-gate binary).
//! #12281: a fourth list, the installer's `SIGNABLE_BINARIES`, drifted once
//! (#12333); `every_architect_binary_is_signable` pins it to the crate too.
//! Test: `architect_binaries_match_src_bin_and_release_yml`,
//! `every_architect_binary_is_signable`.

use std::collections::BTreeSet;
use std::process::Command;

const CRATE: &str = "trusty-architect";

/// The `[[bin]]` target names of `trusty-architect`, auto-discovered ones included.
fn crate_bins() -> BTreeSet<String> {
    let manifest = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../trusty-architect/Cargo.toml"
    );
    let out = Command::new(option_env!("CARGO").unwrap_or("cargo"))
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .args(["--manifest-path", manifest])
        .output()
        .expect("run cargo metadata");
    assert!(
        out.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).expect("metadata JSON");
    let package = meta["packages"]
        .as_array()
        .expect("packages array")
        .iter()
        .find(|p| p["name"] == CRATE)
        .expect("trusty-architect package");
    package["targets"]
        .as_array()
        .expect("targets array")
        .iter()
        .filter(|t| {
            t["kind"]
                .as_array()
                .is_some_and(|k| k.iter().any(|k| k == "bin"))
        })
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect()
}

/// The names inside `ARCHITECT_BINS=( … )` in release.yml's trusty-architect block.
fn release_yml_bins() -> Vec<String> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../.github/workflows/release.yml"
    );
    let text = std::fs::read_to_string(path).expect("read release.yml");
    let anchor = format!(r#"elif [[ "$CRATE" == "{CRATE}" ]]; then"#);
    let block = text
        .split_once(anchor.as_str())
        .map(|(_, rest)| rest)
        .expect("release.yml has a trusty-architect config block");
    let array = block
        .split_once("ARCHITECT_BINS=(")
        .and_then(|(_, rest)| rest.split_once(')'))
        .map(|(inside, _)| inside)
        .expect("the trusty-architect block defines ARCHITECT_BINS=( … )");
    array.split_whitespace().map(str::to_owned).collect()
}

#[test]
fn architect_binaries_match_src_bin_and_release_yml() {
    let table = trusty_common::bin_resolve::installed_binaries(CRATE);
    let crate_set = crate_bins();
    assert!(
        crate_set.contains("trusty-architect-sched") && crate_set.contains("trusty-architect-il"),
        "the crate must still build the two binaries #12265 ships first: {crate_set:?}"
    );
    let table_set: BTreeSet<String> = table.iter().cloned().collect();
    assert_eq!(
        table_set, crate_set,
        "trusty-common CRATE_BINARIES must list exactly trusty-architect's bins"
    );
    assert_eq!(
        table.len(),
        table_set.len(),
        "CRATE_BINARIES repeats a name"
    );
    assert_eq!(
        release_yml_bins(),
        table,
        "release.yml ARCHITECT_BINS must match CRATE_BINARIES, in order"
    );
    assert_eq!(
        table[0], "trusty-architect-sched",
        "the scheduler goes first"
    );
}

/// #12281: every crate bin is in the installer's trusty-architect signing set,
/// under its own `com.trusty.<bin>` identifier, and the set holds nothing else.
#[test]
fn every_architect_binary_is_signable() {
    use trusty_installer::commands::macos_signing::{
        binaries_for_set, codesign_identifier, ARCHITECT_SET,
    };
    let crate_set = crate_bins();
    let signed: BTreeSet<String> = binaries_for_set(ARCHITECT_SET)
        .into_iter()
        .map(str::to_owned)
        .collect();
    let missing: Vec<&String> = crate_set.difference(&signed).collect();
    assert!(
        missing.is_empty(),
        "SIGNABLE_BINARIES misses trusty-architect bins: {missing:?}"
    );
    assert_eq!(
        signed, crate_set,
        "the signing set names a bin the crate lacks"
    );
    for bin in &crate_set {
        assert_eq!(
            codesign_identifier(bin),
            format!("com.trusty.{bin}"),
            "{bin}"
        );
    }
}
