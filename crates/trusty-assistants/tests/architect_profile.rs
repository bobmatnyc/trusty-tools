//! Exercise the packaged files and the actual Python chat adapter together.
//! The Python wrapper uses tomllib and requires Python 3.11 or later.

#[test]
fn packaged_skills_and_advisory_identity_load() {
    use trusty_assistants::{ask::skills::Skills, assistants::AssistantHomeConfig};

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/architect");
    let skills = Skills::load_dir(&root.join("skills"));
    assert!(skills.disabled.is_empty(), "{:?}", skills.disabled);
    assert_eq!(skills.loaded.len(), 4);
    let config: AssistantHomeConfig =
        toml::from_str(include_str!("../assets/architect/config.toml"))
            .expect("packaged Architect assistant config");
    assert_eq!(config.id, "architect");
    assert_eq!(config.architect.authority.as_deref(), Some("advisory"));
}

#[cfg(unix)]
#[test]
fn architect_profile_contract() -> std::io::Result<()> {
    let status = std::process::Command::new("python3")
        .args(["-B", "tests/architect_profile.py"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("TA_TEST_BIN", env!("CARGO_BIN_EXE_ta"))
        .status()?;
    assert!(status.success(), "Architect profile checks failed");
    Ok(())
}
