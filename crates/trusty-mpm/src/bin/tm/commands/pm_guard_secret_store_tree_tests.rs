//! Tests for the #13599 credential-store tree rule.

use super::*;
use serde_json::json;

/// The synthetic home every case resolves `~` and `$HOME` from.
const HOME: &str = "/home/user";

/// The verdict for a Bash `command` run from `cwd`.
fn bash(command: &str, cwd: &str) -> Option<String> {
    let input = json!({ "command": command });
    store_tree_read_at("Bash", Some(&input), Some(Path::new(cwd)), Path::new(HOME))
}

/// The verdict for a `Grep` tool call with `input`, run from `cwd`.
fn grep(input: Value, cwd: &str) -> Option<String> {
    store_tree_read_at("Grep", Some(&input), Some(Path::new(cwd)), Path::new(HOME))
}

#[test]
fn refuses_a_search_rooted_at_or_above_a_store_13599() {
    for command in [
        "grep -rn openrouter ~/.trusty-tools/", // path-literal: allow
        "grep -R key $HOME/.trusty-tools",      // path-literal: allow
        "egrep --recursive key ${HOME}/.trusty-tools", // path-literal: allow
        "grep -d recurse key ~ --directories=recurse",
        "rg openrouter ~",
        "ag key /",
        "rg key ~/.aws",
        "rg key ~/.trusty-tools/trusty-mpm/..", // path-literal: allow
        "cd ~/.trusty-tools && grep -rn key .", // path-literal: allow
        "cd && rg key",
        "rg -g '!*.md' key ~/.trusty-tools", // path-literal: allow
        "sh -c 'grep -rn key ~/.trusty-tools'", // path-literal: allow
    ] {
        let reason = bash(command, "/work/proj");
        assert!(reason.is_some(), "must refuse: {command}");
        assert!(
            reason.is_some_and(|r| r.contains("#13599") && r.contains("~/.")),
            "{command}"
        );
    }
    for input in [
        json!({ "pattern": "k", "path": "/home/user/.trusty-tools" }),
        json!({ "pattern": "k", "path": "~/.trusty-tools/" }), // path-literal: allow
        json!({ "pattern": "k", "path": "/home/user", "glob": "*.toml" }),
        json!({ "pattern": "k", "path": "/home", "glob": "**" }),
        json!({ "pattern": "k", "path": "/home/user/.aws", "glob": "cred*" }),
        json!({ "pattern": "k", "path": "/home/user/.trusty-tools", "type": "toml" }),
    ] {
        assert!(grep(input.clone(), "/work/proj").is_some(), "{input}");
    }
    // No `path`: the tool searches its working directory.
    assert!(grep(json!({ "pattern": "k" }), "/home/user/.trusty-tools").is_some());
}

/// #13599: an option's value is neither the pattern nor a root, in every
/// spelling of the option.
#[test]
fn reads_search_option_values_in_every_spelling_13599() {
    for command in [
        "rg --glob '!*.md' key ~/.trusty-tools", // path-literal: allow
        "rg --glob=!*.md key ~/.trusty-tools",   // path-literal: allow
        "rg --iglob '!*.md' key ~",
        "rg -t toml key ~/.trusty-tools", // path-literal: allow
        "rg -e key -g '!*.md' ~/.trusty-tools", // path-literal: allow
        "rg -A3 key ~",
        "grep -rn --include '*.toml' key ~",
        "grep -rne key ~/.trusty-tools",    // path-literal: allow
        "grep -r -A 3 key ~/.trusty-tools", // path-literal: allow
        "grep -r -- -key ~/.trusty-tools",  // path-literal: allow
    ] {
        assert!(
            bash(command, "/work/proj").is_some(),
            "must refuse: {command}"
        );
    }
    for command in [
        "rg -A 3 -g '*.md' key ~/.trusty-tools", // path-literal: allow
        "rg --type rust key ~",
        "rg -e cred -g '*.rs' ~",
        "grep -rn -e key --include=*.md ~/.trusty-tools", // path-literal: allow
    ] {
        assert_eq!(bash(command, "/work/proj"), None, "{command}");
    }
    // A filter glob is not a path: from the home, it names no store.
    assert_eq!(bash("rg -g '**/*.rs' key src", HOME), None);
}

#[test]
fn refuses_a_glob_that_can_expand_onto_a_store_13599() {
    for command in [
        "cat ~/.trusty-tools/*.toml",                // path-literal: allow
        "head ~/.trusty-tools/*",                    // path-literal: allow
        "sed -n p ~/.trusty-tools/c?edentials.toml", // path-literal: allow
        "cat ~/.trusty-tools/[a-c]*",                // path-literal: allow
        "cat ~/.trusty-tools/{a,credentials}.toml",  // path-literal: allow
        "cat $HOME/.aws/*",
        "cat ~/**/credentials*",
        "cd ~/.trusty-tools; cat ./*", // path-literal: allow
        "grep key ~/.trusty-tools/*",  // path-literal: allow
    ] {
        assert!(
            bash(command, "/work/proj").is_some(),
            "must refuse: {command}"
        );
    }
}

#[test]
fn allows_ordinary_work_near_a_store_13599() {
    for command in [
        "grep -rn credentials.toml .",
        "rg -n credentials.toml",
        "git grep credentials",
        "grep -rn routes ~/.trusty-tools/trusty-mpm/", // path-literal: allow
        "rg key ~/.trusty-tools/trusty-mpm",           // path-literal: allow
        "grep -n key ~/.trusty-tools/trusty-mpm/config.toml", // path-literal: allow
        "grep key ~/.trusty-tools",                    // path-literal: allow
        "ls ~/.trusty-tools/",                         // path-literal: allow
        "ls -la ~/.trusty-tools/*",                    // path-literal: allow
        "echo ~/.trusty-tools/*",                      // path-literal: allow
        "cat ~/.trusty-tools/*.md",                    // path-literal: allow
        "cat ~/notes/*",
        "rg -g '*.md' key ~/.trusty-tools", // path-literal: allow
        "grep -rn --include='*.rs' key ~",
        "rg -t rust key ~",
        "cd ~/.trusty-tools/trusty-mpm && grep -rn key .", // path-literal: allow
        "grep -rn '^key_[a-z_]*' src/",
    ] {
        assert_eq!(bash(command, "/work/proj"), None, "{command}");
    }
    for input in [
        json!({ "pattern": "credentials.toml", "path": "/work/proj" }),
        json!({ "pattern": "credentials.toml" }),
        json!({ "pattern": "k", "path": "/home/user/.trusty-tools/trusty-mpm" }),
        json!({ "pattern": "k", "path": "/home/user/.trusty-tools", "glob": "*.md" }),
        json!({ "pattern": "k", "path": "/home/user", "type": "rust" }),
    ] {
        assert_eq!(grep(input.clone(), "/work/proj"), None, "{input}");
    }
    let read = json!({ "file_path": "/home/user/.trusty-tools/trusty-mpm/notes.md" });
    assert_eq!(
        store_tree_read_at("Read", Some(&read), None, Path::new(HOME)),
        None
    );
}
