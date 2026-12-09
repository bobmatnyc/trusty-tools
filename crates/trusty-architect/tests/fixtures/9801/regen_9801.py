"""Regenerate the #9801 slice 1 parity corpus and goldens from the prototype.

Why: #9801 slice 1 ports the prototype poller's usage alerts (usage.py and
fleet-poll.py's usage_alerts wrapper) and notify_macos; #12030 P3c0 brings the
usage core to the P3 freeze, #12030 P3c1 its plan and summary text
(format.jsonl), and #12030 P3c2 the /usage capture parsing (reset.jsonl,
capture.jsonl). The goldens must come from running that Python,
never from the Rust.
What: loads usage.py and fleet-poll.py by path from the prototype directory
given as the one argument (read-only: -B -I, sys.dont_write_bytecode). Every
path either module could write (ledger, statusline cache, claude.json, inbox,
poll.log) points at a system tempdir before the import. It builds the corpus
and writes corpus_9801.json, one golden per surface, and rulings.jsonl (what
the prototype does where the port differs). No patch is applied: the one
burn_rate patch of slice 1 is the prototype's own behaviour since 21ff48cf5b.
subprocess.run is replaced while notify_macos runs, so no notification is
sent and no osascript is started. The poller's probe launcher is always a
fake; usage-probe.sh runs only against FAKE_TMUX in an emptied environment
(#12030 P3c4), so no pane is touched.
Test: tests/parity_usage.rs reads every file written here.

Regenerate (from the repository root):
    python3 -B -I crates/trusty-architect/tests/fixtures/9801/regen_9801.py <prototype-dir>
where <prototype-dir> is the Architect prototype's scripts/ directory.
"""
import contextlib
import importlib.util
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
from datetime import datetime, timezone

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
if len(sys.argv) != 2:
    sys.exit("usage: regen_9801.py <prototype-dir>  (the Architect prototype's scripts/ directory)")
PROTOTYPE = sys.argv[1]
SCRATCH = tempfile.mkdtemp(prefix="regen-9801-")
os.environ["SUPERVISOR_INBOX_DIR"] = os.path.join(SCRATCH, "inbox")
os.environ["USAGE_LEDGER"] = os.path.join(SCRATCH, "ledger.jsonl")
os.environ["USAGE_STATUSLINE_CACHE"] = os.path.join(SCRATCH, "cache.json")
os.environ["USAGE_CLAUDE_JSON"] = os.path.join(SCRATCH, "claude.json")
os.makedirs(os.environ["SUPERVISOR_INBOX_DIR"])
# #12030 P3c3: argparse's help text at 80 columns and without colour.
os.environ["COLUMNS"] = "80"
os.environ["NO_COLOR"] = "1"


def _load(name, filename):
    spec = importlib.util.spec_from_file_location(name, os.path.join(PROTOTYPE, filename))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


u = _load("usage", "usage.py")
fc = _load("fleet_poll", "fleet-poll.py")
fc.LOG = os.path.join(SCRATCH, "poll.log")
UTC = timezone.utc
T = lambda s: datetime.fromisoformat(s.replace("Z", "+00:00"))

def outcome(fn, *args):
    try:
        return {"ok": fn(*args)}
    except Exception as e:  # noqa: BLE001 - the goldens record the exception class
        return {"raises": type(e).__name__}


# --- rows ---------------------------------------------------------------------

def row(ts, acct, p5, r5, pw, rw, src="manual", models=None):
    return {"ts": ts, "account": acct, "pct5h": p5, "reset5h": r5, "pctwk": pw, "resetwk": rw,
            "weekly_models": models or {}, "source": src}


def fleet(extra=()):
    """test_usage.py's fleet(): the 16:1xZ readings of 2026-10-07 plus a3's 13:09Z."""
    return [
        row("2026-10-07T13:09:00Z", "a3@example.com", 3, "2026-10-07T17:59:00Z", 1, "2026-10-13T10:59:00Z"),
        row("2026-10-07T16:15:00Z", "a3@example.com", 100, "2026-10-07T18:00:00Z", 27, "2026-10-13T11:00:00Z", models={"fable": 0}),
        row("2026-10-07T16:12:00Z", "a2@example.com", 9, "2026-10-07T20:50:00Z", 84, "2026-10-09T07:00:00Z"),
        row("2026-10-07T16:17:00Z", "a4@example.com", 0, None, 89, "2026-10-12T15:00:00Z"),
        row("2026-10-07T16:17:00Z", "a1@example.com", 0, None, 93, "2026-10-10T15:00:00Z"),
        row("2026-10-07T16:16:00Z", "a6@example.com", 0, None, 96, "2026-10-11T09:00:00Z"),
        row("2026-10-07T16:18:00Z", "a5@example.com", 0, None, 50, "2026-10-12T11:00:00Z"),
        *extra]


GM = "a2@example.com"
GM_6030 = row("2026-10-07T14:30:00Z", GM, 1, "2026-10-07T20:50:00Z", 60, "2026-10-09T07:00:00Z")

ALERTS = [
    {"name": "week_thresholds_and_cutover", "rows": fleet([GM_6030]), "now": "2026-10-07T16:20:00Z", "current": GM},
    {"name": "five_hour_exhaustion", "now": "2026-10-07T16:21:00Z", "current": GM, "rows": fleet([
        row("2026-10-07T15:40:00Z", GM, 30, "2026-10-07T20:50:00Z", 84, "2026-10-09T07:00:00Z"),
        row("2026-10-07T16:20:00Z", GM, 70, "2026-10-07T20:50:00Z", 84, "2026-10-09T07:00:00Z")])},
    {"name": "five_hour_far", "now": "2026-10-07T16:21:00Z", "current": GM, "rows": fleet([
        row("2026-10-07T14:00:00Z", GM, 1, "2026-10-07T20:50:00Z", 84, "2026-10-09T07:00:00Z"),
        row("2026-10-07T16:20:00Z", GM, 10, "2026-10-07T20:50:00Z", 84, "2026-10-09T07:00:00Z")])},
    {"name": "limit_reached_means_now", "rows": fleet(), "now": "2026-10-07T16:20:00Z", "current": "a3@example.com"},
    {"name": "healthy_no_cutover", "rows": [r for r in fleet() if r["account"] != GM],
     "now": "2026-10-07T16:20:00Z", "current": "a5@example.com"},
    {"name": "float_percents", "now": "2026-10-07T16:20:00Z", "current": "f@x", "rows": fleet([
        row("2026-10-07T15:00:00Z", "f@x", 12.5, "2026-10-07T19:00:00Z", 90.5, "2026-10-12T00:00:00Z"),
        row("2026-10-07T16:10:00Z", "f@x", 20.25, "2026-10-07T19:00:00Z", 91.75, "2026-10-12T00:00:00Z")])},
    {"name": "float_limit_reached", "now": "2026-10-07T16:20:00Z", "current": "f@x", "rows": fleet([
        row("2026-10-07T16:10:00Z", "f@x", 100.0, "2026-10-07T19:00:00Z", 40.0, "2026-10-12T00:00:00Z")])},
    {"name": "no_eligible_account", "now": "2026-10-07T16:20:00Z", "current": "a@x", "rows": [
        row("2026-10-07T16:00:00Z", "a@x", 100, "2026-10-07T18:00:00Z", 50, "2026-10-12T00:00:00Z"),
        row("2026-10-07T16:01:00Z", "b@x", 0, None, 100, "2026-10-12T00:00:00Z"),
        row("2026-10-07T16:02:00Z", "c@x", 0, None, None, None),
        row("2026-10-07T16:03:00Z", "d@x", 97, "2026-10-07T18:00:00Z", 10, "2026-10-12T00:00:00Z")]},
    {"name": "current_not_in_ledger", "rows": fleet(), "now": "2026-10-07T16:20:00Z", "current": "nobody@x"},
    {"name": "other_account_over_48h_old", "now": "2026-10-07T16:20:00Z", "current": GM, "rows": fleet([
        GM_6030, row("2026-10-04T10:00:00Z", "old@x", 0, None, 5, "2026-10-14T00:00:00Z")])},
    {"name": "current_5h_reading_over_3h_old", "now": "2026-10-07T20:20:00Z", "current": "a@x", "rows": [
        row("2026-10-07T16:00:00Z", "a@x", 40, "2026-10-07T21:00:00Z", 85, "2026-10-12T00:00:00Z")]},
    {"name": "winter_est_times", "now": "2027-01-15T14:20:00Z", "current": "w@x", "rows": [
        row("2027-01-15T13:00:00Z", "w@x", 20, "2027-01-15T17:00:00Z", 60, "2027-01-18T05:00:00Z"),
        row("2027-01-15T14:10:00Z", "w@x", 66, "2027-01-15T17:00:00Z", 88, "2027-01-18T05:00:00Z"),
        row("2027-01-15T14:00:00Z", "v@x", 0, None, 10, "2027-01-20T05:00:00Z")]},
    {"name": "dst_start_boundary", "now": "2027-03-14T06:30:00Z", "current": "w@x", "rows": [
        row("2027-03-14T05:30:00Z", "w@x", 10, "2027-03-14T09:00:00Z", 50, "2027-03-14T07:00:00Z"),
        row("2027-03-14T06:20:00Z", "w@x", 60, "2027-03-14T09:00:00Z", 79, "2027-03-14T07:00:00Z"),
        row("2027-03-14T06:00:00Z", "v@x", 0, None, 10, "2027-03-14T06:59:59Z")]},
    {"name": "dst_end_boundary", "now": "2026-11-01T05:30:00Z", "current": "w@x", "rows": [
        row("2026-11-01T04:40:00Z", "w@x", 10, "2026-11-01T09:00:00Z", 81, "2026-11-01T06:00:00Z"),
        row("2026-11-01T05:25:00Z", "w@x", 55, "2026-11-01T09:00:00Z", 83, "2026-11-01T06:00:00Z"),
        row("2026-11-01T05:00:00Z", "v@x", 0, None, 10, "2026-11-01T06:30:00Z")]},
    {"name": "null_reset_exhaustion", "now": "2026-10-07T16:21:00Z", "current": "n@x", "rows": [
        row("2026-10-07T15:40:00Z", "n@x", 30, None, 20, "2026-10-12T00:00:00Z"),
        row("2026-10-07T16:20:00Z", "n@x", 70, None, 20, "2026-10-12T00:00:00Z")]},
    {"name": "inferred_windows", "now": "2026-10-12T12:00:00Z", "current": "d@x", "rows": [
        row("2026-10-12T05:00:00Z", "d@x", 91, None, 95, "2026-10-12T11:00:00Z"),
        row("2026-10-12T04:00:00Z", "e@x", 99, "2026-10-12T06:00:00Z", 20, "2026-10-19T00:00:00Z")]},
    {"name": "bad_timestamp", "now": "2026-10-07T16:20:00Z", "current": GM, "rows": fleet([
        row("garbage", GM, 1, None, 2, None)])},
    {"name": "non_numeric_percent", "now": "2026-10-07T16:20:00Z", "current": "s@x", "rows": [
        row("2026-10-07T16:00:00Z", "s@x", "lots", None, 20, "2026-10-12T00:00:00Z")]},
    {"name": "tiny_rate_overflows", "now": "2026-10-07T16:20:00Z", "current": "t@x", "rows": [
        row("2026-10-07T15:00:00Z", "t@x", 10, "2026-10-07T19:00:00Z", 50, "2026-10-12T00:00:00Z"),
        row("2026-10-07T16:00:00Z", "t@x", 10.000000000001, "2026-10-07T19:00:00Z", 50, "2026-10-12T00:00:00Z")]},
    {"name": "offset_timestamps", "now": "2026-10-07T16:20:00Z", "current": "o@x", "rows": [
        row("2026-10-07T11:00:00-04:00", "o@x", 20, "2026-10-07T19:00:00.500000+00:00", 81, "2026-10-12T00:00:00Z"),
        row("2026-10-07T12:10:00.250-04:00", "o@x", 60, "2026-10-07T19:00:00.500000+00:00", 82, "2026-10-12T00:00:00Z")]},
]

EFFECTIVE = [
    ["reset_passed_5h", row("2026-10-06T18:58:00Z", "d", 91, "2026-10-06T21:00:00Z", 25, "2026-10-12T11:00:00Z"), "2026-10-07T16:00:00Z"],
    ["reset_passed_week", row("2026-10-06T18:58:00Z", "d", 91, "2026-10-06T21:00:00Z", 25, "2026-10-12T11:00:00Z"), "2026-10-12T12:00:00Z"],
    ["window_not_started", row("2026-10-07T16:17:00Z", "r", 0, None, 89, "2026-10-12T15:00:00Z"), "2026-10-07T16:30:00Z"],
    ["no_reset_over_5h", row("2026-10-07T10:00:00Z", "r", 40, None, 89, None), "2026-10-07T16:30:00Z"],
    ["null_pct_over_5h", row("2026-10-07T10:00:00Z", "r", None, None, None, None), "2026-10-07T16:30:00Z"],
    ["stale_day_old", row("2026-10-05T10:00:00Z", "r", 12.5, "2026-10-10T00:00:00Z", 30.0, "2026-10-12T00:00:00Z"), "2026-10-07T16:30:00Z"],
]

PROJECT = [
    ["masa_pair_week", [r for r in fleet() if r["account"] == "a3@example.com"], "a3@example.com", "2026-10-07T16:20:00Z", "wk"],
    ["one_sample", [row("2026-10-07T16:12:00Z", "a", 9, None, 84, "2026-10-09T07:00:00Z")], "a", "2026-10-08T00:00:00Z", "wk"],
    ["gap_breaks_run", [row("2026-10-07T16:12:00Z", "a", 9, None, 84, "2026-10-09T07:00:00Z"),
                        row("2026-10-07T23:50:00Z", "a", 9, None, 90, "2026-10-09T07:00:00Z")], "a", "2026-10-08T00:00:00Z", "wk"],
    ["other_window", [row("2026-10-07T16:12:00Z", "a", 9, None, 84, "2026-10-09T07:00:00Z"),
                      row("2026-10-07T16:40:00Z", "a", 9, None, 90, "2026-10-16T07:00:00Z")], "a", "2026-10-08T00:00:00Z", "wk"],
    ["falling", [row("2026-10-07T15:00:00Z", "a", 50, "2026-10-07T19:00:00Z", 10, None),
                 row("2026-10-07T16:00:00Z", "a", 40, "2026-10-07T19:00:00Z", 10, None)], "a", "2026-10-07T16:10:00Z", "5h"],
    ["under_min_span", [row("2026-10-07T16:00:00Z", "a", 10, None, 10, None),
                        row("2026-10-07T16:05:00Z", "a", 20, None, 10, None)], "a", "2026-10-07T16:10:00Z", "5h"],
    ["after_reset_not_reached", [row("2026-10-07T15:00:00Z", "a", 10, "2026-10-07T16:30:00Z", 10, None),
                                 row("2026-10-07T16:00:00Z", "a", 20, "2026-10-07T16:30:00Z", 10, None)], "a", "2026-10-07T16:10:00Z", "5h"],
    ["reset_jitter_under_300s", [row("2026-10-07T15:00:00Z", "a", 10, "2026-10-07T19:00:00Z", 10, None),
                                 row("2026-10-07T16:00:00Z", "a", 30, "2026-10-07T19:04:59Z", 10, None)], "a", "2026-10-07T16:10:00Z", "5h"],
    ["newest_older_than_span", [row("2026-10-07T10:00:00Z", "a", 10, None, 10, None),
                                row("2026-10-07T11:00:00Z", "a", 20, None, 10, None)], "a", "2026-10-07T16:10:00Z", "5h"],
    # #12030 P3c0 (653462c481): a short or shallow run widens to every same-window sample in the span.
    ["short_run_widens", [row("2026-10-07T00:00:00Z", "a", 0, None, 60, "2026-10-09T07:00:00Z"),
                          row("2026-10-07T16:00:00Z", "a", 0, None, 72, "2026-10-09T07:00:00Z"),
                          row("2026-10-07T16:13:00Z", "a", 0, None, 73, "2026-10-09T07:00:00Z")], "a", "2026-10-07T16:20:00Z", "wk"],
    ["short_run_nothing_wider", [row("2026-10-07T16:00:00Z", "a", 0, None, 72, "2026-10-09T07:00:00Z"),
                                 row("2026-10-07T16:13:00Z", "a", 0, None, 73, "2026-10-09T07:00:00Z")], "a", "2026-10-07T16:20:00Z", "wk"],
    ["short_run_rise_of_three_kept", [row("2026-10-07T00:00:00Z", "a", 0, None, 60, "2026-10-09T07:00:00Z"),
                                      row("2026-10-07T16:00:00Z", "a", 0, None, 70, "2026-10-09T07:00:00Z"),
                                      row("2026-10-07T16:13:00Z", "a", 0, None, 73, "2026-10-09T07:00:00Z")], "a", "2026-10-07T16:20:00Z", "wk"],
    ["short_run_widen_skips_other_window", [row("2026-10-07T00:00:00Z", "a", 0, None, 60, "2026-10-16T07:00:00Z"),
                                            row("2026-10-07T16:00:00Z", "a", 0, None, 72, "2026-10-09T07:00:00Z"),
                                            row("2026-10-07T16:13:00Z", "a", 0, None, 73, "2026-10-09T07:00:00Z")], "a", "2026-10-07T16:20:00Z", "wk"],
]

# #12030 P3c0: the relative display helpers (653462c481, 1da5afcd92), as [function, args].
DISPLAY_NOW = "2026-10-07T16:20:00Z"
DISPLAY = [
    *[["_dur", [s]] for s in (0, 29, 30, 31, 90, 150, 3599, 3600, 5399, 5400, 9000, 259200, 261000, 261001, 262800, 345600, -5, 0.5)],
    ["_in", [None, False]], ["_in", [DISPLAY_NOW, False]], ["_in", ["2026-10-07T16:19:00Z", False]],
    ["_in", ["2026-10-07T16:21:00Z", False]], ["_in", ["2026-10-07T17:20:00Z", True]],
    ["_in", ["2026-10-09T07:00:00Z", False]], ["_in", ["2026-10-14T07:00:00Z", True]],
    ["_reset_text", [None]], ["_reset_text", ["2026-10-07T16:19:59Z"]], ["_reset_text", [DISPLAY_NOW]],
    ["_reset_text", ["2026-10-07T16:20:01Z"]], ["_reset_text", ["2026-10-09T15:20:00Z"]],
]

# #12030 P3c0 (45a62e8470): record_reading's carry-over refusal and write rule.
A3, RW = "a3@example.com", "2026-10-13T11:00:00Z"
A3_ROW = row("2026-10-07T16:00:00Z", A3, 5, "2026-10-07T18:00:00Z", 27, RW, src="usage-cmd")


def rec_data(pw, rw, p5=1, r5="2026-10-07T20:50:00Z"):
    return {"pct5h": p5, "reset5h": r5, "pctwk": pw, "resetwk": rw, "weekly_models": {}}


def jl(*rows):
    return "".join(json.dumps(r) + "\n" for r in rows)


RECORD = [
    {"name": "refused_same_meter", "ledger": jl(A3_ROW), "when": "2026-10-07T16:10:00Z", "data": rec_data(27, RW)},
    {"name": "refused_at_pct_and_reset_bounds", "ledger": jl(A3_ROW), "when": "2026-10-07T16:10:00Z",
     "data": rec_data(28, "2026-10-13T11:10:00Z")},
    {"name": "refused_float_percent", "ledger": jl(A3_ROW), "when": "2026-10-07T16:10:00Z", "data": rec_data(26.5, RW)},
    {"name": "refused_just_inside_window", "ledger": jl(A3_ROW), "when": "2026-10-07T16:29:59Z", "data": rec_data(27, RW)},
    {"name": "refused_reading_older_than_previous", "ledger": jl(A3_ROW), "when": "2026-10-07T15:00:00Z", "data": rec_data(27, RW)},
    {"name": "refused_even_with_force", "ledger": jl(A3_ROW), "when": "2026-10-07T16:10:00Z", "data": rec_data(27, RW), "force": True},
    {"name": "kept_at_window_edge", "ledger": jl(A3_ROW), "when": "2026-10-07T16:30:00Z", "data": rec_data(27, RW)},
    {"name": "kept_pct_two_apart", "ledger": jl(A3_ROW), "when": "2026-10-07T16:10:00Z", "data": rec_data(29, RW)},
    {"name": "kept_reset_601s_apart", "ledger": jl(A3_ROW), "when": "2026-10-07T16:10:00Z",
     "data": rec_data(27, "2026-10-13T11:10:01Z")},
    {"name": "kept_previous_week_null", "ledger": jl(row("2026-10-07T16:00:00Z", A3, 5, None, None, None)),
     "when": "2026-10-07T16:10:00Z", "data": rec_data(27, RW)},
    {"name": "kept_reading_reset_null", "ledger": jl(A3_ROW), "when": "2026-10-07T16:10:00Z", "data": rec_data(27, None)},
    {"name": "kept_reading_week_null", "ledger": jl(A3_ROW), "when": "2026-10-07T16:10:00Z", "data": rec_data(None, RW)},
    {"name": "kept_previous_reset_empty",
     "ledger": jl(row("2026-10-07T16:00:00Z", A3, 5, "2026-10-07T18:00:00Z", 27, "", src="usage-cmd")),
     "when": "2026-10-07T16:10:00Z", "data": rec_data(27, RW)},
    {"name": "kept_same_account_newest", "ledger": jl(A3_ROW, row("2026-10-07T16:05:00Z", GM, 1, None, 50, RW)),
     "when": "2026-10-07T16:10:00Z", "data": rec_data(27, RW)},
    {"name": "kept_empty_ledger", "ledger": None, "when": "2026-10-07T16:10:00Z", "data": rec_data(27, RW)},
    {"name": "unchanged_within_write_every", "ledger": jl(row("2026-10-07T16:00:00Z", GM, 1, "2026-10-07T20:50:00Z", 27, RW)),
     "when": "2026-10-07T16:10:00Z", "data": rec_data(27, RW)},
    {"name": "force_rewrites_unchanged", "ledger": jl(row("2026-10-07T16:00:00Z", GM, 1, "2026-10-07T20:50:00Z", 27, RW)),
     "when": "2026-10-07T16:10:00Z", "data": rec_data(27, RW), "force": True},
    {"name": "invalid_row_is_not_the_previous", "when": "2026-10-07T16:10:00Z", "data": rec_data(27, RW),
     "ledger": jl(row("2026-10-07T15:00:00Z", GM, 1, None, 20, RW),
                  dict(A3_ROW, invalid=True, invalid_reason="synthetic old meter"))},
]

# #12030 P3c1: format_plan and format_summary run over every ALERTS case and these.
FORMAT = [
    # test_summary_says_reset_passed_for_a_past_reset's rows.
    {"name": "summary_reset_passed", "now": "2026-11-21T15:30:00Z", "current": "cur@example.com", "rows": [
        row("2026-11-15T10:58:00Z", "old@example.com", 0, None, 50, "2026-11-20T10:00:00Z"),
        row("2026-11-21T15:00:00Z", "cur@example.com", 0, None, 40, "2026-11-23T15:00:00Z")]},
    {"name": "summary_models_sources_and_widths", "now": "2026-10-07T16:20:00Z", "current": "m@x", "rows": [
        row("2026-10-07T15:00:00Z", "m@x", 0, None, 12.5, "2026-10-12T00:00:00Z", models={"fable": 12}),
        row("2026-10-07T16:10:00Z", "m@x", 0, None, 20.25, "2026-10-12T00:00:00Z", models={"fable": 30.5}),
        dict(row("2026-10-07T16:00:00Z", "b@x", 0, None, 100, "2026-10-12T00:00:00Z"), source=7),
        {"ts": "2026-10-07T16:01:00Z", "account": "a@x", "pctwk": None, "resetwk": None},
        dict(row("2026-10-05T16:01:00Z", "z@x", 0, None, 1e-05, "2026-10-12T00:00:00Z"), weekly_models=[])]},
    {"name": "summary_no_rows", "now": "2026-10-07T16:20:00Z", "current": None, "rows": []},
    {"name": "summary_current_defaults_to_newest", "now": "2026-10-07T16:20:00Z", "current": None, "rows": fleet([GM_6030])},
    {"name": "summary_empty_current", "now": "2026-10-07T16:20:00Z", "current": "", "rows": fleet()},
    {"name": "summary_burn_after_reset", "now": "2026-10-07T16:20:00Z", "current": "r@x", "rows": [
        row("2026-10-07T15:00:00Z", "r@x", 0, None, 10, "2026-10-07T18:00:00Z"),
        row("2026-10-07T16:10:00Z", "r@x", 0, None, 20, "2026-10-07T18:00:00Z")]},
    {"name": "summary_non_ascii_accounts", "now": "2026-10-07T16:20:00Z", "current": "é@x", "rows": [
        row("2026-10-07T16:00:00Z", "é@x", 0, None, 5, "2026-10-12T00:00:00Z", src="usage-cmd"),
        row("2026-10-07T16:01:00Z", "Z@x", 0, None, 6, "2026-10-12T00:00:00Z"),
        row("2026-10-07T16:02:00Z", "e@x", 0, None, 7, "2026-10-12T00:00:00Z")]},
    {"name": "plan_next_inferred_and_missing", "now": "2026-10-07T16:20:00Z", "current": "a@x", "rows": [
        row("2026-10-07T16:00:00Z", "a@x", 0, None, 100, "2026-10-12T00:00:00Z"),
        row("2026-10-06T10:00:00Z", "b@x", 0, None, 97, "2026-10-07T00:00:00Z", src="usage-cmd"),
        row("2026-10-07T16:05:00Z", "c@x", 0, None, None, None)]},
    {"name": "plan_limit_reached_no_reset", "now": "2026-10-07T16:20:00Z", "current": "a@x", "rows": [
        row("2026-10-07T16:00:00Z", "a@x", 0, None, 100.0, None),
        row("2026-10-07T16:05:00Z", "b@x", 0, None, 40, "2026-10-20T00:00:00Z")]},
    {"name": "summary_bad_weekly_percent", "now": "2026-10-07T16:20:00Z", "current": "s@x", "rows": [
        row("2026-10-07T16:00:00Z", "s@x", 0, None, "lots", "2026-10-12T00:00:00Z")]},
    {"name": "summary_bad_reset", "now": "2026-10-07T16:20:00Z", "current": "s@x", "rows": [
        row("2026-10-07T16:00:00Z", "s@x", 0, None, 10, "soon")]},
]

# #12030 P3c1: weekly_models keys out of sorted order; the port prints them sorted.
MODELS_ORDER = {"now": "2026-10-07T16:20:00Z", "current": "m@x", "rows": [
    row("2026-10-07T16:00:00Z", "m@x", 0, None, 10, "2026-10-12T00:00:00Z", models={"zeta": 1, "alpha": 2})]}


def cache_payload(account, five=12.5, week=84, r5=1791400000, rw=1791500000):
    return account + "\n" + json.dumps({"rate_limits": {"five_hour": {"used_percentage": five, "resets_at": r5},
                                                       "seven_day": {"used_percentage": week, "resets_at": rw}}}) + "\n"


CACHE_NOW = 1_791_380_000.0
CACHE = [
    {"name": "epoch_seconds", "text": cache_payload(GM), "age": 60},
    {"name": "epoch_millis", "text": cache_payload(GM, r5=1791400000123, rw=1791500000999), "age": 60},
    {"name": "iso_strings", "text": cache_payload(GM, r5="2026-10-07T20:50:00Z", rw="2026-10-09T07:00:00.900+00:00"), "age": 60},
    {"name": "fractional_epoch", "text": cache_payload(GM, r5=1791400000.9999996, rw=1791500000.5), "age": 60},
    {"name": "stale", "text": cache_payload(GM), "age": 1801},
    {"name": "edge_of_max_age", "text": cache_payload(GM), "age": 1800},
    {"name": "no_rate_limits", "text": GM + "\n{\"x\": 1}\n", "age": 60},
    {"name": "both_percent_null", "text": cache_payload(GM, five=None, week=None), "age": 60},
    {"name": "one_window_only", "text": GM + "\n" + json.dumps({"rate_limits": {"seven_day": {"used_percentage": 7}}}), "age": 60},
    {"name": "bad_json", "text": GM + "\n{nope", "age": 60},
    {"name": "not_an_object", "text": GM + "\n[1, 2]", "age": 60},
    {"name": "empty_account_line", "text": "  \n" + json.dumps({"rate_limits": {"five_hour": {"used_percentage": 3}}}), "age": 60},
    {"name": "five_hour_is_a_list", "text": GM + "\n" + json.dumps({"rate_limits": {"five_hour": ["x"], "seven_day": {"used_percentage": 1}}}), "age": 60},
    {"name": "reset_garbage", "text": cache_payload(GM, r5="soon"), "age": 60},
    {"name": "reset_empty_string", "text": cache_payload(GM, r5=""), "age": 60},
    {"name": "missing_file", "text": None, "age": 0},
]

CLAUDE_GM = json.dumps({"oauthAccount": {"emailAddress": GM}})
NOW0 = 1_791_380_000.0
IDLE = [["tm-x", "%1"]]

POLL = [
    {"name": "account_change_probe", "state": {"usage": {"account": "a3@example.com", "since": 0}},
     "claude": CLAUDE_GM, "ledger": None, "cache": None, "steps": [
        {"dt": 0, "idle": IDLE}, {"dt": 600, "idle": IDLE}, {"dt": 700, "idle": []}]},
    {"name": "hourly_not_more", "state": {}, "claude": CLAUDE_GM, "ledger": None, "cache": None, "steps": [
        {"dt": 0, "idle": IDLE}, {"dt": 600, "idle": IDLE}, {"dt": 1200, "idle": IDLE}, {"dt": 3700, "idle": IDLE}]},
    {"name": "pending_retries_capped_at_three", "state": {"usage": {"account": "other@x", "since": 0}},
     "claude": CLAUDE_GM, "ledger": None, "cache": None, "steps": [
        {"dt": 0, "idle": IDLE}, {"dt": 600, "idle": IDLE}, {"dt": 1200, "idle": IDLE},
        {"dt": 1800, "idle": IDLE}, {"dt": 4900, "idle": IDLE}]},
    {"name": "cache_sample_recorded_once", "state": {}, "claude": CLAUDE_GM, "ledger": None,
     "cache": {"text": cache_payload(GM), "age": 60}, "steps": [
        {"dt": 0, "idle": IDLE}, {"dt": 60, "idle": IDLE}]},
    {"name": "cache_of_another_account", "state": {}, "claude": CLAUDE_GM, "ledger": None,
     "cache": {"text": cache_payload("a1@example.com"), "age": 60}, "steps": [{"dt": 0, "idle": IDLE}]},
    {"name": "carry_over_after_login", "state": {}, "claude": CLAUDE_GM,
     "ledger": json.dumps(row("2026-10-07T23:00:00Z", "a3@example.com", 5, "2026-10-07T21:46:40Z", 27, "2026-10-09T01:33:20Z")) + "\n",
     "cache": {"text": cache_payload(GM), "age": 60}, "steps": [{"dt": 0, "idle": IDLE}]},
    {"name": "dry_run_samples_and_probes_nothing", "state": {}, "claude": CLAUDE_GM, "ledger": None,
     "cache": {"text": cache_payload(GM), "age": 60}, "steps": [{"dt": 0, "idle": IDLE, "dry_run": True}]},
    {"name": "alerts_from_the_ledger", "state": {}, "claude": CLAUDE_GM,
     "ledger": "".join(json.dumps(r) + "\n" for r in fleet([GM_6030])) + "not json\n\n[1]\n{\"account\": \"\", \"ts\": \"x\"}\n",
     "cache": None, "steps": [{"now": T("2026-10-07T16:20:00Z").timestamp(), "idle": []}]},
    {"name": "no_account", "state": {"other": 1}, "claude": None, "ledger": None, "cache": None,
     "steps": [{"dt": 0, "idle": IDLE}]},
    {"name": "account_not_a_string", "state": {}, "claude": json.dumps({"oauthAccount": "x"}), "ledger": None,
     "cache": None, "steps": [{"dt": 0, "idle": IDLE}]},
    {"name": "crlf_ledger_lines", "state": {}, "claude": CLAUDE_GM,
     "ledger": json.dumps(row("2026-10-07T16:12:00Z", GM, 9, "2026-10-07T20:50:00Z", 84, "2026-10-09T07:00:00Z", src="usage-cmd"))
     + "\r\n" + json.dumps(row("2026-10-07T16:13:00Z", GM, 9, "2026-10-07T20:50:00Z", 85, "2026-10-09T07:00:00Z", src="usage-cmd")) + "\r",
     "cache": None, "steps": [{"now": T("2026-10-07T16:20:00Z").timestamp(), "idle": IDLE}]},
    # #12030 P3c0 (45a62e8470): other 5h reset, same weekly meter 10 min after a3's row: refused, no write.
    {"name": "carry_over_pct_and_reset", "state": {}, "claude": CLAUDE_GM,
     "ledger": json.dumps(row("2026-10-07T13:23:20Z", "a3@example.com", 5, "2026-10-07T20:00:00Z", 84, "2026-10-08T22:53:20Z")) + "\n",
     "cache": {"text": cache_payload(GM), "age": 60}, "steps": [{"dt": 0, "idle": IDLE}]},
    # #12030 P3c0: an `invalid` row is skipped by read_ledger.
    {"name": "invalid_rows_skipped", "state": {}, "claude": CLAUDE_GM, "cache": None,
     "ledger": jl(*fleet([GM_6030]), dict(row("2026-10-07T16:19:00Z", GM, 1, "2026-10-07T20:50:00Z", 99, "2026-10-09T07:00:00Z"),
                                          invalid=True, invalid_reason="synthetic"),
                  dict(row("2026-10-07T16:19:30Z", "a5@example.com", 0, None, 51, "2026-10-12T11:00:00Z"), invalid=False)),
     "steps": [{"now": T("2026-10-07T16:20:00Z").timestamp(), "idle": []}]},
]

NOTIFY = [
    ["Architect watchdog", "[tm-architect]: architect_dead: no pane for tm-architect"],
    ["Architect watchdog", 'say "hi" then C:\\temp\\x and \\"both\\"'],
    ["T\"i\\tle", "café ❯ 📅 done"],
    ["", ""],
]


# #12030 P3c2: parse_reset, as [name, text, captured]. Synthetic phrases in
# /usage's shape; the DST cases are New York's 2026 change days.
CAP = "2026-10-07T16:12:00Z"
NYZ = " (America/New_York)"
RESET = [
    ["time_later_today", "Resets 4:50pm" + NYZ, CAP],
    ["time_rolls_to_next_day", "Resets 4:50pm" + NYZ, "2026-10-07T21:00:00Z"],
    ["time_equal_rolls", "Resets 12:12pm" + NYZ, CAP],
    ["time_seconds_roll", "Resets 12:12pm" + NYZ, "2026-10-07T16:12:30.5Z"],
    ["time_no_zone_is_new_york", "Resets 4:50pm", CAP],
    ["time_hour_only", "Resets 5pm", CAP],
    ["time_noon_and_midnight", "Resets 12am" + NYZ, CAP],
    ["time_noon", "Resets 12pm (Europe/London)", "2026-10-07T09:00:00Z"],
    ["time_hour_wraps_mod_12", "Resets 13pm", CAP],
    ["time_zero_hour", "Resets 0:05am", CAP],
    ["time_spaces", "Resets   4:50 pm   (America/New_York)", CAP],
    ["time_zone_no_space", "Resets 4:50pm(America/New_York)", CAP],
    ["time_other_zone", "Resets 9am (Asia/Kolkata)", CAP],
    ["time_unicode_digits", "Resets ٤:٥٠pm", CAP],
    ["time_separator_space", "Resets\u001c4:50pm", CAP],
    ["date_form", "Resets Oct 9 at 3am" + NYZ, CAP],
    ["date_no_at", "Resets Oct 9 3am", CAP],
    ["date_long_month", "Resets October 9 at 3:15am", CAP],
    ["date_caps_month", "Resets OCT 9 at 3am", CAP],
    ["date_within_a_day_before", "Resets Oct 7 at 1am", CAP],
    ["date_rolls_to_next_year", "Resets Oct 5 at 3am", CAP],
    ["date_year_end", "Resets Jan 2 at 3am", "2026-12-30T12:00:00Z"],
    ["date_trailing_words", "Resets Oct 9 at 3am and more", CAP],
    ["date_leap_day_next_year", "Resets Feb 29 at 3am", "2027-03-01T12:00:00Z"],
    ["date_lord_howe", "Resets Oct 9 at 3am (Australia/Lord_Howe)", CAP],
    ["gap_time_form", "Resets 2:30am" + NYZ, "2026-03-08T06:00:00Z"],
    ["gap_date_form", "Resets Mar 8 at 2:30am" + NYZ, "2026-03-01T06:00:00Z"],
    ["overlap_date_form", "Resets Nov 1 at 1:30am" + NYZ, "2026-10-25T06:00:00Z"],
    ["overlap_time_first_pass", "Resets 1:45am" + NYZ, "2026-11-01T05:30:00Z"],
    ["overlap_time_second_pass", "Resets 1:45am" + NYZ, "2026-11-01T06:30:00Z"],
    ["overlap_time_second_pass_rolls", "Resets 1:15am" + NYZ, "2026-11-01T06:30:00Z"],
    ["overlap_lord_howe_second_pass", "Resets 1:50am (Australia/Lord_Howe)", "2026-04-04T15:10:00Z"],
    ["second_resets_line", "Resets x\nResets 4pm", CAP],
    ["zone_after_newline", "Resets 4pm\n(Europe/London)", CAP],
    ["word_inside", "XResets 4pm", CAP],
    ["none_no_resets", "no resets here", CAP],
    ["none_bare_word", "Resets", CAP],
    ["none_soon", "Resets soon", CAP],
    ["none_three_digit_hour", "Resets 123pm", CAP],
    ["none_one_digit_minute", "Resets 4:5pm", CAP],
    ["none_upper_pm", "Resets 4:50PM", CAP],
    ["none_lowercase_word", "resets 4pm", CAP],
    ["none_two_slash_zone", "Resets 4:50pm (America/Argentina/Buenos_Aires)", CAP],
    ["none_three_digit_day", "Resets Oct 123 at 3am", CAP],
    ["none_time_trailing_words", "Resets 4pm later", CAP],
    ["none_at_without_space", "Resets Oct 9 at3am", CAP],
    ["raises_unknown_month", "Resets Foo 9 at 3am", CAP],
    ["raises_leap_day", "Resets Feb 29 at 3am", CAP],
    ["raises_leap_day_after_this_years", "Resets Feb 29 at 3am", "2028-03-05T12:00:00Z"],
    ["raises_bad_minute", "Resets 3:99pm", CAP],
    ["raises_bad_minute_date", "Resets Oct 9 at 3:60am", CAP],
    ["raises_day_zero", "Resets Oct 0 at 3am", CAP],
    ["raises_unknown_zone", "Resets 4pm (Mars/Olympus)", CAP],
    ["raises_year_10000", "Resets Jan 1 at 3am", "9999-12-31T12:00:00Z"],
]

# #12030 P3c2: parse_usage_capture, as [name, text, captured].
SESSION = "  Current session\n  ████▌   9% used\n  Resets 4:50pm" + NYZ + "\n"
WEEK = "  Current week (all models)\n  ████   84% used\n  Resets Oct 9 at 3am" + NYZ
CAPTURE = [
    ["sample", SESSION + WEEK, CAP],
    ["model_block", SESSION + WEEK + "\n  Current week (Fable)\n  0% used\n  Resets Oct 9 at 3am" + NYZ, CAP],
    ["garbage", "no figures here", CAP],
    ["empty", "", CAP],
    ["weekly_only", WEEK, CAP],
    ["session_only", SESSION, CAP],
    ["floats", "Current session\n12.5% used\nCurrent week\n84.0% used", CAP],
    ["week_all_and_case", "CURRENT SESSION\n1% used\nCurrent Week (ALL)\n2% used", CAP],
    ["week_unclosed_paren", "Current week (all models\n3% used", CAP],
    ["week_empty_model", "Current session\n1% used\nCurrent week ()\n4% used", CAP],
    ["week_first_paren_wins", "Current session\n1% used\nCurrent week (Fable) (all)\n4% used", CAP],
    ["models_out_of_order", "Current session\n1% used\nCurrent week (Zeta)\n1% used\nCurrent week (Alpha)\n2% used", CAP],
    ["model_only", "Current week (Fable)\n5% used", CAP],
    ["before_any_block", "9% used\nResets 4pm\nCurrent session\nResets 5pm", CAP],
    ["later_overwrites", SESSION + "Current session\n15% used\nResets soon", CAP],
    ["same_line_header", "Current session 9% used\nCurrent week 8% used", CAP],
    ["pct_spacing", "Current session\n9 %  used\nCurrent week\nbar 7%used", CAP],
    ["pct_upper_used", "Current session\n9% Used", CAP],
    ["pct_first_number_fails", "Current session\n1.2.3% used", CAP],
    ["pct_unicode_digits", "Current week\n٨٤% used", CAP],
    ["resets_line_with_pct", "Current session\nResets 5% used", CAP],
    ["line_endings", "Current session\r\n9% used\rResets 4:50pm\u2028Current week\x0b84% used\x1cResets Oct 9 at 3am", CAP],
    ["indented_resets_lowercase", "Current session\n9% used\nresets 4pm", CAP],
    ["gap_reset", "Current session\n9% used\nResets 2:30am" + NYZ, "2026-03-08T06:00:00Z"],
    ["overlap_reset_second_pass", "Current session\n9% used\nResets 1:45am" + NYZ, "2026-11-01T06:30:00Z"],
    ["raises_bad_reset", "Current session\n9% used\nResets Foo 9 at 3am", CAP],
    ["raises_model_block_reset", "Current session\n9% used\nCurrent week (Fable)\n1% used\nResets 4pm (Mars/Olympus)", CAP],
    ["raises_infinite_percent", "Current session\n" + "9" * 400 + "% used", CAP],
    ["percent_rounds_to_float_int", "Current session\n9007199254740993% used", CAP],
]
# #12030 P3c2 ruling huge_integral_percent_refused: Python keeps the big int.
HUGE_PERCENT = "Current session\n" + "9" * 25 + "% used"

# #12030 P3c3: invalidate_row(ts, account, reason) over a ledger of these bytes.
INV_TS, INV_ACCT = "2026-11-25T23:54:29Z", "b@example.com"
INV_ROW = row(INV_TS, INV_ACCT, None, None, 84, "2026-11-30T14:59:00Z", src="usage-cmd")
KEEP_ROW = row("2026-11-25T23:48:22Z", "r@example.com", None, None, 84, "2026-11-30T15:00:00Z")
INV_HEAD = '"ts": "%s", "account": "%s"' % (INV_TS, INV_ACCT)


def inv(name, ledger, ts=INV_TS, account=INV_ACCT, reason="old meter"):
    return {"name": name, "ledger": ledger, "ts": ts, "account": account, "reason": reason}


INVALIDATE = [
    inv("marks_one", jl(KEEP_ROW, INV_ROW)),
    inv("already_invalid_is_not_marked_again", jl(KEEP_ROW, dict(INV_ROW, invalid=True, invalid_reason="old"))),
    inv("marks_every_match", jl(INV_ROW, KEEP_ROW, INV_ROW)),
    inv("no_match_keeps_crlf", jl(KEEP_ROW, INV_ROW).replace("\n", "\r\n"), ts="2026-01-01T00:00:00Z"),
    inv("match_rewrites_crlf_and_cr", json.dumps(KEEP_ROW) + "\r\n" + json.dumps(INV_ROW) + "\r"
        + json.dumps(KEEP_ROW) + "\r\n"),
    inv("no_trailing_newline_gains_one", json.dumps(KEEP_ROW) + "\n" + json.dumps(INV_ROW)),
    inv("blank_and_garbage_lines_kept", "\nnot json\n[1, 2]\n" + jl(INV_ROW) + "\n   \n{\"ts\": \n"),
    inv("falsy_invalid_keeps_its_place", '{"invalid": false, ' + INV_HEAD + ', "invalid_reason": "x", "pctwk": 1}\n'),
    inv("zero_invalid_is_marked", '{"ts":"%s","account":"%s","invalid":0}\n' % (INV_TS, INV_ACCT)),
    inv("other_lines_keep_their_bytes", '{"ts":"a","account":"r@example.com","pctwk":1.50}\n' + jl(INV_ROW)),
    inv("python_values_round_trip", '{' + INV_HEAD + ', "pctwk": 1e-05, "pct5h": 84.0, "big": '
        '123456789012345678901234567890, "nan": NaN, "inf": -Infinity, "huge": 1E400, "neg0": -0.0, '
        '"esc": "\\u00e9\\ud83d\\ude00 \\"q\\" \\u0001\\/", "dup": 1, "dup": 2, "list": [1, {"a": null}]}\n'),
    inv("non_ascii_account_and_reason", jl(dict(INV_ROW, account="é@example.com")), account="é@example.com",
        reason="ancien compteur \u2713"),
    inv("ts_must_be_the_same_string", jl(dict(INV_ROW, ts="2026-11-25T23:54:29+00:00"))),
    inv("non_string_ts_never_matches", '{"ts": 5, "account": "b@example.com"}\n', ts="5"),
    inv("account_must_match", jl(dict(INV_ROW, account="c@example.com"))),
    inv("empty_reason", jl(INV_ROW), reason=""),
    inv("empty_ledger", ""),
    inv("only_newlines", "\n\n"),
    inv("missing_ledger", None),
]
# #12030 P3c3 ruling invalidate_splits_lines_as_read_ledger: a U+2028 in a row.
INVALIDATE_LINE_SEPARATOR = inv("line_separator_in_a_row",
                                jl(dict(KEEP_ROW, note="a\u2028b\u0085c")).replace("\\u2028", "\u2028")
                                .replace("\\u0085", "\u0085") + jl(INV_ROW))

# #12030 P3c3: main(argv) with now_utc() fixed at CLI_NOW, as
# {name, argv, ledger, claude, cache: {text, age}, stdin}.
CLI_NOW = "2026-10-07T16:20:00Z"
CLI_SAMPLE = ("  Current session\n  ████▌   9% used\n  Resets 4:50pm (America/New_York)\n"
              "  Current week (all models)\n  ████   84% used\n  Resets Oct 9 at 3am (America/New_York)")
FLEET_LEDGER = jl(*sorted(fleet([GM_6030]), key=lambda r: r["ts"]))
OTHER_84 = row("2026-10-07T16:10:00Z", A3, None, None, 84, "2026-10-09T07:00:00Z", src="usage-cmd")
CACHE_84 = cache_payload(GM, r5=1791400000, rw="2026-10-09T07:00:00Z")


def cli(name, argv, ledger=None, claude=None, cache=None, stdin=""):
    return {"name": name, "argv": argv, "ledger": ledger, "claude": claude, "cache": cache, "stdin": stdin}


CLI = [
    cli("help_top", ["-h"]),
    cli("help_summary", ["summary", "-h"]),
    cli("help_ingest", ["ingest", "-h"]),
    cli("help_invalidate", ["invalidate", "-h"]),
    cli("no_command", []),
    cli("bad_command", ["bogus"]),
    cli("ingest_unknown_option", ["ingest", "--bogus"]),
    cli("summary_extra_argument", ["summary", "extra"]),
    cli("option_missing_value", ["ingest", "--source"]),
    cli("invalidate_missing_required", ["invalidate", "--ts", "x"]),
    cli("summary_fleet", ["summary"], ledger=FLEET_LEDGER, claude=CLAUDE_GM),
    cli("summary_current_from_newest_row", ["summary"], ledger=FLEET_LEDGER),
    cli("summary_no_ledger", ["summary"]),
    cli("summary_bad_reset_raises", ["summary"], ledger=jl(row("2026-10-07T16:00:00Z", GM, 0, None, 10, "soon"))),
    cli("plan_fleet", ["plan"], ledger=FLEET_LEDGER, claude=CLAUDE_GM),
    cli("plan_no_ledger", ["plan"]),
    cli("sample_records", ["sample"], claude=CLAUDE_GM, cache={"text": cache_payload(GM), "age": 60}),
    cli("sample_appends_to_ledger", ["sample"], ledger=jl(KEEP_ROW), claude=CLAUDE_GM,
        cache={"text": cache_payload(GM), "age": 60}),
    cli("sample_no_cache", ["sample"], claude=CLAUDE_GM),
    cli("sample_other_account_cache", ["sample"], claude=CLAUDE_GM, cache={"text": cache_payload(A3), "age": 60}),
    cli("sample_stale_cache", ["sample"], claude=CLAUDE_GM, cache={"text": cache_payload(GM), "age": 1801}),
    cli("sample_unchanged", ["sample"], claude=CLAUDE_GM, cache={"text": cache_payload(GM), "age": 60},
        ledger=jl(row("2026-10-07T16:00:00Z", GM, 12.5, "2026-10-07T19:06:40Z", 84, "2026-10-08T22:53:20Z",
                      src="statusline-cache"))),
    cli("sample_refused_carry_over", ["sample"], claude=CLAUDE_GM, ledger=jl(OTHER_84),
        cache={"text": CACHE_84, "age": 60}),
    cli("ingest_account_flag", ["ingest", "--account", "a@example.com"], stdin=CLI_SAMPLE),
    cli("ingest_appends_to_ledger", ["ingest", "--account", "a@example.com"], ledger=jl(KEEP_ROW), stdin=CLI_SAMPLE),
    cli("ingest_non_email_account", ["ingest", "--account", "acct6"], stdin=CLI_SAMPLE),
    cli("ingest_whitespace_account", ["ingest", "--account", "a b@example.com"], stdin=CLI_SAMPLE),
    cli("ingest_no_dot_after_at", ["ingest", "--account", "a@xcom"], stdin=CLI_SAMPLE),
    cli("ingest_dot_last", ["ingest", "--account", "a@x."], stdin=CLI_SAMPLE),
    cli("ingest_trailing_newline_account", ["ingest", "--account", "a@example.com\n"], stdin=CLI_SAMPLE),
    cli("ingest_two_newlines_account", ["ingest", "--account", "a@example.com\n\n"], stdin=CLI_SAMPLE),
    cli("ingest_separator_account", ["ingest", "--account", "a\u001cb@example.com"], stdin=CLI_SAMPLE),
    cli("ingest_non_ascii_account", ["ingest", "--account", "é@example.com"], stdin=CLI_SAMPLE),
    cli("ingest_account_from_claude", ["ingest"], claude=CLAUDE_GM, stdin=CLI_SAMPLE),
    cli("ingest_empty_account_falls_back", ["ingest", "--account", ""], claude=CLAUDE_GM, stdin=CLI_SAMPLE),
    cli("ingest_no_account", ["ingest"], stdin=CLI_SAMPLE),
    cli("ingest_no_figures", ["ingest", "--account", "a@example.com"], stdin="nothing here"),
    cli("ingest_empty_stdin", ["ingest", "--account", "a@example.com"]),
    cli("ingest_source_flag", ["ingest", "--source", "manual", "--account", "a@example.com"], stdin=CLI_SAMPLE),
    cli("ingest_crlf_stdin", ["ingest", "--account", "a@example.com"], stdin=CLI_SAMPLE.replace("\n", "\r\n")),
    cli("ingest_refused_carry_over", ["ingest", "--account", GM], ledger=jl(OTHER_84), stdin=CLI_SAMPLE),
    cli("ingest_bad_reset_raises", ["ingest", "--account", "a@example.com"],
        stdin="Current session\n9% used\nResets Foo 9 at 3am"),
    cli("invalidate_marks", ["invalidate", "--ts", INV_TS, "--account", INV_ACCT, "--reason", "old meter"],
        ledger=jl(KEEP_ROW, INV_ROW)),
    cli("invalidate_no_match", ["invalidate", "--ts", INV_TS, "--account", "z@example.com", "--reason", "r"],
        ledger=jl(KEEP_ROW, INV_ROW)),
    cli("invalidate_missing_ledger", ["invalidate", "--ts", INV_TS, "--account", INV_ACCT, "--reason", "r"]),
]
# #12030 P3c3 ruling repr_keeps_non_printable_non_ascii: U+3000 in a refused label.
CLI_REPR = cli("ingest_unicode_space_account", ["ingest", "--account", "a\u3000b@example.com"], stdin=CLI_SAMPLE)


# #12030 P3c4: usage-probe.sh <session> <pane> <account> against FAKE_TMUX, a
# POSIX sh stand-in for tmux whose state lives in files under __DIR__. It logs
# every call's argv (fields ended by \x1f, one call per line), drops a leading
# `-u` and `-S <socket>`, reads `-l [--] <text>` as typing, and draws a box
# bounded by real rule rows. Its mode file picks the screen: ok, suggestion,
# busy (esc to interrupt below the box), busy_above (an indented one above
# it), missing (capture-pane fails), deaf (typing never echoes), stutter
# (typing echoes twice), noresets (/usage shows nothing), dashes (rule rows of
# ASCII dashes, as test_usage.py draws them), hang (capture-pane never exits)
# and hang_shown (it never exits once /usage shows); the two hang modes serve
# the Rust lifecycle tests only.
PROBE_NOW = "2026-10-07T16:20:00Z"
PROBE_ACCT = "a@example.com"
FAKE_TMUX = r'''#!/bin/sh
D='__DIR__'
for a in "$@"; do printf '%s\037' "$a"; done >> "$D/log"
printf '\n' >> "$D/log"
[ "$1" = "-u" ] && shift
[ "$1" = "-S" ] && shift 2
verb=$1
shift
mode=$(cat "$D/mode")
R='────────────────────────────────────────'
[ "$mode" = dashes ] && R='--------------------'
case "$verb" in
capture-pane)
  [ "$mode" = missing ] && { echo "can't find pane: $2" >&2; exit 1; }
  [ "$mode" = hang ] && { echo "$$ $PPID" > "$D/pids"; exec sleep 30; }
  [ "$mode" = hang_shown ] && [ -e "$D/shown" ] && { echo "$$ $PPID" > "$D/pids"; exec sleep 30; }
  if [ -e "$D/shown" ] && [ "$mode" != noresets ]; then
    printf '%s\n' '  Current session' '  9% used' '  Resets 4:50pm (America/New_York)' \
      '  Current week (all models)' '  84% used' '  Resets Oct 9 at 3am (America/New_York)'
  fi
  [ "$mode" = busy_above ] && printf '  esc to interrupt\n'
  printf '%s\n' "$R"
  if [ -e "$D/suggestion" ]; then
    case " $* " in
    *" -e "*) printf '\342\235\257 \033[2mtry this\033[0m\n' ;;
    *) printf '\342\235\257 try this\n' ;;
    esac
  else
    printf '\342\235\257 %s\n' "$(cat "$D/input")"
  fi
  printf '%s\n' "$R"
  [ "$mode" = busy ] && printf 'esc to interrupt\n'
  ;;
send-keys)
  shift 2
  if [ "$1" = "-l" ]; then
    shift
    [ "$1" = "--" ] && shift
    rm -f "$D/suggestion"
    case "$mode" in
    deaf) ;;
    stutter) printf '%s%s' "$1" "$1" >> "$D/input" ;;
    *) printf '%s' "$1" >> "$D/input" ;;
    esac
  else
    case "$1" in
    Enter) [ "$(cat "$D/input")" = "/usage" ] && { : > "$D/input"; : > "$D/shown"; } ;;
    Escape) : > "$D/esc" ;;
    C-u) : > "$D/input" ;;
    esac
  fi
  ;;
esac
exit 0
'''
PROBE_ENV = {"RC_ECHO_TRIES": "2", "RC_ECHO_SLEEP": "0", "USAGE_WAIT_TRIES": "2", "USAGE_WAIT_SLEEP": "0"}


def probe(name, mode="ok", input="", argv=None, env=None, ledger=None):
    return {"name": name, "mode": mode, "input": input, "argv": ["tm-x", "%1", PROBE_ACCT] if argv is None else argv,
            "env": dict(PROBE_ENV, **(env or {})), "ledger": ledger}


PROBE = [
    probe("types_reads_escapes_and_ingests"),
    probe("suggestion_is_typed_over", mode="suggestion"),
    probe("draft_is_never_typed_over", input="half a thought"),
    probe("running_turn_below_the_box", mode="busy"),
    probe("running_turn_above_the_box", mode="busy_above"),
    probe("missing_pane", mode="missing"),
    probe("echo_never_shows", mode="deaf"),
    probe("doubled_echo_is_cleared", mode="stutter"),
    probe("no_resets_line", mode="noresets"),
    probe("non_email_account", argv=["tm-x", "%1", "acct6"]),
    probe("socket_from_env", env={"TMUX_SOCKET": "<scratch>/fleet.sock"}),
    probe("empty_socket_is_unset", env={"TMUX_SOCKET": ""}),
    probe("one_echo_try", env={"RC_ECHO_TRIES": "1"}, mode="deaf"),
    probe("appends_to_ledger", ledger=jl(KEEP_ROW)),
    probe("extra_argument_ignored", argv=["tm-x", "%1", PROBE_ACCT, "extra"]),
    probe("no_arguments", argv=[]),
    probe("empty_account", argv=["tm-x", "%1", ""]),
]
# #12030 P3c4 ruling probe_send_reading_fails_closed: test_usage.py's own box,
# ruled by dashes, which the port's send reading does not read as a box.
PROBE_DASHES = probe("dash_rule_box", mode="dashes")
# The clock: usage.py's now_utc() fixed at PROBE_NOW, as run_cli fixes it.
PROBE_BOOT = '''import importlib.util, runpy, sys
from datetime import datetime, timezone
script = sys.argv[1]
sys.argv = sys.argv[1:]
if script.endswith("/usage.py"):
    spec = importlib.util.spec_from_file_location("usage", script)
    u = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(u)
    u.now_utc = lambda: datetime.fromisoformat(%r.replace("Z", "+00:00"))
    sys.exit(u.main())
runpy.run_path(script, run_name="__main__")
''' % PROBE_NOW


# --- runners --------------------------------------------------------------------

def iso_or_none(dt):
    return u.iso(dt) if dt else None


def plan_summary(p):
    rw = p["runway"]
    return {
        "need": p["need"], "switch_at": iso_or_none(p["switch_at"]),
        "triggers": [[u.iso(t), text] for t, text in p["triggers"]],
        "next": p["next"][0] if p["next"] else None,
        "alternatives": [a for a, _ in p["alternatives"]],
        "skipped": [list(s) for s in p["skipped"]], "note": p.get("note"),
        "runway": None if rw is None else {
            "left": rw["left"], "rate": rw["rate"], "rate_account": rw["rate_account"], "missing": rw["missing"],
            "first_reset": None if rw["first_reset"] is None else [u.iso(rw["first_reset"][0]), rw["first_reset"][1]],
            "runway_h": rw["runway_h"], "gap_h": rw["gap_h"], "covers_gap": rw["covers_gap"]},
    }


def effective_summary(e):
    return {"pct5h": e["pct5h"], "pctwk": e["pctwk"], "reset5h": iso_or_none(e["reset5h"]),
            "resetwk": iso_or_none(e["resetwk"]), "inferred5h": e["inferred5h"], "inferredwk": e["inferredwk"],
            "stale": e["stale"], "age": e["age"]}


def project_summary(p):
    return None if p is None else {"rate": p["rate"], "at": u.iso(p["at"]), "reset": iso_or_none(p["reset"]),
                                   "before_reset": p["before_reset"], "pct": p["pct"]}


def sorted_rows(rows):
    return sorted(rows, key=lambda r: r["ts"])  # read_ledger's order


def wrapper_rows(case):
    now = T(case["now"])
    rows = sorted_rows(case["rows"])
    step = lambda st, now_ts, idle, dry: u.usage_alerts(rows, now, case["current"])
    open(fc.LOG, "w").close()
    got = fc.usage_alerts({}, now.timestamp(), [], step=step)
    logged = [line.split(" ", 1)[1].rstrip("\n") for line in open(fc.LOG)]
    return {"alerts": got, "log": logged}


def set_files(sc):
    for name, key in ((u.CLAUDE_JSON, "claude"), (u.LEDGER, "ledger")):
        if os.path.exists(name):
            os.remove(name)
        if sc.get(key) is not None:
            with open(name, "w", newline="") as f:
                f.write(sc[key])
    if os.path.exists(u.CACHE):
        os.remove(u.CACHE)
    if sc.get("cache"):
        with open(u.CACHE, "w") as f:
            f.write(sc["cache"]["text"])
        when = NOW0 - sc["cache"]["age"]
        os.utime(u.CACHE, (when, when))


def run_poll(sc):
    set_files(sc)
    state = json.loads(json.dumps(sc["state"]))
    out = []
    for i, st in enumerate(sc["steps"]):
        launched = []
        now_ts = st["now"] if "now" in st else NOW0 + st["dt"]
        got = outcome(u.poll_step, state, now_ts, [tuple(p) for p in st["idle"]], st.get("dry_run", False),
                      lambda *a: launched.append(list(a)))
        ledger = open(u.LEDGER, newline="").read() if os.path.exists(u.LEDGER) else None  # the bytes, untranslated
        res = {"step": i, "now": now_ts, "state": json.loads(json.dumps(state.get("usage"))),
               "has_usage": "usage" in state,
               "launched": launched, "ledger": ledger}
        res.update({"alerts": [list(a) for a in got["ok"]]} if "ok" in got else got)
        out.append([sc["name"], res])
    return out


def run_cache(case):
    if os.path.exists(u.CACHE):
        os.remove(u.CACHE)
    if case["text"] is not None:
        with open(u.CACHE, "w") as f:
            f.write(case["text"])
        when = CACHE_NOW - case["age"]
        os.utime(u.CACHE, (when, when))
    got = outcome(u.read_cache, datetime.fromtimestamp(CACHE_NOW, UTC))
    if "ok" in got and got["ok"] is not None:
        acct, mtime, data = got["ok"]
        got = {"ok": [acct, mtime.timestamp(), data]}
    return [case["name"], got]


def run_display(fn, args):
    now = T(DISPLAY_NOW)
    if fn == "_dur":
        return [fn, args, u._dur(args[0])]
    dt = T(args[0]) if args[0] else None
    got = u._in(dt, now, args[1]) if fn == "_in" else u._reset_text(dt, now)
    return [fn, args, got]


def run_record(case):
    if os.path.exists(u.LEDGER):
        os.remove(u.LEDGER)
    if case["ledger"] is not None:
        with open(u.LEDGER, "w", newline="") as f:
            f.write(case["ledger"])
    rows = u.read_ledger()
    err = io.StringIO()
    with contextlib.redirect_stderr(err):
        got = outcome(u.record_reading, case.get("account", GM), case.get("source", "usage-cmd"), T(case["when"]),
                      case["data"], rows, None, case.get("force", False))
    ledger = open(u.LEDGER, newline="").read() if os.path.exists(u.LEDGER) else None
    return [case["name"], dict(got, ledger=ledger, stderr=err.getvalue())]


def run_format(case):
    rows, now = sorted_rows(case["rows"]), T(case["now"])
    return [case["name"], {
        "plan": outcome(lambda: u.format_plan(u.plan(rows, now, case["current"]))),
        "summary": outcome(lambda: u.format_summary(rows, now, case["current"]))}]


def run_reset(name, text, captured):
    return [name, outcome(lambda: u.iso(u.parse_reset(text, T(captured))))]


def run_capture(name, text, captured):
    return [name, outcome(u.parse_usage_capture, text, T(captured))]


def scrub(text):
    """The scratch directory as <scratch>, so a path in a message is stable."""
    return None if text is None else text.replace(SCRATCH, "<scratch>")


def set_ledger(text):
    for name in (u.LEDGER, u.LEDGER + ".tmp"):
        if os.path.exists(name):
            os.remove(name)
    if text is not None:
        with open(u.LEDGER, "w", encoding="utf-8", newline="") as f:
            f.write(text)


def ledger_bytes():
    if not os.path.exists(u.LEDGER):
        return None
    with open(u.LEDGER, encoding="utf-8", newline="") as f:
        return f.read()


def run_invalidate(case):
    set_ledger(case["ledger"])
    got = outcome(u.invalidate_row, case["ts"], case["account"], case["reason"])
    return [case["name"], dict(got, ledger=ledger_bytes(), tmp_left=os.path.exists(u.LEDGER + ".tmp"))]


def run_cli(case):
    """main(argv) as the shell runs it: prog usage.py, stdin decoded with
    universal newlines, an uncaught exception printed as the traceback's last
    line with exit 1."""
    set_ledger(case["ledger"])
    for name, text in ((u.CLAUDE_JSON, case["claude"]), (u.CACHE, (case["cache"] or {}).get("text"))):
        if os.path.exists(name):
            os.remove(name)
        if text is not None:
            with open(name, "w", encoding="utf-8") as f:
                f.write(text)
    if case["cache"]:
        when = T(CLI_NOW).timestamp() - case["cache"]["age"]
        os.utime(u.CACHE, (when, when))
    out, err = io.StringIO(), io.StringIO()
    real_now, real_stdin, real_argv0 = u.now_utc, sys.stdin, sys.argv[0]
    u.now_utc = lambda: T(CLI_NOW)
    sys.stdin = io.TextIOWrapper(io.BytesIO(case["stdin"].encode("utf-8")), encoding="utf-8")
    sys.argv[0] = "usage.py"
    raised = None
    try:
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                code = u.main(case["argv"])
            except SystemExit as e:
                code = e.code
            except Exception as e:  # noqa: BLE001 - the golden records the traceback's last line
                raised = type(e).__name__
                print(f"{raised}: {e}", file=sys.stderr)
                code = 1
    finally:
        u.now_utc, sys.stdin, sys.argv[0] = real_now, real_stdin, real_argv0
    res = {"code": code, "stdout": out.getvalue(), "stderr": scrub(err.getvalue()), "ledger": ledger_bytes()}
    if raised:
        res["raises"] = raised
    return [case["name"], res]


def _exe(path, body):
    with open(path, "w", encoding="utf-8") as f:
        f.write(body)
    os.chmod(path, 0o755)


def probe_calls(log_path):
    """FAKE_TMUX's log: one argv list per call."""
    if not os.path.exists(log_path):
        return []
    with open(log_path, encoding="utf-8") as f:
        return [line.rstrip("\n").split("\x1f")[:-1] for line in f]


def run_probe(case):
    """usage-probe.sh as the poller starts it, in an emptied environment:
    PATH holds FAKE_TMUX, a no-op sleep, a fixed date and a python3 that
    fixes usage.py's clock; HOME and every usage path sit in the case dir."""
    d = os.path.join(SCRATCH, "probe-" + case["name"])
    stub, st = os.path.join(d, "bin"), os.path.join(d, "tmux")
    os.makedirs(stub)
    os.makedirs(st)
    _exe(os.path.join(stub, "tmux"), FAKE_TMUX.replace("__DIR__", st))
    _exe(os.path.join(stub, "sleep"), "#!/bin/sh\nexit 0\n")
    _exe(os.path.join(stub, "date"), "#!/bin/sh\necho %s\n" % PROBE_NOW)
    with open(os.path.join(d, "boot.py"), "w", encoding="utf-8") as f:
        f.write(PROBE_BOOT)
    _exe(os.path.join(stub, "python3"), '#!/bin/sh\nexec "%s" -B -I "%s" "$@"\n'
         % (sys.executable, os.path.join(d, "boot.py")))
    for name, text in (("mode", case["mode"]), ("input", case["input"])):
        with open(os.path.join(st, name), "w", encoding="utf-8") as f:
            f.write(text)
    if case["mode"] == "suggestion":
        open(os.path.join(st, "suggestion"), "w").close()
    ledger = os.path.join(d, "ledger.jsonl")
    if case["ledger"] is not None:
        with open(ledger, "w", encoding="utf-8", newline="") as f:
            f.write(case["ledger"])
    env = {"PATH": stub + ":/usr/bin:/bin", "HOME": d, "USAGE_LEDGER": ledger,
           "USAGE_CLAUDE_JSON": os.path.join(d, "claude.json"), "SUPERVISOR_INBOX_DIR": os.path.join(d, "inbox"),
           "USAGE_STATUSLINE_CACHE": os.path.join(d, "cache.json")}
    env.update({k: v.replace("<scratch>", d) for k, v in case["env"].items()})
    r = subprocess.run([os.path.join(PROTOTYPE, "usage-probe.sh"), *case["argv"]], env=env, cwd=d,
                       capture_output=True, text=True, timeout=60)
    clean = lambda s: s.replace(d, "<scratch>").replace(PROTOTYPE, "<prototype>")
    led = None
    if os.path.exists(ledger):
        with open(ledger, encoding="utf-8", newline="") as f:
            led = f.read()
    return [case["name"], {"code": r.returncode, "stdout": clean(r.stdout), "stderr": clean(r.stderr),
                           "calls": [[clean(a) for a in c] for c in probe_calls(os.path.join(st, "log"))],
                           "ledger": led}]


def run_notify(title, message):
    seen = []

    def fake_run(argv, **kw):
        seen.append([argv, sorted(kw.items())])
        return subprocess.CompletedProcess(argv, 0, b"", b"")

    real = fc.subprocess.run
    fc.subprocess.run = fake_run
    try:
        fc.notify_macos(title, message)
    finally:
        fc.subprocess.run = real
    return [title, message, seen[0][0], seen[0][1]]


def notify_failure(exc):
    """What the prototype logs when osascript cannot run or times out."""
    def fake_run(argv, **kw):
        if exc == "nonzero":
            return subprocess.CompletedProcess(argv, 1, b"", b"execution error")
        raise exc

    real = fc.subprocess.run
    fc.subprocess.run = fake_run
    open(fc.LOG, "w").close()
    try:
        fc.notify_macos("Architect watchdog", "x")
    finally:
        fc.subprocess.run = real
    return [line.split(" ", 1)[1].rstrip("\n") for line in open(fc.LOG)]


def rulings():
    out = []
    # A failed probe launch: the prototype advances last_probe and tries first,
    # then the launcher raises out of poll_step and the cycle gets no usage alerts.
    sc = {"claude": CLAUDE_GM, "ledger": "".join(json.dumps(r) + "\n" for r in fleet([GM_6030])), "cache": None}
    set_files(sc)
    state = {}

    def boom(*a):
        raise OSError(2, "No such file or directory", "usage-probe.sh")
    now_ts = T("2026-10-07T16:20:00Z").timestamp()
    got = outcome(u.poll_step, state, now_ts, [("tm-x", "%1")], False, boom)
    open(fc.LOG, "w").close()
    wrapped = fc.usage_alerts({}, now_ts, [("tm-x", "%1")], step=lambda *a: u.poll_step(*a, launcher=boom))
    logged = [line.split(" ", 1)[1].rstrip("\n") for line in open(fc.LOG)]
    out.append({"case": "poll_step:probe_launch_fails", "ruling": "failed_launch_is_not_a_probe",
                "prototype": {"result": got, "state": state, "wrapper_alerts": wrapped, "log": logged}})
    for name, exc in (("spawn_fails", FileNotFoundError(2, "No such file or directory", "osascript")),
                      ("timeout", subprocess.TimeoutExpired(["osascript"], 10)), ("nonzero_exit", "nonzero")):
        out.append({"case": "notify_macos:" + name, "ruling": "notify_failure_is_logged",
                    "prototype": {"log": notify_failure(exc)}})
    out.append({"case": "format_summary:weekly_models_order", "ruling": "weekly_models_keys_sorted",
                "prototype": {"summary": u.format_summary(MODELS_ORDER["rows"], T(MODELS_ORDER["now"]),
                                                          MODELS_ORDER["current"])}})
    out.append({"case": "parse_usage_capture:huge_percent", "ruling": "huge_integral_percent_refused",
                "prototype": outcome(u.parse_usage_capture, HUGE_PERCENT, T(CAP))})
    out.append({"case": "invalidate_row:line_separator", "ruling": "invalidate_splits_lines_as_read_ledger",
                "prototype": run_invalidate(INVALIDATE_LINE_SEPARATOR)[1]})
    out.append({"case": "main:ingest_unicode_space_account", "ruling": "repr_keeps_non_printable_non_ascii",
                "prototype": run_cli(CLI_REPR)[1]})
    out.append({"case": "usage_probe:dash_rule_box", "ruling": "probe_send_reading_fails_closed",
                "prototype": run_probe(PROBE_DASHES)[1]})
    return out


def write(name, rows, **kw):
    with open(os.path.join(HERE, name), "w", encoding="utf-8", newline="\n") as f:
        for r in rows:
            f.write(json.dumps(r, **kw) + "\n")


def main():
    corpus = {"alerts": ALERTS, "effective": EFFECTIVE, "project": PROJECT, "cache": CACHE, "display": DISPLAY,
              "display_now": DISPLAY_NOW, "record": RECORD, "format": FORMAT, "models_order": MODELS_ORDER,
              "cache_now": CACHE_NOW, "poll": POLL, "poll_now": NOW0, "notify": NOTIFY,
              "reset": RESET, "capture": CAPTURE, "huge_percent": HUGE_PERCENT,
              "invalidate": INVALIDATE, "invalidate_line_separator": INVALIDATE_LINE_SEPARATOR,
              "cli": CLI, "cli_now": CLI_NOW, "cli_repr": CLI_REPR,
              "probe": PROBE, "probe_dashes": PROBE_DASHES, "probe_now": PROBE_NOW,
              "probe_fake_tmux": FAKE_TMUX}
    with open(os.path.join(HERE, "corpus_9801.json"), "w", encoding="ascii", newline="\n") as f:
        json.dump(corpus, f, indent=1)
        f.write("\n")
    alerts, plans, wrapped = [], [], []
    for case in ALERTS:
        rows, now = sorted_rows(case["rows"]), T(case["now"])
        got = outcome(u.usage_alerts, rows, now, case["current"])
        alerts.append([case["name"], {"ok": [list(a) for a in got["ok"]]} if "ok" in got else got])
        p = outcome(u.plan, rows, now, case["current"])
        plans.append([case["name"], {"ok": plan_summary(p["ok"])} if "ok" in p else p])
        wrapped.append([case["name"], wrapper_rows(case)])
    write("usage_alerts.jsonl", alerts, ensure_ascii=False)
    write("plan.jsonl", plans, ensure_ascii=False)
    write("usage_rows.jsonl", wrapped, ensure_ascii=False)
    eff = []
    for name, rec, now in EFFECTIVE:
        eff.append([name, effective_summary(u.effective(rec, T(now)))])
    write("effective.jsonl", eff)
    proj = []
    for name, rows, acct, now, kind in PROJECT:
        got = outcome(u.project, sorted_rows(rows), acct, T(now), kind)
        proj.append([name, {"ok": project_summary(got["ok"])} if "ok" in got else got])
    write("project.jsonl", proj)
    write("cache.jsonl", [run_cache(c) for c in CACHE], ensure_ascii=False)
    poll = []
    for sc in POLL:
        poll += run_poll(sc)
    write("poll_step.jsonl", poll, ensure_ascii=False, sort_keys=True)
    write("display.jsonl", [run_display(fn, args) for fn, args in DISPLAY], ensure_ascii=False)
    write("record.jsonl", [run_record(c) for c in RECORD], ensure_ascii=False)
    write("format.jsonl", [run_format(c) for c in ALERTS + FORMAT], ensure_ascii=False)
    write("notify.jsonl", [run_notify(t, m) for t, m in NOTIFY], ensure_ascii=False)
    write("reset.jsonl", [run_reset(*c) for c in RESET], ensure_ascii=False)
    write("capture.jsonl", [run_capture(*c) for c in CAPTURE], ensure_ascii=False, sort_keys=True)
    write("invalidate.jsonl", [run_invalidate(c) for c in INVALIDATE], ensure_ascii=False)
    write("cli.jsonl", [run_cli(c) for c in CLI], ensure_ascii=False)
    write("probe.jsonl", [run_probe(c) for c in PROBE], ensure_ascii=False)
    write("rulings.jsonl", rulings(), ensure_ascii=False, sort_keys=True)
    shutil.rmtree(SCRATCH)


if __name__ == "__main__":
    main()
