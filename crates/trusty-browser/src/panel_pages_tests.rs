//! #14813: the attached pages, their pins and their end, without a socket.

use super::*;
use crate::pages::OPS;

fn page_json() -> Json {
    Json::object([
        ("tab", Json::Int(7)),
        ("document", Json::from("D1")),
        ("url", Json::from("https://a.example.test/p?q=1#/route")),
        ("origin", Json::from("https://a.example.test")),
        ("title", Json::from("Synthetic")),
    ])
}

fn entry(row_id: &str, sent: f64) -> Entry {
    Entry {
        row_id: row_id.to_owned(),
        profile: "p1".into(),
        incarnation: "i1".into(),
        owner: true,
        sent,
        told: true,
        page: Page::parse(&page_json()).ok(),
        opened_by: None,
        handed: None,
        used: sent,
        ended: None,
        refused: None,
    }
}

/// One message `r1` and a lease `page.x` on its page.
fn fixed() -> Pages {
    let pages = Pages::default();
    Pages::keep(&mut pages.entries(1000.0), entry("r1", 1000.0));
    let pin = Pin {
        row_id: "r1".into(),
        document: "D1".into(),
        url: "https://a.example.test/p?q=1#/route".into(),
        handed: false,
    };
    pages.fix("page.x", pin, &[]);
    pages
}

fn op(name: &str) -> Json {
    Json::object([("op", Json::from(name))])
}

fn code(got: Result<Option<Pin>, Refusal>) -> Option<String> {
    got.err().map(|r| r.code)
}

#[test]
fn a_page_is_read_with_exact_fields_and_bounds() {
    let good = Page::parse(&page_json()).expect("page");
    assert_eq!((good.tab, good.url.ends_with("#/route")), (7, true));
    let long = format!("https://a.example.test/{}", "x".repeat(MAX_URL));
    let bad = [
        ("tab", Json::Int(-1)),
        ("tab", Json::from("7")),
        ("document", Json::from("")),
        ("document", Json::Null),
        ("url", Json::from(long)),
        ("url", Json::from("https://b.example.test/p")),
        ("url", Json::from("https://a.example.test.evil.test/p")),
        ("origin", Json::from("file://")),
        ("title", Json::from("t".repeat(MAX_TITLE + 1))),
        ("extra", Json::from("x")),
    ];
    for (key, value) in bad {
        let mut page = page_json();
        page.insert(key, value);
        assert!(Page::parse(&page).is_err(), "{key}");
    }
    assert!(Page::parse(&Json::Null).is_err());
}

#[test]
fn a_link_ends_with_age() {
    for (now, want) in [
        (1000.0, None),
        (1000.0 + LIFE_SECS - 1.0, None),
        (1000.0 + LIFE_SECS, Some(EXPIRED)),
        // A clock set back, too.
        (999.0, Some(EXPIRED)),
    ] {
        let pages = fixed();
        let entries = pages.entries(now);
        assert_eq!(entries[0].ended, want, "{now}");
        assert_eq!(entries[0].page.is_none(), want.is_some(), "{now}");
    }
}

/// The table of ops: every one is allowed or refused on purpose, and a new one is refused.
#[test]
fn every_op_is_classified_for_an_attached_page() {
    // Ops that take no lease, so none can be fixed.
    const NO_LEASE: &[&str] = &[
        "tabs",
        "link_check", // #14980: asks no page.
        "select",
        "panel_page",
        "accept_handoff",
        "open_tab",
        "close_tab",
        "close_orphans",
    ];
    // Each leaves the page, changes more than the page, or shows other pages.
    const REFUSED: &[&str] = &[
        "page_navigate",
        "page_back",
        "page_forward",
        "page_reload",
        "switch",
        "page_emulate",
        "page_headers",
        "page_downloads",
    ];
    let pages = fixed();
    for (name, fields) in OPS {
        let lists = [PINNED_OPS, REFUSED, NO_LEASE];
        let found = lists.iter().filter(|l| l.contains(name)).count();
        assert_eq!(found, 1, "{name} is in {found} lists");
        assert_eq!(
            !fields.contains(&"lease"),
            NO_LEASE.contains(name),
            "{name}"
        );
        let got = pages.admit("page.x", 7, &op(name), 1001.0);
        let want = (!PINNED_OPS.contains(name)).then(|| NOT_ALLOWED.to_owned());
        assert_eq!(code(got), want, "{name}");
    }
    let new = pages.admit("page.x", 7, &op("page_not_written_yet"), 1001.0);
    assert_eq!(code(new).as_deref(), Some(NOT_ALLOWED));
}

#[test]
fn an_ended_link_refuses_every_op_by_its_name() {
    let pages = fixed();
    pages.saw("r1", &Refusal::new(CHANGED), 1001.0);
    for name in PINNED_OPS.iter().filter(|o| **o != "release") {
        let got = pages.admit("page.x", 7, &op(name), 1002.0).err();
        let got = got.expect("refused");
        assert_eq!(got.code, CHANGED, "{name}");
        assert!(got.details.iter().any(|(k, _)| k == "next"));
    }
    assert!(pages.admit("page.x", 7, &op("release"), 1002.0).is_ok());
    // A fixed lease whose pin or message is gone is never read as an ordinary one.
    let lost = pages.admit("page.y", 7, &op("page_read"), 1002.0);
    assert_eq!(code(lost).as_deref(), Some("StaleLease"));
    assert!(
        pages
            .admit("plain", 7, &op("page_read"), 1002.0)
            .is_ok_and(|p| p.is_none())
    );
}

#[test]
fn what_ends_a_link_and_what_does_not() {
    let unknown = |reason: &str| Refusal::new("OutcomeUnknown").with("reason", reason);
    for (exc, want) in [
        (Refusal::new(CHANGED), Some(CHANGED)),
        (Refusal::new(CLOSED), Some(CLOSED)),
        (Refusal::new(TAB_CANCELLED), Some(TAB_CANCELLED)),
        (unknown(USER_CANCELLED), Some(TAB_CANCELLED)),
        (unknown(PAGE_MOVED), Some(CHANGED)),
        (unknown("timed_out"), None),
        (Refusal::new("PermissionNeeded"), None),
        (Refusal::new("StaleElement"), None),
    ] {
        let pages = fixed();
        assert_eq!(pages.saw("r1", &exc, 1001.0), want.is_some(), "{exc}");
        let mut entries = pages.entries(1001.0);
        assert_eq!(entries[0].ended, want, "{exc}");
        assert_eq!(entries[0].page.is_none(), want.is_some(), "{exc}");
        // The first reason stays.
        entries[0].end(EXPIRED);
        assert_eq!(entries[0].ended, want.or(Some(EXPIRED)), "{exc}");
    }
}

#[test]
fn the_panel_reads_the_state_and_no_page_data() {
    let pages = fixed();
    {
        let mut entries = pages.entries(1001.0);
        let mut other = entry("r2", 1001.0);
        other.profile = "p2".into();
        Pages::keep(&mut entries, other);
        let mut plain = entry("r3", 1001.0);
        plain.end(NO_PAGE);
        Pages::keep(&mut entries, plain);
    }
    let read = || pages.listed("p1", 1001.0).dumps(true).unwrap_or_default();
    assert_eq!(
        read(),
        r#"[{"row_id":"r1","state":"waiting","error":null}]"#
    );
    pages.saw("r1", &Refusal::new("TabClaimed"), 1001.0);
    assert!(read().contains(r#""waiting","error":"TabClaimed""#));
    pages.saw("r1", &Refusal::new(CHANGED), 1001.0);
    assert!(read().contains(r#""ended","error":"DocumentChanged""#));
}
