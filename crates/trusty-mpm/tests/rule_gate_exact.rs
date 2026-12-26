//! `tm rules check` in a project that is pinned to exact approvals.
//!
//! Why: a changed rule must be refused also when no example shows it, and an
//! approval must fit one change of one repository only.
//! What: the toy repository of `rule_gate_check.rs` with a rule register, a
//! pin and an exact ruleset. Every key is a throwaway-test-key made in the
//! fixture's temporary directory and deleted with it.
//! Test: this file is the coverage.

use std::path::PathBuf;
use std::process::Output;

use sha2::{Digest as _, Sha256};
use trusty_mpm::core::rule_gate::{self, CheckRequest, PIN_FILE};

use crate::common;
use crate::rule_gate_check::{Fixture, RULE, V1, V2};

const NAMESPACE: &str = "trusty-rules";
const REGISTER: &str = r#"format = "trusty-rules-register/1"
repository = "parcels-engine"

[[rules]]
id = "R-1"
version = 1
scope = "standard parcels"
files = ["src/surcharge.sh"]

[[rules]]
id = "S-1"
version = 1
scope = "all zones"
files = ["tables/zones.txt"]
"#;
const SURFACES: &str = r#"surfaces = [
  { glob = "src/**", mode = "locked" },
  { glob = "tests/**", mode = "exempt" },
  { glob = "notes/**", mode = "exempt" },
  { glob = "tables/**", mode = "locked" },
  { glob = "rules/**", mode = "locked" },
]
"#;

fn sha(text: &str) -> String {
    hex::encode(Sha256::digest(text))
}

/// The rule with a price no example or scenario asks for.
fn untested_rule() -> String {
    let rule = RULE.replace(
        "  if [ ",
        "  if [ \"$1\" -gt 1000 ]; then echo 9\n  elif [ ",
    );
    assert_ne!(rule, RULE);
    rule
}

/// The register with one replacement that must apply.
fn register(from: &str, to: &str) -> String {
    assert!(REGISTER.contains(from), "{from}");
    REGISTER.replacen(from, to, 1)
}

/// The register after a change of R-1.
fn r1_version_2() -> String {
    register("version = 1", "version = 2")
}

struct Exact(Fixture);

impl Exact {
    /// The toy repository at a baseline with a register, pinned and signed.
    fn new() -> Self {
        let mut fx = Fixture::new();
        let first = fx.baseline.clone();
        fx.write("repo/rules/register.toml", REGISTER);
        fx.baseline = fx.commit();
        let exact = Self(fx);
        exact.write_pin(&first);
        exact.0.sign_rules(&exact.rules(V1, None));
        exact
    }

    fn pin_path(&self) -> PathBuf {
        rule_gate::signers_root(&self.0.path("home"))
            .join("parcels")
            .join(PIN_FILE)
    }

    /// Pin the fixture's baseline, as a person does after a promotion.
    fn write_pin(&self, first: &str) {
        let pin = format!(
            r#"format = "trusty-rules-pin/1"
project = "parcels"
repository = {{ name = "parcels-engine", first_commit = "{first}" }}
baseline = "{}"
approver = "rules-signer"
register = "rules/register.toml"
{SURFACES}"#,
            self.0.baseline
        );
        std::fs::write(self.pin_path(), pin).expect("write");
    }

    /// The exact ruleset over the fixture's baseline.
    fn rules(&self, examples: &[(i64, i64)], head: Option<&str>) -> String {
        let text = self.0.rules(examples, head);
        let start = text.find("surfaces = [").expect("surfaces");
        let end = text.find("\n[[rules]]").expect("rules");
        format!("{}{SURFACES}{}", &text[..start], &text[end..])
            .replace("trusty-rules/1", "trusty-rules-exact/1")
    }

    /// Commit the given repository files on top of the work tree.
    fn commit(&self, files: &[(&str, &str)]) -> String {
        for (path, text) in files {
            self.0.write(&format!("repo/{path}"), text);
        }
        self.0.commit()
    }

    /// An untested change of R-1 with its new version.
    fn commit_untested(&self) -> String {
        self.commit(&[
            ("src/surcharge.sh", &untested_rule()),
            ("rules/register.toml", &r1_version_2()),
        ])
    }

    fn reset(&self) {
        self.0.git(&["reset", "-q", "--hard", &self.0.baseline]);
        self.0.git(&["clean", "-q", "-fdx"]);
    }

    fn text(&self, candidate: &str) -> Output {
        common::tm_command_in(&self.0.path("home"))
            .current_dir(self.0.path("repo"))
            .args(["rules", "approval-text", "--project", "parcels"])
            .args(["--candidate", candidate])
            .output()
            .expect("tm runs")
    }

    /// The text to approve `candidate`, as the command prints it.
    #[track_caller]
    fn printed(&self, candidate: &str) -> String {
        let out = self.text(candidate);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        String::from_utf8(out.stdout).expect("UTF-8")
    }

    fn sign_approval(&self, text: &str, key: &str) {
        self.0.write("policy/approval.toml", text);
        self.0.sign_file("policy/approval.toml", key, NAMESPACE);
    }

    /// Print, sign and return the approval of `candidate`.
    #[track_caller]
    fn approve(&self, candidate: &str) -> String {
        let text = self.printed(candidate);
        self.sign_approval(&text, "key");
        text
    }

    /// Give `name` a new key with its own line in the signer list.
    fn list_key(&self, name: &str) {
        self.0.make_key(name);
        let list = self.pin_path().with_file_name("allowed_signers");
        let mut lines = std::fs::read_to_string(&list).expect("list");
        let public = self.0.read(&format!("keys/{name}.pub"));
        lines.push_str(&format!("{name} namespaces=\"trusty-rules\" {public}"));
        std::fs::write(list, lines).expect("write");
    }
}

/// The reason for this mode: the comparison of results lets this one pass.
#[test]
fn an_untested_rule_change_is_refused() {
    let fx = Exact::new();
    let silent = fx.commit(&[("src/surcharge.sh", &untested_rule())]);
    fx.0.fails(
        &silent,
        1,
        "REFUSE check 7: rule R-1: path src/surcharge.sh changed, but its version did not go up (old 1, new 1)",
    );
    let versioned = fx.commit(&[("rules/register.toml", &r1_version_2())]);
    let (old, new) = (sha(RULE), sha(&untested_rule()));
    let (old_register, new_register) = (sha(REGISTER), sha(&r1_version_2()));
    fx.0.fails(
        &versioned,
        1,
        &format!(
            "REFUSE check 8: no approval for rule (register) path rules/register.toml \
             | old: mode 100644 sha256 {old_register} | new: mode 100644 sha256 {new_register}\n\
             REFUSE check 8: no approval for rule R-1 path src/surcharge.sh \
             | old: version 1 scope \"standard parcels\" mode 100644 sha256 {old} \
             | new: version 2 scope \"standard parcels\" mode 100644 sha256 {new}"
        ),
    );

    // Control: judged by results only, the same change passes.
    let toy = Fixture::new();
    toy.write("repo/src/surcharge.sh", &untested_rule());
    toy.passes(&toy.commit(), &[]);
}

#[test]
fn a_wider_scope_is_refused_in_the_register_and_in_code() {
    let fx = Exact::new();
    let wide = register("standard parcels", "all parcels");
    fx.0.fails(
        &fx.commit(&[("rules/register.toml", &wide)]),
        1,
        "REFUSE check 7: rule R-1: the scope changed from \"standard parcels\" to \
         \"all parcels\", but its version did not go up (old 1, new 1)",
    );
    let wide = wide.replacen("version = 1", "version = 2", 1);
    fx.0.fails_naming(
        &fx.commit(&[("rules/register.toml", &wide)]),
        1,
        &[
            "REFUSE check 8: no approval for rule R-1 path src/surcharge.sh",
            "old: version 1 scope \"standard parcels\"",
            "new: version 2 scope \"all parcels\"",
        ],
    );
    fx.reset();
    let code = RULE.replace(" && [ \"$2\" = standard ]", "");
    assert_ne!(code, RULE);
    fx.0.fails_naming(
        &fx.commit(&[
            ("src/surcharge.sh", &code),
            ("rules/register.toml", &r1_version_2()),
        ]),
        1,
        &["REFUSE check 8: no approval for rule R-1 path src/surcharge.sh"],
    );
}

/// A new and a removed rule, a renamed file, a mode and a setting.
#[test]
fn every_kind_of_rule_change_needs_an_approval() {
    let fx = Exact::new();
    let refused = |commit: String, needle: &str| {
        fx.0.fails_naming(&commit, 1, &["REFUSE check 8: no approval for ", needle]);
        fx.reset();
    };
    let s1 = REGISTER.find("\n[[rules]]\nid = \"S-1\"").expect("S-1");
    let r2 =
        "\n[[rules]]\nid = \"R-2\"\nversion = 1\nscope = \"gifts\"\nfiles = [\"src/gift.sh\"]\n";

    let new = format!("{REGISTER}{r2}");
    refused(
        fx.commit(&[("src/gift.sh", "x=1\n"), ("rules/register.toml", &new)]),
        "rule R-2 path src/gift.sh | old: absent | new: version 1 scope \"gifts\"",
    );

    std::fs::remove_file(fx.0.path("repo/tables/zones.txt")).expect("remove");
    let removed = &REGISTER[..s1];
    refused(
        fx.commit(&[("rules/register.toml", removed)]),
        "rule S-1 path tables/zones.txt | old: version 1",
    );

    let s1_version_2 = REGISTER.replace("id = \"S-1\"\nversion = 1", "id = \"S-1\"\nversion = 2");
    refused(
        fx.commit(&[
            ("tables/zones.txt", "b\n"),
            ("rules/register.toml", &s1_version_2),
        ]),
        "rule S-1 path tables/zones.txt | old: version 1",
    );

    fx.0.git(&["mv", "tables/zones.txt", "tables/areas.txt"]);
    let renamed = s1_version_2.replace("tables/zones.txt", "tables/areas.txt");
    refused(
        fx.commit(&[("rules/register.toml", &renamed)]),
        "rule S-1 path tables/areas.txt | old: absent",
    );

    fx.0.write("repo/rules/register.toml", &s1_version_2);
    fx.0.git(&["add", "-A"]);
    fx.0.git(&["update-index", "--chmod=+x", "tables/zones.txt"]);
    fx.0.git(&["commit", "-q", "-m", "mode"]);
    refused(
        fx.0.git(&["rev-parse", "HEAD"]),
        "new: version 2 scope \"all zones\" mode 100755",
    );
}

#[test]
fn a_register_that_leaves_a_gap_is_refused() {
    let fx = Exact::new();
    let unowned = fx.commit(&[("src/extra.sh", "x=1\n")]);
    fx.0.fails(
        &unowned,
        1,
        "REFUSE check 7: candidate: locked path src/extra.sh belongs to no rule in \
         rules/register.toml",
    );
    fx.reset();
    let twice = register("id = \"S-1\"", "id = \"R-1\"");
    fx.0.fails_naming(
        &fx.commit(&[("rules/register.toml", &twice)]),
        1,
        &["REFUSE check 7: candidate: rule id R-1 is used twice"],
    );
    fx.reset();
    fx.0.fails(
        &fx.commit(&[("lib/new.sh", "x=1\n")]),
        1,
        "REFUSE check 3: changed path lib/new.sh is in no surface",
    );
    fx.reset();
    std::fs::remove_file(fx.0.path("repo/rules/register.toml")).expect("remove");
    fx.0.fails(
        &fx.commit(&[]),
        1,
        "REFUSE check 7: candidate: the register rules/register.toml is missing",
    );
    fx.reset();
    std::os::unix::fs::symlink("zones.txt", fx.0.path("repo/tables/link")).expect("link");
    fx.0.fails(
        &fx.commit(&[]),
        1,
        "REFUSE check 3: tables/link is a symlink or a submodule",
    );
}

#[test]
fn the_exact_approved_change_passes() {
    let fx = Exact::new();
    let candidate = fx.commit_untested();
    let text = fx.approve(&candidate);
    let record = fx.0.passes(&candidate, &[]);
    assert_eq!(record["format"], "trusty-rules-record/2");
    assert_eq!(record["approval"]["sha256"], sha(&text));
    assert_eq!(record["approval"]["changes"][1]["rule"], "R-1");
    let out = fx.0.tm(&candidate, &[]);
    let line = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        line.ends_with(&format!(" approval={}\n", sha(&text))),
        "{line}"
    );

    // One more byte in the rule, under the same approval.
    let more = fx.commit(&[("src/surcharge.sh", &format!("{}\n", untested_rule()))]);
    fx.0.fails_naming(
        &more,
        1,
        &[
            &format!("REFUSE check 8: the approval has candidate {candidate}, not {more}"),
            "REFUSE check 8: the approval says rule R-1 path src/surcharge.sh",
            "REFUSE check 8: the commits hold rule R-1 path src/surcharge.sh",
        ],
    );
}

#[test]
fn a_change_outside_the_rules_passes_without_an_approval() {
    let fx = Exact::new();
    let record = fx.0.passes(&fx.0.baseline, &[]);
    assert_eq!(record["approval"]["sha256"], serde_json::Value::Null);
    let notes = fx.commit(&[("notes/readme.txt", "other words\n")]);
    fx.0.passes(&notes, &[]);
    let out = fx.0.tm(&notes, &[]);
    let line = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(line.ends_with(" approval=none\n"), "{line}");
}

/// The printed text is complete, and printing changes nothing.
#[test]
fn the_printed_text_is_what_the_check_accepts() {
    let fx = Exact::new();
    let out = fx.text(&fx.0.baseline);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(stderr.contains("there is nothing to sign"), "{stderr}");

    let candidate = fx.commit_untested();
    let out = fx.text(&candidate);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        stderr.contains("CHANGE rule R-1 path src/surcharge.sh | old: version 1 scope"),
        "{stderr}"
    );
    assert!(!fx.0.path("policy/approval.toml").exists());
    fx.approve(&candidate);
    fx.0.passes(&candidate, &[]);
}

#[test]
fn an_approval_that_is_absent_unsigned_or_edited_is_refused() {
    let fx = Exact::new();
    let candidate = fx.commit_untested();
    let text = fx.approve(&candidate);

    std::fs::remove_file(fx.0.path("policy/approval.toml.sig")).expect("remove");
    fx.0.fails(
        &candidate,
        1,
        "REFUSE check 8: approval.toml: approval.toml.sig is missing: the approval is unsigned",
    );
    fx.sign_approval(&text, "key");
    fx.0.write("policy/approval.toml", &format!("{text}\n"));
    fx.0.fails(
        &candidate,
        1,
        "REFUSE check 8: approval.toml: signature does not verify",
    );
    // The signed ruleset, offered with its own valid signature.
    for suffix in ["", ".sig"] {
        let file = |name: &str| fx.0.path(&format!("policy/{name}.toml{suffix}"));
        std::fs::copy(file("rules"), file("approval")).expect("copy");
    }
    fx.0.fails(
        &candidate,
        1,
        "REFUSE check 8: approval.toml has format \"trusty-rules-exact/1\", not \
         \"trusty-rules-approval/1\"",
    );
    // A link to nowhere is not an absent approval.
    std::fs::remove_file(fx.0.path("policy/approval.toml")).expect("remove");
    std::os::unix::fs::symlink("nowhere", fx.0.path("policy/approval.toml")).expect("link");
    fx.0.fails_naming(&fx.0.baseline, 2, &["ERROR: cannot read ", "approval.toml"]);
}

/// After the promotion the pin moves, and the same signed file is worthless.
#[test]
fn a_used_approval_is_refused_after_the_pin_has_moved() {
    let mut fx = Exact::new();
    let old_pin = fx.0.baseline.clone();
    let candidate = fx.commit_untested();
    fx.approve(&candidate);
    let pin = std::fs::read_to_string(fx.pin_path()).expect("pin");
    fx.0.passes(&candidate, &[]);
    assert_eq!(
        std::fs::read_to_string(fx.pin_path()).expect("pin"),
        pin,
        "the check moved the pin"
    );

    std::fs::write(fx.pin_path(), pin.replace(&old_pin, &candidate)).expect("move the pin");
    fx.0.fails_naming(
        &candidate,
        1,
        &[&format!(
            "REFUSE check 1: the ruleset has baseline {old_pin}, but the pin is {candidate}"
        )],
    );
    fx.0.baseline = candidate.clone();
    fx.0.sign_rules(&fx.rules(V1, None));
    let again = fx.commit(&[
        ("src/surcharge.sh", RULE),
        (
            "rules/register.toml",
            &register("version = 1", "version = 3"),
        ),
    ]);
    fx.0.fails_naming(
        &again,
        1,
        &[&format!(
            "REFUSE check 8: the approval has baseline {old_pin}, not {candidate}"
        )],
    );
    // Also when nothing changed: a file that is there must fit.
    fx.0.fails_naming(
        &candidate,
        1,
        &["REFUSE check 8: the approval has baseline "],
    );
}

#[test]
fn an_approval_for_another_repository_is_refused() {
    let fx = Exact::new();
    let candidate = fx.commit_untested();
    let text = fx.printed(&candidate);
    let first = fx.0.git(&["rev-list", "--max-parents=0", "HEAD"]);
    let wrong = "b".repeat(40);
    fx.sign_approval(&text.replace("parcels-engine", "letters-engine"), "key");
    fx.0.fails(
        &candidate,
        1,
        "REFUSE check 8: the approval has repository name letters-engine, not parcels-engine",
    );
    fx.sign_approval(&text.replace(&first, &wrong), "key");
    fx.0.fails(
        &candidate,
        1,
        &format!("REFUSE check 8: the approval has first commit {wrong}, not {first}"),
    );
    fx.write_pin(&wrong);
    fx.0.fails(
        &candidate,
        1,
        &format!("REFUSE check 1: this repository starts at {first}, but the pin names {wrong}"),
    );
}

/// A valid signature of a listed key is not enough: the pin names the approver.
#[test]
fn only_the_approver_can_approve() {
    let fx = Exact::new();
    let candidate = fx.commit_untested();
    let text = fx.approve(&candidate);
    fx.list_key("pilot");
    fx.0.passes(&candidate, &[]);
    fx.sign_approval(&text, "pilot");
    fx.0.fails(
        &candidate,
        1,
        "REFUSE check 8: \"pilot\" signed the approval, but the approver is \"rules-signer\"",
    );
    fx.0.make_key("unknown");
    fx.sign_approval(&text, "unknown");
    fx.0.fails(
        &candidate,
        1,
        "REFUSE check 8: approval.toml: the signing key is not in the signer list",
    );
    fx.approve(&candidate);
    let rules = fx.rules(V1, None);
    fx.0.write(
        "policy/rules.toml",
        &rules.replace("signer = \"rules-signer\"", "signer = \"pilot\""),
    );
    fx.0.sign_as("pilot", NAMESPACE);
    fx.0.fails(
        &candidate,
        1,
        "REFUSE check 1: \"pilot\" signed the ruleset, but the approver is \"rules-signer\"",
    );
}

/// Each policy here is signed by the approver, for example an old one.
#[test]
fn the_policy_cannot_choose_a_weaker_check() {
    let fx = Exact::new();
    let candidate = fx.commit_untested();
    let rules = fx.rules(V1, None);
    let src = "\"src/**\", mode = \"locked\"";
    assert!(rules.contains(src));
    fx.0.sign_rules(&rules.replace(src, "\"src/**\", mode = \"exempt\""));
    fx.0.fails(
        &candidate,
        1,
        "REFUSE check 1: surface \"src/**\" Exempt is only in the ruleset\n\
         REFUSE check 1: surface \"src/**\" Locked is only in the pin",
    );
    fx.0.sign_rules(&rules.replace("trusty-rules-exact/1", "trusty-rules/1"));
    fx.0.fails(
        &candidate,
        1,
        "REFUSE check 1: the ruleset has format \"trusty-rules/1\", but the project is pinned \
         to exact approvals (\"trusty-rules-exact/1\")",
    );
}

#[test]
fn a_missing_pin_is_an_error() {
    let fx = Exact::new();
    let candidate = fx.commit_untested();
    fx.approve(&candidate);
    let pin = std::fs::read(fx.pin_path()).expect("pin");
    std::fs::remove_file(fx.pin_path()).expect("remove");
    let missing = format!("ERROR: there is no pin {}", fx.pin_path().display());
    fx.0.fails(&candidate, 2, &missing);
    let out = fx.text(&candidate);
    assert_eq!(out.status.code(), Some(2), "{out:?}");

    // An unreadable pin is not an absent one.
    std::fs::create_dir(fx.pin_path()).expect("mkdir");
    fx.0.fails_naming(&candidate, 2, &["ERROR: cannot read ", PIN_FILE]);
    std::fs::remove_dir(fx.pin_path()).expect("remove");

    std::fs::write(fx.pin_path(), pin).expect("restore");
    std::fs::remove_file(fx.pin_path().with_file_name("allowed_signers")).expect("remove");
    fx.0.fails_naming(&candidate, 2, &["ERROR: cannot read ", "allowed_signers"]);
}

/// A pin the candidate brings along is not trusted.
#[test]
fn a_pin_inside_the_repository_is_an_error() {
    let fx = Exact::new();
    let folder = fx.pin_path().parent().expect("parent").to_owned();
    fx.0.write("repo/pinned/parcels/.keep", "");
    let inside = fx.0.path("repo/pinned/parcels");
    let pin = inside.join(PIN_FILE);
    std::fs::copy(fx.pin_path(), &pin).expect("copy");
    // The list itself stays outside, so only the pin is at fault.
    std::fs::remove_file(fx.pin_path()).expect("remove");
    std::os::unix::fs::symlink(&pin, folder.join(PIN_FILE)).expect("link");
    let error = rule_gate::check(&CheckRequest {
        repo: fx.0.path("repo"),
        signers_root: rule_gate::signers_root(&fx.0.path("home")),
        project: "parcels".into(),
        policy: fx.0.path("policy"),
        candidate: fx.0.baseline.clone(),
        artifact: None,
        adapter_timeout: rule_gate::ADAPTER_TIMEOUT,
    })
    .expect_err("must not pass");
    assert_eq!(error.exit_code(), 2, "{error}");
    assert!(
        error.to_string().contains("is inside the repository"),
        "{error}"
    );
}

/// The comparison of results stays: an approval does not switch it off.
#[test]
fn an_approved_change_must_still_fit_the_signed_examples() {
    let fx = Exact::new();
    let candidate = fx.commit(&[
        ("src/surcharge.sh", &RULE.replace("-gt 5", "-gt 7")),
        ("rules/register.toml", &r1_version_2()),
    ]);
    fx.approve(&candidate);
    fx.0.fails(
        &candidate,
        1,
        "REFUSE check 5: rule R-1 input {kind:\"standard\",weight_kg:6} expected 700 got 0",
    );
    fx.0.sign_rules(&fx.rules(V2, Some(&candidate)));
    fx.0.passes(&candidate, &[]);
}
