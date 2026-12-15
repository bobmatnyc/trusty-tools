//! Versioned JSON export and import with a preview (#13436).
//!
//! Why: criterion 4 — the owner moves the contact configuration in and out
//! as a file, sees what an import would change before it changes anything,
//! and an import applied twice changes nothing the second time.
//! What: [`export`] writes an [`ExportDoc`] (`schema`
//! [`EXPORT_SCHEMA`], `version` [`EXPORT_VERSION`]). The configuration is
//! `settings` and, per contact, `name` (the owner's), `tier1` and `tier2`;
//! `name_seen`, `messages`, `sent`, `last_seen` and `tiers` are
//! informational and an import ignores them. [`plan`] reads a document
//! of any version from 1 to [`EXPORT_VERSION`] (a newer one is refused
//! whole) and compares it with the store: an absent field leaves a value as
//! it is, an empty `name` clears it, a contact missing from the file is
//! untouched, and nothing is ever deleted. A bad entry or a second entry for
//! one contact is a problem; an unknown field is a warning. [`plan`] never
//! writes. [`apply`] re-plans under the store lock, refuses the whole file
//! when it has any problem, and writes one record per changed contact. The
//! plan carries the store's own warnings; a store holding lines this build
//! cannot read refuses `apply` unless allowed (#13436, see
//! [`ContactStore::allowing_unread`]).
//! Test: `super::tests::transfer_tests` — the whole module.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value};

use super::ContactError;
use super::fixture::checked_email;
use super::fold::{ContactFold, Membership, Settings};
use super::record::{CONTACT_RECORD_VERSION, ContactRecord, Table, TierOverride};
use super::store::{ContactStore, checked_settings, settings_record};

/// The `schema` every export carries and every import requires.
pub const EXPORT_SCHEMA: &str = "trusty-assistants.contacts";
/// The export version this build writes; it reads 1 up to this one.
pub const EXPORT_VERSION: u32 = 1;

/// Longest owner-set name.
const MAX_NAME: usize = 200;
const TOP_KEYS: &[&str] = &["schema", "version", "exported_at", "settings", "contacts"];
const SETTINGS_KEYS: &[&str] = &["tier2_min_messages", "tier2_window_days"];
/// Contact keys an import reads, then the informational ones it ignores.
const CONTACT_KEYS: &[&str] = &["table", "email", "name", "tier1", "tier2"];
// #13436: `sent_to` and `replied_to` are informational, like `tiers`.
const INFO_KEYS: &[&str] = &[
    "name_seen",
    "messages",
    "sent",
    "sent_to",
    "replied_to",
    "last_seen",
    "tiers",
];

/// The export document.
#[derive(Debug, Clone, Serialize)]
pub struct ExportDoc {
    pub schema: &'static str,
    pub version: u32,
    pub exported_at: String,
    pub settings: Settings,
    pub contacts: Vec<ExportContact>,
}

/// One contact in an export, work table first, then by address.
#[derive(Debug, Clone, Serialize)]
pub struct ExportContact {
    pub table: Table,
    pub email: String,
    pub name: Option<String>,
    pub tier1: TierOverride,
    pub tier2: TierOverride,
    pub name_seen: Option<String>,
    pub messages: usize,
    pub sent_to: bool,
    pub replied_to: bool,
    pub tiers: Vec<Membership>,
}

/// The whole store as an export as of `now`.
/// Test: `super::tests::transfer_tests::export_then_import_keeps_the_configuration`.
pub fn export(fold: &ContactFold, now: DateTime<Utc>) -> ExportDoc {
    let contacts = fold
        .views(None, now)
        .into_iter()
        .map(|view| {
            let state = fold.contact(view.table, &view.email);
            ExportContact {
                name: state.and_then(|s| s.owner_name.clone()),
                name_seen: state.and_then(|s| s.seen_name.clone()),
                table: view.table,
                email: view.email,
                tier1: view.tier1,
                tier2: view.tier2,
                messages: view.messages,
                sent_to: view.sent_to,
                replied_to: view.replied_to,
                tiers: view.tiers,
            }
        })
        .collect();
    ExportDoc {
        schema: EXPORT_SCHEMA,
        version: EXPORT_VERSION,
        exported_at: now.to_rfc3339(),
        settings: fold.settings(),
        contacts,
    }
}

/// One field an import changes, as text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldChange {
    pub field: &'static str,
    pub from: String,
    pub to: String,
}

/// One contact an import adds or changes.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Change {
    pub table: Table,
    pub email: String,
    /// The store has no such contact yet.
    pub new: bool,
    pub fields: Vec<FieldChange>,
    /// The owner-set fields to write: name, tier1, tier2.
    #[serde(skip)]
    set: (Option<String>, Option<TierOverride>, Option<TierOverride>),
}

impl Change {
    /// The `contact_set` record this change writes at `now`.
    fn record(&self, now: DateTime<Utc>) -> ContactRecord {
        ContactRecord::ContactSet {
            v: CONTACT_RECORD_VERSION,
            at: now,
            table: self.table,
            email: self.email.clone(),
            source: "import".to_string(),
            name: self.set.0.clone(),
            tier1: self.set.1,
            tier2: self.set.2,
        }
    }
}

/// What an import would do; [`plan`] computes it and writes nothing.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ImportPlan {
    pub version: u32,
    /// The settings change, if any.
    pub settings: Option<FieldChange>,
    /// Added or changed contacts, work table first, then by address.
    pub changes: Vec<Change>,
    /// Entries that match the store already.
    pub unchanged: usize,
    /// Refusals; any problem refuses the whole import.
    pub problems: Vec<String>,
    /// The store's warnings (`store line N: …`), then ignored input.
    pub warnings: Vec<String>,
    /// #13436: store lines this build cannot read; while non-zero, `--apply`
    /// is refused unless `--allow-unread-lines` is given.
    pub unread_lines: usize,
    #[serde(skip)]
    settings_to: Option<Settings>,
}

impl ImportPlan {
    /// Whether applying would write anything.
    pub fn is_noop(&self) -> bool {
        self.settings.is_none() && self.changes.is_empty()
    }
}

/// Compare document `text` with `fold`. Never writes.
///
/// What: a wrong `schema`, a `version` outside 1 to [`EXPORT_VERSION`] or a
/// document that is not a JSON object is an error; every other fault is a
/// problem or a warning in the plan.
/// Test: `super::tests::transfer_tests::preview_reports_and_never_writes`,
/// `super::tests::transfer_tests::a_newer_version_is_refused_and_older_reads`,
/// `super::tests::transfer_tests::duplicates_and_bad_entries_are_problems`,
/// `super::tests::transfer_tests::an_import_over_unread_lines_warns_and_apply_is_refused`.
pub fn plan(fold: &ContactFold, text: &str) -> Result<ImportPlan, ContactError> {
    let doc: Value = serde_json::from_str(text)
        .map_err(|e| ContactError::Invalid(format!("the import does not parse: {e}")))?;
    let doc = doc
        .as_object()
        .ok_or_else(|| ContactError::Invalid("the import is not a JSON object".to_string()))?;
    if doc.get("schema").and_then(Value::as_str) != Some(EXPORT_SCHEMA) {
        return Err(ContactError::Invalid(format!(
            "the import's `schema` is not `{EXPORT_SCHEMA}`"
        )));
    }
    let version = doc.get("version").and_then(Value::as_u64).unwrap_or(0);
    let version = u32::try_from(version)
        .ok()
        .filter(|v| (1..=EXPORT_VERSION).contains(v))
        .ok_or_else(|| {
            ContactError::Invalid(format!(
                "the import is version {version}; this build reads versions 1 to {EXPORT_VERSION}"
            ))
        })?;
    // #13436: the plan is made against a read that omits unread lines; say so.
    let mut out = ImportPlan {
        version,
        warnings: fold.store_warnings(),
        unread_lines: fold.unread_lines(),
        ..ImportPlan::default()
    };
    unknown_keys(doc, TOP_KEYS, "the document", &mut out.warnings);
    if let Some(raw) = doc.get("settings") {
        plan_settings(fold, raw, &mut out);
    }
    let entries = match doc.get("contacts") {
        None => &[][..],
        Some(Value::Array(list)) => list.as_slice(),
        Some(_) => {
            out.problems.push("`contacts` is not a list".to_string());
            &[][..]
        }
    };
    let mut seen = BTreeSet::new();
    for (index, raw) in entries.iter().enumerate() {
        let at = format!("contact {}", index + 1);
        match plan_contact(fold, raw, &at, &mut out.warnings) {
            Err(problem) => out.problems.push(format!("{at}: {problem}")),
            Ok((table, email, _)) if !seen.insert((table, email.clone())) => {
                out.problems.push(format!(
                    "{at}: a second entry for {email} in the {} table",
                    table.as_str()
                ))
            }
            Ok((_, _, None)) => out.unchanged += 1,
            Ok((_, _, Some(change))) => out.changes.push(change),
        }
    }
    out.changes
        .sort_by(|a, b| (a.table, &a.email).cmp(&(b.table, &b.email)));
    Ok(out)
}

/// Apply document `text` to `store`.
///
/// What: plans once without the lock, so a refused import opens (and
/// creates) nothing, then re-plans against the fold read under the lock, so
/// a change made since is seen. Any problem refuses the import and writes
/// nothing; otherwise writes the settings record (if changed) and one
/// `contact_set` per change. A second apply of the same file writes nothing.
/// A store with unread lines refuses it in `ContactStore::apply` (#13436).
/// Test: `super::tests::transfer_tests::apply_is_idempotent`,
/// `super::tests::transfer_tests::an_import_over_unread_lines_warns_and_apply_is_refused`,
/// `super::tests::transfer_tests::duplicates_and_bad_entries_are_problems`.
pub async fn apply(
    store: &ContactStore,
    text: &str,
    now: DateTime<Utc>,
) -> Result<ImportPlan, ContactError> {
    refuse_problems(&plan(&store.fold()?, text)?)?;
    let mut applied = None;
    store
        .apply(|fold| {
            let plan = plan(fold, text)?;
            refuse_problems(&plan)?;
            let mut records: Vec<ContactRecord> = plan
                .settings_to
                .and_then(|s| settings_record(fold, s, now))
                .into_iter()
                .collect();
            records.extend(plan.changes.iter().map(|c| c.record(now)));
            applied = Some(plan);
            Ok(records)
        })
        .await?;
    applied.ok_or_else(|| ContactError::Invalid("the import was not planned".to_string()))
}

/// [`ContactError::Invalid`] naming every problem of `plan`, if it has any.
fn refuse_problems(plan: &ImportPlan) -> Result<(), ContactError> {
    if plan.problems.is_empty() {
        return Ok(());
    }
    Err(ContactError::Invalid(format!(
        "the import has {} problem(s); nothing was written:\n  {}",
        plan.problems.len(),
        plan.problems.join("\n  ")
    )))
}

fn plan_settings(fold: &ContactFold, raw: &Value, out: &mut ImportPlan) {
    let Some(map) = raw.as_object() else {
        out.problems.push("`settings` is not an object".to_string());
        return;
    };
    unknown_keys(map, SETTINGS_KEYS, "settings", &mut out.warnings);
    let current = fold.settings();
    let field = |key: &str, default: u32| match map.get(key) {
        None => Ok(default),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| format!("settings: `{key}` is not a whole number")),
    };
    let wanted = field("tier2_min_messages", current.tier2_min_messages).and_then(|min| {
        Ok(Settings {
            tier2_min_messages: min,
            tier2_window_days: field("tier2_window_days", current.tier2_window_days)?,
        })
    });
    match wanted.and_then(|s| checked_settings(s).map_err(|e| format!("settings: {e}"))) {
        Err(problem) => out.problems.push(problem),
        Ok(wanted) if wanted != current => {
            out.settings = Some(FieldChange {
                field: "settings",
                from: threshold(current),
                to: threshold(wanted),
            });
            out.settings_to = Some(wanted);
        }
        Ok(_) => {}
    }
}

fn threshold(s: Settings) -> String {
    format!(
        "{} messages in {} days",
        s.tier2_min_messages, s.tier2_window_days
    )
}

/// One entry: its key, and the change it makes (`None` when it matches).
fn plan_contact(
    fold: &ContactFold,
    raw: &Value,
    at: &str,
    warnings: &mut Vec<String>,
) -> Result<(Table, String, Option<Change>), String> {
    let map: &Map<String, Value> = raw.as_object().ok_or("not an object")?;
    let mut known = CONTACT_KEYS.to_vec();
    known.extend_from_slice(INFO_KEYS);
    unknown_keys(map, &known, at, warnings);
    let text = move |key: &str| match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(format!("`{key}` is not text")),
    };
    let table =
        Table::parse(text("table")?.ok_or("`table` is missing")?).map_err(|e| e.to_string())?;
    let raw_email = text("email")?.ok_or("`email` is missing")?;
    let email =
        checked_email(raw_email).ok_or_else(|| format!("`{raw_email}` is not an address"))?;
    let name = text("name")?.map(checked_name).transpose()?;
    let tier = |key: &str| {
        text(key)?
            .map(TierOverride::parse)
            .transpose()
            .map_err(|e| e.to_string())
    };
    let (tier1, tier2) = (tier("tier1")?, tier("tier2")?);
    let current = fold.contact(table, &email);
    let base = current.cloned().unwrap_or_default();
    let mut fields = Vec::new();
    let name = name.filter(|n| base.owner_name.as_deref().unwrap_or("") != n.as_str());
    if let Some(n) = &name {
        fields.push(FieldChange {
            field: "name",
            from: base.owner_name.clone().unwrap_or_default(),
            to: n.clone(),
        });
    }
    let tier1 = changed("tier1", tier1, base.tier1, &mut fields);
    let tier2 = changed("tier2", tier2, base.tier2, &mut fields);
    if current.is_some() && fields.is_empty() {
        return Ok((table, email, None));
    }
    let change = Change {
        table,
        email: email.clone(),
        new: current.is_none(),
        fields,
        set: (name, tier1, tier2),
    };
    Ok((table, email, Some(change)))
}

/// `wanted` when it differs from `now`, recorded in `fields`.
fn changed(
    field: &'static str,
    wanted: Option<TierOverride>,
    now: TierOverride,
    fields: &mut Vec<FieldChange>,
) -> Option<TierOverride> {
    let wanted = wanted.filter(|w| *w != now)?;
    fields.push(FieldChange {
        field,
        from: word(now).to_string(),
        to: word(wanted).to_string(),
    });
    Some(wanted)
}

fn word(t: TierOverride) -> &'static str {
    match t {
        TierOverride::Auto => "auto",
        TierOverride::On => "on",
        TierOverride::Off => "off",
    }
}

/// A trimmed name; empty means "clear".
fn checked_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(format!(
            "`name` is longer than {MAX_NAME} characters or holds a control character"
        ));
    }
    Ok(name.to_string())
}

fn unknown_keys(map: &Map<String, Value>, known: &[&str], at: &str, warnings: &mut Vec<String>) {
    for key in map.keys().filter(|k| !known.contains(&k.as_str())) {
        warnings.push(format!("{at}: unknown field `{key}` ignored"));
    }
}
