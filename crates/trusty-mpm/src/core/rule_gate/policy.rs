//! The signed ruleset, `rules.toml`: its shape and its own validity.
//!
//! What: [`parse`] reads bytes whose signature is already verified and refuses
//! an unknown field, a malformed id or path, and an empty rule set.
//! [`Ruleset::accept`] compares project, signer and expiry with the request.
//! Test: this file's unit tests.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component, Path};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::error::{GateError, refuse};

/// A ruleset judged by results: a driven path may change without approval.
const FORMAT: &str = "trusty-rules/1";
/// The same fields for a project whose rule changes need an exact approval.
pub(super) const EXACT_FORMAT: &str = "trusty-rules-exact/1";

/// One field of an input: text, a whole number or a flag. Never a float.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Scalar {
    Flag(bool),
    Whole(i64),
    Text(String),
}

/// One adapter input. Sorted keys make equal inputs compare equal.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Input(pub BTreeMap<String, Scalar>);

impl fmt::Display for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("{")?;
        for (n, (name, value)) in self.0.iter().enumerate() {
            let comma = if n > 0 { "," } else { "" };
            match value {
                Scalar::Flag(v) => write!(f, "{comma}{name}:{v}")?,
                Scalar::Whole(v) => write!(f, "{comma}{name}:{v}")?,
                Scalar::Text(v) => write!(f, "{comma}{name}:{v:?}")?,
            }
        }
        f.write_str("}")
    }
}

/// How a changed path is judged. A later variant wins an overlap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Not judged, and removed from the tree the adapter sees.
    Exempt,
    /// Judged by the results of the adapter.
    Driven,
    /// Must not change.
    Locked,
}

/// One surface: the paths a glob names and how they are judged.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Surface {
    pub glob: String,
    pub mode: Mode,
}

/// One signed example: this input gives this result.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Example {
    pub input: Input,
    pub expected: i64,
    pub source: String,
}

/// One rule and its examples.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    pub statement: String,
    pub scope: String,
    /// The id of the earlier rule this one replaces.
    pub replaces: Option<String>,
    pub examples: Vec<Example>,
}

/// The signed ruleset.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ruleset {
    pub format: String,
    pub project: String,
    pub version: u64,
    pub signer: String,
    /// RFC 3339 with a zone.
    pub expires: String,
    pub baseline: String,
    /// The one candidate whose results may differ from the baseline.
    pub head: Option<String>,
    /// Program and arguments that start the adapter.
    pub adapter_command: Vec<String>,
    /// Policy-relative path to SHA-256, for every file under `adapter/`.
    pub adapter: BTreeMap<String, String>,
    /// The same for `scenarios/`.
    pub scenarios: BTreeMap<String, String>,
    pub surfaces: Vec<Surface>,
    pub rules: Vec<Rule>,
}

/// Whether `text` is a project slug.
pub fn is_slug(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn is_lower_hex(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn is_commit_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && is_lower_hex(text)
}

pub(super) fn is_sha256(text: &str) -> bool {
    text.len() == 64 && is_lower_hex(text)
}

/// Whether `text` is a plain relative path inside `folder`.
fn is_path_in(text: &str, folder: &str) -> bool {
    let path = Path::new(text);
    path.starts_with(folder)
        && path.components().count() > 1
        && path.components().all(|c| matches!(c, Component::Normal(_)))
        && !text.contains("//")
        && !text.contains("/./")
        && !text.ends_with('/')
}

/// Read a ruleset from bytes whose signature is verified.
///
/// Test: `a_malformed_ruleset_is_refused`.
pub fn parse(bytes: &[u8]) -> Result<Ruleset, GateError> {
    let text = std::str::from_utf8(bytes).map_err(|_| refuse(1, "rules.toml is not UTF-8"))?;
    let rules: Ruleset =
        toml::from_str(text).map_err(|e| refuse(1, format!("rules.toml is malformed: {e}")))?;
    match rules.fault() {
        Some(fault) => Err(refuse(1, fault)),
        None => Ok(rules),
    }
}

impl Ruleset {
    /// Whether this ruleset asks for an exact approval of every rule change.
    pub fn exact(&self) -> bool {
        self.format == EXACT_FORMAT
    }

    /// The first reason this ruleset is not valid by itself.
    fn fault(&self) -> Option<String> {
        if self.format != FORMAT && !self.exact() {
            return Some(format!("format is {:?}, not {FORMAT:?}", self.format));
        }
        if !is_slug(&self.project) {
            return Some(format!("project {:?} is not a slug", self.project));
        }
        if !is_commit_id(&self.baseline) {
            return Some("baseline is not a full commit id".into());
        }
        if self.head.as_deref().is_some_and(|h| !is_commit_id(h)) {
            return Some("head is not a full commit id".into());
        }
        if self.rules.is_empty() || self.adapter.is_empty() {
            return Some("rules and adapter must not be empty".into());
        }
        for rule in &self.rules {
            if rule.examples.is_empty() {
                return Some(format!("rule {} has no example", rule.id));
            }
            // The signer reads these, so an empty one is a mistake.
            let blank = |text: &str| text.trim().is_empty();
            if [&rule.id, &rule.statement, &rule.scope]
                .into_iter()
                .chain(rule.examples.iter().map(|e| &e.source))
                .any(|text| blank(text))
            {
                return Some(format!(
                    "rule {:?} has an empty id, statement, scope or source",
                    rule.id
                ));
            }
        }
        for (folder, files) in [("adapter", &self.adapter), ("scenarios", &self.scenarios)] {
            for (path, digest) in files {
                if !is_path_in(path, folder) {
                    return Some(format!("{path:?} is not a file path in {folder}/"));
                }
                if !is_sha256(digest) {
                    return Some(format!("the digest of {path:?} is not a SHA-256"));
                }
            }
        }
        // An absolute program does not depend on a search path.
        let absolute = |p: &String| Path::new(p).is_absolute();
        if !self.adapter_command.first().is_some_and(absolute) {
            return Some("adapter_command must start with an absolute path".into());
        }
        if !self.adapter_command[1..]
            .iter()
            .any(|a| self.adapter.contains_key(a))
        {
            return Some("adapter_command must name a file listed in adapter".into());
        }
        None
    }

    /// Whether this ruleset answers for `project`, `principal` and `now`.
    ///
    /// Test: `project_signer_and_expiry_are_compared`.
    pub fn accept(
        &self,
        project: &str,
        principal: &str,
        now: DateTime<Utc>,
    ) -> Result<(), GateError> {
        if self.project != project {
            return Err(refuse(
                1,
                format!(
                    "the ruleset is for project {:?}, not {project:?}",
                    self.project
                ),
            ));
        }
        if self.signer != principal {
            return Err(refuse(
                1,
                format!("signer is {:?}, but {principal:?} signed", self.signer),
            ));
        }
        let expires = DateTime::parse_from_rfc3339(&self.expires)
            .map_err(|e| refuse(1, format!("expires is not RFC 3339 with a zone: {e}")))?;
        if expires <= now {
            return Err(refuse(
                1,
                format!("the ruleset expired at {}", self.expires),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A valid ruleset on toy parcel rules.
    pub(crate) fn sample() -> String {
        let digest = "0".repeat(64);
        let baseline = "a".repeat(40);
        format!(
            r#"format = "trusty-rules/1"
project = "parcels"
version = 1
signer = "rules-signer"
expires = "2100-01-01T00:00:00Z"
baseline = "{baseline}"
adapter_command = ["/bin/sh", "adapter/run.sh"]
adapter = {{ "adapter/run.sh" = "{digest}" }}
scenarios = {{ "scenarios/more.json" = "{digest}" }}
surfaces = [{{ glob = "src/**", mode = "driven" }}]

[[rules]]
id = "R-1"
statement = "A heavy parcel costs more."
scope = "standard parcels"
examples = [
  {{ input = {{ weight_kg = 5, kind = "standard" }}, expected = 0, source = "toy" }},
  {{ input = {{ weight_kg = 6, kind = "standard" }}, expected = 700, source = "toy" }},
]
"#
        )
    }

    #[track_caller]
    fn refused(text: &str, needle: &str) {
        match parse(text.as_bytes()) {
            Err(GateError::Refused(r)) => {
                assert_eq!(r.check, 1);
                assert!(r.findings[0].contains(needle), "{needle}: {r}");
            }
            other => panic!("expected a refusal naming {needle:?}, got {other:?}"),
        }
    }

    #[test]
    fn a_valid_ruleset_parses() {
        let rules = parse(sample().as_bytes()).expect("the sample is valid");
        assert_eq!(rules.head, None);
        assert_eq!(
            rules.rules[0].examples[1].input.to_string(),
            r#"{kind:"standard",weight_kg:6}"#
        );
    }

    #[test]
    fn a_malformed_ruleset_is_refused() {
        let good = sample();
        let digest = "0".repeat(64);
        let baseline = "a".repeat(40);
        for (from, to, needle) in [
            ("version = 1", "version = ", "malformed"),
            ("version = 1", "version = 1\nextra = 1", "extra"),
            ("trusty-rules/1", "trusty-rules/2", "format"),
            ("\"parcels\"", "\"Parcels!\"", "slug"),
            (baseline.as_str(), "abc", "baseline"),
            ("version = 1", "version = 1\nhead = \"main\"", "head"),
            ("expected = 700", "expected = 7.5", "malformed"),
            ("weight_kg = 6", "weight_kg = 6.5", "malformed"),
            ("\"scenarios/more.json\"", "\"scenarios/../x\"", "scenarios"),
            ("\"scenarios/more.json\"", "\"/etc/hosts\"", "scenarios"),
            (digest.as_str(), "00", "SHA-256"),
            ("\"/bin/sh\"", "\"sh\"", "absolute"),
            ("\"standard parcels\"", "\" \"", "scope"),
            ("\"/bin/sh\", \"adapter/run.sh\"", "\"/bin/sh\"", "listed"),
        ] {
            assert!(good.contains(from), "{from}");
            refused(&good.replace(from, to), needle);
        }
        let no_examples = good.split("examples = [").next().unwrap_or_default();
        refused(&format!("{no_examples}examples = []\n"), "no example");
    }

    #[test]
    fn project_signer_and_expiry_are_compared() {
        let rules = parse(sample().as_bytes()).expect("the sample is valid");
        let now = Utc::now();
        assert!(rules.accept("parcels", "rules-signer", now).is_ok());
        assert!(rules.accept("letters", "rules-signer", now).is_err());
        assert!(rules.accept("parcels", "someone-else", now).is_err());
        let mut old = rules.clone();
        old.expires = "2001-01-01T00:00:00Z".into();
        assert!(old.accept("parcels", "rules-signer", now).is_err());
        old.expires = "2100-01-01T00:00:00".into();
        assert!(old.accept("parcels", "rules-signer", now).is_err());
    }
}
