Added

- `index add --download-cloud-docs[=BYTES]` lets a reindex download the
  cloud-only (not downloaded) documents of that exact folder, up to BYTES in
  total (bare flag: 4 GiB), and index them. Files already on disk in the
  folder count against BYTES, and so do indexed files the provider has
  evicted, so a second reindex of an unchanged folder downloads nothing. The budget is stored on the
  allowlist entry as `download_cloud_docs` and is also the folder's index
  byte budget, for the reindex walk and the file watcher. Folders inside it,
  worktrees under it, project-registry roots and an index's additional roots
  do not gain it, and no HTTP
  or MCP request sets it. Without the flag nothing is downloaded and
  cloud-only files are skipped and counted as before.
- Downloads run on dedicated threads that set the macOS per-thread I/O
  policy that allows a dataless file to be fetched; no other daemon thread
  gets it. At most 8 downloads run at once, each has a 5-minute limit, a
  reindex downloads for at most 2 hours, before it takes a reindex slot, so
  other indexes keep reindexing meanwhile. Free space is read before each
  file, counting every download still running, and a download that would
  leave less than 210 GiB free on the volume is skipped. Deleting the index
  stops the downloads after the current files. A file still to download
  waits for the next reindex; an indexed file the provider evicted is not
  downloaded again until it changes. Off macOS nothing is downloaded.
- `index_status` reports `skipped_by_reason`, a per-reason count of files and
  bytes: `cloud_only`, `download_timeout`, `download_error`, `budget`,
  `disk_floor`, `not_yet_downloaded`, `exceeds_size_limit` and
  `unsupported_extension` (files only). `index` prints a one-line summary and
  the daemon logs one line per reindex.
- `AllowlistEntry` gained the public field `download_cloud_docs`; struct
  literals that end in `..Default::default()` keep compiling.
