# trusty-filer

A library that organizes directory trees. It writes nothing until the caller
applies a plan, and a receipt takes the changes back.

- `plan(scope, job)` reads the tree and returns a `Plan`. It writes nothing.
- `apply(scope, plan, receipt_path)` checks the whole plan, then moves the
  files one by one and records each step in the receipt file.
- `undo(scope, receipt)` moves the files back, last step first. Then it sets
  back the modification time of each folder that existed before `apply` and
  that `apply` changed, unless the time changed after `apply`.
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
- A subfolder that cannot be read or checked is skipped with its reason. A
  source or target folder with that problem refuses the plan.
- A receipt file must be outside the job's folders and must not exist yet.

## Which folders count as cloud-synced

A file does not leave or enter a recognized folder. These are recognized:

- iCloud Drive (`Library/Mobile Documents`), and `Desktop` and `Documents` when
  iCloud Drive holds a folder of that name.
- Every folder in `Library/CloudStorage` (current Dropbox, Google Drive,
  OneDrive and Box clients).
- On macOS, a folder that carries the iCloud or File Provider mark.
- A folder named `Dropbox`, `Google Drive`, `My Drive`, `OneDrive` or
  `Box Sync`, wherever it lies, also with an account after the name, such as
  `Dropbox (Work)` or `OneDrive - Work`.
- A folder that holds `.dropbox.cache`, `.tmp.drivedownload` or
  `.tmp.driveupload`, which the Dropbox and Google Drive clients create.

These are not recognized, so files can leave them without a warning:

- A synced folder with another name and none of these work folders: a renamed
  OneDrive or Box folder, and a folder named only `Box`.
- A folder elsewhere that Google Drive backs up or mirrors by the user's choice.
- Every other sync tool, such as Syncthing, Nextcloud, Resilio or Git-based ones.

Do not name such a folder as a source or grant it when its files must stay.

## Platforms

The crate supports macOS and Linux. On Linux no file counts as cloud-only, and
a cloud folder is recognized by its path, name or work folder only. Accepted volumes are APFS and
HFS+ on macOS, and ext, XFS, Btrfs, tmpfs, F2FS and overlay on Linux.
