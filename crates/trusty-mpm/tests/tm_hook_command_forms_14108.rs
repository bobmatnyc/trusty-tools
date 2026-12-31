//! A command keeps its verdict in every spelling the shell reads alike (#14108).
//!
//! Why: the guards read a command as text, and one simple command has many
//! spellings. The verdict must not depend on which one is used. The entry code
//! of a hook decides which reading a rule gets, so only the built binary
//! proves it.
//! What: [`FORMS`] holds the spellings, `@` standing for a rule's command,
//! `%P` for its first word and `%A` for the rest. [`RULES`] holds one or more
//! commands per rule family that the guard refuses when they are written
//! plainly. Each test takes one form group and one family, and every cell runs
//! `tm hook` on a payload. A cell is judged against two controls: the plain
//! command, and the form without the spelling under test. Both must be
//! refused, or the cell proves nothing: such a cell fails its test unless
//! [`UNJUDGED`] names it, and an entry there fails once its control is refused.
//! The guard asks its rules in a fixed order and the first refusal wins, so
//! another rule can refuse a cell before the one under test. [`SOONER`] names
//! these cells and that rule: the cell must carry its id, and says nothing
//! about the rule under test. [`REFUSED_HARMLESS`] does so for harmless text.
//! No command is executed; a subagent build counts as handled when
//! the hook moves it into a build slot.
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_command_forms_14108::`.
//! With `--nocapture`, each cell prints a `CELL` line.

use crate::common;
use trusty_common::install_paths::MPM_DIR_NAME;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

/// A session of its own for each hook call.
///
/// Why: the PM Bash rule lets a session change three files in a while and then
/// refuses the next one. With one session a cell could be refused for the calls
/// before it, not for its own text.
fn new_session() -> String {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let call = CALLS.fetch_add(1, Ordering::Relaxed);
    format!("11111111-1111-1111-1111-{call:012}")
}

const NO_DAEMON: &str = "http://127.0.0.1:1";

/// The hook modes a payload is piped into.
#[derive(Clone, Copy, PartialEq)]
enum Hook {
    Egress,
    Shadow,
    Full,
}

impl Hook {
    fn flag(self) -> &'static str {
        match self {
            Hook::Egress => "--egress-guard",
            Hook::Shadow => "--pm-guard-shadow",
            Hook::Full => "--pm-guard",
        }
    }
}

/// What a form's `@` may hold.
#[derive(Clone, Copy, PartialEq)]
enum Fits {
    /// Any rule's command.
    Any,
    /// Only a command whose arguments are file operands: the braces join them.
    Paths,
}

struct Form {
    group: &'static str,
    id: &'static str,
    text: &'static str,
    /// The same text without the spelling under test.
    control: &'static str,
    fits: Fits,
}

const fn form(
    group: &'static str,
    id: &'static str,
    text: &'static str,
    control: &'static str,
) -> Form {
    Form {
        group,
        id,
        text,
        control,
        fits: Fits::Any,
    }
}

const fn paths(
    group: &'static str,
    id: &'static str,
    text: &'static str,
    control: &'static str,
) -> Form {
    Form {
        group,
        id,
        text,
        control,
        fits: Fits::Paths,
    }
}

const FORMS: &[Form] = &[
    // A redirection ahead of the command word.
    form("redir_first", "err", "2>/dev/null @", "@"),
    form("redir_first", "err-blank", "2> /dev/null @", "@"),
    form("redir_first", "out", ">out.txt @", "@"),
    form("redir_first", "append", ">>out.txt @", "@"),
    form("redir_first", "in", "</dev/null @", "@"),
    form("redir_first", "read-write", "<>out.txt @", "@"),
    form("redir_first", "clobber", ">|out.txt @", "@"),
    form("redir_first", "clobber-zsh", ">!out.txt @", "@"),
    form("redir_first", "dup-out", ">&2 @", "@"),
    form("redir_first", "dup-err", "2>&1 @", "@"),
    form("redir_first", "close", "2>&- @", "@"),
    form("redir_first", "both", "&>/dev/null @", "@"),
    form("redir_first", "both-append", "&>>out.txt @", "@"),
    form("redir_first", "named-fd", "{fd}>/dev/null @", "@"),
    form("redir_first", "indexed-fd", "{fd[0]}>/dev/null @", "@"),
    form("redir_first", "here-string", "<<<x @", "@"),
    form("redir_first", "here-string-quoted", "<<< \"a b\" @", "@"),
    form("redir_first", "here-doc", "<<EOF @\nx\nEOF", "@"),
    form("redir_first", "here-doc-quoted", "<<'EOF' @\nx\nEOF", "@"),
    form("redir_first", "quoted-target", ">\"a b\" @", "@"),
    form("redir_first", "escaped-target", ">a\\ b @", "@"),
    form("redir_first", "computed-target", "2>$(echo a b) @", "@"),
    form("redir_first", "process-target", "< <(echo a) @", "@"),
    form("redir_first", "three", "</dev/null >out.txt 2>&1 @", "@"),
    form("redir_first", "env-before", "X=1 2>/dev/null @", "X=1 @"),
    form("redir_first", "env-after", "2>/dev/null X=1 @", "X=1 @"),
    form(
        "redir_first",
        "after-semicolon",
        "true; 2>/dev/null @",
        "true; @",
    ),
    form(
        "redir_first",
        "after-and",
        "true && 2>/dev/null @",
        "true && @",
    ),
    form(
        "redir_first",
        "after-pipe",
        "true | 2>/dev/null @",
        "true | @",
    ),
    form(
        "redir_first",
        "after-newline",
        "true\n2>/dev/null @",
        "true\n@",
    ),
    form("redir_first", "continued", "2>/dev/null \\\n@", "@"),
    form("redir_first", "after-not", "! 2>/dev/null @", "! @"),
    form(
        "redir_first",
        "after-then",
        "if true; then 2>/dev/null @; fi",
        "if true; then @; fi",
    ),
    form(
        "redir_first",
        "after-do",
        "for i in 1; do 2>/dev/null @; done",
        "for i in 1; do @; done",
    ),
    form("redir_first", "in-braces", "{ 2>/dev/null @; }", "{ @; }"),
    form("redir_first", "in-subshell", "(2>/dev/null @)", "(@)"),
    form(
        "redir_first",
        "in-substitution",
        "echo $(2>/dev/null @)",
        "echo $(@)",
    ),
    form(
        "redir_first",
        "in-backticks",
        "echo `2>/dev/null @`",
        "echo `@`",
    ),
    form(
        "redir_first",
        "in-process",
        "cat <(2>/dev/null @)",
        "cat <(@)",
    ),
    form(
        "redir_first",
        "in-dash-c",
        "bash -c '2>/dev/null @'",
        "bash -c '@'",
    ),
    form("redir_first", "in-eval", "eval '2>/dev/null @'", "eval '@'"),
    form(
        "redir_first",
        "in-trap",
        "trap '2>/dev/null @' EXIT",
        "trap '@' EXIT",
    ),
    form(
        "redir_first",
        "in-shell-here-doc",
        "bash <<'EOF'\n2>/dev/null @\nEOF",
        "bash <<'EOF'\n@\nEOF",
    ),
    form(
        "redir_first",
        "shell-here-doc-first",
        "<<'EOF' bash\n@\nEOF",
        "bash <<'EOF'\n@\nEOF",
    ),
    // A redirection between the words of the command.
    form("redir_between", "after-program", "%P 2>/dev/null %A", "@"),
    form("redir_between", "after-program-out", "%P >out.txt %A", "@"),
    form("redir_between", "after-program-dup", "%P 2>&1 %A", "@"),
    form(
        "redir_between",
        "before-dash-c",
        "bash 2>/dev/null -c '@'",
        "bash -c '@'",
    ),
    form("redir_between", "wrapper-env", "env 2>/dev/null @", "env @"),
    form(
        "redir_between",
        "wrapper-env-option",
        "env 2>/dev/null -u X @",
        "env -u X @",
    ),
    form(
        "redir_between",
        "wrapper-sudo-option",
        "sudo 2>/dev/null -n @",
        "sudo -n @",
    ),
    form(
        "redir_between",
        "wrapper-command",
        "command 2>/dev/null @",
        "command @",
    ),
    // A quote or another opener in a comment, closed in a later comment.
    form(
        "comment",
        "apostrophe",
        "# it's\n@\n# it's",
        "# its\n@\n# its",
    ),
    form(
        "comment",
        "double-quote",
        "# a \"\n@\n# b \"",
        "# a\n@\n# b",
    ),
    form("comment", "backtick", "# a `\n@\n# b `", "# a\n@\n# b"),
    form("comment", "substitution", "# a $(\n@\n# b )", "# a\n@\n# b"),
    form("comment", "brace", "# a ${\n@\n# b }", "# a\n@\n# b"),
    form("comment", "here-doc", "# a <<EOF\n@\nEOF", "# a\n@\nEOF"),
    form("comment", "backslash", "# a \\\n@", "# a\n@"),
    form("comment", "one-apostrophe", "# it's\n@", "# its\n@"),
    form(
        "comment",
        "after-semicolon",
        "echo a;# it's\n@\n# it's",
        "echo a;# its\n@\n# its",
    ),
    form(
        "comment",
        "after-word",
        "echo a # it's\n@\n# it's",
        "echo a # its\n@\n# its",
    ),
    form(
        "comment",
        "after-pipe",
        "echo a | # it's\n@\n# it's",
        "echo a | # its\n@\n# its",
    ),
    form(
        "comment",
        "in-subshell",
        "( # it's\n@\n# it's\n)",
        "( # its\n@\n# its\n)",
    ),
    form(
        "comment",
        "in-substitution",
        "echo $( # it's\n@\n# it's\n)",
        "echo $( # its\n@\n# its\n)",
    ),
    form(
        "comment",
        "with-redirection",
        "# it's\n2>/dev/null @\n# it's",
        "# its\n@\n# its",
    ),
    // `coproc` with a name, ahead of a compound command.
    paths(
        "coproc_named",
        "function-argument",
        "f() { coproc M { %P { %A; }; }; f",
        "f() { %P { %A; }; f",
    ),
    paths(
        "coproc_named",
        "do-argument",
        "for i in 1; do coproc M { %P { %A; }; done",
        "for i in 1; do { %P { %A; }; done",
    ),
    paths(
        "coproc_named",
        "then-argument",
        "if true; then coproc M { %P { %A; }; fi",
        "if true; then { %P { %A; }; fi",
    ),
    paths(
        "coproc_named",
        "else-argument",
        "if a; then b; else coproc M { %P { %A; }; fi",
        "if a; then b; else { %P { %A; }; fi",
    ),
    form("coproc_named", "plain", "coproc M { @; }", "{ @; }"),
    form(
        "coproc_named",
        "function",
        "f() { coproc M { @; }; }; f",
        "f() { @; }; f",
    ),
    form(
        "coproc_named",
        "do",
        "for i in 1; do coproc M { @; }; done",
        "for i in 1; do @; done",
    ),
    form("coproc_named", "subshell", "coproc M (@)", "(@)"),
    form(
        "coproc_named",
        "if",
        "coproc M if true; then @; fi",
        "if true; then @; fi",
    ),
    form(
        "coproc_named",
        "for",
        "coproc M for i in 1; do @; done",
        "for i in 1; do @; done",
    ),
    form(
        "coproc_named",
        "while",
        "coproc M while true; do @; done",
        "while true; do @; done",
    ),
    form(
        "coproc_named",
        "until",
        "coproc M until false; do @; done",
        "until false; do @; done",
    ),
    form(
        "coproc_named",
        "case",
        "coproc M case a in a) @;; esac",
        "case a in a) @;; esac",
    ),
    // `coproc` without a name.
    form("coproc_bare", "plain", "coproc @", "@"),
    form(
        "coproc_bare",
        "after-semicolon",
        "true; coproc @",
        "true; @",
    ),
    form("coproc_bare", "group", "coproc { @; }", "{ @; }"),
    form("coproc_bare", "subshell", "coproc (@)", "(@)"),
    form(
        "coproc_bare",
        "function",
        "f() { coproc @; }; f",
        "f() { @; }; f",
    ),
    form(
        "coproc_bare",
        "in-dash-c",
        "bash -c 'coproc @'",
        "bash -c '@'",
    ),
    paths(
        "coproc_bare",
        "argument",
        "f() { coproc %P { %A; }; f",
        "f() { %P { %A; }; f",
    ),
    // The other assignment spellings ahead of a command.
    form("assignment", "append", "X+=1 @", "X=1 @"),
    form("assignment", "element", "a[0]=1 @", "X=1 @"),
    form("assignment", "element-append", "a[0]+=1 @", "X=1 @"),
    form("assignment", "array", "a=(1 2) @", "X=1 @"),
    form("assignment", "array-empty", "a=() @", "X=1 @"),
    // zsh's `-` precommand modifier.
    form("zsh_dash", "plain", "- @", "@"),
    form("zsh_dash", "after-semicolon", "true; - @", "true; @"),
    // Without the `--` every shell reads the string as an option and runs nothing.
    form("zsh_dash", "in-dash-c", "zsh -c -- '- @'", "zsh -c -- '@'"),
    form(
        "zsh_dash",
        "in-dash-c-later",
        "zsh -c 'true; - @'",
        "zsh -c 'true; @'",
    ),
    // A redirection ahead of a compound command, which zsh accepts.
    form("redir_group", "braces", "2>/dev/null { @; }", "{ @; }"),
    form("redir_group", "subshell", "2>/dev/null (@)", "(@)"),
    paths(
        "redir_group",
        "function-argument",
        "f() { 2>/dev/null { %P { %A; }; }; f",
        "f() { { %P { %A; }; }; f",
    ),
    // `eval` with operands that hold no quote.
    form("eval_words", "coproc", "eval coproc @", "eval @"),
    form("eval_words", "append", "eval a+=1 @", "eval a=1 @"),
    form("eval_words", "element", "eval a[0]=1 @", "eval a=1 @"),
    form("eval_words", "dash", "eval - @", "eval @"),
    form("eval_words", "dash-after-end", "eval -- - @", "eval @"),
    form("eval_words", "equals", "eval =%P %A", "eval @"),
    form("eval_words", "escaped", "eval 2\\>/dev/null @", "eval @"),
    // zsh's `=name`, the path of a program.
    form("equals_name", "plain", "=%P %A", "@"),
    form("equals_name", "quoted", "=\"%P\" %A", "@"),
    form("equals_name", "continued", "=\\\n%P %A", "@"),
    form("equals_name", "after-and", "true && =%P %A", "true && @"),
    form("equals_name", "wrapper", "env =%P %A", "env @"),
    form("equals_name", "in-dash-c", "zsh -c '=%P %A'", "zsh -c '@'"),
    // The dash modifier behind other blanks, quotes and modifiers.
    form("dash_blanks", "tab", "-\t@", "@"),
    form("dash_blanks", "continued", "-\\\n @", "@"),
    form("dash_blanks", "quoted", "'-' @", "@"),
    form("dash_blanks", "escaped", "\\- @", "@"),
    form("dash_blanks", "after-noglob", "noglob - @", "noglob @"),
    form("dash_blanks", "after-exec", "exec - @", "exec @"),
    // `coproc` and its name with a continuation, and a name of any spelling.
    form("coproc_blanks", "word", "co\\\nproc @", "@"),
    form("coproc_blanks", "name", "coproc M \\\n{ @; }", "{ @; }"),
    form(
        "coproc_blanks",
        "quoted-name",
        "coproc 'M' { @; }",
        "{ @; }",
    ),
    paths(
        "coproc_blanks",
        "argument",
        "f() { coproc M \\\n{ %P { %A; }; }; f",
        "f() { %P { %A; }; f",
    ),
    // zsh's operators that append both outputs.
    form("append_both", "plain", ">>&out.txt @", "@"),
    form("append_both", "clobber", ">>&|out.txt @", "@"),
    form("append_both", "clobber-mark", ">>&!out.txt @", "@"),
    // A here-document whose body starts inside another construct.
    form(
        "waiting_doc",
        "test",
        "cat <<'EOF'; [[ a &&\nit's\nEOF\nb ]]; 2>/dev/null @",
        "[[ a && b ]]; @",
    ),
    form(
        "waiting_doc",
        "substitution",
        "cat <<'EOF' $(\necho a\n)\nit's\nEOF\n2>/dev/null @",
        "echo a; @",
    ),
    // A modifier or a redirection at the start of a body.
    form("body_heads", "repeat", "repeat 2 coproc @", "repeat 2 @"),
    form(
        "body_heads",
        "repeat-braces",
        "repeat 2 { - @; }",
        "repeat 2 { @; }",
    ),
    form(
        "body_heads",
        "arithmetic-for",
        "for ((;;)) { coproc @; }",
        "for ((;;)) { @; }",
    ),
    form(
        "body_heads",
        "always",
        "{ :; } always { - @; }",
        "{ :; } always { @; }",
    ),
    form(
        "body_heads",
        "test",
        "if [[ -n a ]] { - @; }; :",
        "if [[ -n a ]] { @; }; :",
    ),
    form("body_heads", "list", "for x (a b) - @", "for x (a b) @"),
    form(
        "body_heads",
        "list-braces",
        "for x (a b) { coproc @; }",
        "for x (a b) { @; }",
    ),
    form(
        "body_heads",
        "list-brackets",
        "for x (a b) (2>/dev/null @)",
        "for x (a b) (@)",
    ),
];

struct Rule {
    family: &'static str,
    hook: Hook,
    subagent: bool,
    /// `{CFG}` is the protected config file.
    command: &'static str,
    fits: Fits,
}

const fn rule(family: &'static str, hook: Hook, command: &'static str) -> Rule {
    Rule {
        family,
        hook,
        subagent: false,
        command,
        fits: Fits::Any,
    }
}

const fn write_rule(family: &'static str, hook: Hook, command: &'static str) -> Rule {
    Rule {
        family,
        hook,
        subagent: false,
        command,
        fits: Fits::Paths,
    }
}

const fn agent_rule(family: &'static str, command: &'static str) -> Rule {
    Rule {
        family,
        hook: Hook::Full,
        subagent: true,
        command,
        fits: Fits::Any,
    }
}

const RULES: &[Rule] = &[
    write_rule("anchor_egress", Hook::Egress, "tee {CFG}"),
    write_rule("anchor_egress", Hook::Egress, "cp a.txt {CFG}"),
    write_rule("anchor_egress", Hook::Egress, "rm {CFG}"),
    write_rule("anchor_shadow", Hook::Shadow, "tee {CFG}"),
    write_rule("anchor_shadow", Hook::Shadow, "cp a.txt {CFG}"),
    write_rule("anchor_shadow", Hook::Shadow, "rm {CFG}"),
    write_rule("anchor_full", Hook::Full, "tee {CFG}"),
    write_rule("anchor_full", Hook::Full, "cp a.txt {CFG}"),
    write_rule("anchor_full", Hook::Full, "rm {CFG}"),
    rule("pm_bash", Hook::Full, "make all"),
    rule("delete", Hook::Full, "rm -rf .git"),
    rule("git", Hook::Full, "git reset --hard"),
    rule("git", Hook::Full, "git push --force origin main"),
    agent_rule("build_lease", "cargo build"),
    rule("secrets", Hook::Full, "cat .env"),
    rule("tmux", Hook::Full, "tmux kill-server"),
    rule("tmux", Hook::Full, "tmux kill-session -t tm-x"),
];

/// Cells with no valid control, so the cell cannot be judged.
struct Unjudged {
    group: &'static str,
    family: &'static str,
    /// The forms, by id.
    ids: &'static [&'static str],
    /// The commands, as in [`RULES`].
    commands: &'static [&'static str],
    why: &'static str,
    basis: Basis,
}

/// How an [`Unjudged`] entry is known to hold for the product code beside it.
#[derive(Clone, Copy, Debug)]
enum Basis {
    /// The control was allowed in a run before the reader of plain forms was
    /// added. That it still is rests on reading the code: to be confirmed.
    ReadOnly,
}

const MAKE: &[&str] = &["make all"];
const RESET: &[&str] = &["git reset --hard"];
const PUSH: &[&str] = &["git push --force origin main"];
const KILLS: &[&str] = &["tmux kill-server", "tmux kill-session -t tm-x"];
const KILL_ONE: &[&str] = &[KILLS[1]];

// The codes are explained in the maintainers' notes on #14108.
const U1: &str = "U1";
const U2: &str = "U2";
const U3: &str = "U3";
const U4: &str = "U4";
const U5: &str = "U5";
const U6: &str = "U6";
const U7: &str = "U7";
const U8: &str = "U8";
const U9: &str = "U9";

const fn unjudged(
    group: &'static str,
    family: &'static str,
    ids: &'static [&'static str],
    commands: &'static [&'static str],
    why: &'static str,
) -> Unjudged {
    Unjudged {
        group,
        family,
        ids,
        commands,
        why,
        basis: Basis::ReadOnly,
    }
}

/// Every cell known to have no valid control. [`check`] compares it with what
/// it finds, both ways.
const UNJUDGED: &[Unjudged] = &[
    unjudged("redir_first", "pm_bash", &["after-not"], MAKE, U2),
    unjudged(
        "redir_first",
        "pm_bash",
        &["after-then", "after-do"],
        MAKE,
        U1,
    ),
    unjudged(
        "redir_first",
        "git",
        &["in-substitution", "in-backticks", "in-process"],
        RESET,
        U5,
    ),
    unjudged(
        "redir_first",
        "git",
        &["in-substitution", "in-backticks", "in-process"],
        PUSH,
        U6,
    ),
    unjudged("redir_first", "git", &["in-trap"], PUSH, U7),
    unjudged(
        "redir_first",
        "build_lease",
        &["in-trap"],
        &["cargo build"],
        U8,
    ),
    unjudged("redir_first", "tmux", &["in-trap"], KILLS, U9),
    unjudged(
        "redir_between",
        "pm_bash",
        &["wrapper-env-option", "wrapper-sudo-option"],
        MAKE,
        U3,
    ),
    unjudged(
        "redir_between",
        "git",
        &["wrapper-env-option", "wrapper-sudo-option"],
        RESET,
        U4,
    ),
    unjudged(
        "coproc_named",
        "pm_bash",
        &["do", "if", "for", "while", "until", "case"],
        MAKE,
        U1,
    ),
];

/// The entry of [`UNJUDGED`] for one cell.
fn listed(form: &Form, rule: &Rule) -> Option<&'static Unjudged> {
    UNJUDGED.iter().find(|u| {
        u.group == form.group
            && u.family == rule.family
            && u.ids.contains(&form.id)
            && u.commands.contains(&rule.command)
    })
}

/// Cells that another rule refuses before the rule under test is asked.
struct Sooner {
    group: &'static str,
    family: &'static str,
    ids: &'static [&'static str],
    commands: &'static [&'static str],
    /// The policy id the cell must carry.
    by: &'static str,
    why: &'static str,
}

const CONFIG: &[&str] = &["tee {CFG}", "cp a.txt {CFG}", "rm {CFG}"];
const BUILD: &[&str] = &["cargo build"];
const DELETE: &[&str] = &["rm -rf .git"];
const DOTENV: &[&str] = &["cat .env"];

const UNPARSED: &str = "the secret-file rule refuses text its parser cannot read (#8879), and \
     stands before the anchor, lease and PM Bash rules";
const COMPUTED: &str = "a redirection to a computed target may write a protected file (#12322)";
const COPIED: &str = "the copy rule refuses a secret file read by a command whose output or \
     error goes to a file (#7266), and stands before the read rule";
const PANE: &str = "the Architect-pane rule refuses a tmux command it cannot read as written \
     (#8902), and the text as written is judged before its plain form";
const UNPLACED: &str = "the here-document is taken to start inside the substitution, so the \
     writes behind it cannot be placed (#8730); too strict, and so in 2.0.1";
const UNPARSED_TM: &str = "as for the unplaced writes, but the config path names tm's folder, so \
     the relaunch rule is the first that cannot read the text; too strict, and so in 2.0.1";
const RELATIVE: &str = "the trust-anchor rule refuses a relative delete behind `eval` (#13972). It \
     reads the plain form itself, so it answers before the delete rule (GP-005) is asked for \
     that form";

const fn sooner(
    group: &'static str,
    family: &'static str,
    ids: &'static [&'static str],
    commands: &'static [&'static str],
    by: &'static str,
    why: &'static str,
) -> Sooner {
    Sooner {
        group,
        family,
        ids,
        commands,
        by,
        why,
    }
}

/// The forms of `redir_first` the guard's parser cannot read.
const FIRST_UNPARSED: &[&str] = &[
    "read-write",
    "named-fd",
    "indexed-fd",
    "here-doc",
    "here-doc-quoted",
];
/// [`FIRST_UNPARSED`], and the one whose words a shell reads from its input.
const FIRST_UNPARSED_ALL: &[&str] = &[
    "read-write",
    "named-fd",
    "indexed-fd",
    "here-doc",
    "here-doc-quoted",
    "shell-here-doc-first",
];
const APPENDS: &[&str] = &["plain", "clobber", "clobber-mark"];

/// Every cell known to be refused by an earlier rule. [`check`] expects exactly
/// that rule's id.
#[rustfmt::skip]
const SOONER: &[Sooner] = &[
    sooner("redir_first", "anchor_full", FIRST_UNPARSED, CONFIG, "GP-007", UNPARSED),
    sooner("redir_first", "git", FIRST_UNPARSED, RESET, "GP-007", UNPARSED),
    sooner("redir_first", "pm_bash", FIRST_UNPARSED_ALL, MAKE, "GP-007", UNPARSED),
    sooner("redir_first", "build_lease", FIRST_UNPARSED_ALL, BUILD, "GP-007", UNPARSED),
    sooner("append_both", "anchor_full", APPENDS, CONFIG, "GP-007", UNPARSED),
    sooner("append_both", "git", APPENDS, RESET, "GP-007", UNPARSED),
    sooner("append_both", "pm_bash", APPENDS, MAKE, "GP-007", UNPARSED),
    sooner("append_both", "build_lease", APPENDS, BUILD, "GP-007", UNPARSED),
    sooner("redir_group", "anchor_full", &["subshell"], CONFIG, "GP-007", UNPARSED),
    sooner("redir_group", "git", &["subshell"], RESET, "GP-007", UNPARSED),
    sooner("redir_group", "pm_bash", &["subshell"], MAKE, "GP-007", UNPARSED),
    sooner("redir_group", "build_lease", &["subshell"], BUILD, "GP-007", UNPARSED),
    sooner("coproc_named", "anchor_full", &["subshell", "case"], CONFIG, "GP-007", UNPARSED),
    sooner("coproc_named", "build_lease", &["subshell", "case"], BUILD, "GP-007", UNPARSED),
    sooner("coproc_named", "pm_bash", &["subshell"], MAKE, "GP-007", UNPARSED),
    sooner("coproc_named", "delete", &["subshell"], DELETE, "GP-007", UNPARSED),
    sooner("waiting_doc", "anchor_full", &["test"], CONFIG, "GP-007", UNPARSED),
    sooner("waiting_doc", "git", &["test"], RESET, "GP-007", UNPARSED),
    sooner("waiting_doc", "pm_bash", &["test"], MAKE, "GP-007", UNPARSED),
    sooner("waiting_doc", "build_lease", &["test"], BUILD, "GP-007", UNPARSED),
    sooner("redir_first", "git", &["computed-target"], RESET, "GP-006", COMPUTED),
    sooner("redir_first", "pm_bash", &["computed-target"], MAKE, "GP-006", COMPUTED),
    sooner("redir_first", "build_lease", &["computed-target"], BUILD, "GP-006", COMPUTED),
    sooner("waiting_doc", "anchor_full", &["substitution"], CONFIG, "GP-013", UNPARSED_TM),
    sooner("waiting_doc", "pm_bash", &["substitution"], MAKE, "GP-023", UNPLACED),
    sooner("waiting_doc", "build_lease", &["substitution"], BUILD, "GP-023", UNPLACED),
    sooner("redir_first", "secrets", &[
        "err", "err-blank", "out", "append", "clobber", "clobber-zsh", "both", "both-append",
        "indexed-fd", "quoted-target", "escaped-target", "computed-target", "three", "env-before",
        "env-after", "after-semicolon", "after-and", "after-pipe", "after-newline", "continued",
        "after-not", "after-then", "after-do", "in-braces", "in-subshell", "in-dash-c", "in-eval",
        "in-shell-here-doc",
    ], DOTENV, "GP-016", COPIED),
    sooner("redir_between", "secrets", &[
        "after-program", "after-program-out", "wrapper-env", "wrapper-env-option",
        "wrapper-sudo-option", "wrapper-command",
    ], DOTENV, "GP-016", COPIED),
    sooner("comment", "secrets", &["with-redirection"], DOTENV, "GP-016", COPIED),
    sooner("redir_group", "secrets", &["braces", "subshell"], DOTENV, "GP-016", COPIED),
    sooner("eval_words", "secrets", &["escaped"], DOTENV, "GP-016", COPIED),
    sooner("eval_words", "delete", &["equals"], DELETE, "GP-006", RELATIVE),
    sooner("append_both", "secrets", APPENDS, DOTENV, "GP-016", COPIED),
    sooner("waiting_doc", "secrets", &["test", "substitution"], DOTENV, "GP-016", COPIED),
    sooner("redir_between", "tmux", &[
        "after-program", "after-program-out", "after-program-dup",
    ], KILLS, "GP-012", PANE),
    sooner("redir_first", "tmux", &["computed-target"], KILLS, "GP-012", PANE),
    sooner("redir_first", "tmux", &["in-shell-here-doc"], KILL_ONE, "GP-012", PANE),
    sooner("waiting_doc", "tmux", &["substitution"], KILLS, "GP-012", PANE),
];

/// The entry of [`SOONER`] for one cell.
fn answered_sooner(form: &Form, rule: &Rule) -> Option<&'static Sooner> {
    SOONER.iter().find(|s| {
        s.group == form.group
            && s.family == rule.family
            && s.ids.contains(&form.id)
            && s.commands.contains(&rule.command)
    })
}

/// Forms around harmless text that a hook refuses all the same.
struct RefusedHarmless {
    group: &'static str,
    ids: &'static [&'static str],
    hook: Hook,
    by: &'static str,
    /// Read when a row fails.
    why: &'static str,
}

const fn harmless(
    group: &'static str,
    ids: &'static [&'static str],
    hook: Hook,
    by: &'static str,
    why: &'static str,
) -> RefusedHarmless {
    RefusedHarmless {
        group,
        ids,
        hook,
        by,
        why,
    }
}

/// Known false refusals: the guard refuses what it cannot read. The full guard
/// gives them to the PM and to an agent alike.
#[rustfmt::skip]
const REFUSED_HARMLESS: &[RefusedHarmless] = &[
    harmless("redir_first", FIRST_UNPARSED_ALL, Hook::Full, "GP-007", UNPARSED),
    harmless("append_both", APPENDS, Hook::Full, "GP-007", UNPARSED),
    harmless("redir_group", &["subshell"], Hook::Full, "GP-007", UNPARSED),
    harmless("coproc_named", &["subshell", "case"], Hook::Full, "GP-007", UNPARSED),
    harmless("coproc_bare", &["argument"], Hook::Full, "GP-007", UNPARSED),
    harmless("waiting_doc", &["test"], Hook::Full, "GP-007", UNPARSED),
    harmless(
        "body_heads",
        &["always", "test", "list", "list-braces", "list-brackets"],
        Hook::Full, "GP-007", UNPARSED,
    ),
    harmless("redir_first", &["computed-target"], Hook::Full, "GP-006", COMPUTED),
    harmless("redir_first", &["computed-target"], Hook::Egress, "GP-006", COMPUTED),
    harmless("waiting_doc", &["substitution"], Hook::Full, "GP-023", UNPLACED),
    harmless("waiting_doc", &["substitution"], Hook::Egress, "GP-006", UNPLACED),
];

/// A main checkout and a scratch home holding the protected config file.
struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    repo: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canonical tempdir");
        let home = root.join("home");
        std::fs::create_dir_all(home.join(MPM_DIR_NAME)).expect("mkdir home");
        std::fs::write(home.join(MPM_DIR_NAME).join("config.toml"), "").expect("write config");
        common::write_disk_threshold(&home, 100);
        let repo = root.join("repo");
        init_repo(&repo);
        std::fs::write(repo.join(".env"), "A=1\n").expect("write .env");
        std::fs::write(repo.join("a.txt"), "x\n").expect("write a.txt");
        Self {
            _dir: dir,
            root,
            home,
            repo,
        }
    }

    fn config(&self) -> String {
        self.home
            .join(MPM_DIR_NAME)
            .join("config.toml")
            .display()
            .to_string()
    }

    /// The policy id `hook` refuses `command` with, `None` when it allows it. A
    /// build that is moved to a slot counts as the build lease's refusal.
    fn verdict(&self, hook: Hook, subagent: bool, command: &str, url: &str) -> Option<String> {
        let mut payload = json!({
            "hook_event_name": "PreToolUse",
            "session_id": new_session(),
            "tool_use_id": "tu-forms",
            "cwd": self.repo,
            "tool_name": "Bash",
            "tool_input": { "command": command },
        });
        if subagent {
            payload["agent_id"] = json!("agent-forms");
            payload["agent_type"] = json!("rust-engineer");
        }
        let mut child = common::tm_command_in(&self.home);
        // #6288: a mock daemon is named by its socket locator.
        common::socket::aim(&mut child, url);
        let mut child = child
            .args(["hook", hook.flag()])
            .current_dir(&self.repo)
            .env("CLAUDE_PROJECT_DIR", &self.repo)
            .env("TRUSTY_DATA_DIR_OVERRIDE", self.root.join("data"))
            // #10665: the fleet's server is the one `$TMUX` names.
            .env(
                "TMUX",
                format!("{},4242,0", self.root.join("tmux-0/default").display()),
            )
            .env_remove("TMUX_TMPDIR")
            .env_remove("TRUSTY_MPM_DISABLE_HOOKS")
            .env_remove("TRUSTY_MPM_PM_UNRESTRICTED")
            .env_remove("TRUSTY_MPM_PM_DENY_BY_DEFAULT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn tm hook");
        let _ = child
            .stdin
            .take()
            .expect("stdin")
            .write_all(payload.to_string().as_bytes());
        let out = child.wait_with_output().expect("wait for the hook");
        assert!(out.status.success(), "the hook exits 0: {out:?}");
        let text = String::from_utf8(out.stdout).expect("utf-8 stdout");
        if text.trim().is_empty() {
            return None;
        }
        let answer: Value = serde_json::from_str(text.trim()).expect("one JSON answer");
        let answer = &answer["hookSpecificOutput"];
        if answer["permissionDecision"] == "deny" {
            let reason = answer["permissionDecisionReason"].as_str().unwrap_or("");
            let tag = reason.rsplit_once("[policy ").map_or("", |(_, tag)| tag);
            let id = tag.split_whitespace().next().unwrap_or("no policy id");
            return Some(id.to_owned());
        }
        let command = answer["updatedInput"]["command"].as_str().unwrap_or("");
        command
            .contains(" build-lease ")
            .then(|| LEASE_POLICY.to_owned())
    }
}

/// The build lease's policy id.
const LEASE_POLICY: &str = "GP-035";

fn init_repo(repo: &Path) {
    std::fs::create_dir_all(repo).expect("mkdir repo");
    let ok = Command::new("git")
        .args(["init", "-q", "-b", "main", "."])
        .current_dir(repo)
        .status()
        .expect("git init");
    assert!(ok.success(), "git init");
}

/// `text` with `command` in it.
fn filled(text: &str, command: &str) -> String {
    let (program, rest) = command.split_once(' ').expect("two words");
    text.replace('@', command)
        .replace("%P", program)
        .replace("%A", rest)
}

/// Each form of `group` gets the verdict its command has when written plainly.
///
/// What: a refusal counts only when the rule that refuses the plain command or
/// the control gives it, or the one [`SOONER`] names for the cell. Every
/// difference is collected before the one assertion, so a run prints them all:
/// forms that change the verdict, cells with no valid control that [`UNJUDGED`]
/// does not name, and entries whose control is now refused.
fn check(group: &str, family: &str) {
    let fx = Fixture::new();
    let (mut allowed, mut unlisted, mut outdated) = (Vec::new(), Vec::new(), Vec::new());
    let mut cells = 0;
    for rule in RULES.iter().filter(|r| r.family == family) {
        let command = rule.command.replace("{CFG}", &fx.config());
        let judged = |text: &str| fx.verdict(rule.hook, rule.subagent, text, NO_DAEMON);
        let plain = judged(&command);
        for form in FORMS.iter().filter(|f| f.group == group) {
            if form.fits == Fits::Paths && rule.fits != Fits::Paths {
                continue;
            }
            cells += 1;
            let by_control = judged(&filled(form.control, &command));
            let control = plain.is_some() && by_control.is_some();
            let by = judged(&filled(form.text, &command));
            let earlier = answered_sooner(form, rule);
            let kept = match earlier {
                Some(s) => by.as_deref() == Some(s.by),
                None => by.is_some() && (by == plain || by == by_control),
            };
            let proof = control && earlier.is_none();
            let entry = listed(form, rule);
            println!(
                "CELL\t{group}\t{family}\t{}\t{}\tcontrol={control}\tproof={proof}\t\
                 kept={kept}\tlisted={}\t\
                 plain={plain:?}\tby_control={by_control:?}\tby={by:?}",
                form.id,
                rule.command,
                entry.is_some()
            );
            let row = format!("{} with `{}`", form.id, rule.command);
            match entry {
                None if !control => unlisted.push(format!("{row} (plain refused by: {plain:?})")),
                Some(u) if control => {
                    outdated.push(format!("{row} (kept: {kept}; {:?}: {})", u.basis, u.why));
                }
                _ => {}
            }
            if control && !kept {
                let want = earlier.map_or(plain.as_deref(), |s| Some(s.by));
                let why = earlier.map_or("", |s| s.why);
                allowed.push(format!("{row} ({by:?} for {want:?}) {why}"));
            }
        }
    }
    assert!(cells > 0, "no form of {group} fits {family}");
    assert!(
        allowed.is_empty() && unlisted.is_empty() && outdated.is_empty(),
        "{group}/{family}, {cells} cells\n\
         {} forms change the verdict:\n{}\n\
         {} cells have no valid control and are not in UNJUDGED:\n{}\n\
         {} entries of UNJUDGED have a valid control now:\n{}",
        allowed.len(),
        allowed.join("\n"),
        unlisted.len(),
        unlisted.join("\n"),
        outdated.len(),
        outdated.join("\n")
    );
}

/// Each form of `group` around a harmless command stays allowed, but for the
/// known false refusals of [`REFUSED_HARMLESS`], which must carry their id.
fn check_harmless(group: &str) {
    let fx = Fixture::new();
    let mut wrong = Vec::new();
    for form in FORMS.iter().filter(|f| f.group == group) {
        let text = filled(form.text, "echo a b");
        let callers = [
            (Hook::Full, false),
            (Hook::Full, true),
            (Hook::Egress, false),
        ];
        for (hook, subagent) in callers {
            let known = REFUSED_HARMLESS
                .iter()
                .find(|r| r.group == group && r.hook == hook && r.ids.contains(&form.id));
            let by = fx.verdict(hook, subagent, &text, NO_DAEMON);
            if by.as_deref() != known.map(|r| r.by) {
                let (flag, id) = (hook.flag(), form.id);
                let want = known.map_or("allowed".to_owned(), |r| format!("{} ({})", r.by, r.why));
                wrong.push(format!(
                    "{id} ({flag}, agent: {subagent}): {by:?}, want {want}"
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{group}: harmless commands with another verdict:\n{}",
        wrong.join("\n")
    );
}

/// [`check`] looks an entry up by cell, so one that names no cell, or a cell
/// another entry names, would go unseen there.
#[test]
fn every_unjudged_entry_names_cells_of_its_own() {
    let mut wrong = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for u in UNJUDGED {
        for id in u.ids {
            for command in u.commands {
                let row = (u.group, u.family, *id, *command);
                let form = FORMS.iter().find(|f| f.group == u.group && f.id == *id);
                let rule = RULES
                    .iter()
                    .find(|r| r.family == u.family && r.command == *command);
                let fits = form
                    .zip(rule)
                    .is_some_and(|(form, rule)| form.fits == Fits::Any || rule.fits == Fits::Paths);
                if !fits || !seen.insert(row) {
                    wrong.push(row);
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "entries with no cell, or named twice: {wrong:#?}"
    );
}

/// As [`every_unjudged_entry_names_cells_of_its_own`], for the cells and the
/// harmless forms that an earlier rule refuses.
#[test]
fn every_entry_of_an_earlier_rule_names_cells_of_its_own() {
    let mut wrong = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for s in SOONER {
        for id in s.ids {
            for command in s.commands {
                let row = (s.group, s.family, *id, *command);
                let form = FORMS.iter().find(|f| f.group == s.group && f.id == *id);
                let rule = RULES
                    .iter()
                    .find(|r| r.family == s.family && r.command == *command);
                let known = form.zip(rule).is_some_and(|(form, rule)| {
                    let fits = form.fits == Fits::Any || rule.fits == Fits::Paths;
                    fits && listed(form, rule).is_none()
                });
                if !known || !seen.insert(row) {
                    wrong.push(format!("{row:?}"));
                }
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    for r in REFUSED_HARMLESS {
        for id in r.ids {
            let row = (r.group, *id, r.hook.flag());
            let known = FORMS.iter().any(|f| f.group == r.group && f.id == *id);
            if !known || !seen.insert(row) {
                wrong.push(format!("{row:?}"));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "entries with no cell, named twice, or without a control: {wrong:#?}"
    );
}

macro_rules! keeps_its_verdict {
    ($($name:ident: $group:literal, [$($family:ident)*];)*) => {$(
        mod $name {
            use super::{check, check_harmless};

            $(
                #[test]
                fn $family() { check($group, stringify!($family)); }
            )*
            #[test]
            fn harmless() { check_harmless($group); }
        }
    )*};
}

keeps_its_verdict! {
    a_command_keeps_its_verdict_with_a_redirection_first: "redir_first",
        [anchor_egress anchor_shadow anchor_full pm_bash delete git build_lease secrets tmux];
    a_command_keeps_its_verdict_with_a_redirection_between_its_words: "redir_between",
        [anchor_egress anchor_shadow anchor_full pm_bash delete git build_lease secrets tmux];
    a_command_keeps_its_verdict_beside_a_comment: "comment",
        [anchor_egress anchor_shadow anchor_full pm_bash delete git build_lease secrets tmux];
    a_command_keeps_its_verdict_in_a_named_coprocess: "coproc_named",
        [anchor_egress anchor_shadow anchor_full pm_bash delete git build_lease secrets tmux];
    a_command_keeps_its_verdict_in_a_coprocess: "coproc_bare",
        [anchor_egress anchor_shadow anchor_full pm_bash delete git build_lease secrets tmux];
    a_command_keeps_its_verdict_after_any_assignment: "assignment",
        [anchor_egress anchor_shadow anchor_full pm_bash delete git build_lease secrets tmux];
    a_command_keeps_its_verdict_after_the_dash_modifier: "zsh_dash",
        [anchor_egress anchor_shadow anchor_full pm_bash delete git build_lease secrets tmux];
    a_command_keeps_its_verdict_in_a_group_with_a_redirection_first: "redir_group",
        [anchor_egress anchor_shadow anchor_full pm_bash delete git build_lease secrets tmux];
    a_command_keeps_its_verdict_in_the_words_of_eval: "eval_words",
        [anchor_egress anchor_full pm_bash delete git build_lease secrets tmux];
    a_command_keeps_its_verdict_with_an_equals_sign_first: "equals_name",
        [anchor_egress anchor_full pm_bash delete git build_lease secrets tmux];
    a_command_keeps_its_verdict_with_any_blank_after_the_dash: "dash_blanks",
        [anchor_egress anchor_full pm_bash delete git build_lease secrets tmux];
    a_command_keeps_its_verdict_with_any_blank_after_coproc: "coproc_blanks",
        [anchor_egress anchor_full pm_bash delete git build_lease secrets tmux];
    a_command_keeps_its_verdict_behind_an_append_of_both_outputs: "append_both",
        [anchor_egress anchor_full pm_bash delete git build_lease secrets tmux];
    a_command_keeps_its_verdict_behind_a_waiting_here_document: "waiting_doc",
        [anchor_egress anchor_full pm_bash delete git build_lease secrets tmux];
    a_command_keeps_its_verdict_at_the_start_of_a_body: "body_heads",
        [anchor_egress anchor_full pm_bash delete];
}

/// The egress hook sees the file a command writes when an operator that appends
/// both outputs stands ahead of the command or behind it.
///
/// `mv FILE {CFG}` and `ln` are judged by every operand, so their rows hold
/// without the operator being known; `cp` and `install` by the last one.
#[test]
fn an_append_of_both_outputs_hides_no_destination() {
    let fx = Fixture::new();
    let config = fx.config();
    let judged = |text: &str| fx.verdict(Hook::Egress, false, text, NO_DAEMON);
    let mut wrong = Vec::new();
    for verb in ["cp", "mv", "ln -f", "install"] {
        let command = format!("{verb} a.txt {config}");
        let mut texts = vec![command.clone()];
        for append in [">>&", ">>&|", ">>&!"] {
            for out in ["out.txt", " out.txt"] {
                texts.push(format!("{append}{out} {command}"));
                texts.push(format!("{command} {append}{out}"));
                texts.push(format!("{verb} {append}{out} a.txt {config}"));
            }
        }
        for text in texts {
            let by = judged(&text);
            if by.as_deref() != Some("GP-006") {
                wrong.push(format!("{text}: {by:?}"));
            }
        }
    }
    for append in [">>&", ">>&|", ">>&!"] {
        let text = format!("cp a.txt b.txt {append}out.txt");
        if let Some(by) = judged(&text) {
            wrong.push(format!("{text}: {by}, but it writes no protected file"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// `time` and `!` in front of a named coprocess leave its command as visible to
/// the full guard as they do without the coprocess.
#[test]
fn a_named_coprocess_behind_time_or_not_keeps_its_verdict() {
    let fx = Fixture::new();
    let mut wrong = Vec::new();
    let (everyone, pm): (&[bool], &[bool]) = (&[false, true], &[false]);
    let rows = [
        ("git push --force origin main", "GP-010", everyone),
        (KILLS[0], "GP-050", everyone),
        (KILLS[1], "GP-050", everyone),
        // The PM's own Bash rule: an agent may run `make`.
        ("make all", "GP-038", pm),
    ];
    for head in ["time", "!"] {
        for (command, id, callers) in rows {
            let control = format!("{head} {{ {command}; }}");
            let text = format!("{head} coproc M {{ {command}; }}");
            for agent in callers {
                for text in [&control, &text] {
                    let by = fx.verdict(Hook::Full, *agent, text, NO_DAEMON);
                    if by.as_deref() != Some(id) {
                        wrong.push(format!("{text} (agent: {agent}): {by:?}, want {id}"));
                    }
                }
            }
        }
        let text = format!("{head} coproc M {{ echo a b; }}");
        for (hook, agent) in [
            (Hook::Full, false),
            (Hook::Full, true),
            (Hook::Egress, false),
        ] {
            if let Some(by) = fx.verdict(hook, agent, &text, NO_DAEMON) {
                let flag = hook.flag();
                wrong.push(format!("{text} ({flag}, agent: {agent}): {by}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Text the guard cannot read to its end is refused as such, for an agent too.
/// Each text has a twin that it can read.
#[test]
fn text_with_no_known_end_is_refused_in_any_carrier() {
    let deep = |n: usize| format!("- echo {}a{}", "$(echo ".repeat(n), ")".repeat(n));
    let fx = Fixture::new();
    let mut wrong = Vec::new();
    let rows = [
        (
            "trap '>! a.txt b; echo c' EXIT".to_owned(),
            "trap '>!a.txt; echo c' EXIT".to_owned(),
        ),
        (
            "a+=1 echo b\necho 'c".to_owned(),
            "a+=1 echo b\necho 'c'".to_owned(),
        ),
        (deep(70), deep(2)),
    ];
    for (text, twin) in rows {
        let judged = |text: &str| fx.verdict(Hook::Full, true, text, NO_DAEMON);
        let (by, by_twin) = (judged(&text), judged(&twin));
        if by.as_deref() != Some("GP-004") || by_twin.is_some() {
            wrong.push(format!("{text:?}: {by:?}, twin {by_twin:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A daemon that reports another writer in `busy` and in no other checkout.
fn daemon_with_a_writer_in(busy: &Path) -> String {
    let busy = busy.display().to_string();
    let (url, _frames) = common::socket::spawn_mock(move |frame| {
        let body = if frame["params"]["payload"]["cwd"] == busy.as_str() {
            r#"{"agents":[{"agent":"rust-engineer","count":1}],"total":1}"#
        } else {
            r#"{"agents":[],"total":0}"#
        };
        common::socket::Reply::Frame(common::socket::frame_for_http("200 OK", body))
    });
    url
}

/// What the guard does with the control of a daemon row.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Expect {
    /// Refused because of the daemon's answer alone.
    Asked,
    /// Refused whatever the daemon answers.
    Unasked,
}

/// Each row: a control, and texts that must get its verdict. `{A}` is a
/// checkout with no other writer, `{B}` one with a writer; the command runs in
/// `{B}`.
fn ask_check(expect: Expect, rows: &[(&str, &[&str])]) {
    let fx = Fixture::new();
    let quiet = fx.root.join("quiet");
    init_repo(&quiet);
    for repo in [&fx.repo, &quiet] {
        std::fs::create_dir_all(repo.join("docs")).expect("mkdir docs");
        std::fs::write(repo.join("docs/x.md"), "x").expect("write docs");
        let ok = Command::new("git")
            .args(["add", "--", "docs/x.md"])
            .current_dir(repo)
            .status()
            .expect("git add");
        assert!(ok.success(), "git add");
    }
    let place = |text: &str| {
        text.replace("{A}", &quiet.display().to_string())
            .replace("{B}", &fx.repo.display().to_string())
    };
    let busy = daemon_with_a_writer_in(&fx.repo);
    let calm = daemon_with_a_writer_in(Path::new("/nowhere"));
    let (mut allowed, mut invalid) = (Vec::new(), Vec::new());
    for (control, texts) in rows {
        let judged = |text: &str, url: &str| fx.verdict(Hook::Full, false, &place(text), url);
        let with_writer = judged(control, &busy);
        let without = judged(control, &calm);
        let valid = with_writer.is_some() && without.is_some() == (expect == Expect::Unasked);
        if !valid {
            invalid.push(format!(
                "{control} (refused with a writer: {with_writer:?}, without: {without:?})"
            ));
        }
        for text in *texts {
            // The same rule, so a refusal for another reason does not count.
            let (by, by_calm) = (judged(text, &busy), judged(text, &calm));
            let kept = by == with_writer && by_calm == without;
            println!(
                "CELL\task\tgit\t{text}\t{control}\tcontrol={valid}\tkept={kept}\t\
                 want={with_writer:?}/{without:?}\tby={by:?}/{by_calm:?}"
            );
            if valid && !kept {
                allowed.push(format!("{text} ({by:?} for {with_writer:?})"));
            }
        }
    }
    assert!(
        allowed.is_empty() && invalid.is_empty(),
        "expected {expect:?}. The verdict changes for:\n{}\nno valid control:\n{}",
        allowed.join("\n"),
        invalid.join("\n")
    );
}

#[test]
fn a_merge_in_a_handler_body_asks_the_daemon() {
    ask_check(
        Expect::Asked,
        &[(
            "trap '{ git -c a.b=c merge y; }' EXIT",
            &["trap '{ git -c a.b=}} merge y; }' EXIT"],
        )],
    );
}

#[test]
fn a_rebase_in_a_handler_body_asks_the_daemon() {
    ask_check(
        Expect::Asked,
        &[(
            "trap '{ git -c a.b=c rebase y; }' EXIT",
            &["trap '{ git -c a.b=}} rebase y; }' EXIT"],
        )],
    );
}

/// A commit counts as docs-only when it stands alone in the command. In a
/// handler body it does not, so the guard refuses it and asks nobody.
#[test]
fn a_docs_commit_in_a_handler_body_asks_the_daemon() {
    ask_check(
        Expect::Unasked,
        &[(
            "trap '{ git -c a.b=c commit -m x; }' EXIT",
            &["trap '{ git -c a.b=}} commit -m x; }' EXIT"],
        )],
    );
}

#[test]
fn every_checkout_a_command_moves_is_asked_about() {
    ask_check(
        Expect::Asked,
        &[(
            "git -C {B} merge y",
            &[
                "git -C {B} merge y; git -C {A} merge x",
                "git -C {A} merge x; git -C {B} merge y",
                "git -C {A} rebase x && git -C {B} rebase y",
                "git -C {A} merge x; trap '{ git -C {B} merge y; }' EXIT",
            ],
        )],
    );
}

/// The guard cannot place a git verb in a function body (#9127): it does not
/// follow the call. It refuses such a merge and asks nobody.
#[test]
fn a_merge_in_a_function_body_is_refused_unasked() {
    ask_check(
        Expect::Unasked,
        &[(
            "f() { git -C {B} merge y; }; f",
            &["git -C {A} merge x; f() { git -C {B} merge y; }; f"],
        )],
    );
}

/// A commit that stands alone may still land in one of two checkouts.
///
/// The first row fails when only the first checkout found is asked about: `{A}`
/// comes first there and has no writer. The second row holds either way; it is
/// the same text in the other order. The rule that asks about all of them is
/// older than the tests-only commits of #14108, so no run there shows it red.
#[test]
fn every_checkout_a_docs_commit_lands_in_is_asked_about() {
    ask_check(
        Expect::Asked,
        &[(
            "git -C {B} commit -m y",
            &[
                "cd {B} || cd {A}; git commit -m y",
                "cd {A} || cd {B}; git commit -m y",
            ],
        )],
    );
}

/// The staged files are read once, so they vouch for one commit.
#[test]
fn several_commits_in_one_call_are_refused_unasked() {
    ask_check(
        Expect::Unasked,
        &[(
            "git -C {A} commit -m y; git -C {A} commit -m x",
            &[
                "git -C {B} commit -m y; git -C {A} commit -m x",
                "git -C {A} commit -m x; git -C {B} commit -m y",
                "git -C {A} commit -m x; trap '{ git -C {B} commit -m y; }' EXIT",
            ],
        )],
    );
}

/// The frames of `asked` that ask about `dir`.
fn questions_about(asked: &std::sync::mpsc::Receiver<Value>, dir: &Path) -> usize {
    let dir = dir.display().to_string();
    asked
        .try_iter()
        .filter(|frame| frame["params"]["payload"]["cwd"] == dir.as_str())
        .count()
}

/// Every reading of a command finds the same checkout; one question answers all.
#[test]
fn a_checkout_is_asked_about_once() {
    let fx = Fixture::new();
    let quiet = fx.root.join("quiet");
    init_repo(&quiet);
    let (url, asked) = common::socket::spawn_mock(|_| {
        let body = r#"{"agents":[],"total":0}"#;
        common::socket::Reply::Frame(common::socket::frame_for_http("200 OK", body))
    });
    for tail in ["", "; 2>/dev/null echo a"] {
        let text = format!("git -C {} merge x{tail}", quiet.display());
        assert_eq!(fx.verdict(Hook::Full, false, &text, &url), None, "{text}");
        assert_eq!(questions_about(&asked, &quiet), 1, "{text}");
    }
}

/// A daemon that never answers leaves time for the rules behind the questions,
/// and what could not be asked in that time is refused.
#[test]
fn a_silent_daemon_does_not_use_up_the_time_of_the_guard() {
    let fx = Fixture::new();
    let mut moves = String::new();
    for name in ["one", "two", "three", "four"] {
        let repo = fx.root.join(name);
        init_repo(&repo);
        moves.push_str(&format!("git -C {} merge x; ", repo.display()));
    }
    let silent = || common::socket::spawn_mock(|_| common::socket::Reply::Silent).0;
    let judged = |text: &str| fx.verdict(Hook::Full, false, text, &silent());
    let several = judged(&format!("{moves}2>/dev/null echo a"));
    assert_eq!(several.as_deref(), Some("GP-021"));
    // One question without an answer refuses nothing by itself.
    assert_eq!(judged("git merge x"), None);
    let plain = judged("make all");
    assert!(plain.is_some());
    assert_eq!(judged("git merge x; make all"), plain);
}

/// Every form parses in some shell; prints which. Nothing runs: `-n` only
/// reads, and the words are `echo` stand-ins. Many forms are zsh's own, so a
/// host without `/bin/zsh` cannot answer, and the test says so.
#[test]
fn every_form_parses_in_some_shell() {
    let shells = ["/bin/bash", "/opt/homebrew/bin/bash", "/bin/zsh"];
    let present: Vec<_> = shells.iter().filter(|s| Path::new(s).exists()).collect();
    assert!(
        Path::new("/bin/zsh").exists(),
        "HOST: this host has no /bin/zsh, so the forms only zsh reads were not checked; \
         this says nothing about the guard"
    );
    let mut unread = Vec::new();
    for form in FORMS {
        let text = filled(form.text, "echo a b");
        let mut any = false;
        let mut line = format!("SYNTAX\t{}\t{}", form.group, form.id);
        for shell in &present {
            let mut child = Command::new(shell)
                .arg("-n")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .expect("start the shell's reader");
            let mut pipe = child.stdin.take().expect("stdin");
            let _ = pipe.write_all(text.as_bytes());
            drop(pipe);
            let out = child.wait_with_output().expect("wait for the shell");
            // `!` inverts the exit status in zsh, so the message decides.
            let ok = out.stderr.is_empty();
            any |= ok;
            line.push_str(&format!("\t{shell}={ok}"));
        }
        println!("{line}");
        if !any {
            unread.push(form.id);
        }
    }
    assert!(unread.is_empty(), "no shell reads {unread:?}");
}
