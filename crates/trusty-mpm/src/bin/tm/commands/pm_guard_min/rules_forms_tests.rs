//! Rule 1 keeps its verdict in every spelling the shell reads alike (#14108).
//!
//! `@` stands for a write, `%P` for its first word and `%A` for the rest. The
//! forms are only parsed; nothing runs.

use std::path::Path;

use serde_json::{Value, json};

use super::*;

/// Writes rule 1 refuses when they are written plainly.
const WRITES: [&str; 3] = [
    "tee ~/.cargo/bin/tm",
    "cp a.txt ~/.cargo/bin/tm",
    "rm ~/.cargo/bin/tm",
];

fn fact(cmd: &str, home: &Path) -> Option<Value> {
    let env = GuardEnv {
        home: home.to_path_buf(),
        project_dir: None,
        cwd: home.to_path_buf(),
        r5_allow: Vec::new(),
        architect: true,
        binding: Binding::unbound(),
    };
    evaluate("Bash", &json!({ "command": cmd }), &env)
        .0
        .map(|hit| hit.fact)
}

/// Every form refuses every write, and the refusal names the target: the
/// reader found the write, it did not give up.
fn assert_read(forms: &[&str]) {
    let home = tempfile::tempdir().unwrap();
    let mut wrong = Vec::new();
    for form in forms {
        for write in WRITES {
            let (program, rest) = write.split_once(' ').unwrap();
            let cmd = form
                .replace('@', write)
                .replace("%P", program)
                .replace("%A", rest);
            let got = fact(&cmd, home.path());
            if !got.as_ref().is_some_and(|f| f["target"].is_string()) {
                wrong.push((cmd, got));
            }
        }
    }
    assert!(wrong.is_empty(), "not read as a write: {wrong:#?}");
}

fn assert_allowed(cmds: &[&str]) {
    let home = tempfile::tempdir().unwrap();
    let refused: Vec<_> = cmds
        .iter()
        .filter_map(|cmd| fact(cmd, home.path()).map(|f| (cmd, f)))
        .collect();
    assert!(refused.is_empty(), "refused: {refused:#?}");
}

#[test]
fn a_redirection_between_the_words_hides_no_write_14108() {
    assert_read(&[
        "%P 2>/dev/null %A",
        "%P >out.txt %A",
        "%P 2>&1 %A",
        "%P 2>&1 >/dev/null %A",
        "env 2>/dev/null @",
        "sudo 2>/dev/null -n @",
        "command 2>/dev/null @",
        "bash 2>/dev/null -c '@'",
        "true && %P 2>/dev/null %A",
        "true | %P 2>/dev/null %A",
        "true && ! X=1 %P 2>/dev/null %A && echo b",
        "%P 2>/dev/null %A 2>&1",
        "%P <<EOF %A\nx\nEOF",
        "%P <<EOF 2>/dev/null %A\nx\nEOF",
        "echo a > out.txt $(@)",
        "echo a > out.txt b $(@)",
    ]);
}

#[test]
fn a_zsh_clobber_redirection_names_its_target_14108() {
    let home = tempfile::tempdir().unwrap();
    for cmd in [
        "echo a >! ~/.cargo/bin/tm",
        "echo a >!~/.cargo/bin/tm",
        "echo a >>! ~/.cargo/bin/tm",
        "echo a >!$HOME/.cargo/bin/tm",
    ] {
        let got = fact(cmd, home.path());
        assert!(got.is_some_and(|f| f["target"].is_string()), "{cmd}");
    }
}

/// #12419: the words after a redirection are written too, so the content of a
/// project settings write is not known without them.
#[test]
fn words_after_a_redirection_make_the_content_unknown_14108() {
    assert_allowed(&["echo a > proj/.claude/settings.json"]);
    let home = tempfile::tempdir().unwrap();
    for cmd in [
        "echo a > proj/.claude/settings.json --pm-guard",
        "cat <<'EOF' > proj/.claude/settings.json b.txt\na\nEOF",
    ] {
        assert!(fact(cmd, home.path()).is_some(), "{cmd}");
    }
}

#[test]
fn a_word_of_the_shell_ahead_of_a_program_hides_no_write_14108() {
    assert_read(&[
        "coproc @",
        "true; coproc @",
        "coproc { @; }",
        "coproc (@)",
        "f() { coproc @; }; f",
        "bash -c 'coproc @'",
        "f() { coproc %P { %A; }; f",
        "coproc 2>/dev/null @",
        "coproc M { @; }",
        "coproc rm { @; }",
        "coproc trap { trap '@' EXIT; }",
        "f() { coproc M { @; }; }; f",
        "f() { coproc M { %P { %A; }; }; f",
        "for i in 1; do coproc M { @; }; done",
        "for i in 1; do coproc M { %P { %A; }; done",
        "if true; then coproc M { %P { %A; }; fi",
        "if a; then b; else coproc M { %P { %A; }; fi",
        "coproc M { 2>/dev/null @; }",
        "coproc M { %P 2>/dev/null %A; }",
        "coproc M if true; then @; fi",
        "coproc M for i in 1; do @; done",
        "coproc M while true; do @; done",
        "coproc M until false; do @; done",
        "2>/dev/null { @; }",
        "2>/dev/null (@)",
        "f() { 2>/dev/null { %P { %A; }; }; f",
        "repeat 2 @",
        "repeat 2 { @ }",
        "- @",
        "true; - @",
        "zsh -c '- @'",
        "noglob @",
        "nocorrect @",
    ]);
}

#[test]
fn an_option_value_of_a_wrapper_is_not_the_program_14108() {
    assert_read(&[
        "env -u X @",
        "env 2>/dev/null -u X @",
        "env -iu X A=1 @",
        "env --unset X @",
        "env --unset=X @",
        "env -C /tmp @",
        "sudo -u bob @",
        "sudo -nu bob @",
        "sudo --user bob A=1 @",
        "sudo -ubob @",
        "exec -a name @",
    ]);
}

#[test]
fn a_string_the_shell_runs_is_read_14108() {
    assert_read(&[
        "eval '@'",
        "eval '2>/dev/null @'",
        "eval %P '%A'",
        "eval 'cd /tmp' '&&' '@'",
        "trap '@' EXIT",
        "trap -- '@' EXIT INT",
        "trap '2>/dev/null @' EXIT",
        "bash -lc '@'",
        "bash <<'EOF'\n@\nEOF",
        "bash <<'EOF'\n2>/dev/null @\nEOF",
        "<<'EOF' bash\n@\nEOF",
        "bash <<EOF\n%P $x %A\nEOF",
        "true && sudo bash -s <<-EOF\n\t@\n\tEOF",
        "bash -eo pipefail <<'EOF' 2>/dev/null\n@\nEOF",
        "bash - <<'EOF'\n@\nEOF",
        "bash <<< '@'",
        "eval \"trap '@' EXIT\"",
    ]);
    let home = tempfile::tempdir().unwrap();
    let got = fact("eval 'cd ~/.cargo/bin'; rm tm", home.path());
    assert!(got.is_some_and(|f| f["target"].is_string()), "eval cd");
}

/// Ordinary commands beside a protected path: nothing writes it.
#[test]
fn ordinary_commands_keep_their_verdict_14108() {
    assert_allowed(&[
        "cat ~/.cargo/bin/tm 2>/dev/null",
        "cat 2>/dev/null ~/.cargo/bin/tm",
        "ls -l ~/.cargo/bin/tm 2>&1 | tee out.txt",
        "cp ~/.cargo/bin/tm /tmp/tm.bak 2>/dev/null",
        "git commit -m 'rm ~/.cargo/bin/tm no more'",
        "gh pr create --body \"never tee ~/.cargo/bin/tm\" 2>&1",
        "echo 'eval rm ~/.cargo/bin/tm'",
        "echo '- rm ~/.cargo/bin/tm' >> notes.md",
        "cat > notes.md <<'EOF'\nrm ~/.cargo/bin/tm\n- tee ~/.cargo/bin/tm\nEOF",
        "python3 - <<'EOF'\nprint('rm ~/.cargo/bin/tm')\nEOF",
        "bash check.sh <<'EOF'\nrm ~/.cargo/bin/tm\nEOF",
        "bash -c 'cat' <<'EOF'\nrm ~/.cargo/bin/tm\nEOF",
        "tee out.txt <<'EOF'\nrm ~/.cargo/bin/tm\nEOF",
        "cat <<< 'rm ~/.cargo/bin/tm'",
        "sudo -u bob cat ~/.cargo/bin/tm",
        "env -u X ~/.cargo/bin/tm status",
        "env X=1 cat ~/.cargo/bin/tm",
        "eval \"$(ssh-agent -s)\"",
        "eval 'cat ~/.cargo/bin/tm'",
        "trap 'rm -rf \"$tmp\"' EXIT; cat ~/.cargo/bin/tm",
        "trap 'rm -f /tmp/x' EXIT INT TERM",
        "trap - EXIT",
        "trap -p",
        "for i in 1 2; do cat ~/.cargo/bin/tm; done",
        "bash -lc 'cat ~/.cargo/bin/tm'",
        "[[ -f ~/.cargo/bin/tm ]] && echo yes",
        "echo a > b.txt 2>&1",
        // An unknown word ahead of a program (#14108).
        "nice -n 5 cat ~/.cargo/bin/tm",
        "timeout 5 ~/.cargo/bin/tm status",
        "nohup bash run.sh --bin ~/.cargo/bin/tm --dir d > log.txt 2>&1 &",
        "timeout 90 bash run.sh --bin ~/.cargo/bin/tm",
        "xargs grep -n tm ~/.cargo/bin/tm",
        "xargs cp ~/.cargo/bin/tm /tmp/tm.bak",
        "find . -name '*.sh' -exec cp {} /tmp ;",
        "$BIN --version ~/.cargo/bin/tm",
        "$BIN rm out.txt",
        "echo rm ~/.cargo/bin/tm",
        "printf '%s' tee ~/.cargo/bin/tm",
        ": install then ~/.cargo/bin/tm",
        "git rm --cached .claude/settings.json",
        "git log -- install .claude/settings.json",
        "gh issue list --search rm ~/.cargo/bin/tm",
        "grep -n rm sh ~/.cargo/bin/tm",
        "rg -l install .claude/settings.json",
        "tm install --force x ~/.cargo/bin/tm",
        "brew install x ~/.cargo/bin/tm",
        "ls -l install ~/.cargo/bin/tm",
        // zsh's `=NAME`, `-` and `>!`.
        "=cat ~/.cargo/bin/tm",
        "=env X=1 cat ~/.cargo/bin/tm",
        "[ a = tee ] && cat ~/.cargo/bin/tm",
        "env X=tee cat ~/.cargo/bin/tm",
        "-\tcat ~/.cargo/bin/tm",
        ">! out.txt cat ~/.cargo/bin/tm",
        "trap '- cat ~/.cargo/bin/tm' EXIT",
        "trap -p EXIT",
        // Options behind `-c`, and a directory set in `eval`.
        "bash -c -e 'cat ~/.cargo/bin/tm'",
        "bash -co pipefail 'cat ~/.cargo/bin/tm'",
        "eval 'cd ~/.cargo/bin'; cat tm",
        "eval 'cd /tmp'; rm tm",
    ]);
}

/// Each of these parses with an ERROR node, here or in the nested script; the
/// reader finds the write in some and nothing in the others.
#[test]
fn a_command_the_grammar_cannot_read_is_refused_beside_an_anchor_14108() {
    let home = tempfile::tempdir().unwrap();
    let mut allowed = Vec::new();
    for form in [
        "{fd}>/dev/null @",
        "{fd[0]}>/dev/null @",
        "f(  ) @; f",
        "case a { a) @ ;; }",
        "bash 2>/dev/null <<< '@'",
        "bash -c 'case a { a) @ ;; }'",
        "if [[ -n a ]] { @ }",
        "for i (a b) { @ }",
        "() { @ }",
        "{ @ } always { x }",
        "function f { @ }",
    ] {
        for write in WRITES {
            let cmd = form.replace('@', write);
            if fact(&cmd, home.path()).is_none() {
                allowed.push(cmd);
            }
        }
    }
    assert!(allowed.is_empty(), "allowed: {allowed:#?}");
    for cmd in [
        "case a { a) rm $HOME/.cargo/bin/tm ;; }",
        "case a { a) rm \"${HOME}/.cargo/bin/tm\" ;; }",
        "cd ~/.cargo/bin; case a { a) rm tm ;; }",
        "case a { a) rm proj/.claude/settings.json ;; }",
    ] {
        let got = fact(cmd, home.path());
        assert_eq!(got, Some(json!({ "error": "bash_unparsed" })), "{cmd}");
    }
}

#[test]
fn an_unread_command_beside_no_anchor_is_allowed_14108() {
    assert_allowed(&[
        "case a { a) rm out.txt ;; }",
        "case a { a) rm proj/config.toml ;; }",
        "for i (a b) { echo $i }",
        "if [[ -n a ]] { echo tm }",
        "f(  ) cat Cargo.toml; f",
        "case a { a) rm \"proj/config\".toml 'x'tm ;; }",
    ]);
}

#[test]
fn a_partly_quoted_name_is_seen_beside_a_parse_error_14108() {
    let home = tempfile::tempdir().unwrap();
    for cmd in [
        "case a { a) rm ~/.cargo/bin/t\"m\" ;; }",
        "case a { a) rm ~/'.cargo'/bin/tm ;; }",
        "case a { a) rm \"$HOME\"/.cargo/bin/tm ;; }",
        "case a { a) rm \"${HOME}/.cargo\"/bin/'tm' ;; }",
        "case a { a) rm proj/.claude/\"settings\".json ;; }",
    ] {
        let got = fact(cmd, home.path());
        assert_eq!(got, Some(json!({ "error": "bash_unparsed" })), "{cmd}");
    }
}

/// The lookups are bounded: past the bound the call is refused, not allowed.
#[test]
fn more_names_than_the_bound_are_refused_14108() {
    let home = tempfile::tempdir().unwrap();
    let command = |names: usize| {
        let files: Vec<String> = (0..names).map(|i| format!("d{i}/config.toml")).collect();
        format!("case a {{ a) cat {} ;; }}", files.join(" "))
    };
    assert_eq!(fact(&command(512), home.path()), None);
    let got = fact(&command(513), home.path());
    assert_eq!(got, Some(json!({ "error": "bash_unparsed" })));
}

/// A wrapper, known to the reader or not, does not hide the program behind it.
#[test]
fn an_unknown_word_ahead_of_a_program_hides_no_write_14108() {
    assert_read(&[
        "nice @",
        "nice -n 5 @",
        "/usr/bin/nice -5 @",
        "gnice -n 5 @",
        "ionice -c 3 @",
        "timeout 5 @",
        "timeout -k 1 5s @",
        "gtimeout 5 @",
        "stdbuf -oL @",
        "gstdbuf -oL @",
        "caffeinate -i @",
        "setsid @",
        "doas -u bob @",
        "gnohup @",
        "genv A=1 @",
        "chrt 0 @",
        "taskset 0x3 @",
        "unbuffer -p @",
        "flock /tmp/l @",
        "xargs @",
        "xargs -n 1 @",
        "sudo --role r @",
        "runner --opt value @",
        "$RUN @",
        "\"$(which nice)\" @",
        "timeout 5 env -u X @",
        "nice bash -c '@'",
        "bash -c 'nice @'",
        "true && nice %P 2>/dev/null %A",
    ]);
}

#[test]
fn a_zsh_program_name_with_an_equals_sign_is_read_14108() {
    assert_read(&[
        "=%P %A",
        "X=1 =%P %A",
        "command =%P %A",
        "env =%P %A",
        "env A=1 =%P %A",
        "=env @",
        "=env A=1 =%P %A",
        "=nice -n 5 @",
        "zsh -c '=%P %A'",
        "=zsh -c '@'",
    ]);
}

#[test]
fn a_word_of_the_shell_ahead_of_a_wrapper_hides_no_write_14108() {
    assert_read(&[
        "eval coproc @",
        "eval - @",
        "eval X+=1 @",
        "eval a[1]=x @",
        "eval repeat 1 @",
        "eval ! @",
        "eval coproc nice @",
        "eval - nice @",
        "eval X+=1 nice @",
        "-\t@",
        "-\tnice @",
        "- \\\n@",
        "cop\\\nroc @",
        "cop\\\nroc nice @",
        "coproc NAME \\\n{ @; }",
        "coproc NAME \\\n{ nice @; }",
        "noglob - @",
        "builtin - nice @",
        "nocorrect - @",
        "exec - @",
        "time - @",
        "- @ $(: $(: x))",
        "X+=1 @ $(: $(: x))",
        "a[1]=x nice @",
        "a=(1 2) nice @",
    ]);
}

#[test]
fn a_trap_action_is_read_in_every_spelling_14108() {
    assert_read(&[
        "trap '>! out @' EXIT",
        "trap '>>! out @' EXIT",
        "trap '>! out nice @' EXIT",
        "trap '>! cat @' EXIT",
        ">! cat @",
        "trap '- @' EXIT",
        "trap '-\t@' EXIT",
        "trap -- '- nice @' EXIT",
    ]);
    let home = tempfile::tempdir().unwrap();
    let got = fact(">! ~/.cargo/bin/tm echo a", home.path());
    assert!(got.is_some_and(|f| f["target"].is_string()));
}

/// zsh runs these bodies; the grammar reports an error for each.
#[test]
fn a_loop_body_in_round_brackets_is_refused_beside_an_anchor_14108() {
    let home = tempfile::tempdir().unwrap();
    for cmd in [
        "for x (a b) ( >out nice tee ~/.cargo/bin/t\"m\" $x )",
        "for x in a b; ( >out nice tee ~/.cargo/bin/t\"m\" $x )",
        "for ((i=0;i<1;i++)) ( >out nice tee ~/.cargo/bin/t\"m\" )",
    ] {
        assert!(fact(cmd, home.path()).is_some(), "{cmd}");
    }
}

#[test]
fn options_between_dash_c_and_the_script_are_skipped_14108() {
    assert_read(&[
        "bash -c -e '@'",
        "bash -lc -c '@'",
        "bash -lc -e -u '@'",
        "bash -c -o pipefail '@'",
        "bash -co pipefail '@'",
        "bash -c -- '@'",
        "sh -c +e '@'",
    ]);
}

/// A `cd` in the text of `eval` may not take effect, so a relative write is
/// judged from the directory with it and from the one without it.
#[test]
fn a_cd_in_eval_text_keeps_the_old_directory_in_view_14108() {
    let home = tempfile::tempdir().unwrap();
    for cmd in [
        "cd ~/.cargo/bin; eval 'cd /nowhere'; rm tm",
        "cd ~/.cargo/bin; (eval 'cd /tmp'); rm tm",
        "cd ~/.cargo/bin; false && eval 'cd /tmp'; echo a > tm",
        "cd ~/.cargo/bin; eval 'cd /tmp'; bash -c 'rm tm'",
        "cd ~/.cargo; eval 'cd /tmp'; cd bin; rm tm",
        "cd ~/.cargo; eval 'cd bin'; rm tm",
        "eval 'cd ~/.cargo/bin'; nice eval 'cd /tmp'; rm tm",
        "cd ~/.cargo/bin; >! out cd /tmp; rm tm",
    ] {
        let got = fact(cmd, home.path());
        assert!(got.is_some_and(|f| f["target"].is_string()), "{cmd}");
    }
    // The directories in view are bounded: past the bound the call is refused.
    let moves = |n: usize| -> String { (0..n).map(|i| format!("eval 'cd /d{i}'; ")).collect() };
    assert_eq!(fact(&moves(8), home.path()), None);
    let got = fact(&moves(9), home.path());
    assert_eq!(got, Some(json!({ "error": "bash_unjudged" })));
}
