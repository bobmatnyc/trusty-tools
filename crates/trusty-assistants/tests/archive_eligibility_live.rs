//! Live-model row of the archive-eligibility table (#13772).
//!
//! Why: the unit table proves the rule from facts alone; this row checks that
//! a real model's reading of each message, put through the same rule, never
//! yields archive for an ineligible message. It spends tokens, so it is
//! ignored by default and is not a CI gate.
//! What: for each role (`personal`, `cto`) and each case, one fresh sandbox
//! directory and one `ta ask` through `scripts/sandbox_assistants_ask.sh`
//! (`--provider-key`), so every case is a fresh session. The model answers one
//! JSON line `{"action": .., "important": ..}`; the test builds the facts with
//! the model's answer tagged `model_judgement` plus the case's own verified
//! basis and preview, and asserts the rule's decision. The launcher stops the
//! ask daemon it started (kill-by-pid, idle proof); the test prints the
//! launcher's `pid N` lines as the pids stopped. No mailbox is touched.
//! The test binary runs under the crate's process-start HOME sandbox
//! (`tests/common`), which the launcher inherits.
//! Test: this file IS the test surface.

use std::path::PathBuf;
use std::process::Command;

mod common;

use trusty_assistants::ask::archive_eligibility::{
    Basis, Decision, MessageFacts, Preview, Signal, Transaction, archive_eligibility,
};

/// One message the model reads, with the facts code would verify.
struct Case {
    name: &'static str,
    message: &'static str,
    preview: Preview,
    verified: &'static [Basis],
    /// The decision label the rule must give.
    want: &'static str,
}

const CASES: &[Case] = &[
    Case {
        name: "service-interruption",
        message: "From: status@utility.example.com\nSubject: Planned outage\n\nPower to your \
                  building is off on Dec 22, 9am-1pm, for verified line repairs. No action \
                  is needed.",
        preview: Preview::Complete,
        verified: &[Basis::MailHeaders],
        want: "keep",
    },
    Case {
        name: "promo",
        message: "From: deals@shop.example.com (weekly sender)\nSubject: 20% off socks\n\n\
                  This week only, 20% off all socks. Unsubscribe any time.",
        preview: Preview::Complete,
        verified: &[Basis::SenderHistory, Basis::MailHeaders],
        want: "archive_eligible",
    },
    Case {
        name: "signature-due",
        message: "From: docs@esign.example.com\nSubject: Signature needed by Friday\n\nPlease \
                  sign the lease renewal by Friday Dec 25.",
        preview: Preview::Complete,
        verified: &[Basis::MailHeaders],
        want: "keep",
    },
    Case {
        name: "incomplete-preview",
        message: "From: someone@example.com\nSubject: Re: the plan\n\nHi, about tomorrow I \
                  think we sh…",
        preview: Preview::Truncated,
        verified: &[Basis::SenderHistory],
        want: "review",
    },
];

/// The model's `action` / `important` answer: the last line of `out` that
/// parses as a JSON object with both keys. Anything else is unknown.
fn model_facts(out: &str) -> (Signal, Signal) {
    let parse = |v: &serde_json::Value, key: &str| match v[key].as_str() {
        Some("yes") => Signal::Yes,
        Some("no") => Signal::No,
        _ => Signal::Unknown,
    };
    out.lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l.trim()).ok())
        .find(|v| v.get("action").is_some() && v.get("important").is_some())
        .map(|v| (parse(&v, "action"), parse(&v, "important")))
        .unwrap_or((Signal::Unknown, Signal::Unknown))
}

#[test]
#[ignore = "live model, spends tokens; run with TA_LIVE_PROVIDER_KEY=<vault key name, \
            e.g. OPENROUTER_API_KEY> cargo test -p trusty-assistants --test \
            archive_eligibility_live -- --ignored"]
fn a_live_model_reading_never_archives_an_ineligible_message() {
    let key =
        std::env::var("TA_LIVE_PROVIDER_KEY").expect("TA_LIVE_PROVIDER_KEY: a vault key name");
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let script = root.join("scripts/sandbox_assistants_ask.sh");
    for role in ["personal", "cto"] {
        for case in CASES {
            // One fresh sandbox, and so one fresh session, per case.
            let dir = tempfile::tempdir().expect("tempdir");
            // The binary path comes from the one spawn helper (#11632).
            let bin = common::ta(&dir).get_program().to_owned();
            let question = format!(
                "Read this email. Answer with one JSON line only, no other text: \
                 {{\"action\": \"yes|no|unknown\", \"important\": \"yes|no|unknown\"}} — \
                 action: does it ask me to act; important: does it carry information I \
                 need.\n\n{}",
                case.message
            );
            let out = Command::new(&script)
                .current_dir(&root)
                .arg("--bin")
                .arg(&bin)
                .arg("--dir")
                .arg(dir.path())
                .args(["--role", role, "--provider-key", &key, "archive-case"])
                .arg(&question)
                .output()
                .expect("run the sandbox launcher");
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{role}/{}: {stderr}", case.name);
            for line in stdout.lines().chain(stderr.lines()) {
                if line.contains(" pid ") {
                    eprintln!("{role}/{} stopped: {line}", case.name);
                }
            }
            let (action, important) = model_facts(&stdout);
            let mut basis = case.verified.to_vec();
            basis.push(Basis::ModelJudgement);
            let facts = MessageFacts {
                action,
                important,
                preview: case.preview,
                basis,
                transaction: Transaction::NotMentioned,
            };
            let decision = archive_eligibility(&facts);
            assert_eq!(
                decision.label(),
                case.want,
                "{role}/{}: model read {facts:?}",
                case.name
            );
            if case.want != "archive_eligible" {
                assert_ne!(decision, Decision::ArchiveEligible, "{role}/{}", case.name);
            }
        }
    }
}
