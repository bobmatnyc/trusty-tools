//! #12419: rule 1 judges a Bash write to a project `.claude/settings*.json`
//! by the written content, as it judges an Edit, when that content is known.

use std::path::Path;

use serde_json::json;
use tempfile::TempDir;

use super::*;

/// Project settings with hook entries but no guard entry.
const PLAIN: &str = r#"{"hooks": {"PreToolUse": [{"hooks": [{"command": "claude-hook pre"}]}]}}"#;

/// Project settings carrying the guard entry.
const GUARDED: &str =
    r#"{"hooks": {"PreToolUse": [{"hooks": [{"command": "tm hook --pm-guard"}]}]}}"#;

/// A home with a project `repo/.claude/settings.json` holding `existing`;
/// the session runs in `repo`.
fn project(existing: &str) -> (TempDir, GuardEnv) {
    let h = tempfile::tempdir().expect("tempdir");
    let repo = h.path().join("repo");
    std::fs::create_dir_all(repo.join(".claude")).expect("mkdir");
    std::fs::write(repo.join(".claude/settings.json"), existing).expect("write");
    let env = GuardEnv {
        home: h.path().to_path_buf(),
        project_dir: None,
        cwd: repo,
        r5_allow: Vec::new(),
        architect: false,
        binding: Binding::unbound(),
    };
    (h, env)
}

fn rule(cmd: &str, env: &GuardEnv) -> Option<&'static str> {
    evaluate("Bash", &json!({ "command": cmd }), env)
        .0
        .map(|h| h.rule)
}

fn write(env: &GuardEnv, rel: &str, text: &str) {
    std::fs::write(Path::new(&env.cwd).join(rel), text).expect("write source");
}

/// #12419: the logged shapes, sanitised: a rename of a prepared file over the
/// project settings, and literal content written by heredoc, `echo` and
/// `printf`, none of which names the guard.
#[test]
fn a_bash_write_of_known_plain_content_to_project_settings_is_allowed_12419() {
    let (_h, env) = project(PLAIN);
    write(&env, ".claude/settings.json.new", PLAIN);
    for cmd in [
        "mv .claude/settings.json.new .claude/settings.json",
        "cp .claude/settings.json.new .claude/settings.json",
        "cat > .claude/settings.json <<'EOF'\n{\"permissions\": {\"allow\": [\"Bash(ls)\"]}}\nEOF",
        "cat <<'EOF' > sb/.claude/settings.local.json\n{\"hooks\": {}}\nEOF",
        "echo '{\"permissions\": {}}' > .claude/settings.local.json",
        "printf '{}' > .claude/settings.json",
    ] {
        assert_eq!(rule(cmd, &env), None, "{cmd}");
    }
}

/// #12419: a write is still refused when the file holds the guard entry, when
/// the new content names it, and when the content is not knowable (fail
/// closed); user-tier settings stay an anchor whatever is written.
#[test]
fn a_bash_write_to_project_settings_still_refuses_12419() {
    let (_h, env) = project(PLAIN);
    write(&env, "guarded.json", GUARDED);
    write(&env, "in.json", PLAIN);
    for cmd in [
        // The new content names the guard.
        "mv guarded.json .claude/settings.json",
        "cat > .claude/settings.json <<'EOF'\n{\"c\": \"tm hook --pm-guard\"}\nEOF",
        "echo '{\"c\": \"tm hook --pm-guard\"}' > .claude/settings.json",
        // The content is not knowable from the command.
        "cat in.json > .claude/settings.json",
        "jq . in.json > .claude/settings.json",
        "echo \"$X\" > .claude/settings.json",
        "printf '%s' \"{}\" > .claude/settings.json",
        "echo -e '\\x7b}' > .claude/settings.json",
        "cat > .claude/settings.json <<EOF\n{\"c\": \"$X\"}\nEOF",
        "cat <<'EOF' | tee .claude/settings.json\n{}\nEOF",
        "sed -i '' s/a/b/ .claude/settings.json",
        "mv missing.json .claude/settings.json",
        "cp in.json in.json .claude/settings.json",
        // User-tier settings are an anchor whatever the content.
        "cat > ~/.claude/settings.json <<'EOF'\n{}\nEOF",
        "echo '{}' > ~/.claude/settings.local.json",
    ] {
        assert_eq!(rule(cmd, &env), Some("R1"), "{cmd}");
    }
    // The file on disk already names the guard: any write is refused.
    let (_h, env) = project(GUARDED);
    assert_eq!(rule("echo '{}' > .claude/settings.json", &env), Some("R1"));
}
