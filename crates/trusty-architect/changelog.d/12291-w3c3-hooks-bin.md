Added
- `trusty-architect-hooks {dash-footer-stop|ilio-start|ilio-stop|pending-hook-dedupe}`, one binary for the ported per-turn hooks: hook JSON on stdin, the hook's stdout, warnings on stderr, always exit 0. Writes go only to `<checkout>/local/shadow/hooks/`; no hook config runs it yet (#12291).
