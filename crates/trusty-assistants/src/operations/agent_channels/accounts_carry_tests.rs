//! A bindings save keeps the owner's accounts table (#12453 M25).
//!
//! Why: the UI and the `channel` tool save the whole binding list. Written
//! back as a bare array, that save would delete every account the owner bound
//! by hand, with no conflict and nothing logged.
//! Test: this module IS the test.

use super::*;

#[tokio::test]
async fn a_bindings_save_keeps_the_accounts_table() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("fixture.toml"), "[agent]\nname='fixture'\n").expect("manifest");
    let path = dir.path().join("fixture.channels.json");
    let accounts = json!([{"provider":"gworkspace","identity":"fixture-mail"}]);
    std::fs::write(
        &path,
        json!({
            "bindings":[{"id":"team","name":"Team","provider":"slack","target":"C123456",
                         "enabled":true,"send_enabled":true}],
            "accounts":accounts,
        })
        .to_string(),
    )
    .expect("channels");
    let dirs = vec![dir.path().to_path_buf()];

    let (_, raw, visible) = load_at_with(&dirs, "fixture", &[]).await.expect("load");
    assert_eq!(
        visible.len(),
        1,
        "the tabled file's bindings load as before"
    );
    write_at(
        &dirs,
        "fixture",
        Update {
            revision: revision(&raw),
            bindings: visible,
        },
    )
    .await
    .expect("whole-list save");

    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read back")).expect("parse");
    assert_eq!(
        saved["accounts"], accounts,
        "the accounts table survived the save"
    );
    assert_eq!(saved["bindings"].as_array().map(Vec::len), Some(1));
}
