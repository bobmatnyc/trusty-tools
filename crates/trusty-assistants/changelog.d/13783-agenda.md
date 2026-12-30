Added

- `schedule_agenda`, a read-only ask tool registered for every instance with no `[grants]` row, returns one time-ordered list for a window of events on the own and owner calendars, live native tasks due in the window and the runs of active plans, each labelled with its source; a calendar, task-list or plan source that fails or is read only in part is named under `missing` and the answer is marked incomplete, and task lists and plans are read only on the owner channel ([#13783](https://github.com/bobmatnyc/trusty-tools/issues/13783))
