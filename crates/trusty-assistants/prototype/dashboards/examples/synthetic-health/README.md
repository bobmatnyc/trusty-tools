# Synthetic health dashboard (example)

SYNTHETIC - not real data. Every value in this folder is made up. Nothing here
was read from any real record or project folder, and no person is named.

This folder is one project folder for the generic dashboard maker
(`../../make_dashboard.py`). It shows that healthcare is one use of the tool,
not part of it.

## Files

| File | What it is |
|---|---|
| `dashboard.json` | The definition: three sections, ten values, one wide table. |
| `data/vitals.json`, `data/scale.json`, `data/lab-panel.json` | Made-up values, each with its own `as_of` date. |
| `data/lab-series.csv` | A made-up five-row history, ten columns wide. |
| `dashboard.html` | The generated page. |
| `test_example.py` | Checks the criteria below. |

`data/immunizations.json` does not exist on purpose: the "Flu shot" value
shows as **missing**. `data/scale.json` is dated 2026-10-02 with a 30-day
limit: "Body weight" shows as **old** on 2026-12-29.

## Rebuild

From `crates/trusty-assistants/prototype/dashboards/`:

```bash
python3 make_dashboard.py examples/synthetic-health/dashboard.json --today 2026-12-29
```

The dates are inside the data files, so a rebuild gives the same bytes on any
checkout.

## See it on the iPad

The page is one file with no script and no remote load, so it opens in the
app's file preview (Quick Look) with no new app build.

1. On the Mac, copy this folder (or only `dashboard.html`) into a folder
   under one of the chat server's `--doc-root` folders, the QA doc root, for
   example `<QA doc root>/synthetic-health/dashboards/dashboard.html`. No new
   grant is needed for a folder under an existing doc root. The preview
   reads files up to 5 MB; this page is far smaller.
2. Check first: build 28 is on the iPad; on the Mac, Paired Devices allows
   workspace access for this iPad; the Mac is awake.
3. On the iPad: grid icon (Workspace) > Threads and files > Media > menu
   "Thread files" > Folders > the doc root > `synthetic-health` >
   `dashboards` > `dashboard.html`.
4. Turn the iPad to check portrait and landscape; swipe the "Lab history"
   table sideways. To see new values after a file changes, rebuild the page,
   then close and open it again.

## Acceptance criteria (synthetic example)

1. The folder is one project folder: definition, data, README and the
   generated page; all values are made up, and every data file says
   SYNTHETIC.
2. The page shows the band "SYNTHETIC - not real data" under its title.
3. Each value shows its source file name and file date; exactly one value
   ("Flu shot") is marked missing and exactly one ("Body weight") is marked
   old.
4. The page holds no script and no remote URL, and passes the tool's
   `find_unsafe` check.
5. The "Lab history" table scrolls sideways on an iPad in portrait; the page
   is readable in portrait and landscape (checked by a person on the device).
6. `dashboard.html` equals a fresh rebuild with `--today 2026-12-29`.
7. `python3 -m unittest` in this folder passes.
