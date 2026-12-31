//! Consent scope presets: the allow-list of scope sets `setup` may request.
//!
//! Why: The owner needs a profile that can read Gmail, Drive and Docs and do
//! nothing else (#10746 ok-T20). Accepting free-form scope strings would let a
//! typo or a pasted value request any Google scope, so the choice is a closed
//! enum: one name per scope set, and anything else is an error.
//! What: [`ScopePreset`] names a scope set, [`ScopePreset::parse`] maps the
//! user's `--scopes` / `scopes` value onto it, and [`ScopePreset::scopes`] /
//! [`ScopePreset::scope_string`] give the scopes the consent request carries.
//! Test: `readonly_preset_scope_string_is_exact`,
//! `readonly_calendar_preset_scope_string_is_exact`,
//! `personal_preset_is_full_set_minus_settings_basic`,
//! `unknown_scope_preset_is_rejected`, `absent_preset_is_the_full_default`.

use std::sync::LazyLock;

use anyhow::{Result, anyhow};

use crate::api::constants::{
    GMAIL_SETTINGS_BASIC_SCOPE, OAUTH_SCOPES, READONLY_CALENDAR_SCOPES, READONLY_SCOPES,
};

// #14744: derived from OAUTH_SCOPES, never hand-typed, so the two cannot drift.
/// The `personal` preset's scopes: [`OAUTH_SCOPES`] in the same order, minus
/// [`GMAIL_SETTINGS_BASIC_SCOPE`].
///
/// Why: an assistant's personal account gets the scopes the full personal
/// profile has, without the Gmail settings scope (#14744).
/// What: filters the full set once, on first use.
/// Test: `personal_preset_is_full_set_minus_settings_basic`.
static PERSONAL_SCOPES: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    OAUTH_SCOPES
        .iter()
        .copied()
        .filter(|s| *s != GMAIL_SETTINGS_BASIC_SCOPE)
        .collect()
});

// #10746: ok-T20 read-only scope preset
/// A named consent scope set.
///
/// Why: The consent flow, the auth URL and the stored token's recorded scopes
/// must all agree on one scope set; passing this value instead of a string
/// keeps them from drifting apart.
/// What: `Full` is [`OAUTH_SCOPES`], the Python-compatible default.
/// `ReadOnly` is [`READONLY_SCOPES`]; `ReadOnlyCalendar` adds
/// `calendar.readonly` (#13118). `Personal` is `OAUTH_SCOPES` without
/// `gmail.settings.basic` (#14744).
/// Test: `readonly_preset_scope_string_is_exact`,
/// `readonly_calendar_preset_scope_string_is_exact`,
/// `personal_preset_is_full_set_minus_settings_basic`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScopePreset {
    /// The full default scope set, [`OAUTH_SCOPES`].
    #[default]
    Full,
    /// The read-only import set, [`READONLY_SCOPES`].
    ReadOnly,
    /// [`READONLY_SCOPES`] plus `calendar.readonly`, [`READONLY_CALENDAR_SCOPES`] (#13118).
    ReadOnlyCalendar,
    /// [`OAUTH_SCOPES`] minus `gmail.settings.basic`, for an assistant's
    /// personal account (#14744).
    Personal,
}

impl ScopePreset {
    // #14744: public so `--help` and the `add_account` schema list the same names.
    /// Preset names a caller may pass, in the order the error message lists them.
    pub const NAMES: &'static [&'static str] = &["readonly", "readonly-calendar", "personal"];

    /// Map an optional preset name onto a preset.
    ///
    /// Why: Both entry points (`setup --scopes`, `add_account`'s `scopes`)
    /// must accept and refuse exactly the same values.
    /// What: `None` gives `Full`, today's behaviour. `Some("readonly")` gives
    /// `ReadOnly`; `Some("readonly-calendar")` gives `ReadOnlyCalendar`;
    /// `Some("personal")` gives `Personal` (#14744). Any
    /// other value, including an empty string or a scope URL, is an error
    /// naming the accepted presets.
    /// Test: `unknown_scope_preset_is_rejected`,
    /// `absent_preset_is_the_full_default`.
    pub fn parse(name: Option<&str>) -> Result<Self> {
        match name {
            None => Ok(Self::Full),
            Some("readonly") => Ok(Self::ReadOnly),
            Some("readonly-calendar") => Ok(Self::ReadOnlyCalendar),
            Some("personal") => Ok(Self::Personal),
            Some(other) => Err(anyhow!(
                "unknown scope preset '{other}'; accepted presets: {} \
                 (omit the option for the full default scope set)",
                Self::NAMES.join(", ")
            )),
        }
    }

    /// The scopes this preset requests at consent.
    pub fn scopes(self) -> &'static [&'static str] {
        match self {
            Self::Full => OAUTH_SCOPES,
            Self::ReadOnly => READONLY_SCOPES,
            Self::ReadOnlyCalendar => READONLY_CALENDAR_SCOPES,
            Self::Personal => PERSONAL_SCOPES.as_slice(),
        }
    }

    /// The name `--scopes` takes for this preset; `full` for the default.
    pub fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::ReadOnly => "readonly",
            Self::ReadOnlyCalendar => "readonly-calendar",
            Self::Personal => "personal",
        }
    }

    /// How errors name this preset's consent: `read-only` for both read-only
    /// presets, else [`Self::name`].
    pub fn label(self) -> &'static str {
        if self.is_read_only() {
            "read-only"
        } else {
            self.name()
        }
    }

    /// True for a preset that promises no write scope.
    ///
    /// Why: the read-only wording and guard apply to both read-only presets;
    /// one predicate keeps them from drifting (#13118).
    /// What: `ReadOnly` and `ReadOnlyCalendar` give true; `Personal` holds
    /// write scopes and gives false (#14744).
    /// Test: `personal_preset_is_full_set_minus_settings_basic`.
    pub fn is_read_only(self) -> bool {
        matches!(self, Self::ReadOnly | Self::ReadOnlyCalendar)
    }

    // #14744: a narrower preset must never replace the default's full token.
    /// True for every preset but `Full`.
    ///
    /// Why: such a consent needs its own profile and an exact granted-scope
    /// check; `Personal` is narrower than `Full` but not read-only.
    /// What: `!= Full`.
    /// Test: `personal_without_profile_is_refused`.
    pub fn is_narrowed(self) -> bool {
        !matches!(self, Self::Full)
    }

    /// True for a preset whose consent must grant every one of its scopes.
    ///
    /// Why: a consent that unticked a scope cannot do the preset's job, so it
    /// is refused rather than stored (#13118, #14744).
    /// What: `ReadOnlyCalendar` and `Personal`.
    /// Test: `personal_grant_missing_a_scope_is_refused_and_store_unchanged`.
    pub fn requires_every_scope(self) -> bool {
        matches!(self, Self::ReadOnlyCalendar | Self::Personal)
    }

    /// The space-delimited `scope` parameter for the authorization request.
    pub fn scope_string(self) -> String {
        self.scopes().join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: the preset must request exactly the five read-only scopes, as
    /// full URLs, in a stable order.
    /// What: compares the whole scope string.
    /// Test: this test.
    #[test]
    fn readonly_preset_scope_string_is_exact() {
        assert_eq!(
            ScopePreset::parse(Some("readonly")).unwrap().scope_string(),
            "openid https://www.googleapis.com/auth/userinfo.email \
             https://www.googleapis.com/auth/gmail.readonly \
             https://www.googleapis.com/auth/drive.readonly \
             https://www.googleapis.com/auth/documents.readonly"
        );
    }

    /// Why: the calendar preset is the five read-only scopes plus
    /// `calendar.readonly`, and `readonly` must not gain it (#13118).
    /// What: compares the whole string for each preset.
    /// Test: this test.
    #[test]
    fn readonly_calendar_preset_scope_string_is_exact() {
        let ro = ScopePreset::ReadOnly.scope_string();
        assert!(!ro.contains("calendar"), "{ro}");
        assert_eq!(
            ScopePreset::parse(Some("readonly-calendar"))
                .unwrap()
                .scope_string(),
            format!("{ro} https://www.googleapis.com/auth/calendar.readonly")
        );
        assert_eq!(ScopePreset::ReadOnlyCalendar.scopes().len(), 6);
    }

    // #14744: the personal preset is the full default set without the Gmail
    // settings scope. The literal list pins it: a scope added to OAUTH_SCOPES,
    // or gmail.settings.basic coming back, fails this test.
    // #14744: this literal list equals the scopes recorded for the personal
    // profile at consent.
    /// Why: the preset is a fixed, named set (#14744), so the test names every
    /// URL rather than rebuilding the filter it checks.
    /// What: compares `scopes()` to a literal list, checks the removed scope is
    /// absent, and that the preset is narrowed but not read-only.
    /// Test: this test.
    #[test]
    fn personal_preset_is_full_set_minus_settings_basic() {
        let personal = ScopePreset::parse(Some("personal")).unwrap();
        assert_eq!(personal, ScopePreset::Personal);
        assert_eq!(
            personal.scopes(),
            [
                "openid",
                "https://www.googleapis.com/auth/userinfo.email",
                "https://www.googleapis.com/auth/userinfo.profile",
                "https://www.googleapis.com/auth/calendar",
                "https://www.googleapis.com/auth/gmail.modify",
                "https://www.googleapis.com/auth/drive",
                "https://www.googleapis.com/auth/documents",
                "https://www.googleapis.com/auth/tasks",
                "https://www.googleapis.com/auth/spreadsheets",
                "https://www.googleapis.com/auth/presentations",
            ]
        );
        assert!(
            !personal.scope_string().contains("gmail.settings.basic"),
            "{}",
            personal.scope_string()
        );
        assert!(!personal.is_read_only());
        assert!(personal.is_narrowed() && personal.requires_every_scope());
        assert_eq!(personal.name(), "personal");
    }

    /// Why: only allow-listed names pass; a free-form scope must never reach
    /// the consent request.
    /// What: a misspelling, a different case, an empty value and a raw scope
    /// URL are each refused, and the error names the accepted preset.
    /// Test: this test.
    #[test]
    fn unknown_scope_preset_is_rejected() {
        for bad in [
            "read-only",
            "READONLY",
            "",
            "full",
            "Personal",
            "personal ",
            "https://www.googleapis.com/auth/drive",
        ] {
            let err = ScopePreset::parse(Some(bad)).unwrap_err().to_string();
            assert!(err.contains("unknown scope preset"), "{bad:?}: {err}");
            assert!(
                err.contains("readonly, readonly-calendar, personal"),
                "{bad:?}: {err}"
            );
        }
    }

    /// Why: no option must keep today's scope set exactly.
    /// What: `parse(None)` is `Full`, and `Full` requests `OAUTH_SCOPES`.
    /// Test: this test.
    #[test]
    fn absent_preset_is_the_full_default() {
        let preset = ScopePreset::parse(None).unwrap();
        assert_eq!(preset, ScopePreset::Full);
        assert_eq!(preset, ScopePreset::default());
        assert_eq!(preset.scope_string(), OAUTH_SCOPES.join(" "));
    }
}
