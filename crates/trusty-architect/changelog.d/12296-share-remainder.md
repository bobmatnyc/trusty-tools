Added
- `trusty-architect-share-requests doc-sync`, the port of `doc_sync.py` (#12296 W3g): register, status, prepare-publish, record-publish and the 3-way pull with comment anchoring, matching the script's JSON, files and refusals. Until the flip every write lands under `local/cache/shadow/doc-sync/` and `pull --apply` writes the merged master there, not over the real master.
- `share::dashboard::handle`, the port of `dashboard_share.py`'s `GET`/`POST /api/share` route (#12296 W3g), for the dashboard server port to mount.
