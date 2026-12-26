//! Text that makes zsh read a value as a pattern (#13941).
//!
//! Why: a value zsh reads as a pattern can hold a glob qualifier, and its code
//! can assign any name, though the command's text shows no qualifier list.
//! What: [`reads_values_as_patterns`] looks for the per-expansion flag and for
//! the option, in the raw text with quotes ignored, as `assigned_qualifier.rs`
//! does. Reading too much only refuses more.
//! Test: this module's tests, `a_run_time_pattern_leaves_every_assigned_name_unread`.

/// The most characters read for the flag list of one `${(…)…}`.
const FLAGS: usize = 64;

/// The option, without case and underscores.
const OPTION: &str = "globsubst";

/// Whether `text` holds an expansion flag or an option that makes zsh read a
/// value as a pattern.
pub(super) fn reads_values_as_patterns(text: &str) -> bool {
    text.split('$').skip(1).any(flagged) || switched_on(text)
}

/// Whether the expansion whose text after the `$` is `after` holds the flag.
///
/// What: a `~` among the flags `=`, `~`, `^`, `#` and `+` that stand before a
/// name, a nested expansion or a parameter; in braces also after a `(…)` list.
/// A delimiter in the list may be a `)`, so every `)` may end it.
fn flagged(after: &str) -> bool {
    let flags = |text: &str| {
        let rest = text.trim_start_matches(['=', '~', '^', '#', '+']);
        let marked = text[..text.len() - rest.len()].contains('~');
        marked.then(|| rest.chars().next())
    };
    let names = |c: char| c.is_alphanumeric() || matches!(c, '_' | '@' | '*');
    let Some(inner) = after.strip_prefix('{') else {
        return flags(after).flatten().is_some_and(names);
    };
    // The text ends where a nested `$` starts.
    let holds = |text: &str| {
        flags(text)
            .is_some_and(|c| c.is_none_or(|c| names(c) || matches!(c, '{' | '"' | '\'' | '\\')))
    };
    if !inner.starts_with('(') {
        return holds(inner);
    }
    inner
        .char_indices()
        .take(FLAGS)
        .any(|(at, c)| c == ')' && holds(&inner[at + 1..]))
}

/// What the words of one command do with options.
#[derive(Clone, Copy, PartialEq)]
enum Head {
    /// Nothing known: only `-o` and `--` name an option.
    Other,
    /// `setopt`, or an assignment to the `options` array.
    On,
    /// `unsetopt`.
    Off,
    /// `set` or `zsh`: `-o` may name any option.
    Set,
    /// `emulate`, before its mode.
    Mode,
}

/// Whether `text` switches the option on, or may.
fn switched_on(text: &str) -> bool {
    let bare = text.replace("\\\n", "").replace(['\'', '"', '\\'], "");
    bare.split([';', '&', '|', '\n']).any(command_switches)
}

/// [`switched_on`] for one command.
fn command_switches(command: &str) -> bool {
    let mut head = Head::Other;
    // The word before is `-o` or `+o`.
    let mut named: Option<bool> = None;
    let words = command.split(|c: char| c.is_whitespace() || "(){}`".contains(c));
    for word in words.filter(|word| !word.is_empty()) {
        let option = word.to_ascii_lowercase().replace('_', "");
        let dynamic = word.contains('$');
        let after = named.take();
        let next = match word {
            "setopt" => Some(Head::On),
            "unsetopt" => Some(Head::Off),
            "set" | "zsh" => Some(Head::Set),
            "emulate" | "--emulate" => Some(Head::Mode),
            _ if word.starts_with("options=") || word.starts_with("options+=") => Some(Head::On),
            _ if word.ends_with("/zsh") => Some(Head::Set),
            _ => None,
        };
        if let Some(next) = next {
            head = next;
            continue;
        }
        if head == Head::Mode && !word.starts_with('-') {
            // zsh reads the first letter of the mode, after an `r`.
            let mode = option.strip_prefix('r').unwrap_or(&option);
            if dynamic || mode.starts_with(['b', 'c', 'k', 's']) {
                return true;
            }
            head = Head::Set;
            continue;
        }
        // The option's name, and whether the word switches it on or off.
        let on = match (after, head) {
            (Some(on), _) => Some(on),
            (None, Head::On) => Some(true),
            (None, Head::Off) => Some(false),
            _ if option.starts_with("--") || option.starts_with("options[") => Some(true),
            _ => None,
        };
        let element = option.starts_with("options[");
        if let Some(on) = on {
            let name = option
                .trim_start_matches("options[")
                .trim_start_matches('-')
                .replace('-', "");
            // An element may be set to either state, so either name counts.
            let hit = (name.starts_with(OPTION) && (on || element))
                || (name.starts_with("noglobsubst") && (!on || element));
            // `-m` takes a pattern of option names.
            let pattern = matches!(head, Head::On | Head::Off) && word.starts_with("-m");
            let hidden = dynamic && (head != Head::Other || element) && !option.starts_with("--");
            if hit || pattern || hidden {
                return true;
            }
        }
        named = match word.chars().next() {
            Some(sign @ ('-' | '+')) if word.ends_with('o') && !word.starts_with("--") => {
                Some(sign == '-')
            }
            _ => None,
        };
    }
    false
}

#[cfg(test)]
mod tests {
    use super::reads_values_as_patterns;

    fn each(texts: &[&str], expected: bool) {
        for text in texts {
            assert_eq!(reads_values_as_patterns(text), expected, "{text:?}");
        }
    }

    #[test]
    fn a_value_read_as_a_pattern_counts_as_qualifier_code() {
        each(
            &[
                "print $~q",
                "print ${~q}",
                "print $=~q",
                "print $~=q",
                "print $^~q",
                "print ${=~q}",
                "print ${(j::)~q}",
                "print ${(j:):)~q}",
                "print ${~${q}}",
                "print \"$~q\"",
                "print $~1",
                "print $~q+ x",
            ],
            true,
        );
    }

    #[test]
    fn an_option_that_reads_values_as_patterns_counts_as_qualifier_code() {
        each(
            &[
                "setopt globsubst",
                "setopt GLOB_SUBST",
                "setopt extendedglob glob_subst",
                "'setopt' 'globsubst'",
                "bash -c 'x'; zsh -c 'setopt globsubst'",
                "unsetopt noglobsubst",
                "unsetopt NO_GLOB_SUBST",
                "set -o globsubst",
                "set -eo globsubst",
                "set +o noglobsubst",
                "options[globsubst]=on",
                "options+=(globsubst on)",
                "zsh -o globsubst -c x",
                "zsh --globsubst -c x",
                "zsh --glob-subst -c x",
                "emulate sh",
                "emulate -L ksh",
                "emulate -LR csh",
                "zsh --emulate sh -c x",
                "emulate $m",
                "setopt $o",
                "setopt -m 'glob*'",
                "set -o $o",
                "options[$o]=on",
            ],
            true,
        );
    }

    #[test]
    fn tilde_and_option_text_that_reads_no_value_is_not_code() {
        each(
            &[
                "ls ~/x ~+",
                "print \"$x\"~",
                "[[ $a =~ $re ]]",
                "[[ $a=~ $re ]]",
                "git log HEAD~2",
                "print ${x}~bak $x~",
                "grep 'a$~' f; print \"$x$~\"",
                "emulate zsh",
                "emulate -L zsh",
                "setopt extendedglob nullglob",
                "setopt noglobsubst",
                "unsetopt globsubst",
                "set -euo pipefail",
                "set -- $x",
                "gcc -o $out a.c",
                "grep globsubst f",
                "echo $# ${#x} ${x:+~} ${x#~}",
            ],
            false,
        );
    }
}
