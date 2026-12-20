Fixed

- A file whose chunks could not be written to the index's on-disk store is indexed again by the next watcher rescan. The failed write was only logged as a warning and the file's hash was still recorded, so later rescans skipped the file and its chunks were lost at the next restart. A rescan whose batch write fails now reports the failure and is retried ([#13896](https://github.com/bobmatnyc/trusty-tools/issues/13896))
