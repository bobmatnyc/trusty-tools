//! Tests for the #12127 one-time removal of the four launch keys earlier tm
//! releases wrote into `<ws>/.claude/settings.json`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::*;

/// A canonical temp root with a workspace under it.
fn fixture() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonical");
    let ws = root.join("ws");
    std::fs::create_dir_all(&ws).expect("mkdir ws");
    (dir, ws)
}

fn settings_path(ws: &Path) -> PathBuf {
    ws.join(".claude/settings.json")
}

fn marker_path(ws: &Path) -> PathBuf {
    ws.join(".trusty-mpm").join(LAUNCH_KEYS_CLEANUP_MARKER_FILE)
}

fn write_text(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).expect("read")).expect("json")
}

/// What tm wrote: the default style, the Opus pin, two skills off.
fn ours() -> TmLaunchKeys {
    TmLaunchKeys {
        output_style: "trusty-mpm".to_owned(),
        model: Some("opus".to_owned()),
        skills_off: Some(BTreeSet::from(["xlsx".to_owned(), "pdf".to_owned()])),
    }
}

/// The project file as an earlier release left it, plus the user's keys. The one
/// tip stands for an older release's list: tm's, not the current one (#13493).
const SETTINGS: &str = r#"{
  "theme": "dark",
  "outputStyle": "trusty-mpm",
  "autoMemoryEnabled": false,
  "model": "opus",
  "skillOverrides": {"xlsx": "off", "pdf": "on", "my-skill": "off"},
  "spinnerTipsOverride": {"tips": ["API → CLI → TUI: implement at the lowest layer first"]},
  "hooks": {"Stop": []}
}"#;

/// #12127 (c): each value equal to tm's goes, every other value stays and is
/// reported, and the user's keys and entries are kept.
#[test]
fn matching_launch_keys_are_removed_and_others_kept_12127() {
    let (_tmp, ws) = fixture();
    write_text(&settings_path(&ws), SETTINGS);
    let outcome = clean_tm_launch_keys_once(&ws, &ours()).expect("cleanup");
    let LaunchKeysCleanupOutcome::Cleaned { removed, kept } = outcome else {
        panic!("{outcome:?}");
    };
    let removed: BTreeSet<String> = removed.into_iter().collect();
    let expected: BTreeSet<String> = [
        "autoMemoryEnabled",
        "model",
        "outputStyle",
        "skillOverrides.xlsx",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(removed, expected);
    assert_eq!(kept, ["skillOverrides.pdf", "spinnerTipsOverride"]);
    assert_eq!(
        read_json(&settings_path(&ws)),
        json!({
            "theme": "dark",
            "skillOverrides": {"pdf": "on", "my-skill": "off"},
            "spinnerTipsOverride": {"tips": ["API → CLI → TUI: implement at the lowest layer first"]},
            "hooks": {"Stop": []}
        })
    );
    let marker = read_json(&marker_path(&ws));
    assert_eq!(marker["tier"], json!("launch-keys"));
    assert_eq!(
        marker["kept"],
        json!(["skillOverrides.pdf", "spinnerTipsOverride"])
    );

    // A different value at each scalar key stays and is reported.
    let (_tmp, ws) = fixture();
    write_text(
        &settings_path(&ws),
        r#"{"outputStyle": "mine", "autoMemoryEnabled": true, "model": "sonnet"}"#,
    );
    let outcome = clean_tm_launch_keys_once(&ws, &ours()).expect("cleanup");
    let LaunchKeysCleanupOutcome::Cleaned { removed, mut kept } = outcome else {
        panic!("{outcome:?}");
    };
    kept.sort();
    assert!(removed.is_empty(), "{removed:?}");
    assert_eq!(kept, vec!["autoMemoryEnabled", "model", "outputStyle"]);
}

/// #13493: entries equal to tm's in a file that holds no tip of tm's are the
/// user's: the file keeps every byte, with no tips and with the user's own.
#[test]
fn hand_set_skill_entries_stay_in_a_file_tm_never_wrote_13493() {
    for text in [
        r#"{"skillOverrides": {"xlsx": "off", "pdf": "off"}}"#,
        r#"{"spinnerTipsOverride": {"tips": ["mine"]}, "skillOverrides": {"xlsx": "off"}}"#,
        r#"{"spinnerTipsOverride": "mine", "skillOverrides": {"xlsx": "off"}}"#,
    ] {
        let (_tmp, ws) = fixture();
        write_text(&settings_path(&ws), text);
        clean_tm_launch_keys_once(&ws, &ours()).expect("cleanup");
        assert_eq!(read_text(&settings_path(&ws)), text);
        assert!(marker_path(&ws).exists());
    }
}

/// #12127 (c): a file holding none of tm's values is never rewritten.
#[test]
fn a_file_with_no_tm_launch_key_is_byte_identical_12127() {
    let (_tmp, ws) = fixture();
    let text = "{\"theme\":\"dark\",\n \"skillOverrides\": {\"pdf\": \"on\"}}";
    write_text(&settings_path(&ws), text);
    clean_tm_launch_keys_once(&ws, &ours()).expect("cleanup");
    assert_eq!(
        std::fs::read_to_string(settings_path(&ws)).expect("read"),
        text
    );
    assert!(marker_path(&ws).exists());
}

/// #12127 (c): the second launch reads nothing and writes nothing, even when
/// a matching value comes back.
#[test]
fn a_second_launch_key_pass_writes_nothing_12127() {
    let (_tmp, ws) = fixture();
    write_text(&settings_path(&ws), SETTINGS);
    clean_tm_launch_keys_once(&ws, &ours()).expect("first");
    write_text(&settings_path(&ws), SETTINGS);
    let outcome = clean_tm_launch_keys_once(&ws, &ours()).expect("second");
    assert_eq!(outcome, LaunchKeysCleanupOutcome::AlreadyDone);
    assert_eq!(
        std::fs::read_to_string(settings_path(&ws)).expect("read"),
        SETTINGS
    );
}

/// #12127 (c), Fail-Open Check: a parse failure is an error naming the file,
/// leaves the file and no marker, and the next launch retries.
#[test]
fn a_launch_key_parse_failure_writes_no_marker_12127() {
    let (_tmp, ws) = fixture();
    write_text(&settings_path(&ws), "{ not json");
    let err = clean_tm_launch_keys_once(&ws, &ours()).expect_err("a parse failure is an error");
    assert!(
        err.to_string()
            .contains(&settings_path(&ws).display().to_string()),
        "{err}"
    );
    assert!(!marker_path(&ws).exists());
    write_text(&settings_path(&ws), SETTINGS);
    let outcome = clean_tm_launch_keys_once(&ws, &ours()).expect("the retry runs");
    assert!(
        matches!(outcome, LaunchKeysCleanupOutcome::Cleaned { .. }),
        "{outcome:?}"
    );
    assert!(marker_path(&ws).exists());
}

/// Make `dir` read-only; `false` on a root runner, which ignores the mode.
#[cfg(unix)]
fn read_only(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).expect("chmod");
    if std::fs::write(dir.join("probe"), b"x").is_ok() {
        eprintln!("skipped: this runner can write a read-only directory");
        return false;
    }
    true
}

#[cfg(unix)]
fn writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// #12127 (c), Fail-Open Check: with the lock taken, a rewrite that cannot be
/// published is an error, the file is intact and no marker is written.
#[cfg(unix)]
#[test]
fn a_launch_key_publish_failure_writes_no_marker_12127() {
    let (_tmp, ws) = fixture();
    write_text(&settings_path(&ws), SETTINGS);
    write_text(
        &crate::core::settings_lock::lock_sidecar(&settings_path(&ws)),
        "",
    );
    let claude = ws.join(".claude");
    if !read_only(&claude) {
        return;
    }
    let result = clean_tm_launch_keys_once(&ws, &ours());
    writable(&claude);
    let err = result.expect_err("a publish failure is an error");
    assert!(matches!(err, SandboxCleanupError::Write { .. }), "{err}");
    assert!(!marker_path(&ws).exists());
    assert_eq!(
        std::fs::read_to_string(settings_path(&ws)).expect("read"),
        SETTINGS
    );
}

/// #12127 (c), Fail-Open Check: a marker that cannot be written is an error
/// and leaves no marker; the retry finds nothing left of tm's and finishes.
#[test]
fn a_launch_key_marker_failure_writes_no_marker_12127() {
    let (_tmp, ws) = fixture();
    write_text(&settings_path(&ws), SETTINGS);
    // A file where `.trusty-mpm/` goes, so the marker cannot be staged.
    write_text(&ws.join(".trusty-mpm"), "not a directory");
    let err = clean_tm_launch_keys_once(&ws, &ours()).expect_err("a marker failure is an error");
    assert!(matches!(err, SandboxCleanupError::Marker { .. }), "{err}");
    std::fs::remove_file(ws.join(".trusty-mpm")).expect("unblock");
    assert!(!marker_path(&ws).exists());
    let outcome = clean_tm_launch_keys_once(&ws, &ours()).expect("the retry runs");
    let LaunchKeysCleanupOutcome::Cleaned { removed, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(removed.is_empty(), "{removed:?}");
    assert!(marker_path(&ws).exists());
}

/// #12127 (c): a symlinked settings file is skipped, link and target intact,
/// and no marker is written.
#[cfg(unix)]
#[test]
fn a_symlinked_settings_file_keeps_its_launch_keys_12127() {
    let (_tmp, ws) = fixture();
    write_text(&settings_path(&ws), SETTINGS);
    let file = settings_path(&ws);
    let target = ws.parent().expect("root").join("dotfiles-settings.json");
    std::fs::rename(&file, &target).expect("move");
    std::os::unix::fs::symlink(&target, &file).expect("symlink");
    let outcome = clean_tm_launch_keys_once(&ws, &ours()).expect("cleanup");
    assert_eq!(
        outcome,
        LaunchKeysCleanupOutcome::SymlinkedSettings(file.clone())
    );
    assert!(
        std::fs::symlink_metadata(&file)
            .expect("lstat")
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read_to_string(&target).expect("read"), SETTINGS);
    assert!(!marker_path(&ws).exists());
}

/// #12127: no settings file is not created; the marker records it absent.
#[test]
fn a_missing_settings_file_is_marked_absent_12127() {
    let (_tmp, ws) = fixture();
    let outcome = clean_tm_launch_keys_once(&ws, &ours()).expect("cleanup");
    assert_eq!(outcome, LaunchKeysCleanupOutcome::NoSettingsFile);
    assert!(!ws.join(".claude").exists());
    assert_eq!(read_json(&marker_path(&ws))["settings"], json!("absent"));
}

/// #12127: with a partial stack detection tm's skill entries cannot be known,
/// so none is removed and the marker says so; with no model record no `model`
/// is tm's.
#[test]
fn a_partial_detection_removes_no_skill_entry_12127() {
    let (_tmp, ws) = fixture();
    write_text(&settings_path(&ws), SETTINGS);
    let unknown = TmLaunchKeys {
        model: None,
        skills_off: None,
        ..ours()
    };
    clean_tm_launch_keys_once(&ws, &unknown).expect("cleanup");
    let file = read_json(&settings_path(&ws));
    assert_eq!(file["model"], json!("opus"), "{file}");
    assert_eq!(file["skillOverrides"]["xlsx"], json!("off"), "{file}");
    assert!(file.get("outputStyle").is_none(), "{file}");
    assert_eq!(
        read_json(&marker_path(&ws))["skillOverrides"],
        json!("unknown")
    );
}

// ── #12077: tm's `statusLine` in the project files ──────────────────────────

/// Every `statusLine.command` shape a tm binary wrote: cargo bin, mise shim,
/// build tree, `/usr/local/bin`, a Cargo `deps/` artifact, and the bare names.
const TM_STATUSLINE_COMMANDS: [&str; 7] = [
    "/Users/user/.cargo/bin/tm statusline",
    "/Users/user/.local/share/mise/shims/tm statusline",
    "/Users/user/Projects/trusty-tools/target/debug/tm statusline",
    "/usr/local/bin/tm statusline",
    "/Users/user/Projects/trusty-tools/target/debug/deps/trusty_mpm-1a2b3c4d statusline",
    "tm statusline",
    "trusty-mpm statusline",
];

/// `statusLine` commands an operator set; none is tm's.
const OPERATOR_STATUSLINE_COMMANDS: [&str; 4] = [
    "bash /Users/user/.claude/statusline.sh",
    "npx ccusage statusline",
    "/Users/user/bin/my-status statusline",
    "tm statusline --compact",
];

/// A settings file with operator keys in non-sorted order around tm's
/// `statusLine`, with a final newline when `newline`.
fn with_statusline(command: &str, newline: bool) -> String {
    let end = if newline { "\n" } else { "" };
    format!(
        "{{\n  \"zeta\": 1,\n  \"statusLine\": {{\"command\":\"{command}\",\"padding\":0,\"type\":\"command\"}},\n  \"alpha\": {{\"b\": 2, \"a\": 1}}\n}}{end}"
    )
}

/// [`with_statusline`] with the `statusLine` member gone and every other
/// byte kept.
fn without_statusline(newline: bool) -> String {
    let end = if newline { "\n" } else { "" };
    format!("{{\n  \"zeta\": 1,\n  \"alpha\": {{\"b\": 2, \"a\": 1}}\n}}{end}")
}

fn local_path(ws: &Path) -> PathBuf {
    ws.join(".claude/settings.local.json")
}

fn read_text(path: &Path) -> String {
    std::fs::read_to_string(path).expect("read")
}

/// #12077 (c, e): tm's `statusLine` goes from both project files, whatever tm
/// binary shape wrote it, and the operator's other keys keep their order, their
/// formatting and the file's final-newline state.
#[test]
fn tms_statusline_is_removed_from_both_project_files_12077() {
    for command in TM_STATUSLINE_COMMANDS {
        for newline in [true, false] {
            let (_tmp, ws) = fixture();
            write_text(&settings_path(&ws), &with_statusline(command, newline));
            write_text(&local_path(&ws), &with_statusline(command, !newline));
            clean_tm_launch_keys_once(&ws, &ours()).expect("cleanup");
            assert_eq!(
                read_text(&settings_path(&ws)),
                without_statusline(newline),
                "{command}"
            );
            assert_eq!(
                read_text(&local_path(&ws)),
                without_statusline(!newline),
                "{command}"
            );
            assert!(marker_path(&ws).exists());
        }
    }
}

/// #12077 (d): an operator's `statusLine` is never touched in either project
/// file, and the pass reports it kept.
#[test]
fn an_operator_statusline_is_never_touched_in_the_project_12077() {
    for command in OPERATOR_STATUSLINE_COMMANDS {
        let (_tmp, ws) = fixture();
        let text = with_statusline(command, true);
        write_text(&settings_path(&ws), &text);
        write_text(&local_path(&ws), &text);
        let outcome = clean_tm_launch_keys_once(&ws, &ours()).expect("cleanup");
        assert_eq!(read_text(&settings_path(&ws)), text, "{command}");
        assert_eq!(read_text(&local_path(&ws)), text, "{command}");
        let LaunchKeysCleanupOutcome::Cleaned { kept, .. } = outcome else {
            panic!("{outcome:?}");
        };
        assert!(kept.iter().any(|k| k.contains("statusLine")), "{kept:?}");
    }
}

/// #12077 (c): a workspace whose 1.14.16 pass already wrote the marker, before
/// 1.14.16 then wrote tm's `statusLine`, still has it removed, once.
#[test]
fn a_marker_from_before_the_statusline_step_still_removes_it_once_12077() {
    let (_tmp, ws) = fixture();
    // The marker 1.14.16's pass wrote: no `statusLine` record.
    write_text(
        &marker_path(&ws),
        r#"{"issue":12077,"tier":"launch-keys","removed":[],"refs":12127,"kept":[]}"#,
    );
    let command = TM_STATUSLINE_COMMANDS[0];
    write_text(&settings_path(&ws), &with_statusline(command, true));
    clean_tm_launch_keys_once(&ws, &ours()).expect("cleanup");
    assert_eq!(read_text(&settings_path(&ws)), without_statusline(true));
    // Once: a tm `statusLine` the operator puts back later stays.
    write_text(&settings_path(&ws), &with_statusline(command, true));
    let outcome = clean_tm_launch_keys_once(&ws, &ours()).expect("second");
    assert_eq!(outcome, LaunchKeysCleanupOutcome::AlreadyDone);
    assert_eq!(
        read_text(&settings_path(&ws)),
        with_statusline(command, true)
    );
}

/// #12077 (e): a rewrite that removes tm's launch keys keeps the operator's
/// key order and the file's final-newline state.
#[test]
fn a_launch_key_rewrite_keeps_key_order_and_the_final_newline_12077() {
    // #13493: tm's tips mark the file as one tm wrote.
    let tips = crate::core::session_launch::tm_companion_keys()["spinnerTipsOverride"].to_string();
    for end in ["\n", ""] {
        let (_tmp, ws) = fixture();
        let text = format!(
            "{{\"zeta\": 1, \"outputStyle\": \"trusty-mpm\", \"spinnerTipsOverride\": {tips}, \"skillOverrides\": {{\"xlsx\": \"off\", \"mine\": \"off\"}}, \"alpha\": 2}}{end}"
        );
        write_text(&settings_path(&ws), &text);
        clean_tm_launch_keys_once(&ws, &ours()).expect("cleanup");
        assert_eq!(
            read_text(&settings_path(&ws)),
            format!(
                "{{\"zeta\": 1, \"skillOverrides\": {{\"mine\": \"off\"}}, \"alpha\": 2}}{end}"
            )
        );
    }
}

/// #12077 (f), Fail-Open Check: a `statusLine` strip that cannot publish is
/// an error, leaves the file intact and writes no marker; the retry finishes.
#[cfg(unix)]
#[test]
fn a_statusline_strip_publish_failure_writes_no_marker_12077() {
    let (_tmp, ws) = fixture();
    let text = with_statusline(TM_STATUSLINE_COMMANDS[0], true);
    write_text(&local_path(&ws), &text);
    write_text(
        &crate::core::settings_lock::lock_sidecar(&local_path(&ws)),
        "",
    );
    let claude = ws.join(".claude");
    if !read_only(&claude) {
        return;
    }
    let result = clean_tm_launch_keys_once(&ws, &ours());
    writable(&claude);
    let err = result.expect_err("a publish failure is an error");
    assert!(matches!(err, SandboxCleanupError::Write { .. }), "{err}");
    assert_eq!(read_text(&local_path(&ws)), text);
    assert!(!marker_path(&ws).exists());
    clean_tm_launch_keys_once(&ws, &ours()).expect("the retry runs");
    assert_eq!(read_text(&local_path(&ws)), without_statusline(true));
    assert!(marker_path(&ws).exists());
}

/// #12077 (f): a `statusLine` strip over an unparseable file is an error naming
/// it, and writes no marker.
#[test]
fn a_statusline_strip_parse_failure_writes_no_marker_12077() {
    let (_tmp, ws) = fixture();
    write_text(&local_path(&ws), "{ not json");
    let err = clean_tm_launch_keys_once(&ws, &ours()).expect_err("a parse failure is an error");
    assert!(
        err.to_string()
            .contains(&local_path(&ws).display().to_string()),
        "{err}"
    );
    assert!(!marker_path(&ws).exists());
}
