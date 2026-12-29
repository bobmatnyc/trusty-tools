Fixed

- An index unpark that queued no reindex is reported as a failed restore; the
  session keeps running. A reindex trusty-search promises for after the load, or
  a serve-only index, is a warning that the `tm` command prints, from the
  answer's new optional `search_index_warning` field. An unreadable project map
  is no longer reported as a parked index
  (Refs [#14185](https://github.com/bobmatnyc/trusty-tools/issues/14185))
- Project registration answers `search_index_error`, and a session launch prints
  a notice, when trusty-search refuses the project's index or its reindex
  (Refs [#14185](https://github.com/bobmatnyc/trusty-tools/issues/14185))
