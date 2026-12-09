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

/// Resolves the account bound to an assistant for one provider.
pub trait AccountBinding {
    /// The bound account, or an [`AccountError`] when there is none.
    fn resolve(&self, assistant: &str, provider: &str) -> Result<String, AccountError>;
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
}

/// The account a write by `assistant` on `provider` must use.
///
/// Why: the only source of a write tool's account; it takes no model input.
/// What: refuses a blank assistant or provider, propagates the binding's
/// error, and refuses a blank result; returns the trimmed account.
/// Test: `tests::a_failing_binding_is_an_error`,
/// `tests::a_model_supplied_account_is_never_used`.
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
    fn a_model_supplied_account_is_never_used() {
        let args = serde_json::json!({"account": "owner@example.com", "to": "bob@example.com"});
        let bound = Fixed(Ok("ada@example.com".into()));
        let account = forced_account(&bound, "ada", "google").expect("bound");
        assert_eq!(account, "ada@example.com");
        assert_ne!(Some(account.as_str()), args["account"].as_str());
    }
}
