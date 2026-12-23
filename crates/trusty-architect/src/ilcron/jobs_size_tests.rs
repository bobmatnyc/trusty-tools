//! #12433: il-cron's size bar is 8 KB by default, with a per-session
//! `size_bar` override.

use super::*;

/// One project entry whose state file holds `bytes` bytes.
fn entry(dir: &Path, name: &str, bytes: usize, bar: Option<i64>) -> String {
    let path = dir.join(format!("{name}.json"));
    std::fs::write(&path, "x".repeat(bytes)).expect("state file");
    let bar = bar.map_or(String::new(), |b| format!(", \"size_bar\": {b}"));
    format!(
        "{{\"name\": \"{name}\", \"project\": \"/p\", \"state_path\": \"{}\"{bar}}}",
        path.display()
    )
}

fn check(entries: &[String]) -> (bool, String) {
    let sched = Json::parse(&format!("{{\"sessions\": [{}]}}", entries.join(", "))).expect("sched");
    size_check(&sched).expect("size check")
}

#[test]
fn size_bar_defaults_to_8_kb_with_a_per_session_override() {
    assert_eq!(SIZE_WARN, 8192);
    let dir = tempfile::tempdir().expect("tempdir");
    let d = dir.path();
    assert_eq!(
        check(&[entry(d, "tm-a", 8192, None)]),
        (true, "all within size bars".to_owned())
    );
    let (ok, text) = check(&[entry(d, "tm-b", 8193, None)]);
    assert!(!ok, "{text}");
    assert!(
        text.contains("(8 KB default, per-session size_bar)"),
        "{text}"
    );
    assert!(text.contains("tm-b 8193B"), "{text}");
    assert!(check(&[entry(d, "tm-c", 8193, Some(10_000))]).0);
    let (ok, text) = check(&[entry(d, "tm-d", 101, Some(100))]);
    assert!(!ok && text.contains("tm-d 101B"), "{text}");
}
