//! Each assistant's own channel accounts, and whether the owner has signed
//! each one in (#12453 M25).
//!
//! Why: M25 binds every assistant to its own accounts for channel events, and
//! M2.7 says one assistant never sees another assistant's data. Before this an
//! account identity was named only on a harness-wide listener, so nothing said
//! which assistant an account belonged to. The owner signs every account in by
//! hand: an assistant never asks for a credential, never stores one, and never
//! starts a sign-in.
//!
//! What: an optional `accounts` table in the assistant's existing
//! `<name>.channels.json`. Until the owner adds the table the file keeps its
//! legacy shape, a bare JSON array of bindings. With the table it is
//! `{"bindings": [...], "accounts": [...]}`; `parse_file` reads both and
//! `render_file` writes back the shape it was given. [`resolve_for_event`]
//! answers one account for a channel event out of the ASKING assistant's file
//! only. Every failure refuses: there is no global, default or first-found
//! identity, and a file with no table binds nothing. [`accounts_view`] reports
//! each bound account's state for the channel view, with no credential
//! reference and no value.
//!
//! Test: `crate::channels::accounts_tests` — the whole module.

// #12453 M25: account binding only. The poller that turns the owner's direct
// messages into event turns (M24) is the first caller of `resolve_for_event`.
use crate::operations::agent_channels::Binding;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// One provider account an assistant is bound to.
///
/// Why: the table row the owner writes by hand. `identity` is the account's
/// name: a gworkspace profile name, or the qualifier of a credential name.
/// What: `credential_ref` is a `trusty_common::credentials::CredentialRef`
/// name, never a value. Providers that sign in through a credential require it
/// as `<family-key>/<identity>`; gworkspace signs in through its own account
/// store and must not carry one. [`resolve_in`] enforces both.
/// Test: `a_credential_ref_naming_another_identity_is_refused`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountEntry {
    /// Provider id (`slack`, `telegram`, `gworkspace`).
    pub provider: String,
    /// The account's name within that provider.
    pub identity: String,
    /// Credential name this account signs in as; absent for gworkspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_ref: Option<String>,
    /// #12453: which calendars the calendar tools use; gworkspace rows only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calendar: Option<CalendarSettings>,
    /// #12453: the task list the task-list tool uses; gworkspace rows only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_list: Option<String>,
}

/// The calendar a bound gworkspace account's own calendar defaults to.
pub const DEFAULT_OWN_CALENDAR: &str = "primary";

/// The task list a bound gworkspace account's tasks default to: Google's
/// name for the account's default list.
pub const DEFAULT_TASK_LIST: &str = "@default";

/// Whether `id` can name a Google task list in a URL path: [`DEFAULT_TASK_LIST`]
/// or 1..=1024 of `[A-Za-z0-9_-]`.
///
/// Why: trusty-gworkspace puts the list id into the request path without
/// percent-encoding, so a `/`, `?` or `..` would change the request (#12453).
/// Test: `task_list_settings_are_refused_where_they_cannot_apply`.
pub fn is_task_list_id(id: &str) -> bool {
    id == DEFAULT_TASK_LIST
        || (!id.is_empty()
            && id.len() <= 1024
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
}

/// Calendar settings on a gworkspace accounts row (#12453).
///
/// Why: the calendar tools write only to the assistant's own calendar, and the
/// owner names it here by hand, in the file that already binds the account, so
/// no tool argument and no new config file can redirect a write.
/// What: `own` is the calendar the tools read and write; absent means
/// [`DEFAULT_OWN_CALENDAR`]. `owner` is one calendar the conflict tool may
/// also read, never write; absent means none.
/// Test: `calendar_settings_default_to_primary_and_no_owner_calendar`,
/// `calendar_settings_are_refused_where_they_cannot_apply`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CalendarSettings {
    /// The assistant's own calendar id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own: Option<String>,
    /// One owner calendar id the conflict tool reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

impl AccountEntry {
    /// The calendar this account's tools write to: the `own` setting, or
    /// [`DEFAULT_OWN_CALENDAR`]. Test: `calendar_settings_default_to_primary_and_no_owner_calendar`.
    pub fn own_calendar(&self) -> &str {
        self.calendar
            .as_ref()
            .and_then(|c| c.own.as_deref())
            .unwrap_or(DEFAULT_OWN_CALENDAR)
    }

    /// The one owner calendar the conflict tool may read, when the owner set
    /// one. Test: `calendar_settings_default_to_primary_and_no_owner_calendar`.
    pub fn owner_calendar(&self) -> Option<&str> {
        self.calendar.as_ref().and_then(|c| c.owner.as_deref())
    }

    /// The task list this account's task tool reads and writes: the
    /// `task_list` setting, or [`DEFAULT_TASK_LIST`].
    /// Test: `task_list_setting_defaults_to_the_default_list`.
    pub fn own_task_list(&self) -> &str {
        self.task_list.as_deref().unwrap_or(DEFAULT_TASK_LIST)
    }
}

/// Why an account was not resolved for a channel event.
///
/// Why: M24's poller must tell "the owner has not signed in" from "this
/// account is not yours" from "the file is broken", and must never read any of
/// them as "use some other account".
/// What: every variant refuses. No variant carries a credential reference or a
/// credential value; the text names the provider and identity at most.
/// Test: `crate::channels::accounts_tests` — the whole module.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AccountError {
    /// The assistant name is invalid or names no assistant on this host.
    #[error("`{0}` is not an assistant on this host")]
    UnknownAssistant(String),
    /// The channels file is absent or has no `accounts` table: nothing is bound.
    #[error("this assistant has no accounts table; the owner binds accounts by hand")]
    NoAccountsTable,
    /// The channels file exists and could not be read.
    #[error("the assistant's channels file could not be read")]
    Unreadable,
    /// The channels file is not a valid channels file.
    #[error("the assistant's channels file is malformed")]
    Malformed,
    /// The asking assistant's table does not bind this account.
    #[error("`{provider}` account `{identity}` is not bound to this assistant")]
    NotBound { provider: String, identity: String },
    /// The table binds this account more than once.
    #[error("`{provider}` account `{identity}` is bound more than once; keep one entry")]
    Ambiguous { provider: String, identity: String },
    /// #12453: the table binds no account for this provider.
    #[error("this assistant has no `{provider}` account; the owner binds one by hand")]
    NoAccountForProvider { provider: String },
    /// #12453: the table binds several accounts for this provider, so no one
    /// of them is THE account a tool may act as.
    #[error("this assistant binds more than one `{provider}` account; keep exactly one")]
    SeveralAccountsForProvider { provider: String },
    /// The entry cannot be acted on as written.
    #[error("`{provider}` account `{identity}` is misconfigured: {cause}")]
    InvalidEntry {
        provider: String,
        identity: String,
        cause: &'static str,
    },
    /// Bound, and the owner has not signed it in.
    #[error("sign-in needed: the owner signs in `{provider}` account `{identity}` by hand")]
    SignInNeeded { provider: String, identity: String },
    /// Bound, and the sign-in state could not be determined.
    #[error("`{provider}` account `{identity}` is unavailable: {cause}")]
    Unavailable {
        provider: String,
        identity: String,
        cause: &'static str,
    },
}

/// What a [`SignInProbe`] is asked to look up for one account.
///
/// Why: the probe is the only step that touches a store, so the account entry
/// is checked and narrowed to one of these before any store is read.
pub enum SignInCheck<'a> {
    /// A profile in the gworkspace account token store.
    AccountStore { identity: &'a str },
    /// A named credential in the credential authority.
    Credential {
        reference: &'a str,
        allowed: &'static [&'static str],
        env_prefix: &'static str,
    },
}

/// Answers whether an account is signed in, without returning any credential.
///
/// Why: resolution and the view share one answer, and tests need to prove that
/// a refused path never reaches a store.
/// What: `Ok(true)` signed in, `Ok(false)` not signed in, `Err(cause)` the
/// lookup failed. `cause` is fixed text; it never carries store output.
pub trait SignInProbe: Send + Sync {
    /// Look up `check`; see the trait doc for the three answers.
    fn signed_in(&self, check: &SignInCheck<'_>) -> Result<bool, &'static str>;
}

/// The probe over this host's real stores. Reads only; never signs in.
///
/// Test: `the_host_probe_never_reads_a_failed_store_as_signed_in`.
pub struct HostProbe;

/// Read the gworkspace user store strictly; a missing file holds no account.
///
/// Why: `TokenStorage::load` serves an unreadable or unparseable user store
/// as empty, which would show `sign_in_needed` for a store that cannot answer.
/// What: the parse `trusty-gworkspace` applies to the file, with every
/// failure an `Err` naming its cause.
/// Test: `the_host_probe_never_reads_a_failed_store_as_signed_in`.
fn check_account_store(path: &Path) -> Result<(), &'static str> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err("the account store could not be read"),
    };
    serde_json::from_str::<HashMap<String, trusty_gworkspace::api::auth::StoredToken>>(&raw)
        .map(|_| ())
        .map_err(|_| "the account store could not be parsed")
}

impl SignInProbe for HostProbe {
    fn signed_in(&self, check: &SignInCheck<'_>) -> Result<bool, &'static str> {
        match check {
            SignInCheck::AccountStore { identity } => {
                // #12453: the user-store path `TokenStorage::new` reads.
                let user_store = dirs::home_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join(".gworkspace-mcp")
                    .join("tokens.json");
                check_account_store(&user_store)?;
                let accounts = trusty_gworkspace::api::auth::TokenStorage::new()
                    .list_accounts()
                    .map_err(|_| "the account store could not be read")?;
                Ok(accounts
                    .iter()
                    .any(|(name, _, _)| name.as_str() == *identity))
            }
            SignInCheck::Credential {
                reference,
                allowed,
                env_prefix,
            } => super::credentials::credential_present(reference, allowed, env_prefix)
                .map_err(|_| "the credential store could not answer for this account"),
        }
    }
}

/// One channels file: its bindings, and its accounts table when it has one.
pub(crate) struct ChannelsFile {
    /// The channel bindings, exactly as the legacy array held them.
    pub bindings: Vec<Binding>,
    /// `None` when the file has no `accounts` table.
    pub accounts: Option<Vec<AccountEntry>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TabledIn {
    #[serde(default)]
    bindings: Vec<Binding>,
    #[serde(default)]
    accounts: Option<Vec<AccountEntry>>,
}

#[derive(Serialize)]
struct TabledOut<'a> {
    bindings: &'a [Binding],
    accounts: &'a [AccountEntry],
}

/// Parse a channels file in either shape.
///
/// Why: an existing file is a bare array and must load unchanged; a file the
/// owner added accounts to is an object.
/// What: an array is the bindings with no accounts table. An object must hold
/// only `bindings` and `accounts`. Anything else, a duplicated key included,
/// is an error, never an empty file.
/// Test: `a_legacy_array_file_loads_with_no_accounts_table`,
/// `a_tabled_file_round_trips_its_accounts`,
/// `a_duplicated_key_is_a_parse_error`.
pub(crate) fn parse_file(raw: &str) -> Result<ChannelsFile, serde_json::Error> {
    // #12453: typed parse from the text; a `Value` pass collapses a duplicate key.
    if raw.trim_start().starts_with('[') {
        return Ok(ChannelsFile {
            bindings: serde_json::from_str(raw)?,
            accounts: None,
        });
    }
    let tabled: TabledIn = serde_json::from_str(raw)?;
    Ok(ChannelsFile {
        bindings: tabled.bindings,
        accounts: tabled.accounts,
    })
}

/// Render a channels file: the legacy array when there is no accounts table,
/// the object shape when there is one.
///
/// Why: a bindings save must carry the owner's accounts table through, and must
/// leave a file without one byte-for-byte in its old shape.
/// Test: `a_tabled_file_round_trips_its_accounts`.
pub(crate) fn render_file(
    bindings: &[Binding],
    accounts: Option<&[AccountEntry]>,
) -> Result<Vec<u8>, serde_json::Error> {
    match accounts {
        None => serde_json::to_vec_pretty(bindings),
        Some(accounts) => serde_json::to_vec_pretty(&TabledOut { bindings, accounts }),
    }
}

/// Narrow an entry to the one lookup it needs, or refuse it.
///
/// Why: fail closed. Every rule here refuses before any store is read: an
/// unknown provider, a missing or foreign credential reference, or one that
/// names a different identity than the row does.
fn sign_in_check(entry: &AccountEntry) -> Result<SignInCheck<'_>, AccountError> {
    let invalid = |cause: &'static str| AccountError::InvalidEntry {
        provider: entry.provider.clone(),
        identity: entry.identity.clone(),
        cause,
    };
    if entry.identity.trim().is_empty() {
        return Err(invalid("identity is empty"));
    }
    let Some(adapter) = super::adapter(super::adapter_id(&entry.provider)) else {
        return Err(invalid(
            "no channel adapter in this build serves this provider",
        ));
    };
    if adapter.provider() == "gworkspace" {
        // #12453: a blank calendar id would reach the service's `primary` default.
        if let Some(settings) = &entry.calendar {
            let ids = [settings.own.as_deref(), settings.owner.as_deref()];
            if ids.iter().flatten().any(|id| id.trim().is_empty()) {
                return Err(invalid("a calendar id is empty"));
            }
            if settings.owner.is_some() && settings.owner.as_deref() == Some(entry.own_calendar()) {
                return Err(invalid(
                    "the owner calendar must differ from the own calendar",
                ));
            }
        }
        // #12453: a blank or path-shaped list id would reach another list.
        if let Some(list) = entry.task_list.as_deref() {
            if list.trim().is_empty() {
                return Err(invalid("the task list id is empty"));
            }
            if !is_task_list_id(list) {
                return Err(invalid("the task list id is not a task list id"));
            }
        }
        return match entry.credential_ref {
            None => Ok(SignInCheck::AccountStore {
                identity: &entry.identity,
            }),
            Some(_) => Err(invalid(
                "this provider signs in through its account store; remove credential_ref",
            )),
        };
    }
    if entry.calendar.is_some() {
        return Err(invalid(
            "calendar settings apply only to a gworkspace account",
        ));
    }
    if entry.task_list.is_some() {
        return Err(invalid(
            "a task list setting applies only to a gworkspace account",
        ));
    }
    let allowed = adapter.credential_providers();
    if allowed.is_empty() {
        return Err(invalid("this provider has no account sign-in"));
    }
    let Some(reference) = entry.credential_ref.as_deref() else {
        return Err(invalid("credential_ref is required for this provider"));
    };
    let env_prefix = adapter.credential_env_prefix();
    if super::validate_credential_ref(reference, allowed, env_prefix).is_err() {
        return Err(invalid(
            "credential_ref is not a credential this provider may use",
        ));
    }
    // #12453: the reference must name this row's identity, so a row cannot
    // relabel another account's credential as its own.
    if reference.split_once('/').map(|(_, qualifier)| qualifier) != Some(entry.identity.as_str()) {
        return Err(invalid(
            "credential_ref must name this identity as <key>/<identity>",
        ));
    }
    Ok(SignInCheck::Credential {
        reference,
        allowed,
        env_prefix,
    })
}

/// Check one entry and ask the probe whether it is signed in.
fn check_entry(entry: &AccountEntry, probe: &dyn SignInProbe) -> Result<(), AccountError> {
    let check = sign_in_check(entry)?;
    match probe.signed_in(&check) {
        Ok(true) => Ok(()),
        Ok(false) => Err(AccountError::SignInNeeded {
            provider: entry.provider.clone(),
            identity: entry.identity.clone(),
        }),
        Err(cause) => Err(AccountError::Unavailable {
            provider: entry.provider.clone(),
            identity: entry.identity.clone(),
            cause,
        }),
    }
}

/// Resolve one account out of one assistant's accounts table.
///
/// Why: M25's refusal rule, separated from file I/O so it is testable alone.
/// What: no table refuses (`NoAccountsTable`); an identity the table does not
/// bind refuses (`NotBound`) before any store is read; a doubly bound one
/// refuses (`Ambiguous`). A bound entry is then checked and probed: not signed
/// in is `SignInNeeded`, a failed lookup is `Unavailable`. Success returns the
/// entry — a credential NAME the caller resolves at use, never a value.
/// Test: `an_identity_bound_only_to_another_assistant_is_refused_unprobed`,
/// `two_assistants_each_resolve_only_their_own_account`,
/// `a_bound_account_not_signed_in_needs_sign_in`,
/// `a_file_with_no_accounts_table_binds_nothing`.
pub fn resolve_in(
    accounts: Option<&[AccountEntry]>,
    provider: &str,
    identity: &str,
    probe: &dyn SignInProbe,
) -> Result<AccountEntry, AccountError> {
    let Some(accounts) = accounts else {
        return Err(AccountError::NoAccountsTable);
    };
    let mut matches = accounts
        .iter()
        .filter(|entry| entry.provider == provider && entry.identity == identity);
    let Some(entry) = matches.next() else {
        return Err(AccountError::NotBound {
            provider: provider.to_string(),
            identity: identity.to_string(),
        });
    };
    if matches.next().is_some() {
        return Err(AccountError::Ambiguous {
            provider: provider.to_string(),
            identity: identity.to_string(),
        });
    }
    check_entry(entry, probe)?;
    Ok(entry.clone())
}

/// One assistant's accounts table, read from its own channels file only.
///
/// What: a missing file is no table; an unreadable or unparseable one is an
/// error, never "no table".
async fn load_accounts(
    dirs: &[PathBuf],
    assistant: &str,
) -> Result<Option<Vec<AccountEntry>>, AccountError> {
    let unknown = || AccountError::UnknownAssistant(assistant.to_string());
    if !crate::operations::agent_names::is_valid_agent_name(assistant) {
        return Err(unknown());
    }
    let (manifest, _) =
        crate::operations::agent_paths::resolve_agent_paths(dirs, assistant).ok_or_else(unknown)?;
    let raw = match tokio::fs::read_to_string(manifest.with_extension("channels.json")).await {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(AccountError::Unreadable),
    };
    parse_file(&raw)
        .map(|file| file.accounts)
        .map_err(|_| AccountError::Malformed)
}

/// Resolve the account a channel event for `assistant` may act as.
///
/// Why: the entry point M24's poller calls before it touches any account.
/// What: reads `assistant`'s own channels file and nothing else, then applies
/// [`resolve_in`]. It never prompts, never signs in, and never holds a
/// credential value.
/// Test: `an_identity_bound_only_to_another_assistant_is_refused_unprobed`,
/// `an_unreadable_or_malformed_file_refuses`,
/// `a_path_shaped_assistant_name_cannot_read_another_file`.
pub async fn resolve_for_event(
    dirs: &[PathBuf],
    assistant: &str,
    provider: &str,
    identity: &str,
    probe: &dyn SignInProbe,
) -> Result<AccountEntry, AccountError> {
    let accounts = load_accounts(dirs, assistant).await?;
    resolve_in(accounts.as_deref(), provider, identity, probe)
}

/// THE one account of `provider` an assistant's table binds, signed in.
///
/// Why: #12453 — a tool acts as the assistant's own account and nothing else,
/// and it has no identity to ask for; the table must name exactly one.
/// What: zero rows for `provider` is `NoAccountForProvider`, two or more is
/// `SeveralAccountsForProvider`, both before any store is read. The one row
/// then goes through [`resolve_in`], so every refusal there applies. There
/// is no default: no environment variable and no default profile.
/// Test: `the_bound_account_is_the_one_row_for_the_provider`,
/// `no_row_or_several_rows_for_the_provider_refuse_unprobed`,
/// `the_bound_account_refuses_when_not_signed_in_or_unavailable`.
pub fn bound_in(
    accounts: Option<&[AccountEntry]>,
    provider: &str,
    probe: &dyn SignInProbe,
) -> Result<AccountEntry, AccountError> {
    let Some(rows) = accounts else {
        return Err(AccountError::NoAccountsTable);
    };
    let mut matches = rows.iter().filter(|entry| entry.provider == provider);
    let Some(entry) = matches.next() else {
        return Err(AccountError::NoAccountForProvider {
            provider: provider.to_string(),
        });
    };
    if matches.next().is_some() {
        return Err(AccountError::SeveralAccountsForProvider {
            provider: provider.to_string(),
        });
    }
    resolve_in(Some(rows), provider, &entry.identity, probe)
}

/// [`bound_in`] over `assistant`'s own channels file, read fresh each call.
///
/// What: an unknown assistant, an unreadable or malformed file, and a missing
/// table all refuse with their own [`AccountError`].
/// Test: `the_bound_account_reads_only_the_asking_assistants_file`,
/// `an_unreadable_or_malformed_file_refuses`.
pub async fn bound_account(
    dirs: &[PathBuf],
    assistant: &str,
    provider: &str,
    probe: &dyn SignInProbe,
) -> Result<AccountEntry, AccountError> {
    let accounts = load_accounts(dirs, assistant).await?;
    bound_in(accounts.as_deref(), provider, probe)
}

/// Each bound account's state, for the assistant's channel view.
///
/// Why: M3.1 — an account that cannot be used must say why. The owner reads
/// this to know which accounts to sign in.
/// What: one object per table row: `provider`, `identity`, `state`
/// (`signed_in`, `sign_in_needed` or `unavailable`) and `cause` (null when
/// signed in). No credential reference and no value is rendered. No table
/// renders an empty list.
/// Test: `the_view_reports_each_state_and_never_a_credential`,
/// `the_view_reports_a_doubly_bound_identity_unavailable`.
pub fn accounts_view(accounts: Option<&[AccountEntry]>, probe: &dyn SignInProbe) -> Value {
    let Some(accounts) = accounts else {
        return json!([]);
    };
    let rows: Vec<Value> = accounts
        .iter()
        .map(|entry| {
            let bound = accounts
                .iter()
                .filter(|other| other.provider == entry.provider && other.identity == entry.identity)
                .count();
            let outcome = if bound > 1 {
                Err(AccountError::Ambiguous {
                    provider: entry.provider.clone(),
                    identity: entry.identity.clone(),
                })
            } else {
                check_entry(entry, probe)
            };
            let (state, cause) = match outcome {
                Ok(()) => ("signed_in", None),
                Err(e @ AccountError::SignInNeeded { .. }) => ("sign_in_needed", Some(e.to_string())),
                Err(e) => ("unavailable", Some(e.to_string())),
            };
            json!({"provider": entry.provider, "identity": entry.identity, "state": state, "cause": cause})
        })
        .collect();
    Value::Array(rows)
}

#[cfg(test)]
#[path = "accounts_tests.rs"]
mod accounts_tests;
