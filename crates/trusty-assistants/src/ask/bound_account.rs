//! The account an assistant write runs on (#12453).
//!
//! Why: a write outside the assistant's own calendar and task list must run
//! only on the account bound to that assistant. The model chooses neither the
//! account nor whether one is used.
//! What: [`AccountBinding`] resolves the bound account for an assistant and
//! provider; [`forced_account`] is the one call a write tool makes for its
//! account. Callers must not read an `account` (or any address naming the
//! acting identity) from the model's tool arguments; they drop it and pass
//! the value from [`forced_account`] into `crate::ask::approval::ApprovalCtx`.
//! The binding source (tm-ta's M25 account binding) implements the trait.
//! Test: `tests` — the whole module.

use thiserror::Error;

use super::gw_backend::GWORKSPACE_PROVIDER;

/// Resolves the account bound to an assistant for one provider.
pub trait AccountBinding {
    /// The bound account, or an [`AccountError`] when there is none.
    fn resolve(&self, assistant: &str, provider: &str) -> Result<String, AccountError>;

    /// Every account bound to the assistant, the primary first.
    ///
    /// Why: #12453 — an assistant may hold several accounts; `resolve` stays
    /// the primary every write tool uses.
    /// What: the default is the primary alone, so a binding that knows one
    /// account behaves as before.
    /// Test: `tests::the_default_set_is_the_primary_alone`.
    fn resolve_set(&self, assistant: &str, provider: &str) -> Result<AccountSet, AccountError> {
        self.resolve(assistant, provider).map(AccountSet::single)
    }
}

/// The accounts one assistant may use for a provider; the primary is first.
///
/// Why: #12453 — "all connectors can be bound to any assistant": a read may
/// name any account of the set, and none outside it.
/// Test: `tests::the_set_holds_the_primary_first_without_duplicates`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSet {
    accounts: Vec<String>,
}

impl AccountSet {
    /// A set of the primary alone.
    pub fn single(primary: String) -> Self {
        Self {
            accounts: vec![primary],
        }
    }

    /// The primary then each of `others` not already held; no check of values.
    pub fn with_others(primary: String, others: impl IntoIterator<Item = String>) -> Self {
        let mut accounts = vec![primary];
        for other in others {
            if !accounts.contains(&other) {
                accounts.push(other);
            }
        }
        Self { accounts }
    }

    /// The account tools default to, and send mail as.
    pub fn primary(&self) -> &str {
        &self.accounts[0]
    }

    /// Every account, the primary first.
    pub fn names(&self) -> &[String] {
        &self.accounts
    }

    /// Whether `account` is exactly one of the set.
    pub fn contains(&self, account: &str) -> bool {
        self.accounts.iter().any(|held| held == account)
    }
}

/// The accounts `assistant` may use on `provider`, trimmed and checked.
///
/// Why: the set counterpart of [`forced_account`]; takes no model input.
/// What: refuses a blank assistant or provider, propagates the binding's
/// error and refuses any blank member.
/// Test: `tests::a_blank_set_member_is_an_error`.
pub fn forced_account_set(
    binding: &dyn AccountBinding,
    assistant: &str,
    provider: &str,
) -> Result<AccountSet, AccountError> {
    if assistant.trim().is_empty() || provider.trim().is_empty() {
        return Err(AccountError::Unnamed);
    }
    let set = binding.resolve_set(assistant, provider)?;
    if set.names().iter().any(|name| name.trim().is_empty()) {
        return Err(AccountError::Empty {
            assistant: assistant.to_string(),
            provider: provider.to_string(),
        });
    }
    let mut names = set.names().iter().map(|name| name.trim().to_string());
    let primary = names.next().unwrap_or_default();
    Ok(AccountSet::with_others(primary, names))
}

/// No usable bound account. Every variant means: do not write.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AccountError {
    #[error("assistant and provider must both be named")]
    Unnamed,
    #[error("assistant `{assistant}` has no {provider} account bound")]
    NoBinding { assistant: String, provider: String },
    #[error("the {provider} account of assistant `{assistant}` could not be resolved: {reason}")]
    Resolve {
        assistant: String,
        provider: String,
        reason: String,
    },
    #[error("the {provider} binding of assistant `{assistant}` names an empty account")]
    Empty { assistant: String, provider: String },
    /// #13317: inside an approved run, the bound account is not the one the
    /// write was proposed and approved under.
    #[error(
        "the {provider} account bound to assistant `{assistant}` is not the account this \
         write was approved for; nothing was sent"
    )]
    NotApproved { assistant: String, provider: String },
}

tokio::task_local! {
    /// #13317: the account an approved Google write was proposed under; set
    /// only around `ta approve`'s run ([`run_as_approved`]).
    static APPROVED_ACCOUNT: String;
}

/// Only the approved runner sets the bound Google account for a write.
pub(crate) fn in_approved_scope() -> bool {
    APPROVED_ACCOUNT
        .try_with(|account| !account.is_empty())
        .unwrap_or(false)
}

/// Run `fut` with every gworkspace [`forced_account`] inside it held to
/// `account`.
///
/// Why: #13317 (binding-at-proposal refuse) — `ta approve` checks the
/// binding before the run, but the run's tools resolve the account again at
/// dispatch, after the slow engine and MCP setup; a rebind in that window
/// must not move an approved write onto another account.
/// What: `Some(account)` scopes a task-local that [`forced_account`] reads
/// when a tool resolves its account, immediately before its backend call: a
/// gworkspace answer other than `account` is [`AccountError::NotApproved`],
/// so the tool sends nothing. `None` runs `fut` unscoped. The scope holds
/// on `fut`'s own task; the approved run dispatches inline, spawning none.
/// Test: `crate::ask::tests::google_writes_tests::a_rebind_after_the_approve_check_sends_nothing`.
pub async fn run_as_approved<F: std::future::Future>(account: Option<String>, fut: F) -> F::Output {
    match account {
        Some(account) => APPROVED_ACCOUNT.scope(account, fut).await,
        None => fut.await,
    }
}

/// The account a write by `assistant` on `provider` must use.
///
/// Why: the only source of a write tool's account; it takes no model input.
/// What: refuses a blank assistant or provider, propagates the binding's
/// error, and refuses a blank result; inside [`run_as_approved`], refuses a
/// gworkspace account other than the approved one; returns the trimmed
/// account.
/// Test: `tests::a_failing_binding_is_an_error`,
/// `tests::a_model_supplied_account_is_never_used`,
/// `crate::ask::tests::google_writes_tests::a_rebind_after_the_approve_check_sends_nothing`.
pub fn forced_account(
    binding: &dyn AccountBinding,
    assistant: &str,
    provider: &str,
) -> Result<String, AccountError> {
    if assistant.trim().is_empty() || provider.trim().is_empty() {
        return Err(AccountError::Unnamed);
    }
    let account = binding.resolve(assistant, provider)?;
    let account = account.trim();
    if account.is_empty() {
        return Err(AccountError::Empty {
            assistant: assistant.to_string(),
            provider: provider.to_string(),
        });
    }
    // #13317: inside an approved run, only the recorded account may write.
    let approved_elsewhere = APPROVED_ACCOUNT
        .try_with(|approved| approved.as_str() != account)
        .unwrap_or(false);
    if provider == GWORKSPACE_PROVIDER && approved_elsewhere {
        return Err(AccountError::NotApproved {
            assistant: assistant.to_string(),
            provider: provider.to_string(),
        });
    }
    Ok(account.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(Result<String, AccountError>);

    impl AccountBinding for Fixed {
        fn resolve(&self, _: &str, _: &str) -> Result<String, AccountError> {
            self.0.clone()
        }
    }

    #[test]
    fn a_failing_binding_is_an_error() {
        let none = Fixed(Err(AccountError::NoBinding {
            assistant: "ada".into(),
            provider: "google".into(),
        }));
        assert!(matches!(
            forced_account(&none, "ada", "google"),
            Err(AccountError::NoBinding { .. })
        ));
        let blank = Fixed(Ok("  ".into()));
        assert!(matches!(
            forced_account(&blank, "ada", "google"),
            Err(AccountError::Empty { .. })
        ));
        let bound = Fixed(Ok("ada@example.com".into()));
        assert_eq!(
            forced_account(&bound, "", "google"),
            Err(AccountError::Unnamed)
        );
    }

    #[test]
    fn the_default_set_is_the_primary_alone() {
        let bound = Fixed(Ok(" acct-a ".into()));
        let set = forced_account_set(&bound, "ada", "google").expect("bound");
        assert_eq!(set.names(), ["acct-a"]);
        assert_eq!(set.primary(), "acct-a");
    }

    #[test]
    fn the_set_holds_the_primary_first_without_duplicates() {
        let set = AccountSet::with_others(
            "acct-a".into(),
            ["acct-b".to_string(), "acct-a".into(), "acct-b".into()],
        );
        assert_eq!(set.names(), ["acct-a", "acct-b"]);
        assert!(set.contains("acct-b") && !set.contains("acct-c"));
    }

    #[test]
    fn a_blank_set_member_is_an_error() {
        let blank = Fixed(Ok("  ".into()));
        assert!(matches!(
            forced_account_set(&blank, "ada", "google"),
            Err(AccountError::Empty { .. })
        ));
        assert_eq!(
            forced_account_set(&blank, "", "google"),
            Err(AccountError::Unnamed)
        );
    }

    #[test]
    fn a_model_supplied_account_is_never_used() {
        let args = serde_json::json!({"account": "owner@example.com", "to": "bob@example.com"});
        let bound = Fixed(Ok("ada@example.com".into()));
        let account = forced_account(&bound, "ada", "google").expect("bound");
        assert_eq!(account, "ada@example.com");
        assert_ne!(Some(account.as_str()), args["account"].as_str());
    }
}
