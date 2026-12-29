Fixed

- **Two server tests no longer fail by chance when the file watcher writes to
  the index during the test** (#14488). Test code only: both tests now run
  without the watcher.
