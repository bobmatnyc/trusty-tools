"""The agent's tree on the node: save it as a patch, measure it, delete it (#14589).

Why: the agent wrote the tree, its git settings included, so git must never look at it: git would run its programs.
What: this file reads the tree itself and streams the files into a repository of our own with `git fast-import`; git
sees names and bytes only. In a save, names go to `git update-index` alone, and the index it makes is what is saved:
a name that git refuses is left out of it and named, so it cannot stop the rest. Ignore rules are judged in an empty
folder that holds copies of the `.gitignore` files.
What cannot be in a patch is named, never dropped in silence. Links are never followed. Call it only when no process
of the agent is left. All that a save writes lies in `save/` (removed at its end) and in the patch; `Budget` limits it.
Test: `tests.test_hostile.TreeTest`.
"""

from __future__ import annotations

import contextlib
import hashlib
import os
import shutil
import stat
import subprocess
import time
from collections.abc import Callable
from pathlib import Path
from typing import IO, NamedTuple

BLOCK = 1 << 20
MAX_PATH = 900              # bytes; longer ones break on the caller's side (macOS allows 1024 for the whole path)
MAX_ENTRIES = 500_000       # files, links and folders
MAX_NAMES = 64 << 20        # bytes of all their paths together
IGNORE_LIMIT = 16 << 20     # disk space for the copies of `.gitignore` files
TREE_FACTOR = 4             # changed files may have this many times the bytes of the patch limit
PER_ENTRY = 160             # bytes per path in git's index, pack index and refused list, beside the name (twice)
DISK_BLOCK = 4096
GIT_WAIT_S = 600.0
# Characters that HFS+ ignores in names; git refuses a `.git` that hides behind them.
HIDDEN = dict.fromkeys([*range(0x200C, 0x2010), *range(0x202A, 0x202F), *range(0x206A, 0x2070), 0xFEFF])


class Entry(NamedTuple):
    path: str               # below the work folder
    mode: int
    size: int


class Budget(NamedTuple):
    """What a save may write: TREE_FACTOR + 1 patch limits (changed files, patch) and at most 256 MiB for the rest:
    IGNORE_LIMIT + 2 * MAX_NAMES + PER_ENTRY * MAX_ENTRIES + 1 MiB."""

    patch_limit: int
    disk_free: int

    def check(self, where: Path, planned: int = 0) -> None:
        """Raise if the disk would have less than `disk_free` after `planned` bytes more."""
        disk = os.statvfs(where)
        if disk.f_bavail * disk.f_frsize - planned < self.disk_free:
            raise RuntimeError(f"saving may take {planned} bytes, and the node's disk must keep {self.disk_free} free")


class Saved(NamedTuple):
    sha256: str
    missing: list[str]      # not in the patch: name and reason
    ignored: list[str]      # not in the patch because the repository ignores them


def git_env() -> dict[str, str]:
    return {"PATH": os.environ["PATH"], "HOME": "/nonexistent", "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_NOSYSTEM": "1", "GIT_ATTR_NOSYSTEM": "1", "LC_ALL": "C"}


def git(repo: Path, *args: str, stdin: bytes = b"", good: tuple[int, ...] = (0,), index: Path | None = None) -> bytes:
    """git on our own repository `repo`, from a folder that the agent cannot write."""
    env = git_env() | ({"GIT_INDEX_FILE": str(index)} if index else {})
    done = subprocess.run(["git", f"--git-dir={repo}", *args], env=env, cwd=repo, input=stdin,
                          capture_output=True, timeout=GIT_WAIT_S)
    if done.returncode not in good:
        raise RuntimeError(f"git failed: {done.stderr.decode(errors='replace').strip()[-300:]}")
    return done.stdout


def shown(path: str) -> str:
    """The name as plain text, whatever bytes it holds."""
    return os.fsencode(path).decode("utf-8", "backslashreplace")[-300:]


def refused(name: str) -> bool:
    """A name that git takes for its own folder on some system; one of them would make the whole patch unusable."""
    for part in name.translate(HIDDEN).lower().split("\\"):
        if part.startswith("git~") and part[4:].strip(" .").isdigit():
            return True
        if part.startswith(".git") and (not part[4:].strip(" .") or part[4:].strip(" .").startswith(":")):
            return True
    return False


def walk(top: Path, missing: list[str]) -> list[Entry]:
    """Every file and link below `top`. Closed folders and files are opened for us first."""
    info = os.lstat(top)
    if not stat.S_ISDIR(info.st_mode):
        raise RuntimeError("the agent replaced its work folder by a link or a file")
    os.chmod(top, 0o700)
    found: list[Entry] = []
    todo = [""]
    count = size = 0
    while todo:
        folder = todo.pop()
        with os.scandir(top / folder) as items:
            names = []
            for item in items:
                names.append(item.name)
                count, size = count + 1, size + len(os.fsencode(folder)) + len(os.fsencode(item.name)) + 1
                if count > MAX_ENTRIES or size > MAX_NAMES:
                    raise RuntimeError(f"the tree has more than {MAX_ENTRIES} entries or too long names")
        names.sort()
        for name in names:
            path = f"{folder}/{name}" if folder else name
            if path == ".git":
                continue                        # the agent's own history of the checkout; the files count
            full = top / path
            mode = os.lstat(full).st_mode if len(os.fsencode(path)) <= MAX_PATH else 0
            if not mode:
                missing.append(f"{shown(path)}: the path is too long")
            elif refused(name):
                missing.append(f"{shown(path)}: git refuses this name")
            elif stat.S_ISDIR(mode):
                os.chmod(full, 0o700)
                todo.append(path)
            elif stat.S_ISREG(mode) or stat.S_ISLNK(mode):
                if stat.S_ISREG(mode) and not mode & 0o400:
                    os.chmod(full, stat.S_IMODE(mode) | 0o400)
                found.append(Entry(path, mode, os.lstat(full).st_size))
            else:
                missing.append(f"{shown(path)}: not a file, a folder or a link")
    return found


def rules_to_copy(entries: list[Entry], missing: list[str]) -> tuple[list[str], int]:
    """The `.gitignore` files that are judged, and the disk space of their copies with the folders above them."""
    chosen: list[str] = []
    folders, used = {""}, 0
    for e in sorted(entries, key=lambda e: (e.path.count("/"), e.path)):
        if e.path.rsplit("/", 1)[-1] != ".gitignore" or not stat.S_ISREG(e.mode):
            continue
        parts = e.path.split("/")[:-1]
        new = {"/".join(parts[:i + 1]) for i in range(len(parts))} - folders
        cost = (len(new) + e.size // DISK_BLOCK + 1) * DISK_BLOCK
        if e.size > BLOCK or used + cost > IGNORE_LIMIT:
            missing.append(f"{shown(e.path)}: its ignore rules were not applied")
            continue
        folders |= new
        used += cost
        chosen.append(e.path)
    return chosen, used


def ignored_paths(save_dir: Path, top: Path, rules: list[str], new: list[str],
                  check: Callable[[], None]) -> set[str]:
    """Which of the new paths the `.gitignore` files `rules` ignore. git sees copies of these files only."""
    scratch = save_dir / "ignore"
    scratch.mkdir()
    for path in rules:
        check()
        (scratch / path).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(top / path, scratch / path, follow_symlinks=False)
    out = git(save_dir / "git", f"--work-tree={scratch}", "-C", str(scratch), "check-ignore", "--no-index", "-z", "--stdin",
              stdin=b"".join(b"./" + os.fsencode(p) + b"\0" for p in new), good=(0, 1))     # a leading `:` is magic
    return {os.fsdecode(p[2:]) for p in out.split(b"\0") if p}


def quoted(path: str) -> bytes:
    safe = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789/._-"
    return b'"' + b"".join(bytes([c]) if c in safe else b"\\%03o" % c for c in os.fsencode(path)) + b'"'


def blob_id(path: Path, size: int) -> str:
    """git's id of the file's bytes."""
    digest = hashlib.sha1(b"blob %d\0" % size, usedforsecurity=False)
    with open(os.open(path, os.O_RDONLY | os.O_NOFOLLOW), "rb") as f:
        while data := f.read(BLOCK):
            digest.update(data)
    return digest.hexdigest()


def finish_git(proc: subprocess.Popen[bytes], err: IO[bytes], check: Callable[[], None]) -> None:
    """Wait for a git that writes. `check` runs all the time, so git is stopped by it also after its last input."""
    limit = time.monotonic() + GIT_WAIT_S
    while (code := proc.poll()) is None:
        check()
        if time.monotonic() >= limit:
            raise RuntimeError("git took too long")
        time.sleep(0.01)
    if code:
        err.seek(max(0, err.seek(0, os.SEEK_END) - 4096))       # names that git left out may stand before the error
        raise RuntimeError(f"git failed: {err.read().decode(errors='replace').strip()[-300:]}")


def feed_git(repo: Path, args: list[str], write: Callable[[IO[bytes]], None], check: Callable[[], None],
             index: Path | None = None) -> None:
    """Run a git that writes, with what `write` gives as its input. `check` may stop it at any time."""
    env = git_env() | ({"GIT_INDEX_FILE": str(index)} if index else {})
    with open(repo / f"import-{os.getpid()}.err", "w+b") as err:
        proc = subprocess.Popen(["git", f"--git-dir={repo}", *args], env=env, cwd=repo, stdin=subprocess.PIPE,
                                stdout=subprocess.DEVNULL, stderr=err)
        assert proc.stdin
        out = proc.stdin
        try:
            write(out)
            out.close()
            finish_git(proc, err, check)
        except BrokenPipeError:
            finish_git(proc, err, check)        # says why git ended
            raise RuntimeError("git ended before it had read everything") from None
        finally:
            proc.kill()
            proc.wait()
            with contextlib.suppress(OSError):
                out.close()


def store(repo: Path, top: Path, entries: list[Entry], ref: str | None, check: Callable[[], None]) -> dict[str, str]:
    """Write the bytes of the entries, unchanged: no filter, no line-end change. Returns git's id of each. With `ref`
    also a commit with their names; without it git sees no name here. `check` may stop it before each block. git writes
    a file of over 1 MiB while it reads it (bigFileThreshold), so not much is on its way to the disk behind the check."""
    ids: dict[str, str] = {}

    def write(out: IO[bytes]) -> None:
        if ref:
            out.write(b"commit %s\ncommitter agent-run <agent-run@invalid> 0 +0000\ndata 0\n" % ref.encode())
        for e in entries:
            out.write(b"M %s inline %s\n" % (git_mode(e), quoted(e.path)) if ref else b"blob\n")
            if stat.S_ISLNK(e.mode):
                text = os.fsencode(os.readlink(top / e.path))
                out.write(b"data %d\n%s\n" % (len(text), text))
                ids[e.path] = hashlib.sha1(b"blob %d\0%s" % (len(text), text), usedforsecurity=False).hexdigest()
                continue
            out.write(b"data %d\n" % e.size)
            digest, left = hashlib.sha1(b"blob %d\0" % e.size, usedforsecurity=False), e.size
            with open(os.open(top / e.path, os.O_RDONLY | os.O_NOFOLLOW), "rb") as f:
                while left:
                    check()
                    data = f.read(min(BLOCK, left))
                    if not data:
                        raise RuntimeError(f"{shown(e.path)} became shorter while it was read")
                    out.write(data)
                    digest.update(data)
                    left -= len(data)
            out.write(b"\n")
            ids[e.path] = digest.hexdigest()
    feed_git(repo, ["-c", "fastimport.unpackLimit=0", "-c", "core.bigFileThreshold=1m", "fast-import", "--quiet",
                    "--force"], write, check)
    return ids


def make_index(repo: Path, index: Path, entries: list[Entry], ids: dict[str, str],
               check: Callable[[], None]) -> set[str]:
    """Write the names into `index`, which is the tree that is saved. Returns the names that are in it: git leaves out
    each one that it refuses (for a link also the forms of `.gitmodules`) and goes on. One git for any number."""
    rows = sorted((os.fsencode(e.path), git_mode(e), ids[e.path].encode()) for e in entries)    # sorted is fast for git

    def write(out: IO[bytes]) -> None:
        out.writelines(b"%s %s\t%s\0" % (mode, blob, path) for path, mode, blob in rows)
    # Both protections: the caller's machine may have either file system.
    feed_git(repo, ["-c", "core.protectHFS=true", "-c", "core.protectNTFS=true", "update-index", "-z", "--index-info"],
             write, check, index)
    return {os.fsdecode(n) for n in git(repo, "ls-files", "--cached", "-z", index=index).split(b"\0") if n}


def git_mode(e: Entry) -> bytes:
    return b"120000" if stat.S_ISLNK(e.mode) else b"100755" if e.mode & 0o100 else b"100644"


def make_repo(repo: Path) -> None:
    subprocess.run(["git", "init", "-q", "--bare", "--template=", "-b", "unused", str(repo)], env=git_env(),
                   check=True, timeout=GIT_WAIT_S, capture_output=True)


def make_base(repo: Path, top: Path) -> None:
    """Our own repository with the checkout as it is before the agent starts."""
    make_repo(repo)
    store(repo, top, walk(top, []), "refs/heads/base", lambda: None)


def base_files(repo: Path) -> dict[str, tuple[int, str]]:
    """Size and id of each file of the base."""
    rows = (r.split(b"\t", 1) for r in git(repo, "ls-tree", "-r", "-l", "-z", "refs/heads/base").split(b"\0") if r)
    return {os.fsdecode(path): (int(head.split()[3]), head.split()[2].decode()) for head, path in rows}


def save(repo: Path, top: Path, out: Path, budget: Budget) -> Saved:
    """Write `out`: the tree against the base in `repo`, which stays as it is. Raises, and leaves no `out`, when there
    is no complete patch file. A save that was cut left `save/`; it is removed first, so two never add up."""
    save_dir = repo.parent / "save"
    shutil.rmtree(save_dir, ignore_errors=True)
    out.with_name(out.name + ".part").unlink(missing_ok=True)
    try:
        return save_in(save_dir, repo, top, out, budget)
    finally:
        shutil.rmtree(save_dir, ignore_errors=True)


def lists_size(entries: list[Entry]) -> int:
    """The most that git's index, pack index and its list of refused names take for these paths."""
    return 2 * sum(len(os.fsencode(e.path)) for e in entries) + PER_ENTRY * len(entries) + BLOCK


def save_in(save_dir: Path, base_repo: Path, top: Path, out: Path, budget: Budget) -> Saved:
    missing: list[str] = []
    entries, base = walk(top, missing), base_files(base_repo)
    rules, copies = rules_to_copy(entries, missing)
    fixed = copies + lists_size(entries)
    budget.check(base_repo, fixed)
    save_dir.mkdir(mode=0o700)
    repo = save_dir / "git"
    make_repo(repo)
    (repo / "objects/info").mkdir(exist_ok=True)
    (repo / "objects/info/alternates").write_text(f"{base_repo}/objects\n")
    def check() -> None:
        budget.check(base_repo)
    left_out = ignored_paths(save_dir, top, rules, [e.path for e in entries if e.path not in base], check)
    keep: list[Entry] = []
    same: dict[str, str] = {}
    changed = 0
    for e in entries:
        if e.path in left_out:
            continue
        size, known = base.get(e.path, (0, ""))
        if stat.S_ISREG(e.mode) and known and e.size == size and blob_id(top / e.path, size) == known:
            same[e.path] = known
        elif e.size > max(budget.patch_limit, size):
            missing.append(f"{shown(e.path)}: {e.size} bytes, more than a patch may have")
            continue
        else:
            changed += e.size
            if changed > TREE_FACTOR * budget.patch_limit:
                raise RuntimeError(f"the changed files have more than {TREE_FACTOR * budget.patch_limit} bytes")
        keep.append(e)
    budget.check(base_repo, fixed + changed + budget.patch_limit)
    ids = same | store(repo, top, [e for e in keep if e.path not in same], None, check)
    index = save_dir / "index"
    taken = make_index(repo, index, keep, ids, check)
    missing += [f"{shown(e.path)}: git refuses this name" for e in keep if e.path not in taken]
    old = git(base_repo, "rev-parse", "refs/heads/base").decode().strip()
    return Saved(write_patch(repo, old, index, out, budget), missing, sorted(shown(p) for p in left_out))


def write_patch(repo: Path, old: str, index: Path, out: Path, budget: Budget) -> str:
    limit = budget.patch_limit
    part = out.with_name(out.name + ".part")
    digest, size = hashlib.sha256(), 0
    proc = subprocess.Popen(["git", f"--git-dir={repo}", "diff", "--cached", "--binary", "--no-ext-diff",
                             "--no-textconv", old], env=git_env() | {"GIT_INDEX_FILE": str(index)},
                            cwd=repo, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    assert proc.stdout
    try:
        with open(part, "wb") as f:
            while data := proc.stdout.read(BLOCK):
                size += len(data)
                if size > limit:
                    raise RuntimeError(f"the patch has more than {limit} bytes")
                budget.check(out.parent)
                digest.update(data)
                f.write(data)
        if proc.wait(timeout=GIT_WAIT_S):
            raise RuntimeError("git diff failed")
        os.replace(part, out)
    finally:
        proc.kill()
        proc.wait()
        proc.stdout.close()
        part.unlink(missing_ok=True)
    return digest.hexdigest()


def delete(d: Path) -> bool:
    """Rename first, so that nobody takes a half-deleted folder for a run; then remove. True: seen to be gone."""
    if d.is_dir() and not d.is_symlink():
        with contextlib.suppress(OSError):      # on a full disk even a rename can fail; then remove it as it is
            os.rename(d, d.with_name(f"{d.name}.gone-{os.getpid()}"))
    for old in leftovers(d):
        remove(old)
    return not leftovers(d)


def remove(path: Path) -> None:
    """chmod and rm walk trees of any depth and follow no link in them."""
    for command in (["chmod", "-R", "u+rwx", str(path)], ["rm", "-rf", "--", str(path)]):
        subprocess.run(command, stdin=subprocess.DEVNULL, capture_output=True, check=False)


def leftovers(d: Path) -> list[Path]:
    """The run folder and what an earlier removal left of it."""
    return [d.parent / n for n in os.listdir(d.parent) if n == d.name or n.startswith(f"{d.name}.gone-")]
