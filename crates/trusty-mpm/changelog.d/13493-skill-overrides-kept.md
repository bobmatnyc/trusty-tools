Fixed

- A launch no longer removes a hand-set `skillOverrides` entry such as `"breeze-voice": "off"` from a project `.claude/settings.json` that no earlier tm release wrote. The one-time launch-key cleanup removed every `"off"` entry that tm's stack table names, whoever wrote it. It now removes one only when the file also holds a spinner tip that tm wrote, which shows that an earlier launch wrote the file. In such a file an entry equal to tm's still goes, because the two cannot be told apart; tm launches keep that skill off through their `--settings` payload (#13493)
