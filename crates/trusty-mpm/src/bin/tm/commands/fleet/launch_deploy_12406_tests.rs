//! Tests for #12406: the launch deploy's stale, current and missing script
//! cases, and `tm architect up --replace-edited` over an edited script.

use super::{
    EDITED, FakeHost, LIVE, Mode, OLD_POLL, OLD_SKILL, POLL, ROOT, Step, VERSION, deploy,
    last_dest, launch_backup, seeded_dir, shipped, snapshot,
};

/// A deploy outside Claude Code that also replaces an edited script.
const REPLACE: Mode = Mode {
    dry_run: false,
    restart: true,
    replace_edited: true,
};

/// Each step's rendered line.
fn lines(steps: &[Step]) -> Vec<String> {
    steps.iter().map(Step::render_line).collect()
}

/// Whether some line of `steps` contains `want`.
fn says(steps: &[Step], want: &str) -> bool {
    lines(steps).iter().any(|l| l.contains(want))
}

/// The bytes kept for `dest` under `version`'s release.
fn kept(dir: &std::path::Path, dest: &str) -> Vec<u8> {
    std::fs::read(dir.join(ROOT).join(VERSION).join("files").join(dest)).expect("the kept copy")
}

/// A stale script (an earlier shipped sha) is replaced, its bytes are kept
/// first, and both are reported.
#[test]
fn a_stale_script_is_replaced_backed_up_and_reported_12406() {
    let tmp = seeded_dir();
    let dir = tmp.path();
    std::fs::write(dir.join(POLL), OLD_POLL).unwrap();
    let steps = deploy(dir, &FakeHost::default(), LIVE, VERSION).expect("deploy");
    assert_eq!(std::fs::read(dir.join(POLL)).unwrap(), shipped(POLL));
    assert_eq!(kept(dir, POLL), OLD_POLL);
    assert!(
        says(&steps, "updated scripts/fleet-poll.py"),
        "{:?}",
        lines(&steps)
    );
    assert!(
        says(&steps, "kept the 1 replaced file(s)"),
        "{:?}",
        lines(&steps)
    );
}

/// An up-to-date Architect: a second deploy, with or without the flag,
/// writes nothing and restarts nothing.
#[test]
fn a_current_architect_changes_nothing_12406() {
    let tmp = seeded_dir();
    let dir = tmp.path();
    deploy(dir, &FakeHost::default(), LIVE, VERSION).expect("first deploy");
    let before = snapshot(dir);
    for mode in [LIVE, REPLACE] {
        let host = FakeHost {
            running: true,
            loaded: true,
            ..FakeHost::default()
        };
        let steps = deploy(dir, &host, mode, VERSION).expect("deploy");
        assert_eq!(snapshot(dir), before, "{mode:?}");
        assert!(
            steps.iter().all(|s| !matches!(s, Step::Changed(_))),
            "{:?}",
            lines(&steps)
        );
        assert!(says(&steps, "file(s) unchanged"), "{:?}", lines(&steps));
        assert_eq!((host.restarts.get(), host.kickstarts.get()), (0, 0));
    }
}

/// A missing seeded script is written with the shipped bytes at mode 0755.
#[cfg(unix)]
#[test]
fn a_missing_script_is_written_at_0755_12406() {
    let tmp = seeded_dir();
    let dir = tmp.path();
    std::fs::remove_file(dir.join(POLL)).unwrap();
    let steps = deploy(dir, &FakeHost::default(), LIVE, VERSION).expect("deploy");
    assert_eq!(std::fs::read(dir.join(POLL)).unwrap(), shipped(POLL));
    assert_eq!(super::mode(&dir.join(POLL)), 0o755);
    assert!(
        says(&steps, "wrote scripts/fleet-poll.py"),
        "{:?}",
        lines(&steps)
    );
}

/// Without the flag an edited script keeps its bytes, nothing is kept for
/// it, and the report names it and the flag.
#[test]
fn an_edited_script_is_kept_without_the_flag_12406() {
    let tmp = seeded_dir();
    let dir = tmp.path();
    std::fs::write(dir.join(POLL), EDITED).unwrap();
    let steps = deploy(dir, &FakeHost::default(), LIVE, VERSION).expect("deploy");
    assert_eq!(std::fs::read(dir.join(POLL)).unwrap(), EDITED);
    assert!(!dir.join(ROOT).join(VERSION).join("files").exists());
    assert!(
        says(
            &steps,
            "edited, left as is: scripts/fleet-poll.py; re-run `tm architect up \
             --replace-edited`"
        ),
        "{:?}",
        lines(&steps)
    );
}

/// With the flag the edited script is kept, then replaced and reported; the
/// poller restarts once; `tm architect restore` returns the edit byte-equal.
#[cfg(unix)]
#[test]
fn an_edited_script_is_replaced_with_the_flag_and_restored_12406() {
    let tmp = seeded_dir();
    let dir = tmp.path();
    std::fs::write(dir.join(POLL), EDITED).unwrap();
    let host = FakeHost {
        running: true,
        ..FakeHost::default()
    };
    let steps = deploy(dir, &host, REPLACE, VERSION).expect("deploy");
    assert_eq!(std::fs::read(dir.join(POLL)).unwrap(), shipped(POLL));
    assert_eq!(super::mode(&dir.join(POLL)), 0o755);
    assert_eq!(kept(dir, POLL), EDITED);
    assert!(
        says(&steps, "replaced the edited scripts/fleet-poll.py"),
        "{:?}",
        lines(&steps)
    );
    assert!(
        says(&steps, &format!("under {ROOT}/{VERSION}/")),
        "{:?}",
        lines(&steps)
    );
    assert_eq!(host.restarts.get(), 1);
    let r = launch_backup::restore(dir, None).expect("restore");
    assert_eq!(r.exit(), 0, "{:?}", r.steps);
    assert_eq!(std::fs::read(dir.join(POLL)).unwrap(), EDITED);
}

/// An edit made after this release already kept the file's earlier bytes
/// replaces that kept copy, so restore returns the edit, not the old release.
#[test]
fn an_edit_after_a_deploy_is_kept_over_the_earlier_copy_12406() {
    let tmp = seeded_dir();
    let dir = tmp.path();
    std::fs::write(dir.join(POLL), OLD_POLL).unwrap();
    deploy(dir, &FakeHost::default(), LIVE, VERSION).expect("first deploy");
    std::fs::write(dir.join(POLL), EDITED).unwrap();
    deploy(dir, &FakeHost::default(), REPLACE, VERSION).expect("replace");
    assert_eq!(kept(dir, POLL), EDITED);
    let r = launch_backup::restore(dir, None).expect("restore");
    assert_eq!(r.exit(), 0, "{:?}", r.steps);
    assert_eq!(std::fs::read(dir.join(POLL)).unwrap(), EDITED);
}

/// The flag reaches `scripts/` only: an edited `local/` file, `CLAUDE.md`
/// and skill keep their bytes and are never kept as a backup.
#[test]
fn replace_edited_leaves_local_and_non_script_files_untouched_12406() {
    let tmp = seeded_dir();
    let dir = tmp.path();
    let others = [
        "local/state.md".to_owned(),
        "CLAUDE.md".to_owned(),
        last_dest(),
    ];
    for dest in &others {
        std::fs::write(dir.join(dest), OLD_SKILL.repeat(2)).unwrap();
    }
    std::fs::write(dir.join(POLL), EDITED).unwrap();
    deploy(dir, &FakeHost::default(), REPLACE, VERSION).expect("deploy");
    assert_eq!(std::fs::read(dir.join(POLL)).unwrap(), shipped(POLL));
    for dest in &others {
        assert_eq!(
            std::fs::read(dir.join(dest)).unwrap(),
            OLD_SKILL.repeat(2),
            "{dest}"
        );
        let backup = dir.join(ROOT).join(VERSION).join("files").join(dest);
        assert!(!backup.exists(), "{dest} was kept as a backup");
    }
}

/// `--dry-run --replace-edited` names the planned replacement and writes nothing.
#[test]
fn dry_run_with_the_flag_writes_nothing_12406() {
    let tmp = seeded_dir();
    let dir = tmp.path();
    std::fs::write(dir.join(POLL), EDITED).unwrap();
    let before = snapshot(dir);
    let host = FakeHost {
        running: true,
        ..FakeHost::default()
    };
    let dry = Mode {
        dry_run: true,
        ..REPLACE
    };
    let steps = deploy(dir, &host, dry, VERSION).expect("plan");
    assert!(
        says(
            &steps,
            &format!(
                "would replace the edited scripts/fleet-poll.py and keep its bytes under {ROOT}"
            )
        ),
        "{:?}",
        lines(&steps)
    );
    assert!(
        says(&steps, "would restart poller session"),
        "{:?}",
        lines(&steps)
    );
    assert_eq!(snapshot(dir), before);
    assert_eq!(host.restarts.get(), 0);
}

/// A backup that cannot be written aborts before the edited script is replaced.
#[test]
fn a_failed_backup_aborts_before_replacing_an_edited_script_12406() {
    let tmp = seeded_dir();
    let dir = tmp.path();
    std::fs::write(dir.join(POLL), EDITED).unwrap();
    std::fs::create_dir_all(dir.join(".trusty-mpm")).unwrap();
    std::fs::write(dir.join(ROOT), b"a file where the backup root goes").unwrap();
    let before = snapshot(dir);
    let host = FakeHost {
        running: true,
        ..FakeHost::default()
    };
    let err = deploy(dir, &host, REPLACE, VERSION).expect_err("the backup fails");
    assert!(format!("{err:#}").contains("backup"), "{err:#}");
    assert_eq!(snapshot(dir), before);
    assert_eq!(std::fs::read(dir.join(POLL)).unwrap(), EDITED);
    assert_eq!(host.restarts.get(), 0);
}
