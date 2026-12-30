//! The `page_headers` tool in the MCP process (#14102).
//!
//! Why: this process runs under the agent, so the secrets server judges the
//! agent's own denies when it asks for the grants here; and an argument may
//! hold a literal secret, so no error may repeat one, as the usual
//! argument report does.
//! What: [`call`] checks the arguments, asks for one one-shot grant per header
//! that only the broker at the other end of `agent.sock` can use, and only for
//! the call's own origin, sends the frame, and revokes the grants whatever the broker answered. A clear needs
//! no grant. Every refusal before the send leaves the broker unasked.
//! Test: `tests/parity_mcp/headers.rs`; the whole chain:
//! `the_mcp_tool_sets_and_clears_headers_through_the_broker` in
//! `tests/parity_pages.rs`.

use trusty_secrets::server::OnDemandSecrets;

use crate::headers::{HeaderFault, OP, Plan, key_refusal, tool_frame, tool_plan};
use crate::headers_grant::{Grantor, Token, VaultFault, broker_pid};
use crate::mcp_args::{Field, validate};
use crate::mcp_session::CodeSession;
use crate::pyjson::Json;
use crate::refusal::Refusal;

/// Run one `page_headers` call; `Err` is the refusal frame.
///
/// Test: `page_headers_sends_one_grant_per_header_and_revokes_it`,
/// `page_headers_refusals_send_no_frame_and_echo_nothing`,
/// `an_unlisted_site_or_an_old_service_refuses_the_call`.
pub(crate) fn call(session: &mut CodeSession, fields: &[Field], args: &Json) -> Result<Json, Json> {
    let values = checked(fields, args).map_err(|r| r.response())?;
    let value = |k: &str| values.get(k).cloned().unwrap_or(Json::Null);
    let plan = tool_plan(&values).map_err(refused)?;
    let send = |session: &mut CodeSession, tokens: &[Token]| {
        let mut frame = vec![("lease", value("lease"))];
        frame.extend(tool_frame(&plan, tokens).map_err(refused)?);
        session.call(OP, frame)
    };
    let Plan::Set { origin, headers } = &plan else {
        return send(session, &[]);
    };
    let keys: Vec<_> = headers.iter().map(|h| h.key.clone()).collect();
    let broker = broker_pid(session.held()?).map_err(vault)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| vault(VaultFault::Unavailable))?;
    let grantor = grantor().map_err(vault)?;
    let tokens = runtime
        .block_on(grantor.mint(broker, &keys, origin))
        .map_err(|(key, fault)| key_refusal(fault, &key, origin).response())?;
    let reply = send(session, &tokens);
    runtime.block_on(grantor.revoke(&tokens));
    reply
}

/// The grantor of the checkout the agent started this process in; the secrets
/// server finds the git root and derives the vaults from it.
fn grantor() -> Result<Grantor, VaultFault> {
    let client = OnDemandSecrets::new().map_err(|_| VaultFault::Unavailable)?;
    let project = std::env::current_dir().map_err(|_| VaultFault::Unavailable)?;
    Ok(Grantor::new(client, project))
}

fn refused(fault: HeaderFault) -> Json {
    fault.refusal().response()
}

fn vault(fault: VaultFault) -> Json {
    refused(HeaderFault::Vault(fault))
}

/// The arguments as [`validate`] coerces them, or a refusal of fixed text.
///
/// Why: `validate`'s error shows the input, and an unlisted argument's name
/// could be anything. Test: `page_headers_refusals_send_no_frame_and_echo_nothing`.
fn checked(fields: &[Field], args: &Json) -> Result<Json, Refusal> {
    let bad = |field: &str, reason: &str| {
        Refusal::new("InvalidRequest")
            .with("field", field)
            .with("reason", reason)
    };
    if let Json::Object(items) = args
        && !items
            .iter()
            .all(|(k, _)| fields.iter().any(|f| f.name == k))
    {
        return Err(bad("arguments", "unknown_argument"));
    }
    validate(OP, fields, args).map(Json::object).map_err(|_| {
        if !matches!(args.get("lease"), Some(Json::Str(_))) {
            bad("lease", "not_a_string")
        } else if !matches!(args.get("origin"), None | Some(Json::Null | Json::Str(_))) {
            HeaderFault::Origin.refusal()
        } else {
            HeaderFault::Shape.refusal()
        }
    })
}
