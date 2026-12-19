//! Which shell operator made the compression rewrite refuse a command (#11507).
//!
//! Why: every refused chain was logged as `chained`, so 94 % of the skipped
//! Bash rows did not say which rule refused them.
//! What: [`operator_cause`] names the operator at one offset, and
//! [`ambiguous_shape`] finds the first one a chain is never judged past. Both
//! only name a refusal the gate has already made or makes on the same test;
//! they never change which commands are refused. The answer is a fixed
//! [`SkipReason`], so no command text can reach the ledger through it.
//!
//! When several causes apply, the first one the gate meets is the one
//! recorded. The order is:
//! 1. the guards in front of composition (empty, orchestrator);
//! 2. for a chain, [`ambiguous_shape`]'s checks in their order;
//! 3. then left to right per step: the separator after it, its program, its
//!    arguments, the delete guard, and the single-command guards.
//!
//! Test: `each_operator_names_its_cause`,
//! `a_quoted_operator_is_named_as_quoted`,
//! `each_refusal_names_its_cause_on_the_row`.

use super::pm_guard_bash::{Quote, quote_at};
use trusty_mpm::core::savings_opportunity::SkipReason;

/// The first shape in `inner` that the chain rewrite never judges, named.
///
/// What: `Some` for, in this order, any character of `banned` (the first in
/// the text), `||`, `|&`, a `&` outside `&&`, and quoting that does not lex.
/// Test: `an_ambiguous_shape_is_not_compressed`.
pub(crate) fn ambiguous_shape(inner: &str) -> Option<SkipReason> {
    let banned = ['\n', '\r', '`', '(', ')', '{', '}', '<', '>'];
    let at = inner
        .find(banned)
        .or_else(|| inner.find("||"))
        .or_else(|| inner.find("|&"))
        // Same length as `&&`, so the offset still points into `inner`.
        .or_else(|| inner.replace("&&", "  ").find('&'));
    match at {
        Some(at) => Some(operator_cause(inner, at)),
        None => shlex::split(inner)
            .is_none()
            .then_some(SkipReason::Unlexable),
    }
}

/// The cause that the shell operator at byte `at` of `text` stands for.
///
/// What: a line break is [`SkipReason::LineBreak`] even inside quotes. Any
/// other quoted or escaped operator is [`SkipReason::QuotedOperator`], except
/// a substitution or `${…}` in double quotes, which the shell still runs.
/// `&&`, `;` and a plain `|` are `Chained`: the chain rewrite accepts those, so
/// its callers name the reason they could not.
/// Test: `each_operator_names_its_cause`, `a_quoted_operator_is_named_as_quoted`.
pub(crate) fn operator_cause(text: &str, at: usize) -> SkipReason {
    let byte = |i: usize| text.as_bytes().get(i).copied();
    let quote = quote_at(text, at);
    let after_dollar =
        at > 0 && byte(at - 1) == Some(b'$') && quote_at(text, at - 1) != Quote::Single;
    match (byte(at), byte(at + 1)) {
        (Some(b'\n' | b'\r'), _) => SkipReason::LineBreak,
        (Some(b'`'), _) if quote != Quote::Single => SkipReason::Substitution,
        (Some(b'('), _) if quote != Quote::Single && after_dollar => SkipReason::Substitution,
        (Some(b'{'), _) if quote != Quote::Single && after_dollar => SkipReason::Brace,
        _ if quote != Quote::None => SkipReason::QuotedOperator,
        (Some(b'<' | b'>'), Some(b'(')) => SkipReason::Substitution,
        (Some(b'<'), Some(b'<')) => SkipReason::Heredoc,
        (Some(b'<' | b'>'), Some(b'&'))
            if byte(at + 2).is_some_and(|b| b.is_ascii_digit() || b == b'-') =>
        {
            SkipReason::FdRedirect
        }
        (Some(b'<' | b'>'), _) => SkipReason::FileRedirect,
        (Some(b'(' | b')'), _) => SkipReason::Subshell,
        (Some(b'{' | b'}'), _) => SkipReason::Brace,
        (Some(b'|'), Some(b'|')) => SkipReason::OrChain,
        (Some(b'|'), Some(b'&')) => SkipReason::StderrPipe,
        (Some(b'&'), Some(b'&')) => SkipReason::Chained,
        // `&>file` redirects; it does not background.
        (Some(b'&'), Some(b'>')) => SkipReason::FileRedirect,
        (Some(b'&'), _) => SkipReason::Background,
        _ => SkipReason::Chained,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cause of the first operator of `text`, by the chain gate's checks.
    #[track_caller]
    fn check(rows: &[(&str, SkipReason)]) {
        for (text, expected) in rows {
            assert_eq!(ambiguous_shape(text), Some(*expected), "{text:?}");
        }
    }

    #[test]
    fn each_operator_names_its_cause() {
        check(&[
            ("git diff\nls", SkipReason::LineBreak),
            ("git diff \\\n --stat", SkipReason::LineBreak),
            ("echo $(id)", SkipReason::Substitution),
            ("echo \"$(id)\"", SkipReason::Substitution),
            ("echo \"`id`\"", SkipReason::Substitution),
            ("diff <(ls) f", SkipReason::Substitution),
            ("(ls)", SkipReason::Subshell),
            ("{ ls; }", SkipReason::Brace),
            ("ls \"${HOME}\"", SkipReason::Brace),
            ("cat <<EOF", SkipReason::Heredoc),
            ("ls > f", SkipReason::FileRedirect),
            ("ls 2>/dev/null", SkipReason::FileRedirect),
            ("ls &> f", SkipReason::FileRedirect),
            ("grep x < f", SkipReason::FileRedirect),
            ("ls 2>&1", SkipReason::FdRedirect),
            ("ls 2>&-", SkipReason::FdRedirect),
            ("ls || true", SkipReason::OrChain),
            ("ls |& head", SkipReason::StderrPipe),
            ("ls &", SkipReason::Background),
            ("ls && true & ls", SkipReason::Background),
            ("ls 'open", SkipReason::Unlexable),
            // The first banned character wins over a later or weaker check.
            ("ls || cat > f\n", SkipReason::FileRedirect),
        ]);
        for text in ["git diff", "ls && ls; ls | head", "grep 'a|b' f"] {
            assert_eq!(ambiguous_shape(text), None, "{text}");
        }
    }

    #[test]
    fn a_quoted_operator_is_named_as_quoted() {
        check(&[
            ("grep '(x)' f", SkipReason::QuotedOperator),
            ("grep \"a<b\" f", SkipReason::QuotedOperator),
            ("echo '$(id)'", SkipReason::QuotedOperator),
            ("echo \"\\$(id)\"", SkipReason::QuotedOperator),
            ("grep 'a||b' f", SkipReason::QuotedOperator),
            ("grep 'a&b' f", SkipReason::QuotedOperator),
            ("grep a\\>b f", SkipReason::QuotedOperator),
        ]);
        assert_eq!(
            operator_cause("grep 'a|b' f", 7),
            SkipReason::QuotedOperator
        );
        assert_eq!(operator_cause("ls | head", 3), SkipReason::Chained);
    }
}
