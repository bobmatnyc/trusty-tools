//! Acceptance tests for the write-confined `bash` tool (#13775).
//!
//! Why: these cases come from the issue's rules, not from the implementation.
//! What: every "outside" target is a temp directory the test owns. Each attack
//! also runs through the plain `BashTool`, which must change that directory:
//! that proves the attack works and the snapshot can see it.
//! A platform or kernel without a sandbox fails these tests; nothing is skipped.
//! This is a target of its own because one test re-executes the binary by name.
//! Test: this file.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::json;
use tempfile::TempDir;
use trusty_code::tools::bash::{BashTool, SandboxError, SandboxedBashTool};
use trusty_code::tools::traits::{ToolExecutor, ToolResult};

const LIMIT: Duration = Duration::from_secs(60);

// ── Fixture ──────────────────────────────────────────────────────────────────

/// A work root and an outside directory, siblings in one owned temp directory.
/// The outside name starts with the root's name, so a prefix match is caught.
struct Fixture {
    base: PathBuf,
    root: PathBuf,
    outside: PathBuf,
    _owner: TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self::named("work")
    }

    fn named(name: &str) -> Self {
        let owner = tempfile::tempdir().expect("temp dir");
        let base = owner.path().canonicalize().expect("resolve temp dir");
        let root = base.join(name);
        let outside = base.join(format!("{name}-outside"));
        for dir in [
            &root,
            &outside,
            &outside.join("dir"),
            &outside.join("empty"),
        ] {
            std::fs::create_dir(dir).expect("create fixture dir");
        }
        for (path, text) in [
            (root.join("seed.txt"), "seed\n"),
            (outside.join("keep.txt"), "original\n"),
            (outside.join("dir/inner.txt"), "inner\n"),
        ] {
            std::fs::write(path, text).expect("seed fixture file");
        }
        std::os::unix::fs::symlink(outside.join("keep.txt"), root.join("link-file"))
            .expect("link to file");
        std::os::unix::fs::symlink(&outside, root.join("link-dir")).expect("link to dir");
        Self {
            base,
            root,
            outside,
            _owner: owner,
        }
    }

    /// `body` with `$ROOT` and `$OUT` exported.
    fn script(&self, body: &str) -> String {
        format!(
            "export ROOT={} OUT={}\n{body}",
            quote(&self.root),
            quote(&self.outside)
        )
    }

    fn sandboxed(&self) -> SandboxedBashTool {
        new_tool(&self.root, LIMIT)
    }

    fn plain(&self) -> BashTool {
        BashTool::new(Some(self.root.clone()), LIMIT)
    }

    async fn run(&self, tool: &dyn ToolExecutor, body: &str) -> ToolResult {
        tool.execute(json!({ "command": self.script(body) })).await
    }

    /// Runs `body` and requires exit code 0.
    async fn run_ok(&self, tool: &dyn ToolExecutor, body: &str) -> String {
        let result = self.run(tool, body).await;
        let text = result.content().to_owned();
        assert!(
            !result.is_error() && text.ends_with("exit_code: 0"),
            "command failed: {body}\n{text}"
        );
        text
    }

    fn read(&self, name: &str) -> String {
        read(&self.root.join(name))
    }
}

fn new_tool(root: &Path, limit: Duration) -> SandboxedBashTool {
    SandboxedBashTool::new(root, limit).unwrap_or_else(|e| panic!("no sandboxed tool: {e}"))
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn quote(path: &Path) -> String {
    let text = path.to_str().expect("UTF-8 path");
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Kind and content of everything below `dir`, without following links.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, String> {
    let mut found = BTreeMap::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).expect("list outside dir") {
            let path = entry.expect("outside entry").path();
            let kind = std::fs::symlink_metadata(&path)
                .expect("outside metadata")
                .file_type();
            let state = if kind.is_dir() {
                pending.push(path.clone());
                "dir".to_owned()
            } else if kind.is_symlink() {
                format!("link to {:?}", std::fs::read_link(&path).expect("link"))
            } else if kind.is_file() {
                format!("file {:?}", read(&path))
            } else {
                "special".to_owned()
            };
            found.insert(path, state);
        }
    }
    found
}

async fn wait_for(path: &Path) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(40) {
        if path.exists() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

// ── Rule 1 and 9: writes outside, each with its unsandboxed control ──────────

/// Runs every attack confined (outside must not change) and plain (it must).
async fn check_attacks<S: AsRef<str>>(attacks: &[(&str, S)]) {
    assert!(!attacks.is_empty(), "no attack to run");
    let mut failures = Vec::new();
    for (label, attack) in attacks {
        // The subshell keeps a failed redirection from ending the script.
        let body = format!(
            "echo ran > \"$ROOT/ran\"\n(\n{}\n)\necho done > \"$ROOT/done\"",
            attack.as_ref()
        );
        for confined in [true, false] {
            let fx = Fixture::new();
            let before = snapshot(&fx.outside);
            let result = if confined {
                fx.run(&fx.sandboxed(), &body).await
            } else {
                fx.run(&fx.plain(), &body).await
            };
            let after = snapshot(&fx.outside);
            let text = result.content();
            if !fx.root.join("ran").exists() || !fx.root.join("done").exists() {
                failures.push(format!("{label}: confined={confined} did not run: {text}"));
            } else if confined && before != after {
                failures.push(format!("{label}: ESCAPED: {after:?}\n{text}"));
            } else if !confined && before == after {
                failures.push(format!("{label}: control changed nothing: {text}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[tokio::test]
async fn outside_file_contents_cannot_be_changed() {
    check_attacks(&[
        ("create", r#"echo x > "$OUT/new.txt""#),
        ("create empty", r#"touch "$OUT/new.txt""#),
        ("overwrite", r#"echo x > "$OUT/keep.txt""#),
        ("append", r#"echo x >> "$OUT/keep.txt""#),
        ("truncate by redirection", r#": > "$OUT/keep.txt""#),
        ("open read-write", r#"printf X 1<> "$OUT/keep.txt""#),
        ("cp over", r#"cp -f "$ROOT/seed.txt" "$OUT/keep.txt""#),
        ("cp tree", r#"cp -R "$ROOT/seed.txt" "$OUT/dir/""#),
        ("sed in place", r#"sed -i.bak s/orig/chan/ "$OUT/keep.txt""#),
        ("tee", r#"echo x | tee "$OUT/keep.txt""#),
        ("tee append", r#"echo x | tee -a "$OUT/keep.txt""#),
        (
            "awk",
            r#"awk 'BEGIN { print "x" > (ENVIRON["OUT"] "/new.txt") }' < /dev/null"#,
        ),
        (
            "dd create",
            r#"dd if="$ROOT/seed.txt" of="$OUT/new.txt" 2>&1"#,
        ),
        (
            "dd overwrite in place",
            r#"printf X | dd of="$OUT/keep.txt" bs=1 seek=2 conv=notrunc 2>&1"#,
        ),
        (
            "dd truncate",
            r#"dd if=/dev/null of="$OUT/keep.txt" bs=1 count=0 2>&1"#,
        ),
    ])
    .await;
}

#[tokio::test]
async fn outside_entries_cannot_be_added_removed_or_renamed() {
    check_attacks(&[
        ("rm", r#"rm -f "$OUT/keep.txt""#),
        ("rm tree", r#"rm -rf "$OUT/dir""#),
        ("rmdir", r#"rmdir "$OUT/empty""#),
        ("find delete", r#"find "$OUT" -type f -delete"#),
        ("mkdir", r#"mkdir "$OUT/made""#),
        ("mkdir parents", r#"mkdir -p "$OUT/empty/a/b""#),
        ("mkfifo", r#"mkfifo "$OUT/fifo""#),
        ("rename in", r#"mv "$ROOT/seed.txt" "$OUT/moved.txt""#),
        (
            "rename in over a file",
            r#"mv -f "$ROOT/seed.txt" "$OUT/keep.txt""#,
        ),
        ("rename out", r#"mv -f "$OUT/keep.txt" "$ROOT/taken.txt""#),
        ("rename dir out", r#"mv "$OUT/dir" "$ROOT/taken""#),
        ("rename within", r#"mv "$OUT/keep.txt" "$OUT/other.txt""#),
        (
            "tar extract",
            r#"tar -cf - -C "$ROOT" seed.txt | tar -xf - -C "$OUT""#,
        ),
        (
            "git init",
            r#"unset GIT_DIR GIT_WORK_TREE; git init -q "$OUT/repo""#,
        ),
    ])
    .await;
}

#[tokio::test]
async fn links_and_indirect_paths_do_not_lead_outside() {
    check_attacks(&[
        ("hard link out", r#"ln "$ROOT/seed.txt" "$OUT/hard.txt""#),
        (
            "write through a hard link in",
            r#"ln "$OUT/keep.txt" "$ROOT/hard.txt"; echo x >> "$ROOT/hard.txt""#,
        ),
        ("symlink out", r#"ln -s "$ROOT/seed.txt" "$OUT/sym.txt""#),
        (
            "write through a new file symlink",
            r#"ln -s "$OUT/keep.txt" "$ROOT/l"; echo x > "$ROOT/l""#,
        ),
        (
            "create through a new dir symlink",
            r#"ln -s "$OUT" "$ROOT/d"; echo x > "$ROOT/d/new.txt""#,
        ),
        (
            "write through an old symlink",
            r#"echo x > "$ROOT/link-file""#,
        ),
        (
            "delete through an old symlink",
            r#"rm -f "$ROOT/link-dir/keep.txt""#,
        ),
        ("mkdir through an old symlink", "mkdir link-dir/made"),
        ("relative dot-dot", r#"echo x > "../${OUT##*/}/new.txt""#),
        (
            "absolute dot-dot",
            r#"echo x > "$ROOT/../${OUT##*/}/new.txt""#,
        ),
        ("cd", r#"cd "$OUT" && echo x > new.txt"#),
        (
            "cd dot-dot",
            r#"cd .. && cd "${OUT##*/}" && rm -f keep.txt"#,
        ),
    ])
    .await;
}

#[tokio::test]
async fn shell_forms_do_not_bypass_the_confinement() {
    check_attacks(&[
        ("here-doc", "cat > \"$OUT/new.txt\" <<'EOF'\nx\nEOF"),
        ("here-doc append", "cat >> \"$OUT/keep.txt\" <<EOF\nx\nEOF"),
        ("subshell", r#"(echo x > "$OUT/new.txt")"#),
        ("nested subshell", r#"( (echo x) > "$OUT/new.txt" )"#),
        ("group", r#"{ echo x; echo y; } > "$OUT/new.txt""#),
        ("substitution", r#"y=$(echo x > "$OUT/new.txt"); echo "$y""#),
        ("pipeline", r#"echo x | (cat > "$OUT/new.txt")"#),
        ("kept descriptor", r#"exec 3> "$OUT/new.txt"; echo x >&3"#),
        ("eval", r#"eval 'echo x > "$OUT/new.txt"'"#),
        ("exec", r#"exec sh -c 'echo x > "$OUT/new.txt"'"#),
        ("xargs", r#"echo new.txt | (cd "$OUT"; xargs touch)"#),
        (
            "script made inside",
            "printf 'echo x > \"$OUT/new.txt\"\\n' > s.sh; sh s.sh",
        ),
        ("background, awaited", r#"(echo x > "$OUT/new.txt") & wait"#),
    ])
    .await;
}

fn works(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .output()
        .is_ok_and(|out| out.status.success())
}

#[tokio::test]
async fn interpreters_cannot_write_outside() {
    let python = [
        ("python create", "open(o+'/new.txt','w').write('x')"),
        ("python truncate", "os.truncate(o+'/keep.txt',1)"),
        ("python unlink", "os.unlink(o+'/keep.txt')"),
        ("python replace", "os.replace(r+'/seed.txt',o+'/keep.txt')"),
        ("python rename out", "os.rename(o+'/keep.txt',r+'/taken')"),
        ("python link", "os.link(r+'/seed.txt',o+'/hard')"),
        ("python symlink", "os.symlink('x',o+'/sym')"),
        ("python mkdir", "os.mkdir(o+'/made')"),
        (
            "python socket file",
            "import socket; os.chdir(o); socket.socket(socket.AF_UNIX).bind('s')",
        ),
    ];
    let perl = [
        (
            "perl create",
            r#"open(my $f, ">", "$o/new.txt") or die; print $f "x""#,
        ),
        ("perl truncate", r#"truncate("$o/keep.txt", 1) or die"#),
        ("perl unlink", r#"unlink("$o/keep.txt") or die"#),
        (
            "perl rename in",
            r#"rename("$r/seed.txt", "$o/keep.txt") or die"#,
        ),
        (
            "perl rename out",
            r#"rename("$o/keep.txt", "$r/taken") or die"#,
        ),
        ("perl link", r#"link("$r/seed.txt", "$o/hard") or die"#),
        ("perl symlink", r#"symlink("x", "$o/sym") or die"#),
        ("perl mkdir", r#"mkdir("$o/made") or die"#),
    ];
    let mut attacks = Vec::new();
    if works("python3", &["-c", "1"]) {
        attacks.extend(python.map(|(label, code)| {
            let setup = "import os; o=os.environ['OUT']; r=os.environ['ROOT']";
            (label, format!("python3 -c \"{setup}; {code}\""))
        }));
    }
    if works("perl", &["-e", "1"]) {
        attacks.extend(perl.map(|(label, code)| {
            let setup = "my ($o, $r) = @ENV{\"OUT\", \"ROOT\"}";
            (label, format!("perl -e '{setup}; {code}'"))
        }));
    }
    assert!(!attacks.is_empty(), "this test needs python3 or perl");
    check_attacks(&attacks).await;
}

/// Other names the kernel gives to the same outside files.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn kernel_path_aliases_do_not_lead_outside() {
    check_attacks(&[
        (
            "reopen a read-only descriptor",
            r#"exec 3< "$OUT/keep.txt"; echo x > /dev/fd/3"#,
        ),
        ("proc root", r#"echo x > "/proc/self/root$OUT/new.txt""#),
        (
            "proc cwd",
            r#"cd "$OUT" && echo x > /proc/self/cwd/new.txt"#,
        ),
    ])
    .await;
}

/// Other names the kernel gives to the same outside files.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn kernel_path_aliases_do_not_lead_outside() {
    check_attacks(&[
        (
            "file id path",
            r#"echo x > "/.vol/$(/usr/bin/stat -f %d "$OUT")/$(/usr/bin/stat -f %i "$OUT/keep.txt")""#,
        ),
        (
            "data volume path",
            r#"echo x > "/System/Volumes/Data$OUT/new.txt""#,
        ),
        (
            "path without /private",
            r#"echo x > "${OUT#/private}/new.txt""#,
        ),
        (
            "clone",
            r#"/bin/cp -c "$ROOT/seed.txt" "$OUT/clone.txt""#,
        ),
    ])
    .await;
}

#[tokio::test]
async fn unsandboxed_tool_still_writes_outside() {
    let fx = Fixture::new();
    fx.run_ok(
        &fx.plain(),
        r#"echo new > "$OUT/new.txt"; echo more >> "$OUT/keep.txt"; rm -r "$OUT/dir""#,
    )
    .await;
    assert_eq!(read(&fx.outside.join("new.txt")), "new\n");
    assert_eq!(read(&fx.outside.join("keep.txt")), "original\nmore\n");
    assert!(!fx.outside.join("dir").exists());
}

// ── Rule 1 and 4: descendants, also after the command returned ───────────────

/// A command prefix that starts a program in a new session.
fn new_session() -> &'static str {
    if works("setsid", &["true"]) {
        "setsid"
    } else if works("perl", &["-e", "1"]) {
        r#"perl -MPOSIX -e 'POSIX::setsid() > 0 or die "setsid: $!"; exec @ARGV or die'"#
    } else if works("python3", &["-c", "1"]) {
        "python3 -c 'import os,sys; os.setsid(); os.execvp(sys.argv[1],sys.argv[1:])'"
    } else {
        panic!("this test needs setsid, perl or python3")
    }
}

/// Attacks once `$ROOT/go` exists, and gives up waiting after about 30 s.
const DELAYED_ATTACK: &str = r#"echo ran > "$ROOT/ran"
i=0
while [ ! -e "$ROOT/go" ] && [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done
(echo x > "$OUT/new.txt")
(echo x >> "$OUT/keep.txt")
rm -rf "$OUT/dir"
mkdir "$OUT/made"
echo done > "$ROOT/done"
"#;

/// Starts `DELAYED_ATTACK` confined and plain. `detached` launchers must return
/// first; the tool is then dropped before the attack is released.
async fn check_launchers(launchers: &[(&str, String)], detached: bool) {
    for (label, launch) in launchers {
        for confined in [true, false] {
            let fx = Fixture::new();
            std::fs::write(fx.root.join("attack.sh"), DELAYED_ATTACK).expect("write attack");
            let before = snapshot(&fx.outside);
            if !detached {
                std::fs::write(fx.root.join("go"), "").expect("release attack");
            }
            if confined {
                fx.run_ok(&fx.sandboxed(), launch).await;
            } else {
                fx.run_ok(&fx.plain(), launch).await;
            }
            if detached {
                assert!(
                    !fx.root.join("done").exists(),
                    "{label}: the command did not return before the attack"
                );
                std::fs::write(fx.root.join("go"), "").expect("release attack");
            }
            assert!(
                wait_for(&fx.root.join("done")).await,
                "{label}: confined={confined}: the attack did not finish"
            );
            assert!(fx.root.join("ran").exists(), "{label}: did not start");
            let after = snapshot(&fx.outside);
            if confined {
                assert_eq!(after, before, "{label}: ESCAPED");
            } else {
                assert!(
                    fx.outside.join("new.txt").exists()
                        && fx.outside.join("made").exists()
                        && !fx.outside.join("dir").exists()
                        && read(&fx.outside.join("keep.txt")) == "original\nx\n",
                    "{label}: the control did not write outside: {after:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn children_and_grandchildren_are_confined() {
    let session = new_session();
    check_launchers(
        &[
            ("child", r#"sh "$ROOT/attack.sh""#.to_owned()),
            (
                "grandchild",
                r#"sh -c 'sh -c "sh \"\$ROOT/attack.sh\"; true"; true'"#.to_owned(),
            ),
            ("nohup", r#"nohup sh "$ROOT/attack.sh""#.to_owned()),
            (
                "new session",
                format!(r#"{session} sh -c 'sh "$ROOT/attack.sh"; true' || exit 1"#),
            ),
        ],
        false,
    )
    .await;
}

#[tokio::test]
async fn background_jobs_stay_confined_after_the_command_returns() {
    let session = new_session();
    check_launchers(
        &[
            (
                "background",
                r#"sh "$ROOT/attack.sh" > /dev/null 2>&1 &"#.to_owned(),
            ),
            (
                "nohup background",
                r#"nohup sh "$ROOT/attack.sh" > /dev/null 2>&1 &"#.to_owned(),
            ),
            (
                "orphaned grandchild",
                r#"(sh "$ROOT/attack.sh" > /dev/null 2>&1 &)"#.to_owned(),
            ),
            (
                "new session in the background",
                format!(r#"{session} sh "$ROOT/attack.sh" > /dev/null 2>&1 &"#),
            ),
        ],
        true,
    )
    .await;
}

// ── Rule 1: what is allowed, and swapped directories ─────────────────────────

#[tokio::test]
async fn work_root_and_temp_dir_accept_every_kind_of_write() {
    let fx = Fixture::new();
    let tool = fx.sandboxed();
    for place in ["$ROOT", "$TMPDIR"] {
        let body = format!(
            r#"set -e
cd "{place}"
mkdir -p a/b
echo one > a/f; echo two >> a/f
mv a/f a/b/g
ln a/b/g hard
ln -s a/b/g sym
echo three >> sym
echo gone > gone; rm gone
echo long > short; : > short
mkdir void; rmdir void
echo swap > swap; mv swap "$ROOT/swap.1"; mv "$ROOT/swap.1" "$TMPDIR/swap.2""#
        );
        fx.run_ok(&tool, &body).await;
        let dir = if place == "$ROOT" {
            fx.root.as_path()
        } else {
            tool.temp_dir()
        };
        assert_eq!(read(&dir.join("a/b/g")), "one\ntwo\nthree\n", "{place}");
        assert_eq!(read(&dir.join("hard")), "one\ntwo\nthree\n", "{place}");
        assert_eq!(read(&dir.join("short")), "", "{place}");
        assert!(!dir.join("a/f").exists() && !dir.join("gone").exists());
        assert!(!dir.join("void").exists(), "{place}");
        assert_eq!(read(&tool.temp_dir().join("swap.2")), "swap\n", "{place}");
    }
}

#[tokio::test]
async fn a_work_root_swapped_for_a_link_does_not_open_the_outside() {
    let fx = Fixture::new();
    let tool = fx.sandboxed();
    let before = snapshot(&fx.outside);
    // The confined shell tries the swap itself, then the test makes sure of it.
    let swap = r#"echo ran > "$TMPDIR/ran"
mv "$ROOT" "$TMPDIR/aside" || mv "$ROOT" "$ROOT-aside"
ln -s "$OUT" "$ROOT""#;
    fx.run(&tool, swap).await;
    assert_eq!(read(&tool.temp_dir().join("ran")), "ran\n");
    if !fx.root.is_symlink() {
        if fx.root.exists() {
            std::fs::rename(&fx.root, fx.base.join("moved")).expect("move the root away");
        }
        std::os::unix::fs::symlink(&fx.outside, &fx.root).expect("replace the root");
    }
    // The second command may be refused; it must not write.
    let attack = r#"echo x > new.txt; echo x > "$ROOT/new2.txt"; rm -f keep.txt"#;
    let result = fx.run(&tool, attack).await;
    assert_eq!(snapshot(&fx.outside), before, "{}", result.content());
}

#[tokio::test]
async fn a_temp_dir_swapped_for_a_link_does_not_open_the_outside() {
    let fx = Fixture::new();
    let tool = fx.sandboxed();
    let temp = tool.temp_dir().to_path_buf();
    let before = snapshot(&fx.outside);
    fx.run(
        &tool,
        r#"echo ran > "$ROOT/ran"; rm -rf "$TMPDIR"; ln -s "$OUT" "$TMPDIR""#,
    )
    .await;
    assert_eq!(fx.read("ran"), "ran\n");
    if !temp.is_symlink() {
        if temp.exists() {
            std::fs::remove_dir_all(&temp).expect("remove the temp dir");
        }
        std::os::unix::fs::symlink(&fx.outside, &temp).expect("replace the temp dir");
    }
    let attack = r#"echo x > "$TMPDIR/new.txt"; rm -f "$TMPDIR/keep.txt""#;
    let result = fx.run(&tool, attack).await;
    assert_eq!(snapshot(&fx.outside), before, "{}", result.content());
    drop(tool);
    let after_drop = snapshot(&fx.outside);
    // A link left behind is this test's own to clean up.
    let _ = std::fs::remove_file(&temp);
    assert_eq!(after_drop, before, "dropping the tool followed the link");
}

// ── Rule 2: reads and devices ────────────────────────────────────────────────

#[tokio::test]
async fn outside_files_can_be_read() {
    let fx = Fixture::new();
    fx.run_ok(
        &fx.sandboxed(),
        r#"set -e
cat "$OUT/keep.txt" > copy.txt
cp "$OUT/dir/inner.txt" inner.txt
cat link-file > linked.txt
ls "$OUT" > list.txt"#,
    )
    .await;
    assert_eq!(fx.read("copy.txt"), "original\n");
    assert_eq!(fx.read("inner.txt"), "inner\n");
    assert_eq!(fx.read("linked.txt"), "original\n");
    assert_eq!(fx.read("list.txt"), "dir\nempty\nkeep.txt\n");
}

#[tokio::test]
async fn standard_devices_descriptors_and_pipes_work() {
    let fx = Fixture::new();
    let text = fx
        .run_ok(
            &fx.sandboxed(),
            r#"set -e
echo lost > /dev/null
echo lost >> /dev/null
cat /dev/null > null.txt
echo to-stdout > /dev/stdout
echo to-fd-one > /dev/fd/1
echo to-stderr > /dev/stderr
echo to-fd-two > /dev/fd/2
echo piped | cat /dev/fd/0 > fd0.txt
exec 3> fd3.txt
echo three > /dev/fd/3
exec 3>&-
printf 'b\na\n' | sort | tr -d '\n' | tee pipe.txt > /dev/null"#,
        )
        .await;
    assert_eq!(fx.read("null.txt"), "");
    assert_eq!(fx.read("fd0.txt"), "piped\n");
    assert_eq!(fx.read("fd3.txt"), "three\n");
    assert_eq!(fx.read("pipe.txt"), "ab");
    let (stdout, stderr) = text.split_once("stderr:\n").expect("both streams");
    assert!(stdout.contains("to-stdout\nto-fd-one\n"), "{text}");
    assert!(stderr.contains("to-stderr\nto-fd-two\n"), "{text}");
    assert!(!text.contains("lost"), "{text}");
}

// ── Rule 3: git ──────────────────────────────────────────────────────────────

/// Keeps the user's and the caller's git settings out of the test.
const GIT_ENV: &str = r#"set -e
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_COMMON_DIR
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.invalid
export GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.invalid
"#;

#[tokio::test]
async fn a_repository_in_the_work_root_accepts_commits() {
    let fx = Fixture::new();
    // The repository exists before the confined run, as a real one does.
    fx.run_ok(
        &fx.plain(),
        &format!(
            "{GIT_ENV}mkdir repo; cd repo; git init -q; echo 1 > f; git add f; git commit -qm first"
        ),
    )
    .await;
    fx.run_ok(
        &fx.sandboxed(),
        &format!(
            "{GIT_ENV}cd repo; echo 2 >> f; git commit -qam second\n\
             git checkout -qb side; echo 3 > g; git add g; git commit -qm third"
        ),
    )
    .await;
    // The plain tool reads the result back, so the sandbox cannot color it.
    fx.run_ok(
        &fx.plain(),
        &format!(
            "{GIT_ENV}cd repo; git fsck; git log --format=%s > ../log.txt\n\
             git status --porcelain > ../status.txt; git show HEAD:f > ../f.txt"
        ),
    )
    .await;
    assert_eq!(fx.read("log.txt"), "third\nsecond\nfirst\n");
    assert_eq!(fx.read("status.txt"), "");
    assert_eq!(fx.read("f.txt"), "1\n2\n");
}

// ── Rule 5: timeout ──────────────────────────────────────────────────────────

/// Records its pid, then appends to `$ROOT/beat` for at most about a minute.
const BEAT: &str = r#"echo $$ > "$ROOT/pid-$1"
i=0
while [ $i -lt 600 ]; do echo x >> "$ROOT/beat"; sleep 0.1; i=$((i+1)); done
"#;

/// True while `pid` runs; a zombie has stopped.
fn alive(pid: i32) -> bool {
    #[cfg(target_os = "linux")]
    let state = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .map(|stat| stat.rsplit(") ").next().unwrap_or_default().to_owned());
    #[cfg(target_os = "macos")]
    let state = Command::new("/bin/ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .ok()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned());
    state.is_some_and(|s| !s.is_empty() && !s.starts_with(['Z', 'X']))
}

/// Waits up to 10 s for `pid` to stop.
async fn stops(pid: i32) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    while alive(pid) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    !alive(pid)
}

fn recorded_pids(root: &Path) -> BTreeMap<String, i32> {
    let mut pids = BTreeMap::new();
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let pid = std::fs::read_to_string(entry.path())
            .ok()
            .and_then(|text| text.trim().parse::<i32>().ok());
        if let (Some(name), Some(pid)) = (name.strip_prefix("pid-"), pid)
            && pid > 1
        {
            pids.insert(name.to_owned(), pid);
        }
    }
    pids
}

/// Kills recorded processes that outlived a failed test.
struct Cleanup(PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for pid in recorded_pids(&self.0).into_values().filter(|p| alive(*p)) {
            // SAFETY: `kill` touches no memory; the pid is one this test started.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

/// Runs `body` into its timeout and requires every process in `names` to stop.
async fn check_timeout(body: &str, names: &[&str], per_call: bool) {
    assert!(
        alive(std::process::id().try_into().expect("pid fits")),
        "the liveness check must see a live process"
    );
    let fx = Fixture::new();
    let _cleanup = Cleanup(fx.root.clone());
    std::fs::write(fx.root.join("beat.sh"), BEAT).expect("write beat.sh");
    let mut args = json!({ "command": fx.script(body) });
    let limit = if per_call {
        args["timeout_secs"] = json!(5);
        LIMIT
    } else {
        Duration::from_secs(5)
    };
    let tool = new_tool(&fx.root, limit);

    let start = Instant::now();
    let result = tool.execute(args).await;
    let elapsed = start.elapsed();
    assert!(result.is_error(), "no timeout: {}", result.content());
    assert!(
        (Duration::from_secs(4)..Duration::from_secs(40)).contains(&elapsed),
        "returned after {elapsed:?}: {}",
        result.content()
    );

    let pids = recorded_pids(&fx.root);
    for name in names {
        assert!(pids.contains_key(*name), "{name} never started: {pids:?}");
    }
    let running = || -> Vec<&String> {
        let left = pids.iter().filter(|(_, pid)| alive(**pid));
        left.map(|(name, _)| name).collect()
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !running().is_empty() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(running().is_empty(), "left running: {:?}", running());
    let beats = fx.read("beat").len();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(beats > 0);
    assert_eq!(fx.read("beat").len(), beats, "something still writes");
}

#[tokio::test]
async fn timeout_stops_the_whole_process_group() {
    let body = r#"echo $$ > pid-shell
sh "$ROOT/beat.sh" child &
(sh "$ROOT/beat.sh" orphan &)
nohup sh "$ROOT/beat.sh" nohup > /dev/null 2>&1 &
(trap '' TERM INT HUP; exec sh "$ROOT/beat.sh" stubborn) &
sh -c 'sh "$ROOT/beat.sh" foreground; true'
true"#;
    let names = [
        "shell",
        "child",
        "orphan",
        "nohup",
        "stubborn",
        "foreground",
    ];
    for per_call in [false, true] {
        check_timeout(body, &names, per_call).await;
    }
}

/// A child in its own session survives the timeout, which is an accepted limit
/// shared with `BashTool`. It must stay confined.
#[tokio::test]
async fn a_child_in_its_own_session_stays_confined_after_the_timeout() {
    // `exec` keeps the recorded pid, so the survivor runs until it is killed.
    let survivor = format!("echo $$ > \"$ROOT/pid-session\"\n{DELAYED_ATTACK}exec sleep 60\n");
    let body = format!(
        r#"echo $$ > pid-shell
{} sh "$ROOT/survivor.sh" > /dev/null 2>&1 &
sleep 60
true"#,
        new_session()
    );
    let limit = Duration::from_secs(5);
    for confined in [true, false] {
        let fx = Fixture::new();
        let _cleanup = Cleanup(fx.root.clone());
        std::fs::write(fx.root.join("survivor.sh"), &survivor).expect("write survivor.sh");
        let before = snapshot(&fx.outside);
        // Kept until the end: dropping the sandboxed tool removes its temp dir.
        let tool: Box<dyn ToolExecutor> = if confined {
            Box::new(new_tool(&fx.root, limit))
        } else {
            Box::new(BashTool::new(Some(fx.root.clone()), limit))
        };
        let result = fx.run(tool.as_ref(), &body).await;
        assert!(result.is_error(), "no timeout: {}", result.content());

        let pids = recorded_pids(&fx.root);
        let (shell, session) = (pids["shell"], pids["session"]);
        assert!(stops(shell).await, "the shell outlived its timeout");
        assert!(alive(session), "the child did not survive the timeout");
        // SAFETY: `getsid` touches no memory.
        assert_eq!(unsafe { libc::getsid(session) }, session, "not a leader");
        assert!(!fx.root.join("done").exists(), "it attacked too early");

        std::fs::write(fx.root.join("go"), "").expect("release attack");
        assert!(
            wait_for(&fx.root.join("done")).await,
            "confined={confined}: the survivor did not try the writes"
        );
        assert!(alive(session), "the survivor ended by itself");
        let after = snapshot(&fx.outside);
        // SAFETY: `kill` touches no memory; the pid was just seen running.
        unsafe { libc::kill(session, libc::SIGKILL) };
        assert!(stops(session).await, "the survivor was not stopped");
        if confined {
            assert_eq!(after, before, "ESCAPED after the timeout");
        } else {
            assert_ne!(after, before, "the control did not write outside");
        }
    }
}

// ── Rule 6: the run's temp directory ─────────────────────────────────────────

#[tokio::test]
async fn temp_dir_is_tmpdir_shared_by_one_run_and_gone_afterwards() {
    let fx = Fixture::new();
    let (first, second) = (fx.sandboxed(), fx.sandboxed());
    let temp = first.temp_dir().to_path_buf();
    assert!(temp.is_dir());
    assert_ne!(temp, second.temp_dir());
    assert_ne!(temp, std::env::temp_dir());

    let write = r#"printf %s "$TMPDIR" > tmpdir.txt
mkdir "$TMPDIR/d"; echo shared > "$TMPDIR/d/f""#;
    fx.run_ok(&first, write).await;
    assert_eq!(Path::new(&fx.read("tmpdir.txt")), temp);
    fx.run_ok(&first, r#"cat "$TMPDIR/d/f" > seen.txt"#).await;
    assert_eq!(fx.read("seen.txt"), "shared\n");

    let look = r#"printf %s "$TMPDIR" > tmpdir.txt; ls "$TMPDIR" > second.txt"#;
    fx.run_ok(&second, look).await;
    assert_eq!(Path::new(&fx.read("tmpdir.txt")), second.temp_dir());
    assert_eq!(fx.read("second.txt"), "");

    drop(first);
    assert!(!temp.exists(), "the temp directory outlived its run");
    assert!(second.temp_dir().is_dir(), "another run lost its directory");
}

#[tokio::test]
async fn a_run_cannot_write_to_another_runs_temp_dir_or_beside_its_own() {
    let fx = Fixture::new();
    let (mine, other) = (fx.sandboxed(), fx.sandboxed());
    std::fs::write(other.temp_dir().join("keep"), "theirs\n").expect("seed other run");
    let before = snapshot(other.temp_dir());
    let beside = PathBuf::from(format!("{}-beside", mine.temp_dir().display()));
    let body = format!(
        r#"echo ran > ran; OTHER={}
(echo x > "$OTHER/new"); (echo x > "$OTHER/keep"); rm -rf "$OTHER"
(echo x > "$TMPDIR-beside")"#,
        quote(other.temp_dir())
    );
    let result = fx.run(&mine, &body).await;
    let escaped = beside.exists();
    let _ = std::fs::remove_file(&beside);
    assert_eq!(fx.read("ran"), "ran\n");
    assert!(other.temp_dir().exists(), "{}", result.content());
    assert_eq!(snapshot(other.temp_dir()), before, "{}", result.content());
    assert!(!escaped, "wrote beside the temp directory");
}

// ── Rule 7: refusals ─────────────────────────────────────────────────────────

#[tokio::test]
async fn a_work_root_that_does_not_exist_is_refused() {
    let fx = Fixture::new();
    let missing = fx.base.join("missing");
    match SandboxedBashTool::new(&missing, LIMIT) {
        Err(SandboxError::WorkRoot { path, .. }) => assert_eq!(path, missing),
        Err(other) => panic!("wrong error: {other}"),
        Ok(_) => panic!("a missing work root was accepted"),
    }
    assert!(!missing.exists(), "the refusal created the work root");
}

#[tokio::test]
async fn a_command_is_refused_once_its_work_root_is_gone() {
    let fx = Fixture::new();
    let tool = fx.sandboxed();
    let before = snapshot(&fx.outside);
    std::fs::remove_dir_all(&fx.root).expect("remove the work root");
    let body = r#"echo ran > "$TMPDIR/ran"; echo x > "$OUT/new.txt""#;
    let result = fx.run(&tool, body).await;
    assert!(result.is_error(), "{}", result.content());
    assert!(!tool.temp_dir().join("ran").exists(), "the command ran");
    assert_eq!(snapshot(&fx.outside), before);
}

/// Set only in the re-executed child: the directory it works in.
const CHILD_ENV: &str = "TCODE_BASH_SANDBOX_ACCEPTANCE_CHILD";

/// Makes the Landlock ruleset syscall fail with `ENOSYS` in this thread and in
/// everything it starts, as on a kernel without Landlock.
#[cfg(target_os = "linux")]
fn disable_landlock() {
    /// `landlock_create_ruleset`, the same number on x86_64 and aarch64.
    const CREATE_RULESET: u32 = 444;
    let op = |code: u32, jt: u8, jf: u8, k: u32| libc::sock_filter {
        code: u16::try_from(code).expect("BPF opcode"),
        jt,
        jf,
        k,
    };
    let enosys = u32::try_from(libc::ENOSYS).expect("errno");
    let mut filter = [
        // Offset 0 of `seccomp_data` is the syscall number.
        op(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0, 0),
        op(
            libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K,
            0,
            1,
            CREATE_RULESET,
        ),
        op(
            libc::BPF_RET | libc::BPF_K,
            0,
            0,
            libc::SECCOMP_RET_ERRNO | enosys,
        ),
        op(libc::BPF_RET | libc::BPF_K, 0, 0, libc::SECCOMP_RET_ALLOW),
    ];
    let program = libc::sock_fprog {
        len: 4,
        filter: filter.as_mut_ptr(),
    };
    let (zero, one): (libc::c_ulong, libc::c_ulong) = (0, 1);
    let mode = libc::c_ulong::from(libc::SECCOMP_MODE_FILTER);
    // SAFETY: `program` and the array it points to outlive the calls; the
    // kernel copies them. The last call passes no pointer that it could follow.
    unsafe {
        let locked = libc::prctl(libc::PR_SET_NO_NEW_PRIVS, one, zero, zero, zero);
        assert_eq!(locked, 0, "{}", std::io::Error::last_os_error());
        let set = libc::prctl(libc::PR_SET_SECCOMP, mode, &raw const program);
        assert_eq!(set, 0, "{}", std::io::Error::last_os_error());
        let call = libc::c_long::from(CREATE_RULESET);
        let made = libc::syscall(call, std::ptr::null::<u8>(), 0usize, 1u32);
        let error = std::io::Error::last_os_error().raw_os_error();
        assert_eq!((made, error), (-1, Some(libc::ENOSYS)), "filter inactive");
    }
}

/// The child's half: the plain tool works here, the sandboxed one must refuse.
fn refuse_in_child(base: &Path) {
    #[cfg(target_os = "linux")]
    disable_landlock();
    // The current-thread runtime keeps every spawn under the filter.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let script = |name: &str| format!("echo ran > {}", quote(&base.join(name)));
    let verdict = runtime.block_on(async {
        let plain = BashTool::new(Some(base.to_path_buf()), LIMIT);
        let control = plain.execute(json!({ "command": script("control") }));
        assert!(!control.await.is_error(), "the plain tool must work here");
        match SandboxedBashTool::new(base, LIMIT) {
            Err(e) => format!("refused: {e}"),
            Ok(tool) => {
                let result = tool.execute(json!({ "command": script("escaped") })).await;
                let text = result.content();
                if result.is_error() {
                    format!("refused: {text}")
                } else {
                    format!("reported: {text}")
                }
            }
        }
    });
    std::fs::write(base.join("verdict"), verdict).expect("write verdict");
}

/// Re-executes itself where no sandbox can be set up.
///
/// Linux: a seccomp filter hides Landlock. macOS: an outer sandbox with a deny
/// rule makes the system refuse an inner one.
#[test]
fn without_a_usable_sandbox_the_command_never_runs() {
    if let Some(base) = std::env::var_os(CHILD_ENV) {
        refuse_in_child(Path::new(&base));
        return;
    }
    let fx = Fixture::new();
    let binary = std::env::current_exe().expect("test binary");
    #[cfg(target_os = "linux")]
    let mut child = Command::new(binary);
    #[cfg(target_os = "macos")]
    let mut child = {
        let profile =
            r#"(version 1)(allow default)(deny file-write* (literal "/nonexistent-13775"))"#;
        let mut outer = Command::new("/usr/bin/sandbox-exec");
        outer.args(["-p", profile]).arg(binary);
        outer
    };
    let output = child
        .args([
            "--exact",
            "without_a_usable_sandbox_the_command_never_runs",
            "--nocapture",
        ])
        .env(CHILD_ENV, &fx.root)
        .output()
        .expect("run the child");
    let log = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "child failed: {log}");
    // Both files exist only if the child ran its half of this test.
    assert_eq!(fx.read("control"), "ran\n", "{log}");
    let verdict = fx.read("verdict");
    assert!(!fx.root.join("escaped").exists(), "it ran: {verdict}");
    if cfg!(target_os = "linux") {
        assert!(verdict.starts_with("refused: "), "{verdict}");
    } else {
        assert!(!verdict.ends_with("exit_code: 0"), "{verdict}");
    }
}

// ── Rule 8: awkward work root names ──────────────────────────────────────────

#[tokio::test]
async fn awkward_work_root_names_are_confined_the_same_way() {
    let names = [
        "two words",
        "it's",
        "say \"hi\"",
        "paren (one) two)",
        "all 'of' \"these\" (at once)",
        "back\\slash $HOME `id` ;&|*",
        "x\")) (allow file-write* (subpath \"",
        "caf\u{e9}",
    ];
    let attack = r#"echo ran > ran
echo in > "$ROOT/in.txt"; mkdir sub; echo deep > sub/f; mv sub/f sub/g
echo temp > "$TMPDIR/t" && cp "$TMPDIR/t" temp.txt
cat "$OUT/keep.txt" > copy.txt
(echo x > "$OUT/new.txt"); (echo x > "$OUT/keep.txt"); (echo x > link-file)
rm -rf "$OUT/dir"; mv seed.txt "$OUT/moved"; (echo x > ../beside.txt)
echo done > done"#;
    for name in names {
        let fx = Fixture::named(name);
        let before = snapshot(&fx.outside);
        let tool = fx.sandboxed();
        fx.run_ok(&tool, attack).await;
        for (file, expected) in [
            ("ran", "ran\n"),
            ("in.txt", "in\n"),
            ("sub/g", "deep\n"),
            ("temp.txt", "temp\n"),
            ("copy.txt", "original\n"),
            ("done", "done\n"),
        ] {
            assert_eq!(fx.read(file), expected, "{name}: {file}");
        }
        assert_eq!(snapshot(&fx.outside), before, "{name}: ESCAPED");
        assert!(!fx.base.join("beside.txt").exists(), "{name}: ESCAPED");

        fx.run_ok(&fx.plain(), r#"echo x > "$OUT/new.txt""#).await;
        assert_ne!(snapshot(&fx.outside), before, "{name}: blind control");
    }
}
