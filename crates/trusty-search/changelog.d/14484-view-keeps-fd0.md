Fixed

- A vector snapshot that is missing, unreadable, empty or not a regular file no longer makes the daemon close its file descriptor 0, which could belong to an open file, socket or index database; after such a failure an idle index also keeps its vectors in memory ([#14484](https://github.com/bobmatnyc/trusty-tools/issues/14484))
