//! The opt-in local-only mode, `[ask] local_only = true` (#14751).
//!
//! Why: an owner on a standalone laptop wants an assistant that answers only
//! from a model runtime on the same machine and sends nothing off it. Off by
//! default; with the key absent or `false`, nothing here changes an ask.
//! What: [`check`] refuses, when the `[ask]` table is resolved, any model key
//! that is not `lemonade/<id>` (the OpenAI-compatible route on `[ask]
//! base_url`), an absent `model` (so the crate's cloud default is never
//! chosen), and a `base_url` whose host is not loopback. `AskEngine::llm_for`
//! then always takes the loopback route, never the engine's own client;
//! [`cut_tools`] keeps only [`LOCAL_TOOLS`]; [`is_on`] stops the MCP load, so
//! no MCP server is spawned. A failed local request fails the ask; nothing
//! falls back to another provider.
//! Test: `super::tests::local_only_tests` — the whole module.

use std::net::IpAddr;
use std::path::Path;

use super::config::AskSettings;
use super::error::AskError;
use super::lemonade::{LEMONADE_PREFIX, check_base_url, is_lemonade};
use super::read_saved::READ_SAVED_MARKDOWN_TOOL_NAME;
use super::save_markdown::SAVE_MARKDOWN_TOOL_NAME;
use super::time_overlap::TIME_OVERLAP_TOOL_NAME;
use super::tools::AskTools;
use crate::assistants::AssistantHome;
use crate::assistants::project::read_home_config;

/// The tools a local-only ask may be offered: each reads or writes this
/// home's files, or computes, and none makes a network call or spawns a
/// process. Every other tool, MCP tools included, is cut.
pub const LOCAL_TOOLS: &[&str] = &[
    SAVE_MARKDOWN_TOOL_NAME,
    READ_SAVED_MARKDOWN_TOOL_NAME,
    TIME_OVERLAP_TOOL_NAME,
];

/// Whether `settings` turn the mode on; absent is off.
pub fn enabled(settings: &AskSettings) -> bool {
    settings.local_only == Some(true)
}

/// Whether `home`'s `config.toml` turns the mode on.
///
/// What: false when the file is absent, unreadable or does not parse; the
/// ask itself then fails on that file before any request (see
/// [`AskSettings::resolve_for`]), so an MCP load is never the only guard.
/// Test: `super::tests::local_only_tests::a_local_only_ask_starts_no_mcp_server`.
pub fn is_on(home: &AssistantHome) -> bool {
    matches!(read_home_config(home), Ok(Some(config)) if enabled(&config.ask))
}

/// Refuse, under the mode, every setting that could reach off this machine.
///
/// Why: criterion 2 of #14751 — a remote address, an implicit cloud default
/// and the briefing model are refused before any request is built.
/// What: `Ok(false)` with the mode off, and nothing is checked. With it on:
/// `model` must be set and be `lemonade/<id>`; `brief_model`, when set, must
/// be too; `base_url` must pass [`check_base_url`] and name a loopback host
/// (`localhost`, `127.0.0.0/8` or `::1`). Then `Ok(true)`. Every refusal is
/// [`AskError::InvalidSetting`] naming the key, never its value.
/// Test: `super::tests::local_only_tests::remote_models_and_addresses_are_refused`,
/// `super::tests::local_only_tests::loopback_addresses_are_accepted`,
/// `super::tests::local_only_tests::the_mode_is_off_by_default`.
pub(super) fn check(settings: &AskSettings, config_path: &Path) -> Result<bool, AskError> {
    if !enabled(settings) {
        return Ok(false);
    }
    let invalid = |key: &'static str, reason: &str| AskError::InvalidSetting {
        path: config_path.to_path_buf(),
        key,
        reason: format!("`[ask] local_only` is on, so {reason}"),
    };
    let set = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    let local_model = format!("it must name a `{LEMONADE_PREFIX}<id>` model on this machine");
    match set(&settings.model) {
        None => {
            return Err(invalid(
                "model",
                &format!("it must be set; no default model is used, and {local_model}"),
            ));
        }
        Some(model) if !is_lemonade(&model) => return Err(invalid("model", &local_model)),
        Some(_) => {}
    }
    // #14751: the briefing path runs on `brief_model`; it is held to the same rule.
    if set(&settings.brief_model).is_some_and(|m| !is_lemonade(&m)) {
        return Err(invalid("brief_model", &local_model));
    }
    let base_url = check_base_url(settings, config_path)?;
    if !base_url.as_deref().is_some_and(is_loopback) {
        return Err(invalid(
            "base_url",
            "it must name a loopback host: `localhost`, `127.0.0.1` or `[::1]`",
        ));
    }
    Ok(true)
}

/// Whether `url`'s host is loopback: `localhost`, an IPv4 address in
/// `127.0.0.0/8`, or `::1`. Any other name is refused, a lookalike such as
/// `localhost.example.com` included.
fn is_loopback(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let ip = host.trim_start_matches('[').trim_end_matches(']');
    ip.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Cut `tools` to [`LOCAL_TOOLS`]; the kept tools keep their executors.
///
/// Why: criterion 3 of #14751 — a tool that reaches the network is not offered.
/// Test: `super::tests::local_only_tests::a_local_only_ask_is_answered_by_the_loopback_runtime`.
pub(super) fn cut_tools(tools: &mut AskTools) {
    let kept: Vec<String> = LOCAL_TOOLS.iter().map(|t| (*t).to_string()).collect();
    tools.registry = tools.registry.gated(&kept);
}
