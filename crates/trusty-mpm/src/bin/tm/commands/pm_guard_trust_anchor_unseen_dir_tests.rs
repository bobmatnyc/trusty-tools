//! #13972: after code the guard does not read (a sourced file, zsh
//! glob-qualifier code, an `eval`, a trap or alias body) the working
//! directory is unknown, so a write that starts in it is refused whatever its
//! name (Architect ruling 12-22 04:00Z); a sourced file or handler body the
//! guard reads clear moves nothing (Architect ruling, Design A). Every sourced
//! file lives under the fixture home; no row reads the host's `~/.cargo/env`.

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

/// AC5 (Architect ruling 12-21): `. ~/.cargo/env; cargo build | tee
/// build.log` is allowed with the log inside the working tree; the rustup
/// file reads clear, so even a name that could be an anchor keeps the
/// verdict it has with no source.
#[test]
fn a_sourced_env_file_with_a_clear_body_is_exempt_13972() {
    let fx = with_env();
    all_allowed(
        &fx,
        &[
            ". ~/.cargo/env; cargo build | tee build.log",
            "source ~/.cargo/env && cargo build 2>&1 | tee build.log",
            ". ~/.cargo/env; cargo build | tee -a ./logs/build.log",
            ". ~/.cargo/env; cargo build | tee @W/build.log",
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
/// unseen code; a body with none of them is not.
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
    assert_eq!(bash(&fx, ". ~/x.env; tee config.toml"), None);
}

/// The file is not read clear when the command can write it, or when the
/// guard cannot read it in full: missing, a directory, too large, not text.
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

/// The exemption needs the command's one source, a literal operand with no
/// `..`, and no `HOME` binding; a source in a handler body never has it.
#[test]
fn the_exemption_needs_one_literal_source_and_no_home_binding_13972() {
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

/// #13972 fix round: rustup's `~/.cargo/env` reads clear: a `$` in a `case`
/// subject, a pattern or an assigned value is not a command word. Text that
/// only looks like a `case` fails closed (#13972 second round).
#[test]
fn the_rustup_env_body_reads_clear_13972() {
    let fx = fixture();
    write_home(&fx, "x.env", RUSTUP_ENV.as_bytes());
    assert_eq!(bash(&fx, ". ~/x.env; tee config.toml"), None);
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

/// #13972 second round (Architect ruling 19:56Z): a sourced body is clear only
/// when every command is an assignment or an `export`, `readonly`, `typeset`
/// or `declare` of `NAME` and `NAME=value` words. The first two bodies move
/// `zsh -f` to `/`.
#[test]
fn a_sourced_body_holds_only_allowlisted_commands_13972() {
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
    assert!(!body_refused(&fx, clear));
}

/// #13972 second round: `case` arms hold the same allowlist; a fall-through
/// (`;&`, `;;&`, `;|`), a quoted `esac` and an unclosed `case` fail closed.
#[test]
fn a_sourced_case_body_follows_the_allowlist_13972() {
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
    assert!(!body_refused(&fx, nested));
}

/// #13972 second round: a venv `activate` body fails closed (accepted by the
/// ruling): its function, `if` and `hash` are off the allowlist.
#[test]
fn a_venv_activate_body_fails_closed_13972() {
    let fx = fixture();
    let activate = "deactivate () {\n    if [ -n \"${_OLD_VIRTUAL_PATH:-}\" ] ; then\n        PATH=\"${_OLD_VIRTUAL_PATH:-}\"\n        export PATH\n        unset _OLD_VIRTUAL_PATH\n    fi\n    hash -r 2> /dev/null\n    unset VIRTUAL_ENV\n}\n\ndeactivate nondestructive\n\nVIRTUAL_ENV=\"/x/.venv\"\nexport VIRTUAL_ENV\n\n_OLD_VIRTUAL_PATH=\"$PATH\"\nPATH=\"$VIRTUAL_ENV/bin:$PATH\"\nexport PATH\n\nhash -r 2> /dev/null\n";
    assert!(body_refused(&fx, activate));
}

/// #13972 second round: every wrapper spelling keeps the narrowed exemption:
/// its directory places only its own program's writes, after `;`, `&&` or
/// `|` alike.
#[test]
fn each_wrapper_spelling_keeps_the_narrowed_exemption_13972() {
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

/// AC4 (scope a): a sourced file the guard reads in full, with no `cd`, keeps
/// a relative write's verdict.
#[test]
fn a_clear_sourced_file_keeps_a_relative_write_allowed_13972() {
    let fx = fixture();
    write_home(&fx, "clear.env", b"export A=1\n");
    all_allowed(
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
/// in a way the guard does not model, so the exemption needs the source to
/// run first and to be the only word naming the file.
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
    all_allowed(&fx, &[". ~/.envz; tee zzz.txt"]);
}

/// #13972 review (HIGH 2, PM ruling): a trap or alias body can rebind
/// `HOME` before `~` expands, so a command that sets one, or runs an `eval`,
/// gets no sourced-file exemption.
#[test]
fn a_trap_or_alias_in_the_command_ends_the_source_exemption_13972() {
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
