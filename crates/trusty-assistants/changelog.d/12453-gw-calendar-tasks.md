Added
- `own_calendar` ask tool: lists, creates, updates and deletes events on the assistant's own Google calendar, as its one bound gworkspace account; a model-supplied account or calendar is refused (#12453).
- `calendar_conflicts` ask tool: lists one day's overlapping events on the own calendar and an optional owner calendar, with a proposed resolution as data; it writes nothing and never proposes moving an owner event by default (#12453).
- `own_tasks` ask tool: lists, creates, updates, completes and deletes tasks on the assistant's own Google task list, as its one bound gworkspace account; a model-supplied account or task list is refused. Google keeps only the date of a due date (#12453).
- An accounts row may carry `calendar: {own, owner}`; `own` defaults to `primary`. A gworkspace row may carry `task_list`; it defaults to Google's `@default` list. `bound_account` returns the one signed-in account for a provider and refuses zero or several (#12453).
