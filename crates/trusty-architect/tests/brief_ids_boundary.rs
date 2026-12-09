//! #12294 C2 slice 1: brief allocation across the old 65,536-number hex space.
//!
//! Kept apart from `brief_ids_parity.rs` so it builds against the hex-era
//! API too: on that port it fails, which is the fail-first proof.

use trusty_architect::writers::brief_ids::{Paths, allocate};

/// A repo whose registry holds the given ids.
fn world(ids: &[&str]) -> (tempfile::TempDir, Paths) {
    let dir = tempfile::tempdir().expect("tempdir");
    let briefs = dir.path().join("local/briefs");
    std::fs::create_dir_all(&briefs).expect("mkdir");
    let rows: String = ids
        .iter()
        .map(|i| format!("{{\"id\": \"{i}\", \"path\": \"{i}.md\"}}\n"))
        .collect();
    std::fs::write(briefs.join("registry.jsonl"), rows).expect("write");
    let paths = Paths {
        repo: dir.path().to_path_buf(),
    };
    (dir, paths)
}

/// Why: the hex-era allocator stopped at `MBffff`; the 2b2096bf06 rule continues in base 34.
/// What: number 65535 (`MBffff`, or legacy `Bffff`) and 65534 both allocate `MB000g` (number
/// 65552, the first non-hex base-34 string past 65535); after `MB000g`, `MB000h`.
/// Test: this test.
#[test]
fn allocation_crosses_the_65535_65536_boundary() {
    for (ids, want) in [
        (&["MBfffe"][..], "MB000g"),
        (&["MBffff"][..], "MB000g"),
        (&["Bffff", "MB0001"][..], "MB000g"),
        (&["MBffff", "MB000g"][..], "MB000h"),
    ] {
        let (_dir, paths) = world(ids);
        assert_eq!(allocate(&paths).as_deref(), Ok(want), "{ids:?}");
    }
}
