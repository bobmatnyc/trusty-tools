//! Folders that are only in the cloud are never entered. Each evicted folder
//! is closed (mode 000), so a look inside gives another reason.

use std::os::unix::fs::{PermissionsExt, symlink};

use super::*;
use crate::apply::apply_on;
use crate::undo::undo_on;
use crate::{Receipt, StepState};

/// A folder made cloud-only and closed until this value is dropped.
struct Evicted {
    path: PathBuf,
}

impl Evicted {
    fn new(path: PathBuf) -> (Self, Fake) {
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o000)).unwrap();
        let host = Fake {
            dataless: vec![path.clone()],
            ..Fake::default()
        };
        (Self { path }, host)
    }
}

impl Drop for Evicted {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.path, PermissionsExt::from_mode(0o755));
    }
}

const CLOUD: &str = "only in the cloud";

#[test]
fn an_evicted_folder_is_refused_before_it_is_entered() {
    let tree = Tree::new(&[("far/in/a.pdf", "1"), ("Docs/x", "")]);
    let job = tree.job_between(&["far/in"], "", &[by_extension("pdf", "Docs")]);
    let plan = plan_on(&Fake::default(), &tree.scope(), &job).unwrap();
    let (_closed, host) = Evicted::new(tree.at("far"));
    assert_refused(plan_on(&host, &tree.scope(), &job), CLOUD);
    let result = apply_on(&host, &tree.scope(), &plan, &tree.receipt());
    assert_refused(result, CLOUD);
}

#[test]
fn a_link_into_an_evicted_folder_is_not_followed() {
    let tree = Tree::new(&[("far/in/a.pdf", "1")]);
    symlink(tree.at("far/in"), tree.at("link")).unwrap();
    let job = tree.job_between(&["link"], "", &[by_extension("pdf", "Docs")]);
    let (_closed, host) = Evicted::new(tree.at("far"));
    assert_refused(plan_on(&host, &tree.scope(), &job), CLOUD);
}

#[test]
fn a_folder_with_evicted_contents_is_not_entered() {
    let tree = Tree::new(&[("odd/Contents/x", ""), ("odd/a.pdf", "1")]);
    let (_closed, host) = Evicted::new(tree.at("odd/Contents"));
    let job = tree.job(&[by_extension("pdf", "Docs")]);
    let plan = plan_on(&host, &tree.scope(), &job).unwrap();
    assert!(plan.is_empty());
    assert_eq!(tree.reason(&plan, "odd"), Some(&SkipReason::Package));
}

#[test]
fn load_and_undo_do_not_enter_an_evicted_folder() {
    let tree = Tree::new(&[("in/a.pdf", "1")]);
    let plan = tree.plan(&[by_extension("pdf", "Docs/New")]);
    let done = apply_on(&Fake::default(), &tree.scope(), &plan, &tree.receipt()).unwrap();
    assert!(done.is_complete());
    // Without its `done` line the move must be settled by the files.
    let text = std::fs::read_to_string(tree.receipt()).unwrap();
    let cut = text.find("{\"line\":\"done\",\"step\":2}").unwrap();
    std::fs::write(tree.receipt(), &text[..cut]).unwrap();

    let (closed, host) = Evicted::new(tree.at("Docs"));
    let loaded = Receipt::load_on(&host, &tree.scope(), &tree.receipt()).unwrap();
    assert_eq!(loaded.steps[2].state, StepState::Unclear);
    let report = undo_on(&host, &tree.scope(), &done).unwrap();
    assert_eq!((report.restored.len(), report.refused.len()), (0, 1));
    assert_eq!(report.kept_folders.len(), 2);
    for kept in &report.kept_folders {
        assert!(kept.reason.contains(CLOUD), "{kept:?}");
    }
    drop(closed);

    // The old folder is the evicted one.
    let (closed, host) = Evicted::new(tree.at("in"));
    let report = undo_on(&host, &tree.scope(), &done).unwrap();
    assert_eq!(report.refused.len(), 1);
    assert!(report.refused[0].reason.contains(CLOUD), "{report:?}");
    drop(closed);
    assert_eq!(tree.state()["Docs/New/a.pdf"], "1");
}

#[test]
fn legacy_sync_folders_are_recognized() {
    let home = Tree::new(&[
        ("Dropbox/sub/x", ""),
        ("Dropbox (Work)/x", ""),
        ("Google Drive/x", ""),
        ("My Drive/x", ""),
        ("OneDrive - Work/x", ""),
        ("moved/.dropbox.cache/x", ""),
        ("moved/sub/x", ""),
        ("mirror/.tmp.driveupload/x", ""),
        ("Library/CloudStorage/GoogleDrive-me/My Drive/x", ""),
        ("Dropbox notes/x", ""),
        ("Documents/x", ""),
    ]);
    let provider = "Library/CloudStorage/GoogleDrive-me";
    for (dir, root) in [
        ("Dropbox/sub", Some("Dropbox")),
        ("Dropbox (Work)", Some("Dropbox (Work)")),
        ("Google Drive", Some("Google Drive")),
        ("My Drive", Some("My Drive")),
        ("OneDrive - Work", Some("OneDrive - Work")),
        ("moved/sub", Some("moved")),
        ("mirror", Some("mirror")),
        (
            "Library/CloudStorage/GoogleDrive-me/My Drive",
            Some(provider),
        ),
        ("Dropbox notes", None),
        ("Documents", None),
    ] {
        let found = Os.cloud_root(&home.at(dir)).unwrap();
        assert_eq!(found, root.map(|r| home.at(r)), "{dir}");
    }
}

#[test]
fn files_do_not_leave_a_legacy_sync_folder() {
    let home = Tree::new(&[("Dropbox/in/a.pdf", "1"), ("b.pdf", "2")]);
    let rules = [by_extension("pdf", "Docs")];
    let out = home.job_between(&["Dropbox/in"], "", &rules);
    assert_refused(crate::plan(&home.scope(), &out), "cloud-synced");

    let around = crate::plan(&home.scope(), &home.job(&rules)).unwrap();
    assert_eq!(moves(&home, &around), [pair("b.pdf", "Docs/b.pdf")]);
    let reason = home.reason(&around, "Dropbox");
    assert_eq!(reason, Some(&SkipReason::CloudEdge));

    let inside = home.job_between(&["Dropbox/in"], "Dropbox", &rules);
    let inside = crate::plan(&home.scope(), &inside).unwrap();
    assert_eq!((inside.ops.len(), inside.warnings.len()), (2, 1));
}
