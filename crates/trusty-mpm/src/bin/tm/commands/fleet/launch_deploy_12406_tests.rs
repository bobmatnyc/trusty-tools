//! Tests for #12406: the launch deploy's stale, current and missing script
//! cases, and `tm architect up --replace-edited` over an edited script.

use super::{
    DASH, EDITED, FakeHost, LIVE, Mode, OLD_POLL, OLD_SKILL, POLL, ROOT, Step, VERSION, deploy,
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

/// Bytes no release shipped: a second owner edit.
const EDITED_2: &[u8] = b"print('the owner edited this again')\n";
/// Bytes no release shipped: a third owner edit.
const EDITED_3: &[u8] = b"print('the owner edited this a third time')\n";

/// The edit slot `n` kept for `dest` under the test release.
fn edit_slot(dir: &std::path::Path, dest: &str, n: usize) -> std::path::PathBuf {
    dir.join(ROOT)
        .join(VERSION)
        .join("edits")
        .join(format!("{dest}.{n}"))
}

/// An edit made after this release already kept the file's earlier shipped
/// bytes: both copies are kept, each where the report says, and restore
/// still returns the earlier shipped release.
#[test]
fn an_edit_after_a_deploy_keeps_both_copies_12406() {
    let tmp = seeded_dir();
    let dir = tmp.path();
    std::fs::write(dir.join(POLL), OLD_POLL).unwrap();
    deploy(dir, &FakeHost::default(), LIVE, VERSION).expect("first deploy");
    std::fs::write(dir.join(POLL), EDITED).unwrap();
    let steps = deploy(dir, &FakeHost::default(), REPLACE, VERSION).expect("replace");
    assert_eq!(
        kept(dir, POLL),
        OLD_POLL,
        "the earlier shipped copy is kept"
    );
    assert_eq!(std::fs::read(edit_slot(dir, POLL, 1)).unwrap(), EDITED);
    let at = format!("kept the edited {POLL} at {ROOT}/{VERSION}/edits/{POLL}.1");
    assert!(says(&steps, &at), "{:?}", lines(&steps));
    let r = launch_backup::restore(dir, None).expect("restore");
    assert_eq!(r.exit(), 0, "{:?}", r.steps);
    assert_eq!(std::fs::read(dir.join(POLL)).unwrap(), OLD_POLL);
    let named = format!("edits/{POLL}.1");
    assert!(says(&r.steps, &named), "{:?}", lines(&r.steps));
}

/// Two edits replaced in one release: the first edit stays the kept copy,
/// the second gets its own slot, and neither is overwritten.
#[test]
fn two_edits_replaced_in_one_release_are_both_kept_12406() {
    let tmp = seeded_dir();
    let dir = tmp.path();
    std::fs::write(dir.join(POLL), EDITED).unwrap();
    deploy(dir, &FakeHost::default(), REPLACE, VERSION).expect("first replace");
    std::fs::write(dir.join(POLL), EDITED_2).unwrap();
    deploy(dir, &FakeHost::default(), REPLACE, VERSION).expect("second replace");
    std::fs::write(dir.join(POLL), EDITED_3).unwrap();
    deploy(dir, &FakeHost::default(), REPLACE, VERSION).expect("third replace");
    assert_eq!(kept(dir, POLL), EDITED, "the first edit is the kept copy");
    assert_eq!(std::fs::read(edit_slot(dir, POLL, 1)).unwrap(), EDITED_2);
    assert_eq!(std::fs::read(edit_slot(dir, POLL, 2)).unwrap(), EDITED_3);
    let r = launch_backup::restore(dir, None).expect("restore");
    assert_eq!(r.exit(), 0, "{:?}", r.steps);
    assert_eq!(std::fs::read(dir.join(POLL)).unwrap(), EDITED);
}

/// A file that changes between the plan and the write is left as is and
/// reported: an edited script edited again, and an absent script that an
/// edit fills; neither is replaced, and the backup holds the planned bytes.
#[test]
fn a_file_changed_between_plan_and_write_is_left_as_is_12406() {
    let tmp = seeded_dir();
    let dir = tmp.path().to_path_buf();
    std::fs::write(dir.join(POLL), EDITED).unwrap();
    std::fs::remove_file(dir.join(DASH)).unwrap();
    let at = dir.clone();
    super::super::seam::set(move || {
        std::fs::write(at.join(POLL), EDITED_2).unwrap();
        std::fs::write(at.join(DASH), EDITED).unwrap();
    });
    let steps = deploy(&dir, &FakeHost::default(), REPLACE, VERSION).expect("deploy");
    assert_eq!(std::fs::read(dir.join(POLL)).unwrap(), EDITED_2);
    assert_eq!(std::fs::read(dir.join(DASH)).unwrap(), EDITED);
    assert_eq!(
        kept(&dir, POLL),
        EDITED,
        "the backup holds the planned bytes"
    );
    for dest in [POLL, DASH] {
        let want = format!("{dest}: changed since the plan; left as is");
        assert!(says(&steps, &want), "{dest}: {:?}", lines(&steps));
    }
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
