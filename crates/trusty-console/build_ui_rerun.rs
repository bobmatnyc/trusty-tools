// The UI rerun directives, `include!`d by `build.rs` and by
// `tests/build_provenance.rs` (#13064).
//
// Why: any rerun directive switches cargo off its package fingerprint (the
// locked rev of a `cargo install --git`). The console's UI directives used to
// print on every build, so a later rev reused an earlier rev's run and
// `GET /health` named the older commit.
// What: `ui_rerun_lines` returns the directives for a developer checkout and
// nothing for a cargo-managed source. Requires `build_provenance.rs` to be
// included first (`is_cargo_managed_source`). Outside the canonical block
// that `scripts/check_buildrs_sync.sh` compares; same splice rules as
// `build_provenance.rs`: no `use` item, no inner doc comment.
// Test: `ui_rerun_lines_are_empty_for_a_cargo_managed_source`,
// `ui_rerun_lines_watch_the_ui_sources_in_a_developer_checkout`.

/// Every UI rerun directive `build.rs` prints in a developer checkout.
///
/// What: the two UI-build switches, then the sources of the six UI projects
/// (#6155 search, memory and analyze; #9067 Secrets; #11749 Trusty
/// Assistants), and this file.
const UI_RERUN_LINES: &[&str] = &[
    "cargo:rerun-if-env-changed=SKIP_UI_BUILD",
    "cargo:rerun-if-env-changed=FORCE_UI_BUILD",
    "cargo:rerun-if-changed=build_ui_rerun.rs",
    "cargo:rerun-if-changed=ui/package.json",
    "cargo:rerun-if-changed=ui/vite.config.js",
    "cargo:rerun-if-changed=ui/index.html",
    "cargo:rerun-if-changed=ui/src",
    "cargo:rerun-if-changed=ui-search/package.json",
    "cargo:rerun-if-changed=ui-search/vite.config.js",
    "cargo:rerun-if-changed=ui-search/index.html",
    "cargo:rerun-if-changed=ui-search/src",
    "cargo:rerun-if-changed=ui-memory/package.json",
    "cargo:rerun-if-changed=ui-memory/vite.config.js",
    "cargo:rerun-if-changed=ui-memory/index.html",
    "cargo:rerun-if-changed=ui-memory/src",
    "cargo:rerun-if-changed=ui-analyze/package.json",
    "cargo:rerun-if-changed=ui-analyze/vite.config.js",
    "cargo:rerun-if-changed=ui-analyze/index.html",
    "cargo:rerun-if-changed=ui-analyze/src",
    "cargo:rerun-if-changed=ui-secrets/package.json",
    "cargo:rerun-if-changed=ui-secrets/vite.config.js",
    "cargo:rerun-if-changed=ui-secrets/index.html",
    "cargo:rerun-if-changed=ui-secrets/src",
    "cargo:rerun-if-changed=ui-assistants/package.json",
    "cargo:rerun-if-changed=ui-assistants/vite.config.js",
    "cargo:rerun-if-changed=ui-assistants/index.html",
    "cargo:rerun-if-changed=ui-assistants/src",
];

/// The UI rerun directives for the package at `crate_root`.
///
/// Why (#13064, the #11733 rule): a cargo-managed source never changes in
/// place, so its only correct rerun trigger is the locked rev, which cargo
/// uses only when the script prints no rerun directive at all. Its UI bundles
/// are committed, so a `SKIP_UI_BUILD` or `FORCE_UI_BUILD` change there need
/// not rerun the script.
/// What: empty for a cargo-managed source (`is_cargo_managed_source`); every
/// line of `UI_RERUN_LINES` otherwise.
/// Test: `ui_rerun_lines_are_empty_for_a_cargo_managed_source`,
/// `ui_rerun_lines_watch_the_ui_sources_in_a_developer_checkout`.
fn ui_rerun_lines(crate_root: &std::path::Path) -> Vec<String> {
    if is_cargo_managed_source(crate_root) {
        return Vec::new();
    }
    UI_RERUN_LINES.iter().map(|line| line.to_string()).collect()
}
