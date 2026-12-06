Fixed

- A multi-word `okg_search` keeps files holding fewer of the query's words
  after the files holding the most, while the result has room
  ([#12869](https://github.com/bobmatnyc/trusty-tools/issues/12869)). The
  catch-up query `tomorrow Thursday June 11` returned three calendar and
  travel files and dropped the inbox, which held only `thursday` and the one
  08:30 deadline. A lead line names how many files hold how many of the
  words, and a limit that cuts files holding fewer words says so.
