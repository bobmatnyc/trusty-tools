#!/usr/bin/env python3
"""ta-state-copy.py - dry run of the assistants state copy: counts only (#14729).

Why: the production assistants move from one Mac to another. Before any copy,
the operator needs the size of what moves and a count file the target can be
checked against after the copy. This version copies nothing.
What: walks the assistants dir and the mobile gateway dir and reports counts:
  per assistant home: plan records by `kind` in stores/plans.jsonl, files and
  bytes in stores/threads, files and bytes per other stores entry, and files
  and bytes outside stores;
  gateway: rows per table of devices.sqlite3 (a `file:...?mode=ro` URI; the
  only SELECTs are TABLES_SQL on sqlite_master and `SELECT COUNT(*) FROM "<t>"`),
  owner-token presence and permission bits (os.stat only, never opened),
  runtime file count, and other gateway files.
From plans.jsonl only `kind` leaves, as a count; an unsafe kind (KIND_SAFE)
counts as "other", a line that does not parse as "bad", and neither the line
nor a parser message is kept. The JSON holds counts, sizes, table names, kinds,
home and store entry names, and only the input roots given on the command line
("default" otherwise); errors name a walked entry, never a thread file.
EXCLUDE is built in and printed with every result. Every `*.lock` file met and
plans.jsonl itself are probed with a shared non-blocking flock; a held lock
fails the run. The only file written is --output, refused inside an input root.
`--verify-against SOURCE.json` compares a source count file with this host's
counts, or with `--counts TARGET.json` when given (no scan); either file may come
from this tool or from `ta backup snapshot` (COUNT_TOOLS). The NOT_COMPARED
gateway keys are skipped and listed under `not_compared`. `--copy` refuses.
Stdlib only, Python 3.9+, safe under `python3 -I`.
Test: scripts/tests/test_ta_state_copy.py.
Usage: scripts/ta-state-copy.py [--assistants-dir DIR] [--gateway-dir DIR] [--output FILE]
       scripts/ta-state-copy.py --verify-against SOURCE.json [--counts TARGET.json]
  JSON goes to stdout (or --output FILE); the short summary goes to stderr.
  Exit 0 ok or match; 1 verify mismatch; 2 usage, --copy, a Downloads input, or --output in an input root;
  3 missing input dir or devices.sqlite3; 4 unreadable store or count file;
  5 lock held.
"""
from __future__ import annotations

import argparse
import errno
import fcntl
import fnmatch
import json
import os
import re
import sqlite3
import stat
import sys
from pathlib import Path

EXIT_OK, EXIT_MISMATCH, EXIT_USAGE, EXIT_MISSING, EXIT_UNREADABLE, EXIT_LOCKED = 0, 1, 2, 3, 4, 5
FORMAT_VERSION = 1
ASSISTANTS_ENV = ("TA_ASSISTANTS_DIR", "TAGENT_ASSISTANTS_DIR")
ASSISTANTS_DIR_NAME = "trusty-agents"
GATEWAY_REL = "Library/Application Support/Trusty Mobile Gateway"
DOWNLOADS_REL = "Downloads"
SQLITE_TIMEOUT_S = 1.0
# --verify-against reads count files from these tools, each with its own `mode`.
COUNT_TOOLS = {"ta-state-copy": "dry-run", "ta-backup-snapshot": "snapshot"}
ABSENT = "absent"  # a key one count file lacks, told apart from a null value
# Gateway keys --verify-against skips and lists under `not_compared` (#14729).
NOT_COMPARED = {
    "gateway.owner_token": "never copied: the owner token is made new on the target",
    "gateway.runtime": "per host: each Mac installs its own gateway runtime",
    "gateway.other_files": "per host: the gateway folder's other files hold the owner token and runtime",
}
KIND_SAFE = re.compile(r"[A-Za-z0-9_.-]{1,40}")
TABLES_SQL = "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name"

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
NEVER_SCANNED = ("~/Downloads",)


class Refusal(Exception):
    """A run that must not report success: `code` is the exit code."""

    def __init__(self, code: int, message: str) -> None:
        super().__init__(message)
        self.code = code


def excluded_rule(name: str) -> str | None:
    """The EXCLUDE rule a basename matches, or None."""
    lowered = name.lower()
    for rule in EXCLUDE:
        if any(fnmatch.fnmatchcase(lowered, p.lower()) for p in rule["patterns"]):
            return rule["rule"]
    return None


def probe_lock(path: Path, label: Path) -> None:
    """Fail with EXIT_LOCKED when another open file holds `path`'s flock; errors name `label`."""
    fd = _open_ro(path, label)
    try:
        _shared_lock(fd, label)
    finally:
        os.close(fd)  # releases the shared lock


def _open_ro(path: Path, label: Path) -> int:
    try:
        return os.open(str(path), os.O_RDONLY | getattr(os, "O_CLOEXEC", 0))
    except OSError as err:
        raise Refusal(EXIT_UNREADABLE, f"unreadable store: {label}: {err.strerror}")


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

    An error names the walked entry, never a file inside it, so no thread file
    name reaches any output.
    """

    def __init__(self) -> None:
        self.excluded = {rule["rule"]: 0 for rule in EXCLUDE}
        self._label = Path()

    def entry(self, path: Path) -> dict:
        """{files, bytes} for one file or a whole directory tree (lstat only)."""
        totals = {"files": 0, "bytes": 0}
        self._label = path
        if path.is_dir() and not path.is_symlink():
            rule = excluded_rule(path.name)
            if rule is not None:
                self.excluded[rule] += 1
                return totals
            self._tree(path, totals)
        else:
            self._file(path, totals)
        return totals

    def _file(self, path: Path, totals: dict) -> None:
        rule = excluded_rule(path.name)
        if rule is not None:
            self.excluded[rule] += 1
            if rule == "lock":
                probe_lock(path, self._label)
            return
        try:
            size = path.lstat().st_size
        except OSError as err:
            raise Refusal(EXIT_UNREADABLE, f"unreadable store: {self._label}: {err.strerror}")
        totals["files"] += 1
        totals["bytes"] += size

    def _tree(self, root: Path, totals: dict) -> None:
        def fail(err: OSError) -> None:
            raise Refusal(EXIT_UNREADABLE, f"unreadable store: {root}: {err.strerror}")

        for here, dirs, files in os.walk(str(root), onerror=fail):
            kept = []
            for name in sorted(dirs):
                rule = excluded_rule(name)
                if rule is None:
                    kept.append(name)
                else:
                    self.excluded[rule] += 1
            dirs[:] = kept
            for name in sorted(files):
                self._file(Path(here) / name, totals)


def count_plans(path: Path) -> dict:
    """Plan records by `kind`, read under a shared flock.

    Only the `kind` value leaves, as a count, and only when it is a safe token
    (KIND_SAFE); any other kind counts as "other". A line that does not parse
    counts in `bad`; neither the line nor the parser's message is ever kept.
    """
    result = {"present": path.exists(), "records": 0, "by_kind": {}, "bad": 0}
    if not result["present"]:
        return result
    fd = _open_ro(path, path)
    try:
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
    result = {"stores_present": stores.is_dir(), "plans": count_plans(stores / "plans.jsonl"),
              "threads": {"present": (stores / "threads").is_dir(), "files": 0, "bytes": 0},
              "stores": {}, "home_files": {"files": 0, "bytes": 0}}
    for entry in _listdir(home):
        if entry.name == "stores" and result["stores_present"]:
            continue
        _add(result["home_files"], walker, entry)
    if not result["stores_present"]:
        return result
    for entry in _listdir(stores):
        if entry.name == "plans.jsonl":
            continue
        if entry.name == "threads" and result["threads"]["present"]:
            result["threads"].update(walker.entry(entry))
        elif excluded_rule(entry.name) is not None:
            walker.entry(entry)  # tallies the exclusion and probes a lock
        else:
            result["stores"][entry.name] = walker.entry(entry)
    return result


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
    """Rows per user table of devices.sqlite3, read-only, in one read transaction."""
    if not path.is_file():
        raise Refusal(EXIT_MISSING, f"missing input: {path} (gateway devices database)")
    uri = path.resolve().as_uri() + "?mode=ro"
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
            raise Refusal(EXIT_LOCKED, f"lock held: {path}; stop the gateway and re-run")
        raise Refusal(EXIT_UNREADABLE, f"unreadable store: {path}: {err}")
    finally:
        conn.close()
    return {"tables": tables}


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
              "runtime": {"present": runtime.is_dir(), "files": 0, "bytes": 0},
              "other_files": {"files": 0, "bytes": 0}}
    if result["runtime"]["present"]:
        result["runtime"].update(walker.entry(runtime))
    for entry in _listdir(gateway):
        if entry.name in ("owner-token", "runtime") or entry.name.startswith("devices.sqlite3"):
            continue
        _add(result["other_files"], walker, entry)
    return result


def resolve_inputs(args: argparse.Namespace, environ: dict, home: Path) -> tuple:
    """(assistants dir, gateway dir, shown inputs). A default-resolved path is shown as "default"."""
    shown = {"assistants_dir": args.assistants_dir or "default", "gateway_dir": args.gateway_dir or "default"}
    assistants = args.assistants_dir
    if assistants is None:
        chosen = next((environ[k] for k in ASSISTANTS_ENV if environ.get(k, "").strip()), None)
        assistants = chosen if chosen is not None else str(home / ASSISTANTS_DIR_NAME)
    gateway = args.gateway_dir if args.gateway_dir is not None else str(home / GATEWAY_REL)
    downloads = (home / DOWNLOADS_REL).resolve()
    pairs = (("assistants dir", Path(assistants)), ("gateway dir", Path(gateway)))
    for label, path in pairs:
        real = path.resolve()
        if real == downloads or downloads in real.parents:
            raise Refusal(EXIT_USAGE, f"refused: {label} {path} is under ~/Downloads, which is never scanned")
        if not path.is_dir():
            raise Refusal(EXIT_MISSING, f"missing input: {path} ({label})")
    if args.output is not None:
        real_out = Path(args.output).resolve()
        for label, path in pairs:
            if path.resolve() in real_out.parents:
                raise Refusal(EXIT_USAGE, f"refused: --output is inside the {label}; write it elsewhere")
    return pairs[0][1], pairs[1][1], shown


def dry_run(assistants: Path, gateway: Path, shown: dict) -> dict:
    """The count report: counts, sizes, table names, kinds, and only the input roots given."""
    walker = Walker()
    homes = {}
    for entry in _listdir(assistants):
        if entry.is_dir() and not entry.is_symlink() and not entry.name.startswith("."):
            rule = excluded_rule(entry.name)
            if rule is None:
                homes[entry.name] = count_home(entry, walker)
            else:
                walker.excluded[rule] += 1
    gateway_counts = count_gateway(gateway, walker)
    return {"tool": "ta-state-copy", "format": FORMAT_VERSION, "mode": "dry-run", "copied": 0,
            "inputs": shown,
            "exclude": [dict(rule) for rule in EXCLUDE], "never_scanned": list(NEVER_SCANNED),
            "homes": homes, "gateway": gateway_counts, "excluded_found": walker.excluded}


def flatten(value: object, prefix: str, out: dict) -> dict:
    if isinstance(value, dict):
        for key in value:
            flatten(value[key], f"{prefix}.{key}" if prefix else str(key), out)
    else:
        out[prefix] = value
    return out


def compare(source: dict, target: dict) -> dict:
    """Differences in the copied counts (homes, gateway); paths and exclusions are host-local.

    The NOT_COMPARED keys are skipped and listed in the result, never dropped silently.
    """
    left, right = {}, {}
    for section in ("homes", "gateway"):
        flatten(source.get(section, {}), section, left)
        flatten(target.get(section, {}), section, right)
    differences = [{"key": key, "source": left.get(key, ABSENT), "target": right.get(key, ABSENT)}
                   for key in sorted(set(left) | set(right))
                   if left.get(key, ABSENT) != right.get(key, ABSENT) and not _not_compared(key)]
    return {"tool": "ta-state-copy", "format": FORMAT_VERSION, "mode": "verify",
            "verify": "match" if not differences else "mismatch", "differences": differences,
            "not_compared": [{"key": key, "reason": why} for key, why in NOT_COMPARED.items()]}


def _not_compared(key: str) -> bool:
    return any(key == skip or key.startswith(skip + ".") for skip in NOT_COMPARED)


def load_counts(path: str) -> dict:
    try:
        with open(path, encoding="utf-8") as stream:
            data = json.load(stream)
    except FileNotFoundError:
        raise Refusal(EXIT_MISSING, f"missing input: {path} (count file)")
    except (OSError, ValueError) as err:
        raise Refusal(EXIT_UNREADABLE, f"unreadable count file: {path}: {err}")
    tool = data.get("tool") if isinstance(data, dict) else None
    if tool not in COUNT_TOOLS or data.get("mode") != COUNT_TOOLS[tool]:
        raise Refusal(EXIT_UNREADABLE, f"unreadable count file: {path}: not a ta-state-copy or ta-backup-snapshot count file")
    return data


def summary(report: dict) -> str:
    if report["mode"] == "verify":
        lines = [f"ta-state-copy verify: {report['verify']}, {len(report['differences'])} difference(s); "
                 f"not compared: {', '.join(n['key'] for n in report['not_compared'])}"]
        lines += [f"  {d['key']}: source {d['source']!r}, target {d['target']!r}"
                  for d in report["differences"][:20]]
        return "\n".join(lines)
    homes = report["homes"].values()
    plans = sum(h["plans"]["records"] for h in homes)
    threads = sum(h["threads"]["files"] for h in homes)
    others = [s for h in homes for s in h["stores"].values()]
    gw = report["gateway"]
    token = gw["owner_token"]
    found = ", ".join(f"{k} {v}" for k, v in report["excluded_found"].items() if v) or "none"
    return "\n".join([
        f"ta-state-copy dry run (nothing copied): {len(report['homes'])} assistant home(s), "
        f"{plans} plan record(s), {threads} thread file(s), "
        f"{sum(s['files'] for s in others)} other store file(s) ({sum(s['bytes'] for s in others)} bytes)",
        f"gateway: {len(gw['devices']['tables'])} table(s), {sum(gw['devices']['tables'].values())} row(s); "
        f"owner-token {'present ' + token['mode'] if token['present'] else 'absent'}; "
        f"runtime {gw['runtime']['files']} file(s)",
        f"excluded found: {found}; identity.sealed, mac-unlock.sealed and any *.sealed "
        "must be re-made on the target, not copied",
    ])


def parse_args(argv: list) -> argparse.Namespace:
    parser = argparse.ArgumentParser(prog="ta-state-copy", description=__doc__.splitlines()[0])
    parser.add_argument("--assistants-dir", help="default: $TA_ASSISTANTS_DIR, else ~/trusty-agents")
    parser.add_argument("--gateway-dir", help="default: ~/" + GATEWAY_REL)
    parser.add_argument("--output", "--out", dest="output",
                        help="write the JSON here instead of stdout; the only file this tool writes")
    parser.add_argument("--verify-against", metavar="SOURCE_JSON", help="compare a source count file")
    parser.add_argument("--counts", metavar="TARGET_JSON", help="with --verify-against: compare this file, no scan")
    parser.add_argument("--copy", action="store_true", help=argparse.SUPPRESS)
    return parser.parse_args(argv)


def run(argv: list, environ: dict, home: Path) -> tuple:
    """(exit code, report or None). Raises Refusal on any failure."""
    args = parse_args(argv)
    if args.copy:
        raise Refusal(EXIT_USAGE, "copy is not in this version")
    if args.counts is not None and args.verify_against is None:
        raise Refusal(EXIT_USAGE, "--counts needs --verify-against")
    if args.verify_against is not None:
        source = load_counts(args.verify_against)
        if args.counts is not None:
            target = load_counts(args.counts)
        else:
            target = dry_run(*resolve_inputs(args, environ, home))
        report = compare(source, target)
        return (EXIT_OK if report["verify"] == "match" else EXIT_MISMATCH), report, args.output
    return EXIT_OK, dry_run(*resolve_inputs(args, environ, home)), args.output


def main(argv: list | None = None, environ: dict | None = None, home: Path | None = None) -> int:
    environ = dict(os.environ) if environ is None else environ
    if home is None:
        home = Path(environ.get("HOME") or os.path.expanduser("~"))
    try:
        code, report, out = run(sys.argv[1:] if argv is None else argv, environ, home)
        text = json.dumps(report, indent=2, sort_keys=True) + "\n"
        if out is None:
            sys.stdout.write(text)
        else:
            try:
                Path(out).write_text(text, encoding="utf-8")
            except OSError as err:
                raise Refusal(EXIT_UNREADABLE, f"cannot write {out}: {err.strerror}")
    except Refusal as refusal:
        sys.stderr.write(f"ta-state-copy: {refusal}\n")
        return refusal.code
    sys.stderr.write(summary(report) + "\n")
    return code


if __name__ == "__main__":
    sys.exit(main())
