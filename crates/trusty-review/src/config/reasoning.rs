//! `[models.reviewer.reasoning_by_model]`: one reasoning setting per model id.
//!
//! Why: a typed table read by serde fails the whole `TomlFile` parse on one
//! bad value, and `load_toml_file` then drops the entire config file to
//! defaults (REV-511 fail-open). A bad reasoning value must instead fail the
//! review with an error naming the model (#13849).
//! What: [`ReviewerReasoning`] keeps the table as raw TOML, so any value
//! parses; [`ReviewerReasoning::setting_for`] validates one entry's shape into
//! a [`ReasoningSetting`]. Whether the model can take it is checked later, in
//! `pipeline::reasoning`, once the provider and output cap are known.
//! Test: `reasoning_table_parses_without_touching_other_config`,
//! `reasoning_setting_shape_errors_name_the_model`,
//! `reasoning_setting_reads_each_kind` in `config_tests.rs`.

use crate::llm::reasoning::{ReasoningEffort, ReasoningError, ReasoningSetting};

/// What an entry may hold, quoted in every shape error.
const SHAPE: &str =
    "set exactly one of `budget_tokens = N` or `effort = \"low\" | \"medium\" | \"high\"`";

/// The reviewer's per-model reasoning table, as the config file wrote it.
///
/// Why: see the module doc; the raw value keeps a bad entry from discarding
/// the rest of the file.
/// What: `None` when the table is absent. Lookup is by the exact model id,
/// as for `[models.reviewer.max_tokens_by_model]`.
/// Test: `reasoning_table_parses_without_touching_other_config`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReviewerReasoning {
    table: Option<toml::Value>,
}

impl ReviewerReasoning {
    /// Wrap the raw `reasoning_by_model` value.
    pub fn from_raw(table: Option<toml::Value>) -> Self {
        Self { table }
    }

    /// The reasoning setting for exactly `model`.
    ///
    /// Why: an entry the reviewer cannot read must stop the review, not be
    /// skipped.
    /// What: `Ok(None)` when the table is absent or has no entry for `model`.
    /// Errors when the table is not a table (every model then fails, since no
    /// entry can be read), when the entry is not a table, holds both keys,
    /// neither, or another key, when `budget_tokens` is not a positive integer,
    /// or when `effort` is not `low`, `medium` or `high`.
    /// Test: `reasoning_setting_shape_errors_name_the_model`,
    /// `reasoning_setting_reads_each_kind`.
    pub fn setting_for(&self, model: &str) -> Result<Option<ReasoningSetting>, ReasoningError> {
        let Some(table) = &self.table else {
            return Ok(None);
        };
        let Some(table) = table.as_table() else {
            return Err(ReasoningError::new(
                model,
                "`reasoning_by_model` must be a table keyed by the exact model id",
            ));
        };
        let Some(entry) = table.get(model) else {
            return Ok(None);
        };
        parse_entry(model, entry).map(Some)
    }
}

/// Parse one entry into a setting, or say what is wrong with it.
fn parse_entry(model: &str, entry: &toml::Value) -> Result<ReasoningSetting, ReasoningError> {
    let err = |what: String| ReasoningError::new(model, format!("{what}; {SHAPE}"));
    let Some(entry) = entry.as_table() else {
        return Err(err("the entry is not a table".to_string()));
    };
    if let Some(key) = entry
        .keys()
        .find(|k| !matches!(k.as_str(), "budget_tokens" | "effort"))
    {
        return Err(err(format!("unknown key `{key}`")));
    }
    match (entry.get("budget_tokens"), entry.get("effort")) {
        (Some(_), Some(_)) => Err(err("both `budget_tokens` and `effort` are set".to_string())),
        (None, None) => Err(err(
            "neither `budget_tokens` nor `effort` is set".to_string()
        )),
        (Some(budget), None) => budget
            .as_integer()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n > 0)
            .map(ReasoningSetting::BudgetTokens)
            .ok_or_else(|| {
                err(format!(
                    "`budget_tokens = {budget}` is not a positive integer"
                ))
            }),
        (None, Some(effort)) => effort
            .as_str()
            .and_then(ReasoningEffort::parse)
            .map(ReasoningSetting::Effort)
            .ok_or_else(|| {
                err(format!(
                    "`effort = {effort}` is not one of low, medium, high"
                ))
            }),
    }
}
