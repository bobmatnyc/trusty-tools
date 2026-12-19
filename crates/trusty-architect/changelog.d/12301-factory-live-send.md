Changed
- The factory cue code is write-ahead: its record is saved before the relay runs, and a send that nothing confirmed is not sent again for that due time. No live path uses it yet (#12301).
- The factory cue uses the wording of the current Python script (#12301).
- An unreadable `pm-messages.jsonl` is an error of the factory check, not "no run reported" (#12301).
