//! A stand-in for the `codex` program (#14516): a shell script that answers
//! `app-server` as the schema of 0.171.0 says and logs every other call.
//!
//! The real program never runs, and nothing outside the given directory is read.

// Each test program uses a part of it.
#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// The answer to `threadSection/list`: one section named `Pinned` between two others.
pub const SECTIONS: &str = r#"{"data": [{"id": "s-0", "name": "Work", "appearance": null}, {"id": "s-1", "name": "Pinned"}, {"id": "s-2", "name": "pinned"}], "nextCursor": null}"#;

/// Writes `queue.sh`, which logs its arguments and stdin as one record of `calls`
/// and then runs `then`. As `app-server` it answers each request of `asked` with
/// the files that [`pin`], [`sections`] and [`hook`] write.
pub fn stub(dir: &Path, then: &str) {
    let script = r#"cd 'DIR' || exit 9
if [ "$1" = app-server ]; then
  echo "$*" >> asked
  echo '{"method": "remoteControl/status/changed", "params": {"status": "disabled"}}'
  while IFS= read -r line; do
    printf '%s\n' "$line" >> asked
    case "$line" in
      *'"initialize"'*) echo '{"id": 1, "result": {"codexHome": "/h", "platformFamily": "unix", "platformOs": "macos", "userAgent": "u"}}' ;;
      *'"threadSection/list"'*) . ./sections.sh ;;
      *'"thread/list"'*) . ./threads.sh ;;
      *'"hooks/list"'*) . ./hooks.sh ;;
    esac
  done
  exit 0
fi
printf '%s\036' "$* stdin=[$(cat)]" >> calls
"#;
    let script = script.replace("DIR", &dir.display().to_string());
    fs::write(dir.join("queue.sh"), format!("{script}{then}\n")).unwrap();
}

/// What the script does when it is asked for the sections.
pub fn sections(dir: &Path, script: &str) {
    replace(dir, "sections.sh", script);
}

/// What the script does when it is asked for the thread.
pub fn threads(dir: &Path, script: &str) {
    replace(dir, "threads.sh", script);
}

/// Codex has exactly these threads in its section `Pinned`, all since long ago; an
/// archived one is not listed.
pub fn pin(dir: &Path, pinned: &[&str]) {
    sections(
        dir,
        &format!("echo '{{\"id\": 2, \"result\": {SECTIONS}}}'"),
    );
    let mut script =
        "[ -e since ] || printf ', \"sectionEnteredAt\": %s' \"$(date +%s)\" > since\nrow=\n"
            .to_owned();
    let cwd = dir.display();
    for t in pinned {
        script.push_str(&format!(
            "case \"$line\" in *'\"includedThreadIds\": [\"{t}\"]'*) \
             row='{{\"id\": \"{t}\", \"cwd\": \"{cwd}\", \"section\": {{\"id\": \"s-1\", \"name\": \"Pinned\"}}'$(cat since)'}}' ;; esac\n"
        ));
    }
    script.push_str(
        "printf '{\"id\": 3, \"result\": {\"data\": [%s], \"nextCursor\": null}}\\n' \"$row\"",
    );
    threads(dir, &script);
    since(dir, Some("1000"));
}

/// The folder the hook files belong in, with `CODEX_HOME` as [`home`] says.
pub fn hook_folder(dir: &Path) -> PathBuf {
    home(dir).join("architect-hook")
}

/// The made-up `CODEX_HOME`.
pub fn home(dir: &Path) -> PathBuf {
    dir.join("codex-home")
}

/// One of the two hook files as the crate ships it.
pub fn hook_file(name: &str) -> Vec<u8> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/mcp/codex_hook");
    fs::read(src.join(name)).unwrap()
}

/// The hook that guards the threads is in place, on and trusted.
pub fn hook(dir: &Path) {
    let folder = hook_folder(dir);
    fs::create_dir_all(&folder).unwrap();
    for (name, mode) in [("guard.sh", 0o755), ("pin_hook.py", 0o644)] {
        fs::write(folder.join(name), hook_file(name)).unwrap();
        fs::set_permissions(folder.join(name), fs::Permissions::from_mode(mode)).unwrap();
    }
    hooks(dir, &[hook_row(dir)]);
}

/// Our hook as `hooks/list` of 0.171.0 shows it.
pub fn hook_row(dir: &Path) -> Value {
    json!({"key": "/h/config.toml:user_prompt_submit:0:0", "eventName": "userPromptSubmit",
        "handlerType": "command", "command": hook_folder(dir).join("guard.sh"), "async": false,
        "matcher": null, "timeoutSec": 30, "source": "user", "enabled": true,
        "isManaged": false, "currentHash": "sha256:0", "trustStatus": "trusted"})
}

/// Codex lists these hooks for the folder of every thread.
pub fn hooks(dir: &Path, rows: &[Value]) {
    let answer = json!({"id": 4, "result": {"data": [
        {"cwd": dir, "hooks": rows, "errors": [], "warnings": []}]}});
    hooks_script(dir, &format!("echo '{answer}'"));
}

/// What the script does when it is asked for the hooks.
pub fn hooks_script(dir: &Path, script: &str) {
    replace(dir, "hooks.sh", script);
}

/// The threads stay in the section and are archived: only a question that leaves
/// archived ones out does not get them.
pub fn archive(dir: &Path) {
    let live = fs::read_to_string(dir.join("threads.sh")).unwrap();
    let none = r#"echo '{"id": 3, "result": {"data": [], "nextCursor": null}}'"#;
    threads(
        dir,
        &format!("case \"$line\" in *'\"archived\": false'*) {none} ;; *) {live} ;; esac"),
    );
}

/// What `sectionEnteredAt` of every pinned thread is from now on: this JSON text,
/// or no such field.
pub fn since(dir: &Path, value: Option<&str>) {
    let field = value.map_or_else(String::new, |v| format!(", \"sectionEnteredAt\": {v}"));
    replace(dir, "since", &field);
}

/// Every pinned thread came into the section in the second of the next question.
pub fn since_next_question(dir: &Path) {
    fs::remove_file(dir.join("since")).unwrap();
}

/// The questions so far: how often the program was started as `app-server`.
pub fn asked(dir: &Path) -> usize {
    let log = fs::read_to_string(dir.join("asked")).unwrap_or_default();
    log.lines().filter(|l| l.starts_with("app-server")).count()
}

/// The script may be read at any moment, so it is replaced as a whole.
fn replace(dir: &Path, name: &str, script: &str) {
    fs::write(dir.join("new-script"), format!("{script}\n")).unwrap();
    fs::rename(dir.join("new-script"), dir.join(name)).unwrap();
}
