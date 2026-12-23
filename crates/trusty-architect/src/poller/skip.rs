//! The sessions the poller and the effort governor never watch (#12433).
//!
//! Why: per #12433, the poller's skip set is
//! the governor's env-derived one, from one source: a renamed Architect
//! (`tm fleet init --session`) stays unwatched, and no instance's names are
//! built in. The bundled `fleet_poll_cfg.py` and `effort-governor.py` derive
//! it the same way.
//! What: [`architect_sessions`] reads `ARCHITECT_SESSION` (default
//! [`super::SUPERVISOR`]) and `ARCHITECT_POLL_SESSION` (default `<that>-poll`),
//! an empty variable counting as unset (Python's `or`); [`skip_sessions`] adds
//! [`COLLECTOR`]; [`is_skipped`] is the membership test both callers use.
//! Test: `skip_sessions_follow_the_environment`.

/// The one skipped name that is fleet infrastructure, not an instance name.
pub const COLLECTOR: &str = "tm-supervisor-collector";

/// `(architect, poll)` session names from `env`; see the module doc.
pub fn architect_sessions(env: &dyn Fn(&str) -> Option<String>) -> (String, String) {
    let set = |k: &str| env(k).filter(|v| !v.is_empty());
    let architect = set("ARCHITECT_SESSION").unwrap_or_else(|| super::SUPERVISOR.to_owned());
    let poll = set("ARCHITECT_POLL_SESSION").unwrap_or_else(|| format!("{architect}-poll"));
    (architect, poll)
}

/// The skip set from `env`: the Architect, its poller and [`COLLECTOR`].
pub fn skip_sessions(env: &dyn Fn(&str) -> Option<String>) -> [String; 3] {
    let (architect, poll) = architect_sessions(env);
    [architect, poll, COLLECTOR.to_owned()]
}

/// True when `session` is `architect`, `poll` or [`COLLECTOR`].
pub fn is_skipped(session: &str, architect: &str, poll: &str) -> bool {
    session == architect || session == poll || session == COLLECTOR
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_sessions_follow_the_environment() {
        let unset = |_: &str| None;
        assert_eq!(
            skip_sessions(&unset),
            [
                "tm-architect",
                "tm-architect-poll",
                "tm-supervisor-collector"
            ]
        );
        let empty = |_: &str| Some(String::new());
        assert_eq!(skip_sessions(&empty), skip_sessions(&unset));
        let named = |k: &str| (k == "ARCHITECT_SESSION").then(|| "tm-sup-x".to_owned());
        assert_eq!(
            skip_sessions(&named),
            ["tm-sup-x", "tm-sup-x-poll", "tm-supervisor-collector"]
        );
        let both = |k: &str| match k {
            "ARCHITECT_SESSION" => Some("tm-a1".to_owned()),
            "ARCHITECT_POLL_SESSION" => Some("tm-p1".to_owned()),
            _ => None,
        };
        assert_eq!(
            skip_sessions(&both),
            ["tm-a1", "tm-p1", "tm-supervisor-collector"]
        );
        // The frozen copy's fixed names are gone: none is skipped by name.
        for old in ["tm-architect-ilio", "tm-architect-ilio-poll"] {
            assert!(
                !is_skipped(old, "tm-architect", "tm-architect-poll"),
                "{old}"
            );
        }
        assert!(!is_skipped("tm-architect", "tm-sup-x", "tm-sup-x-poll"));
        assert!(is_skipped(COLLECTOR, "tm-sup-x", "tm-sup-x-poll"));
    }
}
