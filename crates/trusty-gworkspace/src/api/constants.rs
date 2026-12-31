//! Google Workspace API endpoint constants.
//!
//! Why: Centralise base URLs so service modules don't drift on path roots
//! and we can swap to enterprise endpoints in one place if needed.
//! What: `const &str` for each API root. No string interpolation here —
//! callers append paths.
//! Test: Smoke test asserts URLs parse as valid `reqwest::Url` values.

// Each constant below is a Google API root path; the module-level
// Why/What/Test pattern (above) covers them as a group: they exist so
// service modules don't drift on URL roots, they're plain `const &str`,
// and they're validated by the smoke test in this module.

/// Gmail REST API v1 root.
pub const GMAIL_API_BASE: &str = "https://gmail.googleapis.com/gmail/v1";
/// Google Calendar REST API v3 root.
pub const CALENDAR_API_BASE: &str = "https://www.googleapis.com/calendar/v3";
/// Google Drive REST API v3 root.
pub const DRIVE_API_BASE: &str = "https://www.googleapis.com/drive/v3";
/// Google Drive **upload** endpoint root (multipart/simple/resumable uploads).
pub const DRIVE_UPLOAD_BASE: &str = "https://www.googleapis.com/upload/drive/v3/files";
/// Google Docs REST API v1 root.
pub const DOCS_API_BASE: &str = "https://docs.googleapis.com/v1";
/// Google Sheets REST API v4 root.
pub const SHEETS_API_BASE: &str = "https://sheets.googleapis.com/v4";
/// Google Slides REST API v1 root.
pub const SLIDES_API_BASE: &str = "https://slides.googleapis.com/v1";
/// Google Tasks REST API v1 root.
pub const TASKS_API_BASE: &str = "https://tasks.googleapis.com/tasks/v1";
/// OAuth 2.0 token endpoint for refresh requests.
pub const OAUTH_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
/// OAuth 2.0 userinfo endpoint (email, profile id).
pub const USERINFO_URL: &str = "https://www.googleapis.com/oauth2/v2/userinfo";
/// OAuth 2.0 authorization endpoint (interactive consent — start of PKCE flow).
///
/// Why: The `setup` subcommand must send the user's browser here to grant
/// consent before Google will issue an authorization code.
/// What: Google's v2 auth endpoint; query params (client_id, scope, PKCE
/// challenge, state, redirect_uri) are appended by the consent flow.
/// Test: Compile-time constant; smoke test asserts it parses as a URL.
pub const OAUTH_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";

// #14744: named once so the `personal` preset can drop it from OAUTH_SCOPES.
/// The Gmail settings scope (filters, vacation, forwarding).
///
/// Why: The full default set carries it (#8539); the `personal` preset is the
/// full set without it (#14744), so both read the one constant.
/// What: The full scope URL.
/// Test: `personal_preset_is_full_set_minus_settings_basic`.
pub const GMAIL_SETTINGS_BASIC_SCOPE: &str = "https://www.googleapis.com/auth/gmail.settings.basic";

/// Full OAuth scope set requested by the interactive consent flow when no
/// scope preset is named — the default.
///
/// Why: The default set MUST stay identical to the Python CLI's scope set so
/// that the tokens minted here are wire-compatible with the existing
/// `~/.gworkspace-mcp/tokens.json` (Google keys refresh tokens by the exact
/// granted scope set; a mismatch would force re-consent and could invalidate
/// a token shared with the Python implementation).
/// A token minted before a scope was added keeps its old grant; that profile
/// must re-run `setup` to pick the new scope up (#8539).
/// This is one of two consent scope sets. `setup --scopes readonly` and
/// `add_account`'s `scopes: "readonly"` request [`READONLY_SCOPES`] instead;
/// a profile minted that way is not Python-compatible and carries no write
/// scope (#10746 ok-T20).
/// What: `openid` plus ten Google API scopes covering userinfo, Calendar,
/// Gmail (modify, settings.basic), Drive, Docs, Tasks, Sheets, and Slides.
/// Test: `scope_string_matches_constant_set`,
/// `every_tool_scope_is_requested_at_consent`.
pub const OAUTH_SCOPES: &[&str] = &[
    "openid",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/userinfo.profile",
    "https://www.googleapis.com/auth/calendar",
    "https://www.googleapis.com/auth/gmail.modify",
    // #8539: Gmail filters/settings need it; gmail.modify does not cover settings.
    GMAIL_SETTINGS_BASIC_SCOPE,
    "https://www.googleapis.com/auth/drive",
    "https://www.googleapis.com/auth/documents",
    "https://www.googleapis.com/auth/tasks",
    "https://www.googleapis.com/auth/spreadsheets",
    "https://www.googleapis.com/auth/presentations",
];

// #10746: ok-T20 read-only scope preset
/// The `readonly` consent preset: the scopes an import needs, and no write
/// scope.
///
/// Why: A bulk import (trusty-connectors, OKF criterion 148) reads Gmail,
/// Drive and Docs only. A token that can send mail or delete files is more
/// authority than that job needs, so the owner mints a separate profile with
/// this set.
/// What: `openid`, `userinfo.email`, `gmail.readonly`, `drive.readonly` and
/// `documents.readonly`, as full scope URLs. Selected by
/// `ScopePreset::ReadOnly`; never the default.
/// Test: `readonly_preset_scope_string_is_exact`.
pub const READONLY_SCOPES: &[&str] = &[
    "openid",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/gmail.readonly",
    "https://www.googleapis.com/auth/drive.readonly",
    "https://www.googleapis.com/auth/documents.readonly",
];

// #13118: read-only calendar preset (rung 5 of #12453)
/// The Calendar read-only scope, the one scope `readonly-calendar` adds.
///
/// Why: The assistant reads one calendar and must not write to it; this scope
/// allows `events.list` and `freebusy.query` and nothing else.
/// What: The full scope URL.
/// Test: `readonly_calendar_preset_scope_string_is_exact`.
pub const CALENDAR_READONLY_SCOPE: &str = "https://www.googleapis.com/auth/calendar.readonly";

// #13118: read-only calendar preset (rung 5 of #12453)
/// The `readonly-calendar` consent preset: [`READONLY_SCOPES`] plus
/// [`CALENDAR_READONLY_SCOPE`].
///
/// Why: Same promise as `readonly` (no write scope), with Calendar reads for
/// an assistant that checks availability. `readonly` itself stays at five
/// scopes so profiles minted with it are unchanged.
/// What: The five `readonly` scopes in the same order, then
/// `calendar.readonly`. Selected by `ScopePreset::ReadOnlyCalendar`.
/// Test: `readonly_calendar_preset_scope_string_is_exact`.
pub const READONLY_CALENDAR_SCOPES: &[&str] = &[
    "openid",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/gmail.readonly",
    "https://www.googleapis.com/auth/drive.readonly",
    "https://www.googleapis.com/auth/documents.readonly",
    CALENDAR_READONLY_SCOPE,
];

/// Default profile name for token storage — matches Python implementation.
/// Why: Single canonical profile name shared with the Python CLI.
/// What: String constant `"gworkspace-mcp"`.
/// Test: Compile-time constant; no runtime test needed.
pub const DEFAULT_PROFILE: &str = "gworkspace-mcp";
