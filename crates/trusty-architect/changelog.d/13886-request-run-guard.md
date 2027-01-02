Added
- `trusty-architect-secondary-guard run-tool`, the PreToolUse hook of a separate run. It allows only `Read` of an unchanged file named in a valid, running, unexpired record of the same session. Everything else, a fault or the 4 s limit included, is denied with one text. No live setting uses it yet (#13886).
- `trusty-architect-secondary-guard run-start`, the SessionStart and InstructionsLoaded hook of a separate run. It copies the record's files, read-only, into the empty run folder and writes a start row; for a loaded instruction file it writes a row (#13886).
