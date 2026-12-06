Fixed

- A multi-word `okg_search` keeps files holding fewer of the query's words
  after the files holding the most, while the result has room
  ([#12869](https://github.com/bobmatnyc/trusty-tools/issues/12869)). The
  catch-up query `tomorrow Thursday June 11` returned three calendar and
  travel files and dropped the inbox, which held only `thursday` and the one
  08:30 deadline. A lead line names how many files hold how many of the
  words, and a limit that cuts files holding fewer words says so.
- A search with no hit lists up to five other OKG files, path and first line,
  under the label "nothing matched the query; other sources in this OKG, not
  search results:", so the model can open one
  ([#12869](https://github.com/bobmatnyc/trusty-tools/issues/12869)).
- An answer after a partial or empty search keeps a path a successful result
  returned, including this instance's `okg://` form; live
  mistral-small3.2 cited `okg://<instance>/sources/…` and the whole answer was
  replaced. A path no result returned and that does not exist is still
  replaced, and a name that is only part of a returned path no longer passes
  ([#12869](https://github.com/bobmatnyc/trusty-tools/issues/12869)).
