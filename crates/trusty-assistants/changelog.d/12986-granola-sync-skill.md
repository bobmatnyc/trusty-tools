Added

- A `granola-sync` skill can bind the new native tool `granola_sync_status`,
  a read-only check of the local meeting-notes sync
  ([#12986](https://github.com/bobmatnyc/trusty-tools/issues/12986)). Only an
  assistant whose home holds `skills/granola-sync/` gets the tool and its
  instructions. Every path and name the check reads comes from the skill's own
  `[config]` (`launch_agent_plist`, `launch_agent_label`, `meetings_dir`,
  `probe_file`, `log_dir`, `log_file_prefix`, `log_step`); an unknown key, a
  missing key, a wrong type, a relative path, or binding the tool beside
  another tool disables the whole skill.
- The tool reads local files only, each under a byte cap, lists directories
  under an entry cap, and never follows a symbolic link at a configured path.
  It answers counts, the newest meeting date, the last sync attempt with an
  outcome from a closed set (`ok`, `failed`, `no_outcome`, `unknown`) and a
  `degraded` flag; never a file name, a title, note text or log text. Missing,
  empty, unreadable, oversized, non-UTF-8 or malformed evidence answers
  `cannot_verify`, never `ok`. A newest daily log that names the sync step
  with no attempt before it also answers `cannot_verify`; an older log's
  attempt does not stand in for it.
- The skill catalog now parses `[config]` per tool family, so the train
  tools keep their own `feed_url` and `api_key_env` checks unchanged.
