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

/// Assert every Bash `command`, run from `/work/proj`, is refused.
fn assert_refused(commands: &[&str]) {
    for command in commands {
        let reason = bash(command, "/work/proj");
        assert!(
            reason.as_deref().is_some_and(|r| r.contains("#13599")),
            "must refuse: {command}"
        );
    }
}

/// Assert every Bash `command`, run from `/work/proj`, is allowed.
fn assert_allowed(commands: &[&str]) {
    for command in commands {
        assert_eq!(bash(command, "/work/proj"), None, "{command}");
    }
}

/// #13599 review item 1: a glob search root or `cd` target that can expand
/// onto a store's directory, or a directory above it, is that directory.
#[test]
fn refuses_a_glob_search_root_or_cd_target_13599() {
    assert_refused(&[
        "rg openrouter ~/.trusty-*",
        "grep -rn key ~/.*",
        "grep -rn key /hom?/*",
        "rg key ~/.trusty-t{o,x}ols",
        "cd ~/.trusty-t* && grep -rn key .",
        "cd ~/.aw? && rg key",
    ]);
    assert_allowed(&[
        "rg key ~/.trusty-t*/trusty-mpm",
        "rg key ~/notes*",
        "grep -rn key src/*",
    ]);
}

/// #13599 review item 2: `find` with an exec action, and a store path fed to
/// `xargs` through a pipe.
#[test]
fn refuses_find_exec_and_xargs_fed_store_paths_13599() {
    assert_refused(&[
        "find ~/.trusty-tools -type f -exec cat {} +", // path-literal: allow
        "find ~ -name '*.toml' -execdir grep key {} +",
        "find -L ~/.aws -ok cat {} +",
        "cd ~ && find . -type f -exec head {} +",
        "find ~/.trusty-tools -type f | xargs cat", // path-literal: allow
        "echo ~/.trusty-tools | xargs grep -rn openrouter", // path-literal: allow
        "cd ~ && find | sort | xargs cat",
        "sh -c 'find ~/.trusty-tools | xargs cat'", // path-literal: allow
        // #13599 delta review: `|&` is a pipe.
        "find ~/.trusty-tools -type f |& xargs cat", // path-literal: allow
    ]);
    assert_allowed(&[
        "find . -name '*.rs' -exec wc -l {} +",
        "find ~/.trusty-tools -name '*.toml'", // path-literal: allow
        "find ~/.trusty-tools/trusty-mpm -type f -exec cat {} +", // path-literal: allow
        "git ls-files | xargs wc -l",
        "find src -name '*.rs' | xargs grep -n todo",
    ]);
}

/// #13599 review item 3: a case-insensitive volume reaches the store under
/// any spelling of its case.
#[test]
fn refuses_a_store_spelled_in_another_case_13599() {
    assert_refused(&[
        "grep -rn key ~/.TRUSTY-TOOLS",
        "cat ~/.Trusty-Tools/*",
        "rg key /HOME/USER",
    ]);
    let input = json!({ "pattern": "k", "path": "/home/user/.AWS" });
    assert!(grep(input, "/work/proj").is_some());
}

/// #13599 review item 4: every `grep` variant, and `git grep --no-index`.
#[test]
fn refuses_every_grep_variant_and_git_grep_no_index_13599() {
    assert_refused(&[
        "ggrep -r key ~",
        "zgrep -r key ~/.trusty-tools", // path-literal: allow
        "ugrep -r key ~",
        "ug -rn key ~/.aws",
        "rgrep key ~/.trusty-tools",               // path-literal: allow
        "git grep --no-index key ~/.trusty-tools", // path-literal: allow
        "cd ~ && git grep --no-index key",
        "git -C ~ grep --no-index key",
    ]);
    assert_allowed(&[
        "git grep key",
        "git grep --no-index key src",
        "rgrep key src",
        "zgrep key ~/.trusty-tools/trusty-mpm/log.gz", // path-literal: allow
    ]);
}

/// #13599 review item 5: a user-defined type, and a case-insensitive glob,
/// can select the store.
#[test]
fn custom_types_and_case_insensitive_globs_do_not_lift_13599() {
    assert_refused(&[
        "rg --type-add 'x:*.toml' -t x key ~/.trusty-tools", // path-literal: allow
        "ack --type-set x:ext:toml -t x key ~/.trusty-tools", // path-literal: allow
        "rg --type-clear md --type-add 'md:*.toml' -t md key ~",
        "rg --iglob '*.TOML' key ~/.trusty-tools", // path-literal: allow
        "rg --glob-case-insensitive -g '*.TOML' key ~",
    ]);
    assert_allowed(&["rg -t rust key ~", "rg --iglob '*.MD' key ~"]);
}

/// #13599 review item 6: an agent's glob is matched in polynomial time, so a
/// run of stars cannot hang the hook.
#[test]
fn agent_globs_match_in_polynomial_time_13599() {
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let stars = "*".repeat(60);
        let miss = bash(&format!("cat ~/.trusty-tools/{stars}z"), "/work/proj"); // path-literal: allow
        let hit = bash(&format!("cat ~/.trusty-tools/{stars}l"), "/work/proj"); // path-literal: allow
        let deep = bash(&format!("cat ~/{}z", "**/".repeat(60)), "/work/proj");
        let _ = send.send((miss, hit, deep));
    });
    let (miss, hit, deep) = receive
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("a 60-star glob must be judged within 5 seconds");
    assert_eq!(miss, None);
    assert!(hit.is_some());
    assert_eq!(deep, None);
}

/// #13599 review item 7: a `~name` root, a relative root after a `cd` the
/// guard cannot resolve, and a command-substitution root.
#[test]
fn refuses_unresolvable_roots_13599() {
    assert_refused(&[
        "grep -rn key ~user/.trusty-tools", // path-literal: allow
        "cd $WORK && grep -rn key .trusty-tools",
        "cd - && rg key",
        "grep -rn key $(echo ~/.trusty-tools)", // path-literal: allow
        "grep -rn key `echo ~`",
        "find $(echo ~) -type f -exec cat {} +",
        // #13599 delta review: a `$` variable the guard cannot resolve.
        "grep -rn openrouter ${HOME%/}",
        "cd ~ && grep -rn openrouter $PWD",
        "D=~; grep -rn openrouter $D",
        "find $D -type f -exec cat {} +",
        "grep -rn openrouter $HOME/../$USER",
    ]);
    assert_allowed(&[
        "grep -rn key ~other/src",
        "cd $WORK && grep -n key file",
        "cd $WORK && grep -rn key /work/proj/src",
    ]);
}

/// #13599 delta review: a command substitution feeding a reader a path
/// that reaches a store.
#[test]
fn refuses_a_command_substitution_feeding_a_reader_13599() {
    assert_refused(&[
        "cat $(find ~/.trusty-tools -type f)", // path-literal: allow
        "grep openrouter $(find ~/.aws -type f)",
    ]);
    assert_allowed(&["cat $(find src -name '*.rs')", "wc -l $(git ls-files)"]);
}

/// #13599 delta review 2: a substitution with no path argument reads the
/// directory an earlier `cd` moved to.
#[test]
fn refuses_a_command_substitution_after_a_cd_to_a_store_13599() {
    assert_refused(&[
        "cd ~/.trusty-tools && grep openrouter $(ls)", // path-literal: allow
        "cd ~/.aws && cat $(ls)",
        "cd ~ && cat $(find -type f)",
    ]);
    assert_allowed(&["cd src && cat $(ls)"]);
}

/// #13599 delta review 2: a double-quoted substitution is one word; its
/// inner words are checked.
#[test]
fn refuses_a_quoted_command_substitution_feeding_a_reader_13599() {
    assert_refused(&["cat \"$(find ~/.aws -type f -print -quit)\""]);
    assert_allowed(&["cat \"$(git ls-files src)\""]);
}

/// #13599 review item 8: BSD `grep --context` takes an optional value, so the
/// word after it is not consumed.
#[test]
fn a_bsd_grep_context_flag_takes_no_value_13599() {
    assert_refused(&[
        "grep -r --context key ~/.trusty-tools", // path-literal: allow
        "grep -r --context=3 key ~/.trusty-tools", // path-literal: allow
    ]);
}

/// #13599 review item 9: a segment the lexer cannot read is refused when one
/// of its words reaches a store.
#[test]
fn refuses_an_unparsable_segment_that_names_a_store_13599() {
    assert_refused(&[
        "grep -rn key ~/.trusty-tools \"x", // path-literal: allow
        "cat ~/.trusty-tools/* 'x",         // path-literal: allow
    ]);
    assert_allowed(&["grep -rn key src \"x"]);
}

/// #13599 review: ordinary project searches stay allowed.
#[test]
fn allows_ordinary_project_searches_13599() {
    assert_allowed(&[
        "grep -rn x src/",
        "rg x .",
        "rg x",
        "find . -name '*.rs' -exec wc -l {} +",
        "find . -type f | xargs grep -n x",
        "rg -t toml key .",
        "git grep --no-index x",
        "ugrep -rn x src",
        "cd src && grep -rn x .",
        "cd .. && rg x proj",
    ]);
}

/// #13935: a pipeline stage the lexer cannot read, behind a pipe fed a word
/// that reaches a store, may run `xargs`.
#[test]
fn an_unparsable_stage_after_a_fed_pipe_is_refused_13935() {
    assert_refused(&[
        "ls ~/.trusty-tools | xargs 'cat",  // path-literal: allow
        "ls ~/.trusty-tools | xargs \"cat", // path-literal: allow
        "echo ~/.trusty-tools | env 'x",    // path-literal: allow
        "find ~/.aws -type f | sort | xargs 'cat",
    ]);
    assert_allowed(&["echo hi | xargs 'cat", "find . -type f | xargs grep -n x"]);
}

/// #13935: `getopt_long` takes a unique abbreviation of grep's recursion
/// options, and of `--directories`.
#[test]
fn refuses_an_abbreviated_recursive_flag_13935() {
    assert_refused(&[
        "grep --rec openrouter ~",
        "grep --recu key ~",
        "grep --dereference-r key ~",
        "egrep --recursiv key ~",
        "grep --dir=recurse key ~",
        "grep --dir recurse key ~",
    ]);
    assert_allowed(&[
        "grep --regexp=x file",
        "grep --rec key src/",
        "grep --dir=skip key src",
    ]);
}
