Fixed
- The background re-open of quarantined indexes runs each index's attempt as its own task and waits at most 2 s for them, so a corpus repair on one index no longer delays the re-open of any other index or the next sweep. An index whose attempt is still running is skipped until it ends (#12819).
