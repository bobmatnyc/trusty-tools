Fixed
- The pm-guard deadline now counts the text work of every rule, not only the readers it counted before. A command whose judgement runs out of time in any rule is refused instead of allowed. Disk, process and daemon reads inside a rule are not counted, so a slow read keeps the earlier deadline answer.
