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
use crate::ask::bound_account::{AccountBinding, AccountError as BindingError, AccountSet};
use crate::ask::gw_backend::GWORKSPACE_PROVIDER as GWORKSPACE;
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
        return match entry.credential_ref {
            None => Ok(SignInCheck::AccountStore {
                identity: &entry.identity,
            }),
            Some(_) => Err(invalid(
                "this provider signs in through its account store; remove credential_ref",
            )),
        };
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

/// The calendar an assistant's own calendar defaults to.
pub const DEFAULT_OWN_CALENDAR: &str = "primary";

/// The task list an assistant's tasks default to: Google's default list.
pub const DEFAULT_TASK_LIST: &str = "@default";

/// Whether `id` can name a Google calendar in a URL path: `primary` or
/// 1..=1024 of `[A-Za-z0-9@._-]`.
///
/// Why: trusty-gworkspace puts the calendar id into the write paths without
/// percent-encoding, so a `#`, `?` or `/` would send a write elsewhere (#12453).
/// Test: `bad_gworkspace_settings_refuse_with_a_cause`.
pub fn is_calendar_id(id: &str) -> bool {
    id == DEFAULT_OWN_CALENDAR
        || (!id.is_empty()
            && id.len() <= 1024
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'.' | b'_' | b'-')))
}

/// Whether `id` can name a Google task list in a URL path: [`DEFAULT_TASK_LIST`]
/// or 1..=1024 of `[A-Za-z0-9_-]`.
///
/// Why: trusty-gworkspace puts the list id into the request path without
/// percent-encoding, so a `/`, `?` or `..` would change the request (#12453).
/// Test: `bad_gworkspace_settings_refuse_with_a_cause`.
pub fn is_task_list_id(id: &str) -> bool {
    id == DEFAULT_TASK_LIST
        || (!id.is_empty()
            && id.len() <= 1024
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
}

/// The `[gworkspace]` table of an assistant home's `config.toml` (#12453).
///
/// Why: the owner binds an assistant to a gworkspace-mcp connector profile in
/// the assistant's own config, the way `[memory]` binds its palace; no tool
/// argument and no other file can name the account or the calendars.
/// What: `account` is the connector profile name. `calendar` (default
/// [`DEFAULT_OWN_CALENDAR`]) is the calendar the tools read and write,
/// `owner_calendar` (default none) the one calendar the conflict tool also
/// reads, and `task_list` (default [`DEFAULT_TASK_LIST`]) the task list.
/// Test: `a_config_account_resolves_through_forced_account`,
/// `gworkspace_settings_default_and_validate`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct GworkspaceConfig {
    /// The connector profile this assistant acts as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// #12453: more connector profiles the assistant may read as. `account`
    /// stays the primary; the effective set is `accounts` plus `account`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounts: Option<Vec<String>>,
    /// The assistant's own calendar id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calendar: Option<String>,
    /// One owner calendar id the conflict tool reads, never writes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_calendar: Option<String>,
    /// The assistant's own task list id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_list: Option<String>,
}

/// The calendar and task-list ids of a `[gworkspace]` table, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GworkspaceSettings {
    /// The own calendar id.
    pub calendar: String,
    /// The owner calendar id, when the owner set one.
    pub owner_calendar: Option<String>,
    /// The own task list id.
    pub task_list: String,
}

impl GworkspaceConfig {
    /// The checked ids, defaults applied, or the cause they cannot be used.
    ///
    /// Why: #12453 — a blank id would reach the service's own default, and a
    /// badly shaped one another resource; both refuse before any call.
    /// What: each set id must pass its shape check; the own and owner
    /// calendars must differ after trim and ASCII lowercase.
    /// Test: `gworkspace_settings_default_and_validate`,
    /// `bad_gworkspace_settings_refuse_with_a_cause`.
    pub fn settings(&self) -> Result<GworkspaceSettings, &'static str> {
        let calendar = match self.calendar.as_deref() {
            None => DEFAULT_OWN_CALENDAR,
            Some(id) if id.trim().is_empty() => return Err("the calendar id is empty"),
            Some(id) if !is_calendar_id(id) => return Err("the calendar id is not a calendar id"),
            Some(id) => id,
        };
        let owner_calendar = match self.owner_calendar.as_deref() {
            None => None,
            Some(id) if id.trim().is_empty() => return Err("the owner calendar id is empty"),
            Some(id) if !is_calendar_id(id) => {
                return Err("the owner calendar id is not a calendar id");
            }
            Some(id) => Some(id),
        };
        let fold = |id: &str| id.trim().to_ascii_lowercase();
        if owner_calendar.is_some_and(|owner| fold(owner) == fold(calendar)) {
            return Err("the owner calendar must differ from the own calendar");
        }
        let task_list = match self.task_list.as_deref() {
            None => DEFAULT_TASK_LIST,
            Some(id) if id.trim().is_empty() => return Err("the task list id is empty"),
            Some(id) if !is_task_list_id(id) => {
                return Err("the task list id is not a task list id");
            }
            Some(id) => id,
        };
        Ok(GworkspaceSettings {
            calendar: calendar.to_string(),
            owner_calendar: owner_calendar.map(str::to_string),
            task_list: task_list.to_string(),
        })
    }
}

/// The gworkspace account binding of one assistant home's `config.toml`.
///
/// Why: #12453 — the one account lookup of the crate. Every tool takes its
/// account through `crate::ask::bound_account::forced_account` over this.
/// What: [`AccountBinding::resolve`] answers the `[gworkspace] account`
/// profile of this home, read fresh each call, only for this home's own
/// assistant id and the `gworkspace` provider, and only when the connector's
/// token store holds it signed in. There is no fallback: no channels file,
/// no environment variable, no default profile. Two homes may name one
/// profile.
/// Test: `a_config_account_resolves_through_forced_account`,
/// `an_unbound_or_signed_out_config_account_refuses`,
/// `another_assistant_or_provider_is_refused`,
/// `the_channels_accounts_table_is_ignored_for_tool_binding`,
/// `two_assistants_may_name_one_profile`.
pub struct ConfigAccountBinding {
    home: crate::assistants::AssistantHome,
    probe: std::sync::Arc<dyn SignInProbe>,
}

/// The refusal for `assistant` and `provider` with a fixed `reason`.
fn binding_refusal(assistant: &str, provider: &str, reason: String) -> BindingError {
    BindingError::Resolve {
        assistant: assistant.to_string(),
        provider: provider.to_string(),
        reason,
    }
}

impl ConfigAccountBinding {
    /// The live binding for `home`, over this host's token store.
    pub fn for_home(home: &crate::assistants::AssistantHome) -> Self {
        Self::with_probe(home, std::sync::Arc::new(HostProbe))
    }

    /// A binding over an explicit sign-in probe (the test seam).
    pub fn with_probe(
        home: &crate::assistants::AssistantHome,
        probe: std::sync::Arc<dyn SignInProbe>,
    ) -> Self {
        Self {
            home: home.clone(),
            probe,
        }
    }

    /// The assistant id this binding answers for.
    pub fn assistant(&self) -> &str {
        self.home.id().as_str()
    }

    /// This home's `[gworkspace]` table; a missing file or table is `None`.
    fn table(&self) -> Result<Option<GworkspaceConfig>, BindingError> {
        let refuse = |reason: &str| binding_refusal(self.assistant(), GWORKSPACE, reason.into());
        let raw = match std::fs::read_to_string(self.home.config_path()) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(refuse("the assistant's config.toml could not be read")),
        };
        toml::from_str::<crate::assistants::AssistantHomeConfig>(&raw)
            .map(|config| config.gworkspace)
            .map_err(|_| refuse("the assistant's config.toml is malformed"))
    }

    /// Whether this home's `[gworkspace]` table lists `account`, as the
    /// primary or in `accounts`; refused with the reason when it does not.
    ///
    /// Why: #12800 — a check reads exactly the account its own setting names,
    /// and only while the owner lists that account for the assistant.
    /// What: reads `config.toml` only; no sign-in is looked up. The refusal
    /// names the account asked for, never the listed ones.
    /// Test: `crate::plan::tests::check_tick_tests::an_account_no_longer_listed_is_refused_with_no_mail_call`.
    pub fn require_listed(&self, account: &str) -> Result<(), BindingError> {
        let table = self.table()?.unwrap_or_default();
        let mut listed = table.account.iter().chain(table.accounts.iter().flatten());
        if !account.trim().is_empty() && listed.any(|a| a.trim() == account) {
            return Ok(());
        }
        let reason = format!("`{account}` is not one of this assistant's mail accounts");
        Err(binding_refusal(self.assistant(), GWORKSPACE, reason))
    }

    /// [`Self::require_listed`], and `account` is signed in. No other account
    /// of the home is looked up (#12800).
    /// Test: `crate::plan::tests::check_tick_tests::a_listed_account_that_is_signed_out_is_refused`.
    pub fn require_usable(&self, account: &str) -> Result<(), BindingError> {
        self.require_listed(account)?;
        let entry = AccountEntry {
            provider: GWORKSPACE.to_string(),
            identity: account.to_string(),
            credential_ref: None,
        };
        check_entry(&entry, self.probe.as_ref())
            .map_err(|e| binding_refusal(self.assistant(), GWORKSPACE, e.to_string()))
    }

    /// The checked calendar and task-list ids of this home's `[gworkspace]`
    /// table, defaults applied; a bad id refuses with its cause.
    /// Test: `bad_gworkspace_settings_refuse_with_a_cause`.
    pub fn settings(&self) -> Result<GworkspaceSettings, BindingError> {
        self.table()?
            .unwrap_or_default()
            .settings()
            .map_err(|cause| binding_refusal(self.assistant(), GWORKSPACE, cause.into()))
    }
}

impl AccountBinding for ConfigAccountBinding {
    fn resolve(&self, assistant: &str, provider: &str) -> Result<String, BindingError> {
        let unbound = || BindingError::NoBinding {
            assistant: assistant.to_string(),
            provider: provider.to_string(),
        };
        // #12453: this home answers for its own assistant and gworkspace only.
        if assistant != self.assistant() || provider != GWORKSPACE {
            return Err(unbound());
        }
        let Some(account) = self.table()?.and_then(|table| table.account) else {
            return Err(unbound());
        };
        let account = account.trim();
        if account.is_empty() {
            return Err(BindingError::Empty {
                assistant: assistant.to_string(),
                provider: provider.to_string(),
            });
        }
        // #12453: the existing signed-in check against the connector's store.
        let entry = AccountEntry {
            provider: GWORKSPACE.to_string(),
            identity: account.to_string(),
            credential_ref: None,
        };
        check_entry(&entry, self.probe.as_ref())
            .map_err(|e| binding_refusal(assistant, provider, e.to_string()))?;
        Ok(account.to_string())
    }

    /// The primary plus every `[gworkspace] accounts` entry, each signed in.
    ///
    /// Why: #12453 (owner ruling) — any assistant may hold several accounts.
    /// What: the primary resolves as in [`Self::resolve`]. Without
    /// `accounts` the set is the primary alone. `accounts` needs `account`
    /// (the primary), may not be empty, and each entry must be non-blank and
    /// signed in; any failure refuses the whole set, naming the key. No
    /// entry is skipped and none falls back to another account.
    /// Test: `a_gworkspace_accounts_set_resolves_with_the_primary_first`,
    /// `a_bad_gworkspace_accounts_set_refuses_naming_the_key`.
    fn resolve_set(&self, assistant: &str, provider: &str) -> Result<AccountSet, BindingError> {
        let refuse = |reason: &str| binding_refusal(assistant, provider, reason.into());
        let extra = if assistant == self.assistant() && provider == GWORKSPACE {
            self.table()?.and_then(|table| table.accounts)
        } else {
            None
        };
        let Some(extra) = extra else {
            return self.resolve(assistant, provider).map(AccountSet::single);
        };
        // #12453: `accounts` without a primary has no default; refuse.
        let primary = match self.resolve(assistant, provider) {
            Err(BindingError::NoBinding { .. }) => {
                return Err(refuse("`gworkspace.accounts` needs `gworkspace.account`"));
            }
            other => other?,
        };
        if extra.is_empty() {
            return Err(refuse("`gworkspace.accounts` is empty"));
        }
        let mut others = Vec::with_capacity(extra.len());
        for identity in extra {
            let identity = identity.trim();
            if identity.is_empty() {
                return Err(refuse("`gworkspace.accounts` holds an empty name"));
            }
            let entry = AccountEntry {
                provider: GWORKSPACE.to_string(),
                identity: identity.to_string(),
                credential_ref: None,
            };
            check_entry(&entry, self.probe.as_ref())
                .map_err(|e| refuse(&format!("`gworkspace.accounts`: {e}")))?;
            others.push(identity.to_string());
        }
        Ok(AccountSet::with_others(primary, others))
    }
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
