#!/usr/bin/env python3
"""Make one static HTML dashboard page from a JSON definition and data files.

Why: a dashboard for any subject is a definition plus data files in one
project folder; code, never a model, reads the values and writes the page.
What: reads the definition, resolves each source inside the project folder
(refusing any path that leaves it), reads JSON or CSV data, marks each value
ok, missing or old against its age limit, and writes one page through
`dashboard_html`. `--probe-url` writes the viewer probe page instead.
Usage: `make_dashboard.py DEFINITION [--project DIR] [--today YYYY-MM-DD]
[--out FILE] [--probe-url URL]`. Exit 0 on success, 2 on a refused or broken
definition; nothing is written on exit 2.
Test: `test_make_dashboard`
"""

from __future__ import annotations

import argparse
import csv
import datetime as dt
import json
import os
import re
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

import dashboard_html as page  # noqa: E402

_TOP_KEYS = {"title", "notice", "sections"}
_SECTION_KEYS = {"title", "fields", "table"}
_FIELD_KEYS = {"name", "source", "path", "max_age_days", "unit", "date_path"}
_TABLE_KEYS = {"source", "rows_path", "columns", "max_age_days", "date_path"}
_COLUMN_KEYS = {"name", "key"}
_PROBE_URL = re.compile(r"^http://[A-Za-z0-9.\-:\[\]]+(/[A-Za-z0-9._~\-/]*)?$")
PAGE_NAME = "dashboard.html"
PROBE_NAME = "probe.html"


class DashboardError(Exception):
    """A definition the tool refuses: bad shape, or a source outside the project."""


@dataclass(frozen=True)
class Loaded:
    """One source file as read: its data, or why it could not be read."""

    rel: str
    data: Any
    error: str
    modified: dt.date | None


def resolve_source(project: Path, rel: object) -> Path:
    """Return the real path of `rel` inside `project`, or raise DashboardError.

    Why: a definition must not pull data from any other folder onto its page.
    What: refuses a non-string or empty path, an absolute path, any `..`
    segment, and any path whose real path (symlinks resolved, also for a
    dangling link) is not inside the real path of `project`.
    Test: `test_make_dashboard.RefusalTests`
    """
    if not isinstance(rel, str) or not rel.strip() or "\x00" in rel:
        raise DashboardError(f"source {rel!r} must be a non-empty relative path")
    norm = rel.replace("\\", "/")
    if norm.startswith("/") or re.match(r"^[A-Za-z]:", norm) or os.path.isabs(rel):
        raise DashboardError(f"source {rel!r} is absolute; name a path inside the project folder")
    if ".." in norm.split("/"):
        raise DashboardError(f"source {rel!r} contains '..'")
    root = Path(os.path.realpath(project))
    target = Path(os.path.realpath(root / norm))
    if target != root and root not in target.parents:
        raise DashboardError(f"source {rel!r} leaves the project folder")
    if target.suffix.lower() not in (".json", ".csv"):
        raise DashboardError(f"source {rel!r} must be a .json or .csv file")
    return target


def lookup(data: Any, path: str) -> tuple[bool, Any]:
    """Follow a dotted path (`a.b.0.c`, negative list index allowed); return (found, value)."""
    node = data
    if path == "":
        return True, node
    for seg in path.split("."):
        if isinstance(node, dict):
            if seg not in node:
                return False, None
            node = node[seg]
        elif isinstance(node, list):
            try:
                index = int(seg)
            except ValueError:
                return False, None
            if not -len(node) <= index < len(node):
                return False, None
            node = node[index]
        else:
            return False, None
    return True, node


def utc_today() -> dt.date:
    """Return today's date in UTC, the one zone used for every date and age."""
    return dt.datetime.now(dt.timezone.utc).date()


def _read(project: Path, rel: str) -> Loaded:
    path = resolve_source(project, rel)
    try:
        if not path.is_file():
            return Loaded(rel, None, "file not found", None)
        stamp = dt.datetime.fromtimestamp(path.stat().st_mtime, dt.timezone.utc).date()
        # utf-8-sig: a byte-order mark would otherwise stick to the first CSV column name.
        with path.open(encoding="utf-8-sig", newline="") as handle:
            if path.suffix.lower() == ".json":
                data: Any = json.load(handle)
            else:
                data = list(csv.DictReader(handle))
    except (OSError, UnicodeDecodeError, ValueError, csv.Error) as exc:
        print(f"make_dashboard: warning: {rel}: unreadable ({type(exc).__name__})", file=sys.stderr)
        return Loaded(rel, None, "file unreadable", None)
    return Loaded(rel, data, "", stamp)


def parse_date(raw: Any) -> dt.date | None:
    """Return the UTC date of a full ISO date or datetime string, else None.

    What: `YYYY-MM-DD`, or an ISO datetime; a datetime with an offset is
    converted to UTC, one without is taken as UTC. Any trailing text fails,
    and so does a value whose UTC form falls outside years 1 to 9999.
    Test: `test_make_dashboard.DateTests.test_parse_date_reads_full_iso_values`
    """
    if not isinstance(raw, str):
        return None
    text = raw.strip()
    try:
        if len(text) == 10:
            return dt.date.fromisoformat(text)
        stamp = dt.datetime.fromisoformat(text)
        if stamp.tzinfo is not None:
            # OverflowError: the offset moves the value outside years 1 to 9999.
            stamp = stamp.astimezone(dt.timezone.utc)
    except (ValueError, OverflowError):
        return None
    return stamp.date()


def _file_date(src: Loaded, date_path: str | None) -> tuple[dt.date | None, str, str]:
    """Return (date, basis, problem): a recorded date in the data, or the file time."""
    if date_path is None:
        return src.modified, "file modified", ""
    found, raw = lookup(src.data, date_path)
    if not found:
        return None, "date in file", f"no date at {date_path!r}"
    when = parse_date(raw)
    return when, "date in file", "" if when else "date unreadable"


def _age_status(when: dt.date | None, problem: str, limit: int, today: dt.date) -> tuple[str, str]:
    if problem or when is None:
        return page.STATUS_MISSING, problem or "no date"
    if when > today:
        return page.STATUS_MISSING, "date in the future"
    age = (today - when).days
    if age > limit:
        return page.STATUS_OLD, f"{age} days old, limit {limit}"
    return page.STATUS_OK, ""


def _text(value: Any) -> str | None:
    """Return a scalar as display text, or None when it is not one value."""
    if value is None or isinstance(value, (dict, list)):
        return None
    if isinstance(value, bool):
        return "yes" if value else "no"
    if isinstance(value, float):
        return repr(value)
    text = str(value).strip()
    return text or None


def _need(obj: Any, keys: set[str], required: set[str], where: str) -> dict[str, Any]:
    if not isinstance(obj, dict):
        raise DashboardError(f"{where} must be a JSON object")
    extra = set(obj) - keys
    if extra:
        raise DashboardError(f"{where} has unknown keys: {', '.join(sorted(extra))}")
    gone = required - set(obj)
    if gone:
        raise DashboardError(f"{where} lacks keys: {', '.join(sorted(gone))}")
    for key in ("title", "name", "source", "path", "unit", "date_path", "rows_path", "key", "notice"):
        if key in obj and not isinstance(obj[key], str):
            raise DashboardError(f"{where}.{key} must be a string")
    if "max_age_days" in obj:
        limit = obj["max_age_days"]
        if isinstance(limit, bool) or not isinstance(limit, int) or limit < 0:
            raise DashboardError(f"{where}.max_age_days must be a whole number of days, 0 or more")
    return obj


class Builder:
    """Resolves one definition against its project folder into a `page.Page`."""

    def __init__(self, project: Path, today: dt.date) -> None:
        self.project = project
        self.today = today
        self.cache: dict[str, Loaded] = {}

    def source(self, rel: str) -> Loaded:
        if rel not in self.cache:
            self.cache[rel] = _read(self.project, rel)
        return self.cache[rel]

    def field(self, spec: dict[str, Any]) -> page.FieldRow:
        src = self.source(spec["source"])
        when, basis, problem = (src.modified, "", "")
        value: str | None = None
        if src.error:
            status, reason = page.STATUS_MISSING, src.error
        else:
            when, basis, problem = _file_date(src, spec.get("date_path"))
            found, raw = lookup(src.data, spec["path"])
            value = _text(raw) if found else None
            if not found:
                status, reason = page.STATUS_MISSING, f"no value at {spec['path']!r}"
            elif value is None:
                status, reason = page.STATUS_MISSING, "empty or not a single value"
            else:
                status, reason = _age_status(when, problem, spec["max_age_days"], self.today)
        return page.FieldRow(
            name=spec["name"], value=value or "", unit=spec.get("unit", ""),
            status=status, reason=reason, source=spec["source"],
            file_date=when.isoformat() if when else "unknown", date_basis=basis,
            max_age_days=spec["max_age_days"],
        )

    def table(self, spec: dict[str, Any], where: str) -> page.TableBlock:
        columns = spec["columns"]
        if not isinstance(columns, list) or not columns:
            raise DashboardError(f"{where}.columns must be a non-empty list")
        cols = [_need(c, _COLUMN_KEYS, _COLUMN_KEYS, f"{where}.columns[{i}]") for i, c in enumerate(columns)]
        src = self.source(spec["source"])
        rows: list[tuple[str, ...]] = []
        when, basis = (src.modified, "")
        if src.error:
            status, reason = page.STATUS_MISSING, src.error
        else:
            when, basis, problem = _file_date(src, spec.get("date_path"))
            found, raw = lookup(src.data, spec.get("rows_path", ""))
            if not found or not isinstance(raw, list) or not raw:
                status, reason = page.STATUS_MISSING, "no rows"
            else:
                empty: list[str] = []
                for item in raw:
                    texts = [_text(v) if ok else None for ok, v in (lookup(item, c["key"]) for c in cols)]
                    for col, text in zip(cols, texts):
                        if text is None and col["name"] not in empty:
                            empty.append(col["name"])
                    rows.append(tuple(t or "-" for t in texts))
                if empty:
                    status, reason = page.STATUS_MISSING, "no value in column " + ", ".join(empty)
                else:
                    status, reason = _age_status(when, problem, spec["max_age_days"], self.today)
        return page.TableBlock(
            columns=tuple(c["name"] for c in cols), rows=tuple(rows), status=status,
            reason=reason, source=spec["source"],
            file_date=when.isoformat() if when else "unknown", date_basis=basis,
            max_age_days=spec["max_age_days"],
        )

    def build(self, definition: Any) -> page.Page:
        top = _need(definition, _TOP_KEYS, {"title", "sections"}, "definition")
        sections_in = top["sections"]
        if not isinstance(sections_in, list) or not sections_in:
            raise DashboardError("definition.sections must be a non-empty list")
        # Check every source path before reading any file (refuse early, whole).
        for i, sec in enumerate(sections_in):
            where = f"sections[{i}]"
            _need(sec, _SECTION_KEYS, {"title"}, where)
            if ("fields" in sec) == ("table" in sec):
                raise DashboardError(f"{where} must hold exactly one of fields or table")
            if "fields" in sec:
                if not isinstance(sec["fields"], list) or not sec["fields"]:
                    raise DashboardError(f"{where}.fields must be a non-empty list")
                for j, f in enumerate(sec["fields"]):
                    _need(f, _FIELD_KEYS, {"name", "source", "path", "max_age_days"}, f"{where}.fields[{j}]")
                    resolve_source(self.project, f["source"])
            else:
                _need(sec["table"], _TABLE_KEYS, {"source", "columns", "max_age_days"}, f"{where}.table")
                resolve_source(self.project, sec["table"]["source"])
        sections: list[page.Section] = []
        for i, sec in enumerate(sections_in):
            fields = tuple(self.field(f) for f in sec.get("fields", []))
            table = self.table(sec["table"], f"sections[{i}].table") if "table" in sec else None
            sections.append(page.Section(title=sec["title"], fields=fields, table=table))
        return page.Page(
            title=top["title"], notice=top.get("notice", ""),
            today=self.today.isoformat(), sections=tuple(sections),
        )


def make(definition_path: Path, project: Path | None, today: dt.date, probe_url: str | None) -> str:
    """Return the page text for one definition; raise DashboardError to refuse.

    Test: `test_make_dashboard.DeterminismTests.test_same_input_gives_same_bytes`
    """
    definition_path = Path(os.path.realpath(definition_path))
    root = Path(os.path.realpath(project)) if project else definition_path.parent
    if not root.is_dir():
        raise DashboardError("the project folder does not exist")
    if root not in definition_path.parents:
        raise DashboardError("the definition must sit inside the project folder")
    try:
        definition = json.loads(definition_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, ValueError) as exc:
        raise DashboardError(f"cannot read the definition ({type(exc).__name__})") from exc
    built = Builder(root, today).build(definition)
    if probe_url is not None:
        if not _PROBE_URL.match(probe_url):
            raise DashboardError("--probe-url must be http:// (the listener speaks no TLS), a host, and a plain path")
        return page.render_probe(built, probe_url)
    text = page.render_page(built)
    problems = page.find_unsafe(text)
    if problems:
        raise DashboardError("refusing an unsafe page: " + "; ".join(problems))
    return text


def write_atomic(out: Path, text: str) -> None:
    """Write `text` to `out` through a fresh temporary file and one rename.

    Why: a fixed temporary name would follow a planted symlink out of the folder.
    What: `mkstemp` creates a new file with an unpredictable name (O_EXCL), and
    `os.replace` renames it over `out`, replacing a symlink rather than following it.
    The file is set to mode 0600, whatever the umask or the old file's mode.
    Test: `test_make_dashboard.WriteTests.test_planted_temp_symlink_is_not_followed`
    """
    fd, tmp = tempfile.mkstemp(dir=out.parent, prefix=f".{out.name}.", suffix=".tmp")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            os.fchmod(handle.fileno(), 0o600)  # mkstemp's mode is cut by the umask
            handle.write(text)
        os.replace(tmp, out)
    except BaseException:
        if os.path.lexists(tmp):
            os.unlink(tmp)
        raise


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Make one static HTML dashboard page.")
    parser.add_argument("definition", type=Path, help="dashboard definition (JSON)")
    parser.add_argument("--project", type=Path, help="project folder; default: the definition's folder")
    parser.add_argument("--today", help="date ages are measured on, YYYY-MM-DD; default: today in UTC")
    parser.add_argument("--out", type=Path, help="output file; default dashboard.html (probe.html with --probe-url)")
    parser.add_argument("--probe-url", help="probe mode: base URL of the request listener")
    args = parser.parse_args(argv)
    try:
        today = dt.date.fromisoformat(args.today) if args.today else utc_today()
    except ValueError:
        print("make_dashboard: --today must be YYYY-MM-DD", file=sys.stderr)
        return 2
    default_name = PROBE_NAME if args.probe_url is not None else PAGE_NAME
    out = args.out or args.definition.parent / default_name
    if args.probe_url is not None and out.name.casefold() == PAGE_NAME:
        # The probe page holds scripts; it must never overwrite the normal page,
        # also under another letter case on a case-insensitive file system.
        print(f"make_dashboard: refused: --probe-url may not write {PAGE_NAME}", file=sys.stderr)
        return 2
    try:
        text = make(args.definition, args.project, today, args.probe_url)
    except DashboardError as exc:
        print(f"make_dashboard: refused: {exc}", file=sys.stderr)
        return 2
    write_atomic(out, text)
    print(f"make_dashboard: wrote {out.name}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
