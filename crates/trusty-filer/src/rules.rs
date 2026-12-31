//! The rule list: conditions and target folders.

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use globset::{GlobBuilder, GlobMatcher};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use crate::error::FilerError;
use crate::names::{fold_key, is_dot_name, is_package_name};

/// One rule: files that match go into a subfolder of the target.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// The conditions.
    pub when: Match,
    /// A relative folder, parts separated by `/`. `{year}`, `{month}` and
    /// `{day}` stand for the file's modification date in UTC.
    pub into: String,
}

/// The conditions of a rule. All that are set must hold; at least one is set.
///
/// Why: an unknown field is an error, because a misspelled condition would
/// otherwise be dropped and the rule would match more files.
/// What: `extensions` holds when one of them does. Case and Unicode form are
/// ignored.
/// Test: `each_condition_selects_its_files`, `bad_rules_are_refused`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Match {
    /// Glob on the path relative to the source folder. `*` stops at `/`,
    /// `**` does not.
    pub glob: Option<String>,
    /// Extensions without the dot.
    pub extensions: Vec<String>,
    /// Glob on the file name.
    pub name: Option<String>,
    /// Modified on this day or later (UTC).
    pub modified_from: Option<NaiveDate>,
    /// Modified before this day (UTC).
    pub modified_before: Option<NaiveDate>,
}

/// What the rules look at.
pub(crate) struct Subject<'a> {
    /// Path relative to the source, with `/`.
    pub rel: &'a str,
    pub name: &'a str,
    pub modified: NaiveDate,
}

impl Subject<'_> {
    /// The day of a Unix time, or `None` outside the calendar's range.
    pub(crate) fn day(unix_seconds: i64) -> Option<NaiveDate> {
        DateTime::<Utc>::from_timestamp(unix_seconds, 0).map(|t| t.date_naive())
    }
}

/// A checked rule.
pub(crate) struct Compiled {
    rule: Rule,
    glob: Option<GlobMatcher>,
    name: Option<GlobMatcher>,
    extensions: Vec<String>,
}

/// What the rules decide for one file.
#[derive(Debug, PartialEq)]
pub(crate) enum Verdict {
    /// No rule matched.
    NoRule,
    /// The file is where a rule puts it.
    InPlace,
    /// Rule `rule` (from 0) sends it into `parts`; `runner_up` matches too.
    Into {
        rule: usize,
        parts: Vec<String>,
        runner_up: Option<usize>,
    },
}

/// Checks the rule list.
pub(crate) fn compile(rules: &[Rule]) -> Result<Vec<Compiled>, FilerError> {
    rules
        .iter()
        .enumerate()
        .map(|(i, rule)| {
            Compiled::new(rule).map_err(|reason| FilerError::Rule {
                index: i + 1,
                reason,
            })
        })
        .collect()
}

/// Applies the rules to one file.
///
/// Why: first match wins, and a run on the result of a run must do nothing.
/// Only `glob` depends on where a file lies. After a move an earlier rule with
/// a `glob` can match for the first time and would move the file again.
/// What: walks the rules in order. A rule whose folder already holds the file
/// and whose other conditions hold means "in place". A match without `glob`
/// ends the walk; a match with `glob` wins only if no later rule claims the
/// file as in place. `folder` is the file's folder relative to the target, or
/// `None` when it is not under the target.
/// Test: `a_rerun_is_empty_when_an_earlier_glob_matches_the_new_place`.
pub(crate) fn decide(rules: &[Compiled], s: &Subject<'_>, folder: Option<&[String]>) -> Verdict {
    let mut winner = None;
    for (i, rule) in rules.iter().enumerate() {
        if !rule.fits_apart_from_glob(s) {
            continue;
        }
        if folder.is_some_and(|f| same_folder(f, &rule.parts(s.modified))) {
            return Verdict::InPlace;
        }
        if rule.glob_matches(s) {
            winner = winner.or(Some(i));
            if rule.glob.is_none() {
                break;
            }
        }
    }
    let Some(rule) = winner else {
        return Verdict::NoRule;
    };
    let runner_up = rules
        .iter()
        .enumerate()
        .skip(rule + 1)
        .find(|(_, r)| r.fits_apart_from_glob(s) && r.glob_matches(s))
        .map(|(i, _)| i);
    Verdict::Into {
        rule,
        parts: rules[rule].parts(s.modified),
        runner_up,
    }
}

fn same_folder(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| fold_key(a) == fold_key(b))
}

impl Compiled {
    fn new(rule: &Rule) -> Result<Self, String> {
        let when = &rule.when;
        if *when == Match::default() {
            return Err("it has no condition; use glob \"**\" to match every file".into());
        }
        if when
            .extensions
            .iter()
            .any(|e| e.is_empty() || e.starts_with('.'))
        {
            return Err("an extension is empty or starts with a dot".into());
        }
        check_into(&rule.into)?;
        Ok(Self {
            rule: rule.clone(),
            glob: when.glob.as_deref().map(matcher).transpose()?,
            name: when.name.as_deref().map(matcher).transpose()?,
            extensions: when.extensions.iter().map(|e| fold_key(e)).collect(),
        })
    }

    fn glob_matches(&self, s: &Subject<'_>) -> bool {
        self.glob.as_ref().is_none_or(|g| g.is_match(nfc(s.rel)))
    }

    fn fits_apart_from_glob(&self, s: &Subject<'_>) -> bool {
        let when = &self.rule.when;
        self.name.as_ref().is_none_or(|g| g.is_match(nfc(s.name)))
            && when.modified_from.is_none_or(|d| s.modified >= d)
            && when.modified_before.is_none_or(|d| s.modified < d)
            && (self.extensions.is_empty()
                || s.name
                    .rsplit_once('.')
                    .is_some_and(|(_, e)| self.extensions.contains(&fold_key(e))))
    }

    /// The target folder for a file of this date.
    fn parts(&self, date: NaiveDate) -> Vec<String> {
        expand(&self.rule.into, date)
            .split('/')
            .map(str::to_string)
            .collect()
    }

    /// The target folder as written.
    pub(crate) fn folder(&self) -> &str {
        &self.rule.into
    }

    /// The conditions as sentences, for the confidence record.
    pub(crate) fn reasons(&self) -> Vec<String> {
        let when = &self.rule.when;
        let mut out = Vec::new();
        if let Some(g) = &when.glob {
            out.push(format!("the path matches \"{g}\""));
        }
        if !when.extensions.is_empty() {
            out.push(format!(
                "the extension is one of: {}",
                when.extensions.join(", ")
            ));
        }
        if let Some(n) = &when.name {
            out.push(format!("the name matches \"{n}\""));
        }
        if let Some(d) = when.modified_from {
            out.push(format!("modified on {d} or later"));
        }
        if let Some(d) = when.modified_before {
            out.push(format!("modified before {d}"));
        }
        out
    }

    /// Whether the decision rests on the modification date.
    pub(crate) fn uses_date(&self) -> bool {
        self.rule.into.contains('{')
            || self.rule.when.modified_from.is_some()
            || self.rule.when.modified_before.is_some()
    }
}

fn nfc(s: &str) -> String {
    s.nfc().collect()
}

fn matcher(pattern: &str) -> Result<GlobMatcher, String> {
    GlobBuilder::new(&nfc(pattern))
        .literal_separator(true)
        .case_insensitive(true)
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|e| e.to_string())
}

fn expand(into: &str, date: NaiveDate) -> String {
    into.replace("{year}", &format!("{:04}", date.year()))
        .replace("{month}", &format!("{:02}", date.month()))
        .replace("{day}", &format!("{:02}", date.day()))
}

fn check_into(into: &str) -> Result<(), String> {
    let sample = expand(into, NaiveDate::default());
    if sample.contains(['{', '}']) {
        return Err(format!(
            "unknown field in \"{into}\"; known are {{year}}, {{month}} and {{day}}"
        ));
    }
    if sample.contains(['\0', ':', '\\']) {
        return Err(format!(
            "\"{into}\" has a character that no folder name may have"
        ));
    }
    for part in sample.split('/') {
        if part.is_empty() || part == ".." {
            return Err(format!("\"{into}\" is not a plain relative folder"));
        }
        if is_dot_name(part) {
            return Err(format!("\"{into}\" names a hidden folder"));
        }
        if is_package_name(part) {
            return Err(format!("\"{into}\" names a macOS package"));
        }
    }
    Ok(())
}
