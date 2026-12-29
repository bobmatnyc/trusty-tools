Added

- `POST /api/console/assistants/settings/contacts/{state,preview,apply,undo}` hands the contacts of the Mac app to `ta okg import-contacts` on stdin and serves its counts. The routes answer this Mac only, not the tailnet or the https front ([#14462](https://github.com/bobmatnyc/trusty-tools/issues/14462)).
