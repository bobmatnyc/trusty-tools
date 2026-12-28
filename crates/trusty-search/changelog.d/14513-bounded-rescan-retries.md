Fixed

- A file that can never be read (no permission, a PDF that does not parse, text that is not UTF-8) no longer makes the watcher read the whole tree again every 5 minutes for good ([#14513](https://github.com/bobmatnyc/trusty-tools/issues/14513))
  - Such a file causes no further rescan. A failure that may pass, such as a timeout or a busy file, causes at most 8, over about 15 minutes. A read that never returns holds one read slot, not one per retry.
  - The file is read again when it is saved, when its permissions change and when watching starts. A change the operating system does not report is found within about 5 minutes by a stat of the listed files only.
  - The log names the file once when its state changes, and the index status counts such files in `watcher.files_unreadable`. What the index held for the file stays.
