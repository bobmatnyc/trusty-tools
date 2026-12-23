//! `secrets.vault_preview` and `secrets.vault_apply` (#14103, design §2.9).
//!
//! Why: the owner asked to synchronize vault organization with 1Password.
//! Both methods act on the checkout's own trusty vaults only, never on
//! every vault of the account, and both are operator-only, like `delete`.
//! What: each decodes its request, resolves the checkout, refuses a caller
//! under Claude Code, then reaches the 1Password backend through the
//! factory ([`State::open`]: enablement and sandbox checks included). The
//! preview is read-only. The apply also needs `vault_apply: true` in the
//! account's own machine config ([`ErrorKind::BackendNotEnabled`]
//! otherwise, before any `op` runs), `confirm: true` and a non-empty list
//! of distinct vaults ([`ErrorKind::InvalidParams`] otherwise). Each call
//! leaves one audit record. The request deadline is the write deadline, so
//! it caps every `op` call of one request in total.
//! Test: `server_vault_preview_and_apply_run_over_the_factory_backend`,
//! `server_vault_apply_is_refused_without_the_machine_flag`.

use std::collections::BTreeSet;

use serde_json::Value;

use super::agents_flag::refuse_agent_caller;
use super::audit::AuditMethod;
use super::errors::ErrorKind;
use super::gate::{Gate, Recording, audited};
use super::methods::{Caller, decode, split_project};
use super::project::ProjectContext;
use super::router::State;
use crate::api::methods::{VaultApplyRequest, VaultPreviewRequest, VaultScope};
use crate::api::{BackendId, SecretKey, VaultName};
use crate::store::config::load_machine_at;

/// The scope label hashed into `preview_id`.
fn label(scope: Option<VaultScope>) -> &'static str {
    match scope {
        Some(VaultScope::Project) => "project",
        Some(VaultScope::Group) => "group",
        _ => "both",
    }
}

/// The checkout's vaults `scope` covers, each with its indexed key names.
fn vaults(
    state: &State,
    project: &ProjectContext,
    scope: Option<VaultScope>,
) -> Result<Vec<(VaultName, Vec<SecretKey>)>, ErrorKind> {
    let scopes = project.scopes();
    let project_vault = scopes.project().clone();
    let owner_vault = scopes.owner().cloned();
    let chosen: Vec<VaultName> = match scope {
        Some(VaultScope::Project) => vec![project_vault],
        Some(VaultScope::Group) => vec![owner_vault.ok_or(ErrorKind::VaultOutOfScope)?],
        _ => std::iter::once(project_vault).chain(owner_vault).collect(),
    };
    chosen
        .into_iter()
        .map(|vault| -> Result<(VaultName, Vec<SecretKey>), ErrorKind> {
            let keys = state
                .index
                .list(&vault)?
                .into_iter()
                .map(|m| m.name)
                .collect();
            Ok((vault, keys))
        })
        .collect()
}

/// The checks both methods share, up to the opened 1Password backend.
fn admit(
    state: &State,
    caller: Caller,
    gate: &mut Gate<'_>,
    dir: &std::path::Path,
) -> Result<ProjectContext, ErrorKind> {
    let project = ProjectContext::resolve(state, dir)?;
    gate.project(&project);
    gate.backend(&BackendId::onepassword());
    // #14103: operator-only, as `delete` is.
    let peer = caller.pid().ok_or(ErrorKind::GrantRefused)?;
    refuse_agent_caller(state, caller, peer, gate)?;
    Ok(project)
}

/// `secrets.vault_preview`: per trusty vault in scope, what 1Password has.
///
/// Test: `server_vault_preview_and_apply_run_over_the_factory_backend`.
pub(crate) fn vault_preview(
    state: &State,
    caller: Caller,
    params: Value,
) -> Result<Value, ErrorKind> {
    audited(
        state,
        caller,
        AuditMethod::VaultPreview,
        Recording::Once,
        |gate| {
            let (dir, rest) = split_project(params)?;
            let request: VaultPreviewRequest = decode(rest)?;
            let project = admit(state, caller, gate, &dir)?;
            let vaults = vaults(state, &project, request.scope)?;
            gate.admit()?;
            organizer::preview(state, label(request.scope), &vaults)
        },
    )
}

/// `secrets.vault_apply`: create the selected missing vaults of a preview.
///
/// Test: `server_vault_preview_and_apply_run_over_the_factory_backend`,
/// `server_vault_apply_is_refused_without_the_machine_flag`.
pub(crate) fn vault_apply(
    state: &State,
    caller: Caller,
    params: Value,
) -> Result<Value, ErrorKind> {
    audited(
        state,
        caller,
        AuditMethod::VaultApply,
        Recording::Once,
        |gate| {
            let (dir, rest) = split_project(params)?;
            let request: VaultApplyRequest = decode(rest)?;
            let distinct: BTreeSet<&VaultName> = request.vaults.iter().collect();
            if !request.confirm
                || request.vaults.is_empty()
                || distinct.len() != request.vaults.len()
            {
                return Err(ErrorKind::InvalidParams);
            }
            let project = admit(state, caller, gate, &dir)?;
            // #14103: off until the live privacy check passes; the account's file only.
            let allowed = state
                .file_consent_config
                .as_deref()
                .and_then(|path| load_machine_at(path).ok().flatten())
                .is_some_and(|machine| machine.allows_vault_apply());
            if !allowed {
                return Err(ErrorKind::BackendNotEnabled);
            }
            let vaults = vaults(state, &project, request.scope)?;
            gate.admit()?;
            organizer::apply(state, label(request.scope), &vaults, &request)
        },
    )
}

/// The 1Password side, on a build that has it.
#[cfg(all(unix, feature = "cli-backends"))]
mod organizer {
    use super::*;
    use crate::server::methods::to_json;
    use crate::store::onepassword::OnePasswordBackend;

    /// Run `f` on the factory's 1Password backend.
    fn with_backend(
        state: &State,
        f: impl FnOnce(&OnePasswordBackend) -> Result<Value, ErrorKind>,
    ) -> Result<Value, ErrorKind> {
        let backend = state.open(&BackendId::onepassword())?;
        let concrete = backend
            .as_any()
            .and_then(|any| any.downcast_ref::<OnePasswordBackend>())
            .ok_or(ErrorKind::Unsupported)?;
        f(concrete)
    }

    pub(super) fn preview(
        state: &State,
        scope: &str,
        vaults: &[(VaultName, Vec<SecretKey>)],
    ) -> Result<Value, ErrorKind> {
        with_backend(state, |op| to_json(&op.preview(scope, vaults)))
    }

    pub(super) fn apply(
        state: &State,
        scope: &str,
        vaults: &[(VaultName, Vec<SecretKey>)],
        request: &VaultApplyRequest,
    ) -> Result<Value, ErrorKind> {
        with_backend(state, |op| to_json(&op.apply(scope, vaults, request)))
    }
}

/// No 1Password on this build: both methods answer `unknown_backend`.
#[cfg(not(all(unix, feature = "cli-backends")))]
mod organizer {
    use super::*;

    pub(super) fn preview(
        _: &State,
        _: &str,
        _: &[(VaultName, Vec<SecretKey>)],
    ) -> Result<Value, ErrorKind> {
        Err(ErrorKind::UnknownBackend)
    }

    pub(super) fn apply(
        _: &State,
        _: &str,
        _: &[(VaultName, Vec<SecretKey>)],
        _: &VaultApplyRequest,
    ) -> Result<Value, ErrorKind> {
        Err(ErrorKind::UnknownBackend)
    }
}
