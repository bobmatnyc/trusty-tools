Added
- `trusty-architect-hooks {dash-footer-stop|ilio-start|ilio-stop|pending-hook-dedupe}`, one binary for the ported per-turn hooks: hook JSON on stdin, the hook's stdout, warnings on stderr, always exit 0, a panic or a non-UTF-8 argument included (empty stdout, one stderr line). Writes go only to `<checkout>/local/shadow/hooks/`; no hook config runs it yet (#12291).
