//! Coverage for the `ta` caller proof (#13316 S0).
//!
//! The process table, executable reads, hashes and signature checks are a
//! [`FakeProbe`], so every arm runs on every OS without a real `ta`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::*;

const TA: &str = "/opt/trusty/bin/ta";
const TA_PID: u32 = 7100;
const SEEN_AT: u64 = 1_000;
const TA_HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER_HASH: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// A process table and file view the test controls.
struct FakeProbe {
    /// pid -> (parent, start time, executable).
    procs: HashMap<u32, (Option<u32>, u64, PathBuf)>,
    /// executable -> sha256.
    hashes: HashMap<PathBuf, String>,
    /// pid -> argv.
    argvs: HashMap<u32, Vec<String>>,
    signs: bool,
    signature: CodesignRun,
    /// Every code requirement handed to `signature`, in order.
    requirements: RefCell<Vec<String>>,
    /// Every pid whose executable was read, in order.
    exe_reads: RefCell<Vec<u32>>,
    /// `(n, start)`: from the n-th `facts` call on (0-based), every pid
    /// reports `start` — a pid reused mid-proof.
    restart: Option<(usize, u64)>,
    facts_calls: RefCell<usize>,
}

/// An argv of `parts`.
fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| (*s).to_string()).collect()
}

impl FakeProbe {
    /// The registered `ta ask-daemon` running as `TA_PID`, started before
    /// `SEEN_AT`.
    fn ta() -> Self {
        let mut probe = Self {
            procs: HashMap::new(),
            hashes: HashMap::new(),
            argvs: HashMap::new(),
            signs: false,
            signature: CodesignRun::Exited(Some(0), String::new()),
            requirements: RefCell::new(Vec::new()),
            exe_reads: RefCell::new(Vec::new()),
            restart: None,
            facts_calls: RefCell::new(0),
        };
        probe.spawn(TA_PID, Some(1), 900, TA);
        probe
            .argvs
            .insert(TA_PID, argv(&[TA, "ask-daemon", "inst-1"]));
        probe.hashes.insert(PathBuf::from(TA), TA_HASH.to_string());
        probe
    }

    fn spawn(&mut self, pid: u32, parent: Option<u32>, start: u64, exe: &str) {
        self.procs.insert(pid, (parent, start, PathBuf::from(exe)));
    }
}

impl TaProbe for FakeProbe {
    fn facts(&self, pid: u32) -> Result<ProcessFacts, String> {
        let call = {
            let mut calls = self.facts_calls.borrow_mut();
            *calls += 1;
            *calls - 1
        };
        let restarted = self.restart.filter(|(n, _)| call >= *n).map(|(_, s)| s);
        self.procs
            .get(&pid)
            .map(|(parent, start_time, _)| ProcessFacts {
                parent: *parent,
                start_time: restarted.unwrap_or(*start_time),
            })
            .ok_or_else(|| format!("no process {pid}"))
    }

    fn argv(&self, pid: u32) -> Result<Vec<String>, String> {
        self.argvs
            .get(&pid)
            .cloned()
            .ok_or_else(|| format!("no argv for {pid}"))
    }

    fn exe(&self, pid: u32) -> Result<PathBuf, String> {
        self.exe_reads.borrow_mut().push(pid);
        self.procs
            .get(&pid)
            .map(|(_, _, exe)| exe.clone())
            .ok_or_else(|| format!("no process {pid}"))
    }

    fn canonical(&self, path: &Path) -> Result<PathBuf, String> {
        Ok(path.to_path_buf())
    }

    fn exe_sha256(&self, _pid: u32, exe: &Path) -> Result<String, String> {
        self.hashes
            .get(exe)
            .cloned()
            .ok_or_else(|| format!("{} unreadable", exe.display()))
    }

    fn checks_signatures(&self) -> bool {
        self.signs
    }

    fn signature(&self, _pid: u32, requirement: &str) -> CodesignRun {
        self.requirements.borrow_mut().push(requirement.to_string());
        self.signature.clone()
    }
}

fn kernel(pid: u32) -> TaPeer {
    TaPeer::Socket(RepairPeer::Kernel {
        pid,
        seen_at: SEEN_AT,
    })
}

/// A registry pinning `TA` to `TA_HASH`.
fn hash_registry() -> Result<TaCallerRegistry, Refusal> {
    let text = format!("[[binary]]\npath = \"{TA}\"\nsha256 = \"{TA_HASH}\"\n");
    Ok(parse_registry(&text).expect("valid registry"))
}

/// Run [`prove_with`], returning the outcome and the audited reasons.
fn prove_audited(
    peer: TaPeer,
    registry: Result<TaCallerRegistry, Refusal>,
    probe: &FakeProbe,
) -> (TaCaller, Vec<UnprovenReason>) {
    let lines = RefCell::new(Vec::new());
    let audit = |r: &Refusal| lines.borrow_mut().push(r.reason);
    let caller = prove_with(peer, registry, probe, &audit);
    (caller, lines.into_inner())
}

/// The refusal reason, asserting exactly one audit line carried it.
fn refused(outcome: (TaCaller, Vec<UnprovenReason>)) -> UnprovenReason {
    match outcome {
        (TaCaller::Unproven(refusal), lines) => {
            assert_eq!(lines, vec![refusal.reason], "one audit line per refusal");
            refusal.reason
        }
        (TaCaller::Proven(p), _) => panic!("expected caller_unproven, got proven {p:?}"),
    }
}

/// #13316 first red: a socket peer running some other executable is
/// refused, even with a valid registry.
#[test]
fn a_peer_with_another_exe_is_refused_caller_unproven() {
    let mut probe = FakeProbe::ta();
    probe.spawn(7200, Some(1), 900, "/usr/bin/python3");
    let reason = refused(prove_audited(kernel(7200), hash_registry(), &probe));
    assert_eq!(reason, UnprovenReason::PathMismatch);
}

/// #13316 first red: HTTP carries no kernel peer and is never proven; no
/// process is read for it.
#[test]
fn an_http_request_is_unproven() {
    let probe = FakeProbe::ta();
    let reason = refused(prove_audited(TaPeer::Http, hash_registry(), &probe));
    assert_eq!(reason, UnprovenReason::Http);
    assert!(probe.exe_reads.borrow().is_empty());
}

/// #13316: a socket that could not read the peer pid is unproven.
#[test]
fn a_socket_peer_without_a_pid_is_unproven() {
    let probe = FakeProbe::ta();
    let reason = refused(prove_audited(
        TaPeer::from_socket(None),
        hash_registry(),
        &probe,
    ));
    assert_eq!(reason, UnprovenReason::NoPeerPid);
}

/// #13316: the registered executable, exactly, with its pinned hash.
#[test]
fn the_registered_ta_exe_with_its_pinned_hash_is_proven() {
    let probe = FakeProbe::ta();
    let (caller, lines) = prove_audited(kernel(TA_PID), hash_registry(), &probe);
    assert_eq!(
        caller,
        TaCaller::Proven(ProvenTa {
            pid: TA_PID,
            exe: PathBuf::from(TA),
            identity: TaIdentity::Sha256(TA_HASH.to_string()),
            start_time: 900,
        })
    );
    assert!(lines.is_empty(), "a proven caller writes no audit line");
}

/// #13316: a shell `ta` spawned is refused; its parent is never consulted.
#[test]
fn a_child_of_ta_is_refused_caller_unproven() {
    let mut probe = FakeProbe::ta();
    probe.spawn(7300, Some(TA_PID), 950, "/bin/sh");
    let reason = refused(prove_audited(kernel(7300), hash_registry(), &probe));
    assert_eq!(reason, UnprovenReason::PathMismatch);
    assert_eq!(*probe.exe_reads.borrow(), vec![7300], "no ancestor walk");
}

/// #13316: a pid that now names a process started after the request
/// arrived is refused, even when that process is `ta`.
#[test]
fn a_reused_pid_is_refused_caller_unproven() {
    let mut probe = FakeProbe::ta();
    probe.spawn(TA_PID, Some(1), SEEN_AT + 5, TA);
    let reason = refused(prove_audited(kernel(TA_PID), hash_registry(), &probe));
    assert_eq!(reason, UnprovenReason::ReusedPid);
}

/// #13316: the registered path running other bytes is refused.
#[test]
fn a_sha256_mismatch_is_refused_caller_unproven() {
    let mut probe = FakeProbe::ta();
    probe
        .hashes
        .insert(PathBuf::from(TA), OTHER_HASH.to_string());
    let reason = refused(prove_audited(kernel(TA_PID), hash_registry(), &probe));
    assert_eq!(reason, UnprovenReason::HashMismatch);
}

/// #13316: on a signing host, a signed pin that the running code fails is
/// refused; a host that cannot check signatures falls back to the sha256.
#[test]
fn a_signature_mismatch_is_refused_caller_unproven() {
    let text = format!(
        "[[binary]]\npath = \"{TA}\"\nteam_id = \"4JH68XUHC5\"\n\
         identifier = \"com.trusty.ta\"\nsha256 = \"{TA_HASH}\"\n"
    );
    let registry = || Ok(parse_registry(&text).expect("valid registry"));
    let mut probe = FakeProbe::ta();
    probe.signs = true;
    probe.signature = CodesignRun::Exited(Some(3), "test-requirement: failed".to_string());
    let reason = refused(prove_audited(kernel(TA_PID), registry(), &probe));
    assert_eq!(reason, UnprovenReason::SignatureMismatch);

    probe.signs = false;
    let (caller, _) = prove_audited(kernel(TA_PID), registry(), &probe);
    assert!(
        matches!(
            caller,
            TaCaller::Proven(ProvenTa {
                identity: TaIdentity::Sha256(_),
                ..
            })
        ),
        "{caller:?}"
    );
}

/// #13316: no registry file is `registry_missing`, not a pass.
#[test]
fn a_missing_registry_is_refused_caller_unproven() {
    let dir = tempfile::tempdir().expect("tempdir");
    let registry = load_registry(&dir.path().join(REGISTRY_FILE));
    let probe = FakeProbe::ta();
    let reason = refused(prove_audited(kernel(TA_PID), registry, &probe));
    assert_eq!(reason, UnprovenReason::RegistryMissing);
}

/// #13316: the registry schema is closed; an unknown key — such as a
/// recipient — makes the whole file invalid.
#[test]
fn an_unknown_registry_key_is_refused_caller_unproven() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(REGISTRY_FILE);
    let text = format!("[[binary]]\npath = \"{TA}\"\nsha256 = \"{TA_HASH}\"\nrecipient = \"U1\"\n");
    std::fs::write(&path, text).expect("write registry");
    let registry = load_registry(&path);
    let probe = FakeProbe::ta();
    let reason = refused(prove_audited(kernel(TA_PID), registry, &probe));
    assert_eq!(reason, UnprovenReason::RegistryInvalid);
}

/// #13316: a recheck after the body read refuses a pid whose executable
/// changed.
#[test]
fn a_recheck_after_the_exe_changed_is_refused_caller_unproven() {
    let mut probe = FakeProbe::ta();
    let TaCaller::Proven(proven) = prove_audited(kernel(TA_PID), hash_registry(), &probe).0 else {
        panic!("expected proven");
    };
    probe.spawn(TA_PID, Some(1), 900, "/usr/bin/python3");
    let lines = RefCell::new(Vec::new());
    let audit = |r: &Refusal| lines.borrow_mut().push(r.reason);
    let caller = recheck_with(&proven, &probe, &audit);
    assert!(
        matches!(&caller, TaCaller::Unproven(r) if r.reason == UnprovenReason::RecheckMismatch),
        "{caller:?}"
    );
    assert_eq!(lines.into_inner(), vec![UnprovenReason::RecheckMismatch]);
}

/// #13316: a recheck of the unchanged process stays proven, silently.
#[test]
fn a_recheck_of_the_same_process_stays_proven() {
    let probe = FakeProbe::ta();
    let TaCaller::Proven(proven) = prove_audited(kernel(TA_PID), hash_registry(), &probe).0 else {
        panic!("expected proven");
    };
    let lines = RefCell::new(Vec::new());
    let audit = |r: &Refusal| lines.borrow_mut().push(r.reason);
    assert_eq!(
        recheck_with(&proven, &probe, &audit),
        TaCaller::Proven(proven.clone())
    );
    assert!(
        lines.into_inner().is_empty(),
        "no audit line on a passing recheck"
    );
}

/// #13316: entries that could escape a code requirement, or pin nothing,
/// are refused at parse.
#[test]
fn a_malformed_registry_entry_is_refused() {
    for body in [
        format!("path = \"relative/ta\"\nsha256 = \"{TA_HASH}\""),
        format!("path = \"{TA}\""),
        format!("path = \"{TA}\"\nteam_id = \"4JH68XUHC5\"\nidentifier = \"a\\\" or true\""),
        format!("path = \"{TA}\"\nsha256 = \"abc\""),
        // #13316 D2: `tagent` gets no entry.
        format!("path = \"/opt/trusty/bin/tagent\"\nsha256 = \"{TA_HASH}\""),
    ] {
        let text = format!("[[binary]]\n{body}\n");
        assert!(parse_registry(&text).is_err(), "accepted: {text}");
    }
    assert!(
        parse_registry("binary = []\n").is_err(),
        "an empty registry"
    );
}

/// #13316 D2: a Team ID alone admits every trusty-signed binary (tm too),
/// so the registry refuses one without its signing identifier.
#[test]
fn a_team_id_without_identifier_is_refused_in_the_registry() {
    let text =
        format!("[[binary]]\npath = \"{TA}\"\nteam_id = \"4JH68XUHC5\"\nsha256 = \"{TA_HASH}\"\n");
    let err = parse_registry(&text).expect_err("team_id alone must be refused");
    assert!(err.contains("team_id needs an identifier"), "{err}");
}

/// #13316 D2: the real `ta` binary in another role (`ta ask`, which a model
/// tool can run) is refused; only `ta ask-daemon <id>` passes.
#[test]
fn a_peer_running_ta_ask_is_refused() {
    let mut probe = FakeProbe::ta();
    probe
        .argvs
        .insert(TA_PID, argv(&[TA, "ask", "send the result"]));
    let reason = refused(prove_audited(kernel(TA_PID), hash_registry(), &probe));
    assert_eq!(reason, UnprovenReason::ArgvMismatch);

    probe.argvs.remove(&TA_PID);
    let reason = refused(prove_audited(kernel(TA_PID), hash_registry(), &probe));
    assert_eq!(reason, UnprovenReason::ArgvUnreadable);
}

/// #13316 D2: `argv[0]` must be absolute and resolve to the pinned exe;
/// the argv must be exactly `<exe> ask-daemon <id>`.
#[test]
fn argv0_must_resolve_to_the_pinned_exe() {
    let pinned = Path::new(TA);
    let link = "/usr/local/bin/ta";
    let resolve = |p: &Path| -> Result<PathBuf, String> {
        match p.to_str() {
            Some("/usr/local/bin/ta") => Ok(PathBuf::from(TA)),
            Some("/tmp/evil/ta") => Ok(PathBuf::from("/tmp/evil/ta")),
            _ => Err("no such file".to_string()),
        }
    };
    assert_eq!(
        ta_argv_ok(&argv(&[TA, "ask-daemon", "i"]), pinned, resolve),
        Ok(())
    );
    assert_eq!(
        ta_argv_ok(&argv(&[link, "ask-daemon", "i"]), pinned, resolve),
        Ok(())
    );
    for bad in [
        argv(&["ta", "ask-daemon", "i"]),
        argv(&["/tmp/evil/ta", "ask-daemon", "i"]),
        argv(&["/opt/trusty/bin/python3", "ask-daemon", "i"]),
        argv(&["/gone/ta", "ask-daemon", "i"]),
        argv(&[TA, "ask-daemon"]),
        argv(&[TA, "ask-daemon", "i", "extra"]),
        argv(&[TA, "ask", "i"]),
    ] {
        assert!(
            ta_argv_ok(&bad, pinned, resolve).is_err(),
            "accepted {bad:?}"
        );
    }
}

/// #13316 D2: the post-read recheck re-runs the argv check.
#[test]
fn a_recheck_after_the_argv_changed_is_refused_caller_unproven() {
    let mut probe = FakeProbe::ta();
    let TaCaller::Proven(proven) = prove_audited(kernel(TA_PID), hash_registry(), &probe).0 else {
        panic!("expected proven");
    };
    probe.argvs.insert(TA_PID, argv(&[TA, "ask", "i"]));
    let lines = RefCell::new(Vec::new());
    let audit = |r: &Refusal| lines.borrow_mut().push(r.reason);
    let caller = recheck_with(&proven, &probe, &audit);
    assert!(
        matches!(&caller, TaCaller::Unproven(r) if r.reason == UnprovenReason::RecheckMismatch),
        "{caller:?}"
    );
    assert_eq!(lines.into_inner(), vec![UnprovenReason::RecheckMismatch]);
}

/// The signed-pin registry with the codesign outcome `run`.
fn signed_outcome(run: CodesignRun) -> UnprovenReason {
    let text = format!(
        "[[binary]]\npath = \"{TA}\"\nteam_id = \"4JH68XUHC5\"\nidentifier = \"com.trusty.ta\"\n"
    );
    let mut probe = FakeProbe::ta();
    probe.signs = true;
    probe.signature = run;
    let registry = Ok(parse_registry(&text).expect("valid registry"));
    refused(prove_audited(kernel(TA_PID), registry, &probe))
}

/// 🔴 #13316: the proof and the recheck each hand `codesign` the whole
/// requirement. Without the identifier any trusty-signed binary passes;
/// without the team any Apple-issued signature with that identifier does.
#[test]
fn the_signature_requirement_names_the_identifier_and_the_team() {
    const REQUIREMENT: &str = "identifier \"com.trusty.ta\" and anchor apple generic and \
                               certificate leaf[subject.OU] = \"4JH68XUHC5\"";
    let text = format!(
        "[[binary]]\npath = \"{TA}\"\nteam_id = \"4JH68XUHC5\"\nidentifier = \"com.trusty.ta\"\n"
    );
    let mut probe = FakeProbe::ta();
    probe.signs = true;
    let registry = Ok(parse_registry(&text).expect("valid registry"));
    let TaCaller::Proven(proven) = prove_audited(kernel(TA_PID), registry, &probe).0 else {
        panic!("expected proven");
    };
    assert_eq!(probe.requirements.take(), [REQUIREMENT], "prove_with");

    let caller = recheck_with(&proven, &probe, &|_: &Refusal| {});
    assert_eq!(caller, TaCaller::Proven(proven.clone()));
    assert_eq!(probe.requirements.take(), [REQUIREMENT], "recheck_with");
}

/// #13316 D2 (a): a codesign that runs past its bound refuses.
#[test]
fn a_codesign_timeout_refuses() {
    let reason = signed_outcome(CodesignRun::TimedOut(CODESIGN_TIMEOUT));
    assert_eq!(reason, UnprovenReason::CodesignTimeout);
}

/// #13316 D2 (a): a codesign that cannot start (missing binary) refuses.
#[test]
fn a_codesign_spawn_error_refuses() {
    let reason = signed_outcome(CodesignRun::SpawnFailed(
        "/usr/bin/codesign: not found".into(),
    ));
    assert_eq!(reason, UnprovenReason::CodesignUnavailable);
}

/// #13316 D2 (a): every non-zero exit refuses — 1 and 3 as a mismatch,
/// any other code or a signal as a failure.
#[test]
fn a_codesign_nonzero_exit_refuses() {
    for (run, want) in [
        (
            CodesignRun::Exited(Some(1), String::new()),
            UnprovenReason::SignatureMismatch,
        ),
        (
            CodesignRun::Exited(Some(2), "usage".into()),
            UnprovenReason::CodesignFailed,
        ),
        (
            CodesignRun::Exited(Some(255), String::new()),
            UnprovenReason::CodesignFailed,
        ),
        (
            CodesignRun::Exited(None, String::new()),
            UnprovenReason::CodesignFailed,
        ),
    ] {
        assert_eq!(signed_outcome(run), want);
    }
}

/// #13316 D2: a pid that names another process after the identity check —
/// reused while codesign or the hash ran — is refused.
#[test]
fn a_pid_reused_during_the_identity_check_is_refused() {
    let mut probe = FakeProbe::ta();
    probe.restart = Some((1, 950));
    let reason = refused(prove_audited(kernel(TA_PID), hash_registry(), &probe));
    assert_eq!(reason, UnprovenReason::ReusedPid);
}

/// #13316 D2 (a): the runner stops and reaps a child past its timeout, and
/// reports a missing program as a spawn error — with no codesign involved.
#[test]
fn run_bounded_reaps_a_child_past_its_timeout() {
    let started = std::time::Instant::now();
    let run = run_bounded(
        Path::new("/bin/sleep"),
        &["30".to_string()],
        std::time::Duration::from_millis(100),
    );
    assert!(matches!(run, CodesignRun::TimedOut(_)), "{run:?}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "did not wait out sleep"
    );

    let missing = run_bounded(Path::new("/nonexistent/codesign"), &[], CODESIGN_TIMEOUT);
    assert!(
        matches!(missing, CodesignRun::SpawnFailed(_)),
        "{missing:?}"
    );
}

/// #13316: the codesign child inherits no environment, so no `PATH`,
/// `DYLD_*` or `CODESIGN_ALLOCATE` of the daemon reaches it. The child
/// prints its environment to stderr, which the runner captures.
#[test]
fn run_bounded_gives_the_child_an_empty_environment() {
    assert!(
        std::env::var_os("HOME").is_some(),
        "the test process needs HOME set to show it is not inherited"
    );
    let run = run_bounded(
        Path::new("/bin/sh"),
        &["-c".to_string(), "/usr/bin/env 1>&2".to_string()],
        CODESIGN_TIMEOUT,
    );
    let CodesignRun::Exited(Some(0), env) = run else {
        panic!("expected a clean exit, got {run:?}");
    };
    assert!(!env.contains("HOME="), "HOME was inherited: {env}");
    assert!(!env.contains("CARGO"), "cargo's env was inherited: {env}");
}

/// #13316: `ta ask-daemon ""` names no instance and is refused.
#[test]
fn an_empty_ask_daemon_id_is_refused() {
    let err = ta_argv_ok(&argv(&[TA, "ask-daemon", ""]), Path::new(TA), |p| {
        Ok(p.to_path_buf())
    })
    .expect_err("an empty id must be refused");
    assert!(err.contains("instance id"), "{err}");
}

/// #13316: the post-read recheck re-verifies the identity, so the pinned
/// path now running other bytes is refused.
#[test]
fn a_recheck_after_the_identity_changed_is_refused() {
    let mut probe = FakeProbe::ta();
    let TaCaller::Proven(proven) = prove_audited(kernel(TA_PID), hash_registry(), &probe).0 else {
        panic!("expected proven");
    };
    probe
        .hashes
        .insert(PathBuf::from(TA), OTHER_HASH.to_string());
    let lines = RefCell::new(Vec::new());
    let audit = |r: &Refusal| lines.borrow_mut().push(r.reason);
    let caller = recheck_with(&proven, &probe, &audit);
    assert!(
        matches!(&caller, TaCaller::Unproven(r)
            if r.reason == UnprovenReason::RecheckMismatch && r.detail.contains("sha256")),
        "{caller:?}"
    );
    assert_eq!(lines.into_inner(), vec![UnprovenReason::RecheckMismatch]);
}
