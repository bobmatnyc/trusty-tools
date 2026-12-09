Added
- `POST /api/console/assistants/{id}/ask` answers `409` with `kind: "stopped"` and a reason for an instance stopped with `ta stop`, before dialing its socket (#12453). The console has no stop or resume verb.
