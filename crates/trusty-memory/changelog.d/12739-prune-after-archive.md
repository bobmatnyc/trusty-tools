Fixed
- The prompt-log retention prune now deletes a file past retention only when `.archive-ledger.jsonl` in the prompt-log directory has a line naming that file with the sha256 of its current bytes. A missing, unreadable, malformed or mismatched ledger keeps the file and logs one warning per pass. Until `tm archive run` uploads them, prompt-log files are no longer pruned (#12739).
