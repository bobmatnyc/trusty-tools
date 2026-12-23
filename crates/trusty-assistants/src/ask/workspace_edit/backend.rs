//! Google Docs and Sheets, as `workspace_edit` needs them (#12453).
//!
//! Why: the seam the tests replace, so they can assert which account, which
//! file and which body every call carried, with no network.
//! What: [`WorkspaceBackend`] takes the account and the file id explicitly on
//! every method. [`LiveWorkspace`] calls trusty-gworkspace's Docs service
//! functions, and the shared `BaseClient` directly for Sheets values so a
//! write is `valueInputOption=RAW` (the service fixes `USER_ENTERED`, which
//! runs a leading `=` as a formula) and a read is `UNFORMATTED_VALUE`.
//! Every answer passes `accepted`, so a 403/404 returned as data is an error.
//! Test: `crate::ask::workspace_edit::tests` (through the recording fake);
//! `crate::ask::workspace_edit::tests::document_text_reads_paragraphs_and_tables`.

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_gworkspace::api::auth::TokenStorage;
use trusty_gworkspace::api::client::BaseClient;
use trusty_gworkspace::api::constants::SHEETS_API_BASE;
use trusty_gworkspace::api::services::docs::core::{
    append_to_document, get_document as get_document_call, replace_text_in_document,
};

use crate::ask::gw_backend::{BackendError, encode_component, rejected_status, require_account};

/// A client over the user token store only, as `gw_backend`'s live backends
/// build it; never a `./.gworkspace-mcp` store in the working directory.
fn user_client() -> Result<BaseClient, BackendError> {
    let home = dirs::home_dir().ok_or(BackendError::Client)?;
    let store = home.join(".gworkspace-mcp").join("tokens.json");
    BaseClient::with_storage(TokenStorage::with_path(store)).map_err(|_| BackendError::Client)
}

/// `value`, or the refusal trusty-gworkspace returned as data.
pub(crate) fn accepted(value: Value) -> Result<Value, BackendError> {
    match rejected_status(&value) {
        Some(status) => Err(BackendError::Rejected(status)),
        None => Ok(value),
    }
}

/// Google Docs and Sheets values. Account and file id explicit on each call.
///
/// What: `get_document` returns the Docs `documents.get` JSON;
/// `append_text` and `replace_text` return the `batchUpdate` answer (a
/// replace reports `replies[0].replaceAllText.occurrencesChanged`);
/// `read_values` returns `{"range", "values"}` with unformatted values;
/// `write_values` writes `values` as literal values to exactly `range`.
#[async_trait]
pub trait WorkspaceBackend: Send + Sync {
    /// One document.
    async fn get_document(&self, account: &str, document_id: &str) -> Result<Value, BackendError>;

    /// Insert `text` at the end of the document body.
    async fn append_text(
        &self,
        account: &str,
        document_id: &str,
        text: &str,
    ) -> Result<Value, BackendError>;

    /// Replace every case-sensitive match of `find` with `replace`.
    async fn replace_text(
        &self,
        account: &str,
        document_id: &str,
        find: &str,
        replace: &str,
    ) -> Result<Value, BackendError>;

    /// The values of one A1 range.
    async fn read_values(
        &self,
        account: &str,
        spreadsheet_id: &str,
        range: &str,
    ) -> Result<Value, BackendError>;

    /// Write a 2-D array of values to exactly one A1 range, never as formulas.
    async fn write_values(
        &self,
        account: &str,
        spreadsheet_id: &str,
        range: &str,
        values: Value,
    ) -> Result<Value, BackendError>;
}

/// The live backend, on the user token store (same rule as `LiveCalendar`).
///
/// Why: trusty-gworkspace puts the document and spreadsheet ids into the URL
/// path unencoded; the tool admits only `[A-Za-z0-9_-]` ids. The Sheets range
/// is percent-encoded here.
/// Test: integration only (network); its refusals are pinned through
/// `rejected_status` and `require_account`.
pub struct LiveWorkspace;

/// The Sheets values URL for one range; the id is shape-checked by the tool.
fn values_url(spreadsheet_id: &str, range: &str, query: &str) -> String {
    format!(
        "{SHEETS_API_BASE}/spreadsheets/{spreadsheet_id}/values/{}?{query}",
        encode_component(range)
    )
}

#[async_trait]
impl WorkspaceBackend for LiveWorkspace {
    async fn get_document(&self, account: &str, document_id: &str) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        let args = json!({"account": account, "document_id": document_id});
        let body = get_document_call(&client, args)
            .await
            .map_err(|_| BackendError::Request)?;
        accepted(body)
    }

    async fn append_text(
        &self,
        account: &str,
        document_id: &str,
        text: &str,
    ) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        let args = json!({"account": account, "document_id": document_id, "text": text});
        let body = append_to_document(&client, args)
            .await
            .map_err(|_| BackendError::Request)?;
        accepted(body)
    }

    async fn replace_text(
        &self,
        account: &str,
        document_id: &str,
        find: &str,
        replace: &str,
    ) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        let args = json!({"account": account, "document_id": document_id,
                          "find": find, "replace": replace});
        let body = replace_text_in_document(&client, args)
            .await
            .map_err(|_| BackendError::Request)?;
        accepted(body)
    }

    async fn read_values(
        &self,
        account: &str,
        spreadsheet_id: &str,
        range: &str,
    ) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        let url = values_url(
            spreadsheet_id,
            range,
            "valueRenderOption=UNFORMATTED_VALUE&majorDimension=ROWS",
        );
        let body = client
            .get(&url, Some(account))
            .await
            .map_err(|_| BackendError::Request)?;
        accepted(body)
    }

    async fn write_values(
        &self,
        account: &str,
        spreadsheet_id: &str,
        range: &str,
        values: Value,
    ) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        // #12453 F: RAW stores `=…` as text; the service's USER_ENTERED would
        // run it as a formula.
        let url = values_url(spreadsheet_id, range, "valueInputOption=RAW");
        let body = json!({"range": range, "majorDimension": "ROWS", "values": values});
        let body = client
            .put(&url, body, Some(account))
            .await
            .map_err(|_| BackendError::Request)?;
        accepted(body)
    }
}

/// The plain text of a Docs `documents.get` answer, or `None` when it has no
/// body content (not a document).
///
/// Why: the read action and the read-back compare text, not the Docs tree.
/// What: concatenates every `textRun.content` in body order, descending into
/// tables and tables of contents.
/// Test: `crate::ask::workspace_edit::tests::document_text_reads_paragraphs_and_tables`.
pub fn document_text(doc: &Value) -> Option<String> {
    let content = doc.get("body")?.get("content")?.as_array()?;
    let mut out = String::new();
    push_elements(content, &mut out);
    Some(out)
}

fn push_elements(elements: &[Value], out: &mut String) {
    for element in elements {
        if let Some(runs) = element
            .get("paragraph")
            .and_then(|p| p.get("elements"))
            .and_then(Value::as_array)
        {
            for run in runs {
                if let Some(text) = run
                    .get("textRun")
                    .and_then(|t| t.get("content"))
                    .and_then(Value::as_str)
                {
                    out.push_str(text);
                }
            }
        }
        if let Some(rows) = element
            .get("table")
            .and_then(|t| t.get("tableRows"))
            .and_then(Value::as_array)
        {
            for row in rows {
                for cell in row
                    .get("tableCells")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default()
                {
                    if let Some(inner) = cell.get("content").and_then(Value::as_array) {
                        push_elements(inner, out);
                    }
                }
            }
        }
        if let Some(inner) = element
            .get("tableOfContents")
            .and_then(|t| t.get("content"))
            .and_then(Value::as_array)
        {
            push_elements(inner, out);
        }
    }
}
