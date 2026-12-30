//! Which prompts end the secondary guard's tool limits (#13886).
//!
//! Why: [`owner_prompt`] also accepts prompts a program typed, such as a peer
//! session's message or a heartbeat. A secondary user can cause one, so it
//! must not give the turn every tool. The turn record and the footer cycle
//! keep `owner_prompt` as it is.
//! What: [`ends_limits`] is `owner_prompt` without the prompts [`machine_sent`]
//! knows: the citation rules' `WRAPPERS`, the chat view's `system` and `relay`
//! turns, and [`MORE`], which holds only what those two lack.
//! Test: `only_an_owner_prompt_clears_the_limits`,
//! `every_prompt_the_python_hook_rejects_is_machine_sent`.

use serde_json::Value;

use crate::chat::turns::classify;
use crate::hooks::turn_record::owner_prompt;
use crate::instructions::cite::WRAPPERS;
use crate::pystr::{is_space, lstrip};

/// Starts of machine-sent prompts that no other rule of [`machine_sent`] has.
const MORE: [&str; 5] = [
    "Base directory for this skill:",
    "[Request interrupted",
    "[Image:",
    "You are tm-",
    "[Architect relay]",
];

/// `\S{1,12} heartbeat:` at the start of `p`, as in `NOT_OWNER_TURN`.
fn heartbeat(p: &str) -> bool {
    p.split_once(" heartbeat:")
        .is_some_and(|(id, _)| (1..=12).contains(&id.chars().count()) && !id.contains(is_space))
}

/// Whether a program, not a person, typed `prompt`. The owner's voice relay
/// (`[... via Codex]`) and a dashboard chat post are the owner's words.
fn machine_sent(prompt: &str) -> bool {
    let p = lstrip(prompt);
    let (source, _, _) = classify(p, &Value::Null, false, "");
    WRAPPERS.iter().chain(&MORE).any(|w| p.starts_with(w))
        || heartbeat(p)
        || ["system", "relay"].contains(&source.as_str())
}

/// Whether `prompt` is the owner's own, so that a secondary user's limits end.
pub(crate) fn ends_limits(prompt: &str) -> bool {
    owner_prompt(prompt) && !machine_sent(prompt)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: a prompt the Python hook learns to reject must not end the limits
    /// here.
    /// What: each alternative of `NOT_OWNER_TURN` in the bundled
    /// `pending_hook_dedupe.py`, as a prompt, is machine-sent; an ordinary
    /// prompt, a voice relay and a dashboard post are not.
    /// Test: this test.
    #[test]
    fn every_prompt_the_python_hook_rejects_is_machine_sent() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../python/trusty-architect/scripts/pending_hook_dedupe.py");
        let script = std::fs::read_to_string(path).expect("the bundled hook");
        let (_, rest) = script
            .split_once("NOT_OWNER_TURN = re.compile(")
            .expect("NOT_OWNER_TURN");
        let (body, _) = rest.split_once("\n\n").expect("the end of the pattern");
        let pattern: String = body
            .lines()
            .filter_map(|l| l.trim().strip_prefix("r\"")?.rsplit_once('"'))
            .map(|(part, _)| part)
            .collect();
        let starts = pattern
            .strip_prefix("^(?:")
            .and_then(|p| p.strip_suffix(')'))
            .expect("one group of alternatives");
        let mut seen = 0;
        for start in starts.split('|') {
            let start = start.replace("\\S{1,12}", "D22").replace("\\[", "[");
            assert!(!start.contains('\\'), "teach this test {start:?}");
            assert!(machine_sent(&format!(" {start} go on")), "{start:?}");
            seen += 1;
        }
        assert!(seen >= 9, "only {seen} alternatives in {pattern:?}");
        for own in [
            "how is the build today?",
            "is the D22 heartbeat: line new?",
            "[the owner via Codex] go on",
            "[main chat T1 09:05Z] go on",
        ] {
            assert!(!machine_sent(own), "{own:?}");
        }
    }
}
