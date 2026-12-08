//! Expected values printed by the frozen `secondary_audit.py` / `secondary_users.py` (#12286).

use super::*;

#[test]
fn redact_matches_python_token_patterns() {
    let a = |n: usize, c: &str| c.repeat(n);
    let cases: Vec<(String, String)> = vec![
        (format!("ghp_{}", a(19, "a")), format!("ghp_{}", a(19, "a"))),
        (format!("xghp_{}", a(10, "A1")), "x[REDACTED]".into()),
        ("xoxb-1234567890".into(), "[REDACTED]".into()),
        ("xoxq-1234567890".into(), "xoxq-1234567890".into()),
        (format!("AKIA{}", a(20, "A")), "[REDACTED]AAAA".into()),
        (format!("sk-{}", a(15, "a")), format!("sk-{}", a(15, "a"))),
        (format!("sk-{}", a(16, "_")), "[REDACTED]".into()),
        (format!("Bearer  {}", a(6, "a.b")), "[REDACTED]".into()),
        (
            format!("Bearer{}", a(20, "x")),
            format!("Bearer{}", a(20, "x")),
        ),
        (format!("z{}", a(40, "a")), "[REDACTED]".into()),
        (format!(" {}_", a(32, "a")), format!(" {}_", a(32, "a"))),
        (format!(" {}-", a(32, "f")), " [REDACTED]-".into()),
        (a(45, "+"), a(45, "+")),
        (format!("x+{}", a(39, "a")), "x+[REDACTED]".into()),
        (a(30, "+a"), "+[REDACTED]".into()),
        (format!("/{}é", a(40, "a")), format!("/{}é", a(40, "a"))),
        (format!("ab{}é", a(25, "+a")), "[REDACTED]aé".into()),
        (format!("é{}a", a(41, "+")), "é[REDACTED]".into()),
        (
            format!("tok ghp_{} and AKIA0123456789ABCDEF9", a(22, "b")),
            "tok [REDACTED] and [REDACTED]9".into(),
        ),
    ];
    for (input, want) in cases {
        assert_eq!(redact(&input), want, "{input}");
    }
}

#[test]
fn neutralise_matches_python_marker() {
    for (input, want) in [
        ("[Architect] hi", "(escaped marker: Architect) hi"),
        ("[x\n Architect]", "[x\n Architect]"),
        (
            "a [b [SECONDARY USER z] c",
            "a (escaped marker: b [SECONDARY USER z) c",
        ),
        ("[via codex]", "(escaped marker: via codex)"),
        ("[supervisor", "[supervisor"),
        ("[ArchİtecT]", "(escaped marker: ArchİtecT)"),
        ("````", "'''`"),
    ] {
        assert_eq!(neutralise(input), want, "{input:?}");
    }
}

#[test]
fn deny_patterns_match_python() {
    let first = |c: &str| {
        let low: Vec<char> = c.to_lowercase().chars().collect();
        (0..DENY_PATTERNS.len()).find(|&n| deny_pattern(n, &low))
    };
    for (c, want) in [
        ("git  push", Some(1)),
        ("git pushx", None),
        ("xgit push", None),
        ("gh pr merge", Some(0)),
        ("gh pr merged", Some(0)),
        ("killall x", Some(3)),
        ("pkill", Some(3)),
        ("skill x", None),
        ("cat a.env", Some(6)),
        ("cat .env_x", None),
        ("cat .env-x", Some(6)),
        ("x owner/", Some(5)),
        ("\"owner/", Some(5)),
        ("bowner/", None),
        ("git\u{a0}tag", Some(1)),
        ("launchctl2", None),
    ] {
        assert_eq!(first(c), want, "{c:?}");
    }
    for (p, want) in [
        ("/a/owner/x", true),
        ("owner/x", true),
        ("xowner/x", false),
        (".env", true),
        ("a/.envx", false),
        ("local/users/", true),
        ("local/users", false),
        (".ssh", true),
    ] {
        assert_eq!(sensitive_path(p), want, "{p}");
    }
}

#[test]
fn reply_patterns_match_python() {
    assert_eq!(
        session_names("tm-a-b- tm-x xtm-y (tm-9)"),
        vec!["tm-a-b", "tm-x", "tm-9"]
    );
    assert_eq!(
        find_class("class: 1 x CLASS:\tReview"),
        Some("Review".into())
    );
    assert_eq!(find_req("xreq r9; req  r1-b"), Some("r1-b".into()));
    assert!(money_or_goal("$ 5") && money_or_goal("P1a") && !money_or_goal("P1l"));
    assert!(private_path("(owner/x") && !private_path("nonlocal/x"));
}
