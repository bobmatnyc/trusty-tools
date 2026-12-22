//! zsh glob-qualifier code in a command's text (#13941).
//!
//! Why: zsh runs the string of an `e` qualifier (`*(e:'D=x':)`) and the
//! function of a `+` qualifier (`*(+f)`) once per match, and a list that opens
//! with a parameter (`*($q)`) can expand to either. That code can assign any
//! name, so a name the command assigns may no longer hold the value the guard
//! read.
//! What: [`runs_qualifier_code`] reads the command's text with no quote scan
//! (Architect ruling, Option 1): quoted and unquoted text count alike, so a
//! regex such as `'(e|es)'` counts too. Reading too much only refuses more.
//! The caller marks every name the command assigns unread.
//! Test: `zsh_glob_qualifier_code_leaves_every_assigned_name_unread_13941`,
//! `qualifier_shapes_in_raw_text_13941`,
//! `text_with_no_qualifier_shape_is_not_code_13941`.

use crate::commands::pm_guard_bash::heredoc::{blank_spans, data_bodies};

/// Whether `command` holds text a zsh glob qualifier may run as code.
///
/// Why: see the module doc.
/// What: the text is `command` with each here-document body that does not
/// expand blanked: zsh neither globs nor expands such a body. The text holds
/// code when it holds `(#q`, or when a qualifier list holds one of the
/// shapes [`shape_at`] names. A list is the text from a `(` to its matching
/// `)` by depth, quotes ignored, or to the end when none matches. What
/// follows the `)` does not matter: a `)` inside the code can end the list
/// early, so a list with a shape always counts. A `(` that starts a word,
/// opens a substitution, or (#13992) opens an array assignment in command
/// position opens no list ([`opens_no_list`]).
/// Work is linear in the text: one stack pass pairs the parentheses, and a
/// prefix count answers each list.
///
/// Known limits, not flagged (See #13941):
/// 1. `*(N$x)`: a `$` later in the list; flagging it refuses real-04 and real-08. Open.
/// 2. `*(ezcmdz)`: a letter as the `e` delimiter.
/// 3. `$~q` or `setopt globsubst`: the qualifier is built at run time.
/// 4. `cd` inside qualifier code or a sourced file.
/// 5. `*($1)`: positional parameters.
///
/// Test: `qualifier_shapes_in_raw_text_13941`,
/// `text_with_no_qualifier_shape_is_not_code_13941`,
/// `a_paren_in_qualifier_code_does_not_end_the_list_13941`.
pub(super) fn runs_qualifier_code(command: &str) -> bool {
    // #13941: an expanding body keeps its `$(…)`, where zsh globs.
    let literal: Vec<(usize, usize)> = data_bodies(command)
        .iter()
        .filter(|body| !body.expands)
        .map(|body| body.span)
        .collect();
    let text = blank_spans(command, &literal);
    if text.contains("(#q") {
        return true;
    }
    let chars: Vec<char> = text.chars().collect();
    // shapes[k] counts the shapes that start before index k.
    let mut shapes = vec![0usize; chars.len() + 1];
    for k in 0..chars.len() {
        shapes[k + 1] = shapes[k] + usize::from(shape_at(&chars, k));
    }
    let mut open = Vec::new();
    let mut lists = Vec::new();
    for (at, &c) in chars.iter().enumerate() {
        match c {
            '(' => open.push(at),
            ')' => {
                if let Some(start) = open.pop() {
                    lists.push((start, at));
                }
            }
            _ => {}
        }
    }
    // An unmatched `(` runs to the end: fail closed.
    lists.extend(open.into_iter().map(|start| (start, chars.len())));
    // #13941: no exemption for the character after `)`. A `)` inside the
    // code (`e:'case a in a)D=x;;esac':`) ends the list early, and zsh still
    // runs the code, so a list holding a shape fails closed.
    lists.into_iter().any(|(start, end)| {
        let list = &chars[start + 1..end.min(chars.len())];
        !opens_no_list(&chars[..start])
            && (opens_with_parameter(list)
                // A shape must end inside the list: its start sits before
                // the list's last character.
                || shapes[end.saturating_sub(1).max(start + 1)] > shapes[start + 1])
    })
}

/// Whether a code shape starts at `chars[k]`: an `e` followed by a delimiter
/// (any character but a letter, a digit, a blank or `)`), or a `+` followed
/// by a name, directly or after one quote or `\` (`+f`, `+'f'`, `\+f` is a
/// `+` too).
fn shape_at(chars: &[char], k: usize) -> bool {
    let next = chars.get(k + 1).copied();
    match chars[k] {
        'e' => next.is_some_and(|c| !c.is_ascii_alphanumeric() && !matches!(c, ' ' | '\t' | ')')),
        '+' => match next {
            Some('\'' | '"' | '\\') => chars.get(k + 2).copied().is_some_and(starts_name),
            next => next.is_some_and(starts_name),
        },
        _ => false,
    }
}

/// Whether `c` may start a name, or a parameter that expands to one.
fn starts_name(c: char) -> bool {
    c.is_ascii_alphabetic() || matches!(c, '_' | '$')
}

/// Whether `list` opens with a parameter: `$name`, `${…}` or `$'…'`.
fn opens_with_parameter(list: &[char]) -> bool {
    list.first() == Some(&'$')
        && list
            .get(1)
            .is_some_and(|&c| c.is_ascii_alphabetic() || matches!(c, '_' | '{' | '\''))
}

/// Whether the `(` after `before` opens no qualifier list: it starts the
/// text, or follows an unescaped blank, newline, `;`, `&` or `|` (a subshell
/// or a word of its own; zsh 5.9 runs no qualifier there), or an unescaped
/// `$`, `<` or `>` (a substitution), or it is the second `(` of `$((`, or it
/// opens an array assignment ([`opens_array_assignment`]).
fn opens_no_list(before: &[char]) -> bool {
    let mut chars = before.iter().rev();
    match chars.next() {
        None => true,
        // #13941: `x\ (e:…:)` is one word, so the escape keeps the list.
        Some(' ' | '\t' | '\n' | ';' | '&' | '|' | '$' | '<' | '>') => chars.next() != Some(&'\\'),
        Some('(') => chars.next() == Some(&'$'),
        Some('=') => opens_array_assignment(&before[..before.len() - 1]),
        _ => false,
    }
}

/// #13992: whether `before` then `=(` starts a zsh array assignment.
///
/// Why: zsh reads `name=(…)` as an array assignment only where a simple
/// command's assignment words sit, before its command word (zshparam(1),
/// "Array Parameters"; zshmisc(1), "Simple Commands"). There the `(` opens
/// no glob-qualifier list; anywhere else (`print a=(…)`) it does.
/// What: `before` ends with a name (a letter or `_`, then letters, digits or
/// `_`), and the token before it, past blanks, is the text's start, a
/// newline, or a whole run of `;`, `&`, `|`, `<` and `>` that is exactly one
/// command separator in [`SEPARATORS`]. The newline or the run must not
/// follow a `\` (a literal or a line continuation). A run holding `<` or `>`
/// is a redirect (`>&|`, `2>&|`, `&>>|`), whose target zsh globs, so it never
/// matches. Any other case keeps the list, so an assignment after another
/// (`x=1 a=(…)`) or after `&|` is still scanned: reading too much only
/// refuses more. The elements' own `(` lists are scanned as before.
/// Test: `an_array_assignment_in_command_position_opens_no_list_13992`,
/// `a_qualifier_in_or_beside_an_array_assignment_still_counts_13992`.
fn opens_array_assignment(before: &[char]) -> bool {
    let name = before
        .iter()
        .rev()
        .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
        .count();
    let start = before.len() - name;
    if name == 0 || before[start].is_ascii_digit() {
        return false;
    }
    let mut prior = before[..start]
        .iter()
        .rev()
        .skip_while(|c| matches!(**c, ' ' | '\t'))
        .peekable();
    // #13992 round 1: read the whole operator token, not one character, so a
    // redirect such as `>&|` is never taken for the separator `|`.
    let mut token = String::new();
    while let Some(&&c) = prior.peek() {
        if !matches!(c, ';' | '&' | '|' | '<' | '>') {
            break;
        }
        token.insert(0, c);
        prior.next();
    }
    match (token.as_str(), prior.next()) {
        ("", None) => true,
        ("", Some('\n')) => prior.next() != Some(&'\\'),
        ("", _) => false,
        (token, escape) => escape != Some(&'\\') && SEPARATORS.contains(&token),
    }
}

/// #13992: the command separators after which the next word is in command
/// position: `;`, `&`, `&&`, `|`, `||` and zsh's `|&`.
const SEPARATORS: [&str; 6] = [";", "&", "&&", "|", "||", "|&"];

#[cfg(test)]
mod tests {
    use super::runs_qualifier_code;

    /// #13941 Option 1: each shape counts in the raw text, quoted or not.
    /// Each spelling runs its code in zsh 5.9, but the regex row, which
    /// stands for the accepted over-refusal of base rows real-12/13/15.
    #[test]
    fn qualifier_shapes_in_raw_text_13941() {
        for text in [
            "print *(e:'x':)",
            "print *(N''e:'x':)",
            "print *(e_x_)",
            "print *(e\nx\n)",
            "print *(+f)",
            "print *(\\+f)",
            "print *(+'f')",
            "print *($q)",
            "print *(${q})",
            "print *($'\\x65':'x':)",
            "print *(#qN)",
            "print 'x<'(e:'y':)",
            "print \\$(e:'y':)",
            "print a=(e:'y':)",
            "print *(e:'y':)''",
            "(print *(e:'x; (true)':))",
            "print *(e:'x; \\(':)",
            "print x\\ (e:'y':)",
            "print x\\\n(e:'y':)",
            "grep -E '\\b(clos(e|es|ed))\\b' f",
            "cat <<EOF\n$(print *(e:'x':))\nEOF",
        ] {
            assert!(runs_qualifier_code(text), "{text:?}");
        }
    }

    /// #13941: a `)` inside qualifier code ends the paired list early, and
    /// the next character is one zsh rejects after a list; zsh 5.9 still
    /// runs the code (`D=pwned`), so each list with a shape counts whatever
    /// follows its `)`.
    #[test]
    fn a_paren_in_qualifier_code_does_not_end_the_list_13941() {
        for text in [
            "D=ok; print *(e:'case a in a)D=x;;esac':); print D=$D",
            "print *(e:'a)b':)",
            "print *(+f)x",
            "print *($q)x",
        ] {
            assert!(runs_qualifier_code(text), "{text:?}");
        }
    }

    /// #13941: substitutions, lists with no code shape, and a body that does
    /// not expand are not qualifier code.
    #[test]
    fn text_with_no_qualifier_shape_is_not_code_13941() {
        for text in [
            "D=$(mktemp -d); cat > $D/a",
            "diff <(sort a) >(tee b)",
            "print *(.N) *(e) $((n+c))",
            "gh pr create --title 'fix: x (#55)'",
            "cat > f <<'EOF'\nprint('hello') (e:x:)\nEOF",
            "f() { :; }",
            "awk '{gsub(/^ +|:$/,\"\");print}' f",
            "python3 -c \"print(len(open('$S/a').read()))\"",
            "perl -e 'my ($log,@f)=@ARGV;'",
            "sqlite3 t.db 'select max(version) from m'",
            "jq '[(.labels|map(.name))]'",
            "(HOME=/private/x); (e:'y':); a|(e:y:)",
        ] {
            assert!(!runs_qualifier_code(text), "{text:?}");
        }
    }

    /// #13992: `name=(…)` at offset 0 of the text is a zsh array assignment,
    /// so its `(` opens no list when it holds no `(`. zsh 5.9 runs no code
    /// for any of these.
    #[test]
    fn an_array_assignment_at_the_text_start_opens_no_list_13992() {
        for text in [
            "path=(/private/var/folders/xx/T/e $path); F=$(mktemp)",
            "path=(/tmp/e $path); F=$(mktemp)",
            "a=(e:'y':)",
            "_a1=(e:'y':)",
        ] {
            assert!(!runs_qualifier_code(text), "{text:?}");
        }
    }

    /// #13992: every `name=(` not at offset 0, and any `(` inside an
    /// offset-0 array, is scanned as on main. Each row but the last two runs
    /// its code in zsh 5.9; those two (`(` at word start in an array) do
    /// not, and are refused as on main because the array holds a `(`.
    #[test]
    fn a_qualifier_in_or_beside_an_array_assignment_still_counts_13992() {
        for text in [
            "a=( *(e:'y':) )",
            "a=(*(e:'a)b':))",
            "a=(x f*(+g))",
            "a=((e:'y':))",
            "b=(x;a=(e:'y':))",
            "b=(x\na=(e:'y':))",
            "print ${x:-;a=(e:'y':)}",
            "print ${x:-x\na=(e:'y':)}",
            "x;a=(e:'y':)",
            "print x; a=(e:'y':)",
            "print x|a=(e:'y':)",
            "print x && a=(e:'y':)",
            "print x\na=(e:'y':)",
            " a=(e:'y':)",
            "print a=(e:'y':)",
            "print x\\;a=(e:'y':)",
            "print x >&a=(e:'y':)",
            "print x >|a=(e:'y':)",
            "print x &>>|a=(e:'y':)",
            "print x >&|a=(e:'y':)",
            "print x >>&|a=(e:'y':)",
            "print x 2>&| a=(e:'y':)",
            "print x \\\na=(e:'y':)",
            "print $a=(e:'y':)",
            "1a=(e:'y':)",
            "a-b=(e:'y':)",
            "b=( (e:'y':) )",
            "b=(x (e:'y':))",
        ] {
            assert!(runs_qualifier_code(text), "{text:?}");
        }
    }
}
