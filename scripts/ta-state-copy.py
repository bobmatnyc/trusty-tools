#!/usr/bin/env python3
"""ta-state-copy.py - dry run of the assistants state copy: counts only (#14729).

Why: the production assistants move from one Mac to another. Before any copy,
the operator needs the size of what moves and a count file the target can be
checked against after the copy. This version copies nothing.
What: counts the assistants dir, the ta data dir and the mobile gateway dir with
ta_state_counts.py (what is counted, and what fails closed, is in its docstring).
The JSON holds counts, sizes, table names, kinds, home and store entry names,
and only the input roots given on the command line ("default" otherwise); errors
name a walked entry, never a thread file. EXCLUDE is built in and printed with
every result. The only file written is --output, refused inside an input root.
`--verify-against SOURCE.json` compares a source count file with this host's
counts, or with `--counts TARGET.json` when given (no scan); either file may come
from this tool or from `ta backup snapshot` (COUNT_TOOLS). Every section outside
DESCRIPTIVE is compared; one in a single file differs. The NOT_COMPARED gateway keys
and an unknown format are listed under `not_compared`; the latter is "not comparable".
A count file not of SCHEMA shape is refused (exit 4). `--copy` refuses.
Stdlib only, Python 3.9+, safe under `python3 -I`.
Test: scripts/tests/test_ta_state_copy.py.
Usage: scripts/ta-state-copy.py [--assistants-dir DIR] [--data-dir DIR] [--gateway-dir DIR] [--output FILE]
       scripts/ta-state-copy.py --verify-against SOURCE.json [--counts TARGET.json]
  JSON goes to stdout (or --output FILE); the short summary goes to stderr.
  Exit 0 ok or match; 1 verify mismatch or not comparable; 2 usage, --copy, a Downloads input,
  or --output in an input root; 3 missing input dir or devices.sqlite3; 4 unreadable,
  linked or wrong-type store, or a malformed count file; 5 lock held or uncheckpointed SQLite writes.
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import os
import sys
from pathlib import Path


def _load_counts():
    """ta_state_counts.py beside this file, by path: `python3 -I` drops the script dir from sys.path."""
    spec = importlib.util.spec_from_file_location(
        "ta_state_counts", Path(__file__).resolve().with_name("ta_state_counts.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


counts = _load_counts()
Refusal = counts.Refusal
EXIT_OK, EXIT_MISMATCH, EXIT_USAGE = counts.EXIT_OK, counts.EXIT_MISMATCH, counts.EXIT_USAGE
EXIT_MISSING, EXIT_UNREADABLE, EXIT_LOCKED = counts.EXIT_MISSING, counts.EXIT_UNREADABLE, counts.EXIT_LOCKED
FORMAT_VERSION, EXCLUDE = counts.FORMAT_VERSION, counts.EXCLUDE
ASSISTANTS_ENV = ("TA_ASSISTANTS_DIR", "TAGENT_ASSISTANTS_DIR")
ASSISTANTS_DIR_NAME = "trusty-agents"
# trusty_common::resolve_data_dir_no_create("trusty-agents"), as `ta backup snapshot` resolves it.
DATA_DIR_ENV, DATA_APP, DATA_BASE_REL = "TRUSTY_DATA_DIR_OVERRIDE", "trusty-agents", "Library/Application Support"
GATEWAY_REL = "Library/Application Support/Trusty Mobile Gateway"
DOWNLOADS_REL = "Downloads"
# --verify-against reads count files from these tools, each with its own `mode`.
COUNT_TOOLS = {"ta-state-copy": "dry-run", "ta-backup-snapshot": "snapshot"}
ABSENT = "absent"  # a key one count file lacks, told apart from a null value
# Gateway keys --verify-against skips and lists under `not_compared` (#14729).
NOT_COMPARED = {
    "gateway.owner_token": "never copied: the owner token is made new on the target",
    "gateway.runtime": "per host: each Mac installs its own gateway runtime",
    "gateway.other_files": "per host: the gateway folder's other files hold the owner token and runtime",
}
_SKIP_PATHS = tuple(tuple(key.split(".")) for key in NOT_COMPARED)
# Top-level keys that describe a count file, not a store; every other section is compared.
DESCRIPTIVE = frozenset({"tool", "mode", "format", "copied", "inputs", "exclude", "never_scanned",
                         "excluded_found", "data_dir_excluded_found", "snapshot", "never_copy"})
# The shape --verify-against requires; anything else is a malformed count file (#14732).
SCHEMA = "an object with string `tool` and `mode`, integer `format`, object `homes` of objects, " \
         "and object `gateway` with object `devices.tables`"
NEVER_SCANNED = ("~/Downloads",)


def resolve_inputs(args: argparse.Namespace, environ: dict, home: Path) -> tuple:
    """(assistants dir, data dir, gateway dir, shown inputs). A default-resolved path is shown as "default"."""
    shown = {"assistants_dir": args.assistants_dir or "default", "data_dir": args.data_dir or "default",
             "gateway_dir": args.gateway_dir or "default"}
    assistants = args.assistants_dir
    if assistants is None:
        chosen = next((environ[k] for k in ASSISTANTS_ENV if environ.get(k, "").strip()), None)
        assistants = chosen if chosen is not None else str(home / ASSISTANTS_DIR_NAME)
    data = Path(args.data_dir) if args.data_dir is not None else default_data_dir(environ, home)
    gateway = args.gateway_dir if args.gateway_dir is not None else str(home / GATEWAY_REL)
    downloads = (home / DOWNLOADS_REL).resolve()
    pairs = (("assistants dir", Path(assistants)), ("data dir", data), ("gateway dir", Path(gateway)))
    for label, path in pairs:
        real = path.resolve()
        if real == downloads or downloads in real.parents:
            raise Refusal(EXIT_USAGE, f"refused: {label} {path} is under ~/Downloads, which is never scanned")
        if label != "data dir" and not path.is_dir():  # an absent data dir counts as no entries, as a snapshot does
            raise Refusal(EXIT_MISSING, f"missing input: {path} ({label})")
    if args.output is not None:
        real_out = Path(args.output).resolve()
        for label, path in pairs:
            if path.resolve() in real_out.parents:
                raise Refusal(EXIT_USAGE, f"refused: --output is inside the {label}; write it elsewhere")
    return pairs[0][1], pairs[1][1], pairs[2][1], shown


def default_data_dir(environ: dict, home: Path) -> Path:
    """The ta data dir: $TRUSTY_DATA_DIR_OVERRIDE (absolute, not /), else ~/Library/Application Support."""
    raw = environ.get(DATA_DIR_ENV, "")
    base = Path(raw) if raw.strip() else home / DATA_BASE_REL
    if not base.is_absolute() or base == Path("/"):
        raise Refusal(EXIT_USAGE, f"refused: {DATA_DIR_ENV} must be an absolute path other than /")
    return base if base.name == "." + DATA_APP else base / DATA_APP


def dry_run(assistants: Path, data_dir: Path, gateway: Path, shown: dict) -> dict:
    """The count report: counts, sizes, table names, kinds, and only the input roots given."""
    walker = counts.Walker()
    homes = counts.count_homes(assistants, walker)
    data, data_excluded = counts.count_data_dir(data_dir)
    gateway_counts = counts.count_gateway(gateway, walker)
    return {"tool": "ta-state-copy", "format": FORMAT_VERSION, "mode": "dry-run", "copied": 0,
            "inputs": shown,
            "exclude": [dict(rule) for rule in EXCLUDE], "never_scanned": list(NEVER_SCANNED),
            "homes": homes, "data_dir": data, "gateway": gateway_counts, "excluded_found": walker.excluded,
            "data_dir_excluded_found": data_excluded}


def flatten(value: object, path: tuple, out: dict) -> dict:
    """Leaves by key path; an empty object is a leaf, so `{}` and an absent key differ."""
    if isinstance(value, dict) and value:
        for key in value:
            flatten(value[key], path + (key,), out)
    else:
        out[path] = value
    return out


def compare(source: dict, target: dict) -> dict:
    """Differences in every section outside DESCRIPTIVE in either file; see the module docstring."""
    # #14732: a skipped key is listed under not_compared, never dropped silently.
    left, right = {}, {}
    for data, out in ((source, left), (target, right)):
        for section in data:
            if section not in DESCRIPTIVE:
                flatten(data[section], (section,), out)
    differences = [{"key": ".".join(key), "source": left.get(key, ABSENT), "target": right.get(key, ABSENT)}
                   for key in sorted(set(left) | set(right))
                   if left.get(key, ABSENT) != right.get(key, ABSENT) and not _not_compared(key)]
    not_compared = [{"key": key, "reason": why} for key, why in NOT_COMPARED.items()]
    formats = sorted({source["format"], target["format"]})
    blocked = formats != [FORMAT_VERSION]
    if blocked:
        not_compared.append({"key": "format", "blocks": True, "reason": f"count file format {formats} "
                             f"is not format {FORMAT_VERSION}; its sections cannot be compared"})
    verdict = "mismatch" if differences else ("not comparable" if blocked else "match")
    return {"tool": "ta-state-copy", "format": FORMAT_VERSION, "mode": "verify",
            "verify": verdict, "differences": differences, "not_compared": not_compared}


def _not_compared(key: object) -> bool:
    """True for a NOT_COMPARED key or one under it; `key` is a dotted string or a key path."""
    path = tuple(key.split(".")) if isinstance(key, str) else key
    return any(path[:len(skip)] == skip for skip in _SKIP_PATHS)


def load_counts(path: str) -> dict:
    """A count file of the SCHEMA shape; anything else is refused with one line (#14732)."""
    try:
        with open(path, encoding="utf-8") as stream:
            data = json.load(stream)
    except FileNotFoundError:
        raise Refusal(EXIT_MISSING, f"missing input: {path} (count file)")
    except (OSError, ValueError, RecursionError) as err:
        raise Refusal(EXIT_UNREADABLE, f"unreadable count file: {path}: {err}")
    if not _schema_ok(data):
        raise Refusal(EXIT_UNREADABLE, f"unreadable count file: {path}: not a ta-state-copy or "
                                       f"ta-backup-snapshot count file ({SCHEMA})")
    return data


def _schema_ok(data: object) -> bool:
    if not isinstance(data, dict) or not isinstance(data.get("tool"), str) or data["tool"] not in COUNT_TOOLS:
        return False
    fmt, homes, gateway = data.get("format"), data.get("homes"), data.get("gateway")
    devices = gateway.get("devices") if isinstance(gateway, dict) else None
    return (data.get("mode") == COUNT_TOOLS[data["tool"]]
            and isinstance(fmt, int) and not isinstance(fmt, bool)
            and isinstance(homes, dict) and all(isinstance(h, dict) for h in homes.values())
            and isinstance(devices, dict) and isinstance(devices.get("tables"), dict))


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
    parser.add_argument("--data-dir", help="the ta data dir; default: $TRUSTY_DATA_DIR_OVERRIDE, else ~/"
                        + DATA_BASE_REL + "/" + DATA_APP)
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
