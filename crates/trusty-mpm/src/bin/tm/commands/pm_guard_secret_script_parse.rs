//! The tree-sitter-bash adapter the script walk reads (#10567, phase 1).
//!
//! Why: the walk cut command text with a hand-written lexer, and where that
//! lexer differed from bash it judged words that run nothing: a `case` arm's
//! `a | b)` patterns read as two scripts (P1, P3), and a comment apostrophe
//! unbalanced the quoting of everything after it. A real grammar knows which
//! bytes are commands, patterns, comments and here-document data.
//! What: [`script_units_naming`] parses a text and returns one [`Unit`] per simple
//! command — argv spelled as the walk's candidate reader expects, its depth
//! inside command and process substitutions, and the text it came from. The
//! string a carrier runs — a shell's `-c`, `env -S`, `flock -c`, `xargs`'
//! argv, `eval`'s operands, the carriers `shell_lex.rs::carried_string` reads
//! — and a here-document fed to anything but a known data reader are parsed
//! as nested scripts; a computed string is parsed as spelled.
//! Fail closed: no tree, an ERROR or MISSING node, a tree deeper than
//! [`MAX_TREE_DEPTH`], nested scripts past [`MAX_NESTED_SCRIPTS`] or a
//! computed string whose command word is an expansion answer a
//! [`ParseFailure`], which the walk refuses.
//! Test: `pm_guard_secret_fp_10567_tests.rs`.
//!
//! `pm_guard_min/facts.rs` (#11431) parses with the same grammar, but its
//! words collapse every expansion to `Dynamic` and its argv drops wrappers and
//! input redirects; the walk's candidate reader needs the words as written.

use tree_sitter::{Node, Parser};

use super::operands::{Family, family_of};
use crate::commands::pm_guard_bash::{carried_string, dash_c_argument, plain_reading};
use crate::commands::pm_guard_secret_read::command_basename;
use crate::commands::program_word::{Unresolved, resolve_program_word};

#[path = "pm_guard_secret_script_parse_words.rs"]
mod words;
use words::{push_word, render};

/// Deepest syntax-tree recursion; deeper input refuses, never a stack overflow.
pub(super) const MAX_TREE_DEPTH: usize = 256;
/// Nested scripts (`bash -c`, `eval`, a shell-run here-document) parsed.
pub(super) const MAX_NESTED_SCRIPTS: usize = 8;

/// Why a text could not be read as bash; every kind refuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParseFailure {
    /// The grammar did not load or `Parser::parse` returned no tree.
    NoTree,
    /// The tree holds an ERROR or MISSING node.
    Syntax,
    /// The tree is deeper than [`MAX_TREE_DEPTH`].
    TooDeep,
    /// Scripts nested past [`MAX_NESTED_SCRIPTS`].
    NestedTooDeep,
    /// #10567: a computed carrier string whose command word is an expansion
    /// (`bash -c "$CMD"`, `eval "$X"`): what it runs is not in the text.
    ComputedCommand,
}

/// One simple command the walk judges.
#[derive(Debug)]
pub(super) struct Unit {
    /// Its words: quote-removed, an expansion kept as written, a substitution
    /// as a computed placeholder, each redirect as operator then target.
    pub(super) argv: Vec<String>,
    /// Command and process substitutions around it.
    pub(super) depth: usize,
    /// Its statement, sliced from [`Unit::context`].
    pub(super) text: String,
    /// The words before it on its line (`f() {`, `then`), as the lexer walk
    /// read them in front of its argv; empty at a line or substitution start.
    pub(super) prefix: String,
    /// The text it was parsed from, comments and here-document bodies blanked.
    pub(super) context: std::rc::Rc<str>,
}

/// Programs that read a here-document as data, never as shell source.
const DATA_READERS: &str = "cat tee echo printf true git gh tm grep egrep fgrep rg sed awk jq yq \
    wc sort uniq head tail tr cut diff comm column base64 xxd od less more pbcopy read mapfile \
    readarray psql sqlite3";
/// #9344: git subcommands that read a body as data, as `heredoc_line.rs` lists them.
const GIT_DATA_SUBCOMMANDS: &str = "commit tag notes apply am hash-object update-ref \
    update-index cat-file mktree mktag check-ignore check-attr check-mailmap interpret-trailers \
    stripspace fast-import patch-id mailinfo";
/// #9344: git global options that take the next word.
const GIT_VALUE_OPTIONS: &str = "-C --git-dir --work-tree --namespace --super-prefix --attr-source";
/// #9344: gh core commands that read a body as data (no alias or extension).
const GH_DATA_SUBCOMMANDS: &str =
    "api gist issue label pr project release repo run search secret variable workflow";

#[cfg(test)]
thread_local! {
    /// Test hook: make the next parse return no tree (`Parser::parse` None).
    pub(super) static FORCE_NO_TREE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Mutation hook (#10567 condition 4): read a failed parse as no commands.
    pub(super) static FAIL_OPEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Every simple command `src` runs, or why it cannot be read.
///
/// Why: see the module doc. What: parses `src`, then each nested script.
/// Test: `every_parse_failure_kind_refuses_10567`.
#[cfg(test)]
pub(super) fn script_units(src: &str) -> Result<Vec<Unit>, ParseFailure> {
    script_units_naming(src).map_err(|(why, _)| why)
}

/// `script_units`, and on a failure the computed command word a
/// [`ParseFailure::ComputedCommand`] refused, as written (`$S/gate-log`).
///
/// Why: #10567 — that refusal names the word and its rewrite; the walk needs
/// the word to say which. What: the same parse; the word rides beside the kind.
/// Test: `a_computed_command_word_refusal_names_the_rewrite_10567`.
pub(super) fn script_units_naming(src: &str) -> Result<Vec<Unit>, (ParseFailure, Option<String>)> {
    let mut out = Out::default();
    // Reads only `src`, and frees the parser's memory, inside the stretch.
    let read =
        crate::commands::pm_guard_text_clock::reading(|| parse_into(src, 0, 0, false, &mut out));
    #[cfg(test)]
    if read.is_err() && FAIL_OPEN.with(std::cell::Cell::get) {
        return Ok(out.units);
    }
    read.map(|()| out.units).map_err(|why| (why, out.computed))
}

/// What a parse pushes: its units, and the command word a computed string
/// was refused for (#10567).
#[derive(Default)]
struct Out {
    units: Vec<Unit>,
    computed: Option<String>,
}

/// Parse `src` (nested `nesting` scripts deep, inside `depth` substitutions,
/// `computed` when spelled from a computed carrier string) and push its units.
fn parse_into(
    src: &str,
    depth: usize,
    nesting: usize,
    computed: bool,
    out: &mut Out,
) -> Result<(), ParseFailure> {
    if nesting > MAX_NESTED_SCRIPTS {
        return Err(ParseFailure::NestedTooDeep);
    }
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_bash::LANGUAGE.into())
        .map_err(|_| ParseFailure::NoTree)?;
    #[cfg(test)]
    if FORCE_NO_TREE.with(std::cell::Cell::get) {
        return Err(ParseFailure::NoTree);
    }
    let tree = bounded_tree(&mut parser, src).ok_or(ParseFailure::NoTree)?;
    let root = tree.root_node();
    // #10567: an ERROR or MISSING node anywhere means bash may read it otherwise.
    if root.has_error() {
        return Err(ParseFailure::Syntax);
    }
    let mut ctx = Ctx {
        src,
        context: blanked(src, root).into(),
        nesting,
        computed,
        functions: Vec::new(),
        aliased: false,
        bound: 0,
        out,
    };
    names(root, &mut ctx, 0)?;
    visit(root, &mut ctx, depth, 0)
}

/// The tree of `src`, or `None` without one.
///
/// What: the parser reports every hundred steps, and each report is charged to
/// the call's work budget, at [`PARSE_REPORT`] or the processor time since the
/// report before it, whichever is more. A step of the parser's error recovery
/// reads every token since the error, and no report says how many. The parser's
/// frames may not be unwound, so a spent budget stops the parse and unwinds
/// from here.
/// Test: `each_rule_whose_work_can_outgrow_its_command_is_charged`.
fn bounded_tree(parser: &mut Parser, src: &str) -> Option<tree_sitter::Tree> {
    let mut last = thread_cpu_nanos();
    let mut report = |_: &tree_sitter::ParseState| {
        let now = thread_cpu_nanos();
        let units = now.saturating_sub(last) / NANOS_PER_UNIT;
        last = now;
        let units = usize::try_from(units).unwrap_or(usize::MAX);
        if crate::commands::pm_guard_work_budget::try_spend(units.max(PARSE_REPORT)) {
            std::ops::ControlFlow::Continue(())
        } else {
            std::ops::ControlFlow::Break(())
        }
    };
    let options = tree_sitter::ParseOptions::new().progress_callback(&mut report);
    let bytes = src.as_bytes();
    let tree = parser.parse_with_options(
        &mut |at, _| &bytes[at.min(bytes.len())..],
        None,
        Some(options),
    );
    crate::commands::pm_guard_work_budget::spend(src.len());
    tree
}

/// The fewest units one progress report of the parser costs.
const PARSE_REPORT: usize = 1_024;

/// The processor time one unit stands for: a release build reads 100 to 400
/// million units in a second. A debug build's parser is many times slower, and
/// no deadline holds there (`pm_guard_refusal::watchdog_enabled`).
const NANOS_PER_UNIT: u64 = if cfg!(debug_assertions) { 100 } else { 4 };

/// The processor time this thread has used, which the load of the host does
/// not change; 0 when the system does not tell it.
fn thread_cpu_nanos() -> u64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is a valid, writable `timespec` for the whole call.
    let read = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
    if read != 0 {
        return 0;
    }
    let (secs, nanos) = (time.tv_sec as u64, time.tv_nsec as u64);
    secs.saturating_mul(1_000_000_000).saturating_add(nanos)
}

struct Ctx<'a, 'o> {
    src: &'a str,
    context: std::rc::Rc<str>,
    nesting: usize,
    /// The text is a computed carrier string, parsed as spelled.
    computed: bool,
    /// Functions the text defines: a here-document fed to one may run.
    functions: Vec<String>,
    /// Whether the text runs `alias`: any reader may be redefined.
    aliased: bool,
    /// Where the innermost substitution's body starts: a [`Unit::prefix`] stops there.
    bound: usize,
    out: &'o mut Out,
}

fn text<'a>(node: Node, src: &'a str) -> &'a str {
    src.get(node.byte_range()).unwrap_or("")
}

fn named(node: Node) -> Vec<Node> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).collect()
}

/// `src` with every comment and here-document body byte blanked, newlines kept.
fn blanked(src: &str, root: Node) -> String {
    let mut bytes = src.as_bytes().to_vec();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if matches!(node.kind(), "comment" | "heredoc_body") {
            for b in &mut bytes[node.byte_range()] {
                if *b != b'\n' {
                    *b = b' ';
                }
            }
        } else {
            stack.extend(named(node));
        }
    }
    // Only whole UTF-8 sequences were replaced, by ASCII spaces.
    String::from_utf8(bytes).unwrap_or_else(|_| " ".repeat(src.len()))
}

/// Record the functions and `alias` the text defines, before any unit, and
/// refuse a comment that follows a line continuation.
fn names(node: Node, ctx: &mut Ctx, level: usize) -> Result<(), ParseFailure> {
    if level > MAX_TREE_DEPTH {
        return Err(ParseFailure::TooDeep);
    }
    if node.kind() == "function_definition"
        && let Some(name) = node.child_by_field_name("name")
    {
        ctx.functions.push(text(name, ctx.src).to_string());
    }
    // #10567: bash joins `\`-newline before it sees `#`, so `true\` then
    // `#;./x.sh` runs `./x.sh`; tree-sitter reads a comment. Refuse the shape.
    // #10567 P4: read the blanked context, so a `\` that ends a comment —
    // which joins nothing in bash — does not refuse the comment after it.
    if node.kind() == "comment"
        && ctx
            .context
            .get(..node.start_byte())
            .is_some_and(|b| b.ends_with("\\\n"))
    {
        return Err(ParseFailure::Syntax);
    }
    if node.kind() == "command_name" && text(node, ctx.src).trim_start_matches('\\') == "alias" {
        ctx.aliased = true;
    }
    for child in named(node) {
        names(child, ctx, level + 1)?;
    }
    Ok(())
}

/// Visit `node` inside `depth` substitutions; `level` bounds the recursion.
fn visit(node: Node, ctx: &mut Ctx, depth: usize, level: usize) -> Result<(), ParseFailure> {
    if level > MAX_TREE_DEPTH {
        return Err(ParseFailure::TooDeep);
    }
    match node.kind() {
        "command_substitution" | "process_substitution" => {
            let outer = ctx.bound;
            ctx.bound = named(node)
                .first()
                .map_or(node.end_byte(), |c| c.start_byte());
            for child in named(node) {
                visit(child, ctx, depth + 1, level + 1)?;
            }
            ctx.bound = outer;
        }
        "command" => {
            // Substitutions inside the command first, then the command itself.
            for child in named(node) {
                visit(child, ctx, depth, level + 1)?;
            }
            command_unit(node, ctx, depth)?;
        }
        "heredoc_body" => {
            // A data body still expands its substitutions when unquoted.
            for child in named(node) {
                visit(child, ctx, depth, level + 1)?;
            }
        }
        "redirected_statement" => {
            for child in named(node) {
                visit(child, ctx, depth, level + 1)?;
            }
            shell_heredocs(node, ctx, depth)?;
        }
        _ => {
            for child in named(node) {
                visit(child, ctx, depth, level + 1)?;
            }
        }
    }
    Ok(())
}

/// Push the unit for `command`, then parse the scripts it hands a shell.
fn command_unit(command: Node, ctx: &mut Ctx, depth: usize) -> Result<(), ParseFailure> {
    // #10567: a computed string's command word that is an expansion runs a
    // command the text does not name.
    if ctx.computed
        && let Some(name) = command.child_by_field_name("name")
        && expands(name, 0)
    {
        // #10567: keep the word, so the refusal can name the rewrite.
        ctx.out.computed = Some(text(name, ctx.src).to_string());
        return Err(ParseFailure::ComputedCommand);
    }
    let mut words: Vec<(String, Option<String>)> = Vec::new();
    for child in named(command) {
        push_word(child, ctx.src, &mut words);
    }
    // The statement's trailing redirects belong to the command it wraps; a
    // compound body's redirects to every command inside it (#10567).
    let owners = redirect_owners(command);
    for statement in &owners {
        let body = statement.child_by_field_name("body");
        for redirect in named(*statement).into_iter().filter(|n| Some(*n) != body) {
            push_word(redirect, ctx.src, &mut words);
        }
    }
    let own = owners
        .first()
        .copied()
        .filter(|s| s.child_by_field_name("body") == Some(command));
    let span = own.unwrap_or(command).byte_range();
    let unit_text = ctx
        .context
        .get(span.clone())
        .unwrap_or("")
        .trim()
        .to_string();
    // #10567: the words the lexer walk read before this command on its line.
    let head = ctx
        .context
        .get(ctx.bound.min(span.start)..span.start)
        .unwrap_or("");
    let prefix = head
        .rsplit(['\n', ';', '|', '&'])
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    let argv: Vec<String> = words.iter().map(|(w, _)| w.clone()).collect();
    ctx.out.units.push(Unit {
        argv,
        depth,
        text: unit_text,
        prefix,
        context: ctx.context.clone(),
    });
    if let Some((script, computed)) = inline_scripts(&words) {
        // #10567 option A: a computed string is parsed as spelled and judged.
        // Option B (refuse every computed string) is this one line:
        // `if computed { return Err(ParseFailure::ComputedCommand); }`.
        let computed = computed || ctx.computed;
        parse_into(&script, depth, ctx.nesting + 1, computed, ctx.out)?;
    }
    Ok(())
}

/// The script a command hands a shell, and whether a computed word spells it.
///
/// Why: #10567 — reading only literal `-c`/`eval` strings let
/// `bash -c "bash ./steal.sh $1"`, `env -S '…'` and `flock f -c '…'` run
/// unjudged; the lexer walk descended into all of them.
/// What: the carrier is found as `shell_lex.rs::wrapped_command_scoped` finds
/// it: the program word past assignments and wrappers
/// ([`resolve_program_word`]; `xargs` runs its whole argv, a lookup runs
/// nothing), or, when that word cannot be resolved, the first word that
/// carries a string. The string is a shell's `-c` string ([`dash_c_argument`],
/// options in any order), else [`carried_string`] — `env`/`genv -S`,
/// `flock -c`, `xargs`' argv, `eval`'s operands — built from the words as
/// spelled, so an expansion stays as written; `computed` when a word it came
/// from is not literal.
/// Test: `every_carrier_string_is_judged_10567`,
/// `a_computed_carrier_string_is_judged_as_spelled_10567`.
fn inline_scripts(words: &[(String, Option<String>)]) -> Option<(String, bool)> {
    let spelled: Vec<String> = words.iter().map(|(w, _)| w.clone()).collect();
    let carried = |at: usize| carrier_at(words, &spelled, at);
    // A shell or `eval` anywhere in the words, as this adapter read them
    // before (`watch bash -c '…'`); a text-only carrier word such as
    // `rg xargs f.sh` is not read past a resolved program.
    let shell_or_eval = |at: usize| {
        let program = command_basename(&spelled[at]);
        program == "eval" || is_shell(&program)
    };
    let anywhere = || {
        (0..spelled.len())
            .filter(|&at| shell_or_eval(at))
            .find_map(carried)
    };
    match resolve_program_word(&spelled) {
        Ok(word) if word.lookup => None,
        Ok(word) => Some(word.xargs_at.unwrap_or(word.index))
            .filter(|&at| at < spelled.len())
            .and_then(carried)
            .or_else(anywhere),
        Err(Unresolved) => (0..spelled.len()).find_map(carried),
    }
}

/// A shell that runs a `-c` string; `source` and `.` read a file.
fn is_shell(program: &str) -> bool {
    family_of(program) == Some(Family::Shell) && !matches!(program, "source" | ".")
}

/// The string word `at` carries, if it is a carrier, and whether it is computed.
fn carrier_at(
    words: &[(String, Option<String>)],
    spelled: &[String],
    at: usize,
) -> Option<(String, bool)> {
    let word = spelled.get(at)?;
    let program = command_basename(word);
    let rest = &spelled[at + 1..];
    let script = if is_shell(&program) {
        dash_c_argument(rest)
    } else {
        carried_string(word, rest)
    }?;
    let rest = &words[at + 1..];
    let literal = |w: &(String, Option<String>)| w.1.is_some();
    // The word holding the string: itself, or an option it is attached to.
    let source = rest
        .iter()
        .find(|(w, _)| *w == script || (w.starts_with('-') && w.ends_with(&script)));
    let computed = match source {
        Some(w) if !matches!(program.as_str(), "eval" | "xargs") => !literal(w),
        _ => !rest.iter().all(literal),
    };
    // #14108: in the form of the reading in force.
    Some((plain_reading::spelled(&program, script), computed))
}

/// Whether `node` holds a parameter or arithmetic expansion outside a
/// substitution, whose body the walk already judges.
fn expands(node: Node, level: usize) -> bool {
    match node.kind() {
        "simple_expansion" | "expansion" | "arithmetic_expansion" => true,
        "command_substitution" | "process_substitution" => false,
        _ => level < MAX_TREE_DEPTH && named(node).into_iter().any(|c| expands(c, level + 1)),
    }
}

/// Parse each here-document of `statement` whose body a shell may run.
///
/// What: a body is data only when every command on its line — the
/// statement's own, the pipeline it sits in and the commands written after
/// its `<<` — is a literal [`DATA_READERS`] program or a non-shell
/// interpreter, and the text neither defines a function of that name nor runs
/// `alias`. Any other line — a shell, `sudo -s`, `xargs … env`, a function, a
/// compound command, `cat <<E | bash` — may run it, so it is parsed and
/// walked as a script.
/// Test: `a_heredoc_fed_to_a_runner_is_walked_10567`,
/// `the_10687_comment_rows_refuse_10567`.
fn shell_heredocs(statement: Node, ctx: &mut Ctx, depth: usize) -> Result<(), ParseFailure> {
    if !named(statement)
        .iter()
        .any(|n| n.kind() == "heredoc_redirect")
    {
        return Ok(());
    }
    let mut line = vec![statement.child_by_field_name("body").map(last_stage)];
    for redirect in named(statement)
        .into_iter()
        .filter(|n| n.kind() == "heredoc_redirect")
    {
        commands_in(redirect, &mut line, 0);
    }
    if let Some(pipeline) = statement.parent().filter(|p| p.kind() == "pipeline") {
        commands_in(pipeline, &mut line, 0);
    }
    let reads_data = |node: &Option<Node>| {
        node.filter(|b| b.kind() == "command")
            .is_some_and(|b| reader_keeps_trust(b, ctx))
    };
    if line.iter().all(reads_data) {
        return Ok(());
    }
    for redirect in named(statement) {
        if redirect.kind() != "heredoc_redirect" {
            continue;
        }
        if let Some(body) = named(redirect)
            .into_iter()
            .find(|n| n.kind() == "heredoc_body")
        {
            let script = text(body, ctx.src).to_string();
            parse_into(&script, depth, ctx.nesting + 1, ctx.computed, ctx.out)?;
        }
    }
    Ok(())
}

/// Whether `command` reads a here-document as data (#9344, as
/// `heredoc_line.rs` decides it): a [`DATA_READERS`] program or a non-shell
/// interpreter the text does not redefine. git, gh and tm lose that trust
/// behind a prefix assignment; git also behind `-c`, `--config*`,
/// `--exec-path*` or an `alias.` word, or a subcommand outside
/// [`GIT_DATA_SUBCOMMANDS`]; gh on a first argument outside
/// [`GH_DATA_SUBCOMMANDS`].
/// Test: `a_heredoc_fed_to_a_runner_is_walked_10567`.
fn reader_keeps_trust(command: Node, ctx: &Ctx) -> bool {
    let Some(name) = command.child_by_field_name("name") else {
        return false;
    };
    let name = command_basename(text(name, ctx.src));
    let listed = |list: &str, word: &str| list.split_whitespace().any(|w| w == word);
    let reader =
        listed(DATA_READERS, &name) || family_of(&name).is_some_and(|f| f != Family::Shell);
    if !reader || ctx.aliased || ctx.functions.contains(&name) {
        return false;
    }
    let children = named(command);
    let prefixed = children.iter().any(|c| c.kind() == "variable_assignment");
    let args: Vec<String> = children
        .iter()
        .filter(|c| c.kind() != "command_name" && c.kind() != "variable_assignment")
        .map(|c| render(*c, ctx.src).0)
        .collect();
    match name.as_str() {
        "git" => {
            let injects = args.iter().any(|a| {
                ["-c", "--config", "--exec-path"]
                    .iter()
                    .any(|p| a.starts_with(p))
                    || a.to_ascii_lowercase().contains("alias.")
            });
            let mut rest = args.iter();
            let mut sub = None;
            while let Some(a) = rest.next() {
                if listed(GIT_VALUE_OPTIONS, a) {
                    rest.next();
                } else if !a.starts_with('-') {
                    sub = Some(a.as_str());
                    break;
                }
            }
            !prefixed && !injects && sub.is_some_and(|s| listed(GIT_DATA_SUBCOMMANDS, s))
        }
        "gh" => !prefixed && args.first().is_some_and(|a| listed(GH_DATA_SUBCOMMANDS, a)),
        "tm" => !prefixed,
        _ => true,
    }
}

/// The command a statement's trailing redirect binds to: bash attaches it to
/// the last stage of a list or pipeline (`a && b <<E` feeds `b`).
fn last_stage(mut node: Node) -> Node {
    while matches!(node.kind(), "list" | "pipeline") {
        match named(node).last() {
            Some(last) => node = *last,
            None => break,
        }
    }
    node
}

/// Compound bodies whose redirects reach every command inside them.
const COMPOUND_BODIES: &[&str] = &[
    "compound_statement",
    "subshell",
    "do_group",
    "if_statement",
    "elif_clause",
    "else_clause",
    "while_statement",
    "for_statement",
    "c_style_for_statement",
    "case_statement",
    "case_item",
];

/// The redirected statements whose redirects bind to `command`, innermost
/// first.
///
/// What: a list's or pipeline's trailing redirect binds to its last stage
/// (`a && b <<E` feeds `b`). #10567: a redirect on a compound body
/// ([`COMPOUND_BODIES`]: `{ …; }`, `( … )`, a loop, an `if`, a `case`) binds
/// to every command inside it, at any position — `{ bash && a; } < f` and
/// `( bash ) < f` hand `f` to `bash`; `{ bash; } && a < f` does not. The
/// climb stops at a substitution, a function or the root.
/// Test: `a_heredoc_fed_to_a_runner_is_walked_10567`,
/// `a_redirect_on_a_compound_body_binds_inside_it_10567`.
fn redirect_owners(command: Node) -> Vec<Node> {
    // `early`: an earlier stage of a list or pipeline, whose redirect binds
    // to a later stage unless a compound body around both takes it first.
    let (mut owners, mut node, mut early) = (Vec::new(), command, false);
    while let Some(parent) = node.parent() {
        let kind = parent.kind();
        if kind == "redirected_statement" && parent.child_by_field_name("body") == Some(node) {
            if early {
                break;
            }
            owners.push(parent);
        } else if COMPOUND_BODIES.contains(&kind) {
            early = false;
        } else if matches!(kind, "list" | "pipeline") {
            early |= named(parent).last() != Some(&node);
        } else {
            break;
        }
        node = parent;
    }
    owners
}

/// Every statement under `node` that is not inside a here-document body or a
/// substitution: each `command`, and any compound statement as itself.
fn commands_in<'t>(node: Node<'t>, out: &mut Vec<Option<Node<'t>>>, level: usize) {
    for child in named(node) {
        match child.kind() {
            "command" => out.push(Some(child)),
            "heredoc_body"
            | "heredoc_start"
            | "heredoc_end"
            | "command_substitution"
            | "process_substitution"
            | "file_redirect"
            | "herestring_redirect" => {}
            "pipeline" | "redirected_statement" | "heredoc_redirect" | "list"
                if level < MAX_TREE_DEPTH =>
            {
                commands_in(child, out, level + 1);
            }
            _ if child.kind().ends_with("_statement") || child.kind() == "subshell" => {
                out.push(Some(child))
            }
            _ => {}
        }
    }
}
