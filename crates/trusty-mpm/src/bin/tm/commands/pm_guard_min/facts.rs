//! Shell text to structured facts, through tree-sitter-bash (#11431).
//!
//! Why: the old guard judged command text with a hand-written lexer, so a
//! heredoc body, a `python -c` string or prose in `--body` read as commands
//! (#10598, #10567). A real grammar knows which bytes are commands and which
//! are data, so the rules can decide on argv alone.
//! What: [`parse_bash`] walks the syntax tree and returns one [`Cmd`] per
//! simple command (nested command substitutions and literal script texts
//! included) plus every output-redirect target. A word the shell computes at
//! run time is [`Word::Dynamic`]; a command holding a substitution, an `eval`
//! or a parse error is `unparsed`.
//! Test: `facts_tests.rs`.

use std::cell::Cell;
use std::path::{Path, PathBuf};

use tree_sitter::{Node, Parser};

use super::paths::resolve;
use super::program::{basename, inner_commands, scripts, strip_wrappers};
use super::words::{self, expand_tilde, named_children, text};

/// Deepest syntax-tree recursion; deeper input is unparsed, never a stack overflow.
const MAX_DEPTH: usize = 256;
/// How many nested layers of script text (`bash -c`, `eval`, `trap`, a shell's
/// stdin) are parsed.
const MAX_SHELL_NESTING: usize = 3;
/// #14108: how many bytes of script text one call parses, over all layers.
const MAX_SCRIPT_BYTES: usize = 4 << 20;
/// #14108: how many directories a `cd` that may not take effect leaves open.
const MAX_OLD_CWDS: usize = 8;

/// One shell word after quote removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Word {
    /// The word's value is fixed by the text (`~` and `$HOME` expanded).
    Lit(String),
    /// The shell computes the value at run time (`$F`, `$(..)`, `$((..))`).
    Dynamic,
}

impl Word {
    /// The literal value, `None` when dynamic.
    pub(crate) fn lit(&self) -> Option<&str> {
        match self {
            Word::Lit(s) => Some(s),
            Word::Dynamic => None,
        }
    }
}

/// One simple command.
#[derive(Debug, Clone)]
pub(crate) struct Cmd {
    /// argv with wrappers (`sudo`, `env`, `nohup`, ...) removed; `argv[0]` is a basename.
    pub argv: Vec<Word>,
    /// The directory the command runs in (`cd` earlier in the input followed).
    pub cwd: PathBuf,
    /// A substitution, `eval`, a dynamic `argv[0]` or a parse error touched it.
    pub unparsed: bool,
}

impl Cmd {
    /// `argv[0]`, or `""` when dynamic.
    pub(crate) fn name(&self) -> &str {
        self.argv.first().and_then(Word::lit).unwrap_or("")
    }

    /// The literal words after `argv[0]`; dynamic words are skipped.
    pub(crate) fn lit_args(&self) -> Vec<&str> {
        self.argv.iter().skip(1).filter_map(Word::lit).collect()
    }
}

/// One output-redirect target and the directory it resolves against.
#[derive(Debug, Clone)]
pub(crate) struct Redirect {
    pub target: Word,
    pub cwd: PathBuf,
    /// #12419: the bytes the redirect writes, when the command text fixes
    /// them ([`redirect_content`]); `None` when they are not knowable.
    pub content: Option<String>,
}

/// Everything [`parse_bash`] learned from one command string.
#[derive(Debug, Default)]
pub(crate) struct Facts {
    pub cmds: Vec<Cmd>,
    pub redirects: Vec<Redirect>,
    /// Commands marked unparsed, plus one when the grammar reported an error.
    pub unparsed: usize,
    /// #10690: part of the input was never walked (no tree, a node past
    /// [`MAX_DEPTH`], a script past [`MAX_SHELL_NESTING`] or
    /// [`MAX_SCRIPT_BYTES`]), so commands may be missing; rule 1 cannot judge
    /// such a call.
    pub dropped: bool,
    /// #14108: the grammar reported an error, here or in a nested script, so a
    /// command may stand where no command node is.
    pub broken: bool,
    /// The directory after the last command.
    cwd: PathBuf,
    /// #14108: `Ctx::old_cwds` after the last command.
    old_cwds: Vec<PathBuf>,
}

struct Ctx<'a> {
    src: &'a [u8],
    home: &'a Path,
    cwd: PathBuf,
    /// #14108: the directories the commands may still run in, because a `cd`
    /// in the text of `eval` or in a second reading may not take effect.
    old_cwds: Vec<PathBuf>,
    has_error: bool,
    nesting: usize,
    /// #14108: what is left of [`MAX_SCRIPT_BYTES`].
    script_bytes: &'a Cell<usize>,
    /// #14108: words the grammar put in a redirection, per command node.
    trailing: Vec<Trailing>,
    out: Facts,
}

impl Ctx<'_> {
    /// Every directory the next command may run in, `cwd` first (#14108).
    fn cwds(&self) -> Vec<PathBuf> {
        let old = self.old_cwds.iter().filter(|old| **old != self.cwd);
        std::iter::once(&self.cwd).chain(old).cloned().collect()
    }

    /// Keep `old` in view after a move that may not take effect (#14108).
    fn keep_cwd(&mut self, old: PathBuf) {
        if old == self.cwd || self.old_cwds.contains(&old) {
            return;
        }
        if self.old_cwds.len() == MAX_OLD_CWDS {
            self.out.dropped = true;
            return;
        }
        self.old_cwds.push(old);
    }
}

/// The words of a command that follow one of its redirections (#14108).
struct Trailing {
    /// The id of the `command` node they belong to.
    command: usize,
    words: Vec<Word>,
    /// A substitution was inside one of them.
    subst: bool,
    /// Here-document bodies the command reads on stdin.
    stdin: Vec<String>,
}

/// Parse `src` as bash run from `cwd`.
///
/// Why: see the module doc.
/// What: a grammar that fails to load or a tree with an ERROR node still
/// yields every command it found, each marked unparsed.
/// Test: `heredoc_body_is_data_not_commands`, `substitution_marks_unparsed_and_still_yields_inner`.
pub(crate) fn parse_bash(src: &str, cwd: &Path, home: &Path) -> Facts {
    parse_nested(src, cwd, home, 0)
}

fn parse_nested(src: &str, cwd: &Path, home: &Path, nesting: usize) -> Facts {
    parse_script(src, cwd, home, nesting, &Cell::new(MAX_SCRIPT_BYTES))
}

fn parse_script(
    src: &str,
    cwd: &Path,
    home: &Path,
    nesting: usize,
    script_bytes: &Cell<usize>,
) -> Facts {
    parse_from(src, (cwd, &[]), home, nesting, script_bytes)
}

/// [`parse_script`] from the directories `Ctx::cwd` and `Ctx::old_cwds`.
fn parse_from(
    src: &str,
    (cwd, old_cwds): (&Path, &[PathBuf]),
    home: &Path,
    nesting: usize,
    script_bytes: &Cell<usize>,
) -> Facts {
    let mut parser = Parser::new();
    let tree = parser
        .set_language(&tree_sitter_bash::LANGUAGE.into())
        .ok()
        .and_then(|()| parser.parse(src, None));
    let Some(tree) = tree else {
        return Facts {
            unparsed: 1,
            dropped: true,
            broken: true,
            cwd: cwd.to_path_buf(),
            ..Facts::default()
        };
    };
    let root = tree.root_node();
    let mut ctx = Ctx {
        src: src.as_bytes(),
        home,
        cwd: cwd.to_path_buf(),
        old_cwds: old_cwds.to_vec(),
        has_error: root.has_error(),
        nesting,
        script_bytes,
        trailing: Vec::new(),
        out: Facts::default(),
    };
    visit(root, &mut ctx, 0);
    if ctx.has_error {
        for cmd in &mut ctx.out.cmds {
            cmd.unparsed = true;
        }
    }
    let mut out = ctx.out;
    out.cwd = ctx.cwd;
    out.old_cwds = ctx.old_cwds;
    out.broken = ctx.has_error;
    out.unparsed = out.cmds.iter().filter(|c| c.unparsed).count() + usize::from(ctx.has_error);
    out
}

fn visit(node: Node, ctx: &mut Ctx, depth: usize) {
    if depth > MAX_DEPTH {
        ctx.has_error = true;
        ctx.out.dropped = true;
        return;
    }
    match node.kind() {
        "command" => visit_command(node, ctx, depth),
        "file_redirect" => visit_redirect(node, ctx, depth),
        "redirected_statement" => visit_redirected(node, ctx, depth),
        // Heredoc bodies are data the command reads on stdin; #14108: a shell's
        // are read in `visit_redirected`.
        "heredoc_body" | "heredoc_start" | "heredoc_end" => {}
        _ => {
            for child in named_children(node) {
                visit(child, ctx, depth + 1);
            }
        }
    }
}

/// The target of a redirection, then every word written behind it.
fn destinations(node: Node) -> Vec<Node> {
    let mut cursor = node.walk();
    node.children_by_field_name("destination", &mut cursor)
        .collect()
}

/// A statement with redirections behind it.
///
/// Why (#14108): the grammar reads the words behind a redirection
/// (`tee 2>/dev/null FILE`) as more targets of it, or as arguments of the
/// here-document, though they are arguments of the command.
/// What: hands those words, and each here-document body, to the statement's
/// last command. Words behind a statement that ends in no simple command are
/// judged as a command of their own.
/// Test: `a_redirection_between_the_words_hides_no_write_14108`,
/// `a_string_the_shell_runs_is_read_14108`.
fn visit_redirected(node: Node, ctx: &mut Ctx, depth: usize) {
    let mut cursor = node.walk();
    let redirects: Vec<Node> = node
        .children_by_field_name("redirect", &mut cursor)
        .collect();
    let (mut words, mut subst) = (Vec::new(), false);
    let mut stdin = Vec::new();
    for redirect in redirects {
        for part in named_children(redirect) {
            if part.kind() == "heredoc_body" {
                stdin.push(text(part, ctx.src).to_owned());
            }
        }
        for word in words_behind(redirect) {
            let (word, s) = eval_word(word, ctx);
            subst |= s;
            words.push(word);
        }
    }
    if !words.is_empty() || !stdin.is_empty() {
        match node.child_by_field_name("body").and_then(last_command) {
            Some(command) => ctx.trailing.push(Trailing {
                command: command.id(),
                words,
                subst,
                stdin,
            }),
            None => push_command(words, subst, &[], ctx),
        }
    }
    for child in named_children(node) {
        visit(child, ctx, depth + 1);
    }
}

/// The words behind a `file_redirect` or `heredoc_redirect` that are not its target.
fn words_behind(redirect: Node) -> Vec<Node> {
    if redirect.kind() != "heredoc_redirect" {
        return destinations(redirect).into_iter().skip(1).collect();
    }
    let mut cursor = redirect.walk();
    let mut words: Vec<Node> = redirect
        .children_by_field_name("argument", &mut cursor)
        .collect();
    for child in named_children(redirect) {
        if child.kind() == "file_redirect" {
            words.extend(destinations(child).into_iter().skip(1));
        }
    }
    words
}

/// The simple command a redirection behind `node` belongs to.
fn last_command(mut node: Node) -> Option<Node> {
    loop {
        node = match node.kind() {
            "command" => return Some(node),
            "list" | "pipeline" | "negated_command" => named_children(node).pop()?,
            "redirected_statement" => node.child_by_field_name("body")?,
            _ => return None,
        };
    }
}

fn visit_redirect(node: Node, ctx: &mut Ctx, depth: usize) {
    let mut cursor = node.walk();
    let op = node
        .children(&mut cursor)
        .find(|c| !c.is_named())
        .map(|c| text(c, ctx.src).to_owned())
        .unwrap_or_default();
    let dests = destinations(node);
    let Some(&dest) = dests.first() else {
        return;
    };
    let writes = matches!(op.as_str(), ">" | ">>" | "&>" | "&>>" | ">|")
        || (op == ">&"
            && !text(dest, ctx.src)
                .chars()
                .all(|c| c.is_ascii_digit() || c == '-'));
    if writes {
        let (target, _) = eval_word(dest, ctx);
        // #14108: zsh reads `>!FILE` and `>! FILE` as `>|FILE`; bash writes `!FILE`.
        let clobbered = match target.lit().and_then(|t| t.strip_prefix('!')) {
            Some("") => dests.get(1).map(|next| eval_word(*next, ctx).0),
            Some(rest) => Some(Word::Lit(expand_tilde(rest, ctx.home))),
            None => None,
        };
        let content = redirect_content(node, ctx);
        for target in std::iter::once(target).chain(clobbered) {
            push_redirect(&target, content.as_deref(), ctx);
        }
    }
    // A substitution in the target, or in a word behind it, still runs.
    for dest in dests {
        visit_words(dest, ctx, depth);
    }
}

/// Record one written target, from every directory it may resolve against.
fn push_redirect(target: &Word, content: Option<&str>, ctx: &mut Ctx) {
    for cwd in ctx.cwds() {
        ctx.out.redirects.push(Redirect {
            target: target.clone(),
            cwd,
            content: content.map(str::to_owned),
        });
    }
}

/// The bytes the output redirect `node` writes, when the text fixes them.
///
/// Why (#12419): rule 1 judges a project settings write by what it writes,
/// and a Bash write named no content, so every one was refused.
/// What: the redirected statement's one quoted (expansion-free) heredoc body
/// when its command is a bare `cat`; or the arguments of an `echo` (no `-e`)
/// or `printf` (no `%`) when every one is literal and none holds `\`.
/// Anything else is `None`: not knowable, so the caller refuses.
/// Test: `a_bash_write_of_known_plain_content_to_project_settings_is_allowed_12419`,
/// `a_bash_write_to_project_settings_still_refuses_12419`.
fn redirect_content(node: Node, ctx: &Ctx) -> Option<String> {
    let mut stmt = node.parent()?;
    if stmt.kind() == "heredoc_redirect" {
        stmt = stmt.parent()?;
    }
    if stmt.kind() != "redirected_statement" {
        return None;
    }
    let cmd = stmt.child_by_field_name("body")?;
    if cmd.kind() != "command" {
        return None;
    }
    // #14108: words behind a redirection are written too.
    if named_children(stmt)
        .into_iter()
        .any(|c| !words_behind(c).is_empty())
    {
        return None;
    }
    let mut argv = Vec::new();
    for child in named_children(cmd) {
        match eval_word(child, ctx) {
            (Word::Lit(word), false) if !word.contains('\\') => argv.push(word),
            _ => return None,
        }
    }
    let heredocs: Vec<Node> = named_children(stmt)
        .into_iter()
        .filter(|c| c.kind() == "heredoc_redirect")
        .collect();
    match (heredocs.as_slice(), argv.as_slice()) {
        ([], [name, args @ ..]) if name == "echo" && args.iter().all(|a| a != "-e") => {
            let args = args.iter().skip_while(|a| *a == "-n");
            Some(args.cloned().collect::<Vec<_>>().join(" "))
        }
        ([], [name, args @ ..]) if name == "printf" && args.iter().all(|a| !a.contains('%')) => {
            Some(args.concat())
        }
        ([doc], [name]) if name == "cat" => {
            let mut body = None;
            for part in named_children(*doc) {
                match part.kind() {
                    "heredoc_body" => body = Some(part),
                    "heredoc_start" | "heredoc_end" | "file_redirect" => {}
                    _ => return None,
                }
            }
            let body = body?;
            let plain = named_children(body)
                .iter()
                .all(|c| c.kind() == "heredoc_content");
            plain.then(|| text(body, ctx.src).to_owned())
        }
        _ => None,
    }
}

/// Visit the commands nested in a word (`$(..)`, `<(..)`).
fn visit_words(node: Node, ctx: &mut Ctx, depth: usize) {
    if depth > MAX_DEPTH {
        ctx.has_error = true;
        ctx.out.dropped = true;
        return;
    }
    if matches!(node.kind(), "command_substitution" | "process_substitution") {
        for child in named_children(node) {
            visit(child, ctx, depth + 1);
        }
        return;
    }
    for child in named_children(node) {
        visit_words(child, ctx, depth + 1);
    }
}

fn visit_command(node: Node, ctx: &mut Ctx, depth: usize) {
    let mut argv = Vec::new();
    let mut unparsed = false;
    let mut stdin = Vec::new();
    let mut clobbers = false;
    for child in named_children(node) {
        match child.kind() {
            "variable_assignment" => visit_words(child, ctx, depth),
            "file_redirect" => {
                clobbers |= destinations(child)
                    .first()
                    .is_some_and(|dest| text(*dest, ctx.src) == "!");
                visit_redirect(child, ctx, depth);
            }
            "herestring_redirect" => {
                for word in named_children(child) {
                    if let (Word::Lit(text), _) = eval_word(word, ctx) {
                        stdin.push(text);
                    }
                }
                visit_words(child, ctx, depth);
            }
            // #14108: `coproc (..)` and `2>x (..)` parse as a command holding a subshell.
            "subshell" => visit(child, ctx, depth + 1),
            _ => {
                let (word, subst) = eval_word(child, ctx);
                unparsed |= subst;
                argv.push(word);
                visit_words(child, ctx, depth);
            }
        }
    }
    // #14108: the innermost statement's redirections come first in the text.
    let (own, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut ctx.trailing)
        .into_iter()
        .partition(|t| t.command == node.id());
    ctx.trailing = rest;
    for behind in own.into_iter().rev() {
        unparsed |= behind.subst;
        argv.extend(behind.words);
        stdin.extend(behind.stdin);
    }
    // #14108: in zsh's `>! FILE PROGRAM` the first word is the target.
    if clobbers && let Some((target, behind)) = argv.split_first() {
        push_redirect(target, None, ctx);
        let before = ctx.cwds();
        push_command(behind.to_vec(), unparsed, &stdin, ctx);
        for old in before {
            ctx.keep_cwd(old);
        }
    }
    push_command(argv, unparsed, &stdin, ctx);
}

/// Record the command `argv` runs, and what a script argument of it runs.
///
/// #14108: a first word that is not known adds the commands behind it.
fn push_command(argv: Vec<Word>, unparsed: bool, stdin: &[String], ctx: &mut Ctx) {
    let argv = strip_wrappers(argv);
    let inner = inner_commands(&argv);
    push_program(argv, unparsed, stdin, ctx);
    for argv in inner {
        push_program(argv, unparsed, stdin, ctx);
    }
}

/// Record one command whose first word is its program.
fn push_program(mut argv: Vec<Word>, mut unparsed: bool, stdin: &[String], ctx: &mut Ctx) {
    let Some(first) = argv.first() else {
        return;
    };
    let base = first.lit().map(|word| basename(word).to_owned());
    if let Some(base) = &base {
        unparsed |= base == "eval";
        argv[0] = Word::Lit(base.clone());
        follow_cd(&argv, ctx);
    }
    let cwds = ctx.cwds();
    if base.is_some() {
        parse_scripts(&argv, stdin, ctx);
    }
    for cwd in cwds {
        ctx.out.cmds.push(Cmd {
            argv: argv.clone(),
            cwd,
            unparsed: unparsed || base.is_none(),
        });
    }
}

/// `cd <literal>` moves the directories of every later command in the input.
fn follow_cd(argv: &[Word], ctx: &mut Ctx) {
    if argv.len() == 2
        && argv[0].lit() == Some("cd")
        && let Some(dir) = argv[1].lit()
    {
        ctx.cwd = resolve(&ctx.cwd, dir);
        for old in &mut ctx.old_cwds {
            *old = resolve(old, dir);
        }
    }
}

/// Parse the script text the command `argv` runs ([`scripts`]) too.
///
/// What: past [`MAX_SHELL_NESTING`] or [`MAX_SCRIPT_BYTES`] the facts are
/// `dropped`, so rule 1 refuses the call. A `cd` in the text of `eval` moves
/// the commands behind it, and the directory before it stays in view: the `cd`
/// may fail, be skipped or run in a subshell.
/// Test: `a_script_past_the_shell_bound_is_dropped`,
/// `script_text_past_the_byte_bound_is_dropped_14108`,
/// `a_cd_in_eval_text_keeps_the_old_directory_in_view_14108`.
fn parse_scripts(argv: &[Word], stdin: &[String], ctx: &mut Ctx) {
    for script in scripts(argv, stdin) {
        let left = ctx.script_bytes.get().checked_sub(script.len());
        let (Some(left), true) = (left, ctx.nesting < MAX_SHELL_NESTING) else {
            // #10690: an unwalked script may write an anchor.
            ctx.out.dropped = true;
            return;
        };
        ctx.script_bytes.set(left);
        let inner = parse_from(
            &script,
            (ctx.cwd.as_path(), ctx.old_cwds.as_slice()),
            ctx.home,
            ctx.nesting + 1,
            ctx.script_bytes,
        );
        ctx.out.dropped |= inner.dropped;
        ctx.has_error |= inner.broken;
        ctx.out.cmds.extend(inner.cmds);
        ctx.out.redirects.extend(inner.redirects);
        if argv[0].lit() == Some("eval") {
            let before = std::mem::replace(&mut ctx.cwd, inner.cwd);
            for old in std::iter::once(before).chain(inner.old_cwds) {
                ctx.keep_cwd(old);
            }
        }
    }
}

/// [`words::eval_word`] on a node of the text `ctx` walks.
fn eval_word(node: Node, ctx: &Ctx) -> (Word, bool) {
    words::eval_word(node, ctx.src, ctx.home)
}

#[cfg(test)]
#[path = "facts_tests.rs"]
mod tests;
