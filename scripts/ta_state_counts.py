"""ta_state_counts.py - the counting half of scripts/ta-state-copy.py (#14729, #14732).

Why: a copy or a restore is checked against `ta backup snapshot`'s counts.json, so
the dry run must count the same stores in the same shape, and refuse what it cannot
count rather than report 0.
What: per assistant home, plan records by `kind` in stores/plans.jsonl, files and
bytes in stores/threads, per other stores entry and outside stores; per ta data dir
entry (DATA_ENTRIES), the snapshot's count_data_entry shape: {"present": false},
rows per table for a SQLite file, else files and bytes, with the snapshot's
never-copy names (DATA_NEVER_COPY) left out; for the gateway, rows per table of
devices.sqlite3, owner-token presence and permission bits (os.stat only, never
opened), runtime and other files.
Fail closed: presence comes from lstat or open, never exists()/is_dir(). A
permission error, a symlink met anywhere in the walk, a socket, FIFO or device
file, or a wrong file type at an expected path (plans.jsonl not a regular file,
stores, threads or runtime not a directory) is exit 4 with one line naming the
walked entry, never a thread file.
SQLite: no -wal or -shm is ever created or changed. A rollback-journal database is
read `?mode=ro` under SQLite's shared lock; a WAL one (or one with a -wal or -shm) is
read `?mode=ro&immutable=1`, refused (exit 5) when its -wal or -journal is non-empty
or a file changes during the read. The only SELECTs are TABLES_SQL and
`SELECT COUNT(*) FROM "<t>"`.
From plans.jsonl only `kind` leaves, as a count; an unsafe kind (KIND_SAFE) counts as
"other", a line that does not parse as "bad", and neither is kept. Every `*.lock`
file met and plans.jsonl are probed with a shared non-blocking flock.
ta-state-copy.py loads this file by path, so it works under `python3 -I`.
Test: scripts/tests/test_ta_state_copy.py.
"""
from __future__ import annotations

import errno
import fcntl
import fnmatch
import json
import os
import re
import sqlite3
import stat
from pathlib import Path

EXIT_OK, EXIT_MISMATCH, EXIT_USAGE, EXIT_MISSING, EXIT_UNREADABLE, EXIT_LOCKED = 0, 1, 2, 3, 4, 5
FORMAT_VERSION = 1
SQLITE_TIMEOUT_S = 1.0
KIND_SAFE = re.compile(r"[A-Za-z0-9_.-]{1,40}")
TABLES_SQL = "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name"
SQLITE_MAGIC = b"SQLite format 3\x00"
NO_PLANS = {"present": False, "records": 0, "by_kind": {}, "bad": 0}

# Matched case-insensitively against a file or directory basename.
EXCLUDE = (
    {"rule": "chat-export", "patterns": ["Izzie chat *.md", "Dot chat *.md"],
     "reason": "Dot or Izzie chat export; not copied, and ~/Downloads is never scanned"},
    {"rule": "secure-enclave", "patterns": ["identity.sealed", "mac-unlock.sealed", "*.sealed"],
     "reason": "Secure Enclave sealed file: must be re-made on the target, not copied"},
    {"rule": "keychain", "patterns": ["*.keychain", "*.keychain-db"],
     "reason": "Keychain: items stay in the keychain and are re-made on the target, not copied"},
    {"rule": "lock", "patterns": ["*.lock"],
     "reason": "advisory lock file: probed for a holder, re-created by its writer, not copied"},
)
# The ta data dir entries `ta backup snapshot` copies and counts (backup/mod.rs DATA_ENTRIES).
DATA_ENTRIES = ("private-profiles", "okf-index-state", "telegram/channels.sqlite")
# backup/exclude.rs NEVER_COPY: case-insensitive; a pattern with "/" matches "<parent>/<name>".
DATA_NEVER_COPY = (
    ("owner-token", ("owner-token",)), ("secure-enclave", ("*.sealed",)),
    ("keychain", ("*.keychain", "*.keychain-db", "*.p12", "*.pfx")),
    ("credentials-dir", (".aws", ".gworkspace-mcp", ".config/gcloud", ".gcloud")),
    ("chat-token", ("*slack*token*", "*telegram*token*", "*bot*token*", "*_token", "*-token", "*.token",
                    "token.json", "tokens.json", ".env*")),
    ("lock", ("*.lock",)), ("search-index", (".trusty-search",)),
    ("chat-export", ("izzie chat *.md", "dot chat *.md")), ("in-flight", ("*.tmp", ".tmp*")),
    ("sqlite-sidecar", ("*-wal", "*-shm", "*-journal")),
)


class Refusal(Exception):
    """A run that must not report success: `code` is the exit code."""

    def __init__(self, code: int, message: str) -> None:
        super().__init__(message)
        self.code = code


def excluded_rule(name: str, parent: str = "") -> str | None:
    """The EXCLUDE rule a basename matches, or None."""
    lowered = name.lower()
    for rule in EXCLUDE:
        if any(fnmatch.fnmatchcase(lowered, p.lower()) for p in rule["patterns"]):
            return rule["rule"]
    return None


def never_copy_rule(name: str, parent: str = "") -> str | None:
    """The DATA_NEVER_COPY rule `name` (in a folder named `parent`) falls under, or None."""
    lowered, qualified = name.lower(), f"{parent.lower()}/{name.lower()}"
    for rule, patterns in DATA_NEVER_COPY:
        if any(fnmatch.fnmatchcase(qualified if "/" in p else lowered, p) for p in patterns):
            return rule
    return None


def probe_lock(path: Path, label: Path) -> None:
    """Fail with EXIT_LOCKED when another open file holds `path`'s flock; errors name `label`."""
    fd = _open_ro(path, label)
    try:
        _shared_lock(fd, label)
    finally:
        os.close(fd)  # releases the shared lock


def _open_ro(path: Path, label: Path) -> int:
    """Open without following a link or blocking on a FIFO; a link or any error is refused."""
    try:
        return os.open(str(path), os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | getattr(os, "O_CLOEXEC", 0))
    except OSError as err:
        if err.errno == errno.ELOOP:
            raise Refusal(EXIT_UNREADABLE, _link(label))
        raise Refusal(EXIT_UNREADABLE, f"unreadable store: {label}: {err.strerror}")


def _link(path: Path, inside: bool = False) -> str:
    return (f"unsupported store: {path} {'holds' if inside else 'is'} a symbolic link; "
            "a copy carries the link, not its data")


def _lstat(path: Path) -> os.stat_result | None:
    """lstat, or None when nothing is there; a symlink or any other lstat error is refused."""
    try:
        st = os.lstat(str(path))
    except FileNotFoundError:
        return None
    except OSError as err:
        raise Refusal(EXIT_UNREADABLE, f"unreadable store: {path}: {err.strerror}")
    if stat.S_ISLNK(st.st_mode):
        raise Refusal(EXIT_UNREADABLE, _link(path))
    return st


def _kind(path: Path) -> str | None:
    """By _lstat: "dir", "file" (a regular file), "special", or None when absent."""
    st = _lstat(path)
    if st is None:
        return None
    return "dir" if stat.S_ISDIR(st.st_mode) else "file" if stat.S_ISREG(st.st_mode) else "special"


def _expect(path: Path, want: str) -> bool:
    """Whether `path` is there; there but not of kind `want` is refused (exit 4)."""
    kind = _kind(path)
    if kind is not None and kind != want:
        raise Refusal(EXIT_UNREADABLE, f"unsupported store: {path} is not a "
                                       f"{'directory' if want == 'dir' else 'regular file'}")
    return kind is not None


def _shared_lock(fd: int, path: Path) -> None:
    """Take a shared non-blocking flock on `fd`; closing `fd` releases it."""
    try:
        fcntl.flock(fd, fcntl.LOCK_SH | fcntl.LOCK_NB)
    except OSError as err:
        if err.errno in (errno.EWOULDBLOCK, errno.EAGAIN):
            raise Refusal(EXIT_LOCKED, f"lock held: {path}; stop its writer and re-run")
        raise Refusal(EXIT_UNREADABLE, f"unreadable store: {path}: {err.strerror}")


class Walker:
    """Counts files and bytes under a tree; tallies excluded names; probes locks.

    `rule` picks the excluded names (excluded_rule, or never_copy_rule for the data
    dir, which also refuses a SQLite file with a non-empty -wal). An error names the
    walked entry, never a file inside it, so no thread file name reaches any output.
    """

    def __init__(self, rule=excluded_rule) -> None:
        self.rule = rule
        self.excluded = {r["rule"]: 0 for r in EXCLUDE} if rule is excluded_rule else {}
        self._label = Path()

    def entry(self, path: Path) -> dict:
        """{files, bytes} for one file or a whole directory tree (lstat only)."""
        totals = {"files": 0, "bytes": 0}
        self._label = path
        st = _lstat(path)
        if st is None:
            raise Refusal(EXIT_UNREADABLE, f"unreadable store: {path}: it went away during the walk")
        if stat.S_ISDIR(st.st_mode) and self._skip(path.name, path.parent.name, None) is None:
            self._tree(path, totals)
        elif not stat.S_ISDIR(st.st_mode):
            self._file(path, st, totals)
        return totals

    def _skip(self, name: str, parent: str, path: Path | None) -> str | None:
        rule = self.rule(name, parent)
        if rule is not None:
            self.excluded[rule] = self.excluded.get(rule, 0) + 1
            if rule == "lock" and path is not None:
                probe_lock(path, self._label)
        return rule

    def _file(self, path: Path, st: os.stat_result, totals: dict) -> None:
        if stat.S_ISLNK(st.st_mode):
            raise Refusal(EXIT_UNREADABLE, _link(self._label, inside=path != self._label))
        if not stat.S_ISREG(st.st_mode):
            raise Refusal(EXIT_UNREADABLE, f"unsupported store: {self._label} holds a socket, FIFO or device file")
        if self._skip(path.name, path.parent.name, path) is not None:
            return
        if self.rule is never_copy_rule:
            wal = _lstat(Path(str(path) + "-wal"))
            if wal is not None and wal.st_size > 0 and _read_header(path).startswith(SQLITE_MAGIC):
                raise Refusal(EXIT_LOCKED, f"lock held: {self._label} holds a SQLite database with "
                                           "writes not yet checkpointed; stop its writer and re-run")
        totals["files"] += 1
        totals["bytes"] += st.st_size

    def _tree(self, root: Path, totals: dict) -> None:
        def fail(err: OSError) -> None:
            raise Refusal(EXIT_UNREADABLE, f"unreadable store: {root}: {err.strerror}")

        for here, dirs, files in os.walk(str(root), onerror=fail):
            kept = []
            for name in sorted(dirs + files):
                path = Path(here) / name
                try:
                    st = os.lstat(str(path))
                except OSError as err:
                    raise Refusal(EXIT_UNREADABLE, f"unreadable store: {root}: {err.strerror}")
                if not stat.S_ISDIR(st.st_mode):
                    self._file(path, st, totals)  # #14732: a link to a folder is listed in dirs
                elif self._skip(name, Path(here).name, None) is None:
                    kept.append(name)
            dirs[:] = kept


def count_plans(path: Path) -> dict:
    """Plan records by `kind`, read under a shared flock; see the module docstring."""
    try:  # #14732: open first; only "no such entry" means absent
        fd = os.open(str(path), os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | getattr(os, "O_CLOEXEC", 0))
    except FileNotFoundError:
        return dict(NO_PLANS)
    except OSError:
        fd = _open_ro(path, path)  # raises the link or unreadable refusal
    result = {"present": True, "records": 0, "by_kind": {}, "bad": 0}
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise Refusal(EXIT_UNREADABLE, f"unsupported store: {path} is not a regular file")
        _shared_lock(fd, path)
        stream = os.fdopen(fd, "rb")
    except BaseException:
        os.close(fd)
        raise
    try:
        with stream:  # closing the stream releases the lock
            for raw in stream:
                if not raw.strip():
                    continue
                kind = _kind_of(raw)
                if kind is None:
                    result["bad"] += 1
                    continue
                result["records"] += 1
                result["by_kind"][kind] = result["by_kind"].get(kind, 0) + 1
    except OSError as err:
        raise Refusal(EXIT_UNREADABLE, f"unreadable store: {path}: {err.strerror}")
    result["by_kind"] = dict(sorted(result["by_kind"].items()))
    return result


def _kind_of(raw: bytes) -> str | None:
    try:
        record = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        return None
    if not isinstance(record, dict) or not isinstance(record.get("kind"), str):
        return None
    kind = record["kind"]
    return kind if KIND_SAFE.fullmatch(kind) else "other"


def count_home(home: Path, walker: Walker) -> dict:
    """One assistant home: plans, threads, other stores, files outside stores."""
    stores = home / "stores"
    present = _expect(stores, "dir")
    result = {"stores_present": present, "plans": count_plans(stores / "plans.jsonl") if present else dict(NO_PLANS),
              "threads": {"present": present and _expect(stores / "threads", "dir"), "files": 0, "bytes": 0},
              "stores": {}, "home_files": {"files": 0, "bytes": 0}}
    for entry in _listdir(home):
        if entry.name == "stores" and present:
            continue
        _add(result["home_files"], walker, entry)
    if not present:
        return result
    for entry in _listdir(stores):
        if entry.name == "plans.jsonl":
            continue
        if entry.name == "threads":
            result["threads"].update(walker.entry(entry))
        elif excluded_rule(entry.name) is not None:
            walker.entry(entry)  # tallies the exclusion and probes a lock
        else:
            result["stores"][entry.name] = walker.entry(entry)
    return result


def count_data_dir(data_dir: Path) -> tuple:
    """(the snapshot's `data_dir` section, one count per DATA_ENTRIES entry; never-copy tallies)."""
    walker = Walker(never_copy_rule)
    present = _expect(data_dir, "dir")
    section = {rel: _data_entry(data_dir, rel, walker) if present else {"present": False} for rel in DATA_ENTRIES}
    return section, dict(sorted(walker.excluded.items()))


def _data_entry(data_dir: Path, rel: str, walker: Walker) -> dict:
    """backup/counts.rs count_data_entry: rows per table for a SQLite file, else files and bytes."""
    path, parts = data_dir / rel, Path(rel).parts
    for depth in range(1, len(parts)):  # a folder on the way is never a link
        if not _expect(data_dir.joinpath(*parts[:depth]), "dir"):
            return {"present": False}
    kind = _kind(path)
    if kind is None:
        return {"present": False}
    if kind == "file" and _read_header(path).startswith(SQLITE_MAGIC):
        return {"present": True, "tables": count_sqlite(path)}
    return {"present": True, **walker.entry(path)}


def _add(totals: dict, walker: Walker, entry: Path) -> None:
    sub = walker.entry(entry)
    totals["files"] += sub["files"]
    totals["bytes"] += sub["bytes"]


def _listdir(path: Path) -> list:
    try:
        return sorted(path.iterdir(), key=lambda p: p.name)
    except OSError as err:
        raise Refusal(EXIT_UNREADABLE, f"unreadable store: {path}: {err.strerror}")


def count_devices(path: Path) -> dict:
    """Rows per user table of devices.sqlite3; a missing database is EXIT_MISSING."""
    if _kind(path) is None:
        raise Refusal(EXIT_MISSING, f"missing input: {path} (gateway devices database)")
    return {"tables": count_sqlite(path)}


def count_sqlite(path: Path) -> dict:
    """Rows per user table, in one read transaction; writes no file beside it."""
    # #14732: `?mode=ro` alone creates -wal and -shm for a WAL database, and
    # `immutable=1` alone drops commits still in the -wal.
    header = _read_header(path) if _kind(path) == "file" else None
    if header is None or (header and not header.startswith(SQLITE_MAGIC)):
        raise Refusal(EXIT_UNREADABLE, f"unreadable store: {path}: not a SQLite database file")
    sides = [Path(str(path) + suffix) for suffix in ("-wal", "-journal", "-shm")]
    before = _fingerprint([path] + sides)
    immutable = (len(header) >= 20 and 2 in header[18:20]) or bool(before[1] or before[3])
    for side, facts in zip(sides[:2], before[1:3]):
        if facts is not None and facts[1] > 0 and (immutable or side is sides[0]):
            raise Refusal(EXIT_LOCKED, f"lock held: {side} holds writes not yet in the database; "
                                       "stop its writer so it checkpoints, and re-run")
    tables = _count_tables(path, "?mode=ro&immutable=1" if immutable else "?mode=ro")
    if immutable and _fingerprint([path] + sides) != before:
        raise Refusal(EXIT_LOCKED, f"lock held: {path} changed while it was read; stop its writer and re-run")
    return tables


def _read_header(path: Path) -> bytes:
    """The first 100 bytes of a database file, read without following a link."""
    fd = _open_ro(path, path)
    try:
        return os.read(fd, 100)
    except OSError as err:
        raise Refusal(EXIT_UNREADABLE, f"unreadable store: {path}: {err.strerror}")
    finally:
        os.close(fd)


def _fingerprint(paths: list) -> list:
    """(inode, size, mtime_ns) per path from lstat, None when absent; a symlink is refused."""
    stats = [_lstat(path) for path in paths]
    return [None if st is None else (st.st_ino, st.st_size, st.st_mtime_ns) for st in stats]


def _count_tables(path: Path, query: str) -> dict:
    uri = path.resolve().as_uri() + query
    try:
        conn = sqlite3.connect(uri, uri=True, timeout=SQLITE_TIMEOUT_S, isolation_level=None)
    except sqlite3.Error as err:
        raise Refusal(EXIT_UNREADABLE, f"unreadable store: {path}: {err}")
    try:
        conn.execute("BEGIN")
        names = [row[0] for row in conn.execute(TABLES_SQL)]
        tables = {}
        for name in names:
            quoted = '"' + name.replace('"', '""') + '"'
            tables[name] = conn.execute("SELECT COUNT(*) FROM " + quoted).fetchone()[0]
        conn.execute("COMMIT")
    except sqlite3.Error as err:
        if "locked" in str(err) or "busy" in str(err):
            raise Refusal(EXIT_LOCKED, f"lock held: {path}; stop its writer and re-run")
        raise Refusal(EXIT_UNREADABLE, f"unreadable store: {path}: {err}")
    finally:
        conn.close()
    return tables


def token_facts(path: Path) -> dict:
    """Presence and permission bits of owner-token from os.stat. Never opens it."""
    try:
        st = os.stat(str(path))
    except FileNotFoundError:
        return {"present": False, "mode": None, "regular_file": False}
    except OSError as err:
        raise Refusal(EXIT_UNREADABLE, f"unreadable store: {path}: {err.strerror}")
    return {"present": True, "mode": format(stat.S_IMODE(st.st_mode), "04o"),
            "regular_file": stat.S_ISREG(st.st_mode)}


def count_gateway(gateway: Path, walker: Walker) -> dict:
    runtime = gateway / "runtime"
    result = {"devices": count_devices(gateway / "devices.sqlite3"),
              "owner_token": token_facts(gateway / "owner-token"),
              "runtime": {"present": _expect(runtime, "dir"), "files": 0, "bytes": 0},
              "other_files": {"files": 0, "bytes": 0}}
    if result["runtime"]["present"]:
        result["runtime"].update(walker.entry(runtime))
    for entry in _listdir(gateway):
        if entry.name in ("owner-token", "runtime") or entry.name.startswith("devices.sqlite3"):
            continue
        _add(result["other_files"], walker, entry)
    return result


def count_homes(assistants: Path, walker: Walker) -> dict:
    """Every assistant home under `assistants`; a dot-directory is never a home."""
    homes = {}
    for entry in _listdir(assistants):
        kind = _kind(entry)  # #14732: a symlink is refused, never skipped uncounted
        if kind == "dir" and not entry.name.startswith("."):
            rule = excluded_rule(entry.name)
            if rule is None:
                homes[entry.name] = count_home(entry, walker)
            else:
                walker.excluded[rule] += 1
    return homes
