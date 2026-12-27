//! The pin of a project with exact approvals: baseline, approver, surfaces.
//!
//! Why: the candidate and the policy folder must not choose what they are
//! compared with, who approves, or which paths hold rules.
//! What: [`load`] reads `<signers_root>/<project>/pin.toml`, beside the signer
//! list. Its presence alone turns exact approvals on for the project. Nothing
//! in the gate writes it: a person moves `baseline` and `ruleset`.
//! Test: this file's unit tests; `tests/rule_gate_exact.rs`.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::changes::Surfaces;
use super::error::{GateError, refuse, refuse_all, tool};
use super::git::Repo;
use super::policy::{Mode, Ruleset, Surface, is_commit_id, is_sha256};
use super::policy_files::sha256_hex;
use super::signature::{Verified, keep_outside, read_if_present};

/// The pin's file name in the project's signer folder.
pub const PIN_FILE: &str = "pin.toml";
const FORMAT: &str = "trusty-rules-pin/1";

/// Which repository a pin or an approval speaks of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Repository {
    /// The name the rule register gives the repository.
    pub name: String,
    /// The first commit of its history, along first parents.
    pub first_commit: String,
}

/// The one version an exact rollback may return to.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Previous {
    /// The commit that was the pinned baseline.
    pub commit: String,
    /// SHA-256 of the `rules.toml` that was pinned with it.
    pub ruleset: String,
}

/// The pin of one project.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    format: String,
    pub project: String,
    pub repository: Repository,
    /// The promoted commit every change is compared with.
    pub baseline: String,
    /// SHA-256 of the one `rules.toml` that is valid now.
    pub ruleset: String,
    /// The one name in the signer list whose signature counts.
    pub approver: String,
    /// `SHA256:...` of the one key that may sign under that name.
    pub approver_fingerprint: String,
    /// The version pinned directly before this one, when a return to it needs
    /// no new approval.
    pub previous: Option<Previous>,
    /// Path of the rule register in the repository.
    pub register: String,
    /// Which paths hold rules (`locked`) and which do not (`exempt`).
    pub surfaces: Vec<Surface>,
}

/// Read the pin of `project`, or `None` when the project has none.
///
/// What: anything but an absent file or a valid pin is a tool error. A pin
/// inside one of `places` is one too.
/// Test: `a_pin_that_is_not_valid_is_a_tool_error`.
pub fn load(
    signers_root: &Path,
    project: &str,
    places: &[(&str, &Path)],
) -> Result<Option<Pin>, GateError> {
    let path = signers_root.join(project).join(PIN_FILE);
    let Some(bytes) = read_if_present(&path)? else {
        return Ok(None);
    };
    keep_outside("pin", &path, places)?;
    parse(&bytes, project)
        .map(Some)
        .map_err(|fault| tool(format!("pin {}: {fault}", path.display())))
}

/// The error of a project that needs a pin and has none.
pub fn missing(signers_root: &Path, project: &str) -> GateError {
    let path = signers_root.join(project).join(PIN_FILE);
    tool(format!(
        "there is no pin {}; only --results-only runs without one",
        path.display()
    ))
}

/// Whether `text` is a key fingerprint as `ssh-keygen -l` prints it.
fn is_fingerprint(text: &str) -> bool {
    let base64 = |b: u8| b.is_ascii_alphanumeric() || b == b'+' || b == b'/';
    text.strip_prefix("SHA256:")
        .is_some_and(|digest| digest.len() == 43 && digest.bytes().all(base64))
}

fn parse(bytes: &[u8], project: &str) -> Result<Pin, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "it is not UTF-8")?;
    let pin: Pin = toml::from_str(text).map_err(|e| format!("it is malformed: {e}"))?;
    if pin.format != FORMAT {
        return Err(format!("format is {:?}, not {FORMAT:?}", pin.format));
    }
    if pin.project != project {
        return Err(format!("it is for project {:?}", pin.project));
    }
    for (name, id) in [
        ("baseline", &pin.baseline),
        ("first_commit", &pin.repository.first_commit),
    ] {
        if !is_commit_id(id) {
            return Err(format!("{name} is not a full commit id"));
        }
    }
    if !is_sha256(&pin.ruleset) {
        return Err("ruleset is not a SHA-256".into());
    }
    for (name, text) in [
        ("approver", &pin.approver),
        ("repository name", &pin.repository.name),
    ] {
        if text.trim().is_empty() {
            return Err(format!("the {name} is empty"));
        }
    }
    if !is_fingerprint(&pin.approver_fingerprint) {
        return Err("approver_fingerprint is not SHA256: and 43 characters of base64".into());
    }
    if let Some(previous) = &pin.previous {
        if !is_commit_id(&previous.commit) || !is_sha256(&previous.ruleset) {
            return Err("previous needs a full commit id and the SHA-256 of a ruleset".into());
        }
        if previous.commit == pin.baseline || previous.ruleset == pin.ruleset {
            return Err("previous names the present baseline or ruleset".into());
        }
    }
    // A driven path is judged by examples only, which exact approvals exclude.
    if let Some(driven) = pin.surfaces.iter().find(|s| s.mode == Mode::Driven) {
        return Err(format!(
            "surface {:?} is driven; use locked or exempt",
            driven.glob
        ));
    }
    let surfaces = Surfaces::compile(&pin.surfaces).map_err(|e| match e {
        GateError::Refused(refusal) => refusal.findings.join("; "),
        GateError::Tool(message) => message,
    })?;
    if surfaces.mode(&pin.register) != Some(Mode::Locked) {
        return Err(format!("no surface locks the register {}", pin.register));
    }
    Ok(pin)
}

impl Pin {
    /// Why the signature of `what` is not the approver's, if it is not.
    ///
    /// What: the signer list can give one name to several keys, so the name
    /// alone does not decide.
    /// Test: `another_key_under_the_approvers_name_is_refused`.
    pub(super) fn signer_fault(&self, what: &str, signed: &Verified) -> Option<String> {
        if signed.principal != self.approver {
            return Some(format!(
                "{:?} signed the {what}, but the approver is {:?}",
                signed.principal, self.approver
            ));
        }
        (signed.fingerprint != self.approver_fingerprint).then(|| {
            format!(
                "key {} signed the {what}, but the pin names key {}",
                signed.fingerprint, self.approver_fingerprint
            )
        })
    }

    /// Refuse a signed ruleset that does not follow this pin (check 1).
    ///
    /// What: the format, the signer, the baseline, every surface, and the
    /// digest. So no policy folder, also an old signed one, can pick a weaker
    /// check or fewer examples. The one other ruleset is that of the previous
    /// version: it asks for a rollback, and that version is returned. Its
    /// surfaces are not compared, because those of the pin are used.
    /// Test: `an_older_signed_ruleset_is_refused`,
    /// `a_ruleset_that_leaves_the_pin_is_refused`,
    /// `only_the_named_digest_asks_for_a_rollback`.
    pub fn accept(
        &self,
        rules: &Ruleset,
        signed: &Verified,
    ) -> Result<Option<&Previous>, GateError> {
        let digest = sha256_hex(&signed.bytes);
        let previous = self.previous.as_ref().filter(|p| p.ruleset == digest);
        let mut findings = Vec::new();
        if !rules.exact() {
            findings.push(format!(
                "the ruleset has format {:?}, but the project is pinned to exact approvals ({:?})",
                rules.format,
                super::policy::EXACT_FORMAT
            ));
        }
        findings.extend(self.signer_fault("ruleset", signed));
        if let Some(previous) = previous {
            if rules.baseline != previous.commit {
                findings.push(format!(
                    "the ruleset has baseline {}, but the previous version is {}",
                    rules.baseline, previous.commit
                ));
            }
            return if findings.is_empty() {
                Ok(Some(previous))
            } else {
                Err(refuse_all(1, findings))
            };
        }
        if rules.baseline != self.baseline {
            findings.push(format!(
                "the ruleset has baseline {}, but the pin is {}",
                rules.baseline, self.baseline
            ));
        }
        let absent = |from: &[Surface], other: &[Surface], word: &str| -> Vec<String> {
            from.iter()
                .filter(|s| !other.contains(s))
                .map(|s| format!("surface {:?} {:?} is only in the {word}", s.glob, s.mode))
                .collect()
        };
        findings.extend(absent(&rules.surfaces, &self.surfaces, "ruleset"));
        findings.extend(absent(&self.surfaces, &rules.surfaces, "pin"));
        if digest != self.ruleset {
            findings.push(format!(
                "rules.toml has sha256 {digest}, but the pin names {}",
                self.ruleset
            ));
        }
        if findings.is_empty() {
            Ok(None)
        } else {
            Err(refuse_all(1, findings))
        }
    }

    /// Refuse a repository with another first commit than the pinned one.
    ///
    /// What: a previous version that is not an ancestor of the baseline is an
    /// error of the pin, also when nobody asks for a rollback.
    /// Test: `an_approval_for_another_repository_is_refused`,
    /// `a_previous_version_outside_the_baseline_history_is_an_error`.
    pub fn accept_repository(&self, repo: &Repo) -> Result<(), GateError> {
        let baseline = repo.commit(&self.baseline)?;
        if baseline != self.baseline {
            return Err(tool("the pinned baseline is not a commit id"));
        }
        let first = repo.first_commit(&baseline)?;
        if first != self.repository.first_commit {
            return Err(refuse(
                1,
                format!(
                    "this repository starts at {first}, but the pin names {}",
                    self.repository.first_commit
                ),
            ));
        }
        if let Some(Previous { commit, .. }) = &self.previous {
            if repo.commit(commit)? != *commit {
                return Err(tool("the previous version in the pin is not a commit id"));
            }
            if !repo.is_ancestor(commit, &baseline)? {
                return Err(tool(format!(
                    "the pin names the previous version {commit}, which is not an ancestor \
                     of the baseline {baseline}"
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::policy::{self, EXACT_FORMAT};
    use super::*;

    /// Shaped like a fingerprint; no key has it.
    pub(crate) const KEY: &str = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    pub(crate) fn sample() -> String {
        let id = "a".repeat(40);
        let ruleset = sha256_hex(b"rules");
        let previous = "c".repeat(40);
        let previous_ruleset = sha256_hex(b"previous rules");
        format!(
            r#"format = "trusty-rules-pin/1"
project = "parcels"
repository = {{ name = "parcels-engine", first_commit = "{id}" }}
baseline = "{id}"
ruleset = "{ruleset}"
approver = "rules-signer"
approver_fingerprint = "{KEY}"
previous = {{ commit = "{previous}", ruleset = "{previous_ruleset}" }}
register = "rules/register.toml"
surfaces = [
  {{ glob = "src/**", mode = "locked" }},
  {{ glob = "rules/**", mode = "locked" }},
  {{ glob = "notes/**", mode = "exempt" }},
]
"#
        )
    }

    pub(crate) fn pin() -> Pin {
        parse(sample().as_bytes(), "parcels").expect("the sample is valid")
    }

    #[test]
    fn a_pin_that_is_not_valid_is_a_tool_error() {
        let good = sample();
        let id = "a".repeat(40);
        let root = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(root.path().join("parcels")).expect("mkdir");
        let file = root.path().join("parcels").join(PIN_FILE);
        let read = || load(root.path(), "parcels", &[]);
        assert!(read().expect("absent").is_none());
        for (from, to, needle) in [
            ("approver =", "note = 1\napprover =", "note"),
            ("baseline =", "baseline = \"x\"\nbaseline =", "duplicate"),
            ("trusty-rules-pin/1", "trusty-rules/1", "format"),
            ("\"parcels\"", "\"letters\"", "letters"),
            (
                &format!("baseline = \"{id}\""),
                "baseline = \"main\"",
                "baseline",
            ),
            (
                &format!("first_commit = \"{id}\""),
                "first_commit = \"\"",
                "first_commit",
            ),
            ("\"rules-signer\"", "\" \"", "approver"),
            ("\nruleset = \"", "\nruleset = \"0", "ruleset is not"),
            (KEY, &KEY[..49], "approver_fingerprint is not"),
            (KEY, &KEY.replace("AA", "A="), "approver_fingerprint is not"),
            (
                &format!("approver_fingerprint = \"{KEY}\"\n"),
                "",
                "missing field `approver_fingerprint`",
            ),
            (&"c".repeat(40), "main", "previous needs"),
            (&sha256_hex(b"previous rules"), "", "previous needs"),
            (&"c".repeat(40), &id, "previous names the present"),
            (
                &sha256_hex(b"previous rules"),
                &sha256_hex(b"rules"),
                "previous names the present",
            ),
            ("previous = {", "previous = { note = 1,", "note"),
            ("previous = {", "previous = [{", "malformed"),
            ("previous = {", "previous = {}\nprevious = {", "duplicate"),
            (
                "\"src/**\", mode = \"locked\"",
                "\"src/**\", mode = \"driven\"",
                "driven",
            ),
            (
                "\"rules/**\", mode = \"locked\"",
                "\"rules/**\", mode = \"exempt\"",
                "register",
            ),
            ("\"rules/**\"", "\"rules/[\"", "rules/["),
        ] {
            assert!(good.contains(from), "{from}");
            std::fs::write(&file, good.replace(from, to)).expect("write");
            let error = read().expect_err(needle);
            assert_eq!(error.exit_code(), 2, "{error}");
            assert!(error.to_string().contains(needle), "{needle}: {error}");
        }
        std::fs::remove_file(&file).expect("remove");
        std::os::unix::fs::symlink("nowhere", &file).expect("link");
        assert_eq!(read().expect_err("a dangling link").exit_code(), 2);
    }

    #[test]
    fn a_ruleset_that_leaves_the_pin_is_refused() {
        let pin = pin();
        let mut rules =
            policy::parse(policy::tests::sample().as_bytes()).expect("the sample is valid");
        rules.format = EXACT_FORMAT.into();
        rules.surfaces = pin.surfaces.clone();
        let signed = |bytes: &[u8], who: &str| Verified {
            bytes: bytes.to_vec(),
            principal: who.into(),
            fingerprint: KEY.into(),
        };
        let accept = |rules: &Ruleset, who: &str| pin.accept(rules, &signed(b"rules", who));
        let plain = accept(&rules, "rules-signer").expect("follows the pin");
        assert!(plain.is_none(), "this is no rollback");
        let mut twin = signed(b"rules", "rules-signer");
        twin.fingerprint = "SHA256:other".into();
        let twin = pin.accept(&rules, &twin).expect_err("another key");
        assert_eq!(
            twin.to_string(),
            format!(
                "REFUSE check 1: key SHA256:other signed the ruleset, but the pin names key {KEY}"
            )
        );
        let old = pin.accept(&rules, &signed(b"old rules", "rules-signer"));
        let old = old.expect_err("another digest").to_string();
        assert!(old.contains("but the pin names"), "{old}");

        let refused = |rules: &Ruleset, who: &str, needle: &str| {
            let error = accept(rules, who).expect_err(needle);
            assert_eq!(error.exit_code(), 1, "{error}");
            assert!(error.to_string().contains(needle), "{needle}: {error}");
        };
        refused(&rules, "pilot", "the approver is \"rules-signer\"");
        let mut other = rules.clone();
        other.format = "trusty-rules/1".into();
        refused(&other, "rules-signer", "pinned to exact approvals");
        let mut other = rules.clone();
        other.baseline = "b".repeat(40);
        refused(&other, "rules-signer", "but the pin is");
        let mut other = rules.clone();
        other.surfaces[0].mode = Mode::Exempt;
        refused(
            &other,
            "rules-signer",
            "\"src/**\" Exempt is only in the ruleset",
        );
        rules.surfaces.pop();
        refused(
            &rules,
            "rules-signer",
            "\"notes/**\" Exempt is only in the pin",
        );
    }

    #[test]
    fn only_the_named_digest_asks_for_a_rollback() {
        let mut pin = pin();
        let mut rules =
            policy::parse(policy::tests::sample().as_bytes()).expect("the sample is valid");
        rules.format = EXACT_FORMAT.into();
        rules.baseline = "c".repeat(40);
        let signed = |key: &str| Verified {
            bytes: b"previous rules".to_vec(),
            principal: "rules-signer".into(),
            fingerprint: key.into(),
        };
        let previous = pin.accept(&rules, &signed(KEY)).expect("a rollback");
        assert_eq!(previous.expect("named").commit, rules.baseline);
        let refused = |pin: &Pin, rules: &Ruleset, key: &str, needle: &str| {
            let error = pin.accept(rules, &signed(key)).expect_err(needle);
            assert_eq!(error.exit_code(), 1, "{error}");
            assert!(error.to_string().contains(needle), "{needle}: {error}");
        };
        refused(&pin, &rules, "SHA256:other", "but the pin names key");
        let mut other = rules.clone();
        other.format = "trusty-rules/1".into();
        refused(&pin, &other, KEY, "pinned to exact approvals");
        let mut other = rules.clone();
        other.baseline = pin.baseline.clone();
        refused(&pin, &other, KEY, "but the previous version is");
        pin.previous = None;
        refused(&pin, &rules, KEY, "but the pin is");
    }
}
