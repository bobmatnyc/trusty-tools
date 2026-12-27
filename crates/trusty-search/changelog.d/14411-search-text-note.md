Fixed

- The text output of `search`, `query`, `lexical`, `semantic` and `kg` now ends
  with a warning line when files are being re-indexed and the results may be
  incomplete. Before, only the JSON output said so (Refs #14411).
