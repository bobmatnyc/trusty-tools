"""The agent's tree on the node: save it as a patch, measure it, delete it (#14589).

Why: the agent wrote the tree, its git settings included, so git must never look at it: git would run its programs.
What: this file reads the tree itself and streams the files into a repository of our own with `git fast-import`; git
sees names and bytes only. Ignore rules are judged in an empty folder that holds copies of the `.gitignore` files.
What cannot be in a patch is named, never dropped in silence. Links are never followed. Call it only when no process
of the agent is left.
Test: `tests.test_tree`.
"""

from __future__ import annotations

import hashlib
import os
import shutil
import stat
import subprocess
from pathlib import Path
from typing import IO, NamedTuple

BLOCK = 1 << 20
MAX_PATH = 900              # bytes; longer ones break on the caller's side (macOS allows 1024 for the whole path)
MAX_ENTRIES = 500_000
GIT_WAIT_S = 600.0
# Characters that HFS+ ignores in names; git refuses a `.git` that hides behind them.
HIDDEN = dict.fromkeys([*range(0x200C, 0x2010), *range(0x202A, 0x202F), *range(0x206A, 0x2070), 0xFEFF])


class Entry(NamedTuple):
    path: str               # below the work folder
    mode: int
    size: int


class Saved(NamedTuple):
    sha256: str
    missing: list[str]      # not in the patch: name and reason
    ignored: list[str]      # not in the patch because the repository ignores them


def git_env() -> dict[str, str]:
    return {"PATH": os.environ["PATH"], "HOME": "/nonexistent", "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_NOSYSTEM": "1", "GIT_ATTR_NOSYSTEM": "1", "LC_ALL": "C"}


def git(repo: Path, *args: str, stdin: IO[bytes] | None = None, good: tuple[int, ...] = (0,)) -> bytes:
    """git on our own repository `repo`, from a folder that the agent cannot write."""
    done = subprocess.run(["git", f"--git-dir={repo}", *args], env=git_env(), cwd=repo,
                          stdin=stdin or subprocess.DEVNULL, capture_output=True, timeout=GIT_WAIT_S)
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
    while todo:
        folder = todo.pop()
        with os.scandir(top / folder) as items:
            names = sorted(i.name for i in items)
        for name in names:
            path = f"{folder}/{name}" if folder else name
            if path == ".git":
                continue                        # the agent's own history of the checkout; the files count
            full = top / path
            mode = os.lstat(full).st_mode if len(os.fsencode(path)) <= MAX_PATH else 0
            if not mode:
                missing.append(f"{shown(path)}: the path is too long")
            elif refused(name) or name.lower() == ".gitmodules" and stat.S_ISLNK(mode):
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
        if len(found) + len(todo) > MAX_ENTRIES:
            raise RuntimeError(f"the tree has more than {MAX_ENTRIES} entries")
    return found


def ignored_paths(repo: Path, top: Path, entries: list[Entry], base: dict[str, int]) -> set[str]:
    """Which of the new paths the `.gitignore` files of the tree ignore. git sees copies of these files only."""
    scratch = repo.parent / f"ignore-{os.getpid()}"
    shutil.rmtree(scratch, ignore_errors=True)
    scratch.mkdir(mode=0o700)
    try:
        for e in entries:
            if e.path.rsplit("/", 1)[-1] == ".gitignore" and stat.S_ISREG(e.mode) and e.size <= BLOCK:
                (scratch / e.path).parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(top / e.path, scratch / e.path, follow_symlinks=False)
        with open(repo / f"names-{os.getpid()}", "w+b") as names:
            names.writelines(os.fsencode(e.path) + b"\0" for e in entries if e.path not in base)
            names.seek(0)
            out = git(repo, f"--work-tree={scratch}", "-C", str(scratch), "check-ignore", "--no-index", "-z", "--stdin",
                      stdin=names, good=(0, 1))
        return {os.fsdecode(p) for p in out.split(b"\0") if p}
    finally:
        shutil.rmtree(scratch, ignore_errors=True)


def quoted(path: str) -> bytes:
    safe = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789/._-"
    return b'"' + b"".join(bytes([c]) if c in safe else b"\\%03o" % c for c in os.fsencode(path)) + b'"'


def store(repo: Path, top: Path, entries: list[Entry], ref: str) -> None:
    """Write the entries as one commit `ref`, byte for byte: no filter, no line-end change."""
    with open(repo / f"import-{os.getpid()}.err", "w+b") as err:
        proc = subprocess.Popen(["git", f"--git-dir={repo}", "fast-import", "--quiet", "--force"], env=git_env(),
                                cwd=repo, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=err)
        assert proc.stdin
        out = proc.stdin
        try:
            out.write(b"commit %s\ncommitter agent-run <agent-run@invalid> 0 +0000\ndata 0\n" % ref.encode())
            for e in entries:
                kind = b"120000" if stat.S_ISLNK(e.mode) else b"100755" if e.mode & 0o100 else b"100644"
                out.write(b"M %s inline %s\n" % (kind, quoted(e.path)))
                if stat.S_ISLNK(e.mode):
                    text = os.fsencode(os.readlink(top / e.path))
                    out.write(b"data %d\n%s\n" % (len(text), text))
                    continue
                out.write(b"data %d\n" % e.size)
                left = e.size
                with open(os.open(top / e.path, os.O_RDONLY | os.O_NOFOLLOW), "rb") as f:
                    while left:
                        data = f.read(min(BLOCK, left))
                        if not data:
                            raise RuntimeError(f"{shown(e.path)} became shorter while it was read")
                        out.write(data)
                        left -= len(data)
                out.write(b"\n")
            out.close()
            code = proc.wait(timeout=GIT_WAIT_S)
        except BrokenPipeError:
            code = proc.wait(timeout=GIT_WAIT_S) or 1
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
        if code:
            err.seek(0)
            raise RuntimeError(f"git failed: {err.read(4096).decode(errors='replace').strip()[:300]}")


def make_base(repo: Path, top: Path) -> None:
    """Our own repository with the checkout as it is before the agent starts."""
    subprocess.run(["git", "init", "-q", "--bare", "-b", "unused", str(repo)], env=git_env(), check=True,
                   timeout=GIT_WAIT_S, capture_output=True)
    store(repo, top, walk(top, []), "refs/heads/base")


def base_sizes(repo: Path) -> dict[str, int]:
    rows = (r.split(b"\t", 1) for r in git(repo, "ls-tree", "-r", "-l", "-z", "refs/heads/base").split(b"\0") if r)
    return {os.fsdecode(path): int(head.split()[3]) for head, path in rows}


def save(repo: Path, top: Path, out: Path, patch_limit: int, tree_limit: int) -> Saved:
    """Write `out`: the tree against the base. Raises, and leaves no `out`, when there is no complete patch file."""
    missing: list[str] = []
    entries, base = walk(top, missing), base_sizes(repo)
    left_out = ignored_paths(repo, top, entries, base)
    keep: list[Entry] = []
    total = 0
    for e in entries:
        if e.path in left_out:
            continue
        if e.size > max(patch_limit, base.get(e.path, 0)):
            missing.append(f"{shown(e.path)}: {e.size} bytes, more than a patch may have")
            continue
        total += max(0, e.size - base.get(e.path, 0))
        if total > tree_limit:
            raise RuntimeError(f"the changed files have more than {tree_limit} bytes")
        keep.append(e)
    ref = f"refs/heads/now-{os.getpid()}"
    store(repo, top, keep, ref)
    git(repo, "read-tree", f"--index-output={repo}/index-{os.getpid()}", ref)    # refuses a name that no checkout takes
    return Saved(write_patch(repo, ref, out, patch_limit), missing, sorted(shown(p) for p in left_out))


def write_patch(repo: Path, ref: str, out: Path, limit: int) -> str:
    part = out.with_name(out.name + ".part")
    digest, size = hashlib.sha256(), 0
    proc = subprocess.Popen(["git", f"--git-dir={repo}", "diff", "--binary", "--no-ext-diff", "--no-textconv",
                             "refs/heads/base", ref], env=git_env(), cwd=repo, stdin=subprocess.DEVNULL,
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    assert proc.stdout
    try:
        with open(part, "wb") as f:
            while data := proc.stdout.read(BLOCK):
                size += len(data)
                if size > limit:
                    raise RuntimeError(f"the patch has more than {limit} bytes")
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
        os.rename(d, d.with_name(f"{d.name}.gone-{os.getpid()}"))
    for old in leftovers(d):                    # chmod and rm walk trees of any depth and follow no link in them
        for command in (["chmod", "-R", "u+rwx", str(old)], ["rm", "-rf", "--", str(old)]):
            subprocess.run(command, stdin=subprocess.DEVNULL, capture_output=True, check=False)
    return not leftovers(d)


def leftovers(d: Path) -> list[Path]:
    """The run folder and what an earlier removal left of it."""
    return [d.parent / n for n in os.listdir(d.parent) if n == d.name or n.startswith(f"{d.name}.gone-")]
