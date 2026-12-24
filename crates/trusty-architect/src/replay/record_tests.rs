//! Unit tests for the recorder's read probe (`probe_reads`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use super::{Python, Sandbox, Snapshot, probe_reads};

/// #12471: a lookup of a missing file under a symlinked path (macOS `/tmp`
/// is `/private/tmp`) cannot be canonicalized whole; it is still inside the
/// script dir or the sandbox, never an outside read.
#[test]
fn probe_counts_a_missing_lookup_under_a_symlinked_dir_as_inside() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real");
    std::fs::create_dir_all(real.join("scripts")).unwrap();
    std::fs::create_dir_all(real.join("sb")).unwrap();
    std::fs::write(real.join("scripts/driver.py"), "").unwrap();
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let dir = Sandbox::new("probe-test").unwrap();
    let log = dir.root().join("probe.log");
    let missing = [
        link.join("scripts/__pycache__/driver.cpython-312.pyc"),
        link.join("sb/__pycache__/gone.cpython-312.pyc"),
    ];
    let mut text = "probe\tstart\n".to_owned();
    for p in &missing {
        text.push_str(&format!("r\t{}\n", p.display()));
    }
    std::fs::write(&log, text).unwrap();
    let py = Python {
        interpreter: PathBuf::from("python3"),
        prefix: Vec::new(),
        dir,
        log,
    };
    let reads = probe_reads(
        &py,
        &link.join("scripts/driver.py"),
        &link.join("sb"),
        &Snapshot::new(),
        &BTreeMap::new(),
    );
    assert_eq!(reads.unwrap(), Vec::<String>::new());
}

/// #12471: a missing file outside the sandbox and the script dir is still
/// an outside read after the symlinked prefix is resolved.
#[test]
fn probe_still_refuses_a_missing_lookup_outside_the_sandbox() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real");
    std::fs::create_dir_all(real.join("scripts")).unwrap();
    std::fs::create_dir_all(real.join("sb")).unwrap();
    std::fs::create_dir_all(real.join("live")).unwrap();
    std::fs::write(real.join("scripts/driver.py"), "").unwrap();
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let dir = Sandbox::new("probe-test").unwrap();
    let log = dir.root().join("probe.log");
    let text = format!(
        "probe\tstart\nr\t{}\n",
        link.join("live/state.json").display()
    );
    std::fs::write(&log, text).unwrap();
    let py = Python {
        interpreter: PathBuf::from("python3"),
        prefix: Vec::new(),
        dir,
        log,
    };
    let err = probe_reads(
        &py,
        &link.join("scripts/driver.py"),
        &link.join("sb"),
        &Snapshot::new(),
        &BTreeMap::new(),
    )
    .unwrap_err();
    assert!(
        matches!(err, super::ReplayError::External { count: 1, .. }),
        "{err}"
    );
}

/// #13841: a `sitecustomize` crash hook (Ubuntu's apport) never sees a probed
/// script's uncaught exception; stderr and the exit code stay the same.
#[test]
fn probe_keeps_an_uncaught_exception_from_a_host_excepthook() {
    let tmp = tempfile::tempdir().unwrap();
    let script = tmp.path().join("boom.py");
    std::fs::write(&script, "raise ValueError('boom')\n").unwrap();
    // Like apport: write a report, then print through the default hook.
    let hook = "import sys\n\
        def report(*exc):\n\
        \x20   open('crash.txt', 'w').close()\n\
        \x20   sys.__excepthook__(*exc)\n\
        sys.excepthook = report\n\
        print('host hook installed')\n";
    let path = std::env::var("PATH").unwrap_or_default();
    let parent = BTreeMap::from([("PATH".to_owned(), path)]);
    let run = |hooked: bool| {
        let py = Python::for_program(&script, &parent).unwrap().unwrap();
        let sb = Sandbox::new("probe-test").unwrap();
        let log = py.log.to_string_lossy().into_owned();
        let mut env = BTreeMap::from([("TRUSTY_REPLAY_PROBE".to_owned(), log)]);
        if hooked {
            sb.put("site/sitecustomize.py", hook).unwrap();
            env.insert("PYTHONPATH".into(), "{ROOT}/site".into());
        }
        let limit = Duration::from_secs(30);
        let fin = sb
            .run(&py.interpreter, &py.prefix, &[], &env, "", limit, None)
            .unwrap();
        let stderr = String::from_utf8(fin.stderr).unwrap();
        let stderr = stderr.replace(&*py.dir.root().to_string_lossy(), "{PROBE}");
        let reported = sb.snapshot().unwrap().contains_key("crash.txt");
        (fin.stdout, stderr, fin.status.code(), reported)
    };
    let (_, plain, plain_exit, _) = run(false);
    let (stdout, stderr, exit, reported) = run(true);
    assert_eq!(stdout, b"host hook installed\n");
    assert!(!reported, "the host hook saw the exception");
    assert_eq!((&stderr, exit), (&plain, plain_exit));
    assert_eq!(exit, Some(1));
    // A line added to the probe above `runpy` would change every traceback.
    let frame = "  File \"{PROBE}/probe.py\", line 30, in <module>\n    \
        runpy.run_path(_script, run_name=\"__main__\")\n";
    assert!(stderr.contains(frame), "{stderr}");
    assert!(stderr.ends_with("ValueError: boom\n"), "{stderr}");
}
