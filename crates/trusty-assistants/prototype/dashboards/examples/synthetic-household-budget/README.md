# Synthetic household budget dashboard (example)

SYNTHETIC - not real data. Every value in this folder is made up, and no
person is named.

A second project folder for the generic dashboard maker
(`../../make_dashboard.py`), on a subject unrelated to the other example. It
shows that a new subject needs a definition and data files, and no code.

## Files

| File | What it is |
|---|---|
| `dashboard.json` | The definition: two sections of values and one table. |
| `data/month.json`, `data/utilities.json` | Made-up values, each with its own `as_of` date. |
| `data/envelopes.csv` | A made-up four-row monthly history. |
| `dashboard.html` | The generated page. |
| `test_example.py` | Checks the criteria below. |

`data/water.json` does not exist on purpose: "Water" shows as **missing**.
`data/utilities.json` is past its 60-day limit: "Electricity" shows as **old**.

## Rebuild

From `crates/trusty-assistants/prototype/dashboards/`:

```bash
python3 make_dashboard.py examples/synthetic-household-budget/dashboard.json --today YYYY-MM-DD
```

Use the date the committed page states ("Ages measured on ...").

## Acceptance criteria (synthetic example)

1. All values are made up, and every data file says SYNTHETIC.
2. The page shows the band "SYNTHETIC - not real data" under its title.
3. Exactly one value ("Water") is marked missing and exactly one
   ("Electricity") is marked old.
4. `python3 -m unittest` in this folder passes.
