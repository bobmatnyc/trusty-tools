"""Records the `auto_sleep.step` golden for tests/auto_sleep_parity.rs (#12301).

Run: python3 -I gen.py <Architect checkout> <freeze commit> > golden.json
Exports the Architect's scripts/ at the freeze commit (freeze_source.extract), imports auto_sleep from that
copy and calls step(root, now) once per case and store format (dir, jsonl) on a fresh synthetic store root.
A case seeds meta/settings through the frozen store (changes.jsonl and .lock removed after seeding), or
writes a raw document, or writes nothing. `version-conflict` wraps Store.get so that, after the read,
the document is rewritten at version 2 (the bytes are kept as the case's `race`), so the update conflicts.
DASHBOARD_SCHEMA is off (the extract holds no schemas/). The golden keeps, per format: the files before,
the race files, the result ("fired", "marked" or null) or the raised class, the files after (all but
.lock and changes.jsonl) and the change-log entries with `ts` set to "<TS>". Every setting is made up.
"""
import calendar
import json
import os
import shutil
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1:3]
for k in ("DASHBOARD_ACTOR", "DASHBOARD_ROOT", "DASHBOARD_FORMAT"):
    os.environ.pop(k, None)
os.environ["DASHBOARD_SCHEMA"] = "off"
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
import auto_sleep  # noqa: E402
import dashboard_store as ds  # noqa: E402

FORMATS = ("dir", "jsonl")
BASE = {"sleep_start": "22:00", "sleep_end": "07:00", "tz": "UTC", "user_state": "active",
        "technical_level": "engineer"}


def at(y, mo, d, h, mi, s=0):
    return float(calendar.timegm((y, mo, d, h, mi, s)))


def S(drop=(), **over):
    """BASE with `over` applied and `drop` removed."""
    d = dict(BASE)
    d.update(over)
    for k in drop:
        d.pop(k)
    return d


NIGHT = at(2026, 12, 7, 23, 0)
NY, TOKYO, LA = "America/New_York", "Asia/Tokyo", "America/Los_Angeles"

# (name, settings: dict | {"raw": text} | None, now, race)
CASES = [
    ("before-start", S(), at(2026, 12, 7, 21, 59, 59), False),
    ("at-start", S(), at(2026, 12, 7, 22, 0), False),
    ("after-start", S(), at(2026, 12, 7, 23, 30), False),
    ("already-sleeping", S(user_state="sleeping"), NIGHT, False),
    ("already-sleeping-marked-today", S(user_state="sleeping", sleep_auto_on="2026-12-07"), NIGHT, False),
    ("auto-on-today", S(sleep_auto_on="2026-12-07"), NIGHT, False),
    ("auto-on-yesterday", S(sleep_auto_on="2026-12-06"), NIGHT, False),
    ("fires-over-away", S(user_state="away"), NIGHT, False),
    ("no-user-state", S(drop=("user_state",)), NIGHT, False),
    ("bad-start-out-of-range", S(sleep_start="25:99"), NIGHT, False),
    ("bad-start-text", S(sleep_start="abc"), NIGHT, False),
    ("bad-start-no-colon", S(sleep_start="9"), NIGHT, False),
    ("bad-start-seconds", S(sleep_start="22:00:00"), NIGHT, False),
    ("bad-start-missing", S(drop=("sleep_start",)), NIGHT, False),
    ("bad-start-number", S(sleep_start=2200), NIGHT, False),
    # int() strips spaces and takes a sign: " +9:5" is 09:05.
    ("lenient-start-sign-space", S(sleep_start=" +9:5"), at(2026, 12, 7, 9, 5), False),
    # int() reads any Unicode decimal digit: Arabic-Indic 22:00.
    ("lenient-start-unicode-digits", S(sleep_start="٢٢:٠٠"), at(2026, 12, 7, 22, 0), False),
    ("bad-tz-unknown", S(tz="Mars/Olympus_Mons"), NIGHT, False),
    ("bad-tz-empty", S(tz=""), NIGHT, False),
    ("bad-tz-missing", S(drop=("tz",)), NIGHT, False),
    ("bad-tz-not-normalized", S(tz="America/../UTC"), NIGHT, False),
    ("bad-tz-absolute", S(tz="/UTC"), NIGHT, False),
    ("bad-tz-number", S(tz=5), NIGHT, False),
    ("missing-settings", None, NIGHT, False),
    ("settings-unreadable", {"raw": "{oops"}, NIGHT, False),
    # 2026-03-08 07:00Z: New York skips 02:00-03:00 EST; local is 03:00 EDT.
    ("dst-spring-forward", S(tz=NY, sleep_start="02:30"), at(2026, 3, 8, 7, 0), False),
    ("dst-spring-forward-before", S(tz=NY, sleep_start="02:30"), at(2026, 3, 8, 6, 59), False),
    # 2026-11-01 06:40Z: 01:40 EST, the second pass through the repeated hour.
    ("dst-fall-back-repeated-hour", S(tz=NY, sleep_start="01:30", sleep_auto_on="2026-10-31"),
     at(2026, 11, 1, 6, 40), False),
    ("local-date-ahead-of-utc", S(tz=TOKYO, sleep_start="00:15", sleep_auto_on="2026-12-07"),
     at(2026, 12, 7, 15, 30), False),
    ("local-date-behind-utc-marked", S(tz=LA, sleep_auto_on="2026-12-07"), at(2026, 12, 8, 6, 30), False),
    ("sub-microsecond-rounds-to-start", S(), at(2026, 12, 7, 21, 59, 59) + 0.9999996, False),
    ("stamp-drops-fraction", S(), at(2026, 12, 7, 22, 5, 30) + 0.75, False),
    ("version-conflict", S(), NIGHT, True),
]


def read_files(root):
    """{relative path: text} for every file but .lock and changes.jsonl, and the masked change log."""
    files, changes = {}, []
    for dirpath, _dirs, names in os.walk(root):
        for n in names:
            p = os.path.join(dirpath, n)
            rel = os.path.relpath(p, root).replace(os.sep, "/")
            if rel == ".lock":
                continue
            with open(p, "rb") as f:
                text = f.read().decode("utf-8")
            if rel == "changes.jsonl":
                changes = [dict(json.loads(line), ts="<TS>") for line in text.splitlines() if line.strip()]
            else:
                files[rel] = text
    return files, changes


def write_files(root, files):
    for rel, text in files.items():
        p = os.path.join(root, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "wb") as f:
            f.write(text.encode("utf-8"))


def seeded(fmt, settings, version=1):
    """The files of a store holding `settings` at `version` (no change log, no lock)."""
    tmp = tempfile.mkdtemp()
    root = os.path.join(tmp, "owner-queue")
    try:
        if isinstance(settings, dict) and "raw" in settings:
            name = "meta/settings.json" if fmt == "dir" else "meta.jsonl"
            return {name: settings["raw"] + ("" if fmt == "dir" else "\n")}
        if settings is None:
            return {}
        os.environ["DASHBOARD_FORMAT"] = fmt
        store = ds.Store(root, actor="seed")
        for _ in range(version):
            store.set("meta", "settings", settings)
        files, _ = read_files(root)
        return files
    finally:
        shutil.rmtree(tmp)


def run(fmt, settings, now, race):
    tmp = tempfile.mkdtemp()
    root = os.path.join(tmp, "owner-queue")
    before = seeded(fmt, settings)
    race_files = seeded(fmt, settings, version=2) if race else None
    write_files(root, before)
    os.environ["DASHBOARD_FORMAT"] = fmt
    orig = ds.Store.get

    def racing_get(self, coll, doc_id):
        doc = orig(self, coll, doc_id)
        write_files(root, race_files)
        return doc

    if race:
        ds.Store.get = racing_get
    try:
        result, error, error_text = auto_sleep.step(root, now), None, None
    except Exception as e:  # noqa: BLE001 - the golden records the raised class
        result, error, error_text = None, type(e).__name__, str(e).replace(root, "<R>")
    finally:
        ds.Store.get = orig
    after, changes = read_files(root)
    shutil.rmtree(tmp)
    assert root not in json.dumps([after, changes])
    return {"before": before, "race": race_files, "result": result, "error": error, "error_text": error_text,
            "after": after, "changes": changes}


def main():
    cases = []
    for name, settings, now, race in CASES:
        cases.append({"name": name, "now": now, "settings": settings,
                      "runs": {fmt: run(fmt, settings, now, race) for fmt in FORMATS}})
    source = freeze_source.source(CHECKOUT, FREEZE, ["auto_sleep.py"], SRC)
    json.dump({"source": source, "cases": cases}, sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")
    shutil.rmtree(os.path.dirname(SRC))


main()
