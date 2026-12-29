//! The destination check of `secrets.grant` and `secrets.resolve` (#14196).
//!
//! Why: #14196 — the secrets server checks the site before it
//! reads a key, so the browser tool that asks for the value cannot be the
//! only judge of where it goes.
//! What: [`require_listed`] reads `secrets.header_sites` from the account's
//! own machine config on every call, so an edit counts at the next grant or
//! resolve. The project is the one the server resolved from the grant.
//! Test: `header_sites_tests.rs` beside `wire_tests.rs`.

use super::errors::ErrorKind;
use super::gate::Gate;
use super::project::ProjectContext;
use super::router::{State, account_machine};
use crate::api::{SecretKey, SiteOrigin};
use crate::store::timeout_note;

/// The refusal of a destination for a project that does not use its default
/// vaults and backend; it names neither.
const NOT_DEFAULT: &str =
    "header sites are not available for a project with its own vault or backend setting";

/// Refuse unless every one of `keys` lists `destination` for `project`, and
/// `project` uses its default vaults and backend.
///
/// What: with no destination, nothing is checked. Otherwise the file is
/// [`State::file_consent_config`], the account's own one, never the file
/// `--machine-config` or `$HOME` names; missing, unreadable or malformed, it
/// lists nothing. The first unlisted key is named in the audit record and in
/// the reply, with the origin; the reply also names the file. Header sites
/// work only for a project that uses its default vaults
/// ([`ProjectContext::uses_default_vaults`]) and backend
/// ([`ProjectContext::uses_default_backend`]); a project setting that cannot
/// be read is already refused by [`ProjectContext::resolve`]. Opens no backend
/// and reads no value.
///
/// # Errors
///
/// [`ErrorKind::SiteNotListed`].
///
/// Test: `header_site_unlisted_origin_is_refused_before_any_backend_opens`,
/// `header_site_refusal_names_the_file_the_server_read`,
/// `header_site_missing_or_malformed_list_refuses`,
/// `header_site_one_unlisted_key_refuses_the_whole_grant`,
/// `header_site_list_edit_counts_without_a_restart`,
/// `header_site_list_is_read_from_the_account_file_only`,
/// `header_site_grant_needs_the_default_vaults_and_backend`,
/// `header_site_resolve_needs_the_default_vaults_and_backend`,
/// `header_site_unreadable_settings_refuse`.
pub(super) fn require_listed<'k>(
    state: &State,
    gate: &mut Gate<'_>,
    project: &ProjectContext,
    keys: impl IntoIterator<Item = &'k SecretKey>,
    destination: Option<&SiteOrigin>,
) -> Result<(), ErrorKind> {
    let Some(origin) = destination else {
        return Ok(());
    };
    let path = state.file_consent_config.as_deref();
    let account = account_machine(path).unwrap_or_default();
    let identity = project.identity();
    for key in keys {
        if !account.header_sites.allows(identity, key, origin) {
            gate.key(key);
            // #14196: the file this check read, not its usual place.
            let file = match path {
                Some(path) => format!("the machine config {}", path.display()),
                None => "this account's machine config (this server has none to read)".to_owned(),
            };
            // Validated names and that path only; never a value.
            timeout_note::note_refusal(format!(
                "{key} is not allowed for {origin}: the site is not listed for that key under {}/{} in secrets.header_sites of {file}; the key was not read",
                identity.owner, identity.repo
            ));
            return Err(ErrorKind::SiteNotListed);
        }
    }
    // #14196: header sites work only for a project that uses its defaults.
    if !project.uses_default_vaults() || !project.uses_default_backend(&account) {
        timeout_note::note_refusal(NOT_DEFAULT.to_owned());
        return Err(ErrorKind::SiteNotListed);
    }
    Ok(())
}
