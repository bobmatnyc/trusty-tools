//! The `[ask]` table and its defaults (#11650).
//!
//! Test: this module IS the test surface.

use std::path::Path;

use crate::agents::FALLBACK_MODEL;
use crate::ask::{
    AskError, AskKind, AskSettings, DEFAULT_MAX_REPLAY_CHARS, DEFAULT_MAX_REPLAY_TURNS,
    DEFAULT_MAX_TURNS, DEFAULT_TIMEOUT_SECS,
};
use crate::assistants::AssistantHomeConfig;

fn settings(toml_text: &str) -> AskSettings {
    toml::from_str::<AssistantHomeConfig>(toml_text)
        .expect("parse")
        .ask
}

#[test]
fn an_absent_table_resolves_to_the_defaults() {
    let limits = settings("id = \"izzie\"\n")
        .resolve(Path::new("config.toml"))
        .unwrap();
    assert_eq!(limits.model, FALLBACK_MODEL);
    assert_eq!(limits.max_turns, DEFAULT_MAX_TURNS);
    assert_eq!(limits.timeout_secs, DEFAULT_TIMEOUT_SECS);
    assert_eq!(limits.max_replay_turns, DEFAULT_MAX_REPLAY_TURNS);
    assert_eq!(limits.max_replay_chars, DEFAULT_MAX_REPLAY_CHARS);
}

#[test]
fn an_empty_model_resolves_to_the_default() {
    for raw in ["\"\"", "\"   \""] {
        let limits = settings(&format!("[ask]\nmodel = {raw}\n"))
            .resolve(Path::new("config.toml"))
            .unwrap();
        assert_eq!(limits.model, FALLBACK_MODEL, "{raw}");
        assert!(!limits.model.is_empty());
    }
}

#[test]
fn set_values_are_used() {
    let limits = settings(
        "[ask]\nmodel = \"openai/gpt-4o\"\nmax_turns = 3\ntimeout_secs = 9\n\
         max_replay_turns = 0\nmax_replay_chars = 7\n",
    )
    .resolve(Path::new("config.toml"))
    .unwrap();
    assert_eq!(limits.model, "openai/gpt-4o");
    assert_eq!(limits.max_turns, 3);
    assert_eq!(limits.timeout_secs, 9);
    assert_eq!(limits.max_replay_turns, 0);
    assert_eq!(limits.max_replay_chars, 7);
}

#[test]
fn zero_limits_are_typed_errors() {
    for (body, key) in [
        ("[ask]\nmax_turns = 0\n", "max_turns"),
        ("[ask]\ntimeout_secs = 0\n", "timeout_secs"),
    ] {
        match settings(body).resolve(Path::new("config.toml")) {
            Err(AskError::InvalidSetting { key: k, .. }) => assert_eq!(k, key),
            other => panic!("{body}: {other:?}"),
        }
    }
}

#[test]
fn a_brief_uses_brief_model_and_falls_back_to_model() {
    // #12453: brief_model, then model, then the crate default.
    let path = Path::new("config.toml");
    for (table, expected) in [
        ("[ask]\nmodel = \"m\"\nbrief_model = \"b\"\n", "b"),
        ("[ask]\nmodel = \"m\"\nbrief_model = \" \"\n", "m"),
        ("[ask]\nmodel = \"m\"\n", "m"),
        ("", FALLBACK_MODEL),
    ] {
        let limits = settings(table).resolve_for(path, AskKind::Brief).unwrap();
        assert_eq!(limits.model, expected, "{table:?}");
    }
}

#[test]
fn a_plain_ask_ignores_brief_model() {
    let table = settings("[ask]\nmodel = \"m\"\nbrief_model = \"b\"\n");
    let path = Path::new("config.toml");
    assert_eq!(table.resolve_for(path, AskKind::Ask).unwrap().model, "m");
    assert_eq!(table.resolve(path).unwrap().model, "m");
    let only_brief = settings("[ask]\nbrief_model = \"b\"\n");
    assert_eq!(only_brief.resolve(path).unwrap().model, FALLBACK_MODEL);
}
