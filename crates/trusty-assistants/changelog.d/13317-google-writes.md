Added

- Google writes run behind the approved-write wrapper, classed per call
  ([#13317](https://github.com/bobmatnyc/trusty-tools/issues/13317)). The
  class of an `own_tasks`, `own_calendar` or `workspace_edit` call follows
  its `action`, and a calendar create or update that carries `attendees` or a
  notification key is approve-class even where the plain create runs free.
  Default rows follow the owner's pending proposal: task create, update and
  complete, guest-free events, `gmail_draft` and `drive_create` run free;
  deletes, guest events and Doc or Sheet edits wait for `ta approve`. A
  `[write_classes]` row (`own_tasks.delete = "free"`) overrides a default,
  and an action with neither a row nor a default is refused. A whole-tool
  row for a tool classed per action refuses the whole table, naming the
  per-action rows to write instead. An existing whole-tool row such as
  `own_tasks = "free"` therefore refuses every write of that instance until
  it is rewritten per action. Every Google write is refused, and nothing is run or recorded,
  when the instance has no usable bound account or the call names an account
  or calendar. An approve-class Google proposal records the account id it
  was proposed under, and `ta approve` refuses it, running nothing, when the
  instance's binding has changed since.
- `gmail_draft` saves a draft on the bound account and `drive_create` makes a
  new Doc or folder in its Drive. They and `workspace_edit` are registered
  only for a bound instance whose `[write_classes]` names them.
  `own_calendar` now takes `attendees` and sends no invitation email.
