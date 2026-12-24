//! `secrets.set`'s 1Password mirror, as the server decides it (#14103,
//! design §2.1).
//!
//! Why: the mirror is a machine decision. Only the account's own untracked
//! config may turn it on, as only it may consent to `file`; a tracked
//! project file naming `mirror_onepassword` is refused before this runs
//! (`config::check_project_backend`).
//! What: [`mirror_for`] says whether this `set` is mirrored: the project
//! backend is `keychain` and the account config
//! ([`State::file_consent_config`]) has `mirror_onepassword: true` and
//! enables `onepassword`. A missing account file is "off"; one that is
//! present but cannot be read or parsed refuses the `set` before any write
//! (#14103), as it refuses a delete (#7519). [`set`] runs
//! `store::dual_set` for a mirrored call; a mirror that does not open is an
//! unknown 1Password prior, so nothing is written.
//! Test: `server_mirrored_set_reports_both_stores_and_audits_the_codes`,
//! `server_mirror_flag_in_a_project_file_is_refused`,
//! `server_set_stops_when_the_account_config_does_not_parse`,
//! `server_set_stops_when_the_account_config_is_unreadable`.

use std::sync::Arc;

use super::agents_flag::Writer;
use super::errors::ErrorKind;
use super::project::ProjectContext;
use super::router::State;
use crate::api::methods::{BackendResult, SetOutcome, SetRequest, SetResponse, StoreOutcome};
use crate::api::{BackendId, SecretsError};
use crate::store::config::load_machine_at;
use crate::store::dual_set::{MIRROR_OP_CAP, dual_set, reason_code};
use crate::store::{SecretBackend, SecretStore, StoreWriter};

/// Whether, and to what, one `set` is mirrored.
pub(super) enum Mirror {
    /// A single-store `set`, as before #14103.
    Off,
    /// Mirrored to this opened backend.
    Open(Arc<dyn SecretBackend>),
    /// Mirroring is on, but 1Password did not open.
    Unavailable(SecretsError),
}

/// The mirror for a `set` into `project`; see the module docs.
///
/// What: an account file that is present but unreadable or unparseable is
/// its [`ErrorKind`] (`config_invalid` or `storage_unavailable`), never
/// [`Mirror::Off`].
/// Test: `server_mirrored_set_reports_both_stores_and_audits_the_codes`,
/// `server_set_stops_when_the_account_config_does_not_parse`,
/// `server_set_stops_when_the_account_config_is_unreadable`.
pub(super) fn mirror_for(state: &State, project: &ProjectContext) -> Result<Mirror, ErrorKind> {
    if project.resolved_config().backend.as_str() != BackendId::KEYCHAIN {
        return Ok(Mirror::Off);
    }
    // #14103: the account's own file only, read fresh per request. A read
    // or parse error fails closed; only an absent file is "off".
    let machine = match state.file_consent_config.as_deref() {
        Some(path) => load_machine_at(path)?,
        None => None,
    };
    if !machine.is_some_and(|machine| machine.mirrors_onepassword()) {
        return Ok(Mirror::Off);
    }
    Ok(match state.open(&BackendId::onepassword()) {
        Ok(backend) => Mirror::Open(backend),
        Err(e) => Mirror::Unavailable(e),
    })
}

/// The store's judgement of `writer`.
fn store_writer(writer: Writer) -> StoreWriter {
    match writer {
        Writer::Person => StoreWriter::Person,
        Writer::Agent => StoreWriter::Agent,
        Writer::Architect => StoreWriter::Architect,
    }
}

/// A mirrored `set` of `request` through `store`, or `None` when `mirror`
/// is [`Mirror::Off`].
///
/// What: [`Mirror::Open`] runs `dual_set` with [`MIRROR_OP_CAP`].
/// [`Mirror::Unavailable`] writes nothing: the Keychain is `skipped` and
/// 1Password `failed` with the open error's code, as for any `?`.
/// Test: `server_mirrored_set_reports_both_stores_and_audits_the_codes`.
pub(super) fn set(
    store: &SecretStore,
    mirror: Mirror,
    writer: Writer,
    request: &SetRequest,
) -> Option<Result<SetResponse, SecretsError>> {
    let (vault, key, value) = (&request.vault, &request.key, &request.value);
    match mirror {
        Mirror::Off => None,
        Mirror::Open(backend) => Some(dual_set(
            store,
            backend.as_ref(),
            MIRROR_OP_CAP,
            vault,
            key,
            value,
            store_writer(writer),
        )),
        Mirror::Unavailable(_) if value.is_empty() => {
            Some(Err(SecretsError::InvalidValue { reason: "is empty" }))
        }
        Mirror::Unavailable(error) => Some(Ok(SetResponse {
            outcome: SetOutcome::Stopped,
            masked: String::new(),
            backends: vec![
                BackendResult::new(store.backend().id(), StoreOutcome::Skipped),
                BackendResult::new(BackendId::onepassword(), StoreOutcome::Failed)
                    .because(reason_code(&error)),
            ],
            reconciliation_needed: false,
        })),
    }
}
