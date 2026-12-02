# Per-turn hook goldens (#12291 W3c-1)

Goldens for `tests/hooks_parity.rs`, the parity test of `src/hooks/`.

- `gen.py` runs the frozen `dash-footer-stop.py` and `ilio-start.py` from the
  P3 freeze `2088d57a4b` (identical to the checkout's current copies) as
  subprocesses on synthetic worlds, and writes `golden.json`: per case the
  stdin, the transcript, the store files, the environment, stdout and the exit
  code.
- Placeholders: `<W>` is the world directory, `<REPO>` the frozen checkout,
  `<CHAT>` the owner chat prefix without its trailing space. `gen.py` reads the
  prefix from the frozen script, so no owner name is written here; the Rust
  test substitutes a synthetic one.
- `transcript-bad-utf8` writes its transcript as bytes (an invalid UTF-8 line);
  `golden.json` records it as `null` and the Rust test writes the same bytes.

Regenerate: `python3 -I gen.py <architect checkout> 2088d57a4b > golden.json`.
