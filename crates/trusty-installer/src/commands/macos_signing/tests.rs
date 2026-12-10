use super::*;

/// Why: Both signable sets must resolve to their documented binaries. The
/// `trusty-mpm` set MUST include `tm` (#2721) — omitting it left the primary
/// `tm` binary ad-hoc and the App-Data TCC prompt kept recurring. Order
/// matters: `trusty-mpm` first so it stays the guidance/prompt "primary".
/// What: Asserts `trusty-search` covers exactly search, embedderd and the
/// `trusty-embedderd-py` launcher (#9973), `trusty-mpm` covers `trusty-mpm`
/// then `tm`, in that order.
/// Test: This is the test.
#[test]
fn binaries_for_set_covers_search_and_mpm() {
    // #9973: three members since the launcher bin moved into trusty-search (#9468).
    assert_eq!(
        binaries_for_set(SEARCH_SET),
        vec!["trusty-search", "trusty-embedderd", "trusty-embedderd-py"]
    );
    assert_eq!(binaries_for_set(MPM_SET), vec!["trusty-mpm", "tm"]);
}

/// Why (#4277): `trusty-agents` is its own signable set, distinct from
/// `trusty-mpm` — see [`ASSISTANTS_SET`]'s doc for why it isn't folded in.
/// What: Asserts `ASSISTANTS_SET` resolves to exactly `["ta", "tagent"]`
/// (#11632: `ta`, plus the one-release `tagent` alias).
/// Test: This is the test.
#[test]
fn binaries_for_set_covers_agents() {
    assert_eq!(binaries_for_set(ASSISTANTS_SET), vec!["ta", "tagent"]);
}

/// Why: An unrecognised set name must not silently sign nothing without
/// signal — callers detect "unknown set" via an empty result.
/// What: Asserts a bogus name returns an empty `Vec`.
/// Test: This is the test.
#[test]
fn binaries_for_set_unknown_is_empty() {
    assert!(binaries_for_set("not-a-set").is_empty());
}

/// Why: Every signable binary name must map to a stable identifier
/// (contract for the codesign `--identifier` flag), matching the
/// `com.trusty.trusty-<binary>` scheme used by `plist_label.rs` and the
/// release-workflow docs (the pre-#2558 short-form identifiers were the
/// drift this module fixes).
/// What: Asserts all target binaries map to the expected IDs, including
/// the `tm` binary (`com.trusty.tm`, #2721) that shares the trusty-mpm set.
/// Test: This is the test.
#[test]
fn identifier_map_covers_all_signable_binaries() {
    assert_eq!(
        codesign_identifier("trusty-search"),
        "com.trusty.trusty-search"
    );
    assert_eq!(
        codesign_identifier("trusty-embedderd"),
        "com.trusty.trusty-embedderd"
    );
    assert_eq!(
        codesign_identifier("trusty-embedderd-py"),
        "com.trusty.trusty-embedderd-py"
    );
    assert_eq!(codesign_identifier("trusty-mpm"), "com.trusty.trusty-mpm");
    assert_eq!(codesign_identifier("tm"), "com.trusty.tm");
    assert_eq!(codesign_identifier("ta"), "com.trusty.ta");
    assert_eq!(codesign_identifier("tagent"), "com.trusty.tagent");
}

/// Why: PR #2657 review MEDIUM — with set membership and identifier now
/// derived from one table, this regression-guards that every binary
/// produced by `binaries_for_set` for EVERY known set has a real
/// (non-fallback) identifier, i.e. the two views of the table can never
/// silently disagree.
///
/// The set list used to be the hardcoded array `[SEARCH_SET, MPM_SET,
/// ASSISTANTS_SET]`, which made this vacuous for exactly the case it was meant to
/// catch: a set added to the table but not to the array was never iterated, so
/// the test passed without checking it. It now reads the set names out of
/// `SIGNABLE_BINARIES` itself, so a new row is covered the moment it lands.
///
/// What: For every distinct set name appearing in `SIGNABLE_BINARIES`, asserts
/// every member binary's identifier is not the `"com.trusty.unknown"` fallback.
/// Test: This is the test.
#[test]
fn every_set_member_has_a_real_identifier() {
    for set in declared_sets() {
        for binary in binaries_for_set(set) {
            assert_ne!(
                codesign_identifier(binary),
                "com.trusty.unknown",
                "{binary} in set {set} has no real identifier"
            );
        }
    }
}

/// Why (#9973): a signing set names the binaries `tctl` signs after an
/// install, while trusty-common's `installed_binaries` names the binaries the
/// install places. A binary in the second list and not the first stays ad-hoc
/// signed and loses its TCC grant on every reinstall (#2721). #9468 moved the
/// `trusty-embedderd-py` launcher into trusty-search and updated only the
/// install table.
/// What: For every set in `SIGNABLE_BINARIES` (each named after its crate),
/// asserts the set's members equal `installed_binaries(set)`, order ignored.
/// Test: This is the test.
#[test]
fn every_set_signs_every_binary_its_crate_installs() {
    for set in declared_sets() {
        let mut signed: Vec<String> = binaries_for_set(set)
            .into_iter()
            .map(str::to_owned)
            .collect();
        signed.sort();
        let mut installed = trusty_common::bin_resolve::installed_binaries(set);
        installed.sort();
        assert_eq!(
            signed, installed,
            "signing set {set} must cover exactly the binaries its crate installs"
        );
    }
}

/// Every distinct set name declared in `SIGNABLE_BINARIES`, in table order.
///
/// Why: Several guards below must cover EVERY set, and a hardcoded list is the
/// vacuity trap described on `every_set_member_has_a_real_identifier` — a set
/// the list forgets is a set nothing checks. Deriving the list from the table
/// makes forgetting impossible.
/// What: Walks `SIGNABLE_BINARIES`, collecting each set name the first time it
/// appears.
/// Test: Used by `every_set_member_has_a_real_identifier`,
/// `every_set_signs_every_binary_its_crate_installs`,
/// `every_declared_set_is_a_named_constant`,
/// `signing_persistence_tip_names_every_signable_set`,
/// `every_sign_target_arg_resolves_to_a_real_set`.
fn declared_sets() -> Vec<&'static str> {
    let mut sets: Vec<&'static str> = Vec::new();
    for (_, set, _) in SIGNABLE_BINARIES {
        if !sets.contains(set) {
            sets.push(set);
        }
    }
    sets
}

/// Why: A typo in a table row's set field (`"trusty-momery"`) silently creates
/// an extra "set" that no `tctl sign` target and no post-install hook can ever
/// name, so the binary is never signed and nothing reports it. Pinning the
/// declared sets against the exported constants catches that at compile-and-
/// test time rather than on someone's machine months later.
/// What: Asserts the distinct set names in `SIGNABLE_BINARIES` are exactly the
/// exported set constants, in table order.
/// Test: This is the test.
#[test]
fn every_declared_set_is_a_named_constant() {
    assert_eq!(
        declared_sets(),
        vec![
            SEARCH_SET,
            MPM_SET,
            ASSISTANTS_SET,
            MEMORY_SET,
            ANALYZE_SET,
            // #11587
            SECRETS_SET,
            BROWSER_SET,
            CONSOLE_SET,
            REVIEW_SET,
            INSTALLER_SET,
            // #12265
            ARCHITECT_SET,
        ]
    );
}

/// Why (owner ruling 2026-08-06): `cargo install --path crates/trusty-memory`
/// installs more than one binary and #2721 is the recorded lesson that signing
/// only the primary one leaves the rest ad-hoc while the prompt keeps
/// recurring. Order matters for the same reason it does for `MPM_SET`:
/// `first()` is the binary any guidance text names.
/// What: Asserts `MEMORY_SET` resolves to `trusty-memory` and
/// `trusty-memory-mcp-bridge` in that order, each with its canonical
/// `com.trusty.<binary>` identifier. #5329 dropped the third entry,
/// `trusty-bm25-daemon` — that binary is no longer built or installed.
/// Test: This is the test.
#[test]
fn binaries_for_set_covers_memory() {
    assert_eq!(
        binaries_for_set(MEMORY_SET),
        vec!["trusty-memory", "trusty-memory-mcp-bridge"]
    );
    assert_eq!(
        codesign_identifier("trusty-memory"),
        "com.trusty.trusty-memory"
    );
    assert_eq!(
        codesign_identifier("trusty-memory-mcp-bridge"),
        "com.trusty.trusty-memory-mcp-bridge"
    );
}

/// Why: `SignTargetArg` — not `binaries_for_set` — is the real gate on
/// `tctl sign <target>`: clap rejects any value the enum does not list before
/// `commands::sign::run` is ever called. A set added to `SIGNABLE_BINARIES`
/// without a matching variant is therefore signable in principle and
/// unreachable in practice, which is a silent no-op rather than an error.
/// A variant's `as_set_name()` is only HALF the CLI contract, and the half
/// that does not gate anything. What clap actually accepts on the command line
/// is the `#[value(name = …)]` attribute, and nothing forces the two to agree:
/// a variant whose attribute reads `"trusty-memroy"` while `as_set_name()`
/// returns `"trusty-memory"` passes a check that only reads the latter, yet
/// `tctl sign trusty-memory` is rejected by clap and `tctl sign trusty-memroy`
/// resolves to a set that exists. That is the same vacuity this test was added
/// to close, one level up — so both strings are pinned against each other.
///
/// What: For every `SignTargetArg` variant, asserts (a) its clap value name is
/// byte-identical to its `as_set_name()`, and (b) that name resolves to a
/// non-empty set; then asserts the variants and the table's declared sets are
/// the same collection, so neither side can carry an entry the other lacks.
/// Test: This is the test.
#[test]
fn every_sign_target_arg_resolves_to_a_real_set() {
    use crate::cli::SignTargetArg;
    use clap::ValueEnum;

    let mut from_cli: Vec<&'static str> = Vec::new();
    for variant in SignTargetArg::value_variants() {
        let set = variant.as_set_name();

        // (a) The string clap ACCEPTS must be the string we RESOLVE. Without
        // this, a typo'd `#[value(name = …)]` is invisible to every other
        // assertion here.
        let possible = variant
            .to_possible_value()
            .expect("every SignTargetArg variant must be a selectable clap value");
        assert_eq!(
            possible.get_name(),
            set,
            "SignTargetArg::{variant:?} accepts `{}` on the command line but resolves to set \
             `{set}` — `tctl sign {set}` would be rejected by clap",
            possible.get_name()
        );

        // (b) …and that string must name a set that has binaries.
        assert!(
            !binaries_for_set(set).is_empty(),
            "`tctl sign {set}` names a set with no binaries in SIGNABLE_BINARIES"
        );
        from_cli.push(set);
    }

    let mut declared = declared_sets();
    from_cli.sort_unstable();
    declared.sort_unstable();
    assert_eq!(
        from_cli, declared,
        "every SIGNABLE_BINARIES set needs a SignTargetArg variant and vice versa"
    );
}

/// Why: The tip names the valid `tctl sign` targets in prose, and prose goes
/// stale — it still said `<trusty-search|trusty-mpm>` long after #4277 shipped
/// `trusty-agents`. Checking it against the table turns a hand-maintained
/// string into one that cannot silently fall behind.
///
/// This parses the `<a|b|c>` group rather than asking whether the tip
/// `contains` each set name. A substring check passes spuriously on any
/// prefix-shaped name — a future `trusty-mem` set would be "found" inside the
/// existing `trusty-memory` — and it is blind in the other direction, saying
/// nothing when the tip advertises a target that is not a set at all.
///
/// What: Extracts the `<…>` group, splits it on `|`, and asserts the
/// advertised targets are exactly the sets declared in `SIGNABLE_BINARIES`.
/// Test: This is the test.
#[test]
fn signing_persistence_tip_names_every_signable_set() {
    let tip = signing_persistence_tip();
    let open = tip
        .find('<')
        .expect("the tip must list its targets in a `<a|b>` group");
    let close = open
        + tip[open..]
            .find('>')
            .expect("the tip's `<` must be closed by a `>`");

    let mut advertised: Vec<&str> = tip[open + 1..close].split('|').collect();
    let mut declared = declared_sets();
    advertised.sort_unstable();
    declared.sort_unstable();
    assert_eq!(
        advertised, declared,
        "signing_persistence_tip advertises {advertised:?} but SIGNABLE_BINARIES declares \
         {declared:?}: {tip}"
    );
}

/// Why: The PM decision (PR #2657 review HIGH) is a precise per-set,
/// per-context split — pin the truth table so a future edit cannot
/// silently flip either preserved pre-PR behavior. #4277 added `ASSISTANTS_SET`
/// to the always-hardened side (no dylib-loading concern, same as MPM_SET).
/// What: explicit=true is always hardened (all sets); explicit=false is
/// hardened only for MPM_SET and ASSISTANTS_SET. `MEMORY_SET` sits on the
/// SEARCH_SET side (owner ruling 2026-08-06): `trusty-memory` links
/// `ort`/`fastembed` via `trusty-common`'s `memory-core`, so it carries the
/// same unverified ONNX-dylib-under-library-validation exposure that keeps
/// trusty-search off automatic Hardened Runtime.
/// Test: This is the test.
#[test]
fn hardened_runtime_policy() {
    assert!(use_hardened_runtime(SEARCH_SET, true));
    assert!(use_hardened_runtime(MPM_SET, true));
    assert!(use_hardened_runtime(ASSISTANTS_SET, true));
    assert!(use_hardened_runtime(MEMORY_SET, true));
    assert!(use_hardened_runtime(ANALYZE_SET, true));
    assert!(!use_hardened_runtime(SEARCH_SET, false));
    assert!(use_hardened_runtime(MPM_SET, false));
    assert!(use_hardened_runtime(ASSISTANTS_SET, false));
    assert!(!use_hardened_runtime(MEMORY_SET, false));
    assert!(!use_hardened_runtime(ANALYZE_SET, false));
    // #11587: explicit-only, like SEARCH_SET — Hardened Runtime is unverified.
    assert!(use_hardened_runtime(SECRETS_SET, true));
    assert!(!use_hardened_runtime(SECRETS_SET, false));
    // #11587: trusty-browser signs itself with Hardened Runtime; the other
    // new sets are untested under it and stay explicit-only.
    assert!(use_hardened_runtime(BROWSER_SET, false));
    // #12265: ARCHITECT_SET is explicit-only too.
    for set in [CONSOLE_SET, REVIEW_SET, INSTALLER_SET, ARCHITECT_SET] {
        assert!(use_hardened_runtime(set, true), "{set}");
        assert!(!use_hardened_runtime(set, false), "{set}");
    }
}

/// Why (#11587): `tctl sign trusty-secrets` must resolve to the one binary a
/// registry install places, with a fixed identifier, so the Keychain items'
/// designated requirement survives an upgrade. The literal name, not the
/// constant, keeps this test compiling against the pre-#11587 table, where it
/// fails on the assertion.
/// What: asserts the `trusty-secrets` set is exactly `["trusty-secrets"]` and
/// its identifier is `com.trusty.trusty-secrets`.
/// Test: This is the test.
#[test]
fn binaries_for_set_covers_secrets() {
    assert_eq!(binaries_for_set("trusty-secrets"), vec!["trusty-secrets"]);
    assert_eq!(
        codesign_identifier("trusty-secrets"),
        "com.trusty.trusty-secrets"
    );
}

/// `codesign -dvv` stderr for a Developer ID signature with Team ID `team`.
fn developer_id_display(team: &str) -> String {
    format!(
        "Executable=/x/trusty-secrets\nIdentifier=com.trusty.trusty-secrets\n\
         CodeDirectory v=20500 size=1 flags=0x10000(runtime) hashes=1+2 location=embedded\n\
         Authority=Developer ID Application: Test Owner ({team})\n\
         Authority=Developer ID Certification Authority\nAuthority=Apple Root CA\n\
         TeamIdentifier={team}\n"
    )
}

/// `codesign -dvv` stderr for an ad-hoc, linker-signed binary (real shape).
const ADHOC_DISPLAY: &str = "Executable=/x/trusty-secrets\n\
    Identifier=trusty_secrets-bfc09c7c0fda3530\n\
    CodeDirectory v=20400 size=1 flags=0x20002(adhoc,linker-signed) hashes=1+0 location=embedded\n\
    Signature=adhoc\nInfo.plist=not bound\nTeamIdentifier=not set\n";

/// The identity name every attestation test asks for.
const TEST_IDENTITY: &str = "Developer ID Application: Test Owner (ABCDE12345)";

/// Why (#11587): the Team ID the attestation demands comes from the identity
/// name; a malformed suffix must yield no expectation, not a wrong one.
/// What: a well-formed `(10 uppercase/digits)` suffix is returned; a short,
/// lowercase, absent or SHA-1-only identity returns `None`.
/// Test: This is the test.
#[test]
fn expected_team_id_reads_only_a_well_formed_suffix() {
    assert_eq!(strict::expected_team_id(TEST_IDENTITY), Some("ABCDE12345"));
    for identity in [
        "Test Developer ID: Foo Bar (TEAM123)",
        "Developer ID Application: x (abcde12345)",
        "Developer ID Application: no team",
        "F03283D9A1B2C3D4E5F60718293A4B5C6D7FB362",
    ] {
        assert_eq!(strict::expected_team_id(identity), None, "{identity}");
    }
}

/// Why (#11587): accepting the right signature is half the contract; a check
/// that rejects everything would pass every rejection test.
/// What: a Developer ID display with the expected team passes, with and
/// without an expectation.
/// Test: This is the test.
#[test]
fn attest_developer_id_accepts_the_expected_team() {
    let display = developer_id_display("ABCDE12345");
    assert_eq!(
        strict::attest_developer_id(&display, Some("ABCDE12345")),
        Ok(())
    );
    assert_eq!(strict::attest_developer_id(&display, None), Ok(()));
}

/// Why (#11587): fail-open guard. Each of these shapes leaves a designated
/// requirement that does not survive an upgrade, and each must be refused.
/// What: ad-hoc, self-signed (no team), Apple Development leaf, no authority,
/// and a wrong Team ID each return `Err` naming the cause.
/// Test: This is the test.
#[test]
fn attest_developer_id_rejects_every_non_developer_id_shape() {
    let self_signed = "Authority=Trusty Local Signing\nTeamIdentifier=not set\n";
    let apple_dev = "Authority=Apple Development: x (ABCDE12345)\nTeamIdentifier=ABCDE12345\n";
    let no_authority = "Identifier=x\nTeamIdentifier=ABCDE12345\n";
    let wrong_team = developer_id_display("ZZZZZ99999");
    let cases: [(&str, &str); 5] = [
        (ADHOC_DISPLAY, "ad-hoc"),
        (self_signed, "not a Developer ID"),
        (apple_dev, "not a Developer ID"),
        (no_authority, "no signing certificate"),
        (&wrong_team, "ZZZZZ99999"),
    ];
    for (display, cause) in cases {
        let err = strict::attest_developer_id(display, Some("ABCDE12345"))
            .expect_err(&format!("must refuse: {display}"));
        assert!(err.contains(cause), "`{err}` must name `{cause}`");
    }
}

/// Exit codes a [`fake_codesign`] returns for each of its three call shapes.
#[cfg(unix)]
#[derive(Clone, Copy)]
struct FakeExits {
    /// The sign call (`--force … --sign`).
    sign: i32,
    /// `--verify --deep --strict`.
    verify: i32,
    /// `-dvv` (after printing the display fixture to stderr).
    display: i32,
}

/// Every call succeeds.
#[cfg(unix)]
const ALL_OK: FakeExits = FakeExits {
    sign: 0,
    verify: 0,
    display: 0,
};

/// Write a fake `codesign` into `dir`: each call shape exits with its code in
/// `exits`, writing a failure note to stderr, and `-dvv` prints `display`.
#[cfg(unix)]
fn fake_codesign(dir: &std::path::Path, exits: FakeExits, display: &str) -> std::path::PathBuf {
    let display_file = dir.join("display.txt");
    std::fs::write(&display_file, display).expect("write display fixture");
    let script = dir.join("codesign");
    // #11587: per-call exits so the verify and display error arms are reachable.
    crate::commands::test_support::write_exec_script(
        &script,
        &format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  case \"$a\" in\n    \
             -dvv) cat '{file}' >&2; exit {display} ;;\n    \
             --verify) echo 'invalid signature' >&2; exit {verify} ;;\n  esac\ndone\n\
             echo 'errSecInternalComponent' >&2\nexit {sign}\n",
            file = display_file.display(),
            display = exits.display,
            verify = exits.verify,
            sign = exits.sign,
        ),
    );
    script
}

/// A bin dir holding a placeholder `trusty-secrets` for the fake to "sign".
#[cfg(unix)]
fn secrets_bin_dir() -> tempfile::TempDir {
    let bin = tempfile::tempdir().expect("tempdir");
    std::fs::write(bin.path().join("trusty-secrets"), b"placeholder").expect("write bin");
    bin
}

/// Why (#11587): THE fail-open regression. `codesign --verify --strict`
/// accepts an ad-hoc signature, so the pre-#11587 pipeline reported success
/// for a binary with no Team ID. Every bad outcome must now be an error.
/// What: drives `sign_set_with` for `trusty-secrets` against a fake codesign
/// that (a) fails the sign call, (b) fails `--verify`, (c) fails `-dvv`,
/// (d) prints an empty `-dvv` summary, (e) leaves an ad-hoc signature,
/// (f) leaves a wrong Team ID; asserts each is `SignSetError::Sign` naming
/// the cause.
/// Test: This is the test.
#[cfg(unix)]
#[test]
fn sign_set_with_fails_closed_on_every_bad_signature() {
    let wrong_team = developer_id_display("ZZZZZ99999");
    let good = developer_id_display("ABCDE12345");
    let exits = |sign, verify, display| FakeExits {
        sign,
        verify,
        display,
    };
    let cases: [(FakeExits, &str, &str); 6] = [
        (exits(1, 0, 0), ADHOC_DISPLAY, "codesign failed"),
        // #11587 fix round: the verify and display error arms.
        (exits(0, 1, 0), &good, "post-sign verification failed"),
        (exits(0, 0, 1), &good, "could not read the signature"),
        (ALL_OK, "", "could not read the signature"),
        (ALL_OK, ADHOC_DISPLAY, "ad-hoc"),
        (ALL_OK, &wrong_team, "ZZZZZ99999"),
    ];
    for (fake_exits, display, cause) in cases {
        let tools = tempfile::tempdir().expect("tempdir");
        let codesign = fake_codesign(tools.path(), fake_exits, display);
        let bin = secrets_bin_dir();
        let result =
            strict::sign_set_with(codesign.as_os_str(), bin.path(), SECRETS_SET, TEST_IDENTITY);
        match result {
            Err(SignSetError::Sign(e)) => {
                let msg = e.to_string();
                assert!(msg.contains(cause), "`{msg}` must name `{cause}`");
            }
            other => panic!("expected a Sign error naming `{cause}`, got {other:?}"),
        }
    }
}

/// Why (#11587): the fail-closed check must not refuse a correct signature.
/// What: a fake codesign that leaves a Developer ID signature with the
/// identity's Team ID yields `Ok` with the one signed path.
/// Test: This is the test.
#[cfg(unix)]
#[test]
fn sign_set_with_accepts_a_matching_developer_id_signature() {
    let tools = tempfile::tempdir().expect("tempdir");
    let codesign = fake_codesign(tools.path(), ALL_OK, &developer_id_display("ABCDE12345"));
    let bin = secrets_bin_dir();
    let signed =
        strict::sign_set_with(codesign.as_os_str(), bin.path(), SECRETS_SET, TEST_IDENTITY)
            .expect("a matching Developer ID signature is success");
    assert_eq!(signed, vec![bin.path().join("trusty-secrets")]);
}

/// Why (owner ruling 2026-08-06): `trusty-analyze` produces exactly ONE
/// binary. The crate's only other target is the `trusty_analyze` library, so
/// there is no bundled sibling to forget the way `tm` was forgotten in #2721 —
/// this pins that the set stays a single entry rather than silently acquiring
/// a second one.
/// What: Asserts `ANALYZE_SET` resolves to `["trusty-analyze"]` with the
/// canonical `com.trusty.<binary>` identifier.
/// Test: This is the test.
#[test]
fn binaries_for_set_covers_analyze() {
    assert_eq!(binaries_for_set(ANALYZE_SET), vec!["trusty-analyze"]);
    assert_eq!(
        codesign_identifier("trusty-analyze"),
        "com.trusty.trusty-analyze"
    );
}

/// Why: The migration notice must actually fire when the on-disk
/// identifier differs from the canonical one — this is the #2657 review
/// HIGH fix; a silent no-op here would reproduce #873.
/// What: Asserts the pre-#2558 short-form identifier triggers a notice
/// naming both the old and new values.
/// Test: This is the test.
#[test]
fn identifier_migration_notice_warns_on_change() {
    let notice = identifier_migration_notice("trusty-search", "com.trusty.search")
        .expect("must warn on a real change");
    assert!(notice.contains("com.trusty.search"));
    assert!(notice.contains("com.trusty.trusty-search"));
    assert!(notice.contains("Full Disk Access"));
}

/// Why: The notice must NOT fire for a fresh install (no prior identifier)
/// or when re-signing with the identifier unchanged — false-positive
/// alarms would train operators to ignore the real warning.
/// What: Asserts `None` for an empty old identifier and for a match.
/// Test: This is the test.
#[test]
fn identifier_migration_notice_silent_when_unchanged_or_absent() {
    assert!(identifier_migration_notice("trusty-search", "").is_none());
    assert!(identifier_migration_notice("trusty-search", "com.trusty.trusty-search").is_none());
}

/// Why (#3846, #12587): a first install has no prior FDA entry to remove, and
/// FDA matters only for index roots on external or network volumes, so the
/// line must state that condition and carry no grant or remove step.
/// What: Checks `fda_guidance` is one line naming Full Disk Access, the
/// external-volume condition and the doc anchor, with no remove or grant step.
/// Test: This is the test.
#[test]
fn fda_guidance_fresh_install_has_no_remove_step() {
    let guidance = fda_guidance();
    assert!(
        !guidance.to_lowercase().contains("remove"),
        "guidance must not mention removing a prior entry: {guidance}"
    );
    assert!(
        !guidance.contains("Grant it once"),
        "guidance must carry no grant step: {guidance}"
    );
    assert!(
        guidance.contains("Full Disk Access"),
        "FDA label not in guidance"
    );
    assert!(
        guidance.contains("external or network volumes"),
        "guidance must state the external-volume condition: {guidance}"
    );
    assert!(
        guidance.contains(
            "docs/reference/release-workflow.md#one-time-fda-grant-after-first-signed-install"
        ),
        "must point at the FDA doc section"
    );
    assert_eq!(guidance.lines().count(), 1, "one line only: {guidance}");
}

/// Why (#12587, Architect ruling): a reinstall prints the same conditional
/// line as a fresh install; the remove/re-add re-grant steps and the
/// code-signature claim are dropped.
/// What: Asserts `fda_guidance` carries no re-grant, re-add, signature or
/// cdhash wording, and no "read other apps' files" reason.
/// Test: This is the test.
#[test]
fn fda_guidance_reinstall_has_no_regrant_steps() {
    let guidance = fda_guidance().to_lowercase();
    for banned in [
        "re-grant",
        "re-add",
        "signature",
        "cdhash",
        "read other apps' files",
    ] {
        assert!(
            !guidance.contains(banned),
            "guidance must not contain {banned:?}: {guidance}"
        );
    }
}

/// Why (#12587): `tctl install` without a signing identity printed grant
/// steps (fresh) or remove/re-add steps (reinstall) for trusty-search on every
/// macOS install, whatever volume the index roots were on.
/// What: Runs `post_install_signed_set` for the search set with an injected
/// no-cert probe, for both `existed_before` values; asserts exactly one FDA
/// line, the external-volume condition, no grant/re-add step, no
/// "read other apps' files", and the signing-tip flag still set. A found cert
/// yields no guidance.
/// Test: This is the test.
#[test]
fn post_install_signed_set_no_cert_search_prints_one_conditional_fda_line() {
    let path = std::path::Path::new("/usr/local/bin/trusty-search");
    for existed_before in [false, true] {
        let (note, needs_tip) =
            post_install_signed_set(SEARCH_SET, false, existed_before, path, || false)
                .expect("no cert must yield guidance for trusty-search");
        let fda_lines: Vec<&str> = note
            .lines()
            .filter(|l| l.contains("Full Disk Access"))
            .collect();
        assert_eq!(fda_lines.len(), 1, "exactly one FDA line: {note}");
        assert!(note.contains("external or network volumes"), "{note}");
        assert!(!note.contains("Grant it once"), "{note}");
        assert!(!note.contains("read other apps' files"), "{note}");
        assert!(!note.to_lowercase().contains("re-add"), "{note}");
        assert!(needs_tip, "signing tip still follows the guidance");
    }
    assert!(post_install_signed_set(SEARCH_SET, false, false, path, || true).is_none());
}

/// Why (#3846): the preamble must not claim `cargo install` specifically —
/// this install path is prebuilt-tarball-based via `tctl`, and the guidance
/// text must be installation-method-agnostic.
/// What: Asserts the guidance does not mention `cargo install`.
/// Test: This is the test.
#[test]
fn fda_guidance_is_install_method_agnostic() {
    let guidance = fda_guidance();
    assert!(
        !guidance.contains("cargo install"),
        "guidance must not name a specific install method: {guidance}"
    );
}

/// Why: `TRUSTY_SIGN_IDENTITY` env var must override the keychain probe.
/// What: On macOS, sets the env var; asserts `has_developer_id_cert` returns
/// the env value. Restores env after the test.
/// Test: This is the test.
#[cfg(target_os = "macos")]
#[test]
fn has_developer_id_cert_respects_env() {
    // We cannot modify env safely in parallel tests without a mutex, so we
    // just verify the function is callable and returns an Option<String>.
    // The env-override path is tested by setting the env var manually.
    let prev = std::env::var("TRUSTY_SIGN_IDENTITY").ok();
    // SAFETY: single-threaded test; environment mutation is process-global
    // but safe to call in Rust 1.94 (not yet stabilized as unsafe).
    unsafe {
        std::env::set_var(
            "TRUSTY_SIGN_IDENTITY",
            "Test Developer ID: Foo Bar (TEAM123)",
        );
    }
    let result = has_developer_id_cert();
    // Restore.
    unsafe {
        match prev {
            Some(v) => std::env::set_var("TRUSTY_SIGN_IDENTITY", v),
            None => std::env::remove_var("TRUSTY_SIGN_IDENTITY"),
        }
    }
    assert_eq!(
        result.as_deref(),
        Some("Test Developer ID: Foo Bar (TEAM123)")
    );
}

/// Why: THE #2937/#2939 regression test. A realistic multi-line `security
/// find-identity -v -p codesigning` fixture (including the header line
/// and the trailing "N valid identities found" footer the real tool
/// emits) must yield the clean quoted identity string — SHA1 fingerprint
/// and quotes stripped — not the garbage `line.split(") ").nth(1)`
/// previously passed straight to `codesign --sign`.
/// What: Asserts the parsed identity exactly matches the quoted common
/// name, with no leading fingerprint or quote characters.
/// Test: This is the test.
#[test]
fn parse_developer_id_identity_strips_fingerprint_and_quotes() {
    let fixture = "Policy: Codesigning\n\
         Matching identities\n\
         1) F03283D9CB41F7F084FFB01636A9AED54C8FB362 \"Developer ID Application: Example Developer (EXAMPLE123)\"\n\
         2) A1B2C3D4E5F6A1B2C3D4E5F6A1B2C3D4E5F6A1B2 \"Apple Development: Example Developer (EXAMPLE123)\"\n\
            2 identities found\n\
         \n\
         Valid identities only\n\
         1) F03283D9CB41F7F084FFB01636A9AED54C8FB362 \"Developer ID Application: Example Developer (EXAMPLE123)\"\n\
            1 valid identities found\n";
    let identity = parse_developer_id_identity(fixture).expect("must find an identity");
    assert_eq!(
        identity,
        "Developer ID Application: Example Developer (EXAMPLE123)"
    );
    assert!(
        !identity.contains("F03283D9"),
        "fingerprint must not leak into the parsed identity"
    );
    assert!(
        !identity.starts_with('"') && !identity.ends_with('"'),
        "quotes must be stripped from the parsed identity"
    );
}

/// Why: A probe with no Developer ID Application line (e.g. only an Apple
/// Development cert, or an empty keychain) must return `None`, not panic
/// or return a garbage substring.
/// What: Asserts `None` for output containing no matching line, and for
/// the "0 valid identities found" empty-keychain case.
/// Test: This is the test.
#[test]
fn parse_developer_id_identity_no_match() {
    let no_dev_id = "1) A1B2C3D4E5F6A1B2C3D4E5F6A1B2C3D4E5F6A1B2 \"Apple Development: Example Developer (EXAMPLE123)\"\n\
            1 identities found\n";
    assert!(parse_developer_id_identity(no_dev_id).is_none());

    let empty = "0 valid identities found\n";
    assert!(parse_developer_id_identity(empty).is_none());

    assert!(parse_developer_id_identity("").is_none());
}

/// Why: A "Developer ID Application" line with fewer than two quote
/// characters (malformed / truncated output) must be skipped rather than
/// aborting the entire probe — a later, well-formed line should still be
/// found. Covers both malformed shapes: zero quotes (takes the `let-else
/// continue` path when `find('"')` fails) and exactly one quote (takes the
/// `last > first` false branch, since `find` and `rfind` return the same
/// index) — code-critic review on PR #2963 flagged the single-quote branch as
/// untested.
/// What: Feeds a zero-quote line, a one-quote (truncated) line, then a
/// well-formed line; asserts the well-formed identity is still returned.
/// Test: This is the test.
#[test]
fn parse_developer_id_identity_skips_malformed_line() {
    let fixture = "1) F03283D9CB41F7F084FFB01636A9AED54C8FB362 Developer ID Application: no quotes here\n\
         2) B4C5D6E7F8A9B4C5D6E7F8A9B4C5D6E7F8A9B4C5 \"Developer ID Application: truncated\n\
         3) A1B2C3D4E5F6A1B2C3D4E5F6A1B2C3D4E5F6A1B2 \"Developer ID Application: Example Developer (EXAMPLE123)\"\n";
    let identity = parse_developer_id_identity(fixture).expect("must find the well-formed line");
    assert_eq!(
        identity,
        "Developer ID Application: Example Developer (EXAMPLE123)"
    );
}

/// Why (#3846): the Developer ID / `TRUSTY_SIGN_IDENTITY` tip moved OUT of
/// the per-component guidance into [`signing_persistence_tip`] so it prints
/// once per run, not once per component — `fda_guidance` must no longer
/// embed it.
/// What: Asserts `fda_guidance` does not mention Developer ID.
/// Test: This is the test.
#[test]
fn fda_guidance_no_longer_embeds_signing_tip() {
    let g = fda_guidance();
    assert!(
        !g.contains("Developer ID"),
        "the once-per-run signing tip must not be embedded per-component: {g}"
    );
}

/// Why: The App-Data TCC guidance must reference the binary path and the
/// actual macOS prompt wording so the operator recognises it, in BOTH the
/// fresh-install and reinstall variants, and must stay terse and
/// method-agnostic (no "cargo install") like [`fda_guidance`].
/// What: Calls `app_data_guidance` with both `existed_before` values and
/// checks the output.
/// Test: This is the test.
#[test]
fn app_data_guidance_fresh_and_reinstall_variants() {
    for existed_before in [false, true] {
        let g = app_data_guidance("/usr/local/bin/trusty-mpm", existed_before);
        assert!(
            g.contains("access data from other apps"),
            "TCC prompt wording missing: {g}"
        );
        assert!(
            g.contains("/usr/local/bin/trusty-mpm"),
            "binary path missing: {g}"
        );
        assert!(
            !g.contains("Developer ID"),
            "signing tip must not be embedded per-component: {g}"
        );
        assert!(
            !g.contains("cargo install"),
            "guidance must not name a specific install method: {g}"
        );
        assert!(
            g.contains("docs/reference/release-workflow.md"),
            "must point at the full-detail doc: {g}"
        );
        assert!(
            g.lines().count() <= 3,
            "guidance must stay terse (<=3 lines): {g}"
        );
    }
}

/// Why (#3846): the fresh-install variant additionally must not carry any
/// reinstall-specific wording ("reinstalling replaced").
/// What: Asserts the `existed_before = false` variant has no reinstall
/// language.
/// Test: This is the test.
#[test]
fn app_data_guidance_fresh_install_has_no_reinstall_wording() {
    let g = app_data_guidance("/usr/local/bin/trusty-mpm", false);
    assert!(
        !g.to_lowercase().contains("reinstall"),
        "fresh-install guidance must not mention reinstalling: {g}"
    );
}

/// Why (#3846): the signing tip must exist exactly once, be found via
/// [`signing_persistence_tip`], and mention both the env-var override and the
/// `tctl sign` invocation so it stands alone as a complete pointer.
/// What: Asserts the returned string mentions `TRUSTY_SIGN_IDENTITY` and
/// `tctl sign`.
/// Test: This is the test.
#[test]
fn signing_persistence_tip_mentions_sign_identity_and_tctl_sign() {
    let tip = signing_persistence_tip();
    assert!(tip.contains("TRUSTY_SIGN_IDENTITY"));
    assert!(tip.contains("tctl sign"));
}

/// Why: The cert-setup guidance must name the `tctl sign` invocation the
/// operator should re-run for the target that failed, not a fixed one.
/// What: Renders the guidance for two targets and asserts each re-run line
/// names its own target and never the other.
/// Test: This is the test.
#[test]
fn cert_setup_guidance_reruns_the_requested_target() {
    for (target, other) in [
        ("trusty-mpm", "trusty-search"),
        ("trusty-search", "trusty-mpm"),
    ] {
        let g = cert_setup_guidance(target);
        let rerun = g
            .lines()
            .find(|l| l.contains("Re-run:"))
            .unwrap_or_else(|| panic!("no re-run line for {target}: {g}"));
        assert!(rerun.ends_with(&format!("tctl sign {target}")), "{rerun}");
        assert!(!g.contains(&format!("tctl sign {other}")), "{g}");
    }
}

/// Why: `commands::sign::run_macos` matches on `SignSetError` variants
/// (PR #2657 review MEDIUM fix, replacing string-matching); the variants'
/// `Display` text must stay distinguishable from each other for any
/// fallback logging path that does print the message.
/// What: Asserts each variant's rendered message is non-empty and unique.
/// Test: This is the test.
#[test]
fn sign_set_error_display_is_distinct_per_variant() {
    let variants: Vec<String> = vec![
        SignSetError::UnknownSet("bogus".to_owned()).to_string(),
        SignSetError::NoCertificate.to_string(),
        SignSetError::NoBinariesFound {
            set: "trusty-search".to_owned(),
            dir: "/tmp".to_owned(),
        }
        .to_string(),
        SignSetError::Sign(anyhow::anyhow!("boom")).to_string(),
    ];
    for v in &variants {
        assert!(!v.is_empty());
    }
    let unique: std::collections::HashSet<&String> = variants.iter().collect();
    assert_eq!(unique.len(), variants.len(), "variant messages collided");
}

/// A release `.tar.gz` holding one 0755 script per name in `binaries`, each
/// printing `version_line` — the shape `download::test_fixture::fake_tarball`
/// builds for one binary.
fn release_archive(binaries: &[&str], version_line: &str) -> Vec<u8> {
    use flate2::{write::GzEncoder, Compression};
    let script = format!("#!/bin/sh\necho '{version_line}'\n");
    let mut ar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for binary in binaries {
        let mut header = tar::Header::new_gnu();
        header.set_size(script.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        ar.append_data(&mut header, binary, script.as_bytes())
            .expect("append binary");
    }
    ar.into_inner().expect("tar").finish().expect("gzip")
}

/// Why (#9973 AC4): a `tctl install` of trusty-search from a release archive
/// must place all three binaries and hand all three to the signing step.
/// Real signing is `cfg(target_os = "macos")` and no macOS CI job runs this
/// crate's tests, so the signing step is asserted through its input: the
/// post-install hook signs `install_dir.join(name)` for each name in
/// `binaries_for_set(SEARCH_SET)` that exists, the same `install_dir` the
/// prebuilt install wrote.
/// What: serves a three-binary trusty-search archive from a loopback release
/// fixture, installs it through the prebuilt entry
/// (`download::try_install_prebuilt_at` with fixed endpoints), then asserts
/// each of the three is placed and is in the signing step's input. Skipped on
/// a host with no Tier-1 target, where the install falls back before any
/// request.
/// Test: this is the test.
#[tokio::test]
async fn release_archive_install_hands_all_three_search_binaries_to_signing() {
    use crate::download::test_fixture::{serve_fixture, sha256_hex, Routes};
    use crate::download::{glibc, platform, release, Outcome};

    const BINS: [&str; 3] = ["trusty-search", "trusty-embedderd", "trusty-embedderd-py"];
    let (name, version) = ("trusty-search", "0.61.0");
    let Some(target) = platform::current_target() else {
        return;
    };
    let suffix = glibc::select_asset_suffix(name, target, glibc::host_glibc_version()).suffix;
    let archive = release::asset_filename(name, version, &suffix);
    let tarball = release_archive(&BINS, &format!("{name} {version}"));
    let digest = sha256_hex(&tarball);
    let mut routes: Routes = std::collections::HashMap::new();
    routes.insert(
        "/releases".to_owned(),
        (
            200,
            format!(r#"[{{"tag_name":"{name}-v{version}","prerelease":false}}]"#).into_bytes(),
        ),
    );
    let key = format!("/dl/{name}-v{version}/{archive}");
    routes.insert(
        format!("{key}.sha256"),
        (200, format!("{digest}  {archive}\n").into_bytes()),
    );
    routes.insert(key, (200, tarball));
    let base = serve_fixture(routes).await;
    let (releases_url, download_base) = (format!("{base}/releases"), format!("{base}/dl"));
    let install_dir = tempfile::tempdir().expect("tempdir");

    let outcome = crate::download::try_install_prebuilt_at(
        &crate::download::http_client(),
        &release::Endpoints {
            releases_url: &releases_url,
            download_base: &download_base,
        },
        name,
        install_dir.path(),
        None,
    )
    .await;
    let Outcome::Installed { paths, .. } = outcome else {
        panic!("the release archive must install: {outcome:?}");
    };

    // The signing step's input, as `sign_set_strict` builds it (#11587: the
    // install step signs the same table binaries by name).
    let signed: Vec<std::path::PathBuf> = binaries_for_set(SEARCH_SET)
        .into_iter()
        .map(|b| install_dir.path().join(b))
        .filter(|p| p.exists())
        .collect();
    for bin in BINS {
        let path = install_dir.path().join(bin);
        assert!(
            paths.contains(&path) && path.exists(),
            "{bin} was not installed; placed: {paths:?}"
        );
        assert!(
            signed.contains(&path),
            "{bin} is not passed to signing; signed: {signed:?}"
        );
    }
}
