Added
- After downtime a recurring `ta plan` runs once for the latest due slot and counts the earlier ones in `misses`; a plan added with `--monitor` skips the gap instead; a `--once` plan more than 24 h overdue becomes `missed` and is not run (#12837).
