//! #9092: the launch shim refuses a spec naming the supervisor session.
//! #12308: it records the Architect `claude` it spawns.
//!
//! Hermetic: a scratch home holds the session store and the spec; the
//! "claude" is `/bin/sh`, which writes its pid and touches a marker so a test
//! can tell whether anything ran. The pane's tmux session is a stub provider.
//! No tmux, daemon or real `claude` is used.

use std::path::{Path, PathBuf};

use trusty_mpm::runtime::launch_spec::LaunchSpec;

use super::launch_from_spec_with;

const SESSION_ID: &str = "0708af71-2b5e-5dab-8c92-739ebdb04941";

/// The tmux session the stub provider reports for the shim's pane (#12308).
const SESSION: &str = "tm-architect";

/// #12308: the failure-note runner of a launch that must not fail its record.
fn no_note(argv: &[String]) -> Result<(), String> {
    panic!("a launch whose record landed noted a failure: {argv:?}")
}

/// A scratch home: `~/.trusty-mpm`, a project and a spec dir.
struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    /// A home whose store holds one `SESSION_ID` record of `kind`.
    fn new(kind: &str) -> Self {
        let h = Self {
            dir: tempfile::tempdir().expect("tempdir"),
        };
        std::fs::create_dir_all(h.project()).expect("project");
        std::fs::create_dir_all(h.specs()).expect("specs");
        let record = serde_json::json!({
            "id": SESSION_ID, "task": "t", "tmux_name": "tm-architect",
            "cwd": h.project(), "state": "stopped",
            "created_at": "2026-10-30T00:00:00Z", "kind": kind,
        });
        h.write_store(&serde_json::json!({ "sessions": { SESSION_ID: record } }).to_string());
        h
    }

    fn write_store(&self, raw: &str) {
        let store = self.root().join("session-manager");
        std::fs::create_dir_all(&store).expect("store dir");
        std::fs::write(store.join("sessions.json"), raw).expect("store");
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join(".trusty-mpm")
    }

    fn project(&self) -> PathBuf {
        self.dir.path().join("architect")
    }

    fn specs(&self) -> PathBuf {
        self.dir.path().join("specs")
    }

    /// The file the launched "claude" touches when it runs.
    fn marker(&self) -> PathBuf {
        self.dir.path().join("ran")
    }

    /// The file the launched "claude" writes its own pid (`$$`) to.
    fn pid_file(&self) -> PathBuf {
        self.dir.path().join("pid")
    }

    /// The pid the launched "claude" wrote, once it has.
    fn spawned_pid(&self) -> Option<u32> {
        std::fs::read_to_string(self.pid_file())
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    /// A spec for `session_id` in `cwd` that touches [`Self::marker`].
    fn spec(&self, session_id: &str, cwd: &Path) -> PathBuf {
        self.spec_with(session_id, cwd, Vec::new())
    }

    /// [`Self::spec`] that sets `env_set` (#11270: the profile stamp).
    fn spec_with(&self, session_id: &str, cwd: &Path, env_set: Vec<(String, String)>) -> PathBuf {
        let spec = LaunchSpec {
            session_id: session_id.to_owned(),
            launch_id: "aaaabbbbccccddddeeeeffff00009092".to_owned(),
            cwd: cwd.to_path_buf(),
            program: "/bin/sh".to_owned(),
            // #12308: `$$` is the spawned pid; STUB_HOLD keeps it alive for a bind.
            args: vec![
                "-c".to_owned(),
                format!(
                    "echo $$ > '{}'; touch '{}'; exec sleep \"${{STUB_HOLD:-0}}\"",
                    self.pid_file().display(),
                    self.marker().display()
                ),
            ],
            env_unset: Vec::new(),
            env_set,
        };
        spec.write_in(&self.specs()).expect("write spec")
    }

    /// Run the shim on `spec` under this home, as an operator pane would
    /// with the Claude Code markers stripped (`env -u CLAUDECODE ...`).
    /// #12308: the pane's tmux session is stubbed as [`SESSION`].
    fn launch(&self, spec: &Path) -> anyhow::Result<(i32, Option<i32>)> {
        launch_from_spec_with(
            spec,
            Some(&self.root()),
            None,
            || Ok(SESSION.to_owned()),
            no_note,
        )
    }

    /// Files in the launch-record directory; none when it is absent.
    fn record_files(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.root().join("architect-launch")) else {
            return Vec::new();
        };
        entries
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect()
    }
}

/// The critic's attack: a spec naming the supervisor session, run with the
/// Claude Code markers stripped, is refused before the spawn. Nothing runs,
/// and no launch record or sidecar is written.
#[test]
fn a_supervisor_spec_with_markers_stripped_writes_no_record_and_spawns_nothing_9092() {
    let h = Home::new("supervisor");
    let spec = h.spec(SESSION_ID, &h.project());

    let result = h.launch(&spec);
    std::thread::sleep(std::time::Duration::from_millis(200));

    assert!(h.record_files().is_empty(), "{:?}", h.record_files());
    assert!(!h.marker().exists(), "the supervisor spec spawned claude");
    let err = result.expect_err("a supervisor spec is refused");
    assert!(format!("{err:#}").contains("tm fleet relaunch"), "{err:#}");
}

/// An ordinary, unknown-kind or unlisted session launches as before,
/// including from a cwd that is not the record's workspace; so do an empty
/// session id and a missing store.
#[test]
fn ordinary_unknown_and_unlisted_specs_still_launch_9092() {
    let elsewhere = tempfile::tempdir().expect("tempdir");
    let cases: [(&str, &str, bool, bool); 6] = [
        ("ordinary", SESSION_ID, false, true),
        ("ordinary", SESSION_ID, false, false),
        ("a-kind-from-a-newer-tm", SESSION_ID, false, true),
        ("supervisor", "another-session", false, true),
        ("supervisor", "", false, true),
        ("supervisor", SESSION_ID, true, true),
    ];
    for (kind, id, drop_store, in_project) in cases {
        let h = Home::new(kind);
        if drop_store {
            std::fs::remove_dir_all(h.root()).expect("drop store");
        }
        let cwd = if in_project {
            h.project()
        } else {
            elsewhere.path().to_path_buf()
        };
        let spec = h.spec(id, &cwd);
        let (status, _) = h
            .launch(&spec)
            .unwrap_or_else(|e| panic!("{kind}/{id:?}/{drop_store}: {e:#}"));
        assert_eq!(status, 0, "{kind}/{id:?}");
        assert!(h.marker().exists(), "{kind}/{id:?} did not run");
        assert!(h.record_files().is_empty(), "{:?}", h.record_files());
    }
}

/// Fail-closed: a store that does not parse refuses a spec that names a
/// session, since its kind cannot be told; a spec with no session id still
/// launches.
#[test]
fn an_unreadable_store_refuses_a_spec_that_names_a_session_9092() {
    let h = Home::new("ordinary");
    h.write_store("{\"sessions\":");

    let err = h
        .launch(&h.spec(SESSION_ID, &h.project()))
        .expect_err("an unreadable store refuses");
    assert!(
        format!("{err:#}").contains("cannot tell whether it is the Architect's"),
        "{err:#}"
    );
    assert!(!h.marker().exists(), "claude started");

    let (status, _) = h.launch(&h.spec("", &h.project())).expect("no session id");
    assert_eq!(status, 0);
    assert!(h.marker().exists());
}

/// The Architect stamp the spawned `claude` would carry.
fn architect_stamp() -> Vec<(String, String)> {
    use trusty_mpm::core::session_profile::{SessionProfile, launch_env};
    // #12308: the stub lives 1 s so the shim reads its start time.
    vec![
        launch_env(SessionProfile::Architect),
        ("STUB_HOLD".to_owned(), "1".to_owned()),
    ]
}

/// #11270 (Fail-Open Check): an Architect-stamped spec that no binding launch
/// path granted is refused before exec, naming `tm fleet relaunch`, whether
/// the stamp is the spec's own or the pane's; a PM spec still launches.
#[test]
fn an_architect_spec_without_a_grant_is_refused_before_exec_11270() {
    let h = Home::new("ordinary");
    let err = h
        .launch(&h.spec_with("", &h.project(), architect_stamp()))
        .expect_err("an ungranted Architect spec is refused");
    assert!(format!("{err:#}").contains("tm fleet relaunch"), "{err:#}");
    assert!(!h.marker().exists(), "the Architect claude started");

    let stamp = architect_stamp().remove(0).1;
    let inherited = Some(std::ffi::OsStr::new(stamp.as_str()));
    let err = launch_from_spec_with(
        &h.spec("", &h.project()),
        Some(&h.root()),
        inherited,
        || Ok(SESSION.to_owned()),
        no_note,
    )
    .expect_err("an inherited Architect stamp is refused too");
    assert!(format!("{err:#}").contains("tm fleet relaunch"), "{err:#}");
    assert!(!h.marker().exists(), "the Architect claude started");

    let pm = vec![trusty_mpm::core::session_profile::launch_env(
        trusty_mpm::core::session_profile::SessionProfile::Pm,
    )];
    let (status, _) = h
        .launch(&h.spec_with("", &h.project(), pm))
        .expect("a PM spec");
    assert_eq!(status, 0);
    assert!(h.marker().exists(), "the PM claude did not run");
}

/// #11270: the grant a binding path issued for the exact spec lets it run
/// once; a replay of the same spec is refused.
#[test]
fn a_granted_architect_spec_launches_once_11270() {
    let h = Home::new("ordinary");
    let path = h.spec_with("", &h.project(), architect_stamp());
    let spec = LaunchSpec::verify(&path).expect("the spec");
    trusty_mpm::runtime::architect_grant::issue(&h.root(), &spec).expect("grant");
    let (status, _) = h.launch(&path).expect("a granted Architect spec runs");
    assert_eq!(status, 0);
    assert!(h.marker().exists(), "the granted claude did not run");

    std::fs::remove_file(h.marker()).expect("reset marker");
    spec.write_in(&h.specs()).expect("replay");
    let replay = std::fs::read_dir(h.specs())
        .expect("specs")
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "json"))
        .expect("the replayed spec");
    assert!(h.launch(&replay).is_err(), "a grant starts one claude");
    assert!(!h.marker().exists());
}

/// A granted Architect spec under `h` running `program` (the stub when
/// `None`), whose stub lives `hold` seconds.
fn granted_architect(h: &Home, program: Option<&Path>, hold: &str) -> PathBuf {
    let mut env = architect_stamp();
    env.retain(|(key, _)| key != "STUB_HOLD");
    env.push(("STUB_HOLD".to_owned(), hold.to_owned()));
    let path = h.spec_with("", &h.project(), env);
    let mut spec = LaunchSpec::verify(&path).expect("the spec");
    let path = match program {
        None => path,
        Some(program) => {
            std::fs::remove_file(&path).expect("drop the stub spec");
            spec.program = program.display().to_string();
            spec.write_in(&h.specs()).expect("respec")
        }
    };
    trusty_mpm::runtime::architect_grant::issue(&h.root(), &spec).expect("grant");
    path
}

/// `.architect` records and `.architect-session` sidecars under `h`.
fn records_and_sidecars(h: &Home) -> (usize, usize) {
    let files = h.record_files();
    let count = |ext: &str| files.iter().filter(|f| f.ends_with(ext)).count();
    (count(".architect"), count(".architect-session"))
}

/// #12308 (a): the shim itself records the Architect it spawns, so the
/// record exists even when no caller ever binds it.
#[test]
fn an_architect_launch_records_the_spawned_pid_12308() {
    let h = Home::new("ordinary");
    let (status, _) = h.launch(&granted_architect(&h, None, "1")).expect("launch");
    assert_eq!(status, 0);
    let pid = h.spawned_pid().expect("the stub wrote its pid");
    assert_eq!(
        trusty_mpm::core::architect_session::architect_session_name(&h.root(), pid),
        Ok(SESSION.to_owned()),
        "files: {:?}",
        h.record_files()
    );
}

/// #12308 (b): a session that cannot be read, or is not a valid name, refuses
/// the Architect before the spawn; nothing runs and nothing is recorded.
#[test]
fn a_failed_session_read_refuses_the_architect_and_spawns_nothing_12308() {
    for answer in [Err("no pane".to_owned()), Ok("bad:name".to_owned())] {
        let h = Home::new("ordinary");
        let path = granted_architect(&h, None, "0");
        let err = launch_from_spec_with(&path, Some(&h.root()), None, || answer.clone(), no_note)
            .expect_err("an unreadable session refuses");
        assert!(
            format!("{err:#}").contains("tmux session cannot be read"),
            "{err:#}"
        );
        assert!(!h.marker().exists(), "the Architect claude started");
        assert_eq!(records_and_sidecars(&h), (0, 0), "{:?}", h.record_files());
    }
}

/// #12308 (c): the typing caller's later bind of the same pid
/// (`bind_profile`, as `bind_live_at` runs it) succeeds and leaves one record.
#[test]
fn the_callers_later_bind_keeps_one_record_12308() {
    let h = Home::new("ordinary");
    let path = granted_architect(&h, None, "4");
    let root = h.root();
    let shim = std::thread::spawn(move || {
        launch_from_spec_with(&path, Some(&root), None, || Ok(SESSION.to_owned()), no_note)
            .map_err(|e| format!("{e:#}"))
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let pid = loop {
        if let Some(pid) = h.spawned_pid()
            && records_and_sidecars(&h) == (1, 1)
        {
            break pid;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the shim wrote no record"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };

    let binding = trusty_mpm::runtime::architect_bind::bind_profile(
        Some(&h.root()),
        true,
        &h.project(),
        SESSION,
        || Some(pid),
    );
    assert!(
        matches!(
            binding,
            trusty_mpm::runtime::architect_bind::Binding::Bound(_)
        ),
        "{binding:?}"
    );
    assert_eq!(records_and_sidecars(&h), (1, 1), "{:?}", h.record_files());
    let (status, _) = shim.join().expect("shim thread").expect("launch");
    assert_eq!(status, 0);
}

/// #12308 (d): a non-Architect launch never reads the session and writes no
/// record.
#[test]
fn a_non_architect_launch_writes_no_record_12308() {
    let pm = vec![trusty_mpm::core::session_profile::launch_env(
        trusty_mpm::core::session_profile::SessionProfile::Pm,
    )];
    for env in [Vec::new(), pm] {
        let h = Home::new("ordinary");
        let path = h.spec_with("", &h.project(), env);
        let (status, _) = launch_from_spec_with(
            &path,
            Some(&h.root()),
            None,
            || panic!("a non-Architect launch read the session"),
            no_note,
        )
        .expect("launch");
        assert_eq!(status, 0);
        assert!(h.marker().exists(), "the claude did not run");
        assert!(h.record_files().is_empty(), "{:?}", h.record_files());
    }
}

/// #12308 failure path: a spawn that fails after the session read writes no
/// record and errors.
#[test]
fn a_spawn_failure_after_the_session_read_writes_no_record_12308() {
    let h = Home::new("ordinary");
    let missing = h.dir.path().join("no-such-claude");
    let err = h
        .launch(&granted_architect(&h, Some(&missing), "0"))
        .expect_err("an unspawnable program errors");
    assert!(format!("{err:#}").contains("failed to spawn"), "{err:#}");
    assert_eq!(records_and_sidecars(&h), (0, 0), "{:?}", h.record_files());
}

/// #12308 Fail-Open Check (fail closed): a record write that fails makes the
/// shim SIGTERM the child it spawned and fail, naming the record path; the
/// child is gone long before its 30 s hold ends.
#[test]
fn a_failed_record_write_stops_the_child_and_fails_12308() {
    let h = Home::new("ordinary");
    let path = granted_architect(&h, None, "30");
    // The record directory refuses new files; the grant in its own
    // subdirectory still redeems.
    use std::os::unix::fs::PermissionsExt as _;
    let records = h.root().join("architect-launch");
    let mode = |m| std::fs::set_permissions(&records, std::fs::Permissions::from_mode(m));
    mode(0o500).expect("make the record dir read-only");

    let root = h.root();
    let (tx, rx) = std::sync::mpsc::channel();
    let (note_tx, note_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // #12308: the note's argv is captured, never run against tmux.
        let note = move |argv: &[String]| {
            let _ = note_tx.send(argv.to_vec());
            Ok(())
        };
        let r = launch_from_spec_with(&path, Some(&root), None, || Ok(SESSION.to_owned()), note);
        let _ = tx.send(r.map_err(|e| format!("{e:#}")));
    });
    let result = rx.recv_timeout(std::time::Duration::from_secs(10));
    mode(0o700).expect("restore the record dir");
    let Ok(result) = result else {
        if let Some(pid) = h.spawned_pid() {
            // SAFETY: cleanup of the stub this test started.
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        }
        panic!("the shim left the unrecorded Architect running past 10 s");
    };

    let text = result.expect_err("an unrecorded Architect is an error");
    assert!(
        text.contains("cannot write the Architect launch record"),
        "{text}"
    );
    assert!(text.contains(&records.display().to_string()), "{text}");
    assert!(text.contains("tm fleet relaunch"), "{text}");
    let pid: libc::pid_t = text
        .split("(pid ")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .and_then(|p| p.parse().ok())
        .unwrap_or_else(|| panic!("no stopped pid in: {text}"));
    // SAFETY: signal 0 only probes whether the pid exists.
    let alive = unsafe { libc::kill(pid, 0) } == 0;
    assert!(!alive, "the spawned child {pid} is still running");
    assert_eq!(records_and_sidecars(&h), (0, 0), "{:?}", h.record_files());
    // #12308: the failure is noted on the pane's session, for the caller.
    let argv = note_rx.try_recv().expect("the shim noted no failure");
    let key = crate::commands::fleet::shim_record::KEY;
    assert_eq!(argv[..4], ["set-environment", "-t", "=tm-architect", key]);
    assert!(
        argv[4].starts_with(&format!("{pid} cannot write the Architect launch record")),
        "{argv:?}"
    );
}
