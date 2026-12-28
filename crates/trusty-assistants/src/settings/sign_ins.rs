//! `ta settings sign-ins get`: each bound account's sign-in state (#14063).
//!
//! Why: the native app lists the accounts an instance acts as and whether
//! the owner has signed each one in.
//! What: [`view`] reads the channel view (`operations::agent_channels::read`,
//! the instance's own channels file and its accounts table) and serves its
//! `accounts` list: `provider`, `identity`, `state` and `cause`, never a
//! credential. [`from_channel_view`] is the mapping, apart for tests.
//! Test: `super::tests::sign_ins_tests`.

use serde_json::{Value, json};

use super::SettingsError;
use crate::assistants::AssistantInstanceId;

/// `{instance, accounts}` for `id`.
///
/// # Errors
///
/// As [`from_channel_view`].
pub async fn view(id: &AssistantInstanceId) -> Result<Value, SettingsError> {
    let read = crate::operations::agent_channels::read(id.as_str())
        .await
        .map_err(|(status, body)| (status.as_u16(), body.0));
    from_channel_view(id, read)
}

/// The sign-in answer for `id` from one channel-view read.
///
/// What: `Ok` serves the view's `accounts` array unchanged. A `404` is
/// [`SettingsError::NotFound`]; any other error, and a view with no
/// `accounts` array, is [`SettingsError::Failed`], never an empty list.
/// Test: `super::tests::sign_ins_tests::the_accounts_list_passes_through`,
/// `super::tests::sign_ins_tests::an_unknown_agent_is_not_found`,
/// `super::tests::sign_ins_tests::a_failed_read_is_a_failure_not_an_empty_list`.
pub(crate) fn from_channel_view(
    id: &AssistantInstanceId,
    read: Result<Value, (u16, Value)>,
) -> Result<Value, SettingsError> {
    let view = match read {
        Ok(view) => view,
        Err((404, _)) => {
            return Err(SettingsError::NotFound(format!(
                "assistant `{id}` has no agent, so it has no sign-ins"
            )));
        }
        Err((status, body)) => {
            let reason = body
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("no reason given");
            return Err(SettingsError::Failed(format!(
                "the channel view for `{id}` failed ({status}): {reason}"
            )));
        }
    };
    let accounts = view
        .get("accounts")
        .filter(|a| a.is_array())
        .cloned()
        .ok_or_else(|| {
            SettingsError::Failed(format!("the channel view for `{id}` has no accounts list"))
        })?;
    Ok(json!({ "instance": id.as_str(), "accounts": accounts }))
}
