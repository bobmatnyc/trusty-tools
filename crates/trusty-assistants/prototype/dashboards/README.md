# Dashboard maker (prototype)

A small Python tool that turns a dashboard definition and data files into one
static HTML page. It works for any subject: the definition names the values,
the tool knows nothing about what they mean. Code reads every value; no model
does. Python 3.11 or later, standard library only.

The `examples/` folder holds example projects. Each is separate from this
tool and has its own README and acceptance criteria.

## Files

| File | What it is |
|---|---|
| `make_dashboard.py` | The tool: reads a definition and its data, writes the page. |
| `dashboard_html.py` | Page renderer and the page safety check. |
| `probe_listener.py` | Request logger for the viewer probe (see below). Nothing starts it. |
| `test_make_dashboard.py` | Tests. Every fixture is made up in a temp folder. |

## Use

```bash
python3 make_dashboard.py <project>/dashboard.json --today YYYY-MM-DD
```

- `--project DIR`: the project folder. Default: the definition's own folder.
  The definition must sit inside it.
- `--today YYYY-MM-DD`: the date ages are measured on. Default: today in UTC.
- `--out FILE`: default `dashboard.html` beside the definition.
- `--probe-url URL`: probe mode, see below. Default output `probe.html`.

Exit 0 writes the page. Exit 2 refuses the definition, prints why on stderr
and writes nothing.

## Definition

```json
{
  "title": "Widget board",
  "notice": "MADE-UP DATA",
  "sections": [
    {"title": "Counts", "fields": [
      {"name": "Built", "source": "data/counts.json", "path": "widgets.built",
       "unit": "units", "max_age_days": 7, "date_path": "as_of"}
    ]},
    {"title": "Series", "table": {
      "source": "data/series.csv", "max_age_days": 14, "date_path": "-1.week",
      "columns": [{"name": "Week", "key": "week"}, {"name": "Alpha", "key": "alpha"}]
    }}
  ]
}
```

- `notice` is optional; it shows as a band under the title.
- Each section holds exactly one of `fields` or `table`.
- `source`: a `.json` or `.csv` file, relative to the project folder.
- `path`: a dotted path into the data. A number picks a list item; `-1` is
  the last one. A CSV file reads as a list of rows keyed by column name, so
  `-1.week` is the `week` column of the last row.
- `date_path` (optional): where the file records its own date (ISO
  `YYYY-MM-DD`). Without it the file's modification time is used. The page
  names which one it used.
- `max_age_days`: a value whose file date is more days before `--today` than
  this is marked **old**.
- Dates: all in UTC. A file time is converted to UTC; `--today` defaults to
  today in UTC. A recorded date is a full ISO date or datetime; one with an
  offset is converted to UTC, one without is taken as UTC. A date that
  cannot be parsed (trailing text included) or lies after `--today` marks the
  value **missing**, with the reason.
- Unknown keys are refused, so a typo does not silently drop a value.

A value is **missing** when its file does not exist, cannot be read, has
nothing at `path`, or holds an empty or non-single value there. A table is
**missing** when any cell is absent or empty; the reason names the column.
An unreadable file still gives a page (exit 0) with the mark
"missing: file unreadable".

## Source limit

Every source must lie inside the project folder. The tool refuses an absolute
path, any `..` segment, and any path whose real path (all symlinks resolved,
also a dangling one) is outside the real path of the project folder. It checks
every source before it reads any file, so a definition cannot put another
folder's data on its page.

## The page

- No script: no `<script>`, no `on*` attribute, no `javascript:` URL.
- No remote resource: no external CSS, font or image; system fonts only.
- A `Content-Security-Policy` meta of `default-src 'none'` plus inline style.
- Every value is HTML-escaped.
- Beside each value: its source file name, the file date and its basis, the
  age limit, and the mark ok, missing or old with the reason.
- Responsive CSS for an iPad in portrait and landscape; each table sits in a
  box that scrolls sideways when it is wider than the screen; dark mode
  follows the device.
- The same input files and `--today` give the same bytes. The page names no
  local path.

Before it writes a normal page, the tool runs `find_unsafe`: every tag and
attribute must be on a short allowlist, the CSP must be present, and the style
block may load nothing. A page that fails is not written.

## Viewer probe

An unreachable remote image looks the same whether the viewer blocked the load
or tried it. The probe uses a listener under our control instead.

1. On the host booked for the probe, start the listener:
   `python3 probe_listener.py --bind <address> --port <port> --log probe-requests.log`.
   It logs one line per request (UTC time, method, path, user agent) and
   answers 204. It has no default address.
2. Make the probe page from a synthetic definition:
   `python3 make_dashboard.py <definition> --probe-url http://<address>:<port>`.
   Only `http://` is accepted: the listener speaks no TLS. The probe may not
   write `dashboard.html`.
   It writes `probe.html`: the normal page without the CSP, plus a remote
   image (`/probe/image.png`), a remote script (`/probe/script.js`) and an
   inline script. If the inline script runs, the page reads "SCRIPT RAN" and
   it requests `/probe/inline-script`.
3. Open `probe.html` in the viewer under test. An empty log, with the
   listener reachable from that device, means the viewer made no remote
   load. "the script did not run" on the page means no script ran.

No `probe.html` is committed: its URL is only known at the booked place.

## Known limits

- A source swapped for a symlink between the path check and the read is not caught (check-then-read race).
- The probe page carries no CSP on purpose, so it tests the viewer alone.
- The probe page holds every value of its definition. `probe_listener.py`
  answers 204 and serves no script, but a script served from the probe address
  can read every value and send it anywhere. Never probe with real data.

## Acceptance criteria (generic tool)

1. `make_dashboard.py` reads a JSON definition (title, sections, fields; each
   field with a source file in the same project folder, a field path and an
   age limit in days) and JSON or CSV data files, and writes one static HTML
   page.
2. It refuses any source outside the project folder (absolute, `..`, symlink
   out, dangling symlink out) with exit 2 and writes nothing.
3. Each value shows its source file name and file date; a value whose file or
   path is absent is marked missing; one past its age limit is marked old.
4. The normal page holds no script, no `on*` attribute, no `javascript:` URL
   and no remote resource, and carries the CSP meta `default-src 'none'` plus
   inline style.
5. The page is readable on an iPad in portrait and landscape; wide tables
   scroll sideways.
6. The same input gives the same output.
7. Probe mode writes `probe.html` with a remote image and script at the URL
   given; `probe_listener.py` logs each request and answers 204 at the
   address given.
8. This folder, outside `examples/`, names no subject-specific term
   (`GenericTermsTests`).
9. `python3 -m unittest` in this folder passes.
