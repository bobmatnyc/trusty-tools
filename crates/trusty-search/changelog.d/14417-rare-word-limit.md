Documentation

- Known limit, not new in 1.2.4: combined search often leaves the file that
  contains a rare word out of its first ten results when that single word is the
  whole query. Keyword search finds it. On a 330,000-chunk index, combined search
  missed 47 of 71 such words in 1.2.2 and 46 in 1.2.4 in the first minutes after
  the start. After the graph rebuild it missed 44 and 40, so most misses stay.
  The rebuild took 207 seconds in 1.2.2 and 417 seconds in 1.2.4. Limits of the
  measurement: one index, one run per version, only single words that keyword
  search found in its first ten results; 1.2.3 was not measured (Refs #14417).
