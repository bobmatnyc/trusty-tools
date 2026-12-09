Fixed

- `index add --allow-sensitive-path` now admits a folder on any part of the
  sensitive-path denylist, such as a cloud-storage folder under `~/Library`,
  a credential-style folder name or a top-level home folder. The approval is
  stored on the allowlist entry (`allow_sensitive_path`, plus the
  `sensitive_classes` it overrode) and survives a daemon restart. It applies
  to that exact folder only: folders inside it, worktrees under it,
  project-registry roots and the request-body `allow_sensitive_path` flag do
  not gain it. Without the approval the refusal names
  `--allow-sensitive-path`. A credential-style folder name prints a warning
  that its search results can leave the machine through the model provider.
  `index list --json` shows both fields.
- Cloud-only files (not downloaded, `SF_DATALESS` on macOS) are skipped
  without being opened or read. `index` prints how many were skipped, and
  `index_status` reports `skipped_cloud_only_total`.
- A reindex walk that stalls now fails after `TRUSTY_WALK_DEADLINE_SECS`
  (default 1800, `0` disables) instead of holding its reindex slot forever,
  and a plain-text read gives up after 30 seconds.
