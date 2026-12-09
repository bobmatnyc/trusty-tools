Added

- `ta plan add --origin-thread <id>` records the chat thread whose schedule
  card asked for the plan; `ta plan list --json` shows it as `origin_thread`
  ([#13112](https://github.com/bobmatnyc/trusty-tools/issues/13112)). The id
  is 1 to 64 of `A-Z a-z 0-9 _ -`; anything else exits 2. A `plans.jsonl`
  line without the field loads as before, and a plan made earlier has no
  link. Install order: install this `ta` before, or together with, the
  trusty-console that sends `--origin-thread`; an older `ta` refuses the
  unknown flag, so creating a plan from a ta-chat card fails until it is
  updated.
- ta-chat shows a scheduled result in the thread that asked for it: opening a
  thread reads the plans and the console's turns once and shows, after the
  thread's own turns, each finished scheduled run of a plan that thread's
  card made, labelled "Sent by scheduled task" with its run time. Nothing is
  written to the thread store, and a console error shows no scheduled runs
  and no error. The card's Create sends its thread id as `origin_thread`.
