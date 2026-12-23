//! Exercise the packaged files and the actual Python chat adapter together.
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
