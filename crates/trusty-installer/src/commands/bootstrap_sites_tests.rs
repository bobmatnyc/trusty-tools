//! Fail-loud inventory of every `launchctl bootstrap`-issuing site (#4470).
//!
//! Why: #4470's first round enumerated the bootstrap sites by hand, gated the
//! ones it found, and shipped. Review found a fifth
//! (`plist_bootstrap::install_mpm_supervisor`) that the enumeration had missed
//! and that nothing failed on — the guard simply did not apply there. That is
//! the same shape as #3841, where a fix applied to some branches left exactly
//! the damaged machines on an ungated one.
//!
//! A fix that enumerates call sites is incomplete until something FAILS when
//! the enumeration is wrong. This is that something, following the allowlist
//! pattern PR #4475 established for `claude` launch lines: rather than
//! asserting the known sites are present (which notices nothing when a NEW one
//! appears), it enumerates what is actually in the source and fails on anything
//! unaccounted for. Adding a sixth bootstrap site is therefore a build failure
//! carrying instructions, not a silent bypass.
//!
//! Honest about its reach, because a coverage test that overstates itself is
//! the defect it guards against: it matches bootstrap invocations LITERALLY —
//! a `.bootstrap(` method call or a `"bootstrap"` argv literal. A site that
//! reaches launchd through some future indirection carries neither and is
//! invisible here. What this catches is the shape that actually went wrong:
//! someone adding another direct bootstrap call.

/// Every file under `src/` that issues or abstracts a `launchctl bootstrap`,
/// with its literal hit count and why the count is what it is.
///
/// Update this ONLY together with the guard wiring — see the failure message.
const ALLOWLISTED_BOOTSTRAP_SITES: &[(&str, usize, &str)] = &[
    (
        "commands/archive_plist.rs",
        1,
        "#12739: `install_archive_plist_for`'s `target.launchctl.bootstrap(...)` for \
         the daily `tm archive run` job. NEEDS NO PORT GATE: the job is a one-shot \
         upload that binds no listener (no `Sockets`, no port in the plist, no \
         `KeepAlive`), so no foreign process can hold a port it wants; the same \
         reasoning as the supervisor entry below. Reached only by an explicit \
         `tctl archive-agent --install`",
    ),
    (
        "commands/events_plist.rs",
        1,
        "#10042: `install_events_plist_for`'s `target.launchctl.bootstrap(...)` for \
         the trusty-events bus. Reached only through \
         `service_bootstrap::RealServiceEnv::run_service_install`, whose two callers \
         — `bootstrap_one`'s fresh-install branch and `lifecycle::launchd_control`'s \
         Start — both run `port_guard::guard_bootstrap` first. The bus binds no port \
         (`probe_http::uds_socket_for` resolves its socket, so \
         `resolve_guard_ports` is empty) and the guard passes vacuously",
    ),
    (
        "commands/plist_bootstrap.rs",
        2,
        "the trusty-mpm supervisor: `RealLaunchctl::bootstrap`'s `launchctl` argv, and \
         `install_mpm_supervisor_for`'s `target.launchctl.bootstrap(...)`. NEEDS NO \
         PORT GATE since #6288: the supervisor binds no listener — it publishes its \
         metrics to `~/.trusty-mpm/supervisor-metrics.json` (path-literal: allow) \
         — so no foreign process can hold a port it wants and `KeepAlive=true` \
         cannot restart it into a collision. #4470 HIGH-2 gated this site with \
         `LaunchctlPort::port_guard` while it did bind `127.0.0.1:7881`; \
         `plist_bootstrap_tests::supervisor_plist_binds_no_port` fails if the \
         template seeds a bind address again, which is when a gate would be owed \
         here once more",
    ),
    (
        "commands/service_bootstrap.rs",
        1,
        "`RealServiceEnv::bootstrap_fallback`'s `cfg.bootstrap()`. Reached only via \
         `bootstrap_one`, whose fresh-install and #3841 already-present branches are \
         BOTH gated by `ServiceEnv::port_guard`, and via `verify_tail`'s second-layer \
         repair, which is gated by the same seam",
    ),
    (
        "commands/lifecycle.rs",
        1,
        "`launchd_control`'s Start `cfg.bootstrap()`, GATED by \
         `port_guard::guard_bootstrap`. Restart's own `cfg.bootstrap()` left this file \
         in #6618: it now issues through `LaunchdConfig::restart_gracefully`, which \
         waits the label out of launchd first. That arm still calls \
         `port_guard::guard_bootstrap` before its bootout, so the #4470 gate is \
         unchanged — but the bootstrap itself is now in `trusty-common` and this scan \
         only reads `trusty-installer/src`, so a future ungated bootstrap added THERE \
         is invisible here",
    ),
];

/// Fails when a `launchctl bootstrap` site appears anywhere under `src/` that
/// is not accounted for above.
///
/// Test: this is the test.
#[test]
fn every_launchctl_bootstrap_site_is_allowlisted_and_gated() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut stack = vec![src.clone()];

    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("src must be readable") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            // This file necessarily contains every pattern it searches for, in
            // the allowlist's reasons and the failure message. Test files hold
            // no production bootstrap site, so excluding them costs no
            // coverage — the production sites they exercise are still counted
            // in their own modules.
            if name.ends_with("_tests.rs") || name == "tests.rs" {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("source must be readable");
            let hits = text
                .lines()
                // Prose in a doc comment is not a bootstrap call. Filtering
                // comments is what keeps this from failing on its own
                // explanations — and on the many `#4470` notes this PR added.
                .filter(|line| {
                    let t = line.trim_start();
                    !(t.starts_with("//") || t.starts_with("*"))
                })
                .filter(|line| line.contains(".bootstrap(") || line.contains(r#""bootstrap""#))
                .count();
            if hits > 0 {
                let rel = path
                    .strip_prefix(&src)
                    .expect("under src")
                    .to_string_lossy()
                    .replace('\\', "/");
                found.insert(rel, hits);
            }
        }
    }

    let expected: std::collections::BTreeMap<String, usize> = ALLOWLISTED_BOOTSTRAP_SITES
        .iter()
        .map(|(f, n, _)| ((*f).to_owned(), *n))
        .collect();

    assert_eq!(
        found, expected,
        "\nA `launchctl bootstrap` site changed.\n\
         If you ADDED one: gate it with `commands::port_guard::guard_bootstrap` (for a \
         stable-set member) or `guard_bootstrap_label` (for anything else), placing the \
         gate BEFORE any bootout or filesystem write so a refusal changes nothing — then \
         update ALLOWLISTED_BOOTSTRAP_SITES.\n\
         An ungated bootstrap reports success while a foreign process keeps serving the \
         port (#4470 / #4230).\n\
         If it is not a bootstrap site, add it with a reason saying why.\n\
         found:    {found:#?}\n\
         expected: {expected:#?}"
    );
}
