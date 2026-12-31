Fixed

- The rescan that follows a dropped watcher event no longer embeds the files of
  an index whose vector lane is off (`skip_vector`). Keyword search and symbols
  are updated as before. A vector left from the time the lane was on is removed
  when its file is indexed again (Refs #14269).
