//! Vault preview and scoped apply (#14103, design §2.9, §2.9.1) against the
//! fake `op` shim. No test touches a live vault or a real secret.
//!
//! Test: itself.

use tempfile::TempDir;

use super::OnePasswordBackend;
use super::shim::OpShim;
use crate::api::methods::{
    ApplyResult, VaultApplyRequest, VaultPreviewResponse, VaultStatus, vault_reason as code,
};
use crate::api::{SecretKey, VaultName};

const ACCOUNT: &str = "acct14103";

fn vault(name: &str) -> VaultName {
    VaultName::new(name).unwrap()
}

fn key(name: &str) -> SecretKey {
    SecretKey::new(name).unwrap()
}

/// A shim and a backend over it, pinned to [`ACCOUNT`] unless `pinned` is false.
fn fx(pinned: bool) -> (OpShim, TempDir, OnePasswordBackend) {
    let shim = OpShim::new();
    let tmp = TempDir::new().unwrap();
    let mut settings = shim.settings(&tmp.path().join("tmp"));
    if pinned {
        settings.account = Some(ACCOUNT.to_string());
    }
    let backend = OnePasswordBackend::new(settings);
    (shim, tmp, backend)
}

/// `names` as preview input with no indexed keys.
fn scope(names: &[&str]) -> Vec<(VaultName, Vec<SecretKey>)> {
    names.iter().map(|n| (vault(n), Vec::new())).collect()
}

/// `(status, reason, count)` of the row for `name`.
fn row_of(preview: &VaultPreviewResponse, name: &str) -> (VaultStatus, Option<String>, usize) {
    let row = preview
        .rows
        .iter()
        .find(|r| r.vault.as_str() == name)
        .unwrap_or_else(|| panic!("no row {name}"));
    (row.status, row.reason_code.clone(), row.item_count)
}

/// Every call the shim saw is one of the three metadata or create calls.
fn only_allowed_calls(shim: &OpShim) {
    for line in shim.calls().lines() {
        let bare = line.strip_prefix("--account acct14103 ").unwrap_or(line);
        let allowed = bare == "vault list --format json"
            || (bare.starts_with("item list --vault ") && bare.ends_with(" --format json"))
            || bare.starts_with("vault create trusty/");
        assert!(allowed, "a call outside the vault slice: {line}");
    }
}

/// Why: AC3 and design §2.9 — each status and each ambiguity kind, with
/// names, counts and codes only.
/// Test: itself.
#[test]
fn vault_preview_reports_each_status_and_reason() {
    let (shim, _tmp, backend) = fx(true);
    shim.seed_vault("v1", "trusty/acme/web", "USER_CREATED");
    shim.seed_vault("v2", "trusty/acme/dup", "USER_CREATED");
    shim.seed_vault("v3", "trusty/acme/dup", "USER_CREATED");
    shim.seed_vault("v4", "trusty/Acme/variant", "USER_CREATED");
    shim.seed_vault("v5", "trusty/acme/shared", "EVERYONE");
    shim.seed_vault("v6", "trusty/acme/coll", "USER_CREATED");
    shim.seed_vault("v7", "trusty/acme/foreign", "USER_CREATED");
    shim.seed("i1", "A", "value-a-14103", "PASSWORD");
    shim.seed("i2", "DUP", "value-b-14103", "PASSWORD");
    shim.seed("i3", "DUP", "value-c-14103", "PASSWORD");
    shim.seed("i4", "LOGINKEY", "value-d-14103", "LOGIN");
    let mut vaults = scope(&[
        "trusty/acme/web",
        "trusty/acme/missing",
        "trusty/acme/dup",
        "trusty/acme/variant",
        "trusty/acme/shared",
    ]);
    vaults.push((vault("trusty/acme/coll"), vec![key("DUP")]));
    vaults.push((vault("trusty/acme/foreign"), vec![key("LOGINKEY")]));

    let preview = backend.preview("both", &vaults);
    let reason = |c: &str| Some(c.to_string());
    let expect = [
        ("trusty/acme/web", (VaultStatus::Present, None, 4)),
        ("trusty/acme/missing", (VaultStatus::Missing, None, 0)),
        (
            "trusty/acme/dup",
            (VaultStatus::Ambiguous, reason(code::SEVERAL_VAULTS), 0),
        ),
        (
            "trusty/acme/variant",
            (VaultStatus::Ambiguous, reason(code::NAME_VARIANT), 0),
        ),
        (
            "trusty/acme/shared",
            (VaultStatus::Ambiguous, reason(code::SHARED_VAULT), 0),
        ),
        (
            "trusty/acme/coll",
            (VaultStatus::Ambiguous, reason(code::TITLE_COLLISION), 4),
        ),
        (
            "trusty/acme/foreign",
            (VaultStatus::Ambiguous, reason(code::FOREIGN_CATEGORY), 4),
        ),
    ];
    for (name, want) in expect {
        assert_eq!(row_of(&preview, name), want, "{name}");
    }
    assert_eq!(preview.preview_id.len(), 64);
    assert!(preview.preview_id.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(backend.preview("both", &vaults), preview, "not stable");
    assert_ne!(
        backend.preview("group", &vaults).preview_id,
        preview.preview_id
    );
    let wire = serde_json::to_string(&preview).unwrap();
    for leak in ["value-", "DUP", "LOGINKEY", "v1", "v6"] {
        assert!(!wire.contains(leak), "{leak} reached the preview: {wire}");
    }
}

/// Why: AC3 and design §4 issue 5 AC3 — a locked `op` is `unknown`, never
/// `missing`; an empty account is `missing`.
/// Test: itself.
#[test]
fn vault_preview_of_a_locked_op_is_unknown_never_missing() {
    let (shim, _tmp, backend) = fx(true);
    shim.fail("vault-list", "[ERROR] You are not currently signed in.");
    let preview = backend.preview("both", &scope(&["trusty/acme/web", "trusty/acme"]));
    for row in &preview.rows {
        assert_eq!(row.status, VaultStatus::Unknown, "{row:?}");
        assert_eq!(row.reason_code.as_deref(), Some(code::ACCESS_UNCLEAR));
    }

    let (_shim, _tmp, backend) = fx(true);
    let preview = backend.preview("both", &scope(&["trusty/acme/web"]));
    assert_eq!(preview.rows[0].status, VaultStatus::Missing);
}

/// Why: #14103 — an `op vault list` that exits 0 with output that is
/// empty, malformed, or not a JSON array is `unknown` (`access_unclear`),
/// never `missing`; only a well-formed `[]` means zero vaults.
/// Red while empty output read as `[]`.
/// Test: itself.
#[test]
fn vault_preview_of_empty_or_malformed_vault_list_output_is_unknown() {
    for output in ["", "  \n", "not json", "{\"id\":\"v1\"}", "null", "[1]"] {
        let (shim, _tmp, backend) = fx(true);
        shim.answer("vault-list", output);
        let preview = backend.preview("both", &scope(&["trusty/acme/web", "trusty/acme"]));
        for row in &preview.rows {
            assert_eq!(row.status, VaultStatus::Unknown, "{output:?}: {row:?}");
            assert_eq!(
                row.reason_code.as_deref(),
                Some(code::ACCESS_UNCLEAR),
                "{output:?}"
            );
        }
    }
    let (shim, _tmp, backend) = fx(true);
    shim.answer("vault-list", "[]\n");
    let preview = backend.preview("both", &scope(&["trusty/acme/web"]));
    assert_eq!(preview.rows[0].status, VaultStatus::Missing);
}

/// Why: #14103 — blank or malformed `op item list` output with exit 0 gave
/// the vault a count of 0 and hid its title collisions; it is `unknown`
/// (`access_unclear`). Only `[]` is a vault with no items.
/// Test: itself.
#[test]
fn vault_preview_of_a_blank_or_malformed_item_list_is_unknown() {
    let mut vaults = scope(&[]);
    vaults.push((vault("trusty/acme/web"), vec![key("DUP")]));
    for output in ["", "  \n", "not json", "{}", "null"] {
        let (shim, _tmp, backend) = fx(true);
        shim.seed_vault("v1", "trusty/acme/web", "USER_CREATED");
        shim.answer("list", output);
        let preview = backend.preview("both", &vaults);
        assert_eq!(
            row_of(&preview, "trusty/acme/web"),
            (
                VaultStatus::Unknown,
                Some(code::ACCESS_UNCLEAR.to_string()),
                0
            ),
            "{output:?}"
        );
    }
    let (shim, _tmp, backend) = fx(true);
    shim.seed_vault("v1", "trusty/acme/web", "USER_CREATED");
    shim.answer("list", "[]\n");
    assert_eq!(
        row_of(&backend.preview("both", &vaults), "trusty/acme/web"),
        (VaultStatus::Present, None, 0)
    );
}

/// Why: #14103 — an apply whose fresh `op vault list` is empty output
/// aborts before any create (`access_unclear`), so it cannot make a
/// duplicate of a vault the listing failed to show.
/// Red while empty output read as `[]` and every row was `missing`.
/// Test: itself.
#[test]
fn vault_apply_on_empty_vault_list_output_creates_nothing() {
    let (shim, _tmp, backend) = fx(true);
    shim.answer("vault-list", "");
    let vaults = scope(&["trusty/acme/web"]);
    let preview = backend.preview("both", &vaults);
    let request = VaultApplyRequest::new(None, preview.preview_id, vec![vault("trusty/acme/web")]);
    let applied = backend.apply("both", &vaults, &request);
    assert_eq!(applied.rows.len(), 1);
    assert_eq!(applied.rows[0].result, ApplyResult::NotCreated);
    assert_eq!(
        applied.rows[0].reason.as_deref(),
        Some(code::ACCESS_UNCLEAR)
    );
    assert!(!shim.calls().contains("vault create"), "{}", shim.calls());
    assert!(shim.vault_names().is_empty());
}

/// Why: design §2.9 — the preview is read-only: only `op vault list` and
/// `op item list`; never a read, an item get, a create, edit or delete.
/// Test: itself.
#[test]
fn vault_preview_runs_only_list_calls() {
    let (shim, _tmp, backend) = fx(true);
    shim.seed_vault("v1", "trusty/acme/web", "USER_CREATED");
    shim.seed("i1", "A", "value-a-14103", "PASSWORD");
    backend.preview("both", &scope(&["trusty/acme/web", "trusty/acme"]));
    let calls = shim.calls();
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        [
            "--account acct14103 vault list --format json",
            "--account acct14103 item list --vault v1 --format json",
        ]
    );
    assert!(!calls.contains("create") && !calls.contains("read"));
}

/// Why: AC3 and design §2.9.1 — the apply creates exactly the selected
/// missing rows, with only the name and the pinned account in argv, and
/// verifies each by a fresh listing.
/// Test: itself.
#[test]
fn vault_apply_creates_only_the_selected_missing_rows() {
    let (shim, _tmp, backend) = fx(true);
    let vaults = scope(&["trusty/acme/one", "trusty/acme/two", "trusty/acme/three"]);
    let preview = backend.preview("both", &vaults);
    let selected = vec![vault("trusty/acme/one"), vault("trusty/acme/three")];
    let request = VaultApplyRequest::new(None, preview.preview_id.clone(), selected);
    let applied = backend.apply("both", &vaults, &request);
    let results: Vec<_> = applied.rows.iter().map(|r| r.result).collect();
    assert_eq!(results, [ApplyResult::Created, ApplyResult::Created]);
    assert_eq!(shim.vault_names(), ["trusty/acme/one", "trusty/acme/three"]);
    let creates: Vec<String> = shim
        .calls()
        .lines()
        .filter(|l| l.contains("vault create"))
        .map(str::to_string)
        .collect();
    assert_eq!(
        creates,
        [
            "--account acct14103 vault create trusty/acme/one",
            "--account acct14103 vault create trusty/acme/three",
        ]
    );
    only_allowed_calls(&shim);
}

/// Why: AC3 and design §2.9.1 step 3 — any stop reason, on any selected
/// row, aborts the whole apply before the first create.
/// Test: itself.
#[test]
fn vault_apply_stops_before_any_create_on_each_stop_reason() {
    type Setup = fn(&OpShim);
    let none: Setup = |_| {};
    let cases: [(&str, bool, Setup, Setup, &str); 10] = [
        // Stale: a vault appears between the preview and the apply.
        (
            "trusty/acme/new",
            true,
            none,
            |s| s.seed_vault("x", "trusty/acme/new", "USER_CREATED"),
            code::STALE_PREVIEW,
        ),
        (
            "trusty/acme/elsewhere",
            true,
            none,
            none,
            code::NOT_IN_PREVIEW,
        ),
        (
            "trusty/acme/here",
            true,
            |s| s.seed_vault("h", "trusty/acme/here", "USER_CREATED"),
            none,
            code::NOT_MISSING,
        ),
        (
            "trusty/acme/dup",
            true,
            |s| {
                s.seed_vault("d1", "trusty/acme/dup", "USER_CREATED");
                s.seed_vault("d2", "trusty/acme/dup", "USER_CREATED");
            },
            none,
            code::SEVERAL_VAULTS,
        ),
        (
            "trusty/acme/shared",
            true,
            |s| s.seed_vault("s", "trusty/acme/shared", "EVERYONE"),
            none,
            code::SHARED_VAULT,
        ),
        (
            "trusty/acme/variant",
            true,
            |s| s.seed_vault("v", "trusty/Acme/variant", "USER_CREATED"),
            none,
            code::NAME_VARIANT,
        ),
        (
            "trusty/acme/coll",
            true,
            |s| {
                s.seed_vault("c", "trusty/acme/coll", "USER_CREATED");
                s.seed("i1", "DUP", "value-a-14103", "PASSWORD");
                s.seed("i2", "DUP", "value-b-14103", "PASSWORD");
            },
            none,
            code::TITLE_COLLISION,
        ),
        (
            "trusty/acme/foreign",
            true,
            |s| {
                s.seed_vault("f", "trusty/acme/foreign", "USER_CREATED");
                s.seed("i1", "LOGINKEY", "value-c-14103", "LOGIN");
            },
            none,
            code::FOREIGN_CATEGORY,
        ),
        // No pinned account: which account would own the vault is unclear.
        ("trusty/acme/new", false, none, none, code::ACCESS_UNCLEAR),
        // Locked at the apply's own re-preview.
        (
            "trusty/acme/new",
            true,
            none,
            |s| s.fail("vault-list", "[ERROR] session expired"),
            code::STALE_PREVIEW,
        ),
    ];
    for (selected, pinned, before, between, want) in cases {
        let (shim, _tmp, backend) = fx(pinned);
        before(&shim);
        let names = [
            "trusty/acme/new",
            "trusty/acme/here",
            "trusty/acme/dup",
            "trusty/acme/shared",
            "trusty/acme/variant",
            "trusty/acme/ok",
        ];
        let mut vaults = scope(&names);
        vaults.push((vault("trusty/acme/coll"), vec![key("DUP")]));
        vaults.push((vault("trusty/acme/foreign"), vec![key("LOGINKEY")]));
        let preview = backend.preview("both", &vaults);
        between(&shim);
        // A valid missing row rides along and must not be created either.
        let request = VaultApplyRequest::new(
            None,
            preview.preview_id,
            vec![vault("trusty/acme/ok"), vault(selected)],
        );
        let applied = backend.apply("both", &vaults, &request);
        assert!(
            !shim.calls().contains("vault create"),
            "{selected}: {}",
            shim.calls()
        );
        assert!(
            applied
                .rows
                .iter()
                .all(|r| r.result == ApplyResult::NotCreated),
            "{applied:?}"
        );
        assert_eq!(
            applied.rows[1].reason.as_deref(),
            Some(want),
            "{selected}: {applied:?}"
        );
        only_allowed_calls(&shim);
    }
}

/// Why: design §2.9.1 steps 5 and 6 — a failed create ends the apply with
/// the created rows reported and nothing rolled back; a create the listing
/// does not confirm is `unverified` and stops too.
/// Test: itself.
#[test]
fn vault_apply_create_failure_mid_list_reports_created_rows_and_stops() {
    let names = ["trusty/acme/a", "trusty/acme/b", "trusty/acme/c"];
    let (shim, _tmp, backend) = fx(true);
    shim.refuse_create("trusty/acme/b");
    let vaults = scope(&names);
    let preview = backend.preview("both", &vaults);
    let request = VaultApplyRequest::new(None, preview.preview_id, names.map(vault).to_vec());
    let applied = backend.apply("both", &vaults, &request);
    let got: Vec<_> = applied
        .rows
        .iter()
        .map(|r| (r.result, r.reason.as_deref()))
        .collect();
    assert_eq!(
        got,
        [
            (ApplyResult::Created, None),
            (ApplyResult::Failed, Some(code::CREATE_FAILED)),
            (ApplyResult::NotAttempted, None),
        ]
    );
    assert_eq!(
        shim.vault_names(),
        ["trusty/acme/a"],
        "a was rolled back or c created"
    );

    let (shim, _tmp, backend) = fx(true);
    shim.hide_created();
    let preview = backend.preview("both", &vaults);
    let request = VaultApplyRequest::new(None, preview.preview_id, names.map(vault).to_vec());
    let applied = backend.apply("both", &vaults, &request);
    let got: Vec<_> = applied.rows.iter().map(|r| r.result).collect();
    assert_eq!(
        got,
        [
            ApplyResult::Unverified,
            ApplyResult::NotAttempted,
            ApplyResult::NotAttempted
        ]
    );
    assert_eq!(shim.calls().matches("vault create").count(), 1);
    only_allowed_calls(&shim);
}
