//! `tm secrets vault-preview` and `vault-apply` (#14103, design §2.9).
//!
//! Why: the owner asked to synchronize vault organization between trusty
//! and 1Password. The preview shows, per trusty vault of this checkout,
//! whether 1Password has it; the apply creates only the missing rows the
//! caller names from one preview.
//! What: [`preview`] is one `secrets.vault_preview`; [`apply`] checks
//! `--yes` and the vault names before any call, then one
//! `secrets.vault_apply` with `confirm: true`. Human output is one line per
//! row; `--json` prints one object in wire names. Names, counts and fixed
//! codes only; no item title and no value.
//! Test: `vault_preview_to_apply_contract`,
//! `vault_apply_stale_preview_exits_5_with_stale_preview_reason`,
//! `vault_apply_without_yes_exits_2_and_calls_nothing`,
//! `vault_apply_refused_without_machine_flag_exits_1`.

use std::io::Write;

use serde_json::json;
use trusty_secrets::VaultName;
use trusty_secrets::api::methods::{
    ApplyResult, VaultApplyResponse, VaultPreviewResponse, VaultScope, VaultStatus, method,
};

use super::Ctx;
use super::exit::{self, VerbExit};
use super::set_render::wire;
use crate::cli::VaultScopeArg;

/// The parsed `vault-apply` command line.
pub(super) struct ApplyArgs<'a> {
    pub(super) preview_id: &'a str,
    pub(super) vaults: &'a [String],
    pub(super) scope: Option<VaultScopeArg>,
    pub(super) yes: bool,
    pub(super) json: bool,
}

/// The wire scope of `scope`.
fn wire_scope(scope: Option<VaultScopeArg>) -> Option<VaultScope> {
    scope.map(|scope| match scope {
        VaultScopeArg::Project => VaultScope::Project,
        VaultScopeArg::Group => VaultScope::Group,
    })
}

/// ` (code)`, or nothing.
fn suffix(code: Option<&str>) -> String {
    code.map(|c| format!(" ({c})")).unwrap_or_default()
}

/// `vault-preview [--scope] [--json]`: what 1Password has per trusty vault.
///
/// What: prints `preview <id>`, one `VAULT  STATUS  N items (reason)` line
/// per row, and, when a row is missing, the `vault-apply` line to run.
/// Exit 0 whatever the statuses.
/// Test: `vault_preview_to_apply_contract`.
pub(super) async fn preview(
    ctx: &Ctx<'_>,
    scope: Option<VaultScopeArg>,
    as_json: bool,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    let params = json!({ "scope": wire_scope(scope) });
    let response: VaultPreviewResponse = ctx.call(method::VAULT_PREVIEW, params).await?;
    if as_json {
        writeln!(out, "{}", serde_json::to_string(&response)?)?;
        return Ok(());
    }
    let id = &response.preview_id;
    writeln!(out, "preview {id}")?;
    for row in &response.rows {
        let reason = suffix(row.reason_code.as_deref());
        let (status, items) = (wire(&row.status), row.item_count);
        writeln!(out, "{}  {status}  {items} items{reason}", row.vault)?;
    }
    if response
        .rows
        .iter()
        .any(|row| row.status == VaultStatus::Missing)
    {
        writeln!(
            out,
            "create with: tm secrets vault-apply --preview-id {id} --vault <NAME> --yes"
        )?;
    }
    Ok(())
}

/// `vault-apply --preview-id ID --vault NAME... [--scope] --yes [--json]`.
///
/// What: without `--yes`, or with an invalid vault name, exit 2 and nothing
/// is sent. Otherwise one `secrets.vault_apply`; one `VAULT  RESULT
/// (reason)` line per row, then `created N vault(s)`. Exit 0 only when every
/// row is `created`, else 5; a daemon refusal is exit 1.
/// Test: `vault_preview_to_apply_contract`,
/// `vault_apply_stale_preview_exits_5_with_stale_preview_reason`,
/// `vault_apply_without_yes_exits_2_and_calls_nothing`,
/// `vault_apply_refused_without_machine_flag_exits_1`.
pub(super) async fn apply(
    ctx: &Ctx<'_>,
    args: ApplyArgs<'_>,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    if !args.yes {
        let refusal = "tm secrets vault-apply: --yes is required; nothing was sent";
        return Err(VerbExit::new(exit::USAGE, refusal).into());
    }
    let vaults = args
        .vaults
        .iter()
        .map(|name| {
            VaultName::new(name)
                .map_err(|e| VerbExit::new(exit::USAGE, format!("tm secrets vault-apply: {e}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let params = json!({
        "scope": wire_scope(args.scope),
        "preview_id": args.preview_id,
        "vaults": vaults,
        "confirm": true,
    });
    let response: VaultApplyResponse = ctx.call(method::VAULT_APPLY, params).await?;
    let created = response
        .rows
        .iter()
        .filter(|row| row.result == ApplyResult::Created)
        .count();
    let total = response.rows.len();
    let ok = total > 0 && created == total;
    if args.json {
        let object = json!({
            "preview_id": response.preview_id,
            "ok": ok,
            "rows": response.rows,
        });
        writeln!(out, "{object}")?;
    } else {
        for row in &response.rows {
            let reason = suffix(row.reason.as_deref());
            writeln!(out, "{}  {}{reason}", row.vault, wire(&row.result))?;
        }
        if ok {
            writeln!(out, "created {created} vault(s)")?;
        }
    }
    if ok {
        return Ok(());
    }
    let summary = format!(
        "tm secrets vault-apply: {} of {total} selected vault(s) not created",
        total - created
    );
    Err(VerbExit::new(exit::FAILED, summary).into())
}
