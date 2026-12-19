Changed
- In live mode the Rust poller runs the factory step itself: it updates the dashboard task, types the due cue through `scripts/relay.sh` and stamps `factory-check.json`. Before each cue it reads the cutover marker again and checks that the Python poller's session is absent. The mode stays `shadow`, so no cue is sent yet (#12301).
- The poll cycle no longer starts `fleet-poll-ledger.py`; all ten ledger steps run in Rust (#12301).
- The factory cue is write-ahead: its record is saved before the relay runs. A cue the relay refused with nothing typed may be tried once more after an hour; a cue nothing confirmed is not sent again for that due time and raises one `factory_send_unknown` alert (#12301).
- The factory cue uses the wording of the current Python script (#12301).
- An unreadable `pm-messages.jsonl` is an error of the factory check, not "no run reported" (#12301).
- `rollback` waits for a running Rust poll cycle before it starts the Python poller. If the cycle does not end within 150 seconds the mode stays `shadow` and nothing is started (#12301).
- `FACTORY_AUTOSEND` in the scheduler's environment reaches the poll job; `off` stops the factory cues (#12301).
- The parity report compares the factory tap with the live Python poller's `factory-check.json` (#12301).
