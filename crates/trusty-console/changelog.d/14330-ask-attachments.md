Added
- `POST /api/console/assistants/{id}/ask` takes `attachments`: up to five upload names of the conversation in `thread_id`. They go to the ask daemon at protocol 7, so a daemon that cannot read them refuses the ask. A malformed name, or files on an ask without `thread_id` or with `kind`, is `400`; a file the daemon refuses is `422` with its reason (#14330).
