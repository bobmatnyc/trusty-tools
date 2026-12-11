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
    signs: bool,
    signature: Result<bool, String>,
    /// Every pid whose executable was read, in order.
    exe_reads: RefCell<Vec<u32>>,
}

impl FakeProbe {
    /// The registered `ta` running as `TA_PID`, started before `SEEN_AT`.
    fn ta() -> Self {
        let mut probe = Self {
            procs: HashMap::new(),
            hashes: HashMap::new(),
            signs: false,
            signature: Ok(true),
            exe_reads: RefCell::new(Vec::new()),
        };
        probe.spawn(TA_PID, Some(1), 900, TA);
        probe.hashes.insert(PathBuf::from(TA), TA_HASH.to_string());
        probe
    }

    fn spawn(&mut self, pid: u32, parent: Option<u32>, start: u64, exe: &str) {
        self.procs.insert(pid, (parent, start, PathBuf::from(exe)));
    }
}

impl TaProbe for FakeProbe {
    fn facts(&self, pid: u32) -> Result<ProcessFacts, String> {
        self.procs
            .get(&pid)
            .map(|(parent, start_time, _)| ProcessFacts {
                parent: *parent,
                start_time: *start_time,
            })
            .ok_or_else(|| format!("no process {pid}"))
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

    fn signature_matches(&self, _pid: u32, _requirement: &str) -> Result<bool, String> {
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
    probe.signature = Ok(false);
    let reason = refused(prove_audited(kernel(TA_PID), registry(), &probe));
    assert_eq!(reason, UnprovenReason::SignatureMismatch);

    probe.signs = false;
    let (caller, _) = prove_audited(kernel(TA_PID), registry(), &probe);
    assert!(
        matches!(caller, TaCaller::Proven(ProvenTa { identity: TaIdentity::Sha256(_), .. })),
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
    assert!(lines.into_inner().is_empty(), "no audit line on a passing recheck");
}

/// #13316: entries that could escape a code requirement, or pin nothing,
/// are refused at parse.
#[test]
fn a_malformed_registry_entry_is_refused() {
    for body in [
        format!("path = \"relative/ta\"\nsha256 = \"{TA_HASH}\""),
        format!("path = \"{TA}\""),
        format!("path = \"{TA}\"\nteam_id = \"4JH68XUHC5\""),
        format!("path = \"{TA}\"\nteam_id = \"4JH68XUHC5\"\nidentifier = \"a\\\" or true\""),
        format!("path = \"{TA}\"\nsha256 = \"abc\""),
    ] {
        let text = format!("[[binary]]\n{body}\n");
        assert!(parse_registry(&text).is_err(), "accepted: {text}");
    }
    assert!(parse_registry("binary = []\n").is_err(), "an empty registry");
}
