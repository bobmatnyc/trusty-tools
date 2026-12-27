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

pub(crate) const KEYGEN: &str = "/usr/bin/ssh-keygen";

/// The toy rule: a heavy standard parcel costs 700.
pub(crate) const RULE: &str = r#"surcharge() {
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

pub(crate) const V1: &[(i64, i64)] = &[(5, 0), (6, 700)];
/// The approved change: the limit moves from 5 to 7.
pub(crate) const V2: &[(i64, i64)] = &[(6, 0), (7, 0), (8, 700)];

pub(crate) struct Fixture {
    dir: tempfile::TempDir,
    pub(crate) baseline: String,
    /// Whether [`Self::tm`] asks for the check of a project without a pin.
    pub(crate) results_only: bool,
}

impl Fixture {
    /// A repository at its baseline, the pinned signer list and policy v1.
    pub(crate) fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut fx = Self {
            dir,
            baseline: String::new(),
            results_only: true,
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

    pub(crate) fn path(&self, relative: &str) -> PathBuf {
        self.dir.path().join(relative)
    }

    pub(crate) fn write(&self, relative: &str, text: &str) {
        let path = self.path(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }

    pub(crate) fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.path(relative)).expect("read")
    }

    pub(crate) fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(self.path("repo"))
            .args(["-c", "user.name=toy", "-c", "user.email=toy@example.com"])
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
    pub(crate) fn commit(&self) -> String {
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
    pub(crate) fn make_key(&self, name: &str) {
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

    pub(crate) fn sign_as(&self, key: &str, namespace: &str) {
        self.sign_file("policy/rules.toml", key, namespace);
    }

    pub(crate) fn sign_file(&self, file: &str, key: &str, namespace: &str) {
        let _ = std::fs::remove_file(self.path(&format!("{file}.sig")));
        let status = Command::new(KEYGEN)
            .args(["-q", "-Y", "sign", "-n", namespace, "-f"])
            .arg(self.path("keys").join(key))
            .arg(self.path(file))
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("ssh-keygen runs");
        assert!(status.success());
    }

    pub(crate) fn sign_rules(&self, text: &str) {
        self.write("policy/rules.toml", text);
        self.sign_as("key", "trusty-rules");
    }

    /// A ruleset over the policy files as they are now.
    pub(crate) fn rules(&self, examples: &[(i64, i64)], head: Option<&str>) -> String {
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

    /// The check of `candidate`, ready to start.
    pub(crate) fn check_command(&self, candidate: &str) -> Command {
        let mut cmd = common::tm_command_in(&self.path("home"));
        cmd.current_dir(self.path("repo"))
            .args(["rules", "check", "--project", "parcels", "--policy"])
            .arg(self.path("policy"))
            .args(["--candidate", candidate])
            .args(self.results_only.then_some("--results-only"));
        cmd
    }

    pub(crate) fn tm(&self, candidate: &str, extra: &[&str]) -> Output {
        self.check_command(candidate)
            .args(extra)
            .output()
            .expect("tm runs")
    }

    pub(crate) fn record(&self) -> PathBuf {
        self.path("policy").join(RECORD_FILE)
    }

    /// The check passes and writes a record; returns the record.
    #[track_caller]
    pub(crate) fn passes(&self, candidate: &str, extra: &[&str]) -> serde_json::Value {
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
    pub(crate) fn fails(&self, candidate: &str, code: i32, lines: &str) {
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
    pub(crate) fn fails_naming(&self, candidate: &str, code: i32, needles: &[&str]) {
        let shown = self.fails_somehow(candidate, code);
        for needle in needles {
            assert!(shown.contains(needle), "{needle:?} not in {shown}");
        }
    }

    /// Replace the object of commit `id` with a named pipe: a git that reads
    /// it waits forever.
    #[cfg(unix)]
    pub(crate) fn make_commit_hang(&self, id: &str) {
        let object = self.path(&format!("repo/.git/objects/{}/{}", &id[..2], &id[2..]));
        std::fs::remove_file(&object).expect("remove the commit object");
        let made = Command::new("mkfifo").arg(&object).status();
        assert!(made.expect("mkfifo runs").success());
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
    fx.write("repo/notes/readme.txt", "not in the commit\n");
    fx.write("artifact.bin", "built");
    let artifact = fx.path("artifact.bin");
    let record = fx.passes(&c1, &["--artifact", artifact.to_str().expect("UTF-8")]);
    assert_eq!(record["head"], c1.as_str());
    assert_eq!(record["baseline"], fx.baseline.as_str());
    assert_eq!(
        record["changed_exempt"],
        serde_json::json!(["tests/surcharge_test.sh"])
    );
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
    fx.write("repo/notes/readme.txt", "elsewhere\n"); // else the same commit id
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
        results_only: true,
        adapter_timeout: limit,
    };
    std::fs::write(fx.record(), "{}").expect("plant an old record");
    let error = rule_gate::check(&request).expect_err("must not pass");
    assert!(!fx.record().exists(), "a record survived");
    error
}

/// Whether process `pid` runs; a zombie does not.
pub(crate) fn runs(pid: &str) -> bool {
    let out = Command::new("ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .expect("ps runs");
    let stat = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    !stat.is_empty() && !stat.starts_with('Z')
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
    let error = check_within(&fx, &fx.commit(), Duration::from_secs(60));
    assert_eq!(error.exit_code(), 2);
    assert!(error.to_string().contains("budget"), "{error}");
    assert!(
        started.elapsed() < Duration::from_secs(240),
        "the check waited for the 300 s child"
    );

    let pid = std::fs::read_to_string(&pid_file).expect("the child started");
    assert!(!runs(pid.trim()), "the child {pid} still runs");
}

/// Wait until `done` gives a value; fail after 60 s.
#[cfg(unix)]
#[track_caller]
pub(crate) fn until<T>(what: &str, mut done: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(value) = done() {
            return value;
        }
        assert!(Instant::now() < end, "not in time: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The id and program of each child of process `parent`.
#[cfg(unix)]
fn children(parent: u32) -> Vec<(i32, String)> {
    let out = Command::new("ps")
        .args(["-A", "-o", "pid=", "-o", "ppid=", "-o", "comm="])
        .output()
        .expect("ps runs");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let pid = words.next()?.parse().ok()?;
            (words.next()? == parent.to_string()).then(|| (pid, words.collect()))
        })
        .collect()
}

/// The whole command line of process `pid`.
#[cfg(unix)]
fn arguments(pid: i32) -> String {
    let out = Command::new("ps")
        .args(["-ww", "-o", "args=", "-p", &pid.to_string()])
        .output()
        .expect("ps runs");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A running `tm rules` command that a failed test does not leave behind.
#[cfg(unix)]
pub(crate) struct Checking {
    tm: std::process::Child,
    /// Process groups to kill when the test fails.
    groups: Vec<i32>,
}

#[cfg(unix)]
impl Checking {
    /// Start `cmd` with its temporary folders under `<fixture>/tmp` and its
    /// stderr in `<fixture>/stderr`.
    pub(crate) fn start(fx: &Fixture, cmd: Command, stdout: Stdio) -> Self {
        Self::start_ignoring(fx, cmd, stdout, None)
    }

    /// As [`Self::start`], with one signal ignored from the start.
    fn start_ignoring(fx: &Fixture, mut cmd: Command, stdout: Stdio, ignored: Option<i32>) -> Self {
        use std::os::unix::process::CommandExt as _;
        std::fs::create_dir_all(fx.path("tmp")).expect("mkdir");
        let stderr = std::fs::File::create(fx.path("stderr")).expect("create");
        cmd.env("TMPDIR", fx.path("tmp"))
            .stdout(stdout)
            .stderr(stderr);
        // SAFETY: `signal` is async-signal-safe. Each of the three signals is
        // set: a test run started with `&` or `nohup` inherits ignored ones.
        unsafe {
            cmd.pre_exec(move || {
                for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
                    let action = if ignored == Some(signal) {
                        libc::SIG_IGN
                    } else {
                        libc::SIG_DFL
                    };
                    if libc::signal(signal, action) == libc::SIG_ERR {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        Self {
            tm: cmd.spawn().expect("tm starts"),
            groups: Vec::new(),
        }
    }

    /// Wait until tm runs `git <verb>`; returns its process id.
    #[track_caller]
    pub(crate) fn git(&mut self, verb: &str) -> String {
        let tm = self.tm.id();
        let git = until(&format!("git {verb} hangs"), || {
            children(tm)
                .into_iter()
                .find(|(pid, program)| program.ends_with("git") && arguments(*pid).contains(verb))
                .map(|(pid, _)| pid)
        });
        self.groups.push(git);
        git.to_string()
    }

    /// Send `signal` twice, as an impatient person does.
    pub(crate) fn signal(&self, signal: i32) {
        let pid = i32::try_from(self.tm.id()).expect("a pid");
        for _ in 0..2 {
            // SAFETY: `tm` is our own child and is not reaped yet.
            assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
        }
    }

    /// Wait for the end of tm; it must be the tool error of a stopped check.
    #[track_caller]
    pub(crate) fn is_stopped_by(&mut self, fx: &Fixture, signal: i32) {
        self.is_stopped_after("", fx, signal);
    }

    /// As [`Self::is_stopped_by`], with `shown` on stderr before the error.
    #[track_caller]
    pub(crate) fn is_stopped_after(&mut self, shown: &str, fx: &Fixture, signal: i32) {
        let status = until("tm ends", || self.tm.try_wait().expect("wait"));
        assert_eq!(status.code(), Some(2), "signal {signal}: {status}");
        assert_eq!(
            fx.read("stderr").trim_end(),
            format!("{shown}ERROR: the check was stopped by signal {signal}")
        );
        assert!(!fx.record().exists(), "signal {signal}: a record survived");
        // `.tmp`: the names the gate gives its own folders.
        let left: Vec<_> = std::fs::read_dir(fx.path("tmp"))
            .expect("list")
            .map(|entry| entry.expect("entry").file_name())
            .filter(|name| name.to_string_lossy().starts_with(".tmp"))
            .collect();
        assert!(left.is_empty(), "signal {signal}: {left:?} survived");
    }
}

#[cfg(unix)]
impl Drop for Checking {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        let running = children(self.tm.id()).into_iter().map(|(pid, _)| pid);
        self.groups.extend(running);
        // SIGKILL, for tm and the groups: no process can ignore it.
        let _ = self.tm.kill();
        let _ = self.tm.wait();
        for group in &self.groups {
            // SAFETY: each is a group the gate made for a child of this test.
            unsafe { libc::killpg(*group, libc::SIGKILL) };
        }
    }
}

/// The adapter and its child hang; the adapter has already written a record.
#[cfg(unix)]
#[test]
fn a_stopped_check_leaves_nothing_behind() {
    let fx = Fixture::new();
    fx.write("repo/src/surcharge.sh", &hanging_rule(&fx));
    stops_a_hanging_rule(&fx, &fx.commit());
}

/// The toy rule, but it hangs with a child after it has written a record.
#[cfg(unix)]
pub(crate) fn hanging_rule(fx: &Fixture) -> String {
    format!(
        "sleep 300 &\necho '{{}}' > '{record}'\n\
         echo \"$$ $! $1\" > '{started}.part'\nmv '{started}.part' '{started}'\nwait\n{RULE}",
        record = fx.record().display(),
        started = fx.path("started").display(),
    )
}

/// Each signal ends the check of a `candidate` that holds [`hanging_rule`].
#[cfg(unix)]
#[track_caller]
pub(crate) fn stops_a_hanging_rule(fx: &Fixture, candidate: &str) {
    let started = fx.path("started");
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        let _ = std::fs::remove_file(&started);
        let mut check = Checking::start(fx, fx.check_command(candidate), Stdio::null());
        let line = until("the adapter hangs", || {
            std::fs::read_to_string(&started).ok()
        });
        let mut words = line.trim().splitn(3, ' ');
        let mut word = || words.next().expect("three words").to_owned();
        let (adapter, child, tree) = (word(), word(), PathBuf::from(word()));
        check.groups.push(adapter.parse().expect("a pid"));
        assert!(runs(&adapter) && runs(&child) && tree.is_dir());
        assert!(fx.record().exists(), "the adapter wrote a record");

        check.signal(signal);
        check.is_stopped_by(fx, signal);
        until("both processes end", || {
            (!runs(&adapter) && !runs(&child)).then_some(())
        });
        let folder = tree.parent().expect("the adapter's folder");
        assert!(!folder.exists(), "signal {signal}: the folder survived");
    }
}

/// A named pipe in place of a commit makes git wait forever. An ignored SIGINT
/// stays ignored: the first signal that counts is the SIGTERM after it.
#[cfg(unix)]
#[test]
fn a_stopped_check_ends_its_git() {
    let fx = Fixture::new();
    fx.make_commit_hang(&fx.baseline);
    let cmd = fx.check_command(&fx.baseline);
    let mut check = Checking::start_ignoring(&fx, cmd, Stdio::null(), Some(libc::SIGINT));
    let git = check.git("rev-parse");
    check.signal(libc::SIGINT);
    check.signal(libc::SIGTERM);
    check.is_stopped_by(&fx, libc::SIGTERM);
    until("git ends", || (!runs(&git)).then_some(()));
}

/// The record is written and tm waits to print `PASS` into a full pipe.
#[cfg(unix)]
#[test]
fn a_stop_during_the_answer_is_not_a_pass() {
    use std::io::Read as _;
    let fx = Fixture::new();
    let (mut reader, writer) = full_pipe();
    let mut check = Checking::start(&fx, fx.check_command(&fx.baseline), writer.into());
    until("the record", || fx.record().exists().then_some(()));
    check.signal(libc::SIGTERM);
    // Nothing outside tm shows that its handler ran: give it a moment.
    std::thread::sleep(Duration::from_millis(200));
    let mut printed = Vec::new();
    reader.read_to_end(&mut printed).expect("read");
    check.is_stopped_by(&fx, libc::SIGTERM);
}

/// A pipe that takes no more bytes until somebody reads.
#[cfg(unix)]
pub(crate) fn full_pipe() -> (std::io::PipeReader, std::io::PipeWriter) {
    use std::io::Write as _;
    use std::os::fd::AsRawFd as _;
    let (reader, mut writer) = std::io::pipe().expect("pipe");
    let fd = writer.as_raw_fd();
    // SAFETY: `fd` is our own open pipe, and no one else uses it yet.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    assert_eq!(
        unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) },
        0
    );
    for size in [4096, 1] {
        while writer.write(&vec![b'.'; size]).is_ok() {}
    }
    assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFL, flags) }, 0);
    (reader, writer)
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
        .args(["--candidate", &candidate, "--results-only"])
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
        results_only: true,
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

/// Rule code that uses an exempt file when it is there gives the gate one
/// result and the real checkout another.
#[test]
fn a_rule_loaded_from_an_exempt_path_is_refused() {
    let fx = Fixture::new();
    fx.write(
        "repo/src/surcharge.sh",
        &format!("{RULE}if [ -f \"$1/tests/x.sh\" ]; then . \"$1/tests/x.sh\"; fi\n"),
    );
    fx.passes(&fx.commit(), &[]);
    fx.write(
        "repo/tests/x.sh",
        "surcharge() {\n  if [ \"$2\" = gift ]; then echo 900\n  \
         elif [ \"$1\" -gt 5 ]; then echo 700; else echo 0; fi\n}\n",
    );
    fx.fails(
        &fx.commit(),
        1,
        "REFUSE check 6: input {kind:\"gift\",weight_kg:6} candidate 0, but 900 with the \
         exempt paths: an exempt path changes a rule",
    );
}

/// A signed baseline whose rule loads the exempt `tests/x.sh` when it is
/// there, and a candidate that deletes only that line.
fn without_the_load(exempt: &str) -> (Fixture, String) {
    let mut fx = Fixture::new();
    fx.write(
        "repo/src/surcharge.sh",
        &format!("{RULE}if [ -f \"$1/tests/x.sh\" ]; then . \"$1/tests/x.sh\"; fi\n"),
    );
    fx.write("repo/tests/x.sh", exempt);
    fx.baseline = fx.commit();
    fx.sign_rules(&fx.rules(V1, None));
    fx.write("repo/src/surcharge.sh", RULE);
    let candidate = fx.commit();
    (fx, candidate)
}

/// The real price of a gift falls from 900 to 0. The baseline without its
/// exempt files already gives 0, so only its run with them shows the change.
#[test]
fn a_baseline_rule_loaded_from_an_exempt_path_is_refused() {
    let (fx, candidate) = without_the_load(
        "surcharge() {\n  if [ \"$2\" = gift ]; then echo 900\n  \
         elif [ \"$1\" -gt 5 ]; then echo 700; else echo 0; fi\n}\n",
    );
    fx.fails(
        &candidate,
        1,
        "REFUSE check 6: input {kind:\"gift\",weight_kg:6} baseline 0, but 900 with the \
         exempt paths: an exempt path changes a rule of the BASELINE; sign a ruleset with a \
         baseline that gives the same results without its exempt paths",
    );
}

#[test]
fn a_failed_baseline_run_with_exempt_paths_is_a_tool_error() {
    let (fx, candidate) = without_the_load("echo toy failure >&2\nexit 3\n");
    fx.fails_naming(&candidate, 2, &["ERROR: the adapter failed", "toy failure"]);
}

/// The exempt file is loaded, but it changes no result.
#[test]
fn a_baseline_with_harmless_exempt_files_passes() {
    let (fx, candidate) = without_the_load("unused=1\n");
    fx.passes(&candidate, &[]);
}

#[test]
fn a_changed_attributes_file_needs_its_own_surface() {
    let fx = Fixture::new();
    fx.write("repo/src/.gitattributes", "surcharge.sh export-ignore\n");
    let candidate = fx.commit();
    fx.fails(
        &candidate,
        1,
        "REFUSE check 3: changed path src/.gitattributes needs a surface with exactly this path",
    );
    let surface = "  { glob = \"src/.gitattributes\", mode = \"driven\" },\n";
    let rules = fx.rules(V1, None);
    fx.sign_rules(&rules.replace("surfaces = [\n", &format!("surfaces = [\n{surface}")));
    fx.passes(&candidate, &[]);
}

/// The baseline itself holds the entry, so no changed path shows it.
#[cfg(unix)]
#[test]
fn a_link_or_submodule_in_the_tree_is_refused() {
    for (path, submodule, text) in [
        (
            "src/link.sh",
            false,
            "REFUSE check 3: src/link.sh is a symlink or a submodule",
        ),
        (
            "src/sub",
            true,
            "REFUSE check 3: src/sub is a symlink or a submodule",
        ),
        (
            "tests/link.sh",
            false,
            "REFUSE check 3: exempt path tests/link.sh is a symlink or a submodule",
        ),
    ] {
        let mut fx = Fixture::new();
        if submodule {
            let entry = format!("160000,{},{path}", fx.baseline);
            fx.git(&["update-index", "--add", "--cacheinfo", &entry]);
            fx.git(&["commit", "-q", "-m", "submodule"]);
            fx.baseline = fx.git(&["rev-parse", "HEAD"]);
        } else {
            std::os::unix::fs::symlink("surcharge.sh", fx.path("repo").join(path)).expect("link");
            fx.baseline = fx.commit();
        }
        fx.sign_rules(&fx.rules(V1, None));
        fx.fails(&fx.baseline, 1, text);
    }
}

/// Git exits non-zero over a missing tree; its partial answer is not used.
#[test]
fn a_git_failure_is_a_tool_error() {
    let fx = Fixture::new();
    fx.write("repo/tables/zones.txt", "b\n");
    let candidate = fx.commit();
    let tree = fx.git(&["rev-parse", "HEAD:tables"]);
    let object = format!("repo/.git/objects/{}/{}", &tree[..2], &tree[2..]);
    std::fs::remove_file(fx.path(&object)).expect("remove the tree object");
    fx.fails_naming(&candidate, 2, &["ERROR: git diff-tree failed"]);
}

/// The library call, without the command's own removal of the old record.
fn check_in_process(fx: &Fixture, candidate: &str) -> Result<rule_gate::Admission, GateError> {
    rule_gate::check(&CheckRequest {
        repo: fx.path("repo"),
        signers_root: rule_gate::signers_root(&fx.path("home")),
        project: "parcels".to_owned(),
        policy: fx.path("policy"),
        candidate: candidate.to_owned(),
        artifact: None,
        results_only: true,
        adapter_timeout: rule_gate::ADAPTER_TIMEOUT,
    })
}

#[test]
fn the_old_record_is_removed_before_candidate_code_runs() {
    let fx = Fixture::new();
    fx.write(
        "repo/src/surcharge.sh",
        &format!("[ ! -e '{}' ] || exit 9\n{RULE}", fx.record().display()),
    );
    let candidate = fx.commit();
    std::fs::write(fx.record(), "{}").expect("plant an old record");
    check_in_process(&fx, &candidate).expect("the old record is gone in time");
}

#[test]
fn a_record_written_by_candidate_code_is_removed() {
    let fx = Fixture::new();
    fx.write(
        "repo/src/surcharge.sh",
        &format!("echo '{{}}' > '{}'\nexit 1\n", fx.record().display()),
    );
    let error = check_in_process(&fx, &fx.commit()).expect_err("the adapter failed");
    assert_eq!(error.exit_code(), 2, "{error}");
    assert!(!fx.record().exists(), "the forged record survived");
}

/// A background child with closed pipes lets the adapter end normally.
#[cfg(unix)]
#[test]
fn code_left_running_cannot_write_a_record() {
    let fx = Fixture::new();
    let pid_file = fx.path("child.pid");
    let rule = RULE.replace("-gt 5", "-gt 7");
    fx.write(
        "repo/src/surcharge.sh",
        &format!(
            "(sleep 3; echo '{{}}' > '{}') </dev/null >/dev/null 2>&1 &\necho $! > '{}'\n{rule}",
            fx.record().display(),
            pid_file.display()
        ),
    );
    let error = check_in_process(&fx, &fx.commit()).expect_err("the rule changed");
    assert_eq!(error.exit_code(), 1, "{error}");
    let pid = std::fs::read_to_string(&pid_file).expect("the child started");
    assert!(!runs(pid.trim()), "the child {pid} still runs");
    std::thread::sleep(Duration::from_secs(4));
    assert!(!fx.record().exists(), "the child wrote a record");
}

/// A `git` in the candidate's folder is not run, whatever `PATH` says.
#[cfg(unix)]
#[test]
fn a_git_in_the_repository_is_not_run() {
    use std::os::unix::fs::PermissionsExt as _;
    let fx = Fixture::new();
    let marker = fx.path("ran");
    let fake = fx.path("repo/git");
    std::fs::write(&fake, format!("#!/bin/sh\n: > '{}'\n", marker.display())).expect("write");
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let out = common::tm_command_in(&fx.path("home"))
        .env("PATH", ":/usr/bin:/bin")
        .current_dir(fx.path("repo"))
        .args(["rules", "check", "--project", "parcels", "--policy"])
        .arg(fx.path("policy"))
        .args(["--candidate", &fx.baseline, "--results-only"])
        .output()
        .expect("tm runs");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(!marker.exists(), "the repository's git ran");
}

/// `git diff-tree` reads the index, and with it `core.fsmonitor`.
#[cfg(unix)]
#[test]
fn a_program_in_the_repository_config_is_not_run() {
    use std::os::unix::fs::PermissionsExt as _;
    let fx = Fixture::new();
    let candidate = fx.commit_c1();
    fx.sign_rules(&fx.rules(V2, Some(&candidate)));
    let marker = fx.path("ran");
    let monitor = fx.path("monitor.sh");
    std::fs::write(&monitor, format!("#!/bin/sh\n: > '{}'\n", marker.display())).expect("write");
    std::fs::set_permissions(&monitor, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    fx.git(&["config", "core.fsmonitor", monitor.to_str().expect("UTF-8")]);
    fx.passes(&candidate, &[]);
    assert!(!marker.exists(), "the gate ran the repository's program");
    fx.git(&["status"]);
    assert!(marker.exists(), "git itself does run the monitor");
}

/// `.git` is a file there, and the config is in the main repository.
#[test]
fn a_linked_worktree_is_judged() {
    let fx = Fixture::new();
    let linked = fx.path("linked");
    let linked = linked.to_str().expect("UTF-8");
    fx.git(&["worktree", "add", "-q", "--detach", linked]);
    let out = common::tm_command_in(&fx.path("home"))
        .current_dir(linked)
        .args(["rules", "check", "--project", "parcels", "--policy"])
        .arg(fx.path("policy"))
        .args(["--candidate", "HEAD", "--results-only"])
        .output()
        .expect("tm runs");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
}

/// `core.worktree` must not move the folder the signer list is kept out of.
#[test]
fn a_moved_work_tree_setting_is_ignored() {
    let fx = Fixture::new();
    let inside = fx.path("repo/pinned");
    copy_list(&rule_gate::signers_root(&fx.path("home")), &inside);
    let elsewhere = fx.path("elsewhere");
    std::fs::create_dir(&elsewhere).expect("mkdir");
    let elsewhere = elsewhere.to_str().expect("UTF-8");
    fx.git(&["config", "core.worktree", elsewhere]);
    fx.passes(&fx.baseline, &[]);
    let error = rule_gate::check(&CheckRequest {
        repo: fx.path("repo"),
        signers_root: inside,
        project: "parcels".to_owned(),
        policy: fx.path("policy"),
        candidate: fx.baseline.clone(),
        artifact: None,
        results_only: true,
        adapter_timeout: rule_gate::ADAPTER_TIMEOUT,
    })
    .expect_err("must not pass");
    assert!(
        error.to_string().contains("inside the repository"),
        "{error}"
    );
}

/// A pass nobody can read is an error, not a panic, and leaves no record.
#[test]
fn a_closed_stdout_is_a_tool_error() {
    let fx = Fixture::new();
    let (reader, writer) = std::io::pipe().expect("pipe");
    drop(reader);
    let out = common::tm_command_in(&fx.path("home"))
        .current_dir(fx.path("repo"))
        .args(["rules", "check", "--project", "parcels", "--policy"])
        .arg(fx.path("policy"))
        .args(["--candidate", &fx.baseline, "--results-only"])
        .stdout(writer)
        .stderr(Stdio::piped())
        .spawn()
        .and_then(std::process::Child::wait_with_output)
        .expect("tm runs");
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("ERROR: cannot print the result"),
        "{stderr}"
    );
    assert!(!fx.record().exists(), "a record survived");
}
