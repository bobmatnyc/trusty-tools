//! #13115: the staleness pass resolves each workspace's harness root once.
//!
//! Why: `tm health` lists sessions, which runs `staleness_inputs_under` over
//! every Active/Errored record. Each record forked up to four `git rev-parse`
//! probes through `harness_dir`, so N records in one workspace forked 3N times.
//! What: counts the probes one pass makes through the `probe_seam` in
//! `core::harness_root`, with several records sharing one git workspace.
//! Test: this file.

use std::path::Path;

use super::summary::staleness_inputs_under;
use super::tests::{fake_base, make_record};
use crate::core::harness_root::probe_seam;
use crate::session_manager::{ManagedSessionState, SessionRecord};

/// Records in one workspace; more than the probes a single resolution needs.
const RECORDS: usize = 5;
/// One resolution's probes: `--git-common-dir`, `--git-dir`, `--show-toplevel`,
/// plus `--is-bare-repository` for a bare repository.
const PROBES_PER_RESOLUTION: usize = 4;

fn git_init(ws: &Path) {
    std::fs::create_dir_all(ws).unwrap();
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .arg(ws)
        .status()
        .unwrap();
    assert!(status.success(), "git init {ws:?}");
}

fn records_in(ws: &Path, n: usize) -> Vec<SessionRecord> {
    (0..n)
        .map(|_| {
            let mut r = make_record(None);
            r.state = ManagedSessionState::Active;
            r.workspace_path = Some(ws.to_path_buf());
            r
        })
        .collect()
}

/// Test: N records in one git workspace make at most one resolution's probes.
#[test]
fn one_workspace_probes_git_once_per_pass_13115() {
    let base = fake_base();
    let ws = base.path().join("ws");
    git_init(&ws);

    probe_seam::reset(false);
    let inputs = staleness_inputs_under(records_in(&ws, RECORDS), base.path());

    assert_eq!(inputs.len(), RECORDS, "one input per record");
    let probes = probe_seam::count();
    assert!(
        probes <= PROBES_PER_RESOLUTION,
        "{RECORDS} records in one workspace made {probes} git probes; at most \
         {PROBES_PER_RESOLUTION} (#13115)"
    );
}
