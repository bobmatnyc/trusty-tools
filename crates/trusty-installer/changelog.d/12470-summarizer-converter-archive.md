Fixed

- `tctl install` now places `trusty-summarizer-convert` beside
  `trusty-summarizer`, so PDF and Office files convert after a fresh install
  with no extra step. A trusty-summarizer archive that lacks the converter is
  refused as a broken release and names the missing binary; before, the CLI
  was placed alone with only a warn line (Refs #12470).
