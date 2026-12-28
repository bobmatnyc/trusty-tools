//! Tests of the counting read-only walk, with folders swapped for links at
//! the test seam (#14392).

use std::os::unix::fs::symlink;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::*;
use crate::bundle::ops::fail::{self, Seam};

const NOTE: &[u8] = b"---\ntype: Note\ntitle: Own\n---\n";
/// The item size limit, `import::source::MAX_ITEM_BYTES`.
const LIMIT: u64 = 8 * 1024 * 1024;
const FOREIGN: &[u8] = b"---\ntype: Note\ntitle: Foreign\n---\n";

fn write(root: &Path, rel: &str, bytes: &[u8]) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// Why (#14392): a skipped file must be counted, a link never followed.
/// What: two good concepts beside one of each skip, at the root and below.
/// Test: self-contained.
#[test]
fn tree_reads_concepts_and_counts_every_skip() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, outside) = (tmp.path().join("kb"), tmp.path().join("outside"));
    write(&root, "people/ann.md", b"---\ntype: Person\n---\nHi\n");
    write(&root, "notes/deep/plain.md", b"no frontmatter\n");
    write(&root, "notes/index.md", b"# generated\n");
    write(&root, "_sources/x.md", NOTE);
    write(&root, "notes/empty.md", b"");
    write(&root, "notes/half.md", b"---\ntype: Note\ntitle: Ha");
    write(&root, "notes/yaml.md", b"---\n: : x : :\n---\n");
    write(&root, "notes/binary.md", b"\xff\xfe\x00");
    write(&root, "notes/a:b.md", NOTE);
    write(&root, "_draft.md", NOTE);
    write(&root, ".hidden.md", NOTE);
    write(&root, "SHOUT.MD", NOTE);
    let deleted = b"---\nsource_status: deleted\n---\nold\n";
    write(&root, "notes/gone.md", deleted);
    write(&outside, "secret.md", FOREIGN);
    symlink(outside.join("secret.md"), root.join("notes/link.md")).unwrap();
    symlink(&outside, root.join("folder")).unwrap();

    let tree = read_tree(tmp.path(), "kb").unwrap();
    let ids: Vec<_> = tree.entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["notes/deep/plain", "people/ann"]);
    let want = [
        (SkipReason::Damaged, 4),
        (SkipReason::Deleted, 1),
        (SkipReason::InvalidName, 4),
        (SkipReason::Link, 2),
    ];
    assert_eq!(tree.skipped, BTreeMap::from(want));
    // Neither the deleted entry nor a badly named file or a link.
    let unread: Vec<&str> = tree.unread.iter().map(String::as_str).collect();
    let want = ["notes/binary", "notes/empty", "notes/half", "notes/yaml"];
    assert_eq!(unread, want);
    assert_eq!(read_tree(tmp.path(), "absent").unwrap(), Tree::default());
}

/// Why (#14392): a linked parent or bundle folder is another tree.
/// Test: self-contained.
#[test]
fn a_linked_parent_or_root_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let at = |name: &str| tmp.path().join(name);
    write(&at("other"), "kb/notes/a.md", FOREIGN);
    symlink(at("other"), at("linked")).unwrap();
    std::fs::create_dir(at("parent")).unwrap();
    symlink(at("other/kb"), at("parent/kb")).unwrap();
    for parent in ["linked", "parent"] {
        let read = read_tree(&at(parent), "kb");
        assert!(matches!(read, Err(OkfError::PathEscape(_))), "{parent}");
    }
    for folder in ["", "..", "kb/notes"] {
        let read = read_tree(&at("other"), folder);
        assert!(matches!(read, Err(OkfError::PathEscape(_))), "{folder}");
    }
    let read = read_tree(&at("absent"), "kb");
    assert!(matches!(read, Err(OkfError::Io { .. })));
}

/// A parent with one own note, and another parent with more files, one of them
/// damaged, so a foreign listing would show in the entries or the counts.
fn two_parents() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let (own, other) = (tmp.path().join("own"), tmp.path().join("other"));
    write(&own, "kb/notes/a.md", NOTE);
    write(&other, "kb/notes/a.md", FOREIGN);
    write(&other, "kb/notes/b.md", FOREIGN);
    write(&other, "kb/notes/half.md", b"---\ntitle: Ha");
    (tmp, own, other)
}

/// Read `own`, and when the walk reaches `at`, move `folder` away and put a
/// link to `target` in its place, as a racing writer would.
fn read_with_swap(own: &Path, at: PathBuf, folder: PathBuf, target: PathBuf) -> Tree {
    let away = own.with_file_name("away");
    let mut swapped = false;
    fail::set_before_walk(move |path| {
        if path == at && !swapped {
            swapped = true;
            std::fs::rename(&folder, &away).unwrap();
            symlink(&target, &folder).unwrap();
        }
    });
    let read = read_tree(own, "kb");
    fail::clear();
    assert!(own.with_file_name("away").exists(), "the swap did not run");
    read.unwrap()
}

/// Why (#14392 review B1): the parent and the bundle folder were checked, then
/// looked up again by path, so a swap in between showed another tree.
/// What: swaps each of them right after it is opened and again before the
/// first file is opened; the opened tree is read, nothing of the other.
/// Test: self-contained.
#[test]
fn a_root_swapped_for_a_link_is_never_read() {
    for (seam, folder) in [("", ""), ("kb", "kb"), ("kb", ""), ("kb/notes/a.md", "kb")] {
        let (_tmp, own, other) = two_parents();
        // `join("")` would add a trailing slash.
        let under = |parent: &Path, rel: &str| match rel {
            "" => parent.to_path_buf(),
            rel => parent.join(rel),
        };
        let (at, from) = (under(&own, seam), under(&own, folder));
        let tree = read_with_swap(&own, at, from, under(&other, folder));
        let titles: Vec<_> = tree
            .entries
            .iter()
            .map(|e| e.entity.get_str("title"))
            .collect();
        assert_eq!(titles, [Some("Own")], "{seam:?} {folder:?}");
        assert!(tree.skipped.is_empty(), "{seam:?}: {:?}", tree.skipped);
    }
}

/// Why (#14392 review B1): a folder inside the tree can be swapped too, before
/// it is listed or between its listing and a file's open.
/// What: neither shows an entry or a count of the other tree; the own path
/// that became a link is counted once.
/// Test: self-contained.
#[test]
fn a_subfolder_swapped_for_a_link_is_never_read() {
    let (_tmp, own, other) = two_parents();
    let notes = own.join("kb/notes");
    let tree = read_with_swap(&own, notes.clone(), notes, other.join("kb/notes"));
    assert!(tree.entries.is_empty());
    assert_eq!(tree.skipped, BTreeMap::from([(SkipReason::Link, 1)]));

    let (_tmp, own, other) = two_parents();
    write(&own, "kb/aaa/first.md", NOTE);
    // `aaa/first.md` is opened first; `notes` is listed but not yet opened.
    let at = own.join("kb/aaa/first.md");
    let tree = read_with_swap(&own, at, own.join("kb/notes"), other.join("kb/notes"));
    let ids: Vec<_> = tree.entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["aaa/first"]);
    assert_eq!(tree.skipped, BTreeMap::from([(SkipReason::Link, 1)]));
}

/// State the reading threads of one test share. Its one time limit ends every
/// wait, so a read that never gets there fails the test and does not hang.
struct Shared<S> {
    state: Mutex<S>,
    changed: Condvar,
    until: Instant,
}

impl<S> Shared<S> {
    fn new(state: S) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(state),
            changed: Condvar::new(),
            until: Instant::now() + Duration::from_secs(30),
        })
    }

    fn change(&self, f: impl FnOnce(&mut S)) {
        f(&mut self.state.lock().unwrap());
        self.changed.notify_all();
    }

    fn wait(&self, ready: impl Fn(&S) -> bool) {
        let left = self.until.saturating_duration_since(Instant::now());
        let state = self.state.lock().unwrap();
        let waited = self.changed.wait_timeout_while(state, left, |s| !ready(s));
        drop(waited.unwrap());
    }
}

/// A parent whose bundle has `count` own notes.
fn notes(count: usize) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    for n in 0..count {
        write(tmp.path(), &format!("kb/notes/n{n:03}.md"), NOTE);
    }
    tmp
}

/// The bundle of [`mixed`], and the ids it must give.
struct Mixed {
    tmp: tempfile::TempDir,
    good: Vec<String>,
    hidden: Vec<String>,
    unread: BTreeSet<String>,
}

/// 96 paths, eight of each kind of skip between the good files. The eight
/// links are never opened; the other [`OPENED`] files are.
fn mixed() -> Mixed {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("kb");
    let (mut good, mut hidden, mut unread) = (Vec::new(), Vec::new(), BTreeSet::new());
    for n in 0..96 {
        let id = format!("notes/n{n:03}");
        let (rel, path) = (format!("{id}.md"), root.join(format!("{id}.md")));
        let own = |more: &str| format!("---\ntitle: {id}\n{more}---\nbody {n}\n");
        match n % 12 {
            0 => write(&root, &rel, b"---\ntitle: Ha"),
            1 => write(&root, &rel, own("source_status: deleted\n").as_bytes()),
            2 => {
                let file = std::fs::File::create(&path).unwrap();
                file.set_len(LIMIT + 1).unwrap();
            }
            3 => symlink(root.join("notes/n005.md"), &path).unwrap(),
            // Not a regular file: unreadable for every user, root too.
            4 => {
                let made = std::process::Command::new("mkfifo").arg(&path).status();
                assert!(made.unwrap().success());
            }
            _ => write(&root, &rel, own("").as_bytes()),
        }
        match n % 12 {
            0 | 2 | 4 => {
                unread.insert(id);
            }
            1 => hidden.push(id),
            3 => {}
            _ => good.push(id),
        }
    }
    Mixed {
        tmp,
        good,
        hidden,
        unread,
    }
}

/// How many files of [`mixed`] are opened.
const OPENED: usize = 88;

/// Why (#14449): the order the threads finish in must not show, and a thread
/// that cannot start must lose no file; an importer trusts the unread list.
/// What: 96 paths, each kind of skip between good files, read by the calling
/// thread alone, then many times by three and by all threads.
/// Test: self-contained.
#[test]
fn the_tree_is_the_same_with_one_and_with_several_threads() {
    let Mixed {
        tmp,
        good,
        hidden,
        unread,
    } = mixed();
    // `others`: how many threads the system starts beside the calling one.
    let read = |others: usize| {
        let mut left = others;
        fail::set_io(move |name| {
            let fails = name == "tree-reader" && left == 0;
            left = left.saturating_sub(1);
            fails
        });
        let used = Shared::new(BTreeSet::new());
        let seen = used.clone();
        fail::set_shared(move |_, _| {
            let thread = format!("{:?}", thread::current().id());
            seen.change(|used| {
                used.insert(thread);
            });
        });
        let tree = read_tree(tmp.path(), "kb");
        fail::clear();
        let used = used.state.lock().unwrap().len();
        assert!(used <= READERS.min(others.saturating_add(1)), "{used}");
        tree.unwrap()
    };

    let one = read(0);
    let titles = |entries: &[TreeEntry]| -> Vec<String> {
        let title = |e: &TreeEntry| e.entity.get_str("title").map(str::to_string);
        entries.iter().filter_map(title).collect()
    };
    let ids = |entries: &[TreeEntry]| -> Vec<String> {
        entries.iter().map(|e| e.id.as_str().to_string()).collect()
    };
    assert_eq!(
        (ids(&one.entries), titles(&one.entries)),
        (good.clone(), good)
    );
    assert_eq!(
        (ids(&one.hidden), titles(&one.hidden)),
        (hidden.clone(), hidden)
    );
    assert_eq!(one.unread, unread);
    let want = [
        (SkipReason::Damaged, 8),
        (SkipReason::Deleted, 8),
        (SkipReason::Link, 8),
        (SkipReason::TooLarge, 8),
        (SkipReason::Unreadable, 8),
    ];
    assert_eq!(one.skipped, BTreeMap::from(want));
    for round in 0..25 {
        for others in [2, usize::MAX] {
            assert_eq!(read(others), one, "round {round}, {others} more threads");
        }
    }
}

/// Why (#14449): a cold read is fast only when files wait for the disk
/// together.
/// What: each thread stops with its file open until [`READERS`] files are
/// open; one file after another never gets there.
/// Test: self-contained.
#[test]
fn several_files_are_open_at_the_same_time() {
    let tmp = notes(PARALLEL_FROM);
    // How many files are open, and the most so far.
    let open = Shared::new((0usize, 0usize));
    let seen = open.clone();
    fail::set_shared(move |seam, _| {
        if seam == Seam::Read {
            seen.change(|(now, most)| {
                *now += 1;
                *most = (*most).max(*now);
            });
            seen.wait(|(_, most)| *most >= READERS);
            seen.change(|(now, _)| *now -= 1);
        }
    });
    let tree = read_tree(tmp.path(), "kb");
    fail::clear();
    assert_eq!(tree.unwrap().entries.len(), PARALLEL_FROM);
    assert_eq!(*open.state.lock().unwrap(), (0, READERS));
}

/// Why (#14449): threads cost more than they save on a small tree.
/// Test: self-contained.
#[test]
fn a_small_tree_is_read_on_the_calling_thread() {
    let tmp = notes(PARALLEL_FROM - 1);
    let caller = thread::current().id();
    // Files read by the calling thread, and threads asked for.
    let count = Shared::new((0usize, 0usize));
    let (seen, asked) = (count.clone(), count.clone());
    fail::set_shared(move |seam, _| {
        if seam == Seam::Read && thread::current().id() == caller {
            seen.change(|(own, _)| *own += 1);
        }
    });
    fail::set_io(move |_| {
        asked.change(|(_, threads)| *threads += 1);
        false
    });
    let tree = read_tree(tmp.path(), "kb");
    fail::clear();
    assert_eq!(tree.unwrap().entries.len(), PARALLEL_FROM - 1);
    assert_eq!(*count.state.lock().unwrap(), (PARALLEL_FROM - 1, 0));
}

/// Why (#14449): a tree without the files of a dead thread would look whole.
/// What: every thread but the calling one panics at its first file; the
/// calling one holds its file until that happened.
/// Test: self-contained.
#[test]
fn a_panic_of_a_reading_thread_reaches_the_caller() {
    let tmp = notes(PARALLEL_FROM);
    let caller = thread::current().id();
    let down = Shared::new(false);
    fail::set_shared(move |seam, _| {
        if seam != Seam::Read {
            return;
        }
        if thread::current().id() == caller {
            down.wait(|down| *down);
            return;
        }
        down.change(|down| *down = true);
        panic!("reader down");
    });
    let read = catch_unwind(AssertUnwindSafe(|| read_tree(tmp.path(), "kb")));
    fail::clear();
    let panic = read.expect_err("the panic was swallowed");
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"reader down"));
}

/// Why (#14449): the swap hooks above run on the calling thread only; each
/// reading thread must hold the same protection.
/// What: every thread stops with the folder of its first file open. Then that
/// folder and the unopened `notes` become links to another tree, and the
/// calling thread stays there, so the other threads alone read `notes`. Last,
/// one of them finds its file swapped for a link just before the open. The
/// open folders give their own files; everything behind a link is counted.
/// Test: self-contained.
#[test]
fn no_reading_thread_follows_a_swapped_link() {
    let tmp = tempfile::tempdir().unwrap();
    let (own, other) = (tmp.path().join("own"), tmp.path().join("other"));
    let first = (0..READERS).map(|n| format!("kb/aaa/n{n:03}.md"));
    let notes = (0..PARALLEL_FROM).map(|n| format!("kb/notes/n{n:03}.md"));
    for rel in first.chain(notes).chain(["kb/zz/last.md".to_string()]) {
        write(&own, &rel, NOTE);
        write(&other, &rel, FOREIGN);
    }
    let caller = thread::current().id();
    // Threads at their first file, and who swapped the last file.
    let state = Shared::new((0usize, None));
    let seen = state.clone();
    let (root, from) = (own.join("kb"), other.join("kb"));
    fail::set_shared(move |seam, path| {
        let is_file = path.extension().is_some_and(|e| e == "md");
        if seam != Seam::Walk || !is_file {
            return;
        }
        let away = |rel: &str| {
            let moved = root.with_file_name(format!("away-{}", rel.replace('/', "-")));
            std::fs::rename(root.join(rel), moved).unwrap();
            symlink(from.join(rel), root.join(rel)).unwrap();
        };
        if path.starts_with(root.join("aaa")) {
            seen.change(|(came, _)| {
                *came += 1;
                if *came == READERS {
                    away("aaa");
                    away("notes");
                }
            });
            seen.wait(|(came, _)| *came >= READERS);
            if thread::current().id() == caller {
                seen.wait(|(_, last)| last.is_some());
            }
        } else if path.ends_with("zz/last.md") {
            away("zz/last.md");
            seen.change(|(_, last)| *last = Some(thread::current().id()));
        }
    });
    let tree = read_tree(&own, "kb");
    fail::clear();
    let tree = tree.unwrap();
    let (came, last) = *state.state.lock().unwrap();
    assert_eq!(came, READERS);
    assert!(last.is_some_and(|by| by != caller), "{last:?}");
    let own = |e: &TreeEntry| e.entity.get_str("title") == Some("Own");
    assert!(tree.entries.iter().all(own));
    assert_eq!(tree.entries.len(), READERS);
    let links = BTreeMap::from([(SkipReason::Link, PARALLEL_FROM + 1)]);
    assert_eq!(tree.skipped, links);
    assert!(tree.unread.is_empty() && tree.hidden.is_empty());
}

/// Why (#14449 review): eight threads can use up the free handles; the files
/// that then fail to open are good, and an importer trusts the unread list.
/// What: the calling thread holds its first file until the other threads took
/// all others, and each of those is moved away just before its open. When the
/// calling thread comes back for one it is there again. The tree equals the
/// one read by one thread, and no file is read a third time.
/// Test: self-contained.
#[test]
fn a_file_only_the_reading_threads_cannot_read_is_read_again() {
    let Mixed { tmp, .. } = mixed();
    fail::set_io(|name| name == "tree-reader");
    let one = read_tree(tmp.path(), "kb");
    fail::clear();
    let caller = thread::current().id();
    // How often each file was about to be opened.
    let opens = Shared::new(BTreeMap::<PathBuf, usize>::new());
    let seen = opens.clone();
    fail::set_shared(move |seam, path| {
        if seam != Seam::Walk || path.extension().is_none_or(|e| e != "md") {
            return;
        }
        let away = path.with_extension("away");
        seen.change(|opens| *opens.entry(path.to_path_buf()).or_insert(0) += 1);
        if thread::current().id() != caller {
            std::fs::rename(path, away).unwrap();
            return;
        }
        seen.wait(|opens| opens.len() == OPENED);
        if away.exists() {
            std::fs::rename(away, path).unwrap();
        }
    });
    let tree = read_tree(tmp.path(), "kb");
    fail::clear();
    assert_eq!(tree.unwrap(), one.unwrap());
    let opens = opens.state.lock().unwrap();
    assert_eq!(opens.len(), OPENED);
    assert!(opens.values().all(|n| *n <= 2), "{opens:?}");
    // The first file of the calling thread is read twice only if it is a FIFO.
    let twice = opens.values().filter(|n| **n == 2).count();
    assert!(twice >= OPENED - 1, "{opens:?}");
}

/// Why (#14449 review): the second read must not count a file twice or go on
/// without end.
/// What: a FIFO between good notes fails in both reads; it is one unread id
/// and one count, opened twice, and every note once.
/// Test: self-contained.
#[test]
fn a_file_that_fails_in_both_reads_is_listed_once() {
    let tmp = notes(PARALLEL_FROM);
    let pipe = tmp.path().join("kb/notes/n010-pipe.md");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    // Opens of the FIFO, and of the notes.
    let opens = Shared::new((0usize, 0usize));
    let seen = opens.clone();
    fail::set_shared(move |seam, path| {
        if seam == Seam::Walk && path.extension().is_some_and(|e| e == "md") {
            let is_pipe = path == pipe;
            seen.change(|(pipes, notes)| *(if is_pipe { pipes } else { notes }) += 1);
        }
    });
    let tree = read_tree(tmp.path(), "kb");
    fail::clear();
    let tree = tree.unwrap();
    assert_eq!(tree.entries.len(), PARALLEL_FROM);
    let unread = BTreeSet::from(["notes/n010-pipe".to_string()]);
    assert_eq!(tree.unread, unread);
    let skipped = BTreeMap::from([(SkipReason::Unreadable, 1)]);
    assert_eq!(tree.skipped, skipped);
    assert_eq!(*opens.state.lock().unwrap(), (2, PARALLEL_FROM));
}
