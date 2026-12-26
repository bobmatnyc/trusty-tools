//! Rule 1 on a command the grammar could not read whole (#14108).
//!
//! Why: beside a parse error a write may stand where no command node is, so
//! "no write found" is no answer when the text names a trust anchor.
//! What: [`names_anchor`] looks for a trust anchor among the words of the text.
//! Test: `a_command_the_grammar_cannot_read_is_refused_beside_an_anchor_14108`,
//! `more_names_than_the_bound_are_refused_14108`.

use std::collections::HashSet;
use std::path::Path;

use super::facts::Facts;
use super::paths::{canon, is_trust_anchor, resolve};
use super::words::{expand_tilde, unescape};

/// How many path lookups one call makes; more names than that are refused.
const MAX_LOOKUPS: usize = 512;

/// Whether a word of `command` names a trust anchor, for a command whose parse
/// reported an error.
///
/// Why: see the module doc.
/// What: splits the text at blanks, quotes and operators, so it needs no
/// grammar, and once more with the quotes taken out, so a partly quoted name
/// is one word; a read of an anchor counts too, since nothing tells it from a
/// write. A word is resolved against `cwd` and every directory `facts` moved
/// to. `true` past [`MAX_LOOKUPS`]: fail closed.
/// Test: `a_command_the_grammar_cannot_read_is_refused_beside_an_anchor_14108`,
/// `a_partly_quoted_name_is_seen_beside_a_parse_error_14108`,
/// `an_unread_command_beside_no_anchor_is_allowed_14108`.
pub(super) fn names_anchor(command: &str, facts: &Facts, cwd: &Path, home: &Path) -> bool {
    let home_text = home.display().to_string();
    let command = unescape(command)
        .replace("${HOME}", &home_text)
        .replace("$HOME", &home_text);
    let mut cwds: Vec<&Path> = vec![cwd];
    cwds.extend(facts.cmds.iter().map(|c| c.cwd.as_path()));
    cwds.sort_unstable();
    cwds.dedup();
    let unquoted = command.replace(['\'', '"'], "");
    let words: HashSet<&str> = command
        .split(is_break)
        .chain(unquoted.split(is_break))
        .filter(|w| may_name_anchor(w))
        .collect();
    if words.len().saturating_mul(cwds.len()) > MAX_LOOKUPS {
        return true;
    }
    words.into_iter().any(|word| {
        let word = expand_tilde(word, home);
        cwds.iter()
            .any(|cwd| is_trust_anchor(&canon(&resolve(cwd, &word)), home, false))
    })
}

/// A character that ends a word in some place of the shell's grammar.
fn is_break(c: char) -> bool {
    c.is_whitespace() || "'\"`;&|()<>{}=,!".contains(c)
}

/// Whether the last component of `word` is spelled like that of an anchor
/// ([`is_trust_anchor`]); keeps the lookups off ordinary words.
fn may_name_anchor(word: &str) -> bool {
    let name = word.rsplit('/').next().unwrap_or(word).to_ascii_lowercase();
    matches!(
        name.as_str(),
        "tm" | "trusty-mpm" | "config.toml" | "config.yaml" | "install.toml"
    ) || (name.starts_with("settings") && name.ends_with(".json"))
        || name.ends_with(".plist")
}
