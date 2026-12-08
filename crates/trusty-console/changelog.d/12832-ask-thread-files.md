Fixed

- `POST /api/console/assistants/{id}/ask` accepts an optional `thread_id`, the chat thread's id (`thr_` and 16 lower-case hex digits). The console forwards it to the ask daemon as `files_session` at ask protocol 4, so a file the ask saves lands in that thread's own store, and the reply body lists the saved files in `files`. Any other `thread_id` is refused with `400` before the daemon is dialled ([#12832](https://github.com/bobmatnyc/trusty-tools/issues/12832)).
