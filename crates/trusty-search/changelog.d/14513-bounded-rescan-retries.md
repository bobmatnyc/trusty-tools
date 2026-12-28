Fixed

- A file that can never be read (no permission, a PDF that does not parse, text that is not UTF-8) no longer makes the watcher read the whole tree again every 5 minutes for good ([#14513](https://github.com/bobmatnyc/trusty-tools/issues/14513))
  - Such a file causes no further rescan. A failure that may pass, such as a timeout or a busy file, causes at most 8, also when the file is saved again and again. A read that never returns holds one read slot, not one per retry.
  - The file comes back by itself: every 5 minutes the watcher looks at the files it gave up, in every root of the index, and indexes those it can read again. It does not read the tree for that.
  - A stored file in a folder without permission is kept, and no longer repeats the rescan. One rescan runs when the folder opens.
  - The log names the file or folder once when its state changes, and the index status counts them in `watcher.files_unreadable`. What the index held for the file stays.
  - Known limit: a PDF that makes the PDF reader panic is still not indexed. The panic is caught and the file is counted as unreadable.
