# trusty-filer

A library that organizes directory trees. It writes nothing until the caller
applies a plan, and a receipt takes the changes back.

- `plan(scope, job)` reads the tree and returns a `Plan`. It writes nothing.
- `apply(scope, plan, receipt_path)` checks the whole plan, then moves the
  files one by one and records each step in the receipt file.
- `undo(scope, receipt)` moves the files back, last step first.
- `Receipt::load(scope, receipt_path)` reads a receipt, also after a crash.

`Scope` holds the folders the caller grants. A job has one list of source
folders and one target folder; each is a folder in the scope. Filer creates no
link and deletes no file.

## Rules

A rule has conditions and a target subfolder. All conditions of a rule must
hold. The first rule that matches wins. A file that no rule matches stays.

```json
{
  "job": "organize",
  "sources": ["/work/inbox"],
  "target": "/work/project",
  "rules": [
    { "when": { "extensions": ["pdf"], "name": "*invoice*" }, "into": "Finance/{year}" },
    { "when": { "glob": "photos/**", "modified_before": "2026-01-01" }, "into": "Photos/{year}-{month}" }
  ]
}
```

`glob` matches the path relative to the source folder, with `/` between
folders. Matching ignores case and Unicode form. Dates are the modification
date in UTC; `modified_from` includes its day, `modified_before` does not.

A file that already lies in the folder of a rule whose other conditions hold
stays there, even when an earlier rule matches it by `glob`. The `glob` depends
on where the file lies, so without this a second run could move it again.

## What Filer leaves alone or refuses

- Skipped, with the reason in the plan: symlinks, macOS packages, cloud files
  that are not on this disk, hidden entries, README files, and a folder that
  holds a `SKILL.md`, with everything in it.
- Refused: network volumes, volumes without a known exclusive rename, moves
  across volumes, and moves across the edge of a cloud-synced folder.
- A move inside one synced folder is allowed. The plan carries a warning.
- A receipt file must be outside the job's folders and must not exist yet.

## Platforms

The crate supports macOS and Linux. On Linux no file counts as cloud-only, and
a cloud folder is recognized by its path alone. Accepted volumes are APFS and
HFS+ on macOS, and ext, XFS, Btrfs, tmpfs, F2FS and overlay on Linux.
