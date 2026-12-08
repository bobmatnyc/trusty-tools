Changed
- `dashboard-db footer` matches `il_remind.py` at the Architect freeze `2b2096bf06` (#12294, PR B): a reminder note in the `Reminders (ack):` line is shown up to 120 characters (was 60); a longer note is cut at the last word that fits and ends with `…`, where it was cut hard at 60 characters with no mark. A `null` note shows as empty, as in the script.
