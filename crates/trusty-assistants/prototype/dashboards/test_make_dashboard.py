"""Tests for the generic dashboard maker. Every fixture is made up in a temp folder.

Run from this folder: `python3 -m unittest`.
"""

from __future__ import annotations

import datetime as dt
import io
import json
import os
import re
import shutil
import tempfile
import time
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

import dashboard_html
import make_dashboard
import probe_listener

HERE = Path(__file__).resolve().parent
TODAY = dt.date(2030, 6, 30)

# Stored reversed so this file does not hold the words it searches for.
_REVERSED_TERMS = ("htlaeh", "lacidem", "tneitap", "bal", "doolb", "rotcod", "sisongaid", "tegdub")
TERMS = tuple(t[::-1] for t in _REVERSED_TERMS)


def _write(path: Path, data: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    if isinstance(data, str):
        path.write_text(data, encoding="utf-8")
    else:
        path.write_text(json.dumps(data), encoding="utf-8")


class Fixture:
    """A made-up project: a counter file, a stale file, a CSV series."""

    def __init__(self, root: Path) -> None:
        self.root = root
        _write(root / "data" / "counts.json", {"as_of": "2030-06-28", "widgets": {"built": 42, "shipped": 40}})
        _write(root / "data" / "stale.json", {"as_of": "2030-01-01", "queue": 7})
        _write(root / "data" / "series.csv", "week,alpha,beta\n2030-06-16,1,2\n2030-06-23,3,4\n")
        self.definition = {
            "title": "Widget board",
            "notice": "MADE-UP DATA",
            "sections": [
                {"title": "Counts", "fields": [
                    {"name": "Built", "source": "data/counts.json", "path": "widgets.built",
                     "max_age_days": 7, "date_path": "as_of", "unit": "units"},
                    {"name": "Returned", "source": "data/counts.json", "path": "widgets.returned",
                     "max_age_days": 7, "date_path": "as_of"},
                    {"name": "Queue", "source": "data/stale.json", "path": "queue",
                     "max_age_days": 30, "date_path": "as_of"},
                    {"name": "Absent", "source": "data/none.json", "path": "x", "max_age_days": 1},
                ]},
                {"title": "Series", "table": {
                    "source": "data/series.csv", "max_age_days": 14, "date_path": "-1.week",
                    "columns": [{"name": "Week", "key": "week"}, {"name": "Alpha", "key": "alpha"},
                                {"name": "Beta", "key": "beta"}]}},
            ],
        }
        self.def_path = root / "dashboard.json"
        _write(self.def_path, self.definition)

    def set_sources(self, *sources: str) -> None:
        self.definition["sections"][0]["fields"][0]["source"] = sources[0]
        _write(self.def_path, self.definition)

    def make(self, **kw: object) -> str:
        return make_dashboard.make(self.def_path, None, kw.get("today", TODAY), kw.get("probe_url"))


class TempCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        base = Path(os.path.realpath(self._tmp.name))
        self.outside = base / "outside"
        _write(self.outside / "other.json", {"secret": 1})
        self.fx = Fixture(base / "project")

    def tearDown(self) -> None:
        self._tmp.cleanup()


class RefusalTests(TempCase):
    """Sources outside the project folder are refused, and nothing is written."""

    def assert_refused(self, source: str) -> None:
        self.fx.set_sources(source)
        out = self.fx.root / "dashboard.html"
        with redirect_stderr(io.StringIO()) as err:
            code = make_dashboard.main([str(self.fx.def_path), "--today", TODAY.isoformat(), "--out", str(out)])
        self.assertEqual(code, 2, source)
        self.assertIn("refused", err.getvalue())
        self.assertFalse(out.exists(), f"a page was written for {source!r}")

    def test_parent_segment_is_refused(self) -> None:
        self.assert_refused("../outside/other.json")
        self.assert_refused("data/../../outside/other.json")

    def test_absolute_path_is_refused(self) -> None:
        self.assert_refused(str(self.outside / "other.json"))

    def test_symlinked_file_out_of_the_project_is_refused(self) -> None:
        (self.fx.root / "data" / "link.json").symlink_to(self.outside / "other.json")
        self.assert_refused("data/link.json")

    def test_symlinked_folder_out_of_the_project_is_refused(self) -> None:
        (self.fx.root / "ext").symlink_to(self.outside, target_is_directory=True)
        self.assert_refused("ext/other.json")

    def test_dangling_symlink_out_of_the_project_is_refused(self) -> None:
        (self.fx.root / "data" / "gone.json").symlink_to(self.outside / "never.json")
        self.assert_refused("data/gone.json")

    def test_other_file_types_are_refused(self) -> None:
        self.assert_refused("data/notes.txt")

    def test_symlink_inside_the_project_is_allowed(self) -> None:
        (self.fx.root / "data" / "alias.json").symlink_to(self.fx.root / "data" / "counts.json")
        self.fx.set_sources("data/alias.json")
        self.assertIn("42 units", self.fx.make())

    def test_resolve_source_refuses_directly(self) -> None:
        for bad in ("", "/etc/hosts.json", "..", "a/../../b.json", "C:/x.json", None):
            with self.assertRaises(make_dashboard.DashboardError, msg=repr(bad)):
                make_dashboard.resolve_source(self.fx.root, bad)


class MarkTests(TempCase):
    """Each value is ok, missing or old, with its source file and date beside it."""

    def build(self) -> dashboard_html.Page:
        builder = make_dashboard.Builder(self.fx.root, TODAY)
        return builder.build(self.fx.definition)

    def rows(self) -> dict[str, dashboard_html.FieldRow]:
        return {r.name: r for r in self.build().sections[0].fields}

    def test_fresh_value_is_ok_with_source_and_date(self) -> None:
        row = self.rows()["Built"]
        self.assertEqual((row.status, row.value, row.source, row.file_date),
                         ("ok", "42", "data/counts.json", "2030-06-28"))

    def test_missing_path_and_missing_file_are_marked_missing(self) -> None:
        rows = self.rows()
        self.assertEqual(rows["Returned"].status, "missing")
        self.assertEqual(rows["Absent"].status, "missing")
        self.assertEqual(rows["Absent"].reason, "file not found")

    def test_value_past_its_age_limit_is_marked_old(self) -> None:
        row = self.rows()["Queue"]
        self.assertEqual((row.status, row.value), ("old", "7"))
        self.assertIn("180 days old, limit 30", row.reason)

    def test_file_time_is_used_without_a_date_path(self) -> None:
        stamp = dt.datetime(2030, 3, 1, 12, tzinfo=dt.timezone.utc).timestamp()
        os.utime(self.fx.root / "data" / "stale.json", (stamp, stamp))
        del self.fx.definition["sections"][0]["fields"][2]["date_path"]
        row = self.rows()["Queue"]
        self.assertEqual((row.status, row.file_date, row.date_basis), ("old", "2030-03-01", "file modified"))

    def test_table_reads_csv_rows_and_its_date(self) -> None:
        table = self.build().sections[1].table
        assert table is not None
        self.assertEqual(table.rows, (("2030-06-16", "1", "2"), ("2030-06-23", "3", "4")))
        self.assertEqual((table.status, table.file_date), ("ok", "2030-06-23"))

    def test_page_shows_the_marks_and_sources(self) -> None:
        text = self.fx.make()
        for needle in ("st-missing", "st-old", "data/counts.json", "2030-06-28", "MADE-UP DATA",
                       "2 ok, 2 missing, 1 old"):
            self.assertIn(needle, text)

    def test_absent_table_cell_marks_the_table_missing(self) -> None:
        cols = self.fx.definition["sections"][1]["table"]["columns"]
        cols.append({"name": "Gamma", "key": "gamma"})
        table = self.build().sections[1].table
        assert table is not None
        self.assertEqual((table.status, table.reason), ("missing", "no value in column Gamma"))

    def test_csv_with_byte_order_mark_reads_first_column(self) -> None:
        _write(self.fx.root / "data" / "series.csv", "\ufeffweek,alpha,beta\n2030-06-16,1,2\n")
        table = self.build().sections[1].table
        assert table is not None
        self.assertEqual(table.rows[0][0], "2030-06-16")

    def test_float_keeps_full_precision(self) -> None:
        _write(self.fx.root / "data" / "counts.json", {"as_of": "2030-06-28", "widgets": {"built": 1234567.8}})
        self.assertEqual(self.rows()["Built"].value, "1234567.8")

    def test_unreadable_file_is_marked_and_page_still_written(self) -> None:
        (self.fx.root / "data" / "counts.json").write_bytes(b"{\xff not json")
        out = self.fx.root / "dashboard.html"
        with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            code = make_dashboard.main([str(self.fx.def_path), "--today", TODAY.isoformat(), "--out", str(out)])
        self.assertEqual(code, 0)
        self.assertIn('missing<span class="why">file unreadable</span>', out.read_text(encoding="utf-8"))

    def test_unknown_keys_are_refused(self) -> None:
        self.fx.definition["sections"][0]["fields"][0]["colour"] = "red"
        with self.assertRaises(make_dashboard.DashboardError):
            self.build()


class PageSafetyTests(TempCase):
    """The normal page holds no script, no event handler and no remote URL."""

    def test_normal_page_holds_no_script_or_remote_url(self) -> None:
        text = self.fx.make()
        self.assertNotRegex(text, re.compile(r"<\s*script", re.I))
        self.assertNotRegex(text, re.compile(r"<[^>]*\son[a-z]+\s*=", re.I))
        self.assertNotRegex(text, re.compile(r"javascript:", re.I))
        self.assertNotRegex(text, re.compile(r"https?://|(src|href)\s*=|url\(|@import", re.I))
        self.assertNotRegex(text, re.compile(r"<\s*(img|link|iframe|object|embed|form|base)\b", re.I))
        self.assertIn("<meta http-equiv=\"Content-Security-Policy\" content=\"default-src &#x27;none&#x27;;", text)
        self.assertEqual(dashboard_html.find_unsafe(text), [])

    def test_values_are_escaped(self) -> None:
        _write(self.fx.root / "data" / "counts.json",
               {"as_of": "2030-06-28", "widgets": {"built": "<script>x()</script><img src=//e.x onerror=y>"}})
        text = self.fx.make()
        self.assertNotIn("<script", text)
        self.assertNotIn("<img", text)
        self.assertIn("&lt;script&gt;", text)

    def test_checker_catches_unsafe_pages(self) -> None:
        good = self.fx.make()
        for bad in (good.replace("</body>", "<script>1</script></body>"),
                    good.replace("<main>", '<main class="a" onclick="x">'),
                    good.replace("</body>", '<img src="http://e.x/a.png"></body>'),
                    good.replace("*{box-sizing", "body{background:url(http://e.x/b.png)}*{box-sizing"),
                    good.replace("Content-Security-Policy", "refresh")):
            self.assertNotEqual(dashboard_html.find_unsafe(bad), [])


class ProbeTests(TempCase):
    def test_probe_page_references_the_given_url(self) -> None:
        text = self.fx.make(probe_url="http://192.0.2.10:8765")
        self.assertIn('<img src="http://192.0.2.10:8765/probe/image.png"', text)
        self.assertIn('<script src="http://192.0.2.10:8765/probe/script.js">', text)
        self.assertIn("/probe/inline-script", text)
        self.assertNotIn("Content-Security-Policy", text)

    def test_probe_url_must_be_plain_http(self) -> None:
        for bad in ("javascript:alert(1)", "http://h/a'b", "ftp://h/", "http://h/<x>",
                    "https://192.0.2.10:8765"):
            with self.assertRaises(make_dashboard.DashboardError, msg=bad):
                self.fx.make(probe_url=bad)

    def test_probe_may_not_write_the_normal_page(self) -> None:
        out = self.fx.root / "dashboard.html"
        with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            code = make_dashboard.main([str(self.fx.def_path), "--today", TODAY.isoformat(),
                                        "--probe-url", "http://192.0.2.10:8765", "--out", str(out)])
        self.assertEqual(code, 2)
        self.assertFalse(out.exists())

    def test_probe_refuses_the_reserved_name_in_any_case(self) -> None:
        page = self.fx.root / "dashboard.html"
        page.write_text("normal page", encoding="utf-8")
        for name in ("Dashboard.html", "DASHBOARD.HTML", "dashboard.Html"):
            with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                code = make_dashboard.main([str(self.fx.def_path), "--today", TODAY.isoformat(), "--probe-url",
                                            "http://192.0.2.10:8765", "--out", str(self.fx.root / name)])
            self.assertEqual(code, 2, name)
            self.assertEqual(page.read_text(encoding="utf-8"), "normal page", name)

    def test_cli_probe_mode_writes_probe_html(self) -> None:
        with redirect_stdout(io.StringIO()):
            code = make_dashboard.main([str(self.fx.def_path), "--today", TODAY.isoformat(),
                                        "--probe-url", "http://192.0.2.10:8765"])
        self.assertEqual(code, 0)
        self.assertTrue((self.fx.root / "probe.html").is_file())


class DeterminismTests(TempCase):
    def test_same_input_gives_same_bytes(self) -> None:
        outs = []
        for name in ("one.html", "two.html"):
            out = self.fx.root / name
            with redirect_stdout(io.StringIO()):
                code = make_dashboard.main([str(self.fx.def_path), "--today", TODAY.isoformat(), "--out", str(out)])
            self.assertEqual(code, 0)
            outs.append(out.read_bytes())
        self.assertEqual(outs[0], outs[1])
        self.assertNotIn(str(self.fx.root).encode(), outs[0], "the page must not name a local path")


class WriteTests(TempCase):
    def test_planted_temp_symlink_is_not_followed(self) -> None:
        target = self.outside / "other.json"
        before = target.read_bytes()
        (self.fx.root / ".dashboard.html.tmp").symlink_to(target)
        with redirect_stdout(io.StringIO()):
            code = make_dashboard.main([str(self.fx.def_path), "--today", TODAY.isoformat()])
        self.assertEqual(code, 0)
        self.assertEqual(target.read_bytes(), before)
        out = self.fx.root / "dashboard.html"
        self.assertFalse(out.is_symlink())
        self.assertIn("Widget board", out.read_text(encoding="utf-8"))


    def test_output_mode_is_0600_on_create_and_overwrite(self) -> None:
        out = self.fx.root / "dashboard.html"
        saved = os.umask(0o277)  # would leave a new file at 0400
        try:
            for step in ("create", "overwrite"):
                with redirect_stdout(io.StringIO()):
                    code = make_dashboard.main([str(self.fx.def_path), "--today", TODAY.isoformat()])
                self.assertEqual(code, 0)
                self.assertEqual(out.stat().st_mode & 0o777, 0o600, step)
                out.chmod(0o644)
        finally:
            os.umask(saved)


class DateTests(TempCase):
    """One zone (UTC) for every date; future and unparseable dates are missing."""

    def queue(self, today: dt.date = TODAY) -> dashboard_html.FieldRow:
        return make_dashboard.Builder(self.fx.root, today).build(self.fx.definition).sections[0].fields[2]

    def set_queue_date(self, raw: str) -> None:
        _write(self.fx.root / "data" / "stale.json", {"as_of": raw, "queue": 7})

    def test_parse_date_reads_full_iso_values(self) -> None:
        parse = make_dashboard.parse_date
        self.assertEqual(parse("2030-06-28"), dt.date(2030, 6, 28))
        self.assertEqual(parse("2030-06-28T23:30:00-05:00"), dt.date(2030, 6, 29))
        self.assertEqual(parse("2030-06-28T23:30:00"), dt.date(2030, 6, 28))
        for bad in ("2030-06-28junk", "2030-06-28 is the date", "28/06/2030", 20300628, None):
            self.assertIsNone(parse(bad), repr(bad))

    def test_trailing_junk_date_is_marked_missing(self) -> None:
        self.set_queue_date("2030-06-28junk")
        row = self.queue()
        self.assertEqual((row.status, row.reason), ("missing", "date unreadable"))

    def test_extreme_offset_is_marked_missing_without_a_crash(self) -> None:
        for raw in ("0001-01-01T00:00:00+23:59", "9999-12-31T23:59:59-23:59"):
            self.set_queue_date(raw)
            row = self.queue()
            self.assertEqual((row.status, row.reason), ("missing", "date unreadable"), raw)

    def test_future_date_is_marked_missing(self) -> None:
        self.set_queue_date("2030-07-02")
        row = self.queue()
        self.assertEqual((row.status, row.reason), ("missing", "date in the future"))

    def _with_zone(self, zone: str) -> None:
        os.environ["TZ"] = zone
        time.tzset()

    @staticmethod
    def _restore_zone(saved: str | None) -> None:
        if saved is None:
            os.environ.pop("TZ", None)
        else:
            os.environ["TZ"] = saved
        time.tzset()

    def _queue_by_file_time(self, stamp: float) -> None:
        field = self.fx.definition["sections"][0]["fields"][2]
        del field["date_path"]
        field["max_age_days"] = 0
        _write(self.fx.def_path, self.fx.definition)
        os.utime(self.fx.root / "data" / "stale.json", (stamp, stamp))

    def test_pinned_today_and_file_time_across_a_day_edge(self) -> None:
        late = dt.datetime(2030, 6, 30, 23, 30, tzinfo=dt.timezone.utc).timestamp()
        self._queue_by_file_time(late)
        saved = os.environ.get("TZ")
        try:
            for zone in ("Etc/GMT+12", "Etc/GMT-14", "UTC"):
                self._with_zone(zone)
                row = self.queue(dt.date(2030, 6, 30))
                self.assertEqual((row.file_date, row.status), ("2030-06-30", "ok"), zone)
        finally:
            self._restore_zone(saved)

    def test_default_today_and_file_time_share_utc(self) -> None:
        self._queue_by_file_time(time.time())
        saved = os.environ.get("TZ")
        try:
            for zone in ("Etc/GMT+12", "Etc/GMT-14"):
                self._with_zone(zone)
                out = self.fx.root / "dashboard.html"
                with redirect_stdout(io.StringIO()):
                    self.assertEqual(make_dashboard.main([str(self.fx.def_path), "--out", str(out)]), 0)
                utc_day = dt.datetime.now(dt.timezone.utc).date().isoformat()
                text = out.read_text(encoding="utf-8")
                self.assertIn(f"Ages measured on {utc_day}.", text, zone)
                self.assertIn("1 ok, 4 missing, 0 old", text, zone)
        finally:
            self._restore_zone(saved)


class ListenerTests(unittest.TestCase):
    def test_log_line_is_one_tab_separated_line(self) -> None:
        when = dt.datetime(2030, 6, 30, 1, 2, 3, tzinfo=dt.timezone.utc)
        line = probe_listener.log_line(when, "GET", "/probe/image.png", "Agent\nX\tY")
        self.assertEqual(line, "2030-06-30T01:02:03Z\tGET\t/probe/image.png\tAgent X Y\n")


class ExamplePagesTests(unittest.TestCase):
    """Each committed example page is safe and matches a fresh build of its definition."""

    def test_example_pages_are_current_and_safe(self) -> None:
        pages = sorted((HERE / "examples").glob("*/dashboard.html"))
        self.assertGreaterEqual(len(pages), 1)
        for html_path in pages:
            text = html_path.read_text(encoding="utf-8")
            self.assertEqual(dashboard_html.find_unsafe(text), [], html_path.parent.name)
            match = re.search(r"Ages measured on (\d{4}-\d{2}-\d{2})\.", text)
            assert match is not None
            fresh = make_dashboard.make(html_path.parent / "dashboard.json", None,
                                        dt.date.fromisoformat(match.group(1)), None)
            self.assertEqual(fresh, text, f"rebuild {html_path.parent.name}/dashboard.html")


class ReuseTests(unittest.TestCase):
    """One generator builds every example, each into one self-contained file."""

    def test_each_example_builds_into_one_file_with_no_network_fetch(self) -> None:
        examples = sorted(p.parent for p in (HERE / "examples").glob("*/dashboard.json"))
        self.assertGreaterEqual(len(examples), 2)
        titles = set()
        for example in examples:
            with self.subTest(example=example.name), tempfile.TemporaryDirectory() as tmp:
                project = Path(tmp) / "project"
                shutil.copytree(example, project, ignore=shutil.ignore_patterns("*.html", "__pycache__"))
                before = set(project.rglob("*"))
                committed = (example / "dashboard.html").read_text(encoding="utf-8")
                match = re.search(r"Ages measured on (\d{4}-\d{2}-\d{2})\.", committed)
                assert match is not None
                with redirect_stdout(io.StringIO()):
                    code = make_dashboard.main([str(project / "dashboard.json"), "--today", match.group(1)])
                self.assertEqual(code, 0)
                self.assertEqual(set(project.rglob("*")) - before, {project / "dashboard.html"})
                text = (project / "dashboard.html").read_text(encoding="utf-8")
                self.assertTrue(text.startswith("<!DOCTYPE html>"))
                self.assertTrue(text.endswith("</html>\n"))
                self.assertNotRegex(text, re.compile(
                    r"""\b(src|href)\s*=\s*["']?\s*(https?:)?//|url\(|@import|<\s*(script|link)\b"""
                    r"""|\bfetch\s*\(|XMLHttpRequest""", re.I))
                titles.add(re.search(r"<title>(.*?)</title>", text).group(1))
        self.assertEqual(len(titles), len(examples))


class ReadmeTests(unittest.TestCase):
    def read(self, rel: str) -> str:
        return " ".join((HERE / rel).read_text(encoding="utf-8").split())

    def test_probe_page_data_exposure_is_stated(self) -> None:
        text = self.read("README.md")
        self.assertIn("a script served from the probe address can read every value", text)
        self.assertNotIn("from any definition", text)

    def test_example_copy_step_names_no_machine_type(self) -> None:
        pages = sorted((HERE / "examples").glob("*/README.md"))
        self.assertTrue(pages)
        for path in pages:
            self.assertNotIn("On the Mac", path.read_text(encoding="utf-8"), path.parent.name)


class GenericTermsTests(unittest.TestCase):
    """The generic part (this folder, minus examples/) names no subject-specific term."""

    def generic_files(self) -> list[Path]:
        files = []
        for path in sorted(HERE.rglob("*")):
            rel = path.relative_to(HERE).parts
            if rel[0] == "examples" or "__pycache__" in rel or not path.is_file():
                continue
            files.append(path)
        return files

    def hits(self, text: str) -> list[str]:
        low = text.lower()
        return [t for t in TERMS if t in low]

    def test_scanner_finds_a_planted_term(self) -> None:
        self.assertEqual(self.hits("A " + TERMS[0].upper() + " board"), [TERMS[0]])

    def test_generic_folder_holds_no_subject_term(self) -> None:
        files = self.generic_files()
        self.assertGreaterEqual(len(files), 4)
        for path in files:
            rel = str(path.relative_to(HERE))
            self.assertEqual(self.hits(rel), [], f"file name {rel}")
            self.assertEqual(self.hits(path.read_text(encoding="utf-8")), [], f"content of {rel}")


if __name__ == "__main__":
    unittest.main()
