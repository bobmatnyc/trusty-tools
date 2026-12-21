Fixed
- A timed script that fails to start three times in a row now raises a `script_clocks:start:<script>` alert, held until the script starts or is switched off. One failed start that recovers raises none. The count is kept in `inbox/script-clocks.json` for `poll --once` and in memory for the loop; existing files still load (#13834).
- A ledger step whose failures could not be saved to the clock file now writes its own `ledger shim ERROR` line to `poll.log`, also when the cycle then fails and raises no alert (#13834).
