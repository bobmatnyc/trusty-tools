//! Unit tests of the tailnet name lookup (#12717 PR3a-1), over fixture names.

use std::path::PathBuf;

use super::lookup;
use crate::dashboard::serve::{allowed_names, origin_allowed};

const STATUS: &str = r#"{"Self": {"DNSName": "Host-One.tail1234.example.net."}, "Other": 1}"#;

fn cli() -> Option<PathBuf> {
    Some(PathBuf::from("/fixture/tailscale"))
}

#[test]
fn tailnet_lookup_reads_self_dnsname() {
    let got = lookup(cli(), &|_| Some(STATUS.to_owned()));
    assert_eq!(got.as_deref(), Some("host-one.tail1234.example.net"));
}

#[test]
fn tailnet_lookup_fails_closed() {
    let ok = |s: &'static str| move |_: &std::path::Path| Some(s.to_owned());
    assert_eq!(lookup(None, &ok(STATUS)), None, "no CLI");
    assert_eq!(lookup(cli(), &|_| None), None, "non-zero exit or timeout");
    assert_eq!(lookup(cli(), &ok("not json")), None);
    assert_eq!(lookup(cli(), &ok(r#"{"Self": {}}"#)), None);
    assert_eq!(lookup(cli(), &ok(r#"{"Self": {"DNSName": "."}}"#)), None);
    assert_eq!(lookup(cli(), &ok(r#"{"Self": {"DNSName": 7}}"#)), None);
}

/// The Python decision: the looked-up name plus `--allow-host` values,
/// normalised and sorted, admit `https://<name>[:port|:443]` as an Origin.
#[test]
fn tailnet_origin_is_admitted_for_the_looked_up_name_only() {
    let found = lookup(cli(), &|_| Some(STATUS.to_owned()));
    let names = allowed_names(&["Extra.Example.Net.".to_owned()], found.as_deref());
    assert_eq!(
        names,
        ["extra.example.net", "host-one.tail1234.example.net"]
    );
    let ok = |o: &str| origin_allowed(o, 7788, &names);
    assert!(ok("https://host-one.tail1234.example.net"));
    assert!(ok("https://host-one.tail1234.example.net:443"));
    assert!(ok("https://host-one.tail1234.example.net:7788"));
    assert!(ok("http://127.0.0.1:7788"));
    assert!(!ok("https://other.tail1234.example.net"));
    assert!(!ok("http://host-one.tail1234.example.net"));
    assert!(!origin_allowed(
        "https://host-one.tail1234.example.net",
        7788,
        &[]
    ));
}
