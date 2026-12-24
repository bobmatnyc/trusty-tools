//! The bounded, fail-closed read of a script body for
//! `pm_guard_secret_script` (#8879), split out for the 500-SLOC cap.
//!
//! Why: a body the guard cannot read in full is a body it cannot clear, so
//! every class of read it cannot finish is an [`Unread`] refusal.
//! What: [`read_script`] and the types it answers with, plus the rule class
//! that refused a body ([`Rule`]) and the refusal text ([`deny_reason`]),
//! moved here for the same cap (#10548).
//! Test: `pm_guard_secret_script::tests::read_script_reports_each_unread_class`.

use std::path::Path;

/// Largest script body the guard reads; a larger one is not inspected.
pub(crate) const MAX_SCRIPT_BYTES: u64 = 256 * 1024;

/// Why a script body was not judged. Every class refuses: the guard fails
/// closed on a body it cannot read in full (#8879).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unread {
    /// An open, stat or read error: permission denied, gone mid-check.
    Unreadable,
    /// Not a regular file: a directory, a FIFO, a device.
    NotRegular,
    /// A script run past the `MAX_SCRIPT_DEPTH` nesting bound: its body is
    /// not followed (#9037).
    TooDeep,
    /// Command substitutions nested past `MAX_SUBSTITUTION_DEPTH`: the
    /// innermost bodies are not read (#10566).
    SubstitutionTooDeep,
    /// Larger than [`MAX_SCRIPT_BYTES`].
    TooLarge,
    /// Not UTF-8 text, or carrying a NUL byte.
    NotText,
    /// A literal script that does not exist and that nothing else in the
    /// command names, so no earlier stage can have written it.
    Missing,
    /// An interpreter's script named through a variable, a substitution or a
    /// glob: no path to read.
    Unresolvable,
    /// #11276: a segment, or an assignment its script word reads, whose shell
    /// operators the tokenizer cannot place, so which script runs is unknown.
    Unplaceable,
    /// #10567: a text the bash parser cannot read in full — no tree, a
    /// syntax error, a tree past its depth bound, or scripts nested too deep.
    Unparsed,
    /// Why: #10567 — `sh -c "$S/gate-log …"` refused with the generic parse
    /// text, which sent the agent to the Architect for a one-word rewrite.
    /// What: a `-c`/`eval` string whose command word is an expansion
    /// (`ParseFailure::ComputedCommand`); its refusal names the word and the
    /// rewrite.
    /// Test: `a_computed_command_word_refusal_names_the_rewrite_10567`.
    ComputedCommand,
}

/// What [`read_script`] found at a path.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Body {
    /// A script body, judged as text.
    Script(String),
    /// A compiled executable (ELF or Mach-O magic): not a script.
    Executable,
}

/// The first bytes of a compiled executable: ELF, then the Mach-O thin
/// (32/64-bit, both byte orders) and fat magics.
const EXECUTABLE_MAGIC: &[[u8; 4]] = &[
    [0x7f, b'E', b'L', b'F'],
    [0xfe, 0xed, 0xfa, 0xce],
    [0xfe, 0xed, 0xfa, 0xcf],
    [0xce, 0xfa, 0xed, 0xfe],
    [0xcf, 0xfa, 0xed, 0xfe],
    [0xca, 0xfe, 0xba, 0xbe],
    [0xbe, 0xba, 0xfe, 0xca],
];

/// Read a bounded prefix of a script body, failing closed.
///
/// Why: #8879 — a body the guard cannot read in full is a body it cannot
/// clear, so every unread class refuses instead of allowing.
/// What: opens the path `O_NONBLOCK` (a FIFO cannot block the hook) and
/// requires the OPENED handle to be a regular file; reads through
/// `take(MAX_SCRIPT_BYTES + 1)` so no size report is trusted. A compiled
/// executable is [`Body::Executable`]. A symlink is judged by the target the
/// open reached (#9037: `node_modules/.bin` and Homebrew shims); a symlink
/// loop fails the open and is [`Unread::Unreadable`]. An over-bound body and
/// non-UTF-8 or NUL-bearing bytes are each an [`Unread`] error. Nothing the
/// body names is opened here.
/// Test: `read_script_reports_each_unread_class`,
/// `every_unread_class_refuses_8879`, `a_symlinked_script_is_judged_by_its_target_9037`.
pub(crate) fn read_script(path: &Path) -> Result<Body, Unread> {
    // #13887: a disk read, off the text clock.
    crate::commands::pm_guard_text_clock::outside(|| read_script_on_disk(path))
}

/// [`read_script`], reading the disk.
fn read_script_on_disk(path: &Path) -> Result<Body, Unread> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| Unread::Unreadable)?;
    let opened = file.metadata().map_err(|_| Unread::Unreadable)?;
    if !opened.file_type().is_file() {
        return Err(Unread::NotRegular);
    }
    let mut bytes = Vec::new();
    file.take(MAX_SCRIPT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Unread::Unreadable)?;
    // #8879: a compiled program run by path is not a script; the kernel runs it.
    if EXECUTABLE_MAGIC.iter().any(|m| bytes.starts_with(m)) {
        return Ok(Body::Executable);
    }
    if bytes.len() as u64 > MAX_SCRIPT_BYTES {
        return Err(Unread::TooLarge);
    }
    if bytes.contains(&0) {
        return Err(Unread::NotText);
    }
    String::from_utf8(bytes)
        .map(Body::Script)
        .map_err(|_| Unread::NotText)
}

/// The rule class that refused a script body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Rule {
    /// The credential-print rule (#8596, #8248).
    CredentialCommand,
    /// The secret-bearing file rule (#7266), with the body word that matched
    /// (#12361).
    SecretFile(String),
    /// A nested command or a pod/process environment dump (#7648, #8756).
    NestedOrDump,
    /// A credential-bearing launchd plist (#8523).
    LaunchdPlist,
    /// A body the guard could not read in full; it fails closed (#8879).
    Unread(Unread),
}

/// The refusal: the script word from the command, the rule class, and the
/// ruling-263 remedy. No byte of the body is quoted beyond a matched file
/// word. A computed script path read no body, so its remedy is a literal path
/// (#12361).
/// Test: `an_unresolvable_script_refusal_says_its_real_cause_12361`,
/// `a_secret_file_script_refusal_names_the_matched_word_12361`.
pub(crate) fn deny_reason(word: &str, inner: Option<&str>, rule: Rule) -> String {
    let secret_file;
    let what = match &rule {
        Rule::CredentialCommand => {
            "its body, or a script it runs, runs a credential-reading command (a Keychain, \
             token or secret CLI; #8596, #8248)"
        }
        // #12361: name the word that matched, so the agent can find it.
        Rule::SecretFile(found) => {
            secret_file = format!(
                "its body, or a script it runs, names a secret-bearing file (#7266) by the \
                 word `{found}`"
            );
            secret_file.as_str()
        }
        Rule::NestedOrDump => {
            "its body, or a script it runs, reads a credential through a nested command or an \
             environment dump (#8756)"
        }
        Rule::LaunchdPlist => {
            "its body, or a script it runs, reads a credential-bearing launchd plist (#8523)"
        }
        // #8879: every unread class fails closed and says which it was.
        Rule::Unread(why) => match why {
            Unread::Unreadable => "the guard could not read its body, so it fails closed",
            Unread::NotRegular => "it is not a regular file, so the guard fails closed",
            Unread::TooDeep => {
                "it runs scripts nested past the guard's depth bound, so the guard fails closed"
            }
            Unread::SubstitutionTooDeep => {
                "it nests command substitutions past the guard's depth bound, so the guard \
                 fails closed"
            }
            Unread::TooLarge => {
                "its body is over the guard's 256 KiB read bound, so the guard fails closed"
            }
            Unread::NotText => "its body is not UTF-8 text, so the guard fails closed",
            Unread::Missing => {
                "it does not exist and nothing else in the command names it, so the guard \
                 cannot judge its body and fails closed"
            }
            Unread::Unresolvable => {
                "its path is computed at run time (a variable, a substitution or a glob), so \
                 the guard cannot judge its body and fails closed"
            }
            Unread::Unplaceable => {
                "the guard cannot place the shell operators of the command that runs it, so it \
                 cannot tell which script runs and fails closed"
            }
            // #10567: every parse failure kind refuses; a computed command
            // word's text is written below, with its rewrite.
            Unread::Unparsed | Unread::ComputedCommand => {
                "the guard's bash parser cannot read the command that runs it in full, so it \
                 cannot tell which script runs and fails closed"
            }
        },
    };
    // #10567: a computed command word names its rewrite, not the Architect.
    if matches!(rule, Rule::Unread(Unread::ComputedCommand)) {
        return computed_command_reason(word, inner);
    }
    // #10548: a nested refusal says which script it was about, not the outer one.
    let what = match (inner, what.strip_prefix("it ")) {
        (Some(inner), Some(rest)) => format!("it runs the script `{inner}`, which {rest}"),
        (Some(inner), None) => format!("it runs the script `{inner}`: {what}"),
        (None, _) => what.to_string(),
    };
    // #12361: no body was read, so no credential read was found; say the cause.
    if matches!(rule, Rule::Unread(Unread::Unresolvable)) {
        return format!(
            "`tm hook --pm-guard` refused running the script `{word}` (#8879): {what}. No \
             credential read was found: the guard read no body at all. Write the script path \
             literally (for example `python3 -I /tmp/work/scan.py`, not `$D/scan.py`) and run \
             it again."
        );
    }
    format!(
        "`tm hook --pm-guard` refused running the script `{word}` (#8879): {what}. A script \
         gets the same credential-read refusal as the command written inline (owner rulings \
         263 and 268), so moving a refused read into a script does not change the answer. \
         Stop and report this refusal to the Architect; do not retry the read in another form."
    )
}

/// The audit label of a computed-command refusal (#10567 phase 2): policy
/// GP-056, not GP-007, because no secret read was found.
pub(crate) const COMPUTED_COMMAND_RULE: &str = "computed-command";

/// The refusal for a computed command word in a `-c`/`eval` string (#10567).
///
/// Why: the guard cannot see what such a string runs, but the agent can fix
/// that itself by spelling the word literally, so the text says how instead
/// of "stop and report". What: `computed` is the word as written; `word` is
/// the script that runs the string, when `inner` carries the word from a
/// script body.
/// Test: `a_computed_command_word_refusal_names_the_rewrite_10567`.
fn computed_command_reason(word: &str, inner: Option<&str>) -> String {
    let (refused, whose, computed) = match inner {
        Some(inner) => (format!("running the script `{word}`"), "a", inner),
        None => ("this command".to_string(), "its", word),
    };
    format!(
        "`tm hook --pm-guard` refused {refused} (#10567): the command word inside {whose} \
         sh -c/bash -c/eval string is computed (`{computed}`), so the guard cannot see what \
         runs and fails closed. No credential read was found: the guard read no body at all. \
         Write that path literally in the string, or put the command in a script file and run \
         that file."
    )
}
