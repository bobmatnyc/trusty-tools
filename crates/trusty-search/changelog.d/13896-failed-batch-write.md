Fixed

- A rescan that could not write a batch of files to the index's on-disk store now reports the failure and is retried. Before, the failure was only logged as a warning and the rescan ended as complete, so the files' chunks were held in memory only and were lost at the next restart. The file hash of a single file whose write failed is no longer recorded, so a later rescan indexes it again (Refs #13896)
