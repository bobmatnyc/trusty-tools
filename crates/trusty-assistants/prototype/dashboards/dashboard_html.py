"""Render a dashboard as one static HTML page with no script and no remote load.

Why: the page opens in a file preview whose script and network behaviour is
untested, so the page must be safe on its own, whatever the viewer does.
What: `render_page` builds the page from resolved rows, escapes every value
and carries a Content-Security-Policy meta of `default-src 'none'` plus inline
style. `find_unsafe` re-checks a finished page against a tag and attribute
allowlist. `render_probe` builds the viewer probe, which loads a remote image
and a script on purpose.
Test: `test_make_dashboard.PageSafetyTests`, `test_make_dashboard.ProbeTests`
"""

from __future__ import annotations

import html
import re
from dataclasses import dataclass

CSP = "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'"

STATUS_OK = "ok"
STATUS_OLD = "old"
STATUS_MISSING = "missing"


@dataclass(frozen=True)
class FieldRow:
    """One resolved value, ready to print."""

    name: str
    value: str
    unit: str
    status: str
    reason: str
    source: str
    file_date: str
    date_basis: str
    max_age_days: int


@dataclass(frozen=True)
class TableBlock:
    """One resolved table: every cell comes from the same source file."""

    columns: tuple[str, ...]
    rows: tuple[tuple[str, ...], ...]
    status: str
    reason: str
    source: str
    file_date: str
    date_basis: str
    max_age_days: int


@dataclass(frozen=True)
class Section:
    """A titled group holding either field rows or one table."""

    title: str
    fields: tuple[FieldRow, ...]
    table: TableBlock | None


@dataclass(frozen=True)
class Page:
    """Everything the page shows; `today` is the date the ages are measured on."""

    title: str
    notice: str
    today: str
    sections: tuple[Section, ...]


CSS = """
:root{color-scheme:light dark;--bg:#ffffff;--fg:#1d1d1f;--muted:#5f6368;
--line:#d0d4d9;--ok:#1b7f3b;--old:#9a5700;--missing:#b3261e;--band:#fff4ce}
@media (prefers-color-scheme:dark){:root{--bg:#121212;--fg:#ececec;
--muted:#a6aaae;--line:#3a3d41;--ok:#6fd08c;--old:#f0b354;--missing:#ff8a80;
--band:#3b3214}}
*{box-sizing:border-box}
html{-webkit-text-size-adjust:100%;text-size-adjust:100%}
body{margin:0;background:var(--bg);color:var(--fg);
font:17px/1.45 -apple-system,system-ui,sans-serif;
padding:max(1rem,env(safe-area-inset-top)) max(1rem,env(safe-area-inset-right))
2rem max(1rem,env(safe-area-inset-left))}
header,main,footer{max-width:72rem;margin:0 auto}
h1{font-size:1.6rem;line-height:1.2;margin:.3rem 0}
h2{font-size:1.2rem;margin:.2rem 0 .6rem}
.notice{display:inline-block;margin:.4rem 0;padding:.35rem .7rem;
border:2px solid var(--missing);background:var(--band);font-weight:700}
.meta{color:var(--muted);margin:.3rem 0 1rem}
section{border:1px solid var(--line);border-radius:12px;padding:.75rem 1rem;
margin:0 0 1.25rem;min-width:0}
.scroll{overflow-x:auto;-webkit-overflow-scrolling:touch;max-width:100%}
table{border-collapse:collapse;width:100%;min-width:36rem}
th,td{text-align:left;padding:.5rem .6rem;border-bottom:1px solid var(--line);
vertical-align:top;white-space:nowrap}
th{font-size:.85rem;color:var(--muted);font-weight:600}
td.v{font-weight:600;font-variant-numeric:tabular-nums}
.st{font-weight:700}
.st-ok{color:var(--ok)}
.st-old{color:var(--old)}
.st-missing{color:var(--missing)}
.why{display:block;font-weight:400;font-size:.8rem;color:var(--muted)}
.src{font-size:.9rem;color:var(--muted);margin:.5rem 0 0}
footer{color:var(--muted);font-size:.85rem;margin-top:1.5rem}
@media (max-width:600px){body{font-size:16px}th,td{padding:.4rem .45rem}}
"""

_ALLOWED_TAGS = frozenset(
    "html head meta title style body header main footer section h1 h2 p div "
    "table thead tbody tr th td span strong".split()
)
_ALLOWED_ATTRS = frozenset("lang charset http-equiv content name class scope".split())
_TAG = re.compile(r"<\s*(/?)\s*([a-zA-Z][a-zA-Z0-9-]*)([^>]*)>")
_ATTR = re.compile(r"([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*(?:=\s*(\"[^\"]*\"|'[^']*'|[^\s\"'>]+))?")
_STYLE_BODY = re.compile(r"<style>(.*?)</style>", re.S | re.I)


def _e(text: str) -> str:
    """Escape text for HTML element content and quoted attributes."""
    return html.escape(text, quote=True)


def _status_cell(status: str, reason: str) -> str:
    why = f'<span class="why">{_e(reason)}</span>' if reason else ""
    return f'<td class="st st-{_e(status)}">{_e(status)}{why}</td>'


def _counts(page: Page) -> dict[str, int]:
    counts = {STATUS_OK: 0, STATUS_MISSING: 0, STATUS_OLD: 0}
    for section in page.sections:
        for row in section.fields:
            counts[row.status] += 1
        if section.table is not None:
            counts[section.table.status] += 1
    return counts


def _fields_html(rows: tuple[FieldRow, ...]) -> list[str]:
    out = [
        '<div class="scroll"><table>',
        '<thead><tr><th scope="col">Name</th><th scope="col">Value</th>'
        '<th scope="col">Status</th><th scope="col">Source file</th>'
        '<th scope="col">File date</th><th scope="col">Age limit</th></tr></thead>',
        "<tbody>",
    ]
    for row in rows:
        value = f"{row.value} {row.unit}".strip() if row.value else "-"
        out.append(
            f"<tr><td>{_e(row.name)}</td><td class=\"v\">{_e(value)}</td>"
            f"{_status_cell(row.status, row.reason)}<td>{_e(row.source)}</td>"
            f"<td>{_e(row.file_date)}<span class=\"why\">{_e(row.date_basis)}</span></td>"
            f"<td>{row.max_age_days} days</td></tr>"
        )
    out.append("</tbody></table></div>")
    return out


def _table_html(block: TableBlock) -> list[str]:
    head = "".join(f'<th scope="col">{_e(c)}</th>' for c in block.columns)
    out = ['<div class="scroll"><table>', f"<thead><tr>{head}</tr></thead>", "<tbody>"]
    for row in block.rows:
        out.append("<tr>" + "".join(f'<td class="v">{_e(c)}</td>' for c in row) + "</tr>")
    out.append("</tbody></table></div>")
    reason = f" ({block.reason})" if block.reason else ""
    out.append(
        f'<p class="src">Status: <span class="st st-{_e(block.status)}">{_e(block.status)}</span>'
        f"{_e(reason)}. Source file: {_e(block.source)}, file date {_e(block.file_date)}"
        f" ({_e(block.date_basis)}), age limit {block.max_age_days} days.</p>"
    )
    return out


def _body(page: Page, extra_head: str) -> list[str]:
    counts = _counts(page)
    total = sum(counts.values())
    out = [
        "<header>",
        f"<h1>{_e(page.title)}</h1>",
    ]
    if page.notice:
        out.append(f'<p class="notice">{_e(page.notice)}</p>')
    out.append(
        f'<p class="meta">Ages measured on {_e(page.today)}. {total} entries: '
        f"{counts[STATUS_OK]} ok, {counts[STATUS_MISSING]} missing, "
        f"{counts[STATUS_OLD]} old.</p>"
    )
    out.append("</header>")
    out.append(extra_head)
    out.append("<main>")
    for section in page.sections:
        out.append("<section>")
        out.append(f"<h2>{_e(section.title)}</h2>")
        if section.fields:
            out.extend(_fields_html(section.fields))
        if section.table is not None:
            out.extend(_table_html(section.table))
        out.append("</section>")
    out.append("</main>")
    out.append(
        "<footer><p>Static page: no script and no remote loads. Code read each value "
        "from the file named beside it. Close and open the page again to see new "
        "values after the files change.</p></footer>"
    )
    return out


def _document(page: Page, csp: bool, extra_head: str, extra_end: str) -> str:
    head = ['<!DOCTYPE html>', '<html lang="en">', "<head>", '<meta charset="utf-8">']
    if csp:
        head.append(f'<meta http-equiv="Content-Security-Policy" content="{_e(CSP)}">')
    head += [
        '<meta name="viewport" content="width=device-width, initial-scale=1">',
        '<meta name="referrer" content="no-referrer">',
        f"<title>{_e(page.title)}</title>",
        f"<style>{CSS}</style>",
        "</head>",
        "<body>",
    ]
    lines = head + _body(page, extra_head) + [extra_end, "</body>", "</html>"]
    return "\n".join(line for line in lines if line) + "\n"


def render_page(page: Page) -> str:
    """Return the normal page: CSP meta, inline style, no script, no remote load."""
    return _document(page, csp=True, extra_head="", extra_end="")


def render_probe(page: Page, probe_url: str) -> str:
    """Return the viewer probe page.

    Why: an unreachable remote load looks the same whether the viewer blocked it
    or tried it; a listener under our control sees each attempt.
    What: no CSP, so the viewer alone decides. It references
    `<probe_url>/probe/image.png`, `<probe_url>/probe/script.js`, and holds an
    inline script that, if it runs, rewrites the status line and requests
    `<probe_url>/probe/inline-script`. `probe_url` must already be validated.
    Test: `test_make_dashboard.ProbeTests.test_probe_page_references_the_given_url`
    """
    base = probe_url.rstrip("/")
    banner = (
        '<section><h2>Viewer probe</h2>'
        "<p><strong>PROBE PAGE: it holds a script and remote loads on purpose.</strong></p>"
        f'<p>Script status: <span id="probe-state">the script did not run</span></p>'
        f'<p>Remote image below (1 pixel): <img src="{_e(base)}/probe/image.png" '
        'alt="remote image probe" width="1" height="1"></p></section>'
    )
    end = (
        f'<script src="{_e(base)}/probe/script.js"></script>\n'
        "<script>document.getElementById('probe-state').textContent="
        "'SCRIPT RAN';"
        f"new Image().src='{base}/probe/inline-script';</script>"
    )
    return _document(page, csp=False, extra_head=banner, extra_end=end)


def find_unsafe(page_html: str) -> list[str]:
    """Return every problem that makes a page unsafe; empty means safe.

    Why: the normal page must hold no script and load nothing remote, even if a
    later change to this module slips one in.
    What: every tag must be on a short allowlist, every attribute on another;
    no attribute may start with `on` or hold `javascript:`; the only
    `http-equiv` allowed is the CSP, which must be present; the style block may
    hold no `url(` and no `@import`.
    Test: `test_make_dashboard.PageSafetyTests.test_checker_catches_unsafe_pages`
    """
    problems: list[str] = []
    for match in _TAG.finditer(page_html):
        name = match.group(2).lower()
        if name not in _ALLOWED_TAGS:
            problems.append(f"tag <{name}> is not allowed")
            continue
        for attr in _ATTR.finditer(match.group(3)):
            key = attr.group(1).lower()
            raw = (attr.group(2) or "").strip("\"'")
            if key.startswith("on") or key not in _ALLOWED_ATTRS:
                problems.append(f"attribute {key} on <{name}> is not allowed")
            if "javascript:" in raw.lower().replace(" ", ""):
                problems.append(f"javascript: URL in <{name}>")
            if key == "http-equiv" and raw.lower() != "content-security-policy":
                problems.append(f"http-equiv {raw} is not allowed")
    if f'content="{_e(CSP)}"' not in page_html:
        problems.append("the CSP meta is missing")
    for style in _STYLE_BODY.findall(page_html):
        low = style.lower()
        if "url(" in low or "@import" in low:
            problems.append("the style block loads a resource")
    if "<!doctype html>" != page_html[:15].lower():
        problems.append("the page does not start with <!DOCTYPE html>")
    return problems
