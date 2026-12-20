//! Unit tests for `tctl uninstall` (#13842), every seam injected.
//!
//! Why: the failure paths (foreign copy, eviction, record, tm, leftovers) must
//! be provable without the real HOME, PATH, launchd domain or `~/.cargo`.
//! What: a temp root holds home, `$CARGO_HOME/bin`, stub tools, the install
//! record, the data dir and the project; a fake [`ServiceEnv`] stands in for
//! launchd and a fake [`CommandRunner`] for cargo, mise, tm, git and ps.
//! Test: this file.

#![cfg(unix)]

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt as _;

use serde_json::{json, Value};
use trusty_common::launchd_labels::{EvictionOutcome, LabelEviction};

use super::preflight::CargoState;
use super::steps::{self, leftover};
use super::*;
use crate::commands::content_step::RunOutput;

const M: &str = "trusty-review";

/// Writes a mode-0755 stub at `path`.
fn exe(path: &Path) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, "#!/bin/sh\nexit 0\n").expect("write stub");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn running_as_root() -> bool {
    // SAFETY: geteuid(2) takes no arguments and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// A temp host: home, cargo bin, stub tools, record, data dir, project.
struct Fx {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Fx {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(tmp.path()).expect("canonical root");
        for dir in [
            "home/.local/bin",
            "cargo/bin",
            "tools",
            "tm",
            "data",
            "work/proj",
        ] {
            std::fs::create_dir_all(root.join(dir)).expect("mkdir");
        }
        for tool in ["cargo", "mise", "git", "ps"] {
            exe(&root.join("tools").join(tool));
        }
        exe(&root.join("tm/tm"));
        Self { _tmp: tmp, root }
    }
    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }
    fn cargo_bin(&self) -> PathBuf {
        self.p("cargo/bin")
    }
    fn record(&self) -> PathBuf {
        self.p("data/trusty-installer/deployment.json")
    }
    fn plist(&self) -> PathBuf {
        self.p("home/Library/LaunchAgents/com.trusty.review.plist")
    }
    fn shim(&self) -> PathBuf {
        self.p("home/.local/share/mise/shims/trusty-review")
    }
    /// `PATH` = stub tools, tm, cargo bin, then `extra`.
    fn path(&self, with_tm: bool, extra: &[PathBuf]) -> OsString {
        let mut dirs = vec![self.p("tools")];
        if with_tm {
            dirs.push(self.p("tm"));
        }
        dirs.push(self.cargo_bin());
        dirs.extend(extra.iter().cloned());
        std::env::join_paths(dirs).expect("join PATH")
    }
    fn write_record(&self, members: Value) {
        std::fs::create_dir_all(self.record().parent().expect("parent")).expect("mkdir");
        let body = json!({"schema": 1, "members": members});
        std::fs::write(self.record(), body.to_string()).expect("write record");
    }
    fn entry(&self, bin: &str) -> Value {
        json!([{"name": bin, "path": self.cargo_bin().join(bin), "version": "1.0.0", "sha256": null}])
    }
    /// trusty-review and trusty-search installed and recorded; a loaded unit.
    fn install(&self) {
        exe(&self.cargo_bin().join(M));
        exe(&self.cargo_bin().join("trusty-search"));
        self.write_record(json!({M: self.entry(M), "trusty-search": self.entry("trusty-search")}));
        std::fs::create_dir_all(self.plist().parent().expect("parent")).expect("mkdir");
        std::fs::write(self.plist(), "<plist/>").expect("write plist");
    }
    fn host<'a>(&self, path: OsString, svc: &'a Svc, runner: &'a Runner) -> Host<'a> {
        let data_dir = self.p("data/trusty-review");
        Host {
            home: self.p("home"),
            install_dir: Some(self.cargo_bin()),
            path_var: Some(path),
            cwd: self.p("work/proj"),
            record_path: Ok(self.record()),
            inbox_root: Some(data_dir.join("webhook-inbox")),
            data_dir: Some(data_dir),
            mise_shim_dirs: mise_shim_dirs(&self.p("home"), None, None),
            service: svc,
            runner,
        }
    }
    /// Every entry under the root: path, then bytes, link target or `dir`.
    fn snapshot(&self) -> BTreeMap<PathBuf, String> {
        fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, String>) {
            for entry in std::fs::read_dir(dir).expect("read_dir").flatten() {
                let path = entry.path();
                let meta = std::fs::symlink_metadata(&path).expect("meta");
                let value = if meta.is_dir() {
                    walk(&path, out);
                    "dir".to_owned()
                } else if meta.file_type().is_symlink() {
                    format!("-> {:?}", std::fs::read_link(&path).expect("link"))
                } else {
                    String::from_utf8_lossy(&std::fs::read(&path).expect("read")).into_owned()
                };
                out.insert(path, value);
            }
        }
        let mut out = BTreeMap::new();
        walk(&self.root, &mut out);
        out
    }
}

/// launchd: evicting deletes the plist, or fails when told to.
struct Svc {
    plist: PathBuf,
    fail: Cell<bool>,
    evictions: Cell<usize>,
}

impl Svc {
    fn new(fx: &Fx) -> Self {
        Self {
            plist: fx.plist(),
            fail: Cell::new(false),
            evictions: Cell::new(0),
        }
    }
}

impl ServiceEnv for Svc {
    fn plist_present(&self, _: &str) -> bool {
        false
    }
    fn run_service_install(&self, _: &str, _: Option<&Path>) -> anyhow::Result<()> {
        anyhow::bail!("not reached")
    }
    fn is_loaded(&self, _: &str) -> bool {
        false
    }
    fn bootstrap_fallback(&self, _: &str) -> anyhow::Result<()> {
        anyhow::bail!("not reached")
    }
    fn port_guard(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn evict_retired(&self, _: &str) -> Vec<LabelEviction> {
        self.evictions.set(self.evictions.get() + 1);
        let outcome = if self.fail.get() {
            EvictionOutcome::Failed("`launchctl bootout` failed: refused".into())
        } else if std::fs::remove_file(&self.plist).is_ok() {
            EvictionOutcome::Evicted
        } else {
            EvictionOutcome::Absent
        };
        vec![LabelEviction::new("com.trusty.review", outcome)]
    }
}

type Handler = Box<dyn Fn(&str, &[&str]) -> std::io::Result<RunOutput>>;

/// Helper commands: records each call, answers through `handler`.
struct Runner {
    calls: RefCell<Vec<String>>,
    handler: Handler,
}

fn out(success: bool, stdout: &str) -> std::io::Result<RunOutput> {
    Ok(RunOutput {
        success,
        code: Some(if success { 0 } else { 1 }),
        stdout: stdout.to_owned(),
        stderr: if success {
            String::new()
        } else {
            "boom".into()
        },
    })
}

impl Runner {
    fn with(handler: impl Fn(&str, &[&str]) -> std::io::Result<RunOutput> + 'static) -> Self {
        Self {
            calls: RefCell::new(Vec::new()),
            handler: Box::new(handler),
        }
    }
    /// Every tool succeeds; git says "not a repo"; ps lists nothing.
    fn ok() -> Self {
        Self::with(|name, args| match (name, args) {
            ("git", _) => out(false, ""),
            ("tm", ["--version"]) => out(true, "tm 2.1.0"),
            ("tm", _) => out(true, "MCP server 'trusty-review' not found (no change)"),
            _ => out(true, ""),
        })
    }
    fn called(&self, needle: &str) -> bool {
        self.calls.borrow().iter().any(|c| c.contains(needle))
    }
}

impl CommandRunner for Runner {
    fn run(&self, program: &Path, args: &[&str]) -> std::io::Result<RunOutput> {
        let name = program
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        self.calls
            .borrow_mut()
            .push(format!("{name} {}", args.join(" ")));
        (self.handler)(&name, args)
    }
}

fn run(fx: &Fx, path: OsString, svc: &Svc, runner: &Runner, dry_run: bool) -> Report {
    let host = fx.host(path, svc, runner);
    run_with(
        &host,
        &Options {
            member: M.to_owned(),
            dry_run,
        },
    )
}

fn record_members(fx: &Fx) -> Value {
    let text = std::fs::read_to_string(fx.record()).expect("record");
    serde_json::from_str::<Value>(&text).expect("json")["members"].clone()
}

fn step<'r>(report: &'r Report, name: &str) -> &'r Step {
    report
        .steps
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("no {name} step: {report:#?}"))
}

/// Why (#13842 AC5): a default member must never be uninstalled and then
/// reinstalled by a bare upgrade.
/// What: every allow-listed name is in `OPT_IN_MEMBERS`.
/// Test: This is the test.
#[test]
fn allow_list_is_a_subset_of_opt_in_members_13842() {
    for name in UNINSTALL_ALLOW_LIST {
        assert!(
            crate::commands::stable_set::OPT_IN_MEMBERS.contains(name),
            "{name} is not opt-in"
        );
    }
    assert_eq!(UNINSTALL_ALLOW_LIST, ["trusty-review"]);
}

/// Why (AC5): a bare run, another member or two members are usage errors.
/// What: only `[trusty-review]` parses.
/// Test: This is the test.
#[test]
fn parse_member_refuses_bare_extra_and_other_members_13842() {
    let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
    assert_eq!(parse_member(&s(&[M])).as_deref(), Ok(M));
    for bad in [&[][..], &["trusty-search"], &["trusty-analyze"], &[M, M]] {
        assert!(parse_member(&s(bad)).is_err(), "{bad:?}");
    }
    let report = Report::usage(None, false, "x".into());
    assert_eq!(
        (report.exit_code, report.status),
        (EXIT_USAGE, Status::UsageError)
    );
}

/// Why (AC4): a run with no terminal and no `-y` must exit 3, not prompt.
/// What: the gate truth table.
/// Test: This is the test.
#[test]
fn gate_refuses_without_a_terminal_or_yes_13842() {
    assert_eq!(gate(false, false, false), Gate::Refuse);
    assert_eq!(gate(false, false, true), Gate::Prompt);
    assert_eq!(gate(false, true, false), Gate::Proceed);
    assert_eq!(gate(true, false, false), Gate::Proceed);
}

/// Why: mise keeps its shims under its data dir, which two env vars move.
/// What: `$MISE_DATA_DIR` wins, then `$XDG_DATA_HOME`; the default is kept.
/// Test: This is the test.
#[test]
fn mise_shim_dirs_follow_the_mise_env_13842() {
    let home = Path::new("/h");
    let default = PathBuf::from("/h/.local/share/mise/shims");
    assert_eq!(
        mise_shim_dirs(home, None, None),
        std::slice::from_ref(&default)
    );
    assert_eq!(
        mise_shim_dirs(home, Some("/m".into()), Some("/x".into())),
        [PathBuf::from("/m/shims"), default.clone()]
    );
    assert_eq!(
        mise_shim_dirs(home, None, Some("/x".into())),
        [PathBuf::from("/x/mise/shims"), default]
    );
}

/// Why (AC1, AC9, AC10, step 3): the full run.
/// What: with review installed, recorded, a unit loaded, a legacy copy off
/// PATH and `.mcp.json` in cwd and its parent, the run exits 0. The binaries,
/// plist, record entry and cwd key are gone; nothing resolves; trusty-search's
/// binary and record entry are unchanged; the parent file is unchanged and
/// listed as a leftover; tm was asked to remove the entry.
/// Test: This is the test.
#[test]
fn full_uninstall_removes_binaries_record_plist_and_mcp_13842() {
    let fx = Fx::new();
    fx.install();
    exe(&fx.p("home/.local/bin/trusty-review"));
    let servers = json!({"trusty-search": {"command": "trusty-search"},
        M: {"command": M}, "trusty-memory": {"command": "trusty-memory"}});
    let cwd_mcp = fx.p("work/proj/.mcp.json");
    std::fs::write(&cwd_mcp, json!({"mcpServers": servers, "x": 1}).to_string()).expect("mcp");
    let parent_mcp = fx.p("work/.mcp.json");
    let parent_body = json!({"mcpServers": {M: {"command": M}}}).to_string();
    std::fs::write(&parent_mcp, &parent_body).expect("parent mcp");
    let search_before = record_members(&fx)["trusty-search"].clone();
    let (svc, runner) = (Svc::new(&fx), Runner::ok());

    let report = run(&fx, fx.path(true, &[]), &svc, &runner, false);

    assert_eq!(report.exit_code, EXIT_OK, "{report:#?}");
    assert_eq!(report.status, Status::Removed);
    assert!(!fx.cargo_bin().join(M).exists());
    assert!(!fx.p("home/.local/bin/trusty-review").exists());
    assert!(!fx.plist().exists());
    let members = record_members(&fx);
    assert!(members.get(M).is_none(), "{members}");
    assert_eq!(members["trusty-search"], search_before);
    assert!(fx.cargo_bin().join("trusty-search").exists());
    let host = fx.host(fx.path(true, &[]), &svc, &runner);
    assert_eq!(leftover(&host, M), None);
    let mcp: Value =
        serde_json::from_str(&std::fs::read_to_string(&cwd_mcp).expect("read")).expect("json");
    let mut expected = servers.clone();
    expected.as_object_mut().expect("obj").remove(M);
    assert_eq!(mcp, json!({"mcpServers": expected, "x": 1}));
    assert_eq!(
        std::fs::read_to_string(&parent_mcp).expect("read"),
        parent_body
    );
    let notes = report.notes.as_ref().expect("notes");
    assert_eq!(notes.leftover_mcp.len(), 1, "{notes:#?}");
    assert_eq!(notes.leftover_mcp[0].path, parent_mcp);
    assert!(runner.called("tm mcp remove trusty-review"));
    assert!(!runner.called("cargo"), "cargo metadata lists nothing");
}

/// Why (AC2): a repeat run and a repair run must both exit 0.
/// What: a second run reads `already_absent`; a host with only the record
/// entry left exits 0 and the entry is gone.
/// Test: This is the test.
#[test]
fn second_run_and_repair_run_exit_zero_13842() {
    let fx = Fx::new();
    fx.install();
    let (svc, runner) = (Svc::new(&fx), Runner::ok());
    assert_eq!(
        run(&fx, fx.path(true, &[]), &svc, &runner, false).exit_code,
        EXIT_OK
    );
    let again = run(&fx, fx.path(true, &[]), &svc, &runner, false);
    assert_eq!(
        (again.exit_code, again.status),
        (EXIT_OK, Status::AlreadyAbsent)
    );

    let repair = Fx::new();
    repair
        .write_record(json!({M: repair.entry(M), "trusty-search": repair.entry("trusty-search")}));
    let report = run(
        &repair,
        repair.path(true, &[]),
        &Svc::new(&repair),
        &runner,
        false,
    );
    assert_eq!(
        (report.exit_code, report.status),
        (EXIT_OK, Status::Removed),
        "{report:#?}"
    );
    assert!(record_members(&repair).get(M).is_none());
    assert!(record_members(&repair).get("trusty-search").is_some());
}

/// Why (AC4): `--dry-run` changes nothing and lists every step.
/// What: the tree is byte-identical after; the steps are the eight named
/// steps in order; no changing command ran; the report is one JSON object.
/// Test: This is the test.
#[test]
fn dry_run_changes_nothing_and_lists_every_step_13842() {
    let fx = Fx::new();
    fx.install();
    std::fs::write(
        fx.p("work/proj/.mcp.json"),
        json!({"mcpServers": {M: {}}}).to_string(),
    )
    .expect("mcp");
    let before = fx.snapshot();
    let (svc, runner) = (Svc::new(&fx), Runner::ok());

    let report = run(&fx, fx.path(true, &[]), &svc, &runner, true);

    assert_eq!(fx.snapshot(), before);
    assert_eq!(
        (report.exit_code, report.status),
        (EXIT_OK, Status::Planned)
    );
    let names: Vec<&str> = report.steps.iter().map(|s| s.name).collect();
    assert_eq!(
        names,
        [
            steps::PREFLIGHT,
            steps::EVICT,
            steps::REMOVE,
            steps::MISE,
            steps::FORGET,
            steps::MCP_PROJECT,
            steps::MCP_TM,
            steps::FINAL
        ]
    );
    assert_eq!(svc.evictions.get(), 0);
    for changing in ["mcp remove", "uninstall", "reshim"] {
        assert!(!runner.called(changing), "{changing}: {:?}", runner.calls);
    }
    assert!(serde_json::to_value(&report).expect("json").is_object());
}

/// Why (AC6): a copy tctl did not install must stop the run untouched.
/// What: a trusty-review in a foreign PATH dir exits 2 naming it, before
/// eviction, with the tree unchanged.
/// Test: This is the test.
#[test]
fn foreign_copy_on_path_exits_2_before_any_change_13842() {
    let fx = Fx::new();
    fx.install();
    let foreign = fx.p("opt/homebrew/bin");
    exe(&foreign.join(M));
    let before = fx.snapshot();
    let (svc, runner) = (Svc::new(&fx), Runner::ok());

    let report = run(
        &fx,
        fx.path(true, std::slice::from_ref(&foreign)),
        &svc,
        &runner,
        false,
    );

    assert_eq!(report.exit_code, EXIT_FAILED);
    let error = report.error.as_deref().expect("error");
    assert!(
        error.contains(&foreign.join(M).display().to_string()),
        "{error}"
    );
    assert_eq!(svc.evictions.get(), 0);
    assert_eq!(fx.snapshot(), before);
}

/// Why (AC8): a unit that will not go down stops the run; a rerun repairs.
/// What: exit 2 at eviction with the binary and record entry untouched; once
/// eviction works, the rerun exits 0.
/// Test: This is the test.
#[test]
fn eviction_failure_exits_2_and_a_second_run_repairs_13842() {
    let fx = Fx::new();
    fx.install();
    let (svc, runner) = (Svc::new(&fx), Runner::ok());
    svc.fail.set(true);
    let report = run(&fx, fx.path(true, &[]), &svc, &runner, false);
    assert_eq!(report.exit_code, EXIT_FAILED);
    assert_eq!(step(&report, steps::EVICT).status, StepStatus::Failed);
    assert!(fx.cargo_bin().join(M).exists());
    assert!(record_members(&fx).get(M).is_some());
    svc.fail.set(false);
    assert_eq!(
        run(&fx, fx.path(true, &[]), &svc, &runner, false).exit_code,
        EXIT_OK
    );
}

/// Why (AC8): an unwritable record exits 2; a rerun repairs.
/// What: with the record's directory read-only the forget step fails; once
/// writable, the rerun exits 0 and forgets the entry.
/// Test: This is the test.
#[test]
fn unwritable_record_exits_2_and_a_second_run_repairs_13842() {
    if running_as_root() {
        return;
    }
    let fx = Fx::new();
    fx.install();
    let dir = fx.record().parent().expect("parent").to_path_buf();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).expect("chmod");
    let (svc, runner) = (Svc::new(&fx), Runner::ok());
    let report = run(&fx, fx.path(true, &[]), &svc, &runner, false);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    assert_eq!(report.exit_code, EXIT_FAILED, "{report:#?}");
    assert_eq!(step(&report, steps::FORGET).status, StepStatus::Failed);
    assert!(record_members(&fx).get(M).is_some());
    let again = run(&fx, fx.path(true, &[]), &svc, &runner, false);
    assert_eq!(again.exit_code, EXIT_OK, "{again:#?}");
    assert!(record_members(&fx).get(M).is_none());
}

/// Why (AC8): a corrupt record is refused, never rewritten.
/// What: exit 2 at preflight, the record's bytes and the binary unchanged;
/// with a readable record the rerun exits 0.
/// Test: This is the test.
#[test]
fn corrupt_record_is_refused_not_rewritten_13842() {
    let fx = Fx::new();
    fx.install();
    std::fs::write(fx.record(), "{not json").expect("corrupt");
    let (svc, runner) = (Svc::new(&fx), Runner::ok());
    let report = run(&fx, fx.path(true, &[]), &svc, &runner, false);
    assert_eq!(report.exit_code, EXIT_FAILED);
    assert_eq!(step(&report, steps::PREFLIGHT).status, StepStatus::Failed);
    assert_eq!(
        std::fs::read_to_string(fx.record()).expect("read"),
        "{not json"
    );
    assert!(fx.cargo_bin().join(M).exists());
    assert_eq!(svc.evictions.get(), 0);
    fx.write_record(json!({M: fx.entry(M)}));
    assert_eq!(
        run(&fx, fx.path(true, &[]), &svc, &runner, false).exit_code,
        EXIT_OK
    );
}

/// Why (AC8): a failing `tm mcp remove` exits 2; a rerun repairs.
/// What: the first tm call fails (exit 2 at `mcp_tm`), the second passes.
/// Test: This is the test.
#[test]
fn tm_failure_exits_2_and_a_second_run_repairs_13842() {
    let fx = Fx::new();
    fx.install();
    let failed_once = Cell::new(false);
    let failed_once = std::rc::Rc::new(failed_once);
    let flag = failed_once.clone();
    let runner = Runner::with(move |name, args| match (name, args) {
        ("tm", ["mcp", ..]) if !flag.get() => {
            flag.set(true);
            out(false, "")
        }
        ("git", _) => out(false, ""),
        _ => out(true, ""),
    });
    let svc = Svc::new(&fx);
    let report = run(&fx, fx.path(true, &[]), &svc, &runner, false);
    assert_eq!(report.exit_code, EXIT_FAILED);
    assert_eq!(step(&report, steps::MCP_TM).status, StepStatus::Failed);
    assert!(failed_once.get());
    assert_eq!(
        run(&fx, fx.path(true, &[]), &svc, &runner, false).exit_code,
        EXIT_OK
    );
}

/// Why (step 6): without tm the tm-wide entry is skipped, with a reason.
/// What: no tm on PATH: exit 0, `mcp_tm` skipped naming tm.
/// Test: This is the test.
#[test]
fn absent_tm_is_skipped_with_a_reason_13842() {
    let fx = Fx::new();
    fx.install();
    let (svc, runner) = (Svc::new(&fx), Runner::ok());
    let report = run(&fx, fx.path(false, &[]), &svc, &runner, false);
    assert_eq!(report.exit_code, EXIT_OK);
    let tm = step(&report, steps::MCP_TM);
    assert_eq!(tm.status, StepStatus::Skipped);
    assert!(tm.detail.contains("tm is not on PATH"), "{}", tm.detail);
}

/// Why (AC7): a mise shim is cleared by `mise reshim`.
/// What: preflight classes the shim `mise_shim`; reshim deletes it; exit 0.
/// Test: This is the test.
#[test]
fn mise_shim_is_cleared_by_reshim_13842() {
    let fx = Fx::new();
    fx.install();
    exe(&fx.shim());
    let shim = fx.shim();
    let runner = Runner::with(move |name, _| {
        if name == "mise" {
            std::fs::remove_file(&shim).expect("reshim");
        }
        out(name != "git", "")
    });
    let svc = Svc::new(&fx);
    let shims = fx.shim().parent().expect("parent").to_path_buf();
    let report = run(&fx, fx.path(true, &[shims]), &svc, &runner, false);
    assert_eq!(report.exit_code, EXIT_OK, "{report:#?}");
    assert!(report
        .path_hits
        .iter()
        .any(|h| h.class == HitClass::MiseShim));
    assert_eq!(step(&report, steps::MISE).status, StepStatus::Done);
    assert!(!fx.shim().exists());
}

/// Why (AC7): a shim that still resolves after `mise reshim` exits 2, named.
/// What: reshim leaves the shim; exit 2 at `mise_reshim` naming its path.
/// Test: This is the test.
#[test]
fn mise_shim_that_still_resolves_exits_2_13842() {
    let fx = Fx::new();
    fx.install();
    exe(&fx.shim());
    let (svc, runner) = (Svc::new(&fx), Runner::ok());
    let shims = fx.shim().parent().expect("parent").to_path_buf();
    let report = run(&fx, fx.path(true, &[shims]), &svc, &runner, false);
    assert_eq!(report.exit_code, EXIT_FAILED);
    let mise = step(&report, steps::MISE);
    assert_eq!(mise.status, StepStatus::Failed);
    assert!(
        mise.detail.contains(&fx.shim().display().to_string()),
        "{}",
        mise.detail
    );
    assert!(runner.called("mise reshim"));
}

/// Why (step 7): a directory at `<install_dir>/trusty-review` still counts as
/// present, and the next bare upgrade would reinstall review.
/// What: the run leaves the directory and exits 2 at the final check naming it.
/// Test: This is the test.
#[test]
fn final_check_leftover_directory_exits_2_naming_it_13842() {
    let fx = Fx::new();
    let dir = fx.cargo_bin().join(M);
    std::fs::create_dir_all(&dir).expect("mkdir");
    let (svc, runner) = (Svc::new(&fx), Runner::ok());
    let report = run(&fx, fx.path(true, &[]), &svc, &runner, false);
    assert_eq!(report.exit_code, EXIT_FAILED, "{report:#?}");
    let last = step(&report, steps::FINAL);
    assert_eq!(last.status, StepStatus::Failed);
    assert!(
        last.detail.contains(&dir.display().to_string()),
        "{}",
        last.detail
    );
    assert!(dir.is_dir());
}

/// Why (step 7, #13770): a dangling symlink or a directory counts as present.
/// What: `leftover` names each; with nothing there it is `None`.
/// Test: This is the test.
#[test]
fn final_check_names_a_dangling_symlink_or_a_directory_13842() {
    let fx = Fx::new();
    let (svc, runner) = (Svc::new(&fx), Runner::ok());
    let host = fx.host(fx.path(true, &[]), &svc, &runner);
    let at = fx.cargo_bin().join(M);
    assert_eq!(leftover(&host, M), None);
    std::os::unix::fs::symlink(fx.p("nowhere"), &at).expect("symlink");
    assert_eq!(leftover(&host, M), Some(at.clone()));
    std::fs::remove_file(&at).expect("rm");
    std::fs::create_dir(&at).expect("mkdir");
    assert_eq!(leftover(&host, M), Some(at));
}

/// Why (step 1): a recorded path must name a trusty-review file before tctl
/// deletes it.
/// What: a record pointing review at `git` exits 2 at preflight; `git` stays.
/// Test: This is the test.
#[test]
fn recorded_path_not_naming_the_member_is_refused_13842() {
    let fx = Fx::new();
    let other = fx.cargo_bin().join("git");
    exe(&other);
    fx.write_record(json!({M: [{"name": M, "path": other, "sha256": null}]}));
    let (svc, runner) = (Svc::new(&fx), Runner::ok());
    let report = run(&fx, fx.path(true, &[]), &svc, &runner, false);
    assert_eq!(report.exit_code, EXIT_FAILED);
    assert_eq!(step(&report, steps::PREFLIGHT).status, StepStatus::Failed);
    assert!(other.exists());
}

/// Why (step 3): `cargo uninstall` runs only when cargo's metadata lists the
/// crate under one key and its binary is there; cargo exits 101 on a listed,
/// missing binary.
/// What: both metadata files are read, and one key in both counts once; with
/// the binary present cargo is called, without it the run still exits 0 and
/// cargo is not called.
/// Test: This is the test.
#[test]
fn cargo_uninstall_runs_only_when_cargo_can_13842() {
    let key = "trusty-review 1.0.0 (registry+https://github.com/rust-lang/crates.io-index)";
    let fx = Fx::new();
    let home = fx.p("cargo");
    let state = |name| preflight::cargo_state(&home, Some(&fx.cargo_bin()), name);
    assert_eq!(state(M), Ok(CargoState::NotListed));
    std::fs::write(
        home.join(".crates.toml"),
        format!("[v1]\n\"{key}\" = [\"{M}\"]\n"),
    )
    .expect("v1");
    assert!(matches!(state(M), Ok(CargoState::Skip(why)) if why.contains("not installed")));
    assert_eq!(state("trusty-search"), Ok(CargoState::NotListed));
    std::fs::write(
        home.join(".crates2.json"),
        json!({"installs": {key: {"bins": [M]}}}).to_string(),
    )
    .expect("v2");
    exe(&fx.cargo_bin().join(M));
    assert_eq!(state(M), Ok(CargoState::Uninstall));
    std::fs::remove_file(fx.cargo_bin().join(M)).expect("rm");

    let (svc, runner) = (Svc::new(&fx), Runner::ok());
    assert_eq!(
        run(&fx, fx.path(true, &[]), &svc, &runner, false).exit_code,
        EXIT_OK
    );
    assert!(
        !runner.called("cargo uninstall"),
        "binary absent: {:?}",
        runner.calls
    );
    fx.install();
    let runner = Runner::ok();
    assert_eq!(
        run(&fx, fx.path(true, &[]), &svc, &runner, false).exit_code,
        EXIT_OK
    );
    assert!(runner.called("cargo uninstall trusty-review"));
}

/// Why (step 8): live processes must be counted, not hidden.
/// What: two `serve --stdio` processes, one of them trusty-console's child,
/// plus a console-spawned `webhook-listen`; other programs are ignored.
/// Test: This is the test.
#[test]
fn process_scan_counts_serve_stdio_and_console_children_13842() {
    let ps = "  10     1 /opt/bin/trusty-console serve\n\
              \x20 11    10 /h/.cargo/bin/trusty-review serve --stdio\n\
              \x20 12    10 trusty-review webhook-listen\n\
              \x20 13     1 trusty-review serve --stdio\n\
              \x20 14     1 grep trusty-review serve --stdio\n";
    assert_eq!(report::scan_processes(ps, M), (2, 2));
    assert_eq!(report::scan_processes("", M), (0, 0));
}

/// Why (step 8): the report names kept data, its size and the held inbox.
/// What: a 5-byte log, two held deliveries, and the lines naming
/// `~/.claude.json`, the console `review` target and the reinstall command.
/// Test: This is the test.
#[test]
fn notes_report_kept_data_inbox_and_leftovers_13842() {
    let fx = Fx::new();
    std::fs::create_dir_all(fx.p("home/.trusty-review")).expect("mkdir");
    std::fs::write(fx.p("home/.trusty-review/a.log"), "12345").expect("log");
    let inbox = fx.p("data/trusty-review/webhook-inbox");
    std::fs::create_dir_all(&inbox).expect("mkdir");
    for f in ["1.json", "2.json", "skip.tmp"] {
        std::fs::write(inbox.join(f), "{}").expect("delivery");
    }
    let (svc, runner) = (Svc::new(&fx), Runner::ok());
    let notes = report::notes(&fx.host(fx.path(true, &[]), &svc, &runner), M);
    assert_eq!((notes.logs.exists, notes.logs.bytes), (true, 5));
    assert_eq!(notes.webhook_held, Some(2));
    assert_eq!(notes.processes.serve_stdio, Some(0));
    let lines = notes.lines.join("\n");
    for needle in [
        "~/.claude.json",
        "claude-config/.claude.json",
        "`review` webhook target",
        "tctl install trusty-review",
        "tm mcp add trusty-review",
        "code-critic",
    ] {
        assert!(lines.contains(needle), "{needle}:\n{lines}");
    }
}

/// Cargo's source suffix for a crates.io package-id key.
const CRATES_IO: &str = "(registry+https://github.com/rust-lang/crates.io-index)";

/// Writes `$CARGO_HOME/.crates2.json` with `installs`.
fn crates2(fx: &Fx, installs: Value) {
    let body = json!({ "installs": installs }).to_string();
    std::fs::write(fx.p("cargo/.crates2.json"), body).expect("crates2");
}

/// A runner whose cargo fails the way real cargo does on a record it cannot
/// honour (exit 101), so a wrongly issued `cargo uninstall` fails the run.
fn runner_with_strict_cargo() -> Runner {
    Runner::with(|name, _| match name {
        "cargo" => out(false, "error: corrupt metadata"),
        "git" => out(false, ""),
        _ => out(true, ""),
    })
}

fn assert_cargo_skipped(report: &Report, runner: &Runner, needle: &str) {
    assert_eq!(report.exit_code, EXIT_OK, "{report:#?}");
    assert!(!runner.called("cargo uninstall"), "{:?}", runner.calls);
    let remove = step(report, steps::REMOVE);
    assert!(
        remove.detail.contains("cargo uninstall skipped") && remove.detail.contains(needle),
        "{}",
        remove.detail
    );
}

/// Why (#13842 review): pre-#1318 trusty-review shipped a `trusty-console`
/// bin, and cargo keeps it under the old key, so `cargo uninstall
/// trusty-review` would delete trusty-console's binary (AC9).
/// What: a key owning `trusty-console` too skips cargo with a note naming it;
/// trusty-console's binary stays and the run exits 0.
/// Test: This is the test.
#[test]
fn cargo_record_owning_another_members_bin_is_not_uninstalled_13842() {
    let fx = Fx::new();
    fx.install();
    let console = fx.cargo_bin().join("trusty-console");
    exe(&console);
    let key = format!("trusty-review 0.3.0 {CRATES_IO}");
    crates2(&fx, json!({ key: {"bins": [M, "trusty-console"]} }));
    let runner = runner_with_strict_cargo();
    let report = run(&fx, fx.path(true, &[]), &Svc::new(&fx), &runner, false);
    assert_cargo_skipped(&report, &runner, "trusty-console");
    assert!(console.exists(), "another member's binary was deleted");
    assert!(!fx.cargo_bin().join(M).exists());
}

/// Why (#13842 review): two keys naming trusty-review make `cargo uninstall`
/// ambiguous; cargo refuses, which would break every rerun (AC2).
/// What: two matching keys skip cargo; the run exits 0.
/// Test: This is the test.
#[test]
fn two_cargo_keys_for_the_member_skip_cargo_uninstall_13842() {
    let fx = Fx::new();
    fx.install();
    let a = format!("trusty-review 0.3.0 {CRATES_IO}");
    let b = "trusty-review 1.0.0 (git+https://github.com/bobmatnyc/trusty-tools#abc)".to_owned();
    crates2(&fx, json!({ a: {"bins": [M]}, b: {"bins": [M]} }));
    let runner = runner_with_strict_cargo();
    let report = run(&fx, fx.path(true, &[]), &Svc::new(&fx), &runner, false);
    assert_cargo_skipped(&report, &runner, "2 keys");
}

/// Why (#13842 review): cargo exits 101 on a listed bin that is not there,
/// which would fail the run and every rerun (AC2).
/// What: the listed `trusty-review` is a dangling symlink; cargo is skipped,
/// the link is deleted, and the run exits 0.
/// Test: This is the test.
#[test]
fn missing_listed_bin_skips_cargo_uninstall_13842() {
    let fx = Fx::new();
    fx.install();
    let bin = fx.cargo_bin().join(M);
    std::fs::remove_file(&bin).expect("rm");
    std::os::unix::fs::symlink(fx.p("nowhere"), &bin).expect("symlink");
    let key = format!("trusty-review 0.3.0 {CRATES_IO}");
    crates2(&fx, json!({ key: {"bins": [M]} }));
    let runner = runner_with_strict_cargo();
    let report = run(&fx, fx.path(true, &[]), &Svc::new(&fx), &runner, false);
    assert_cargo_skipped(&report, &runner, "not installed");
    assert!(std::fs::symlink_metadata(&bin).is_err());
}
