Fixed
- `pending-hook-dedupe` prints the technical-level line as `TECH LEVEL: <level> (<rule>)`, the bundled `technical_level.py` label, not `TECHNICAL LEVEL` (#12291).
- With `ARCHITECT_HOOKS_SOURCES=live`, no intake failure (no transcript folder, an unreadable transcript or store) adds an `INSTRUCTIONS INTAKE: check failed` line, which the bundled `pending_hook_dedupe.py` never prints, or changes the dedupe state; the stderr warning stays (#12291).
