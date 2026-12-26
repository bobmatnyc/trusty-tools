//! Which account a check may read (#12800).
//!
//! Why: the account list of a home is its chat list, and an owner may let one
//! assistant's chat look into another assistant's mailbox. A check runs with
//! nobody watching, so it must never report another assistant's mail, whatever
//! the chat list says.
//! What: [`allowed`] is the one rule, used at save and at every run, before
//! any mail call. A home with a primary `[gworkspace] account` may check that
//! account only. A home with only `accounts` may check a listed one, unless it
//! is the primary of another home or another home's settings cannot be read.
//! That one home has checks on one account only is held by
//! [`super::store::PlanStore::add_check`] and `super::check_tick`.
//! Test: `super::tests::check_cli_tests::a_check_may_read_only_an_account_of_its_own_assistant`,
//! `super::tests::check_tick_tests::a_check_never_reads_an_account_that_is_not_its_own`.

use super::tick::homes_under;
use crate::assistants::AssistantHome;
use crate::channels::accounts::ConfigAccountBinding;

/// Whether a check of `home` may read `account`, or why not.
///
/// What: see the module doc. Settings files only; no sign-in is looked up. A
/// refusal never names an account other than the one asked for.
pub(super) fn allowed(home: &AssistantHome, account: &str) -> Result<(), String> {
    let table = ConfigAccountBinding::for_home(home)
        .table()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    if let Some(primary) = &table.account {
        return match !account.is_empty() && primary.trim() == account {
            true => Ok(()),
            false => Err(format!(
                "`{account}` is not this assistant's main mail account, the only one its \
                 checks may read"
            )),
        };
    }
    let mut listed = table.accounts.iter().flatten();
    if account.is_empty() || !listed.any(|a| a.trim() == account) {
        return Err(format!(
            "`{account}` is not one of this assistant's mail accounts"
        ));
    }
    let unread = "the settings of the other assistants could not be read, so nothing says \
                  whose account this is";
    let root = home.path().parent().ok_or(unread)?;
    for other in homes_under(root).map_err(|_| unread)? {
        if other.id() == home.id() {
            continue;
        }
        let Ok(table) = ConfigAccountBinding::for_home(&other).table() else {
            return Err(format!(
                "the settings of assistant `{}` could not be read, so nothing says whether \
                 `{account}` is its account",
                other.id()
            ));
        };
        let primary = table.and_then(|t| t.account);
        if primary.is_some_and(|p| p.trim().eq_ignore_ascii_case(account)) {
            return Err(format!(
                "`{account}` is the main mail account of assistant `{}`",
                other.id()
            ));
        }
    }
    Ok(())
}

/// [`allowed`], and `account` is signed in. No other account is looked up.
/// Test: `super::tests::check_tick_tests::a_listed_account_that_is_signed_out_is_refused`.
pub(super) fn usable(
    home: &AssistantHome,
    binding: &ConfigAccountBinding,
    account: &str,
) -> Result<(), String> {
    allowed(home, account)?;
    binding
        .require_signed_in(account)
        .map_err(|e| e.to_string())
}
