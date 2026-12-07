Removed
- The relay check's `TASK_TAG_MODE` variable and `<checkout>/local/task-mode` file. Each one still present is named in one stderr line and ignored. The voice-marker (`[<owner> via Codex`) and leading-`URGENT` text exemptions are gone, with `tag_relay::is_voice` and `tag_relay::mode` ([#12897](https://github.com/bobmatnyc/trusty-tools/issues/12897)).
