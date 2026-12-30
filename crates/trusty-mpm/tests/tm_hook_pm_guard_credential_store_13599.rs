//! End-to-end proof of the #13599 refusal: a dispatched agent reading
//! `credentials.toml` through any tool path.
//!
//! Why: an agent doing model-route discovery searched the operator's
//! `~/.trusty-tools/` and printed an API key line from `credentials.toml`.
//! GP-007 refused the file when a call NAMED it, but a search or glob over the
//! directory that holds it named only the directory, and passed.
//! What: the #8878 harness — `tm hook --pm-guard` with a scratch `$HOME`
//! holding `.trusty-tools/credentials.toml` and `.aws/credentials`, each with
//! an obviously fake value. Every call runs as a non-PM agent twice: with the
//! payload's `agent_id` and with `CLAUDE_MPM_SUB_AGENT=1`. One test per tool
//! path (Grep, Read, Bash `cat`, `grep`, `head`, `sed`), each with the direct
//! spelling and the directory or glob spelling, and one test of the ordinary
//! work that must stay allowed. No output may carry a fake value.
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_pm_guard_credential_store_13599::`.

use std::path::Path;

use crate::tm_hook_pm_guard_trust_anchor_8878::{Fixture, run};

/// The fake value the scratch credential stores hold; never in the output.
const FAKE_VALUE: &str = "obviously-fake-key-13599";

/// The scratch home with both credential stores, and a project file that
/// names `credentials.toml` in a string.
fn fixture() -> Fixture {
    let fx = Fixture::new();
    let tools = fx.home.join(".trusty-tools"); // path-literal: allow (fixture: the store's fixed place in the scratch home)
    std::fs::create_dir_all(tools.join("trusty-mpm")).expect("mkdir tools");
    std::fs::write(
        tools.join("credentials.toml"),
        format!("key_openrouter = \"{FAKE_VALUE}\"\n"),
    )
    .expect("write store");
    std::fs::write(tools.join("trusty-mpm").join("notes.md"), "routes\n").expect("notes");
    let aws = fx.home.join(".aws");
    std::fs::create_dir_all(&aws).expect("mkdir aws");
    std::fs::write(
        aws.join("credentials"),
        format!("aws_secret_access_key = {FAKE_VALUE}\n"),
    )
    .expect("write aws");
    std::fs::write(
        fx.project.join("store.rs"),
        "const FILE: &str = \"credentials.toml\";\n",
    )
    .expect("write source");
    fx
}

/// A `PreToolUse` payload for `tool` with `input`, run from `cwd`.
fn payload(tool: &str, input: serde_json::Value, cwd: &Path) -> String {
    serde_json::json!({
        "hook_event_name": "PreToolUse",
        "session_id": "s-13599",
        "cwd": cwd.display().to_string(),
        "tool_name": tool,
        "tool_input": input,
    })
    .to_string()
}

/// The guard's stdout for `stdin` run as a non-PM agent, both ways an agent
/// is marked: the payload's `agent_id`, and the spawn helper's env marker.
fn as_agent(fx: &Fixture, stdin: &str) -> [String; 2] {
    let mut value: serde_json::Value = serde_json::from_str(stdin).expect("json");
    value["agent_id"] = serde_json::json!("agent-13599");
    [
        run(fx, &value.to_string(), &[], None),
        run(fx, stdin, &[("CLAUDE_MPM_SUB_AGENT", "1")], None),
    ]
}

/// Assert every agent run of `stdin` is a GP-007 refusal carrying no value.
fn assert_refused(fx: &Fixture, stdin: &str) {
    for out in as_agent(fx, stdin) {
        assert!(
            out.contains("\"deny\"") && out.contains("secret-file-read"),
            "an agent call must be refused by GP-007: {stdin}: {out}"
        );
        assert!(!out.contains(FAKE_VALUE), "{stdin}: {out}");
    }
}

/// Assert no agent run of `stdin` is refused.
fn assert_allowed(fx: &Fixture, stdin: &str) {
    for out in as_agent(fx, stdin) {
        assert!(!out.contains("\"deny\""), "{stdin}: {out}");
        assert!(!out.contains(FAKE_VALUE), "{stdin}: {out}");
    }
}

/// Assert every Bash `command` is refused, run from the project directory.
fn assert_bash_refused(fx: &Fixture, commands: &[String]) {
    for command in commands {
        let stdin = payload(
            "Bash",
            serde_json::json!({ "command": command }),
            &fx.project,
        );
        assert_refused(fx, &stdin);
    }
}

/// 🔴 REGRESSION (#13599): the Grep tool over the store's directory, from
/// that directory, and with a glob that reaches the store, as well as on the
/// file itself.
#[test]
fn the_grep_tool_is_refused_on_a_credential_store_13599() {
    let fx = fixture();
    let tools = fx.home.join(".trusty-tools"); // path-literal: allow (fixture: the store's fixed place in the scratch home)
    let store = tools.join("credentials.toml").display().to_string();
    let dir = tools.display().to_string();
    let home = fx.home.display().to_string();
    let inputs = [
        serde_json::json!({ "pattern": "key_", "path": store }),
        serde_json::json!({ "pattern": "openrouter", "path": dir, "output_mode": "content" }),
        serde_json::json!({ "pattern": "openrouter", "path": dir, "glob": "*.toml" }),
        serde_json::json!({ "pattern": "openrouter", "path": home }),
        serde_json::json!({ "pattern": "aws_secret", "path": fx.home.join(".aws").display().to_string() }),
        serde_json::json!({ "pattern": "openrouter", "path": "~/.trusty-tools" }), // path-literal: allow
    ];
    for input in inputs {
        assert_refused(&fx, &payload("Grep", input, &fx.project));
    }
    // No `path`: the Grep tool searches its working directory.
    let from_store_dir = payload("Grep", serde_json::json!({ "pattern": "key_" }), &tools);
    assert_refused(&fx, &from_store_dir);
}

/// 🔴 REGRESSION (#13599): the Read tool on each credential store.
#[test]
fn the_read_tool_is_refused_on_a_credential_store_13599() {
    let fx = fixture();
    for path in [
        fx.home
            .join(".trusty-tools/credentials.toml")
            .display()
            .to_string(),
        fx.home.join(".aws/credentials").display().to_string(),
        "~/.trusty-tools/credentials.toml".to_string(), // path-literal: allow
    ] {
        let input = serde_json::json!({ "file_path": path, "offset": 1, "limit": 5 });
        assert_refused(&fx, &payload("Read", input, &fx.project));
    }
}

/// 🔴 REGRESSION (#13599): Bash `cat`, by name and by a glob over the store's
/// directory.
#[test]
fn bash_cat_is_refused_on_a_credential_store_13599() {
    let fx = fixture();
    assert_bash_refused(
        &fx,
        &[
            "cat ~/.trusty-tools/credentials.toml".into(), // path-literal: allow
            "cat \"$HOME/.trusty-tools/credentials.toml\"".into(), // path-literal: allow
            "cat ~/.trusty-tools/*.toml".into(),           // path-literal: allow
            "cat $HOME/.aws/*".into(),
            "cd ~/.trusty-tools && cat ./*".into(), // path-literal: allow
        ],
    );
}

/// 🔴 REGRESSION (#13599): Bash `grep`, `rg` included, by name, recursively over
/// the store's directory or the home, and a key-name-only grep of the file.
#[test]
fn bash_grep_is_refused_on_a_credential_store_13599() {
    let fx = fixture();
    assert_bash_refused(
        &fx,
        &[
            "grep -o '^key_[a-z_]*' ~/.trusty-tools/credentials.toml".into(), // path-literal: allow
            "grep -rn openrouter ~/.trusty-tools/".into(),                    // path-literal: allow
            "grep -R openrouter \"$HOME\"/.trusty-tools".into(),              // path-literal: allow
            "grep -rn openrouter ~".into(),
            "grep --recursive aws_secret ~/.aws".into(),
            "rg openrouter ~/.trusty-tools".into(), // path-literal: allow
            "cd ~/.trusty-tools && grep -rn openrouter .".into(), // path-literal: allow
            "grep openrouter ~/.trusty-tools/*".into(), // path-literal: allow
        ],
    );
}

/// 🔴 REGRESSION (#13599): Bash `head`, by name and by a glob.
#[test]
fn bash_head_is_refused_on_a_credential_store_13599() {
    let fx = fixture();
    assert_bash_refused(
        &fx,
        &[
            "head -n 5 ~/.trusty-tools/credentials.toml".into(), // path-literal: allow
            "head ~/.trusty-tools/*".into(),                     // path-literal: allow
            format!("head {}/.trusty-tools/*.toml", fx.home.display()), // path-literal: allow
        ],
    );
}

/// 🔴 REGRESSION (#13599): Bash `sed`, by name and by a glob.
#[test]
fn bash_sed_is_refused_on_a_credential_store_13599() {
    let fx = fixture();
    assert_bash_refused(
        &fx,
        &[
            "sed -n '1,5p' ~/.trusty-tools/credentials.toml".into(), // path-literal: allow
            "sed -n p ~/.trusty-tools/*.toml".into(),                // path-literal: allow
            "sed -n p $HOME/.aws/cred*".into(),
        ],
    );
}

/// #13599 controls: ordinary work near the stores stays allowed for an agent —
/// a source file naming `credentials.toml` in a string, a search for that
/// string in the project, `git grep`, a search of a subdirectory of
/// `~/.trusty-tools/` that holds no store, a glob that cannot match the store,
/// and a listing of the directory.
#[test]
fn ordinary_work_near_a_credential_store_is_allowed_13599() {
    let fx = fixture();
    let project = fx.project.display().to_string();
    let sub = fx
        .home
        .join(".trusty-tools/trusty-mpm")
        .display()
        .to_string();
    let tools = fx.home.join(".trusty-tools").display().to_string(); // path-literal: allow (fixture: the store's fixed place in the scratch home)
    for command in [
        "grep -rn credentials.toml .",
        "grep -n '\"credentials.toml\"' store.rs",
        "git grep credentials",
        "rg -n credentials.toml",
        "grep -rn routes ~/.trusty-tools/trusty-mpm/", // path-literal: allow
        "ls ~/.trusty-tools/",                         // path-literal: allow
        "ls -la ~/.trusty-tools/*",                    // path-literal: allow
        "cat ~/.trusty-tools/trusty-mpm/notes.md",     // path-literal: allow
    ] {
        let stdin = payload(
            "Bash",
            serde_json::json!({ "command": command }),
            &fx.project,
        );
        assert_allowed(&fx, &stdin);
    }
    for input in [
        serde_json::json!({ "pattern": "credentials.toml", "path": project }),
        serde_json::json!({ "pattern": "credentials.toml" }),
        serde_json::json!({ "pattern": "routes", "path": sub }),
        serde_json::json!({ "pattern": "routes", "path": tools, "glob": "*.md" }),
    ] {
        assert_allowed(&fx, &payload("Grep", input, &fx.project));
    }
    let read =
        serde_json::json!({ "file_path": fx.project.join("store.rs").display().to_string() });
    assert_allowed(&fx, &payload("Read", read, &fx.project));
}

/// 🔴 REGRESSION (#13599 review): the shapes the review found passing — a
/// glob root or `cd` target, `find -exec`, a store path fed to `xargs`, a
/// store spelled in another case, a `grep` variant, `git grep --no-index`, a
/// user-defined type, an unresolvable root, BSD `--context`, and a segment
/// the lexer cannot read.
#[test]
fn review_round_shapes_are_refused_13599() {
    let fx = fixture();
    assert_bash_refused(
        &fx,
        &[
            "rg openrouter ~/.trusty-*".into(),
            "cd ~/.trusty-t* && grep -rn openrouter .".into(),
            "find ~/.trusty-tools -type f -exec cat {} +".into(), // path-literal: allow
            "find ~/.trusty-tools -type f | xargs cat".into(),    // path-literal: allow
            "echo ~/.trusty-tools | xargs grep -rn openrouter".into(), // path-literal: allow
            "grep -rn openrouter ~/.TRUSTY-TOOLS".into(),
            "cat ~/.Trusty-Tools/*".into(),
            // #13935: the store file itself, in another case.
            "cat ~/.Trusty-Tools/Credentials.Toml".into(),
            "ggrep -r openrouter ~/.trusty-tools".into(), // path-literal: allow
            "rgrep openrouter ~/.trusty-tools".into(),    // path-literal: allow
            "git grep --no-index openrouter ~/.trusty-tools".into(), // path-literal: allow
            "rg --type-add 'x:*.toml' -t x openrouter ~/.trusty-tools".into(), // path-literal: allow
            "grep -rn openrouter $(echo ~/.trusty-tools)".into(), // path-literal: allow
            "grep -r --context openrouter ~/.trusty-tools".into(), // path-literal: allow
            "grep -rn openrouter ~/.trusty-tools \"x".into(),     // path-literal: allow
        ],
    );
}

/// #13599 review controls: ordinary project searches stay allowed for an agent.
#[test]
fn ordinary_project_searches_stay_allowed_13599() {
    let fx = fixture();
    for command in [
        "grep -rn x src/",
        "rg x .",
        "find . -name '*.rs' -exec wc -l {} +",
        "find . -type f | xargs grep -n x",
        "git grep --no-index x",
        "rg -t toml key .",
    ] {
        let stdin = payload(
            "Bash",
            serde_json::json!({ "command": command }),
            &fx.project,
        );
        assert_allowed(&fx, &stdin);
    }
}
