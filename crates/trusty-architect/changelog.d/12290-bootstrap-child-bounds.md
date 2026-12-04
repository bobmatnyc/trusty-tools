Fixed
- `trusty-architect-session init`, `doctor` and `architect-start` bound every `tmux` call at 10 s and the doctor's `datg acts` read at 8 s, so a hung tmux server or IL reader gives a `FAIL` line or "tmux cannot run" instead of hanging the verb (#12290).
