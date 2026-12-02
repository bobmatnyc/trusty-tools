Fixed

- `tctl install` and `tctl upgrade` place `trusty-summarizer-convert` beside
  `trusty-summarizer` from the release archive, and report trusty-summarizer
  done only when the converter is beside the CLI and `trusty-summarizer
  worker` reports it working. An archive without the converter is refused
  and falls back to `cargo install`, which builds the CLI alone; that result
  now fails the member with an error naming the converter, where before it
  could report success (Refs #12470).
