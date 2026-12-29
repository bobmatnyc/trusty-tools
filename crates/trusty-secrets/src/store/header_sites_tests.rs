//! Tests for `secrets.header_sites` (#14196).
//!
//! Test: itself.

use super::super::config::MachineSecretsConfig;
use crate::api::{OwnerName, RepoName, SecretKey, SiteOrigin};
use crate::store::RemoteIdentity;

/// Whether `yaml`, a `secrets:` section body, lists the one probe.
fn allows(yaml: &str) -> bool {
    let machine: MachineSecretsConfig = serde_yaml::from_str(yaml).unwrap();
    // A malformed list never costs the rest of the section.
    assert_eq!(machine.audit, Some(false), "{yaml}");
    let project = RemoteIdentity::new(
        OwnerName::new("Acme").unwrap(),
        RepoName::new("Web").unwrap(),
    );
    machine.header_sites.allows(
        &project,
        &SecretKey::new("API_KEY").unwrap(),
        &SiteOrigin::new("https://a.example.com").unwrap(),
    )
}

/// Why: project names compare without case, everything else exactly; a
/// malformed entry allows nothing, leaves its well-formed neighbour alone,
/// and never fails the load every other `secrets.*` call depends on.
/// Test: itself.
#[test]
fn header_sites_config_table() {
    for (sites, allowed) in [
        ("{acme/web: {API_KEY: ['https://a.example.com']}}", true),
        ("{ACME/WEB: {API_KEY: ['https://a.example.com']}}", true),
        (
            "{acme/x: 7, acme/web: {OTHER: 7, API_KEY: ['https://a.example.com']}}",
            true,
        ),
        ("{acme/web: {api_key: ['https://a.example.com']}}", false),
        ("{acme/web: {API_KEY: ['https://A.example.com']}}", false),
        ("{acme/web: {API_KEY: ['https://b.example.com']}}", false),
        ("{acme/web: {API_KEY: ['*']}}", false),
        ("{acme/web: {API_KEY: [7, 'https://a.example.com']}}", false),
        ("{acme/web: {API_KEY: 'https://a.example.com'}}", false),
        ("{acme: {API_KEY: ['https://a.example.com']}}", false),
        ("{acme/web/x: {API_KEY: ['https://a.example.com']}}", false),
        ("{1: 2}", false),
        ("null", false),
        ("true", false),
    ] {
        let yaml = format!("audit: false\nheader_sites: {sites}\n");
        assert_eq!(allows(&yaml), allowed, "{sites}");
    }
    assert!(!allows("audit: false\n"));
}
