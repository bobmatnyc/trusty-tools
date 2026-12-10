//! The issue-scan rule file: parse, validate and compile once.
//!
//! Why: rules are data so a rule edit is reviewable on its own and the log can
//! name the exact rule version that matched.
//! What: [`RULES_TOML`] embeds `assets/issue_scan_rules.toml`; [`parse`]
//! validates it into a [`RuleSet`]; [`ruleset`] caches the embedded set for
//! the process. A bad embedded file is caught by the bundle test; at run time
//! it is a [`ScanError`] the read site turns into a warning (fail open).
//! Test: `the_bundled_rule_file_parses_with_pi_001_to_pi_012`,
//! `a_malformed_rule_is_refused_with_its_id`.

use std::sync::OnceLock;

use regex::{Regex, RegexBuilder};
use serde::Deserialize;

use super::{ScanError, Severity};

/// The embedded rule file.
pub const RULES_TOML: &str = include_str!("../../assets/issue_scan_rules.toml");

/// Compiled-regex size ceiling; the rules are far below it.
const REGEX_SIZE_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFile {
    ruleset_version: u32,
    rule: Vec<RuleDef>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Regex,
    Literal,
    Unicode,
}

/// Which part of a text a rule reads.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// Outside fenced code blocks.
    #[default]
    Prose,
    /// The whole text.
    All,
    /// Inside `<!-- ... -->` comments outside fenced code.
    HtmlComment,
}

/// A named exemption for a Unicode-class rule.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Exempt {
    /// U+FEFF at offset 0.
    LeadingBom,
    /// U+200C..U+200F beside a non-ASCII letter (Persian, Indic, Hebrew text).
    ScriptJoiner,
    /// U+200D between two emoji.
    EmojiJoiner,
    /// Tag characters completing a subdivision flag after U+1F3F4.
    FlagTag,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleDef {
    id: String,
    version: u32,
    kind: Kind,
    severity: Severity,
    #[serde(default)]
    scope: Scope,
    #[serde(default)]
    pattern: Option<String>,
    #[serde(default)]
    ranges: Vec<[u32; 2]>,
    #[serde(default)]
    exempt: Vec<Exempt>,
    #[serde(default)]
    allow_hosts: Vec<String>,
    #[serde(default)]
    not_after: Vec<String>,
    #[serde(default)]
    #[allow(dead_code)] // read by humans; kept so deny_unknown_fields accepts it
    note: String,
}

/// How a rule matches.
#[derive(Debug)]
pub enum Matcher {
    /// A compiled regex (regex and literal kinds).
    Text(Regex),
    /// Inclusive code-point ranges with exemptions.
    Unicode {
        /// The ranges.
        ranges: Vec<(u32, u32)>,
        /// The exemptions.
        exempt: Vec<Exempt>,
    },
}

/// One compiled rule.
#[derive(Debug)]
pub struct Rule {
    /// `PI-<nnn>`.
    pub id: String,
    /// The rule's version.
    pub version: u32,
    /// Its severity.
    pub severity: Severity,
    /// What part of the text it reads.
    pub scope: Scope,
    /// The matcher.
    pub matcher: Matcher,
    /// Hosts (lowercase) whose `host` capture voids a match.
    pub allow_hosts: Vec<String>,
    /// Prefixes that void a match directly after them.
    pub not_after: Vec<String>,
}

/// The validated, compiled rule file.
#[derive(Debug)]
pub struct RuleSet {
    /// `ruleset_version` from the file.
    pub version: u32,
    /// The rules, in file order.
    pub rules: Vec<Rule>,
}

/// The embedded rule set, compiled once per process.
///
/// Test: `the_bundled_rule_file_parses_with_pi_001_to_pi_012`.
pub fn ruleset() -> Result<&'static RuleSet, ScanError> {
    static SET: OnceLock<Result<RuleSet, String>> = OnceLock::new();
    SET.get_or_init(|| parse(RULES_TOML).map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| ScanError::RuleFile(e.clone()))
}

/// Parse and compile a rule file.
///
/// What: refuses an id not shaped `PI-<3 digits>`, a duplicate id, a version
/// of 0, a text rule without a pattern or a pattern that does not compile, and
/// a Unicode rule without ranges or with a reversed range.
/// Test: `a_malformed_rule_is_refused_with_its_id`.
pub fn parse(text: &str) -> Result<RuleSet, ScanError> {
    let file: RuleFile = toml::from_str(text).map_err(|e| ScanError::RuleFile(e.to_string()))?;
    if file.ruleset_version == 0 {
        return Err(ScanError::RuleFile(
            "ruleset_version must be at least 1".into(),
        ));
    }
    let mut rules: Vec<Rule> = Vec::with_capacity(file.rule.len());
    for def in file.rule {
        let bad = |detail: &str| ScanError::Rule {
            id: def.id.clone(),
            detail: detail.to_string(),
        };
        let shaped = def.id.len() == 6
            && def.id.starts_with("PI-")
            && def.id[3..].bytes().all(|b| b.is_ascii_digit());
        if !shaped {
            return Err(bad("id must be PI-<3 digits>"));
        }
        if rules.iter().any(|r| r.id == def.id) {
            return Err(bad("duplicate id"));
        }
        if def.version == 0 {
            return Err(bad("version must be at least 1"));
        }
        let matcher = match def.kind {
            Kind::Regex | Kind::Literal => {
                let pattern = def.pattern.as_deref().ok_or_else(|| bad("no pattern"))?;
                let source = if def.kind == Kind::Literal {
                    format!("(?i){}", regex::escape(pattern))
                } else {
                    pattern.to_string()
                };
                let re = RegexBuilder::new(&source)
                    .size_limit(REGEX_SIZE_LIMIT)
                    .build()
                    .map_err(|e| bad(&e.to_string()))?;
                Matcher::Text(re)
            }
            Kind::Unicode => {
                if def.ranges.is_empty() || def.ranges.iter().any(|[a, b]| a > b) {
                    return Err(bad("unicode rule needs non-empty, ordered ranges"));
                }
                Matcher::Unicode {
                    ranges: def.ranges.iter().map(|[a, b]| (*a, *b)).collect(),
                    exempt: def.exempt.clone(),
                }
            }
        };
        rules.push(Rule {
            id: def.id,
            version: def.version,
            severity: def.severity,
            scope: def.scope,
            matcher,
            allow_hosts: def.allow_hosts.iter().map(|h| h.to_lowercase()).collect(),
            not_after: def.not_after,
        });
    }
    Ok(RuleSet {
        version: file.ruleset_version,
        rules,
    })
}
