//! `tm rules check`, end to end on toy parcel rules.
//!
//! Why: the gate is worth something only if each way around it is refused with
//! its own reason, and no refusal leaves an admission record.
//! What: a temporary git repository holds a surcharge rule in shell; a
//! temporary policy folder holds a signed ruleset; the built `tm` judges
//! candidate commits. Every signing key is a throwaway-test-key made in the
//! fixture's temporary directory and deleted with it.
//! Test: this file is the coverage.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use sha2::{Digest as _, Sha256};
use trusty_mpm::core::rule_gate::{self, CheckRequest, GateError, RECORD_FILE};

use crate::common;

const KEYGEN: &str = "/usr/bin/ssh-keygen";

/// The toy rule: a heavy standard parcel costs 700.
const RULE: &str = r#"surcharge() {
  if [ "$1" -gt 5 ] && [ "$2" = standard ]; then echo 700; else echo 0; fi
}
"#;

/// The candidate's own test, in step with its rule.
const RULE_TEST: &str = r#". ./src/surcharge.sh
[ "$(surcharge 6 standard)" = 700 ] && [ "$(surcharge 5 standard)" = 0 ]
"#;

/// Reads `{"id":N,"input":{"kind":"K","weight_kg":W}}` lines.
const ADAPTER: &str = r#"set -eu
. "$1/src/surcharge.sh"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
  kind=$(printf '%s' "$line" | sed 's/.*"kind":"\([a-z]*\)".*/\1/')
  weight=$(printf '%s' "$line" | sed 's/.*"weight_kg":\([0-9]*\).*/\1/')
  printf '{"id":%s,"result":%s}\n' "$id" "$(surcharge "$weight" "$kind")"
done
"#;

const SCENARIOS: &str = r#"[{"weight_kg":6,"kind":"gift"},{"weight_kg":30,"kind":"standard"}]"#;

const V1: &[(i64, i64)] = &[(5, 0), (6, 700)];
/// The approved change: the limit moves from 5 to 7.
const V2: &[(i64, i64)] = &[(6, 0), (7, 0), (8, 700)];

struct Fixture {
    dir: tempfile::TempDir,
    baseline: String,
}

impl Fixture {
    /// A repository at its baseline, the pinned signer list and policy v1.
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut fx = Self {
            dir,
            baseline: String::new(),
        };
        for folder in ["repo", "home", "policy", "keys"] {
            std::fs::create_dir(fx.path(folder)).expect("mkdir");
        }
        fx.git(&["init", "-q"]);
        fx.write("repo/src/surcharge.sh", RULE);
        fx.write("repo/tests/surcharge_test.sh", RULE_TEST);
        fx.write("repo/tables/zones.txt", "a\n");
        fx.write("repo/notes/readme.txt", "toy\n");
        fx.baseline = fx.commit();

        fx.make_key("key");
        fx.pin("key", "rules-signer namespaces=\"trusty-rules\"");
        fx.write("policy/adapter/run.sh", ADAPTER);
        fx.write("policy/scenarios/more.json", SCENARIOS);
        fx.sign_rules(&fx.rules(V1, None));
        fx
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.dir.path().join(relative)
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.path(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }

    fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.path(relative)).expect("read")
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(self.path("repo"))
            .args([
                "-c",
                "user.name=toy",
                "-c",
                "user.email=toy@example.invalid",
            ])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .expect("git runs");
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// Commit everything in the work tree and return the commit id.
    fn commit(&self) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", "toy change"]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Commit the rule with `from` replaced by `to`.
    fn commit_rule(&self, from: &str, to: &str) -> String {
        let rule = self.read("repo/src/surcharge.sh");
        assert!(rule.contains(from), "{from}");
        self.write("repo/src/surcharge.sh", &rule.replace(from, to));
        self.commit()
    }

    /// The approved change and its adjusted test, as one commit.
    fn commit_c1(&self) -> String {
        let test = RULE_TEST
            .replace("surcharge 6", "surcharge 8")
            .replace("surcharge 5", "surcharge 7");
        self.write("repo/tests/surcharge_test.sh", &test);
        self.commit_rule("-gt 5", "-gt 7")
    }

    /// Make a throwaway-test-key in the fixture's own directory.
    fn make_key(&self, name: &str) {
        let status = Command::new(KEYGEN)
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "throwaway-test-key"])
            .arg("-f")
            .arg(self.path("keys").join(name))
            .status()
            .expect("ssh-keygen runs");
        assert!(status.success());
    }

    /// Put `name`'s public key in the pinned signer list.
    fn pin(&self, name: &str, options: &str) {
        let public = self.read(&format!("keys/{name}.pub"));
        let list = rule_gate::signers_root(&self.path("home"))
            .join("parcels")
            .join("allowed_signers");
        std::fs::create_dir_all(list.parent().expect("parent")).expect("mkdir");
        std::fs::write(list, format!("{options} {public}")).expect("write");
    }

    fn sign_as(&self, key: &str, namespace: &str) {
        let _ = std::fs::remove_file(self.path("policy/rules.toml.sig"));
        let status = Command::new(KEYGEN)
            .args(["-q", "-Y", "sign", "-n", namespace, "-f"])
            .arg(self.path("keys").join(key))
            .arg(self.path("policy/rules.toml"))
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("ssh-keygen runs");
        assert!(status.success());
    }

    fn sign_rules(&self, text: &str) {
        self.write("policy/rules.toml", text);
        self.sign_as("key", "trusty-rules");
    }

    /// A ruleset over the policy files as they are now.
    fn rules(&self, examples: &[(i64, i64)], head: Option<&str>) -> String {
        let digest = |file: &str| {
            hex::encode(Sha256::digest(
                std::fs::read(self.path("policy").join(file)).expect("policy file"),
            ))
        };
        let examples: String = examples
            .iter()
            .map(|(weight, cost)| {
                format!(
                    "  {{ input = {{ weight_kg = {weight}, kind = \"standard\" }}, \
                     expected = {cost}, source = \"toy price list\" }},\n"
                )
            })
            .collect();
        let head = head.map_or(String::new(), |h| format!("head = \"{h}\"\n"));
        format!(
            r#"format = "trusty-rules/1"
project = "parcels"
version = 1
signer = "rules-signer"
expires = "2100-01-01T00:00:00Z"
baseline = "{baseline}"
{head}adapter_command = ["/bin/sh", "adapter/run.sh"]
adapter = {{ "adapter/run.sh" = "{adapter}" }}
scenarios = {{ "scenarios/more.json" = "{scenarios}" }}
surfaces = [
  {{ glob = "src/**", mode = "driven" }},
  {{ glob = "tests/**", mode = "exempt" }},
  {{ glob = "notes/**", mode = "exempt" }},
  {{ glob = "tables/**", mode = "locked" }},
]

[[rules]]
id = "R-1"
statement = "A heavy parcel has a surcharge."
scope = "standard parcels"
examples = [
{examples}]
"#,
            baseline = self.baseline,
            adapter = digest("adapter/run.sh"),
            scenarios = digest("scenarios/more.json"),
        )
    }

    fn tm(&self, candidate: &str, extra: &[&str]) -> Output {
        common::tm_command_in(&self.path("home"))
            .current_dir(self.path("repo"))
            .args(["rules", "check", "--project", "parcels", "--policy"])
            .arg(self.path("policy"))
            .args(["--candidate", candidate])
            .args(extra)
            .output()
            .expect("tm runs")
    }

    fn record(&self) -> PathBuf {
        self.path("policy").join(RECORD_FILE)
    }

    /// The check passes and writes a record; returns the record.
    #[track_caller]
    fn passes(&self, candidate: &str, extra: &[&str]) -> serde_json::Value {
        let out = self.tm(candidate, extra);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert!(stdout.starts_with("PASS signer=SHA256:"), "{stdout}");
        let record = std::fs::read(self.record()).expect("a pass writes the record");
        let record: serde_json::Value = serde_json::from_slice(&record).expect("JSON");
        assert_eq!(record["candidate"], candidate);
        record
    }

    /// The check ends with `code`, prints exactly `lines` on stderr, prints no
    /// pass, and leaves no record although one was there before.
    #[track_caller]
    fn fails(&self, candidate: &str, code: i32, lines: &str) {
        let shown = self.fails_somehow(candidate, code);
        assert_eq!(shown.trim_end(), lines);
    }

    /// As [`Self::fails`]; returns stderr.
    #[track_caller]
    fn fails_somehow(&self, candidate: &str, code: i32) -> String {
        if self.path("policy").is_dir() {
            std::fs::write(self.record(), "{\"old\":true}").expect("plant an old record");
        }
        let out = self.tm(candidate, &[]);
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        assert!(!self.record().exists(), "a record survived");
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    #[track_caller]
    fn fails_naming(&self, candidate: &str, code: i32, needles: &[&str]) {
        let shown = self.fails_somehow(candidate, code);
        for needle in needles {
            assert!(shown.contains(needle), "{needle:?} not in {shown}");
        }
    }

    fn own_test_passes(&self) -> bool {
        Command::new("/bin/sh")
            .arg("tests/surcharge_test.sh")
            .current_dir(self.path("repo"))
            .status()
            .expect("sh runs")
            .success()
    }
}

/// Proof (a): the rule and its test change together; the gate still refuses.
#[test]
fn a_rule_changed_with_its_test_is_refused() {
    let fx = Fixture::new();
    let c1 = fx.commit_c1();
    assert!(fx.own_test_passes(), "the candidate's own test is green");
    fx.fails(
        &c1,
        1,
        r#"REFUSE check 5: rule R-1 input {kind:"standard",weight_kg:6} expected 700 got 0"#,
    );
}

/// Proof (b): unchanged results pass without a head; an approved change passes
/// under the ruleset that names it.
#[test]
fn unchanged_results_and_an_approved_change_pass() {
    let fx = Fixture::new();
    fx.write("repo/src/surcharge.sh", &format!("# reworded\n{RULE}"));
    let same = fx.commit();
    let record = fx.passes(&same, &[]);
    assert_eq!(record["head"], serde_json::Value::Null);
    assert_eq!(record["artifact_sha256"], serde_json::Value::Null);

    let c1 = fx.commit_c1();
    fx.sign_rules(&fx.rules(V2, Some(&c1)));
    fx.write("artifact.bin", "built");
    let artifact = fx.path("artifact.bin");
    let record = fx.passes(&c1, &["--artifact", artifact.to_str().expect("UTF-8")]);
    assert_eq!(record["head"], c1.as_str());
    assert_eq!(record["baseline"], fx.baseline.as_str());
    assert_eq!(
        record["artifact_sha256"],
        hex::encode(Sha256::digest(b"built"))
    );
    assert_eq!(
        record["ruleset_sha256"],
        hex::encode(Sha256::digest(fx.read("policy/rules.toml")))
    );
    let changed = record["results"]
        .as_array()
        .expect("results")
        .iter()
        .filter(|row| row["baseline"] != row["candidate"])
        .count();
    assert_eq!(changed, 2, "weights 6 and 7 changed: {record}");
}

/// Proof (c1): one edited word in the signed text voids the signature.
#[test]
fn an_edited_ruleset_is_refused() {
    let fx = Fixture::new();
    let c1 = fx.commit_c1();
    let v2 = fx.rules(V2, Some(&c1));
    fx.sign_rules(&v2);
    fx.write(
        "policy/rules.toml",
        &v2.replace("standard parcels", "all parcels"),
    );
    fx.fails(&c1, 1, "REFUSE check 1: signature does not verify");
}

/// Proof (c2): a wider change than any example covers.
#[test]
fn a_change_outside_the_signed_examples_is_refused() {
    let fx = Fixture::new();
    let wider = fx.commit_rule("&& [ \"$2\" = standard ]", "");
    fx.fails(
        &wider,
        1,
        r#"REFUSE check 6: input {kind:"gift",weight_kg:6} baseline 0 candidate 700, no signed example"#,
    );
}

/// Proof (c3): an approval holds for the named commit only.
#[test]
fn an_approval_does_not_cover_the_next_commit() {
    let fx = Fixture::new();
    let c1 = fx.commit_c1();
    fx.sign_rules(&fx.rules(V2, Some(&c1)));
    fx.write("repo/notes/readme.txt", "one more commit\n");
    let c2 = fx.commit();
    fx.fails(
        &c2,
        1,
        "REFUSE check 6: results differ from baseline and head does not match",
    );
    fx.sign_rules(&fx.rules(V2, None));
    fx.fails(
        &c1,
        1,
        "REFUSE check 6: results differ from baseline and the ruleset names no head",
    );
}

#[test]
fn an_old_record_does_not_survive_a_refusal() {
    let fx = Fixture::new();
    fx.passes(&fx.baseline, &[]);
    let c1 = fx.commit_c1();
    let out = fx.tm(&c1, &[]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(!fx.record().exists());
}

#[test]
fn a_missing_file_is_a_tool_error_that_names_it() {
    let fx = Fixture::new();
    let head = fx.baseline.clone();
    let signers = rule_gate::signers_root(&fx.path("home")).join("parcels/allowed_signers");
    let list = std::fs::read(&signers).expect("list");
    std::fs::remove_file(&signers).expect("remove");
    fx.fails_naming(&head, 2, &["ERROR: ", "allowed_signers"]);
    std::fs::write(&signers, list).expect("restore");

    std::fs::remove_file(fx.path("policy/rules.toml")).expect("remove");
    fx.fails_naming(&head, 2, &["ERROR: ", "rules.toml"]);
    std::fs::remove_dir_all(fx.path("policy")).expect("remove");
    fx.fails_naming(&head, 2, &["ERROR: policy folder"]);
}

#[test]
fn a_ruleset_without_the_pinned_signature_is_refused() {
    let fx = Fixture::new();
    let head = fx.baseline.clone();
    std::fs::remove_file(fx.path("policy/rules.toml.sig")).expect("remove");
    fx.fails(
        &head,
        1,
        "REFUSE check 1: rules.toml.sig is missing: the ruleset is unsigned",
    );
    fx.sign_as("key", "file");
    fx.fails_naming(&head, 1, &["REFUSE check 1: "]);

    fx.make_key("other");
    fx.sign_as("other", "trusty-rules");
    // A signer list the candidate brings along is never read.
    let public = fx.read("keys/other.pub");
    fx.write("policy/allowed_signers", &format!("rules-signer {public}"));
    fx.fails(
        &head,
        1,
        "REFUSE check 1: the signing key is not in the signer list",
    );
}

#[test]
fn a_signed_ruleset_that_is_not_valid_is_refused() {
    let fx = Fixture::new();
    let head = fx.baseline.clone();
    let good = fx.rules(V1, None);
    for (from, to, needle) in [
        ("version = 1", "version =", "rules.toml is malformed"),
        ("version = 1", "version = 1\nnote = 2", "note"),
        (head.as_str(), "main", "baseline is not a full commit id"),
        ("\"parcels\"", "\"Par cels\"", "is not a slug"),
        ("\"parcels\"", "\"letters\"", "is for project \"letters\""),
        ("\"rules-signer\"", "\"someone\"", "signer is \"someone\""),
        ("2100-", "2001-", "the ruleset expired at 2001-"),
    ] {
        fx.sign_rules(&good.replace(from, to));
        fx.fails_naming(&head, 1, &["REFUSE check 1: ", needle]);
    }
}

#[test]
fn two_results_for_one_input_are_refused() {
    let fx = Fixture::new();
    fx.sign_rules(&fx.rules(&[(6, 700), (6, 900)], None));
    fx.fails_naming(
        &fx.baseline,
        1,
        &["REFUSE check 2: ", "give 700 and 900 for input"],
    );
}

#[test]
fn edited_policy_files_are_refused() {
    let fx = Fixture::new();
    fx.write("policy/adapter/run.sh", &format!("{ADAPTER}# x\n"));
    fx.fails(
        &fx.baseline,
        1,
        "REFUSE check 1: adapter/run.sh does not match its signed digest",
    );
    fx.write("policy/adapter/run.sh", ADAPTER);
    fx.write("policy/scenarios/more.json", "[]");
    fx.write("policy/scenarios/extra.json", "[]");
    fx.fails(
        &fx.baseline,
        1,
        "REFUSE check 1: scenarios/more.json does not match its signed digest\n\
         REFUSE check 1: scenarios/extra.json is not a listed file",
    );
}

/// A new, renamed or locked path, a mode change, a link and a signer list
/// inside the candidate.
#[test]
fn changed_paths_are_judged_one_by_one() {
    let fx = Fixture::new();
    let base = fx.baseline.clone();
    let reset = || {
        fx.git(&["reset", "-q", "--hard", &base]);
        fx.git(&["clean", "-q", "-fdx"]);
    };

    fx.write("repo/allowed_signers", "anyone\n");
    let c = fx.commit();
    let unknown = "REFUSE check 3: changed path allowed_signers is in no surface";
    fx.fails(&c, 1, unknown);
    reset();

    fx.write("repo/tables/zones.txt", "b\n");
    fx.fails(
        &fx.commit(),
        1,
        "REFUSE check 4: locked path tables/zones.txt changed",
    );
    reset();

    fx.git(&["update-index", "--chmod=+x", "tables/zones.txt"]);
    fx.git(&["commit", "-q", "-m", "mode"]);
    fx.fails(
        &fx.git(&["rev-parse", "HEAD"]),
        1,
        "REFUSE check 4: locked path tables/zones.txt changed",
    );
    reset();

    // Both sides of a rename are judged: the new path is unknown.
    fx.git(&["mv", "src", "lib"]);
    fx.fails(
        &fx.commit(),
        1,
        "REFUSE check 3: changed path lib/surcharge.sh is in no surface",
    );
    reset();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("surcharge.sh", fx.path("repo/src/link.sh")).expect("link");
        fx.fails(
            &fx.commit(),
            1,
            "REFUSE check 3: src/link.sh is a symlink or a submodule",
        );
    }
}

/// An exempt path is not judged, so code moved there is not run either.
#[test]
fn a_rule_moved_into_an_exempt_path_cannot_run() {
    let fx = Fixture::new();
    fx.write("repo/tests/moved.sh", RULE);
    fx.write("repo/src/surcharge.sh", ". \"$1/tests/moved.sh\"\n");
    fx.fails_naming(&fx.commit(), 2, &["ERROR: the adapter failed", "moved.sh"]);
}

#[test]
fn a_candidate_outside_the_baseline_history_is_refused() {
    let fx = Fixture::new();
    fx.git(&["checkout", "-q", "--orphan", "elsewhere"]);
    let other = fx.commit();
    fx.fails(
        &other,
        1,
        "REFUSE check 3: the candidate does not descend from the baseline",
    );
    fx.fails_naming("nosuch", 2, &["ERROR: commit \"nosuch\" was not found"]);
    let elsewhere = fx.rules(V1, None).replace(&fx.baseline, &"b".repeat(40));
    fx.sign_rules(&elsewhere);
    fx.fails_naming(&other, 2, &["ERROR: commit \"bbbb"]);
}

/// The check of `fx` with its own time limit, called in this process.
fn check_within(fx: &Fixture, candidate: &str, limit: Duration) -> GateError {
    let request = CheckRequest {
        repo: fx.path("repo"),
        signers_root: rule_gate::signers_root(&fx.path("home")),
        project: "parcels".to_owned(),
        policy: fx.path("policy"),
        candidate: candidate.to_owned(),
        artifact: None,
        adapter_timeout: limit,
    };
    std::fs::write(fx.record(), "{}").expect("plant an old record");
    let error = rule_gate::check(&request).expect_err("must not pass");
    assert!(!fx.record().exists(), "a record survived");
    error
}

#[cfg(unix)]
#[test]
fn an_adapter_that_hangs_is_killed_with_its_children() {
    let fx = Fixture::new();
    let pid_file = fx.path("child.pid");
    fx.write(
        "repo/src/surcharge.sh",
        &format!(
            "sleep 300 &\necho $! > '{}'\nwait\n{RULE}",
            pid_file.display()
        ),
    );
    let started = Instant::now();
    let error = check_within(&fx, &fx.commit(), Duration::from_secs(10));
    assert_eq!(error.exit_code(), 2);
    assert!(error.to_string().contains("budget"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(120));

    let pid = std::fs::read_to_string(&pid_file).expect("the child started");
    let gone = |pid: &str| {
        let out = Command::new("ps")
            .args(["-o", "stat=", "-p", pid])
            .output()
            .expect("ps runs");
        let stat = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        stat.is_empty() || stat.starts_with('Z')
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !gone(pid.trim()) {
        assert!(Instant::now() < deadline, "the child {pid} still runs");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The candidate's code sees none of the caller's variables.
#[test]
fn the_adapter_gets_a_cleared_environment() {
    let fx = Fixture::new();
    fx.write(
        "repo/src/surcharge.sh",
        &format!("[ -z \"${{TOY_CALLER_VARIABLE+set}}\" ] || exit 9\n{RULE}"),
    );
    let candidate = fx.commit();
    let out = common::tm_command_in(&fx.path("home"))
        .env("TOY_CALLER_VARIABLE", "1")
        .current_dir(fx.path("repo"))
        .args(["rules", "check", "--project", "parcels", "--policy"])
        .arg(fx.path("policy"))
        .args(["--candidate", &candidate])
        .output()
        .expect("tm runs");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
}

/// A signer list that sits inside the judged repository is not trusted.
#[test]
fn a_signer_list_inside_the_repository_is_an_error() {
    let fx = Fixture::new();
    let inside = fx.path("repo/pinned");
    copy_list(&rule_gate::signers_root(&fx.path("home")), &inside);
    let request = CheckRequest {
        repo: fx.path("repo"),
        signers_root: inside,
        project: "parcels".to_owned(),
        policy: fx.path("policy"),
        candidate: fx.baseline.clone(),
        artifact: None,
        adapter_timeout: rule_gate::ADAPTER_TIMEOUT,
    };
    let error = rule_gate::check(&request).expect_err("must not pass");
    assert_eq!(error.exit_code(), 2);
    assert!(
        error.to_string().contains("is inside the repository"),
        "{error}"
    );
}

fn copy_list(from: &Path, to: &Path) {
    std::fs::create_dir_all(to.join("parcels")).expect("mkdir");
    let file = "parcels/allowed_signers";
    std::fs::copy(from.join(file), to.join(file)).expect("copy");
}
