//! The tree-sitter-bash adapter the script walk reads (#10567, phase 1).
//!
//! Why: the walk cut command text with a hand-written lexer, and where that
//! lexer differed from bash it judged words that run nothing: a `case` arm's
//! `a | b)` patterns read as two scripts (P1, P3), and a comment apostrophe
//! unbalanced the quoting of everything after it. A real grammar knows which
//! bytes are commands, patterns, comments and here-document data.
//! What: [`script_units`] parses a text and returns one [`Unit`] per simple
//! command — argv spelled as the walk's candidate reader expects, its depth
//! inside command and process substitutions, and the text it came from. A
//! `bash -c '<literal>'`, an `eval` of literal words and a here-document fed
//! to anything but a known data reader are parsed as nested scripts.
//! Fail closed: no tree, an ERROR or MISSING node, a tree deeper than
//! [`MAX_TREE_DEPTH`] or nested scripts past [`MAX_NESTED_SCRIPTS`] answer a
//! [`ParseFailure`], which the walk refuses.
//! Test: `pm_guard_secret_fp_10567_tests.rs`.
//!
//! `pm_guard_min/facts.rs` (#11431) parses with the same grammar, but its
//! words collapse every expansion to `Dynamic` and its argv drops wrappers and
//! input redirects; the walk's candidate reader needs the words as written.

use tree_sitter::{Node, Parser};

use super::operands::{Family, family_of};
use crate::commands::pm_guard_secret_read::command_basename;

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
pub(super) fn script_units(src: &str) -> Result<Vec<Unit>, ParseFailure> {
    let mut out = Vec::new();
    let read = parse_into(src, 0, 0, &mut out);
    #[cfg(test)]
    if read.is_err() && FAIL_OPEN.with(std::cell::Cell::get) {
        return Ok(out);
    }
    read.map(|()| out)
}

/// Parse `src` (nested `nesting` scripts deep, inside `depth` substitutions)
/// and push its units.
fn parse_into(
    src: &str,
    depth: usize,
    nesting: usize,
    out: &mut Vec<Unit>,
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
    let tree = parser.parse(src, None).ok_or(ParseFailure::NoTree)?;
    let root = tree.root_node();
    // #10567: an ERROR or MISSING node anywhere means bash may read it otherwise.
    if root.has_error() {
        return Err(ParseFailure::Syntax);
    }
    let mut ctx = Ctx {
        src,
        context: blanked(src, root).into(),
        nesting,
        functions: Vec::new(),
        aliased: false,
        bound: 0,
        out,
    };
    names(root, &mut ctx, 0)?;
    visit(root, &mut ctx, depth, 0)
}

struct Ctx<'a, 'o> {
    src: &'a str,
    context: std::rc::Rc<str>,
    nesting: usize,
    /// Functions the text defines: a here-document fed to one may run.
    functions: Vec<String>,
    /// Whether the text runs `alias`: any reader may be redefined.
    aliased: bool,
    /// Where the innermost substitution's body starts: a [`Unit::prefix`] stops there.
    bound: usize,
    out: &'o mut Vec<Unit>,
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
    if node.kind() == "comment"
        && ctx
            .src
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
    let mut words: Vec<(String, Option<String>)> = Vec::new();
    for child in named(command) {
        push_word(child, ctx.src, &mut words);
    }
    // The statement's trailing redirects belong to the command it wraps.
    let statement = redirect_owner(command);
    if let Some(statement) = statement {
        for redirect in named(statement).into_iter().filter(|n| *n != command) {
            push_word(redirect, ctx.src, &mut words);
        }
    }
    let own = statement.filter(|s| s.child_by_field_name("body") == Some(command));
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
    ctx.out.push(Unit {
        argv,
        depth,
        text: unit_text,
        prefix,
        context: ctx.context.clone(),
    });
    if let Some(script) = inline_scripts(&words) {
        parse_into(&script, depth, ctx.nesting + 1, ctx.out)?;
    }
    Ok(())
}

/// The literal script a command hands a shell: the string after the first
/// shell's `-c`, else the operands of the first `eval` when every one is
/// literal. Only the first carrier counts, so a chain is read once per layer.
fn inline_scripts(words: &[(String, Option<String>)]) -> Option<String> {
    for (at, (word, _)) in words.iter().enumerate() {
        let program = command_basename(word);
        if program == "eval" {
            let rest: Option<Vec<&str>> =
                words[at + 1..].iter().map(|(_, l)| l.as_deref()).collect();
            return rest.filter(|r| !r.is_empty()).map(|r| r.join(" "));
        }
        if family_of(&program) == Some(Family::Shell) && !matches!(program.as_str(), "source" | ".")
        {
            let dash_c = words[at + 1..].iter().position(|(w, _)| {
                w.strip_prefix('-')
                    .is_some_and(|c| !c.starts_with('-') && c.contains('c'))
            });
            if let Some(c) = dash_c {
                return words.get(at + 2 + c).and_then(|(_, l)| l.clone());
            }
        }
    }
    None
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
            parse_into(&script, depth, ctx.nesting + 1, ctx.out)?;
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

/// The redirected statement whose redirects bind to `command`, if any.
/// Test: `a_heredoc_fed_to_a_runner_is_walked_10567`.
fn redirect_owner(command: Node) -> Option<Node> {
    let mut node = command;
    while let Some(parent) = node.parent() {
        match parent.kind() {
            "list" | "pipeline" if named(parent).last() == Some(&node) => node = parent,
            "redirected_statement" if parent.child_by_field_name("body") == Some(node) => {
                return Some(parent);
            }
            _ => return None,
        }
    }
    None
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

/// Push the argv words of one child of a command or statement: a word as
/// `(spelling, literal value)`, a redirect as its operator then its target.
fn push_word(node: Node, src: &str, out: &mut Vec<(String, Option<String>)>) {
    match node.kind() {
        "file_redirect" | "herestring_redirect" => {
            let target = node.child_by_field_name("destination").or_else(|| {
                named(node)
                    .into_iter()
                    .rfind(|c| c.kind() != "file_descriptor")
            });
            let op_end = target.map_or(node.end_byte(), |t| t.start_byte());
            let op = src.get(node.start_byte()..op_end).unwrap_or("").trim();
            out.push((op.to_string(), None));
            if let Some(target) = target {
                out.push(render(target, src));
                // #10567: `cmd < in a b` — words after the target are arguments.
                for extra in named(node)
                    .into_iter()
                    .filter(|c| c.start_byte() > target.start_byte())
                {
                    out.push(render(extra, src));
                }
            }
        }
        "heredoc_redirect" => {
            // The candidate reader skips `<<` and the delimiter word after it.
            out.push(("<<".to_string(), None));
            let start = named(node)
                .into_iter()
                .find(|c| c.kind() == "heredoc_start");
            out.push((start.map_or("", |s| text(s, src)).to_string(), None));
            for child in named(node) {
                if !matches!(
                    child.kind(),
                    "heredoc_start" | "heredoc_body" | "heredoc_end" | "pipeline"
                ) && node.child_by_field_name("right") != Some(child)
                {
                    push_word(child, src, out);
                }
            }
        }
        _ => out.push(render(node, src)),
    }
}

/// One word's spelling for the candidate reader, and its value when literal.
///
/// What: quotes removed and backslashes resolved; a parameter expansion,
/// ANSI-C string or brace expression kept as written (it carries `$` or `{`,
/// so the reader sees a computed word); a substitution as `$(…)`, `` `…` ``,
/// `<(…)` or `>(…)`.
fn render(node: Node, src: &str) -> (String, Option<String>) {
    let raw = text(node, src);
    match node.kind() {
        "word" | "number" => {
            let plain = unescape(raw);
            (plain.clone(), Some(plain))
        }
        "raw_string" => {
            let inner = raw
                .trim_start_matches('\'')
                .trim_end_matches('\'')
                .to_string();
            (inner.clone(), Some(inner))
        }
        "command_name" => named(node)
            .first()
            .map_or((raw.to_string(), None), |c| render(*c, src)),
        "string" => parts(node, src, true),
        "concatenation" => parts(node, src, false),
        "command_substitution" if raw.starts_with('`') => ("`…`".to_string(), None),
        "command_substitution" => ("$(…)".to_string(), None),
        "process_substitution" => (format!("{}…)", raw.get(..2).unwrap_or("<(")), None),
        "variable_assignment" => {
            let value = node.child_by_field_name("value");
            let head_end = value.map_or(node.end_byte(), |v| v.start_byte());
            let head = src.get(node.start_byte()..head_end).unwrap_or("");
            let (value, literal) =
                value.map_or((String::new(), Some(String::new())), |v| render(v, src));
            (
                format!("{head}{value}"),
                literal.map(|l| format!("{head}{l}")),
            )
        }
        _ => (raw.to_string(), None),
    }
}

/// A `"…"` string or a concatenation, part by part.
fn parts(node: Node, src: &str, quoted: bool) -> (String, Option<String>) {
    let mut spelled = String::new();
    let mut literal = Some(String::new());
    let mut at = node.start_byte() + usize::from(quoted);
    let end = node.end_byte().saturating_sub(usize::from(quoted)).max(at);
    for child in named(node) {
        if quoted && child.start_byte() > at {
            let gap = src.get(at..child.start_byte()).unwrap_or("");
            spelled.push_str(gap);
            if let Some(l) = literal.as_mut() {
                l.push_str(gap);
            }
        }
        at = child.end_byte();
        let (s, l) = if quoted && child.kind() == "string_content" {
            let content = text(child, src).to_string();
            (content.clone(), Some(content))
        } else {
            render(child, src)
        };
        spelled.push_str(&s);
        literal = literal.zip(l).map(|(mut a, b)| {
            a.push_str(&b);
            a
        });
    }
    if quoted && end > at {
        let tail = src.get(at..end).unwrap_or("");
        spelled.push_str(tail);
        if let Some(l) = literal.as_mut() {
            l.push_str(tail);
        }
    }
    (spelled, literal)
}

/// `raw` with each backslash escape resolved, as the shell removes quotes.
fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
        } else if let Some(n) = chars.next().filter(|n| *n != '\n') {
            out.push(n);
        }
    }
    out
}
