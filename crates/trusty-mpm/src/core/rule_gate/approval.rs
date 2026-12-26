//! The exact approval: one signed file that names every change.
//!
//! Why: an approval of "the change" could be used for another one. This names
//! the repository, both commits and, per rule and path, the old and the new
//! version, scope, mode and digest, so it fits one change and nothing else.
//! What: [`Approval::expected`] is computed from the two commits, printed by
//! `tm rules approval-text`, and compared field by field with the signed file
//! by [`judge`] (check 8).
//! Test: this file's unit tests; `tests/rule_gate_exact.rs`.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use super::error::{GateError, is_hidden, refuse, refuse_all, shown};
use super::pin::{Pin, Repository};
use super::signature::Verified;

const FORMAT: &str = "trusty-rules-approval/1";

/// What a rule says about a file it owns, in one commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    /// None only for the register itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// The git file mode.
    pub mode: String,
    pub sha256: String,
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(version) = self.version {
            write!(f, "version {version} ")?;
        }
        if let Some(scope) = &self.scope {
            write!(f, "scope {scope:?} ")?;
        }
        write!(f, "mode {} sha256 {}", self.mode, self.sha256)
    }
}

/// One difference: a rule and one of its files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub rule: String,
    pub path: String,
    /// None when the rule did not own the file in the baseline.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old: Option<State>,
    /// None when the rule does not own the file in the candidate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new: Option<State>,
}

impl fmt::Display for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let show = |state: &Option<State>| match state {
            Some(state) => state.to_string(),
            None => "absent".to_owned(),
        };
        let (old, new) = (show(&self.old), show(&self.new));
        let line = format!(
            "rule {} path {} | old: {old} | new: {new}",
            self.rule, self.path
        );
        f.write_str(&shown(&line))
    }
}

/// `text` as a TOML string in which every hidden character is an escape.
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if is_hidden(c) => out.push_str(&format!("\\U{:08x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The text the approver signs.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    format: String,
    project: String,
    approver: String,
    baseline: String,
    candidate: String,
    repository: Repository,
    pub changes: Vec<Change>,
}

impl Approval {
    /// The one approval that fits `changes` between the pin and `candidate`.
    pub(super) fn expected(pin: &Pin, candidate: &str, changes: Vec<Change>) -> Self {
        Self {
            format: FORMAT.into(),
            project: pin.project.clone(),
            approver: pin.approver.clone(),
            baseline: pin.baseline.clone(),
            candidate: candidate.into(),
            repository: pin.repository.clone(),
            changes,
        }
    }

    /// The exact text to sign as `approval.toml`.
    ///
    /// Why: the check compares bytes, so the layout is written here and does
    /// not depend on a library's version.
    /// Test: `the_printed_text_is_read_back_the_same`.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for (key, value) in [
            ("format", &self.format),
            ("project", &self.project),
            ("approver", &self.approver),
            ("baseline", &self.baseline),
            ("candidate", &self.candidate),
        ] {
            out.push_str(&format!("{key} = {}\n", quoted(value)));
        }
        out.push_str(&format!(
            "\n[repository]\nname = {}\nfirst_commit = {}\n",
            quoted(&self.repository.name),
            quoted(&self.repository.first_commit)
        ));
        for change in &self.changes {
            out.push_str(&format!(
                "\n[[changes]]\nrule = {}\npath = {}\n",
                quoted(&change.rule),
                quoted(&change.path)
            ));
            for (side, state) in [("old", &change.old), ("new", &change.new)] {
                let Some(state) = state else { continue };
                out.push_str(&format!("\n[changes.{side}]\n"));
                if let Some(version) = state.version {
                    out.push_str(&format!("version = {version}\n"));
                }
                if let Some(scope) = &state.scope {
                    out.push_str(&format!("scope = {}\n", quoted(scope)));
                }
                out.push_str(&format!(
                    "mode = {}\nsha256 = {}\n",
                    quoted(&state.mode),
                    quoted(&state.sha256)
                ));
            }
        }
        out
    }

    fn parse(bytes: &[u8]) -> Result<Self, GateError> {
        let bad = |fault: String| refuse(8, format!("approval.toml {fault}"));
        let text = std::str::from_utf8(bytes).map_err(|_| bad("is not UTF-8".into()))?;
        // The format first: a ruleset offered as an approval is named as such.
        let table: toml::Table =
            toml::from_str(text).map_err(|e| bad(format!("is malformed: {e}")))?;
        let format = table.get("format").and_then(toml::Value::as_str);
        if format != Some(FORMAT) {
            let format = format.unwrap_or_default();
            return Err(bad(format!("has format {format:?}, not {FORMAT:?}")));
        }
        toml::from_str(text).map_err(|e| bad(format!("is malformed: {e}")))
    }
}

/// Check 8: a change needs the approver's signature under exactly `expected`.
///
/// What: with no change and no file there is nothing to approve. A file that
/// is there must fit, also when no rule changed. Lists every difference; when
/// there is none, the bytes must be those of [`Approval::text`], so no comment
/// can tell the signer something else.
/// Test: `an_approval_with_an_added_comment_is_refused`,
/// `an_approval_with_any_other_content_is_refused`.
pub(super) fn judge(expected: &Approval, signed: Option<&Verified>) -> Result<(), GateError> {
    let Some(signed) = signed else {
        if expected.changes.is_empty() {
            return Ok(());
        }
        let findings = expected.changes.iter();
        let findings = findings.map(|change| format!("no approval for {change}"));
        return Err(refuse_all(8, findings.collect()));
    };
    if signed.principal != expected.approver {
        return Err(refuse(
            8,
            format!(
                "{:?} signed the approval, but the approver is {:?}",
                signed.principal, expected.approver
            ),
        ));
    }
    let given = Approval::parse(&signed.bytes)?;
    let mut findings = Vec::new();
    let (is, was) = (&given.repository, &expected.repository);
    for (field, given, wanted) in [
        ("project", &given.project, &expected.project),
        ("approver", &given.approver, &expected.approver),
        ("repository name", &is.name, &was.name),
        ("first commit", &is.first_commit, &was.first_commit),
        ("baseline", &given.baseline, &expected.baseline),
        ("candidate", &given.candidate, &expected.candidate),
    ] {
        if given != wanted {
            findings.push(format!("the approval has {field} {given}, not {wanted}"));
        }
    }
    let mut named: BTreeMap<(&str, &str), &Change> = BTreeMap::new();
    for change in &given.changes {
        let key = (change.rule.as_str(), change.path.as_str());
        if named.insert(key, change).is_some() {
            findings.push(format!(
                "the approval names rule {} path {} twice",
                key.0, key.1
            ));
        }
    }
    for change in &expected.changes {
        match named.remove(&(change.rule.as_str(), change.path.as_str())) {
            None => findings.push(format!("the approval does not name {change}")),
            Some(given) if given != change => {
                findings.push(format!("the approval says {given}"));
                findings.push(format!("the commits hold {change}"));
            }
            Some(_) => {}
        }
    }
    for change in named.values() {
        findings.push(format!(
            "the approval names a change that is not there: {change}"
        ));
    }
    let text = expected.text();
    if findings.is_empty() && signed.bytes != text.as_bytes() {
        let given = signed.bytes.split(|b| *b == b'\n');
        let same = given.zip(text.split('\n'));
        let line = same.take_while(|(a, b)| *a == b.as_bytes()).count() + 1;
        findings.push(format!(
            "approval.toml is not byte for byte what approval-text prints; \
             the first difference is in line {line}"
        ));
    }
    if findings.is_empty() {
        Ok(())
    } else {
        Err(refuse_all(8, findings))
    }
}

#[cfg(test)]
mod tests {
    use super::super::pin::tests::pin;
    use super::*;

    fn state(version: u64, scope: &str, digest: char) -> Option<State> {
        Some(State {
            version: Some(version),
            scope: Some(scope.into()),
            mode: "100644".into(),
            sha256: digest.to_string().repeat(64),
        })
    }

    fn sample() -> Approval {
        let changes = vec![
            Change {
                rule: "R-1".into(),
                path: "src/a".into(),
                old: state(1, "some \"parcels\"", '1'),
                new: state(2, "all", '2'),
            },
            Change {
                rule: "R-2".into(),
                path: "src/b".into(),
                old: None,
                new: state(1, "all", '3'),
            },
        ];
        Approval::expected(&pin(), &"c".repeat(40), changes)
    }

    fn signed(text: &str) -> Verified {
        Verified {
            bytes: text.as_bytes().to_vec(),
            principal: "rules-signer".into(),
            fingerprint: "SHA256:toy".into(),
        }
    }

    #[test]
    fn the_printed_text_is_read_back_the_same() {
        let approval = sample();
        let text = approval.text();
        assert_eq!(Approval::parse(text.as_bytes()).expect("parses"), approval);
        let mut odd = sample();
        odd.changes[0].path = "a\u{ad}\n\\\"\u{e0041}é".into();
        let shown = odd.text();
        assert!(
            shown.contains(r#"path = "a\U000000ad\U0000000a\\\"\U000e0041é""#),
            "{shown}"
        );
        assert_eq!(Approval::parse(shown.as_bytes()).expect("parses"), odd);
        assert!(!odd.changes[0].to_string().chars().any(is_hidden));
        judge(&approval, Some(&signed(&text))).expect("fits");
    }

    #[test]
    fn an_approval_with_any_other_content_is_refused() {
        let approval = sample();
        let text = approval.text();
        let block = text.rfind("[[changes]]").expect("a change");
        let refused = |text: &str, needle: &str| {
            let error = judge(&approval, Some(&signed(text))).expect_err(needle);
            assert!(error.to_string().starts_with("REFUSE check 8: "), "{error}");
            assert!(error.to_string().contains(needle), "{needle}: {error}");
        };
        let one = "1".repeat(64);
        for (from, to, needle) in [
            (
                "trusty-rules-approval/1",
                "trusty-rules/1",
                "has format \"trusty-rules/1\"",
            ),
            ("\"parcels\"\n", "\"letters\"\n", "project letters"),
            ("\"rules-signer\"", "\"pilot\"", "approver pilot"),
            ("parcels-engine", "other", "repository name other"),
            (
                &format!("first_commit = \"{}\"", "a".repeat(40)),
                "first_commit = \"x\"",
                "first commit x",
            ),
            (
                &format!("baseline = \"{}\"", "a".repeat(40)),
                "baseline = \"b\"",
                "baseline b",
            ),
            (
                &format!("candidate = \"{}\"", "c".repeat(40)),
                "candidate = \"d\"",
                "candidate d",
            ),
            ("version = 2", "version = 3", "says rule R-1 path src/a"),
            ("version = 2\n", "", "says rule R-1 path src/a"),
            ("scope = \"all\"", "scope = \"more\"", "scope \"more\""),
            ("100644", "100755", "mode 100755"),
            (&one, "1", "sha256 1 "),
            (
                "\"src/b\"",
                "\"src/c\"",
                "does not name rule R-2 path src/b",
            ),
            ("\"src/b\"", "\"src/c\"", "not there: rule R-2 path src/c"),
            ("\"R-2\"", "\"R-3\"", "not there: rule R-3"),
            ("version = 2", "version = 2\nnote = 1", "malformed"),
            ("format =", "format = \"x\"\nformat =", "malformed"),
        ] {
            assert!(text.contains(from), "{from} in {text}");
            refused(&text.replacen(from, to, 1), needle);
        }
        refused(&text[..block], "does not name rule R-2");
        refused(&format!("{text}{}", &text[block..]), "R-2 path src/b twice");
        refused("", "has format \"\"");

        // The same content in another layout.
        refused(
            &format!("# one word more\n{text}"),
            "difference is in line 1",
        );
        refused(&format!("{text}\n"), "not byte for byte");
        refused(
            &text.replacen("format = ", "format  = ", 1),
            "not byte for byte",
        );
        refused(&text.replace('\n', "\r\n"), "difference is in line 1");

        let mut other = signed(&text);
        other.principal = "pilot".into();
        let error = judge(&approval, Some(&other)).expect_err("another signer");
        assert_eq!(
            error.to_string(),
            "REFUSE check 8: \"pilot\" signed the approval, but the approver is \"rules-signer\""
        );
        let error = judge(&approval, None).expect_err("no approval");
        assert!(
            error
                .to_string()
                .contains("no approval for rule R-1 path src/a"),
            "{error}"
        );
        let none = Approval::expected(&pin(), &"c".repeat(40), Vec::new());
        judge(&none, None).expect("nothing to approve");
        judge(&none, Some(&signed(&text))).expect_err("an approval of another change");
    }
}
