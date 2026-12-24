Fixed

- An ask no longer walks the assistant's OKG folder before and after the model
  call ([#13620](https://github.com/bobmatnyc/trusty-tools/issues/13620)). A
  trivial ask spent 27-111 s reading every OKG file's head for document
  titles. The title steps, `okg_search`, the source-label check and
  `save_markdown` now ask the assistant's own trusty-search index
  (`assistant-okg-<digest of the home path>`) and read one file head per hit.
  Each call first checks that the index is rooted at this home's OKG, so a
  parent-folder index, another assistant's index id passed by the model, or a
  wrong id in a state file is refused, never used. A hit outside the OKG, or
  whose file is gone from disk, is dropped. When the index cannot be searched,
  the ask skips the title checks and a turn that needed documents says once
  that documents could not be searched.
  An idle index that trusty-search parked is searched, which reloads it, and
  its root is checked once it answers. A search reply with no results list
  counts as a failed search, not as no documents. A source label is replaced
  only after a rank-free lookup in the index, so a real document that ranks
  low keeps its label.
