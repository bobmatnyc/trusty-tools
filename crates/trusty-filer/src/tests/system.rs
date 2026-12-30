//! Behaviour of the real system. The macOS tests need attributes, flags or
//! volume types that Linux does not have.

use std::os::fd::AsFd;

use super::*;
use crate::host::VolumeKind;

/// [`Os::rename`] between two paths, with their folders opened plainly.
fn os_rename(from: &Path, to: &Path) -> io::Result<()> {
    let open = |p: &Path| File::open(p.parent().unwrap());
    let name = |p: &Path| p.file_name().unwrap().to_str().unwrap().to_owned();
    let (from_dir, to_dir) = (open(from)?, open(to)?);
    let (from_name, to_name) = (name(from), name(to));
    Os.rename(
        Entry {
            dir: from_dir.as_fd(),
            name: &from_name,
            path: from,
        },
        Entry {
            dir: to_dir.as_fd(),
            name: &to_name,
            path: to,
        },
    )
}

#[test]
fn the_real_rename_is_exclusive() {
    let tree = Tree::new(&[("a", "1"), ("b", "2")]);
    let error = os_rename(&tree.at("a"), &tree.at("b")).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(tree.state()["b"], "2");
}

#[test]
fn the_real_volume_check_accepts_a_temp_folder_and_reports_an_error() {
    let tree = Tree::new(&[]);
    assert_eq!(Os.volume(&tree.root).unwrap().kind, VolumeKind::Usable);
    assert!(Os.volume(&tree.at("missing")).is_err());
}

/// `/proc` stands for a volume type that is not on the list.
#[cfg(target_os = "linux")]
#[test]
fn an_unknown_volume_type_is_refused_on_linux() {
    let kind = Os.volume(Path::new("/proc")).unwrap().kind;
    assert!(matches!(kind, VolumeKind::Refused(_)), "{kind:?}");
}

#[cfg(target_os = "macos")]
mod only {
    use super::*;

    fn mark(path: &Path, name: &str, value: &[u8]) {
        rustix::fs::setxattr(path, name, value, rustix::fs::XattrFlags::empty()).unwrap();
    }

    /// `/dev` is `devfs`, a type that is not on the list.
    #[test]
    fn an_unknown_volume_type_is_refused_on_macos() {
        let kind = Os.volume(Path::new("/dev")).unwrap().kind;
        assert!(matches!(kind, VolumeKind::Refused(_)), "{kind:?}");
    }

    #[test]
    fn a_folder_with_the_bundle_bit_is_a_package() {
        let tree = Tree::new(&[("odd/x.txt", "")]);
        let mut info = [0u8; 32];
        info[8] = 0x20;
        mark(&tree.at("odd"), "com.apple.FinderInfo", &info);
        let plan = tree.plan(&[by_glob("**", "All")]);
        assert_eq!(tree.reason(&plan, "odd"), Some(&SkipReason::Package));
    }

    #[test]
    fn a_marked_folder_is_cloud_synced() {
        let tree = Tree::new(&[("Pictures/sub/x", "")]);
        mark(&tree.at("Pictures"), "com.apple.icloud.desktop", b"1");
        let found = Os.cloud_root(&tree.at("Pictures/sub")).unwrap();
        assert_eq!(found, Some(tree.at("Pictures")));
    }

    #[test]
    fn an_entry_with_the_hidden_flag_is_skipped() {
        let tree = Tree::new(&[("a.pdf", "")]);
        let status = std::process::Command::new("/usr/bin/chflags")
            .arg("hidden")
            .arg(tree.at("a.pdf"))
            .status()
            .unwrap();
        assert!(status.success());
        let plan = tree.plan(&[by_extension("pdf", "Docs")]);
        assert_eq!(tree.reason(&plan, "a.pdf"), Some(&SkipReason::Hidden));
    }

    /// The kernel refuses equal names too, so a race cannot overwrite.
    #[test]
    fn the_real_rename_refuses_case_and_unicode_equal_names() {
        for (have, want) in [("B.TXT", "b.txt"), ("cafe\u{301}", "caf\u{e9}")] {
            let tree = Tree::new(&[("in/a", "1"), (have, "2")]);
            let error = os_rename(&tree.at("in/a"), &tree.at(want)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(tree.state()["in/a"], "1");
        }
    }
}
