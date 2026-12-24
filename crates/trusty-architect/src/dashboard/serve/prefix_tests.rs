//! Unit tests of the mount prefix rule and the page rewrite (#12717 PR3a-1).

use super::{Prefix, PrefixError};

fn prefix() -> Prefix {
    Prefix::new("/ui/mount", "/api/mount").expect("valid mount")
}

#[test]
fn prefix_refuses_unsafe_mounts() {
    for bad in [
        "", "/", "ui", "/ui/", "//ui", "/u i", "/a/../b", "/a\"b", "/a<b",
    ] {
        assert_eq!(
            Prefix::new(bad, "/api/mount"),
            Err(PrefixError::Invalid(bad.to_owned())),
            "ui {bad:?}"
        );
        assert!(Prefix::new("/ui", bad).is_err(), "api {bad:?}");
    }
}

#[test]
fn map_path_follows_the_rule() {
    let p = prefix();
    let cases = [
        ("/api/items?view=tasks", Some("/api/mount/items?view=tasks")),
        (
            "/api/projects/key-names",
            Some("/api/mount/projects/key-names"),
        ),
        ("/config.json", Some("/ui/mount/config.json")),
        (
            "/static/tokens.css?v=ab",
            Some("/ui/mount/static/tokens.css?v=ab"),
        ),
        (
            "/vendor/marked.umd.js",
            Some("/ui/mount/vendor/marked.umd.js"),
        ),
        ("/live?embed=1", Some("/ui/mount/live?embed=1")),
        ("/live/kiosk", Some("/ui/mount/live/kiosk")),
        ("/", Some("/ui/mount/")),
        (
            "/#doc/architect/a.md",
            Some("/ui/mount/#doc/architect/a.md"),
        ),
        (
            "/doc-sync/architect/a.md",
            Some("/ui/mount/doc-sync/architect/a.md"),
        ),
        (
            "/media-file/architect/a.png",
            Some("/ui/mount/media-file/architect/a.png"),
        ),
        ("/media?type=file", Some("/ui/mount/media?type=file")),
        ("/briefs", Some("/ui/mount/briefs")),
        // Stays: already mounted, protocol-relative, relative, fragment, unknown.
        ("/ui/mount/live", None),
        ("/api/mount/items", None),
        ("//other.example/api/x", None),
        ("api/items", None),
        ("#doc/x", None),
        ("/livestock", None),
        ("/elsewhere/x", None),
        ("https://other.example/api/x", None),
    ];
    for (input, want) in cases {
        assert_eq!(p.map_path(input).as_deref(), want, "{input}");
    }
}

#[test]
fn adapt_rewrites_attributes_and_inserts_the_shim() {
    let html = concat!(
        "<!DOCTYPE html><html><head><title>t</title></head><body>",
        "<a href=\"/live\">a</a><a href='/live/kiosk'>b</a>",
        "<iframe data-src=\"/live?embed=1\"></iframe>",
        "<a href=\"http://127.0.0.1:7788/\">c</a>",
        "<a href=\"#x\">d</a><img xsrc=\"/static/a.png\">",
        "<script>var h = '<a href=\"/files/local/briefs/' + n + '\">';</script>",
        "</body></html>"
    );
    let out = prefix().adapt(html);
    assert!(out.contains("<a href=\"/ui/mount/live\">a</a>"), "{out}");
    assert!(out.contains("href='/ui/mount/live/kiosk'"), "{out}");
    assert!(out.contains("data-src=\"/ui/mount/live?embed=1\""), "{out}");
    assert!(
        out.contains("href=\"http://127.0.0.1:7788/\""),
        "cross-origin kept"
    );
    assert!(out.contains("href=\"#x\""), "fragment kept");
    assert!(
        out.contains("xsrc=\"/static/a.png\""),
        "not an attribute name"
    );
    assert!(
        out.contains("'<a href=\"/ui/mount/files/local/briefs/' + n"),
        "{out}"
    );
    let head = out.find("<head>").expect("head") + "<head>".len();
    let shim = out.find("#12717 prefix shim").expect("shim inserted");
    assert!(
        shim > head && shim < out.find("<title>").expect("title"),
        "{out}"
    );
    assert!(
        out.contains("UI = \"/ui/mount\", API = \"/api/mount\""),
        "{out}"
    );
    assert!(
        !out.contains("__UI__") && !out.contains("__EXACT__"),
        "{out}"
    );
}

#[test]
fn adapt_rewrites_the_live_page_script_literals() {
    let html = "<head></head><script>\
        if (location.pathname === \"/live/kiosk\") location.href = \"/live\";</script>";
    let out = prefix().adapt(html);
    assert!(
        out.contains("location.pathname === \"/ui/mount/live/kiosk\""),
        "{out}"
    );
    assert!(out.contains("location.href = \"/ui/mount/live\""), "{out}");
}

#[test]
fn adapt_without_a_head_prepends_the_shim() {
    let out = prefix().adapt("<p>x</p>");
    assert!(out.starts_with("<script>"), "{out}");
    assert!(out.ends_with("<p>x</p>"), "{out}");
}
