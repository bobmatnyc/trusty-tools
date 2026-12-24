//! What a 1Password item is to this backend: the list rows it reads, the
//! template it writes, and the `op://` reference it reads through.
//!
//! Why: #7519 A7 — only validated names may reach `op`'s argv or a secret
//! reference. A trusty vault (`trusty/<owner>/<repo>`) holds `/`, which an
//! `op://` reference cannot carry, so a read names the vault and the item by
//! the ids `op item list` returned, each checked here before use. The key
//! never reaches argv or a reference: it is the item's title, compared with
//! list rows and written inside the stdin or file template.
//! What: [`Listed`] and [`matching`] (a listing to the rows titled `key`),
//! [`template`] (the JSON item, value inside, as a [`SecretValue`]),
//! [`op_reference`] and [`checked_id`]. #14103: [`merged_template`], the
//! fetched item with only its `password` value replaced.
//! Test: `onepassword_item_path_builder_refuses_hostile_segments`,
//! `onepassword_hostile_list_ids_never_reach_argv`,
//! `onepassword_update_preserves_every_other_field_byte_for_byte`.

use serde::{Deserialize, Serialize};

use crate::api::{SecretKey, SecretValue};

/// The category of every item this backend writes.
pub(super) const CATEGORY: &str = "PASSWORD";

/// The field that holds the value.
pub(super) const FIELD: &str = "password";

/// Longest id accepted from `op` output; 1Password ids are 26 characters.
const MAX_ID_LEN: usize = 64;

/// One `op item list --format json` row: ids, title and category only.
///
/// What: serde skips every other field, including
/// `additional_information`, so nothing else of the item is kept.
#[derive(Debug, Deserialize)]
pub(super) struct Listed {
    pub(super) id: String,
    pub(super) title: String,
    #[serde(default)]
    pub(super) category: String,
    pub(super) vault: ListedVault,
}

/// The vault a listed item sits in.
#[derive(Debug, Deserialize)]
pub(super) struct ListedVault {
    pub(super) id: String,
}

/// The rows of a listing whose title is exactly `key`.
///
/// What: as [`listing`], keeping the rows titled `key`.
/// Test: `onepassword_set_creates_with_the_value_on_stdin_only`.
pub(super) fn matching(stdout: &str, key: &SecretKey) -> Result<Vec<Listed>, &'static str> {
    Ok(listing(stdout)?
        .into_iter()
        .filter(|row| row.title == key.as_str())
        .collect())
}

/// Every row of an `op item list --format json` listing (#14103).
///
/// Why: blank output with exit 0 says nothing about the vault; read as an
/// empty one, `set` made a duplicate and the preview hid collisions.
/// What: only a JSON array is a listing, and `[]` an empty vault. Anything
/// else, blank output included, is `Err` with a fixed reason; the parser's
/// message, which could quote the output, is dropped.
/// Test: `onepassword_blank_or_malformed_item_list_is_an_error_never_empty`,
/// `vault_preview_of_a_blank_or_malformed_item_list_is_unknown`.
pub(super) fn listing(stdout: &str) -> Result<Vec<Listed>, &'static str> {
    // #14103: blank output is not "no items"; it fails the parse.
    serde_json::from_str(stdout).map_err(|_| "the CLI's item list did not parse")
}

#[derive(Serialize)]
struct Template<'a> {
    title: &'a str,
    category: &'static str,
    fields: [Field<'a>; 1],
}

#[derive(Serialize)]
struct Field<'a> {
    id: &'static str,
    #[serde(rename = "type")]
    kind: &'static str,
    purpose: &'static str,
    label: &'static str,
    value: &'a str,
}

/// The JSON item template for `key` holding `value`.
///
/// Why: owner ruling 2026-10-07 — `op item create -` reads this on stdin,
/// and `op item edit --template` from a 0600 file; a `field=value`
/// assignment would put the value in argv (DOC-74 §8.2 correction).
/// What: a `PASSWORD` item titled `key` with one concealed `password`
/// field, serialised straight into a [`SecretValue`].
/// Test: `onepassword_set_creates_with_the_value_on_stdin_only`.
pub(super) fn template(key: &SecretKey, value: &SecretValue) -> Result<SecretValue, &'static str> {
    let item = Template {
        title: key.as_str(),
        category: CATEGORY,
        fields: [Field {
            id: FIELD,
            kind: "CONCEALED",
            purpose: "PASSWORD",
            label: FIELD,
            value: value.expose(),
        }],
    };
    serde_json::to_string(&item)
        .map(SecretValue::new)
        .map_err(|_| "the item template could not be built")
}

/// The fetched item `full`, with only its `password` field's value set to
/// `value` (#14103, design §2.6 "B2").
///
/// Why: an edit template of title, category and one field could drop every
/// other field, section, URL, note and tag of an item the owner keeps in
/// 1Password; whether `op` merges or replaces is not known, so the update
/// sends the whole item back.
/// What: parses `op item get --format json` output; exactly one entry of
/// `fields` must have `"id": "password"`, and its `value` is replaced.
/// Every other key is carried as parsed. Output that does not parse, or
/// that has no single password field, is `Err` with a fixed reason; the
/// parser's message is dropped. No read-only key is stripped: a fake cannot
/// show what real `op` accepts (design §2.8 step 4 decides it).
/// Test: `onepassword_update_preserves_every_other_field_byte_for_byte`,
/// `onepassword_merged_template_refuses_an_item_without_one_password_field`.
pub(super) fn merged_template(
    full: &SecretValue,
    value: &SecretValue,
) -> Result<SecretValue, &'static str> {
    const NO_FIELD: &str = "the 1Password item has no single password field; it was left alone";
    let mut item: serde_json::Value =
        serde_json::from_str(full.expose()).map_err(|_| "the CLI's item did not parse")?;
    let fields = item
        .get_mut("fields")
        .and_then(serde_json::Value::as_array_mut)
        .ok_or(NO_FIELD)?;
    let mut targets = fields
        .iter_mut()
        .filter_map(serde_json::Value::as_object_mut)
        .filter(|field| field.get("id").and_then(serde_json::Value::as_str) == Some(FIELD));
    let (Some(target), None) = (targets.next(), targets.next()) else {
        return Err(NO_FIELD);
    };
    target.insert(
        "value".to_string(),
        serde_json::Value::String(value.expose().to_string()),
    );
    serde_json::to_string(&item)
        .map(SecretValue::new)
        .map_err(|_| "the item template could not be built")
}

/// `op://<vault id>/<item id>/password`.
///
/// Why: A7 — the reference is the one argv word naming what `op read`
/// returns; a segment holding `/`, `..`, `op://` or a newline would name
/// something else.
/// What: both ids pass [`checked_id`] or the reference is refused.
/// Test: `onepassword_item_path_builder_refuses_hostile_segments`.
pub(super) fn op_reference(vault_id: &str, item_id: &str) -> Result<String, &'static str> {
    Ok(format!(
        "op://{}/{}/{FIELD}",
        checked_id(vault_id)?,
        checked_id(item_id)?
    ))
}

/// `raw`, when it is safe as an `op://` segment and as an argv word.
///
/// What: 1–64 characters of `[A-Za-z0-9_.-]`, not `.` or `..`, not
/// starting with `-` (which `op` would read as a flag).
/// Test: `onepassword_item_path_builder_refuses_hostile_segments`.
pub(super) fn checked_id(raw: &str) -> Result<&str, &'static str> {
    let safe = !raw.is_empty()
        && raw.len() <= MAX_ID_LEN
        && raw != "."
        && raw != ".."
        && !raw.starts_with('-')
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if safe {
        Ok(raw)
    } else {
        Err("the CLI returned an id outside op's reference grammar")
    }
}
